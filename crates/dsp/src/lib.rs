//! Atmosify DSP building blocks (DESIGN §12.2): STFT engine, filters, decorrelators,
//! loudness/true peak, dynamics, dither, test-signal generators and the binaural virtualizer.
//!
//! Everything here is deterministic (fixed seeds) and works on planar `f32` buffers.

pub mod binaural;
pub mod biquad;
pub mod decorr;
pub mod dynamics;
pub mod loudness;
pub mod rng;
pub mod stft;

pub use biquad::{Biquad, Chain};
pub use rng::XorShift;

/// Pink noise (Paul Kellet's refined filter), deterministic per seed, unit-ish RMS ≈ 0.1.
pub fn pink_noise(len: usize, seed: u32) -> Vec<f32> {
    let mut rng = XorShift::new(seed);
    let (mut b0, mut b1, mut b2, mut b3, mut b4, mut b5, mut b6) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    (0..len)
        .map(|_| {
            let w = rng.uniform() * 2.0 - 1.0;
            b0 = 0.99886 * b0 + w * 0.0555179;
            b1 = 0.99332 * b1 + w * 0.0750759;
            b2 = 0.96900 * b2 + w * 0.153_852;
            b3 = 0.86650 * b3 + w * 0.3104856;
            b4 = 0.55000 * b4 + w * 0.5329522;
            b5 = -0.7616 * b5 - w * 0.0168980;
            let y = b0 + b1 + b2 + b3 + b4 + b5 + b6 + w * 0.5362;
            b6 = w * 0.115926;
            y * 0.11
        })
        .collect()
}

/// Power floor for envelope ratios (≈ −200 dBFS).
pub(crate) fn biquad_floor() -> f32 {
    1e-20
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64).sqrt() as f32
}

pub fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0f32, |m, v| m.max(v.abs()))
}

/// Pearson correlation of two channels.
pub fn correlation(a: &[f32], b: &[f32]) -> f32 {
    let (mut ab, mut aa, mut bb) = (0f64, 0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64, *y as f64);
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa <= 1e-20 || bb <= 1e-20 { 0.0 } else { (ab / (aa * bb).sqrt()) as f32 }
}

/// Quantize to `bits` with TPDF dither, returning integer samples scaled to `bits`.
pub fn quantize_tpdf(x: &[f32], bits: u32, rng: &mut XorShift) -> Vec<i32> {
    let scale = (1i64 << (bits - 1)) as f32;
    let (lo, hi) = (-scale, scale - 1.0);
    x.iter().map(|v| (v * scale + rng.tpdf()).round().clamp(lo, hi) as i32).collect()
}
