//! Source quality assessment (DESIGN §6) and the waveform overview for the timeline.
//! These checks matter more with horn tweeters: separation and codec artifacts are revealed.

use atmosify_dsp::loudness;
use atmosify_dsp::stft::Complex32;
use rayon::prelude::*;
use realfft_shim::spectrum_db;
use serde::{Deserialize, Serialize};

use crate::ingest::{Probe, Stereo};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    Info,
    Warn,
    Strong,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SourceQa {
    pub lossless: bool,
    pub integrated_lufs: f32,
    pub lra: f32,
    pub true_peak_db: f32,
    pub correlation: f32,
    /// Estimated highest frequency with content (Hz).
    pub cutoff_hz: f32,
    pub clipped_runs: usize,
    pub findings: Vec<Finding>,
}

mod realfft_shim {
    use super::*;
    use realfft::RealFftPlanner;

    /// Average power spectrum (dB) of the mono mix over up to 400 frames of 8192.
    pub fn spectrum_db(x: &Stereo) -> (Vec<f32>, f32) {
        let n = 8192;
        let len = x.len();
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let frames = (len / n).min(400);
        if frames == 0 {
            return (vec![], x.rate as f32 / n as f32);
        }
        let step = len / frames;
        let win: Vec<f32> = (0..n).map(|k| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * k as f32 / n as f32).cos()).collect();
        let acc = (0..frames)
            .into_par_iter()
            .map(|f| {
                let s = f * step;
                let mut buf: Vec<f32> = (0..n).map(|k| 0.5 * (x.l[s + k] + x.r[s + k]) * win[k]).collect();
                let mut out = vec![Complex32::new(0.0, 0.0); n / 2 + 1];
                fft.process(&mut buf, &mut out).ok();
                out.iter().map(|c| c.norm_sqr() as f64).collect::<Vec<f64>>()
            })
            .reduce(|| vec![0f64; n / 2 + 1], |a, b| a.iter().zip(&b).map(|(x, y)| x + y).collect());
        (acc.iter().map(|p| (10.0 * (p / frames as f64 + 1e-30).log10()) as f32).collect(), x.rate as f32 / n as f32)
    }
}

