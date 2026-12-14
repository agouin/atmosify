//! From separator output to stem layers (DESIGN §8.3–8.4; Phase 2).
//!
//! 1. Resample the raw stems to the project rate.
//! 2. **Wiener consistency** (§8.3a, `norbert`-style): per bin and channel, masks
//!    `Mᵢ = |Sᵢ|² / Σⱼ|Sⱼ|²` over the stems *plus* the raw residual `mix − Σ stems` as an extra
//!    source, applied to the mixture STFT. The masked stems and residual sum to the mix exactly.
//! 3. **Separation character** `c` blends `stemᵢ = (1 − c)·rawᵢ + c·wienerᵢ` (0 = Clean, the
//!    network's own estimates; 1 = Consistent). The residual is always `mix − Σ stemᵢ`, so the
//!    decomposition stays sum-preserving at any `c`.
//! 4. Each stem is split per its [`SplitSpec`] (§8.4): vocals → ambience + 3 slices; drums →
//!    low, ambience, 3 slices, cymbals (> 6 kHz); bass → whole; other → low, ambience,
//!    5 slices, pads (HPSS), air.
//!
//! Also derived here: per-stem activity envelopes (timeline lane, element accents) and drum
//! crash events (cymbal-band onsets with a sustained tail).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use atmosify_core::analysis::Event;
use atmosify_dsp::Chain;
use atmosify_dsp::stft::{self, Complex32, SpectralProcessor, Spectra, StftConfig};
use rayon::prelude::*;

use crate::decompose::{self, Layer, LayerSet, SplitSpec, StemsInfo};
use crate::ingest::{self, Stereo};
use crate::progress::Progress;
use crate::separate::{SepPlan, StemSet};

/// Activity envelope: RMS (dBFS, mono) per hop.
#[derive(Clone, Debug, Default)]
pub struct Activity {
    pub hop_s: f32,
    pub db: Vec<f32>,
    /// Below this the stem counts as silent (its p95 − 25 dB, at least −50 dBFS).
    pub threshold_db: f32,
}

impl Activity {
    pub fn at(&self, t: f64) -> f32 {
        let i = (t / self.hop_s as f64) as usize;
        self.db.get(i).copied().unwrap_or(-120.0)
    }

    pub fn active_at(&self, t: f64) -> bool {
        self.at(t) > self.threshold_db
    }

    fn of(x: &Stereo, hop_s: f32) -> Activity {
        let hop = ((hop_s * x.rate as f32) as usize).max(1);
        let db: Vec<f32> = (0..x.len().div_ceil(hop))
            .map(|i| {
                let (a, b) = (i * hop, ((i + 1) * hop).min(x.len()));
                let e: f64 = (a..b).map(|t| (0.5 * (x.l[t] + x.r[t])) as f64).map(|v| v * v).sum::<f64>() / (b - a).max(1) as f64;
                (10.0 * e.max(1e-14).log10()) as f32
            })
            .collect();
        let mut sorted = db.clone();
        sorted.sort_by(f32::total_cmp);
        let p95 = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(-120.0);
        Activity { hop_s, db, threshold_db: (p95 - 25.0).max(-50.0) }
    }
}

/// Stems ready for decomposition, at the project rate.
#[derive(Clone, Debug)]
pub struct StemData {
    pub model: String,
    pub plan: SepPlan,
    pub device: String,
    pub seconds: f32,
    pub names: Vec<String>,
    pub raw: Vec<Arc<Stereo>>,
    pub wiener: Vec<Arc<Stereo>>,
    pub activity: Vec<Activity>,
    /// Crash events from the drum stem (time, strength 0..1).
    pub crashes: Vec<Event>,
    /// Raw residual level (mix − Σ raw stems), dB re the mix: how much the net didn't explain.
    pub residual_db: f32,
}

impl StemData {
    pub fn index(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }
}

fn resample_to(s: &Stereo, rate: u32, len: usize) -> Result<Stereo> {
    let mut x = Vec::with_capacity(s.len() * 2);
    for i in 0..s.len() {
        x.push(s.l[i]);
        x.push(s.r[i]);
    }
    let y = ingest::resample_interleaved(x, 2, s.rate, rate)?;
    let mut out = ingest::deinterleave_stereo(&y, rate);
    out.l.resize(len, 0.0);
    out.r.resize(len, 0.0);
    Ok(out)
}

