//! Neural stem separation (DESIGN §8.3a, D4; Phase 2).
//!
//! - **Registry:** `models/manifest.toml` (embedded) names each model, its upstream weights and
//!   their sha256. `tools/export-demucs-onnx.py` converts the official weights to ONNX once, into
//!   `~/.local/share/atmosify/models/<id>/` with a `model.json` that records each ONNX file's
//!   sha256 (checked before loading). Weights are never bundled.
//! - **Backend:** [`demucs::Demucs`], HTDemucs v4 via ONNX Runtime (`ort`), CUDA when available,
//!   otherwise the CPU. Its STFT/iSTFT, segmentation, shifts and bag weighting are ports of
//!   Demucs 4.1, tested against PyTorch reference vectors.
//! - **Cache:** raw stems (the model's native rate) under `~/.cache/atmosify/<hash>/stems/`.
//!
//! The separator's raw estimates don't sum to the mix. [`crate::stems`] makes them consistent
//! (Wiener) and defines the residual, so the decomposition stays sum-preserving (§8.1).

pub mod demucs;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::ingest::{self, Stereo};
use crate::progress::Progress;

pub const MANIFEST_TOML: &str = include_str!("../../../../models/manifest.toml");

#[derive(Clone, Debug, Deserialize)]
pub struct WeightPin {
    pub sig: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub stems: Vec<String>,
    pub rate: u32,
    pub hf_repo: String,
    pub license: String,
    #[serde(default)]
    pub quality: Vec<String>,
    pub weights: Vec<WeightPin>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Manifest {
    pub model: Vec<ModelEntry>,
}

static MANIFEST: LazyLock<Manifest> = LazyLock::new(|| toml::from_str(MANIFEST_TOML).expect("models/manifest.toml parses"));

pub fn manifest() -> &'static Manifest {
    &MANIFEST
}

/// `~/.local/share/atmosify/models`, or `$ATMOSIFY_MODELS`.
pub fn models_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("ATMOSIFY_MODELS") {
        return Some(PathBuf::from(d));
    }
    ingest::data_dir().map(|d| d.join("models"))
}

#[derive(Clone, Debug, Deserialize)]
pub struct TestVec {
    pub file: String,
    pub shape: Vec<usize>,
}

/// One network of a bag (`<sig>.onnx`), as recorded by the exporter.
#[derive(Clone, Debug, Deserialize)]
pub struct SubModel {
    pub sig: String,
    pub file: String,
    pub sha256: String,
    pub sources: Vec<String>,
    pub samplerate: u32,
    pub segment_samples: usize,
    pub frames: usize,
    pub nfft: usize,
    pub hop: usize,
    pub audio_channels: usize,
    #[serde(default)]
    pub testvec: BTreeMap<String, TestVec>,
}

/// An exported model (`<id>/model.json`).
#[derive(Clone, Debug, Deserialize)]
pub struct InstalledModel {
    pub id: String,
    pub format: u32,
    pub source: String,
    /// Bag weights: `weights[model][stem]`.
    pub weights: Vec<Vec<f32>>,
    pub models: Vec<SubModel>,
    pub sources: Vec<String>,
    #[serde(skip)]
    pub dir: PathBuf,
}

impl InstalledModel {
    pub fn rate(&self) -> u32 {
        self.models.first().map_or(44_100, |m| m.samplerate)
    }

    /// Short fingerprint of the exported files (cache key).
    pub fn fingerprint(&self) -> String {
        let mut h = blake3::Hasher::new();
        for m in &self.models {
            h.update(m.sha256.as_bytes());
        }
        h.finalize().to_hex()[..12].to_string()
    }

    pub fn testvec_path(&self, name: &str) -> Option<(PathBuf, Vec<usize>)> {
        let t = self.models.first()?.testvec.get(name)?;
        Some((self.dir.join("testvec").join(&t.file), t.shape.clone()))
    }
}

pub fn installed(id: &str) -> Option<InstalledModel> {
    let dir = models_dir()?.join(id);
    let s = std::fs::read_to_string(dir.join("model.json")).ok()?;
    let mut m: InstalledModel = serde_json::from_str(&s).map_err(|e| tracing::warn!("{}: {e}", dir.display())).ok()?;
    if m.format != 1 || m.models.is_empty() || m.weights.len() != m.models.len() {
        tracing::warn!("{}: unsupported model.json", dir.display());
        return None;
    }
    m.dir = dir;
    Some(m)
}

