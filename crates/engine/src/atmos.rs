//! Real Dolby Atmos via AWS Elemental MediaConvert (DESIGN §13.3, path B).
//!
//! Only Dolby's licensed encoder can make a DD+JOC stream that certified AVRs render as Atmos,
//! so that step runs as a MediaConvert job in the user's own AWS account. Atmosify drives it
//! through the AWS CLI (`aws`, a subprocess like ffmpeg, D3): credentials, profiles and SSO stay
//! the CLI's business and are never read, embedded or logged here.
//!
//! A job: the channel-based immersive feed (5.1.4 by default) → 16 mono 48 kHz / 24-bit WAVs in
//! MediaConvert's fixed 9.1.6 selector order (silent slots share one silent WAV) → S3
//! `jobs/<hash>/` → `create-job` with `EAC3_ATMOS` → poll → download the MP4 → verify it with
//! ffprobe (`Dolby Digital Plus + Dolby Atmos`) → delete the job's S3 objects. Object keys
//! carry only a content hash, never the song's name.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use atmosify_core::project::AtmosEncode;
use atmosify_core::{Layout, RoomProfile};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::export::{Bits, write_wav_with};
use crate::ingest;
use crate::progress::Progress;

/// MediaConvert's channel-based immersive input order (9.1.6). Every job sends all 16 slots;
/// smaller feeds leave the extra slots silent.
pub const SLOTS: [&str; 16] = ["L", "R", "C", "LFE", "Ls", "Rs", "Lrs", "Rrs", "Lw", "Rw", "Ltf", "Rtf", "Ltm", "Rtm", "Ltr", "Rtr"];

/// Valid DD+JOC bitrates (kbit/s). 384 only for 5.1.4 / 7.1.4 (MediaConvert raises it to 448
/// otherwise).
pub const BITRATES_KBPS: [u32; 6] = [384, 448, 576, 640, 768, 1024];

pub const ROLE_NAME: &str = "atmosify-mediaconvert-role";
pub const ROLE_POLICY: &str = "atmosify-s3";
pub const BUCKET_PREFIX: &str = "atmosify-atmos-";

/// The MediaConvert slot a speaker label feeds.
pub fn slot_of(label: &str) -> Option<usize> {
    let l = match label {
        "Lss" => "Ls", // 7.x sides
        "Rss" => "Rs",
        "Lfh" => "Ltf", // wall-mounted front heights → top front
        "Rfh" => "Rtf",
        "Lrh" => "Ltr", // wall-mounted rear heights → top rear
        "Rrh" => "Rtr",
        other => other,
    };
    SLOTS.iter().position(|s| *s == l)
}

/// `Eac3AtmosSettings.CodingMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodingMode {
    M514,
    M714,
    M916,
}

const SLOTS_514: [usize; 10] = [0, 1, 2, 3, 4, 5, 10, 11, 14, 15];
const SLOTS_714: [usize; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 10, 11, 14, 15];

impl CodingMode {
    pub fn api(self) -> &'static str {
        match self {
            CodingMode::M514 => "CODING_MODE_5_1_4",
            CodingMode::M714 => "CODING_MODE_7_1_4",
            CodingMode::M916 => "CODING_MODE_9_1_6",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CodingMode::M514 => "5.1.4",
            CodingMode::M714 => "7.1.4",
            CodingMode::M916 => "9.1.6",
        }
    }

    /// The smallest mode whose bed covers every used slot.
    pub fn for_slots(used: &[usize]) -> CodingMode {
        if used.iter().all(|s| SLOTS_514.contains(s)) {
            CodingMode::M514
        } else if used.iter().all(|s| SLOTS_714.contains(s)) {
            CodingMode::M714
        } else {
            CodingMode::M916
        }
    }

    /// Bitrate MediaConvert will actually use.
    pub fn effective_kbps(self, kbps: u32) -> u32 {
        let k = BITRATES_KBPS.iter().copied().find(|&b| b >= kbps).unwrap_or(1024);
        if k == 384 && self == CodingMode::M916 { 448 } else { k }
    }
}

/// Is `id` a real-Atmos export target? `atmos` (the room's Atmos layout) or `atmos-<layout>`.
pub fn is_target(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    id == "atmos" || id.starts_with("atmos-")
}

/// The feed layout of a real-Atmos target: `atmos` → the room's [`RoomProfile::atmos_layout`]
/// (5.1.2-FH in the living room, 5.1.4 by default); `atmos-5.1.4`, `atmos-7.1.4`, `atmos-9.1.6`
/// (or any layout whose speakers map onto MediaConvert's channels) → that layout.
pub fn target_layout(id: &str, room: &RoomProfile) -> Result<Option<Layout>> {
    let id = id.to_ascii_lowercase();
    let layout = match id.as_str() {
        "atmos" => room.atmos_layout(),
        other => match other.strip_prefix("atmos-") {
            Some(l) => Layout::builtin(l).with_context(|| format!("unknown Atmos feed layout `{l}`"))?,
            None => return Ok(None),
        },
    };
    slot_map(&layout)?;
    Ok(Some(layout))
}

