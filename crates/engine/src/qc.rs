//! QC report (DESIGN §16.1): loudness, true peak, per-channel levels, NaN/clipping/DC,
//! inter-channel correlation flags, energy per speaker group.

use atmosify_core::Layout;
use atmosify_dsp::loudness;
use atmosify_dsp::{Chain, correlation};
use rayon::prelude::*;
use serde::Serialize;

use crate::render;

#[derive(Clone, Debug, Serialize)]
pub struct ChannelQc {
    pub label: String,
    pub rms_db: f32,
    pub peak_db: f32,
    pub true_peak_db: f32,
    pub dc: f32,
    pub nan: usize,
    pub clipped: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct QcReport {
    pub layout: String,
    pub integrated_lufs: f32,
    pub lra: f32,
    pub true_peak_db: f32,
    pub channels: Vec<ChannelQc>,
    /// Share of energy per group (front, center, surround, height, lfe), in %.
    pub energy: Vec<(String, f32)>,
    pub flags: Vec<String>,
}

fn group(label: &str, layout: &Layout) -> &'static str {
    let s = &layout.speakers[layout.index_of(label).unwrap()];
    if s.lfe {
        "lfe"
    } else if s.is_height() {
        "height"
    } else if label == "C" {
        "center"
    } else if s.pos.y > 0.4 {
        "front"
    } else {
        "surround"
    }
}

pub fn report(chans: &[Vec<f32>], layout: &Layout, rate: u32) -> QcReport {
    let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
    let lr = loudness::measure(&refs, &render::weights(layout), rate);
    let channels: Vec<ChannelQc> = chans
        .par_iter()
        .zip(layout.speakers.par_iter())
        .map(|(c, s)| {
            let nan = c.iter().filter(|v| !v.is_finite()).count();
            let clipped = c.iter().filter(|v| v.abs() >= 1.0).count();
            let dc = c.iter().map(|v| *v as f64).sum::<f64>() / c.len().max(1) as f64;
            ChannelQc {
                label: s.label.clone(),
                rms_db: 20.0 * atmosify_dsp::rms(c).max(1e-9).log10(),
                peak_db: 20.0 * atmosify_dsp::peak(c).max(1e-9).log10(),
                true_peak_db: 20.0 * loudness::true_peak(c).max(1e-9).log10(),
                dc: dc as f32,
                nan,
                clipped,
            }
        })
        .collect();
    let tp = channels.iter().map(|c| c.true_peak_db).fold(-240.0f32, f32::max);
    let mut energy: Vec<(String, f32)> = vec![];
    let total: f64 = chans.iter().map(|c| c.iter().map(|v| (*v as f64).powi(2)).sum::<f64>()).sum::<f64>().max(1e-30);
    for g in ["front", "center", "surround", "height", "lfe"] {
        let e: f64 = layout
            .speakers
            .iter()
            .enumerate()
            .filter(|(_, s)| group(&s.label, layout) == g)
            .map(|(i, _)| chans[i].iter().map(|v| (*v as f64).powi(2)).sum::<f64>())
            .sum();
        if layout.speakers.iter().any(|s| group(&s.label, layout) == g) {
            energy.push((g.to_string(), (100.0 * e / total) as f32));
        }
    }
    let mut flags = vec![];
    for c in &channels {
        if c.nan > 0 {
            flags.push(format!("{}: {} NaN/inf samples", c.label, c.nan));
        }
        if c.clipped > 0 {
            flags.push(format!("{}: {} clipped samples", c.label, c.clipped));
        }
        if c.dc.abs() > 1e-3 {
            flags.push(format!("{}: DC offset {:.4}", c.label, c.dc));
        }
    }
    // Combing check: front vs rear pairs correlated above 1 kHz (ρ > 0.95), phasiness (ρ < −0.3).
    let hp = |x: &[f32]| -> Vec<f32> {
        let mut v = x.to_vec();
        Chain::lr4_highpass(rate as f32, 1000.0).process_buf(&mut v);
        v
    };
    for (a, b) in [("L", "Ls"), ("R", "Rs"), ("L", "Lrh"), ("R", "Rrh"), ("L", "Lss"), ("R", "Rss"), ("L", "R")] {
        if let (Some(i), Some(j)) = (layout.index_of(a), layout.index_of(b)) {
            if atmosify_dsp::rms(&chans[j]) < 1e-5 || atmosify_dsp::rms(&chans[i]) < 1e-5 {
                continue;
            }
            let rho = correlation(&hp(&chans[i]), &hp(&chans[j]));
            if (a != "L" || b != "R")
                && rho > 0.95 {
                    flags.push(format!("{a}/{b}: correlation {rho:.2} above 1 kHz (combing risk)"));
                }
            if rho < -0.3 {
                flags.push(format!("{a}/{b}: correlation {rho:.2} (phasiness)"));
            }
        }
    }
    QcReport { layout: layout.name.clone(), integrated_lufs: lr.integrated, lra: lr.lra, true_peak_db: tp, channels, energy, flags }
}
