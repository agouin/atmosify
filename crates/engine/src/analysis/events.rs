//! Events (DESIGN §7.4): moments that trigger accents and motion.
//!
//! - `drop`: the first downbeat of a Drop section;
//! - `build`: the start of a Build section;
//! - `hit`: a strong broadband onset on a downbeat with the level jumping ≥ 4 dB (impacts);
//! - `stop`: the music cuts out (≥ 20 dB under the median for 0.12–3 s) and comes back;
//! - `vocal`: with stems, a vocal phrase starting after ≥ 2 s of silence.
//!
//! Cymbal crashes come from the drum stem (`stems::crash_events`) and are kept with the stems.

use atmosify_core::analysis::{Event, Section, SectionLabel};

use super::features::Features;
use super::rhythm::Rhythm;
use crate::stems::StemData;

fn mean_db(f: &Features, a: f64, b: f64) -> f32 {
    let (i0, i1) = (f.frame_at(a), f.frame_at(b).max(f.frame_at(a) + 1).min(f.frames()));
    let s: f64 = f.rms_db[i0..i1].iter().map(|v| 10f64.powf(*v as f64 / 10.0)).sum::<f64>() / (i1 - i0).max(1) as f64;
    (10.0 * s.max(1e-12).log10()) as f32
}

fn percentile(v: &[f32], p: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(f32::total_cmp);
    s[((s.len() - 1) as f32 * p) as usize]
}

pub fn detect(f: &Features, r: &Rhythm, sections: &[Section], stems: Option<&StemData>) -> Vec<Event> {
    let mut out = vec![];
    for s in sections {
        match s.label {
            SectionLabel::Drop => out.push(Event { time_s: s.start_s, kind: "drop".into(), confidence: s.confidence }),
            SectionLabel::Build => out.push(Event { time_s: s.start_s, kind: "build".into(), confidence: s.confidence }),
            _ => {}
        }
    }
    let bar = if r.tempo_bpm > 1.0 { 240.0 / r.tempo_bpm as f64 } else { 2.0 };
    // Hits: strong downbeat onsets with a level jump.
    if !r.downbeats.is_empty() {
        let at = |t: f64| -> f32 {
            let c = f.frame_at(t);
            f.onset[c.saturating_sub(2)..(c + 3).min(f.frames())].iter().copied().fold(0f32, f32::max)
        };
        let strengths: Vec<f32> = r.downbeats.iter().map(|&d| at(d)).collect();
        let thr = percentile(&strengths, 0.9);
        let mut last = f64::MIN;
        for (&d, &s) in r.downbeats.iter().zip(&strengths) {
            let jump = mean_db(f, d, d + 0.5 * bar) - mean_db(f, d - 0.5 * bar, d);
            if s >= thr && jump >= 4.0 && d - last >= 2.0 * bar {
                out.push(Event { time_s: d, kind: "hit".into(), confidence: ((jump - 4.0) / 8.0).clamp(0.3, 1.0) });
                last = d;
            }
        }
    }
    // Stops: the level drops ≥ 20 dB under the median for 0.12–3 s between loud passages.
    let med = percentile(&f.rms_db, 0.5);
    let fps = f.fps();
    let quiet: Vec<bool> = f.rms_db.iter().map(|v| *v < med - 20.0).collect();
    let mut i = 0;
    while i < quiet.len() {
        if !quiet[i] {
            i += 1;
            continue;
        }
        let j = (i..quiet.len()).find(|&k| !quiet[k]).unwrap_or(quiet.len());
        let (t0, t1) = (i as f64 / fps, j as f64 / fps);
        if (0.12..=3.0).contains(&(t1 - t0)) && t0 > 1.0 && t1 < f.duration_s - 1.0 && mean_db(f, t0 - 1.0, t0) >= med - 6.0 && mean_db(f, t1, t1 + 1.0) >= med - 6.0 {
            out.push(Event { time_s: t0, kind: "stop".into(), confidence: 0.7 });
        }
        i = j;
    }
    // Vocal phrase starts.
    if let Some(d) = stems
        && let Some(k) = d.index("vocals")
    {
        let act = &d.activity[k];
        let hop = act.hop_s as f64;
        let mut silent_run = 0usize;
        let min_silent = (2.0 / hop) as usize;
        let min_on = (0.5 / hop).ceil() as usize;
        for h in 0..act.db.len() {
            let on = act.db[h] > act.threshold_db;
            if on {
                if silent_run >= min_silent && (h..(h + min_on).min(act.db.len())).all(|x| act.db[x] > act.threshold_db) {
                    out.push(Event { time_s: h as f64 * hop, kind: "vocal".into(), confidence: 0.7 });
                }
                silent_run = 0;
            } else {
                silent_run += 1;
            }
        }
    }
    out.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
    out
}
