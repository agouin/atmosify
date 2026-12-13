//! Headphone virtualizer: renders each virtual speaker through a **spherical-head model**
//! (Woodworth ITD + Brown–Duda one-pole head shadow, a mild rear pinna shadow).
//!
//! This is a placeholder for the SOFA-HRIR convolution renderer of DESIGN §11 (SADIE II /
//! KEMAR): it localises left/right/front/back plausibly but has no real elevation cues.

use std::f32::consts::PI;

use rayon::prelude::*;

use crate::biquad::{Biquad, Chain};

const HEAD_RADIUS: f32 = 0.0875;
const SPEED_OF_SOUND: f32 = 343.0;

pub struct VirtualSpeaker {
    /// Degrees, positive = right.
    pub azimuth: f32,
    pub elevation: f32,
    pub lfe: bool,
}

/// One-pole/one-zero head-shadow filter (Brown & Duda 1998), bilinear-transformed.
/// `theta` = angle between the source and the ear axis (0 = straight at the ear).
fn head_shadow(rate: u32, theta: f32) -> Biquad {
    let w0 = SPEED_OF_SOUND / HEAD_RADIUS; // rad/s
    let alpha = 1.05 + 0.95 * (theta * 180.0 / 150.0 * PI / 180.0).cos();
    let t = 1.0 / rate as f32;
    // H(s) = (alpha s + 2 w0) / (s + 2 w0), bilinear s = 2/T (1 − z⁻¹)/(1 + z⁻¹)
    let k = 2.0 / t;
    let (b0, b1) = (alpha * k + 2.0 * w0, -alpha * k + 2.0 * w0);
    let (a0, a1) = (k + 2.0 * w0, -k + 2.0 * w0);
    Biquad::from_coeffs([b0 as f64, b1 as f64, 0.0], [a0 as f64, a1 as f64, 0.0])
}

/// Render planar multichannel `chans` (one per virtual speaker) to binaural stereo.
pub fn render(chans: &[&[f32]], speakers: &[VirtualSpeaker], rate: u32) -> [Vec<f32>; 2] {
    let len = chans.first().map_or(0, |c| c.len());
    let parts: Vec<[Vec<f32>; 2]> = chans
        .par_iter()
        .zip(speakers.par_iter())
        .map(|(x, s)| {
            let az = s.azimuth.to_radians();
            let el = s.elevation.to_radians();
            // Lateral angle (interaural-polar coordinates).
            let lat = (az.sin() * el.cos()).clamp(-1.0, 1.0).asin();
            // Woodworth ITD; the far ear is delayed.
            let itd = HEAD_RADIUS / SPEED_OF_SOUND * (lat.abs() + lat.abs().sin());
            let d = itd * rate as f32;
            let rear = az.cos() < 0.0;
            let mut out = [vec![0f32; len], vec![0f32; len]];
            for (ear, o) in out.iter_mut().enumerate() {
                let ear_dir = if ear == 0 { -PI / 2.0 } else { PI / 2.0 };
                if s.lfe {
                    o.copy_from_slice(x);
                    continue;
                }
                // Angle between source and this ear's axis.
                let theta = (lat - ear_dir).abs();
                let mut f = Chain(vec![head_shadow(rate, theta)]);
                if rear {
                    f.push(Biquad::high_shelf(rate as f32, 4000.0, -3.0));
                }
                if el > 0.2 {
                    // A gentle "up" cue: slight 7–8 kHz emphasis.
                    f.push(Biquad::peaking(rate as f32, 7500.0, 1.2, 2.0));
                }
                let far = (ear == 0 && lat > 0.0) || (ear == 1 && lat < 0.0);
                let delay = if far { d } else { 0.0 };
                let (di, frac) = (delay.floor() as usize, delay.fract());
                for t in 0..len {
                    let a = if t >= di { x[t - di] } else { 0.0 };
                    let b = if t > di { x[t - di - 1] } else { 0.0 };
                    o[t] = f.process(a * (1.0 - frac) + b * frac);
                }
            }
            out
        })
        .collect();
    let mut l = vec![0f32; len];
    let mut r = vec![0f32; len];
    for [pl, pr] in parts {
        l.iter_mut().zip(&pl).for_each(|(a, b)| *a += b);
        r.iter_mut().zip(&pr).for_each(|(a, b)| *a += b);
    }
    [l, r]
}