/// The coding mode for a feed layout (the smallest bed that covers it).
pub fn mode_for(layout: &Layout) -> CodingMode {
    CodingMode::for_slots(&layout.speakers.iter().filter_map(|s| slot_of(&s.label)).collect::<Vec<_>>())
}

// ── Configuration ──────────────────────────────────────────────────────────────────

/// `~/.config/atmosify/atmos.toml`: where jobs run. Names and ARNs only, no credentials.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AtmosConfig {
    /// Private S3 bucket for job files (`atmosify-atmos-…`).
    pub bucket: String,
    /// IAM role MediaConvert assumes to read and write that bucket.
    pub role_arn: String,
    /// AWS region of the bucket and jobs; empty = the AWS CLI's default.
    pub region: String,
    /// AWS CLI profile; empty = the CLI's default credentials.
    pub profile: String,
    /// DD+JOC bitrate, kbit/s: 384 (5.1.4 / 7.1.4 only), 448, 576, 640, 768, 1024.
    pub bitrate_kbps: u32,
    /// Keep each job's S3 objects after download (default: delete them). Re-encoding an
    /// identical feed then reuses the kept output.
    pub keep_remote: bool,
    /// For the estimate shown before submitting, USD per output minute. Default: MediaConvert
    /// Professional tier list price ($0.012 per normalized minute, first 50k minutes) × (audio
    /// only 0.39 + Dolby audio 0.42), so a slight over-estimate. The AWS bill is authoritative.
    pub usd_per_minute: f64,
}

impl Default for AtmosConfig {
    fn default() -> Self {
        AtmosConfig {
            bucket: String::new(),
            role_arn: String::new(),
            region: String::new(),
            profile: String::new(),
            bitrate_kbps: 768,
            keep_remote: false,
            usd_per_minute: 0.00972, // 0.012 × (0.39 + 0.42)
        }
    }
}

impl AtmosConfig {
    pub fn path() -> Option<PathBuf> {
        ingest::config_dir().map(|d| d.join("atmos.toml"))
    }

    /// The saved config, if setup has been run.
    pub fn load() -> Result<Option<AtmosConfig>> {
        let Some(p) = Self::path() else { return Ok(None) };
        match std::fs::read_to_string(&p) {
            Ok(s) => {
                let c: AtmosConfig = toml::from_str(&s).with_context(|| format!("parsing {}", p.display()))?;
                Ok((!c.bucket.is_empty() && !c.role_arn.is_empty()).then_some(c))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
        }
    }

    pub fn save(&self) -> Result<PathBuf> {
        let p = Self::path().context("no config directory")?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let head = "# Atmosify real-Atmos export (DESIGN §13.3): AWS MediaConvert job settings.\n\
                    # Names only: credentials come from the AWS CLI's own config.\n\n";
        std::fs::write(&p, format!("{head}{}", toml::to_string_pretty(self)?))?;
        Ok(p)
    }

    /// Cost estimate for `seconds` of output (MediaConvert bills ≥ 10 s per output).
    pub fn estimate_usd(&self, seconds: f64) -> f64 {
        seconds.max(10.0) / 60.0 * self.usd_per_minute
    }
}

// ── The AWS CLI ───────────────────────────────────────────────────────────────────

/// Runs `aws` with the configured region/profile. Output is parsed as JSON; on failure the
/// CLI's own error message (never credentials) is returned.
#[derive(Clone, Debug, Default)]
pub struct Aws {
    pub region: String,
    pub profile: String,
}

impl Aws {
    pub fn new(cfg: &AtmosConfig) -> Aws {
        Aws { region: cfg.region.clone(), profile: cfg.profile.clone() }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("aws");
        c.args(args);
        if !self.region.is_empty() {
            c.args(["--region", &self.region]);
        }
        if !self.profile.is_empty() {
            c.args(["--profile", &self.profile]);
        }
        c.env("AWS_PAGER", "").stdin(Stdio::null());
        c
    }

    fn spawn_err(e: std::io::Error) -> anyhow::Error {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("the AWS CLI (`aws`) is not installed or not on PATH (https://aws.amazon.com/cli/)")
        } else {
            anyhow!("running aws: {e}")
        }
    }