pub fn assess(audio: &Stereo, probe: &Probe) -> SourceQa {
    let mut f = vec![];
    let lossless = probe.lossless();
    let lr = loudness::measure(&[&audio.l, &audio.r], &[1.0, 1.0], audio.rate);
    let tp = loudness::true_peak_multi(&[&audio.l, &audio.r]);
    let true_peak_db = 20.0 * tp.max(1e-9).log10();
    let correlation = atmosify_dsp::correlation(&audio.l, &audio.r);

    // Spectral cutoff: highest bin within 60 dB of the 2–8 kHz average, then look for a brick wall.
    let (spec, hz) = spectrum_db(audio);
    let mut cutoff_hz = audio.rate as f32 / 2.0;
    if !spec.is_empty() {
        let band = |a: f32, b: f32| -> f32 {
            let (i0, i1) = ((a / hz) as usize, ((b / hz) as usize).min(spec.len() - 1));
            spec[i0..=i1].iter().sum::<f32>() / (i1 - i0 + 1) as f32
        };
        let reference = band(2000.0, 8000.0);
        let smooth: Vec<f32> = (0..spec.len()).map(|i| {
            let (a, b) = (i.saturating_sub(4), (i + 5).min(spec.len()));
            spec[a..b].iter().sum::<f32>() / (b - a) as f32
        }).collect();
        if let Some(i) = smooth.iter().rposition(|&v| v > reference - 60.0) {
            cutoff_hz = i as f32 * hz;
            let below = smooth[i.saturating_sub((600.0 / hz) as usize)];
            let above = smooth[(i + (600.0 / hz) as usize).min(smooth.len() - 1)];
            let src_nyq = probe.sample_rate.max(1) as f32 / 2.0;
            let steep = below - above > 25.0;
            if lossless && steep && cutoff_hz < (0.93 * src_nyq).min(20_500.0) {
                f.push(Finding {
                    severity: Severity::Warn,
                    title: format!("Possible fake lossless (brick-wall at {:.1} kHz)", cutoff_hz / 1000.0),
                    detail: "A lossless file with a lossy codec's cutoff was probably transcoded from MP3/AAC. Ambience extraction will amplify its artifacts.".into(),
                });
            }
        }
    }

    if !lossless {
        let kbps = probe.bit_rate.map(|b| b / 1000).unwrap_or(0);
        let low = kbps > 0 && kbps < 256;
        f.push(Finding {
            severity: if low { Severity::Strong } else { Severity::Warn },
            title: format!("Lossy source ({}{})", probe.codec.to_uppercase(), if kbps > 0 { format!(", {kbps} kb/s") } else { String::new() }),
            detail: "Joint-stereo coding quantises the side signal hard, and ambience extraction amplifies it. Prefer lossless; keep Ambience and Height air conservative.".into(),
        });
    }
    if probe.profile.as_deref().is_some_and(|p| p.contains("HE-AACv2") || p.contains("HE-AAC v2")) {
        f.push(Finding {
            severity: Severity::Strong,
            title: "HE-AAC v2 (parametric stereo)".into(),
            detail: "The stereo image is synthetic. Spatial decomposition has little real information; prefer stem-based placement (Phase 2).".into(),
        });
    }
    if correlation > 0.98 {
        f.push(Finding {
            severity: Severity::Warn,
            title: format!("Near-mono (correlation {correlation:.3})"),
            detail: "Nothing for spatial decomposition to work with: azimuth warp and ambience will do little. Stems (Phase 2) are the way in.".into(),
        });
    }
    // Clipping: runs of ≥ 3 consecutive samples at the peak.
    let peak = atmosify_dsp::peak(&audio.l).max(atmosify_dsp::peak(&audio.r));
    let clipped_runs = if peak >= 0.98 {
        [&audio.l, &audio.r]
            .par_iter()
            .map(|c| {
                let mut runs = 0;
                let mut run = 0;
                for v in c.iter() {
                    if v.abs() >= peak * 0.9995 {
                        run += 1;
                        if run == 3 {
                            runs += 1;
                        }
                    } else {
                        run = 0;
                    }
                }
                runs
            })
            .sum()
    } else {
        0
    };
    let plr = true_peak_db - lr.integrated;
    if clipped_runs > 50 || (lr.integrated > -10.0 && plr < 9.0) {
        f.push(Finding {
            severity: Severity::Warn,
            title: if clipped_runs > 50 { format!("Clipped master ({clipped_runs} clipped runs)") } else { format!("Loudness-war master (PLR {plr:.1} dB)") },
            detail: "Harshness multiplies across 8–16 speakers. Consider Max Faithful or lower Height air.".into(),
        });
    }
    if f.is_empty() {
        f.push(Finding { severity: Severity::Info, title: "Source looks clean".into(), detail: String::new() });
    }
    SourceQa { lossless, integrated_lufs: lr.integrated, lra: lr.lra, true_peak_db, correlation, cutoff_hz, clipped_runs, findings: f }
}

/// Min/max/RMS per bucket of the mono mix, for drawing the waveform.
#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub min: Vec<f32>,
    pub max: Vec<f32>,
    pub rms: Vec<f32>,
}

pub fn overview(audio: &Stereo, buckets: usize) -> Overview {
    let len = audio.len();
    let buckets = buckets.min(len.max(1));
    let per = (len / buckets.max(1)).max(1);
    let rows: Vec<(f32, f32, f32)> = (0..buckets)
        .into_par_iter()
        .map(|b| {
            let s = b * per;
            let e = ((b + 1) * per).min(len);
            let (mut lo, mut hi, mut sq) = (0f32, 0f32, 0f64);
            for i in s..e {
                let v = 0.5 * (audio.l[i] + audio.r[i]);
                lo = lo.min(v);
                hi = hi.max(v);
                sq += (v * v) as f64;
            }
            (lo, hi, (sq / (e - s).max(1) as f64).sqrt() as f32)
        })
        .collect();
    Overview { min: rows.iter().map(|r| r.0).collect(), max: rows.iter().map(|r| r.1).collect(), rms: rows.iter().map(|r| r.2).collect() }
}