/// Every manifest model, with its installation if exported.
pub fn catalog() -> Vec<(ModelEntry, Option<InstalledModel>)> {
    manifest().model.iter().map(|e| (e.clone(), installed(&e.id))).collect()
}

/// The shell command that installs `id` (one-time conversion; DESIGN §8.3a).
pub fn install_hint(id: &str) -> String {
    format!(
        "python3 -m venv ~/.local/share/atmosify/export-venv && ~/.local/share/atmosify/export-venv/bin/pip install torch demucs onnx onnxruntime onnxscript --extra-index-url https://download.pytorch.org/whl/cpu && ~/.local/share/atmosify/export-venv/bin/python -I tools/export-demucs-onnx.py {id}"
    )
}

/// How a separation runs, from the *Separation quality* knob (§13 quality presets).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SepPlan {
    pub model: String,
    /// Random time shifts averaged (Demucs "shifts"; 0 = one pass).
    pub shifts: usize,
    pub overlap: f32,
}

impl SepPlan {
    pub fn describe(&self) -> String {
        let passes = if self.shifts == 0 { "1 pass".to_string() } else { format!("{} shifts", self.shifts) };
        format!("{} · {passes} · overlap {:.0}%", self.model, self.overlap * 100.0)
    }
}

/// Draft = HTDemucs, one pass · High = the fine-tuned bag, 2 shifts · Max = the bag, 5 shifts,
/// 50 % overlap. Falls back to whatever is installed. `None` when no separator is installed.
pub fn plan_for(quality: &str) -> Option<SepPlan> {
    let (shifts, overlap) = match quality {
        "Draft" => (0, 0.25),
        "Max" => (5, 0.5),
        _ => (2, 0.25),
    };
    let m = manifest();
    let preferred = m.model.iter().filter(|e| e.kind == "separator" && e.quality.iter().any(|q| q == quality));
    let fallback = m.model.iter().filter(|e| e.kind == "separator" && e.stems.len() == 4);
    let model = preferred.chain(fallback).find(|e| installed(&e.id).is_some())?;
    Some(SepPlan { model: model.id.clone(), shifts, overlap })
}

/// Which hardware runs the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Device {
    /// CUDA if its libraries load and a session can be created, else the CPU.
    Auto,
    Cpu,
    Cuda,
}

impl Device {
    /// `$ATMOSIFY_DEVICE` = `cpu` | `cuda` | `auto` (default).
    pub fn from_env() -> Device {
        match std::env::var("ATMOSIFY_DEVICE").map(|s| s.to_ascii_lowercase()).as_deref() {
            Ok("cpu") => Device::Cpu,
            Ok("cuda") | Ok("gpu") => Device::Cuda,
            _ => Device::Auto,
        }
    }
}

/// Raw separator output at the model's native rate.
#[derive(Clone, Debug)]
pub struct StemSet {
    pub model: String,
    pub plan: SepPlan,
    pub rate: u32,
    pub names: Vec<String>,
    pub stems: Vec<Stereo>,
    /// e.g. "CUDA" or "CPU (48 threads)"; "cache" when loaded from disk.
    pub device: String,
    pub seconds: f32,
}

const STEM_MAGIC: &[u8; 8] = b"ATMSTM01";

fn cache_path(hash: &str, plan: &SepPlan, model: &InstalledModel) -> Option<PathBuf> {
    let key = format!("{}-{}-s{}-o{:.0}", plan.model, model.fingerprint(), plan.shifts, plan.overlap * 100.0);
    ingest::cache_dir().map(|d| d.join(hash).join("stems").join(key))
}

fn write_stem(path: &Path, s: &Stereo) -> std::io::Result<()> {
    let tmp = ingest::unique_tmp(path);
    let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    f.write_all(STEM_MAGIC)?;
    f.write_all(&s.rate.to_le_bytes())?;
    f.write_all(&(s.len() as u32).to_le_bytes())?;
    for i in 0..s.len() {
        f.write_all(&s.l[i].to_le_bytes())?;
        f.write_all(&s.r[i].to_le_bytes())?;
    }
    f.flush()?;
    drop(f);
    std::fs::rename(tmp, path)
}