    /// Run `aws <args> --output json` and parse stdout (`Null` when empty).
    pub fn json(&self, args: &[&str]) -> Result<Json> {
        let out = self.command(args).args(["--output", "json"]).output().map_err(Self::spawn_err)?;
        if !out.status.success() {
            bail!("aws {}: {}", args.iter().take(2).copied().collect::<Vec<_>>().join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        if out.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(Json::Null);
        }
        serde_json::from_slice(&out.stdout).context("parsing aws output")
    }

    pub fn text(&self, args: &[&str]) -> Result<String> {
        let out = self.command(args).output().map_err(Self::spawn_err)?;
        if !out.status.success() {
            bail!("aws {}: {}", args.iter().take(2).copied().collect::<Vec<_>>().join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// `aws s3 cp/sync …` with its progress lines turned into `on_frac(done / total)`.
    fn transfer(&self, args: &[&str], total_bytes: u64, sizes: &HashMap<String, u64>, progress: &Progress) -> Result<()> {
        let mut child = self.command(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(Self::spawn_err)?;
        let mut stderr = child.stderr.take().unwrap();
        let err_thread = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let mut stdout = child.stdout.take().unwrap();
        let (mut buf, mut line) = ([0u8; 4096], Vec::<u8>::new());
        let mut files_done = 0u64;
        loop {
            if progress.cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!(crate::progress::Cancelled));
            }
            let n = stdout.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b != b'\r' && b != b'\n' {
                    line.push(b);
                    continue;
                }
                let l = String::from_utf8_lossy(&line).to_string();
                line.clear();
                if let Some((done, total)) = parse_completed(&l) {
                    progress.set((done / total.max(1.0)) as f32);
                } else if let Some(rest) = l.strip_prefix("upload: ").or_else(|| l.strip_prefix("download: ")) {
                    let name = rest.split(" to ").next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
                    files_done += sizes.get(name).copied().unwrap_or(0);
                    progress.set((files_done as f64 / total_bytes.max(1) as f64) as f32);
                }
            }
        }
        let status = child.wait()?;
        let err = err_thread.join().unwrap_or_default();
        if !status.success() {
            bail!("aws {}: {}", args.iter().take(2).copied().collect::<Vec<_>>().join(" "), err.trim());
        }
        Ok(())
    }
}

/// `Completed 8.0 MiB/~346.1 MiB (20.3 MiB/s) with ~11 file(s) remaining` → (done, total) bytes.
pub fn parse_completed(line: &str) -> Option<(f64, f64)> {
    let rest = line.trim().strip_prefix("Completed ")?;
    let (done, rest) = rest.split_once('/')?;
    let total = rest.split(" (").next()?.trim_start_matches('~');
    let size = |s: &str| -> Option<f64> {
        let (v, unit) = s.trim().split_once(' ')?;
        let mul = match unit {
            "Bytes" | "Byte" | "B" => 1.0,
            "KiB" => 1024.0,
            "MiB" => 1024.0 * 1024.0,
            "GiB" => 1024.0 * 1024.0 * 1024.0,
            "TiB" => 1024.0f64.powi(4),
            _ => return None,
        };
        Some(v.parse::<f64>().ok()? * mul)
    };
    Some((size(done)?, size(total)?))
}

// ── Setup (one time, explicit, revocable) ───────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub account: String,
    /// The CLI's default region (`aws configure get region`).
    pub default_region: Option<String>,
    pub buckets: Vec<String>,
    pub role_arn: Option<String>,
}

pub fn discover(aws: &Aws) -> Result<Found> {
    let id = aws.json(&["sts", "get-caller-identity"]).context("checking AWS credentials (is the AWS CLI configured? `aws configure` or `aws sso login`)")?;
    let account = id["Account"].as_str().unwrap_or_default().to_string();
    let default_region = aws.text(&["configure", "get", "region"]).ok().filter(|s| !s.is_empty());
    let q = format!("Buckets[?starts_with(Name, '{BUCKET_PREFIX}')].Name");
    let buckets = aws.json(&["s3api", "list-buckets", "--query", &q])?;
    let buckets = buckets.as_array().map(|a| a.iter().filter_map(|b| b.as_str().map(str::to_string)).collect()).unwrap_or_default();
    Ok(Found { account, default_region, buckets, role_arn: find_role(aws)? })
}

pub fn find_role(aws: &Aws) -> Result<Option<String>> {
    match aws.json(&["iam", "get-role", "--role-name", ROLE_NAME, "--query", "Role.Arn"]) {
        Ok(v) => Ok(v.as_str().map(str::to_string)),
        Err(e) if format!("{e}").contains("NoSuchEntity") => Ok(None),
        Err(e) => Err(e),
    }
}

/// The bucket's region (`us-east-1` when S3 reports none).
pub fn bucket_region(aws: &Aws, bucket: &str) -> Result<String> {
    let v = aws.json(&["s3api", "get-bucket-location", "--bucket", bucket])?;
    Ok(v["LocationConstraint"].as_str().filter(|s| !s.is_empty()).unwrap_or("us-east-1").to_string())
}

fn scratch_json(name: &str, v: &Json) -> Result<PathBuf> {
    let dir = ingest::cache_dir().context("no cache directory")?.join("atmos");
    std::fs::create_dir_all(&dir)?;
    let p = dir.join(name);
    std::fs::write(&p, serde_json::to_vec_pretty(v)?)?;
    Ok(p)
}

/// Create a private bucket `atmosify-atmos-<random>` in `region` (public access blocked; job
/// leftovers expire after 7 days).
pub fn create_bucket(aws: &Aws, region: &str) -> Result<String> {
    let seed = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
    let name = format!("{BUCKET_PREFIX}{}", &blake3::hash(seed.as_bytes()).to_hex()[..8]);
    let mut args = vec!["s3api", "create-bucket", "--bucket", &name];
    let loc = format!("LocationConstraint={region}");
    if region != "us-east-1" {
        args.extend(["--create-bucket-configuration", &loc]);
    }
    let aws_r = Aws { region: region.to_string(), profile: aws.profile.clone() };
    aws_r.json(&args)?;
    aws_r.json(&[
        "s3api",
        "put-public-access-block",
        "--bucket",
        &name,
        "--public-access-block-configuration",
        "BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true",
    ])?;
    let lc = json!({"Rules": [{
        "ID": "atmosify-expire-jobs", "Status": "Enabled", "Filter": {"Prefix": "jobs/"},
        "Expiration": {"Days": 7}, "AbortIncompleteMultipartUpload": {"DaysAfterInitiation": 1}
    }]});
    let lc_path = scratch_json("lifecycle.json", &lc)?;
    aws_r.json(&["s3api", "put-bucket-lifecycle-configuration", "--bucket", &name, "--lifecycle-configuration", &format!("file://{}", lc_path.display())])?;
    Ok(name)
}

/// Create (or re-point) the MediaConvert role with an inline policy scoped to `bucket`.
pub fn create_role(aws: &Aws, bucket: &str) -> Result<String> {
    let arn = match find_role(aws)? {
        Some(a) => a,
        None => {
            let trust = json!({"Version": "2012-10-17", "Statement": [{
                "Effect": "Allow", "Principal": {"Service": "mediaconvert.amazonaws.com"}, "Action": "sts:AssumeRole"
            }]});
            let p = scratch_json("trust.json", &trust)?;
            let v = aws.json(&[
                "iam",
                "create-role",
                "--role-name",
                ROLE_NAME,
                "--description",
                "Atmosify: lets MediaConvert read/write its one S3 bucket",
                "--assume-role-policy-document",
                &format!("file://{}", p.display()),
            ])?;
            v["Role"]["Arn"].as_str().context("create-role returned no ARN")?.to_string()
        }
    };
    let policy = json!({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": ["s3:GetObject", "s3:ListBucket"],
         "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")]},
        {"Effect": "Allow", "Action": ["s3:PutObject"], "Resource": [format!("arn:aws:s3:::{bucket}/*")]}
    ]});
    let p = scratch_json("policy.json", &policy)?;
    aws.json(&["iam", "put-role-policy", "--role-name", ROLE_NAME, "--policy-name", ROLE_POLICY, "--policy-document", &format!("file://{}", p.display())])?;
    Ok(arn)
}

