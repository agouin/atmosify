//! Ingest (DESIGN §6): ffprobe for metadata, an ffmpeg subprocess to decode to `f32le` stereo
//! at the native rate, then sinc/FFT resampling to the project rate in Rust (`rubato`).
//! Decoded audio is cached under `~/.cache/atmosify/<input-blake3>/`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use rubato::Resampler;
use rubato::audioadapter_buffers::owned::InterleavedOwned;
use serde::{Deserialize, Serialize};

use crate::progress::Progress;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Probe {
    pub format_name: String,
    pub codec: String,
    pub codec_long: String,
    pub profile: Option<String>,
    pub sample_rate: u32,
    pub channels: u32,
    pub channel_layout: Option<String>,
    pub bits: Option<u32>,
    pub bit_rate: Option<u64>,
    pub duration_s: f64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub has_cover: bool,
}

const LOSSLESS: &[&str] = &["flac", "alac", "wavpack", "ape", "tta", "mlp", "truehd", "als", "shorten"];

impl Probe {
    pub fn lossless(&self) -> bool {
        self.codec.starts_with("pcm_") || LOSSLESS.contains(&self.codec.as_str())
    }

    /// `Artist - Title` from the tags, else the file name.
    pub fn display_name(&self, path: &Path) -> String {
        match (&self.artist, &self.title) {
            // Some taggers put the artist in the title too: no "A - A - Title".
            (Some(a), Some(t)) if t.starts_with(&format!("{a} - ")) => t.clone(),
            (Some(a), Some(t)) => format!("{a} - {t}"),
            (None, Some(t)) => t.clone(),
            _ => path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        }
    }

    /// One-line summary for the GUI header: `FLAC 44.1k/24 · 3:58`.
    pub fn summary(&self) -> String {
        let rate = if self.sample_rate.is_multiple_of(1000) {
            format!("{}k", self.sample_rate / 1000)
        } else {
            format!("{:.1}k", self.sample_rate as f32 / 1000.0)
        };
        let depth = match (self.bits, self.bit_rate) {
            (Some(b), _) if b > 0 => format!("/{b}"),
            (_, Some(br)) if !self.lossless() => format!(" {} kb/s", br / 1000),
            _ => String::new(),
        };
        let codec = match self.profile.as_deref() {
            Some(p) if self.codec == "aac" => format!("AAC ({p})"),
            _ => self.codec.to_uppercase(),
        };
        format!("{codec} {rate}{depth} · {}", fmt_time(self.duration_s))
    }
}

pub fn fmt_time(s: f64) -> String {
    let s = s.max(0.0);
    format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64)
}

fn check_tool(name: &str) -> Result<()> {
    Command::new(name)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("`{name}` not found: install ffmpeg (Fedora: ffmpeg-free)"))?;
    Ok(())
}

