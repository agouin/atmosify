//! Test signals (DESIGN §16.2): channel-ID pink noise per layout, an object fly-around.
//! Played through the same output path as music, they verify every channel mapping end to end.

use atmosify_core::{Layout, Vec3};
use atmosify_dsp::pink_noise;

use crate::panner::Panner;

pub struct TestSignal {
    pub chans: Vec<Vec<f32>>,
    /// (start seconds, label)
    pub schedule: Vec<(f32, String)>,
}

fn fade(x: &mut [f32], rate: u32) {
    let n = ((rate as f32 * 0.05) as usize).min(x.len() / 2);
    for i in 0..n {
        let g = i as f32 / n as f32;
        x[i] *= g;
        let j = x.len() - 1 - i;
        x[j] *= g;
    }
}

/// Sequential pink noise, `secs` per channel at `level_db` dBFS RMS, after `lead` s of silence.
pub fn channel_id(layout: &Layout, rate: u32, level_db: f32, lead: f32, secs: f32, gap: f32) -> TestSignal {
    let n_ch = layout.channels();
    let seg = (secs * rate as f32) as usize;
    let step = ((secs + gap) * rate as f32) as usize;
    let start = (lead * rate as f32) as usize;
    let total = start + n_ch * step + rate as usize;
    let mut chans = vec![vec![0f32; total]; n_ch];
    let mut noise = pink_noise(seg, 7);
    let r = atmosify_dsp::rms(&noise).max(1e-9);
    let g = 10f32.powf(level_db / 20.0) / r;
    noise.iter_mut().for_each(|v| *v *= g);
    fade(&mut noise, rate);
    let mut schedule = vec![];
    for (c, s) in layout.speakers.iter().enumerate() {
        let t0 = start + c * step;
        chans[c][t0..t0 + seg].copy_from_slice(&noise);
        schedule.push((t0 as f32 / rate as f32, format!("{} ({})", s.name, s.label)));
    }
    TestSignal { chans, schedule }
}

/// An object circling at ear level, then rising to the heights, then front → back overhead.
pub fn fly_around(layout: &Layout, rate: u32, level_db: f32, secs: f32) -> TestSignal {
    let n = (secs * rate as f32) as usize;
    let panner = Panner::new(layout);
    let mut noise = pink_noise(n, 11);
    let r = atmosify_dsp::rms(&noise).max(1e-9);
    let g = 10f32.powf(level_db / 20.0) / r;
    noise.iter_mut().for_each(|v| *v *= g);
    let mut chans = vec![vec![0f32; n]; layout.channels()];
    let block = rate as usize / 100;
    let mut gains = vec![0f32; layout.channels()];
    for b0 in (0..n).step_by(block) {
        let u = b0 as f32 / n as f32;
        let pos = if u < 0.5 {
            let a = u * 2.0 * std::f32::consts::TAU;
            let (x, y) = atmosify_core::geom::azimuth_to_xy(a.to_degrees() - 180.0);
            Vec3::new(x, -y, 0.0)
        } else if u < 0.75 {
            let t = (u - 0.5) * 4.0;
            Vec3::new(0.0, 1.0, t)
        } else {
            let t = (u - 0.75) * 4.0;
            Vec3::new(0.0, 1.0 - 2.0 * t, 1.0)
        };
        panner.gains(pos, 0.0, &mut gains);
        for t in b0..(b0 + block).min(n) {
            for (c, g) in gains.iter().enumerate() {
                chans[c][t] = noise[t] * g;
            }
        }
    }
    TestSignal { chans, schedule: vec![(0.0, "ear-level circle".into()), (secs * 0.5, "rise to the heights".into()), (secs * 0.75, "front → back overhead".into())] }
}