/// What `atmosify atmos status` prints.
#[derive(Clone, Debug)]
pub struct Status {
    pub account: String,
    pub bucket: Result<String, String>,
    pub role: Result<String, String>,
    /// Objects left under `jobs/` (interrupted jobs, or `keep_remote`).
    pub leftovers: Option<u64>,
}

pub fn status(cfg: &AtmosConfig) -> Result<Status> {
    let aws = Aws::new(cfg);
    let id = aws.json(&["sts", "get-caller-identity"]).context("checking AWS credentials")?;
    let account = id["Account"].as_str().unwrap_or_default().to_string();
    let bucket = aws
        .json(&["s3api", "head-bucket", "--bucket", &cfg.bucket])
        .map(|_| format!("s3://{} (reachable)", cfg.bucket))
        .map_err(|e| format!("{e:#}"));
    let role = match find_role(&aws) {
        Ok(Some(a)) if a == cfg.role_arn => Ok(format!("{a} (exists)")),
        Ok(Some(a)) => Err(format!("found {a}, but the config names {}", cfg.role_arn)),
        Ok(None) => Err(format!("{ROLE_NAME} does not exist")),
        Err(e) => Err(format!("can't check ({e:#})")),
    };
    let leftovers = aws
        .json(&["s3api", "list-objects-v2", "--bucket", &cfg.bucket, "--prefix", "jobs/", "--query", "length(Contents || `[]`)"])
        .ok()
        .and_then(|v| v.as_u64());
    Ok(Status { account, bucket, role, leftovers })
}

