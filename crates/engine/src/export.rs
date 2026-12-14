//! Export (DESIGN §13): channel renders to FLAC (≤ 8 ch) or WAV (any), with tags and cover art
//! carried over, plus the `*.atmosify.json` provenance sidecar so any render can be reproduced.
//!
//! Container rule: FLAC for ≤ 8 channels, WAV (WAVE_FORMAT_EXTENSIBLE with a channel mask)
//! above that. 5.1.2-RH is written as an ordinary 7.1 file whose backs are the rear heights.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use atmosify_core::project::Provenance;
use atmosify_core::{APP_NAME, EngineKind, Layout, ParamValues, RoomProfile, VERSION, Value};
use atmosify_dsp::XorShift;

use crate::progress::Progress;
use crate::session::{self, SceneEdits, Target, Track};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFormat {
    Flac,
    Wav,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bits {
    S16,
    S24,
    F32,
}

impl Bits {
    pub fn from_u8(b: u8) -> Bits {
        match b {
            16 => Bits::S16,
            32 => Bits::F32,
            _ => Bits::S24,
        }
    }
    pub fn n(self) -> u8 {
        match self {
            Bits::S16 => 16,
            Bits::S24 => 24,
            Bits::F32 => 32,
        }
    }
}

/// Write planar `chans` (file order) as WAVE_FORMAT_EXTENSIBLE with `mask`, dithered (TPDF)
/// when ≤ 24-bit.
pub fn write_wav(path: &Path, chans: &[&[f32]], rate: u32, bits: Bits, mask: u32) -> Result<()> {
    let n_ch = chans.len() as u16;
    let frames = chans.first().map_or(0, |c| c.len());
    let (bps, fmt_guid_tag): (u16, u16) = match bits {
        Bits::S16 => (16, 1),
        Bits::S24 => (24, 1),
        Bits::F32 => (32, 3),
    };
    let block = n_ch as u32 * bps as u32 / 8;
    let data_len = frames as u64 * block as u64;
    if data_len + 72 > u32::MAX as u64 {
        bail!("render exceeds 4 GiB: RF64 output is not implemented yet");
    }
    let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?);
    w.write_all(b"RIFF")?;
    w.write_all(&((data_len + 60) as u32).to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&40u32.to_le_bytes())?;
    w.write_all(&0xFFFEu16.to_le_bytes())?;
    w.write_all(&n_ch.to_le_bytes())?;
    w.write_all(&rate.to_le_bytes())?;
    w.write_all(&(rate * block).to_le_bytes())?;
    w.write_all(&(block as u16).to_le_bytes())?;
    w.write_all(&bps.to_le_bytes())?;
    w.write_all(&22u16.to_le_bytes())?;
    w.write_all(&bps.to_le_bytes())?; // valid bits
    w.write_all(&mask.to_le_bytes())?;
    // KSDATAFORMAT_SUBTYPE_{PCM,IEEE_FLOAT}: tag + 0000-0010-8000-00aa00389b71
    w.write_all(&fmt_guid_tag.to_le_bytes())?;
    w.write_all(&[0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71])?;
    w.write_all(b"data")?;
    w.write_all(&(data_len as u32).to_le_bytes())?;
    let mut rng = XorShift::new(0xD17);
    let scale = match bits {
        Bits::S16 => 32_768.0f32,
        _ => 8_388_608.0,
    };
    for i in 0..frames {
        for c in chans {
            let v = c[i];
            match bits {
                Bits::F32 => w.write_all(&v.to_le_bytes())?,
                Bits::S16 | Bits::S24 => {
                    let q = (v * scale + rng.tpdf()).round().clamp(-scale, scale - 1.0) as i32;
                    if bits == Bits::S16 {
                        w.write_all(&(q as i16).to_le_bytes())?;
                    } else {
                        w.write_all(&q.to_le_bytes()[..3])?;
                    }
                }
            }
        }
    }
    w.flush()?;
    Ok(())
}

/// Encode a WAV to FLAC with ffmpeg, copying tags (and cover art when possible) from `source`.
pub fn wav_to_flac(wav: &Path, source: &Path, out: &Path, with_cover: bool) -> Result<()> {
    let run = |cover: bool| -> Result<std::process::Output> {
        let mut c = Command::new("ffmpeg");
        c.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(wav).arg("-i").arg(source);
        c.args(["-map", "0:a", "-map_metadata", "1"]);
        if cover {
            c.args(["-map", "1:v?", "-c:v", "copy", "-disposition:v", "attached_pic"]);
        }
        c.args(["-c:a", "flac", "-compression_level", "8"]).arg(out);
        Ok(c.output()?)
    };
    let o = run(with_cover)?;
    if o.status.success() {
        return Ok(());
    }
    if with_cover {
        let o2 = run(false)?;
        if o2.status.success() {
            tracing::warn!("cover art not copied: {}", String::from_utf8_lossy(&o.stderr).trim());
            return Ok(());
        }
    }
    bail!("ffmpeg FLAC encode failed: {}", String::from_utf8_lossy(&o.stderr).trim())
}