fn read_stem(path: &Path) -> Option<Stereo> {
    let mut bytes = vec![];
    std::fs::File::open(path).ok()?.read_to_end(&mut bytes).ok()?;
    if bytes.len() < 16 || &bytes[..8] != STEM_MAGIC {
        return None;
    }
    let rate = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let n = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    if bytes.len() != 16 + n * 8 {
        return None;
    }
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for f in bytes[16..].as_chunks::<8>().0 {
        l.push(f32::from_le_bytes([f[0], f[1], f[2], f[3]]));
        r.push(f32::from_le_bytes([f[4], f[5], f[6], f[7]]));
    }
    Some(Stereo { rate, l, r })
}

/// Load cached stems for `hash` + `plan`, if present.
pub fn cached(hash: &str, plan: &SepPlan) -> Option<StemSet> {
    let model = installed(&plan.model)?;
    let dir = cache_path(hash, plan, &model)?;
    let stems: Option<Vec<Stereo>> = model.sources.iter().map(|n| read_stem(&dir.join(format!("{n}.f32")))).collect();
    let stems = stems?;
    Some(StemSet { model: model.id.clone(), plan: plan.clone(), rate: model.rate(), names: model.sources.clone(), stems, device: "cache".into(), seconds: 0.0 })
}

/// One separation at a time in this process: the Studio's preview and the render queue would
/// otherwise fight over the GPU, or separate the same song twice.
static SEPARATING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// The stage shown while another song is being separated.
pub const WAITING: &str = "Waiting for another separation";

/// Separate the song at `path` (decoded at the model's rate, cached), or load cached stems.
pub fn separate_cached(path: &Path, hash: &str, duration_s: f64, plan: &SepPlan, device: Device, progress: &Progress) -> Result<StemSet> {
    if let Some(s) = cached(hash, plan) {
        return Ok(s);
    }
    progress.stage(WAITING);
    let _turn = loop {
        if let Some(g) = SEPARATING.try_lock_for(std::time::Duration::from_millis(100)) {
            break g;
        }
        progress.check()?;
    };
    // The one we waited for may have been this song.
    if let Some(s) = cached(hash, plan) {
        return Ok(s);
    }
    let model = installed(&plan.model).with_context(|| format!("model `{}` is not installed: {}", plan.model, install_hint(&plan.model)))?;
    let audio = ingest::load_stereo(path, hash, model.rate(), duration_s, progress)?;
    progress.check()?;
    let t0 = std::time::Instant::now();
    progress.stage(format!("Loading {}", plan.model));
    let net = demucs::Demucs::load(&model, device)?;
    let stems = net.separate(&audio, plan.shifts, plan.overlap, 0x5EED_0001, progress)?;
    let seconds = t0.elapsed().as_secs_f32();
    if let Some(dir) = cache_path(hash, plan, &model) {
        let res = std::fs::create_dir_all(&dir).and_then(|_| {
            for (n, s) in model.sources.iter().zip(&stems) {
                write_stem(&dir.join(format!("{n}.f32")), s)?;
            }
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!("could not write the stem cache: {e}");
        }
    }
    Ok(StemSet { model: model.id.clone(), plan: plan.clone(), rate: model.rate(), names: model.sources.clone(), stems, device: net.device_name(), seconds })
}

/// sha256 of a file (hex).
pub fn sha256_file(path: &Path) -> Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Verify an ONNX file against its recorded sha256, once per (size, mtime): a `.verified` stamp
/// next to it records the last good check.
pub fn verify(path: &Path, sha256: &str) -> Result<()> {
    let meta = std::fs::metadata(path).with_context(|| format!("{} missing", path.display()))?;
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let stamp_text = format!("{sha256} {} {mtime}", meta.len());
    let stamp = path.with_extension("onnx.verified");
    if std::fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == stamp_text) {
        return Ok(());
    }
    let got = sha256_file(path)?;
    if got != sha256 {
        bail!("{}: sha256 {got} does not match model.json ({sha256}); re-run the export", path.display());
    }
    let _ = std::fs::write(stamp, stamp_text);
    Ok(())
}