// ── Encoding ───────────────────────────────────────────────────────────────────────

/// A finished real-Atmos encode.
#[derive(Clone, Debug)]
pub struct Encoded {
    pub path: PathBuf,
    pub job_id: String,
    pub mode: CodingMode,
    pub bitrate_kbps: u32,
    pub region: String,
    /// What ffprobe reports for the delivered stream.
    pub profile: String,
    pub billed_seconds: f64,
    pub estimated_usd: f64,
    pub upload_bytes: u64,
    /// Wall time of upload + encode + download.
    pub seconds: f64,
    /// Reused a kept output of an identical feed (`keep_remote`).
    pub reused: bool,
}

impl Encoded {
    pub fn provenance(&self) -> AtmosEncode {
        AtmosEncode {
            encoder: "AWS Elemental MediaConvert (EAC3_ATMOS, channel-based immersive)".into(),
            coding_mode: self.mode.api().into(),
            bitrate_kbps: self.bitrate_kbps,
            job_id: self.job_id.clone(),
            region: self.region.clone(),
            stream_profile: self.profile.clone(),
            billed_seconds: self.billed_seconds,
            estimated_usd: self.estimated_usd,
        }
    }
}

/// Which canonical channel feeds each of the 16 slots (`None` = silent).
pub fn slot_map(layout: &Layout) -> Result<[Option<usize>; 16]> {
    let mut map = [None; 16];
    for (i, s) in layout.speakers.iter().enumerate() {
        let slot = slot_of(&s.label).with_context(|| format!("{}: speaker {} has no MediaConvert Atmos channel", layout.name, s.label))?;
        if map[slot].is_some() {
            bail!("{}: two speakers map to MediaConvert channel {}", layout.name, SLOTS[slot]);
        }
        map[slot] = Some(i);
    }
    Ok(map)
}

/// The MediaConvert job (the validated §13.3 recipe): 16 external mono WAVs in one selector
/// group → one EAC3_ATMOS output in MP4.
pub fn job_json(cfg: &AtmosConfig, prefix: &str, inputs: &[String; 16], mode: CodingMode, kbps: u32) -> Json {
    let mut sels = serde_json::Map::new();
    for (i, uri) in inputs.iter().enumerate() {
        let mut s = json!({ "ExternalAudioFileInput": uri });
        if i == 0 {
            s["DefaultSelection"] = json!("DEFAULT");
        }
        sels.insert(format!("Audio Selector {}", i + 1), s);
    }
    let names: Vec<String> = (1..=16).map(|i| format!("Audio Selector {i}")).collect();
    json!({
        "Role": cfg.role_arn,
        "UserMetadata": { "app": "atmosify", "job": prefix.rsplit('/').next().unwrap_or(prefix) },
        "StatusUpdateInterval": "SECONDS_10",
        "Settings": {
            "Inputs": [{
                "FileInput": inputs[0],
                "AudioSelectors": sels,
                "AudioSelectorGroups": { "Atmos": { "AudioSelectorNames": names } },
            }],
            "OutputGroups": [{
                "Name": "File Group",
                "OutputGroupSettings": {
                    "Type": "FILE_GROUP_SETTINGS",
                    "FileGroupSettings": { "Destination": format!("s3://{}/{prefix}/out/atmos", cfg.bucket) },
                },
                "Outputs": [{
                    "ContainerSettings": { "Container": "MP4" },
                    "AudioDescriptions": [{
                        "AudioSourceName": "Atmos",
                        "CodecSettings": {
                            "Codec": "EAC3_ATMOS",
                            "Eac3AtmosSettings": {
                                "Bitrate": kbps * 1000,
                                "CodingMode": mode.api(),
                                "SampleRate": 48000,
                                "BitstreamMode": "COMPLETE_MAIN",
                                "DialogueIntelligence": "DISABLED",
                                "DynamicRangeControl": "SPECIFIED",
                                "DynamicRangeCompressionLine": "NONE",
                                "DynamicRangeCompressionRf": "NONE",
                                "MeteringMode": "ITU_BS_1770_4",
                            },
                        },
                    }],
                }],
            }],
        },
    })
}