pub struct ExportOptions {
    /// Layout ids, plus `binaural` and `stereo` (Original, remastered).
    pub targets: Vec<String>,
    pub format: FileFormat,
    pub bits: Bits,
    pub out_dir: PathBuf,
    pub room: RoomProfile,
    pub preset_name: String,
    pub edits: SceneEdits,
}

/// Model ids (+ export fingerprint) behind a render, for the provenance sidecar.
fn stem_models(track: &Track, p: &ParamValues) -> Vec<String> {
    if !track.uses_stems(p) {
        return vec![];
    }
    track
        .stem_data()
        .map(|d| {
            let fp = crate::separate::installed(&d.model).map(|m| m.fingerprint()).unwrap_or_default();
            vec![format!("{}@{fp}", d.model)]
        })
        .unwrap_or_default()
}

fn safe_name(s: &str) -> String {
    s.chars().map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect()
}

/// Render and write every target. Returns the written files.
pub fn export(track: &Track, params: &ParamValues, engine: EngineKind, opts: &ExportOptions, progress: &Progress) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(&opts.out_dir)?;
    let mut written = vec![];
    let base = safe_name(&track.display_name());
    for id in &opts.targets {
        progress.check()?;
        let (target, label, mut p) = match id.to_ascii_lowercase().as_str() {
            "stereo" | "2.0-original" => (Target::Speakers(Layout::builtin("2.0").unwrap()), "Stereo".to_string(), {
                // "Original (remastered)": the identity render plus the remaster stage.
                let mut q = params.clone();
                q.set("immersion", Value::Num(0.0));
                q
            }),
            other => {
                let t = Target::from_id(other).with_context(|| format!("unknown export target `{other}`"))?;
                let n = t.name();
                (t, n, params.clone())
            }
        };
        p.sanitize();
        let r = session::render_for(track, &p, engine, &target, &opts.room, &opts.edits, progress)?;
        progress.stage(format!("Writing {label}"));
        let layout = &r.out_layout;
        let (order, mask) = layout.wav_order().unwrap_or_else(|| ((0..layout.channels()).collect(), 0));
        let file_chans: Vec<&[f32]> = order.iter().map(|&i| r.b[i].as_slice()).collect();
        let channel_order: Vec<String> = order.iter().map(|&i| layout.speakers[i].label.clone()).collect();
        let format = if layout.channels() > 8 || mask == 0 { FileFormat::Wav } else { opts.format };
        let stem = format!("{base} [{label}]");
        let out = opts.out_dir.join(format!("{stem}.{}", if format == FileFormat::Flac { "flac" } else { "wav" }));
        match format {
            FileFormat::Wav => write_wav(&out, &file_chans, track.rate(), opts.bits, mask)?,
            FileFormat::Flac => {
                let bits = if opts.bits == Bits::F32 { Bits::S24 } else { opts.bits };
                let tmp = opts.out_dir.join(format!(".{stem}.tmp.wav"));
                write_wav(&tmp, &file_chans, track.rate(), bits, mask)?;
                let res = wav_to_flac(&tmp, &track.path, &out, track.probe.has_cover);
                let _ = std::fs::remove_file(&tmp);
                res?;
            }
        }
        let models = stem_models(track, &p);
        let separation = track.uses_stems(&p).then(|| track.stem_data()).flatten().map(|d| {
            format!("{} · character {:.0}%", d.plan.describe(), p.f("separation_character") * 100.0)
        });
        let prov = Provenance {
            app: APP_NAME.into(),
            version: VERSION.into(),
            input: track.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            input_hash: track.hash.clone(),
            preset: opts.preset_name.clone(),
            engine: format!("{engine:?}"),
            params: p,
            layout: label.clone(),
            channel_order,
            room: opts.room.id.clone(),
            rate: track.rate(),
            bits: opts.bits.n(),
            integrated_lufs: r.report.b_lufs,
            true_peak_dbtp: r.report.b_true_peak_db,
            models,
            separation,
            layers: opts.edits.overrides.clone(),
        };
        let side = out.with_extension("atmosify.json");
        std::fs::write(&side, serde_json::to_string_pretty(&prov)?)?;
        written.push(out);
    }
    Ok(written)
}