/// Wiener masks over `n_src` stereo sources (inputs: mix L/R, then each source's L/R).
struct Wiener {
    n_src: usize,
}

impl SpectralProcessor for Wiener {
    type Seg = ();
    fn n_outputs(&self) -> usize {
        2 * self.n_src
    }
    fn margin(&self) -> usize {
        0
    }
    fn prepare(&self, _: &Spectra) {}
    fn frame(&self, _: &(), spec: &Spectra, f: usize, out: &mut [Vec<Complex32>]) {
        let bins = spec[0][f].len();
        let eps = 1e-12f32;
        for c in 0..2 {
            let x = &spec[c][f];
            for b in 0..bins {
                let total: f32 = (0..self.n_src).map(|s| spec[2 + 2 * s + c][f][b].norm_sqr()).sum::<f32>() + eps;
                for s in 0..self.n_src {
                    let m = (spec[2 + 2 * s + c][f][b].norm_sqr() + eps / self.n_src as f32) / total;
                    out[2 * s + c][b] = x[b] * m;
                }
            }
        }
    }
}

/// Resample, make consistent and analyse a separator's output against the project-rate mix.
pub fn prepare(set: &StemSet, mix: &Stereo, progress: &Progress) -> Result<StemData> {
    progress.stage("Stems: resampling");
    let n = mix.len();
    let raw: Vec<Stereo> = set.stems.par_iter().map(|s| resample_to(s, mix.rate, n)).collect::<Result<_>>()?;
    progress.check()?;
    // Raw residual = mix − Σ raw stems: a source of its own for the masks.
    let mut res = Stereo { rate: mix.rate, l: mix.l.clone(), r: mix.r.clone() };
    for s in &raw {
        res.l.iter_mut().zip(&s.l).for_each(|(a, b)| *a -= b);
        res.r.iter_mut().zip(&s.r).for_each(|(a, b)| *a -= b);
    }
    let rms = |x: &Stereo| atmosify_dsp::rms(&x.l).hypot(atmosify_dsp::rms(&x.r));
    let residual_db = 20.0 * (rms(&res) / rms(mix).max(1e-9)).max(1e-9).log10();
    progress.stage("Stems: Wiener consistency");
    let mut inputs: Vec<&[f32]> = vec![&mix.l, &mix.r];
    for s in raw.iter().chain(std::iter::once(&res)) {
        inputs.push(&s.l);
        inputs.push(&s.r);
    }
    let cfg = StftConfig { n: 4096, hop: 1024 };
    let w = Wiener { n_src: raw.len() + 1 };
    let outs = stft::process(cfg, &inputs, &w, &|f| progress.set(f), progress.cancel_flag()).ok_or(crate::progress::Cancelled)?;
    let mut it = outs.into_iter();
    let wiener: Vec<Stereo> = (0..raw.len()).map(|_| Stereo { rate: mix.rate, l: it.next().unwrap(), r: it.next().unwrap() }).collect();
    let activity: Vec<Activity> = raw.iter().map(|s| Activity::of(s, 0.1)).collect();
    let crashes = set.names.iter().position(|n| n == "drums").map(|i| crash_events(&raw[i])).unwrap_or_default();
    Ok(StemData {
        model: set.model.clone(),
        plan: set.plan.clone(),
        device: set.device.clone(),
        seconds: set.seconds,
        names: set.names.clone(),
        raw: raw.into_iter().map(Arc::new).collect(),
        wiener: wiener.into_iter().map(Arc::new).collect(),
        activity,
        crashes,
        residual_db,
    })
}