/// Content key of a feed: blake3 over the audio and the encode settings (16 hex chars).
fn feed_key(chans: &[Vec<f32>], map: &[Option<usize>; 16], mode: CodingMode, kbps: u32) -> String {
    let mut h = blake3::Hasher::new();
    h.update(format!("atmosify-atmos-v1 {} {kbps}", mode.api()).as_bytes());
    for (slot, src) in map.iter().enumerate() {
        h.update(&[slot as u8, src.is_some() as u8]);
        if let Some(c) = src {
            for chunk in chans[*c].chunks(1 << 16) {
                let bytes: Vec<u8> = chunk.iter().flat_map(|v| v.to_le_bytes()).collect();
                h.update(&bytes);
            }
        }
    }
    h.finalize().to_hex()[..16].to_string()
}

/// Render-to-Atmos: encode planar `chans` (canonical order of `layout`, 48 kHz) into a DD+JOC
/// MP4 at `out` with MediaConvert. Cancellable at every stage (a running job is cancelled too).
pub fn encode(cfg: &AtmosConfig, chans: &[Vec<f32>], layout: &Layout, rate: u32, out: &Path, progress: &Progress) -> Result<Encoded> {
    let t0 = Instant::now();
    if rate != 48_000 {
        bail!("MediaConvert Atmos takes 48 kHz only (got {rate} Hz)");
    }
    if chans.len() != layout.channels() {
        bail!("{} channels for a {}-channel layout", chans.len(), layout.channels());
    }
    let frames = chans.first().map_or(0, Vec::len);
    if frames == 0 {
        bail!("nothing to encode");
    }
    let mut map = slot_map(layout)?;
    // Digitally silent feeds (LFE off, say) use the shared silent file.
    for m in map.iter_mut() {
        if let Some(c) = *m
            && chans[c].iter().all(|v| *v == 0.0)
        {
            *m = None;
        }
    }
    let mode = mode_for(layout);
    let kbps = mode.effective_kbps(cfg.bitrate_kbps);
    let duration = frames as f64 / rate as f64;
    let key = feed_key(chans, &map, mode, kbps);
    let prefix = format!("jobs/{key}");
    let aws = Aws::new(cfg);
    let region = if cfg.region.is_empty() { aws.text(&["configure", "get", "region"]).unwrap_or_default() } else { cfg.region.clone() };
    let s3 = |rel: &str| format!("s3://{}/{prefix}/{rel}", cfg.bucket);

    // A kept output of the very same feed: just download it.
    let out_key = format!("{prefix}/out/atmos.mp4");
    let reusable = cfg.keep_remote && aws.json(&["s3api", "head-object", "--bucket", &cfg.bucket, "--key", &out_key]).is_ok();

    let work = ingest::cache_dir().context("no cache directory")?.join("atmos").join(&key);
    let result = (|| -> Result<Encoded> {
        let (mut job_id, mut billed, mut upload_bytes) = (String::from("(reused)"), duration, 0u64);
        if !reusable {
            // 1. Channel files.
            progress.stage(format!("Atmos {}: writing channel files", mode.name()));
            std::fs::create_dir_all(&work)?;
            let names: Vec<Option<String>> = map.iter().enumerate().map(|(s, m)| m.map(|_| format!("{:02}_{}.wav", s + 1, SLOTS[s]))).collect();
            let jobs: Vec<(usize, usize)> = map.iter().enumerate().filter_map(|(s, m)| m.map(|c| (s, c))).collect();
            jobs.par_iter().try_for_each(|&(s, c)| {
                let p = work.join(names[s].as_ref().unwrap());
                write_wav_with(&p, &[&chans[c]], rate, Bits::S24, 0x4, Some(0xA70 + s as u32))
            })?;
            if map.iter().any(Option::is_none) {
                let zeros = vec![0f32; frames];
                write_wav_with(&work.join("silence.wav"), &[&zeros], rate, Bits::S24, 0x4, None)?;
            }
            progress.check()?;
            let mut sizes = HashMap::new();
            for e in std::fs::read_dir(&work)?.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.ends_with(".wav") {
                    sizes.insert(n, e.metadata()?.len());
                }
            }
            upload_bytes = sizes.values().sum();

            // 2. Upload.
            progress.stage(format!("Atmos {}: uploading {:.0} MB to S3", mode.name(), upload_bytes as f64 / 1e6));
            let dir = work.to_string_lossy().into_owned();
            let dst = s3("src/");
            aws.transfer(&["s3", "cp", &dir, &dst, "--recursive", "--exclude", "*", "--include", "*.wav"], upload_bytes, &sizes, progress)?;
            progress.check()?;

            // 3. Submit.
            progress.stage(format!("Atmos {}: submitting the MediaConvert job", mode.name()));
            let inputs: [String; 16] = std::array::from_fn(|s| match &names[s] {
                Some(n) => s3(&format!("src/{n}")),
                None => s3("src/silence.wav"),
            });
            let job = job_json(cfg, &prefix, &inputs, mode, kbps);
            let job_path = work.join("job.json");
            std::fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
            let v = aws.json(&["mediaconvert", "create-job", "--cli-input-json", &format!("file://{}", job_path.display())])?;
            job_id = v["Job"]["Id"].as_str().context("create-job returned no job id")?.to_string();
            tracing::info!("MediaConvert job {job_id} ({}, {kbps} kbit/s, {duration:.1} s)", mode.api());

            // 4. Wait.
            progress.stage(format!("Atmos {}: MediaConvert encoding (job {job_id})", mode.name()));
            loop {
                for _ in 0..30 {
                    if progress.cancelled() {
                        let _ = aws.json(&["mediaconvert", "cancel-job", "--id", &job_id]);
                        return Err(anyhow!(crate::progress::Cancelled));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let j = aws.json(&["mediaconvert", "get-job", "--id", &job_id])?;
                let j = &j["Job"];
                match j["Status"].as_str().unwrap_or("") {
                    "COMPLETE" => {
                        if let Some(ms) = j["OutputGroupDetails"][0]["OutputDetails"][0]["DurationInMs"].as_f64() {
                            billed = ms / 1000.0;
                        }
                        break;
                    }
                    "ERROR" => bail!(
                        "MediaConvert job {job_id} failed ({}): {}",
                        j["ErrorCode"].as_i64().map(|c| c.to_string()).unwrap_or_default(),
                        j["ErrorMessage"].as_str().unwrap_or("no message")
                    ),
                    "CANCELED" => bail!("MediaConvert job {job_id} was cancelled"),
                    _ => {
                        if let Some(p) = j["JobPercentComplete"].as_f64() {
                            progress.set((p / 100.0) as f32);
                        }
                    }
                }
            }
        }

        // 5. Download and verify.
        progress.stage(format!("Atmos {}: downloading", mode.name()));
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d)?;
        }
        let part = out.with_extension("mp4.part");
        let part_s = part.to_string_lossy().into_owned();
        let src = s3("out/atmos.mp4");
        aws.transfer(&["s3", "cp", &src, &part_s], 0, &HashMap::new(), progress)?;
        let probe = ingest::probe(&part)?;
        let profile = probe.profile.clone().unwrap_or_default();
        if probe.codec != "eac3" || !profile.contains("Atmos") {
            bail!(
                "MediaConvert returned {} ({}), not Dolby Atmos; kept as {}",
                probe.codec,
                if profile.is_empty() { "no profile" } else { &profile },
                part.display()
            );
        }
        std::fs::rename(&part, out)?;
        Ok(Encoded {
            path: out.to_path_buf(),
            job_id,
            mode,
            bitrate_kbps: kbps,
            region: region.clone(),
            profile,
            billed_seconds: billed,
            estimated_usd: cfg.estimate_usd(billed),
            upload_bytes,
            seconds: t0.elapsed().as_secs_f64(),
            reused: reusable,
        })
    })();

    // Clean up: local channel files always; the job's S3 objects unless asked to keep them.
    let _ = std::fs::remove_dir_all(&work);
    if !cfg.keep_remote {
        let prefix_uri = s3("");
        if let Err(e) = aws.json(&["s3", "rm", &prefix_uri, "--recursive", "--only-show-errors"]) {
            tracing::warn!("could not remove {prefix_uri}: {e:#}");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_map_onto_mediaconvert_slots() {
        let m = slot_map(&Layout::builtin("5.1.4").unwrap()).unwrap();
        let used: Vec<&str> = (0..16).filter(|&s| m[s].is_some()).map(|s| SLOTS[s]).collect();
        assert_eq!(used, ["L", "R", "C", "LFE", "Ls", "Rs", "Ltf", "Rtf", "Ltr", "Rtr"]);
        // 7.1.4 sides land on Ls/Rs, rears on Lrs/Rrs.
        let l = Layout::builtin("7.1.4").unwrap();
        let m = slot_map(&l).unwrap();
        assert_eq!(l.speakers[m[4].unwrap()].label, "Lss");
        assert_eq!(l.speakers[m[6].unwrap()].label, "Lrs");
        // 9.1.6 is the identity.
        assert!(slot_map(&Layout::builtin("9.1.6").unwrap()).unwrap().iter().all(Option::is_some));
        // The living-room layouts: wall heights become top front / top rear.
        let m = slot_map(&Layout::builtin("5.1.2-rh").unwrap()).unwrap();
        assert!(m[14].is_some() && m[15].is_some() && m[10].is_none());
    }

    #[test]
    fn coding_mode_is_the_smallest_cover() {
        let slots = |id: &str| -> Vec<usize> { Layout::builtin(id).unwrap().speakers.iter().map(|s| slot_of(&s.label).unwrap()).collect() };
        assert_eq!(CodingMode::for_slots(&slots("5.1.4")), CodingMode::M514);
        assert_eq!(CodingMode::for_slots(&slots("5.1.2-fh")), CodingMode::M514);
        assert_eq!(CodingMode::for_slots(&slots("5.1.2-rh")), CodingMode::M514);
        assert_eq!(CodingMode::for_slots(&slots("7.1.4")), CodingMode::M714);
        assert_eq!(CodingMode::for_slots(&slots("9.1.6")), CodingMode::M916);
        assert_eq!(CodingMode::for_slots(&slots("5.1.2")), CodingMode::M916); // top-middles
        assert_eq!(CodingMode::M916.effective_kbps(384), 448);
        assert_eq!(CodingMode::M514.effective_kbps(384), 384);
        assert_eq!(CodingMode::M514.effective_kbps(700), 768);
        let room = RoomProfile::living_room();
        let l = target_layout("atmos", &room).unwrap().unwrap();
        assert_eq!((l.id.as_str(), mode_for(&l)), ("5.1.2-fh", CodingMode::M514));
        let l = target_layout("ATMOS-7.1.4", &room).unwrap().unwrap();
        assert_eq!(mode_for(&l), CodingMode::M714);
        assert!(target_layout("7.1.4", &room).unwrap().is_none());
        assert!(target_layout("atmos-7.1", &room).is_ok()); // 7.1 maps (sides → Ls/Rs, rears → Lrs/Rrs)
        assert!(target_layout("atmos-nope", &room).is_err());
        assert!(is_target("atmos") && is_target("atmos-9.1.6") && !is_target("5.1.4"));
    }

    #[test]
    fn job_matches_the_validated_recipe() {
        let cfg = AtmosConfig { bucket: "b".into(), role_arn: "arn:aws:iam::1:role/r".into(), ..Default::default() };
        let inputs: [String; 16] = std::array::from_fn(|s| if s < 6 { format!("s3://b/jobs/k/src/{:02}_{}.wav", s + 1, SLOTS[s]) } else { "s3://b/jobs/k/src/silence.wav".into() });
        let j = job_json(&cfg, "jobs/k", &inputs, CodingMode::M514, 768);
        let inp = &j["Settings"]["Inputs"][0];
        assert_eq!(inp["AudioSelectors"].as_object().unwrap().len(), 16);
        assert_eq!(inp["AudioSelectors"]["Audio Selector 1"]["DefaultSelection"], "DEFAULT");
        assert_eq!(inp["AudioSelectors"]["Audio Selector 16"]["ExternalAudioFileInput"], "s3://b/jobs/k/src/silence.wav");
        assert_eq!(inp["AudioSelectorGroups"]["Atmos"]["AudioSelectorNames"].as_array().unwrap().len(), 16);
        let out = &j["Settings"]["OutputGroups"][0];
        assert_eq!(out["OutputGroupSettings"]["FileGroupSettings"]["Destination"], "s3://b/jobs/k/out/atmos");
        let a = &out["Outputs"][0]["AudioDescriptions"][0]["CodecSettings"];
        assert_eq!(a["Codec"], "EAC3_ATMOS");
        assert_eq!(a["Eac3AtmosSettings"]["CodingMode"], "CODING_MODE_5_1_4");
        assert_eq!(a["Eac3AtmosSettings"]["Bitrate"], 768_000);
        assert_eq!(j["UserMetadata"]["job"], "k");
    }

    #[test]
    fn parses_s3_progress() {
        let (d, t) = parse_completed("Completed 8.0 MiB/~346.5 MiB (20.3 MiB/s) with ~11 file(s) remaining (calculating...)").unwrap();
        assert_eq!(d, 8.0 * 1048576.0);
        assert!((t - 346.5 * 1048576.0).abs() < 1.0);
        assert!(parse_completed("upload: a.wav to s3://b/a.wav").is_none());
        assert_eq!(parse_completed("Completed 512 Bytes/1.0 KiB (1 KiB/s) with 1 file(s) remaining"), Some((512.0, 1024.0)));
    }

    #[test]
    fn estimate_has_the_ten_second_minimum() {
        let c = AtmosConfig::default();
        assert!((c.estimate_usd(1.0) - c.estimate_usd(10.0)).abs() < 1e-12);
        assert!((c.estimate_usd(240.0) - 4.0 * c.usd_per_minute).abs() < 1e-12);
        let s = toml::to_string_pretty(&c).unwrap();
        assert_eq!(toml::from_str::<AtmosConfig>(&s).unwrap(), c);
    }
}