pub fn probe(path: &Path) -> Result<Probe> {
    check_tool("ffprobe")?;
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .output()
        .context("running ffprobe")?;
    if !out.status.success() {
        bail!("ffprobe failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let a = streams
        .iter()
        .find(|s| s["codec_type"] == "audio")
        .context("no audio stream in file")?;
    let has_cover = streams.iter().any(|s| s["disposition"]["attached_pic"] == 1);
    let s = |v: &serde_json::Value| v.as_str().map(str::to_string);
    let num = |v: &serde_json::Value| v.as_str().and_then(|x| x.parse::<f64>().ok()).or_else(|| v.as_f64());
    let fmt = &v["format"];
    let tag = |k: &str| -> Option<String> {
        for tags in [&fmt["tags"], &a["tags"]] {
            if let Some(obj) = tags.as_object() {
                for (key, val) in obj {
                    if key.eq_ignore_ascii_case(k) {
                        return val.as_str().map(str::to_string);
                    }
                }
            }
        }
        None
    };
    let bits = a["bits_per_raw_sample"]
        .as_str()
        .and_then(|x| x.parse().ok())
        .filter(|b: &u32| *b > 0)
        .or_else(|| a["bits_per_sample"].as_u64().map(|b| b as u32).filter(|b| *b > 0));
    Ok(Probe {
        format_name: s(&fmt["format_name"]).unwrap_or_default(),
        codec: s(&a["codec_name"]).unwrap_or_default(),
        codec_long: s(&a["codec_long_name"]).unwrap_or_default(),
        profile: s(&a["profile"]),
        sample_rate: num(&a["sample_rate"]).unwrap_or(0.0) as u32,
        channels: a["channels"].as_u64().unwrap_or(0) as u32,
        channel_layout: s(&a["channel_layout"]),
        bits,
        bit_rate: num(&a["bit_rate"]).or_else(|| num(&fmt["bit_rate"])).map(|b| b as u64),
        duration_s: num(&fmt["duration"]).or_else(|| num(&a["duration"])).unwrap_or(0.0),
        title: tag("title"),
        artist: tag("artist"),
        album: tag("album"),
        has_cover,
    })
}

/// Planar stereo audio at a known rate.
#[derive(Clone, Debug, Default)]
pub struct Stereo {
    pub rate: u32,
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl Stereo {
    pub fn len(&self) -> usize {
        self.l.len()
    }
    pub fn is_empty(&self) -> bool {
        self.l.is_empty()
    }
    pub fn duration_s(&self) -> f64 {
        self.len() as f64 / self.rate.max(1) as f64
    }
}

/// Decode any input to interleaved f32 with `channels` channels at its native rate.
/// Multichannel inputs are downmixed by ffmpeg when `channels` = 2.
pub fn decode_interleaved(path: &Path, channels: u32, rate: Option<u32>, progress: Option<(&Progress, f64)>) -> Result<(Vec<f32>, u32)> {
    check_tool("ffmpeg")?;
    let native = match rate {
        Some(r) => r,
        None => probe(path)?.sample_rate,
    };
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-ac", &channels.to_string(), "-ar", &native.to_string(), "-f", "f32le", "-c:a", "pcm_f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting ffmpeg")?;
    let mut stdout = child.stdout.take().unwrap();
    let mut bytes = Vec::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = stdout.read(&mut buf)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if let Some((p, dur)) = progress {
            if p.cancelled() {
                let _ = child.kill();
                p.check()?;
            }
            let secs = bytes.len() as f64 / (4.0 * channels as f64 * native as f64);
            p.set((secs / dur.max(0.1)) as f32);
        }
    }
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).ok();
    let status = child.wait()?;
    if !status.success() {
        bail!("ffmpeg decode failed: {}", err.trim());
    }
    let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    Ok((samples, native))
}

/// Resample interleaved audio with rubato's synchronous FFT resampler (fixed ratio, high quality).
pub fn resample_interleaved(x: Vec<f32>, channels: usize, from: u32, to: u32) -> Result<Vec<f32>> {
    if from == to || x.is_empty() {
        return Ok(x);
    }
    let frames = x.len() / channels;
    let mut rs = rubato::Fft::<f32>::new(from as usize, to as usize, 4096, channels, rubato::FixedSync::Input)
        .map_err(|e| anyhow::anyhow!("resampler: {e}"))?;
    let input = InterleavedOwned::new_from(x, channels, frames).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let out = rs.process_all(&input, frames, None).map_err(|e| anyhow::anyhow!("resample: {e}"))?;
    Ok(out.take_data())
}

pub fn deinterleave_stereo(x: &[f32], rate: u32) -> Stereo {
    let n = x.len() / 2;
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for f in x.as_chunks::<2>().0 {
        l.push(f[0]);
        r.push(f[1]);
    }
    Stereo { rate, l, r }
}

/// blake3 of a file's bytes (cache key, provenance).
pub fn hash_file(path: &Path) -> Result<String> {
    let mut h = blake3::Hasher::new();
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().to_hex()[..32].to_string())
}

pub fn cache_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "atmosify").map(|d| d.cache_dir().to_path_buf())
}

pub fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "atmosify").map(|d| d.data_dir().to_path_buf())
}

pub fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "atmosify").map(|d| d.config_dir().to_path_buf())
}

/// A temp file name next to `path` that no other writer uses: the Studio and the render queue may
/// cache the same song at the same time.
pub(crate) fn unique_tmp(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!("{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

const CACHE_MAGIC: &[u8; 8] = b"ATMDEC01";

/// Decode `path` to stereo at `rate`, using/creating the decode cache.
pub fn load_stereo(path: &Path, hash: &str, rate: u32, duration_s: f64, progress: &Progress) -> Result<Stereo> {
    let cache = cache_dir().map(|d| d.join(hash).join(format!("decoded-{rate}.f32")));
    if let Some(c) = &cache
        && let Ok(bytes) = std::fs::read(c)
            && bytes.len() > 16 && &bytes[..8] == CACHE_MAGIC {
                let x: Vec<f32> = bytes[16..].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
                tracing::debug!("decode cache hit {}", c.display());
                return Ok(deinterleave_stereo(&x, rate));
            }
    progress.stage("Decoding");
    let (x, native) = decode_interleaved(path, 2, None, Some((progress, duration_s)))?;
    progress.stage("Resampling");
    let x = resample_interleaved(x, 2, native, rate)?;
    if let Some(c) = &cache {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(c.parent().unwrap())?;
            let tmp = unique_tmp(c);
            let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
            f.write_all(CACHE_MAGIC)?;
            f.write_all(&rate.to_le_bytes())?;
            f.write_all(&[0u8; 4])?;
            for v in &x {
                f.write_all(&v.to_le_bytes())?;
            }
            f.flush()?;
            drop(f);
            std::fs::rename(tmp, c)
        };
        if let Err(e) = write() {
            tracing::warn!("could not write decode cache: {e}");
        }
    }
    Ok(deinterleave_stereo(&x, rate))
}