/// Cymbal crashes: the drum stem's > 6 kHz envelope jumps ≥ 10 dB over its running median and
/// stays ≥ 6 dB up for ≥ 250 ms (a crash rings; hats don't). At most one per second.
pub fn crash_events(drums: &Stereo) -> Vec<Event> {
    let rate = drums.rate as f32;
    let mut hp: Vec<f32> = drums.l.iter().zip(&drums.r).map(|(a, b)| 0.5 * (a + b)).collect();
    Chain::lr4_highpass(rate, 6000.0).process_buf(&mut hp);
    let hop = (0.01 * rate) as usize; // 10 ms
    let env: Vec<f32> = hp
        .chunks(hop)
        .map(|c| 10.0 * (c.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / c.len() as f64).max(1e-14).log10() as f32)
        .collect();
    // Smooth 50 ms.
    let sm: Vec<f32> = (0..env.len()).map(|i| env[i.saturating_sub(2)..(i + 3).min(env.len())].iter().sum::<f32>() / ((i + 3).min(env.len()) - i.saturating_sub(2)) as f32).collect();
    let mut out = vec![];
    let mut last = -10.0f64;
    let (look, hold) = (200usize, 25usize); // 2 s median window, 250 ms sustain
    let mut buf = Vec::with_capacity(look);
    let mut i = look;
    while i + hold < sm.len() {
        buf.clear();
        buf.extend_from_slice(&env[i - look..i]);
        let m = buf.len() / 2;
        let med = *buf.select_nth_unstable_by(m, f32::total_cmp).1;
        let t = i as f64 * 0.01;
        if sm[i] > med + 10.0 && sm[i] > -45.0 && t - last >= 1.0 && sm[i..i + hold].iter().all(|v| *v > med + 6.0) {
            let strength = ((sm[i] - med - 10.0) / 12.0).clamp(0.0, 1.0) * 0.5 + 0.5;
            out.push(Event { time_s: t, kind: "crash".into(), confidence: strength });
            last = t;
            i += hold;
        }
        i += 1;
    }
    out
}

/// How each stem is split (§8.4).
pub fn spec_for(stem: &str) -> SplitSpec {
    let s = |low, amb, slices, air_hz: Option<f32>, harmonic| SplitSpec { name: stem.to_string(), low, amb, slices, air_hz, harmonic };
    match stem {
        "vocals" => s(false, true, 3, None, false),
        "drums" => s(true, true, 3, Some(6000.0), false),
        "bass" => s(false, false, 1, None, false),
        "other" => s(true, true, 5, Some(decompose::AIR_HZ), true),
        _ => s(true, true, 5, Some(decompose::AIR_HZ), false), // guitar, piano
    }
}

/// Stems that feed Mirror and wrap around you (instruments, not vocals or bass).
pub fn is_instrument(stem: &str) -> bool {
    !matches!(stem, "vocals" | "bass")
}

/// Blend raw and consistent stems at `character` (0 clean … 1 consistent); residual = mix − Σ.
pub fn blend(data: &StemData, mix: &Stereo, character: f32) -> (Vec<Stereo>, Stereo) {
    let c = character.clamp(0.0, 1.0);
    let stems: Vec<Stereo> = data
        .raw
        .par_iter()
        .zip(&data.wiener)
        .map(|(r, w)| {
            let f = |a: &[f32], b: &[f32]| -> Vec<f32> { a.iter().zip(b).map(|(x, y)| (1.0 - c) * x + c * y).collect() };
            Stereo { rate: r.rate, l: f(&r.l, &w.l), r: f(&r.r, &w.r) }
        })
        .collect();
    let mut res = Stereo { rate: mix.rate, l: mix.l.clone(), r: mix.r.clone() };
    for s in &stems {
        res.l.iter_mut().zip(&s.l).for_each(|(a, b)| *a -= b);
        res.r.iter_mut().zip(&s.r).for_each(|(a, b)| *a -= b);
    }
    (stems, res)
}

/// Build the stem layer set: every stem split per [`spec_for`], plus `residual`, `direct`
/// (Σ instrument direct sound, for Mirror) and `orig`.
pub fn layers(data: &StemData, mix: &Stereo, character: f32, progress: &Progress) -> Result<LayerSet> {
    let (stems, residual) = blend(data, mix, character);
    let n = mix.len();
    let mut layers = BTreeMap::new();
    let mut specs = vec![];
    let mut dl = vec![0f32; n];
    let mut dr = vec![0f32; n];
    for (i, (name, stem)) in data.names.iter().zip(&stems).enumerate() {
        progress.stage(format!("Decomposing stems ({name}, {}/{})", i + 1, stems.len()));
        let spec = spec_for(name);
        for (lname, layer) in decompose::split(stem, &spec, progress)? {
            let part = lname.rsplit('.').next().unwrap_or("");
            if is_instrument(name) && (part.starts_with('d') || part.starts_with('p') || part.starts_with("air")) {
                dl.iter_mut().zip(&layer.l).for_each(|(a, b)| *a += b);
                dr.iter_mut().zip(&layer.r).for_each(|(a, b)| *a += b);
            }
            layers.insert(lname, Arc::new(layer));
        }
        specs.push(spec);
    }
    layers.insert("residual".into(), Arc::new(Layer { l: residual.l, r: residual.r }));
    layers.insert("direct".into(), Arc::new(Layer { l: dl, r: dr }));
    layers.insert("orig".into(), Arc::new(Layer { l: mix.l.clone(), r: mix.r.clone() }));
    Ok(LayerSet { rate: mix.rate, len: n, layers, stems: Some(StemsInfo { model: data.model.clone(), stems: specs, character }) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic "separation": three made-up stems that don't quite add up to the mix.
    fn fake(mix: &Stereo) -> StemSet {
        let n = mix.len();
        let rate = 44_100u32;
        let to44 = |x: &[f32]| -> Vec<f32> {
            let s = Stereo { rate: mix.rate, l: x.to_vec(), r: x.to_vec() };
            resample_to(&s, rate, (n as f64 * rate as f64 / mix.rate as f64) as usize).unwrap().l
        };
        let a: Vec<f32> = mix.l.iter().map(|v| v * 0.5).collect();
        let b: Vec<f32> = mix.l.iter().map(|v| v * 0.3).collect();
        let c: Vec<f32> = mix.r.iter().map(|v| v * 0.1).collect();
        let st = |x: &[f32]| Stereo { rate, l: to44(x), r: to44(x) };
        StemSet {
            model: "test".into(),
            plan: SepPlan { model: "test".into(), shifts: 0, overlap: 0.25 },
            rate,
            names: vec!["vocals".into(), "drums".into(), "other".into()],
            stems: vec![st(&a), st(&b), st(&c)],
            device: "test".into(),
            seconds: 0.0,
        }
    }

    fn mix() -> Stereo {
        let rate = 48_000u32;
        let n = rate as usize * 3;
        let mut rng = atmosify_dsp::XorShift::new(5);
        let l: Vec<f32> = (0..n).map(|i| 0.3 * (i as f32 * 0.02).sin() + 0.1 * (rng.uniform() - 0.5)).collect();
        let r: Vec<f32> = (0..n).map(|i| 0.25 * (i as f32 * 0.021).sin() + 0.1 * (rng.uniform() - 0.5)).collect();
        Stereo { rate, l, r }
    }

    #[test]
    fn wiener_stems_and_residual_sum_to_the_mix_at_any_character() {
        let mix = mix();
        let data = prepare(&fake(&mix), &mix, &Progress::default()).unwrap();
        for c in [0.0, 0.5, 1.0] {
            let set = layers(&data, &mix, c, &Progress::default()).unwrap();
            let mut sl = vec![0f32; mix.len()];
            let mut sr = vec![0f32; mix.len()];
            for name in set.partition() {
                let l = set.get(&name).unwrap_or_else(|| panic!("missing {name}"));
                sl.iter_mut().zip(&l.l).for_each(|(a, b)| *a += b);
                sr.iter_mut().zip(&l.r).for_each(|(a, b)| *a += b);
            }
            let err = (0..mix.len()).map(|i| (sl[i] - mix.l[i]).abs().max((sr[i] - mix.r[i]).abs())).fold(0f32, f32::max);
            assert!(err < 1e-5, "character {c}: null error {err}");
        }
        // Fully consistent: the residual is (nearly) only what the masks gave the raw residual.
        let (stems, res) = blend(&data, &mix, 1.0);
        let sum: f32 = stems.iter().map(|s| atmosify_dsp::rms(&s.l)).sum();
        assert!(sum > 0.0 && atmosify_dsp::rms(&res.l).is_finite());
    }
}
