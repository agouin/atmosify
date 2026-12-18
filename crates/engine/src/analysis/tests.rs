//! Analysis against a synthetic song with known tempo, bars and sections.

use atmosify_core::analysis::SectionLabel;

use super::*;
use crate::ingest::Stereo;

pub(crate) const BPM: f64 = 128.0;
const RATE: u32 = 48_000;

fn midi(m: f64) -> f64 {
    440.0 * 2f64.powf((m - 69.0) / 12.0)
}

/// (label, bars, chords as MIDI roots, level, drums)
pub(crate) fn plan() -> Vec<(&'static str, usize, [i32; 4], f32, bool)> {
    let verse = [57, 53, 48, 55]; // Am F C G
    let chorus = [53, 55, 48, 57]; // F G C Am
    let bridge = [50, 52, 53, 55]; // Dm Em F G
    vec![
        ("intro", 4, verse, 0.25, false),
        ("verse", 8, verse, 0.45, true),
        ("chorus", 8, chorus, 1.0, true),
        ("verse", 8, verse, 0.45, true),
        ("chorus", 8, chorus, 1.0, true),
        ("bridge", 8, bridge, 0.6, true),
        ("chorus", 8, chorus, 1.0, true),
        ("outro", 4, verse, 0.2, false),
    ]
}

/// A synthetic song: kick on 1 & 3, snare on 2 & 4, hats on eighths, one chord per bar.
pub(crate) fn song() -> Stereo {
    let beat = 60.0 / BPM;
    let bar = 4.0 * beat;
    let total_bars: usize = plan().iter().map(|p| p.1).sum();
    let n = (total_bars as f64 * bar * RATE as f64) as usize + RATE as usize;
    let mut l = vec![0f32; n];
    let mut r = vec![0f32; n];
    let mut rng = atmosify_dsp::XorShift::new(3);
    let noise: Vec<f32> = (0..RATE as usize).map(|_| rng.uniform() * 2.0 - 1.0).collect();
    let mut bar_i = 0usize;
    for (name, bars, chords, level, drums) in plan() {
        for b in 0..bars {
            let t0 = bar_i as f64 * bar;
            let root = chords[b % 4] as f64;
            let minor = matches!(chords[b % 4], 57 | 50 | 52);
            let notes = [root, root + if minor { 3.0 } else { 4.0 }, root + 7.0];
            let bright = if name == "chorus" { 8 } else if name == "bridge" { 1 } else { 4 };
            let s0 = (t0 * RATE as f64) as usize;
            let s1 = ((t0 + bar) * RATE as f64) as usize;
            for i in s0..s1.min(n) {
                let t = i as f64 / RATE as f64;
                let tb = t - t0;
                let env = (tb / 0.02).min(1.0) * (1.0 - 0.3 * tb / bar);
                let mut v = 0f64;
                for (k, f) in notes.iter().enumerate() {
                    let f = midi(*f);
                    for h in 1..=bright {
                        v += (2.0 * std::f64::consts::PI * f * h as f64 * t + k as f64).sin() / h as f64;
                    }
                }
                let v = (v * 0.04 * level as f64 * env) as f32;
                l[i] += v;
                r[i] += v * 0.8;
            }
            if drums {
                for beat_i in 0..8 {
                    let tt = t0 + beat_i as f64 * beat / 2.0;
                    let s = (tt * RATE as f64) as usize;
                    let on_beat = beat_i % 2 == 0;
                    let q = beat_i / 2;
                    for k in 0..(0.2 * RATE as f64) as usize {
                        let i = s + k;
                        if i >= n {
                            break;
                        }
                        let tk = k as f64 / RATE as f64;
                        let mut d = 0f64;
                        if on_beat && (q == 0 || q == 2) {
                            let f = 50.0 + 80.0 * (-tk * 30.0).exp();
                            d += 0.9 * (2.0 * std::f64::consts::PI * f * tk).sin() * (-tk * 12.0).exp();
                        }
                        if on_beat && (q == 1 || q == 3) {
                            d += 0.35 * noise[k % noise.len()] as f64 * (-tk * 25.0).exp();
                        }
                        if tk < 0.04 {
                            let hp = noise[(k * 7 + 13) % noise.len()] as f64 - noise[(k * 7 + 12) % noise.len()] as f64;
                            d += 0.08 * hp * (-tk * 90.0).exp();
                        }
                        let d = (d * level as f64) as f32;
                        l[i] += d;
                        r[i] += d;
                    }
                }
            }
            bar_i += 1;
        }
    }
    Stereo { rate: RATE, l, r }
}

fn true_bars() -> Vec<f64> {
    let bar = 240.0 / BPM;
    let total: usize = plan().iter().map(|p| p.1).sum();
    (0..total).map(|i| i as f64 * bar).collect()
}

#[test]
fn tempo_beats_and_downbeats_of_a_synthetic_song() {
    let audio = song();
    let f = features::compute(&audio);
    let a = analyze(&f, None);
    let bpm = a.tempo_bpm.expect("tempo");
    assert!((bpm as f64 - BPM).abs() / BPM < 0.02, "tempo {bpm}");
    // Beats inside the drummed part sit on the grid.
    let beat = 60.0 / BPM;
    let drum_from = 4.0 * 4.0 * beat;
    let drum_to = drum_from + 48.0 * 4.0 * beat;
    let inside: Vec<f64> = a.beats.iter().copied().filter(|t| *t > drum_from + 1.0 && *t < drum_to - 1.0).collect();
    assert!(inside.len() > 150, "{} beats", inside.len());
    let mut errs: Vec<f64> = inside.iter().map(|t| ((t / beat).round() * beat - t).abs()).collect();
    errs.sort_by(f64::total_cmp);
    assert!(errs[errs.len() / 2] < 0.02, "median beat error {:.3}", errs[errs.len() / 2]);
    // Downbeats on the bar lines.
    let bars = true_bars();
    let db_in: Vec<f64> = a.downbeats.iter().copied().filter(|t| *t > drum_from + 1.0 && *t < drum_to - 1.0).collect();
    let ok = db_in.iter().filter(|d| bars.iter().any(|b| (b - *d).abs() < 0.05)).count();
    assert!(ok as f64 >= 0.85 * db_in.len() as f64, "{ok}/{} downbeats on bar lines", db_in.len());
}

#[test]
fn sections_of_a_synthetic_song() {
    let audio = song();
    let f = features::compute(&audio);
    let a = analyze(&f, None);
    let bar = 240.0 / BPM;
    let mut truth = vec![];
    let mut acc = 0usize;
    for (name, bars, ..) in plan() {
        truth.push((acc as f64 * bar, name));
        acc += bars;
    }
    eprintln!("{}", a.label_summary());
    for s in &a.sections {
        eprintln!("  {:6.1} – {:6.1}  {:<10} {:.2}", s.start_s, s.end_s, s.title(), s.confidence);
    }
    // Boundaries: most true boundaries found within a bar.
    let found = truth.iter().skip(1).filter(|(t, _)| a.sections.iter().any(|s| (s.start_s - t).abs() <= bar + 0.05)).count();
    assert!(found >= truth.len() - 2, "{found}/{} boundaries", truth.len() - 1);
    // The three choruses: labelled chorus, one cluster.
    let at = |t: f64| &a.sections[a.section_at(t).unwrap()];
    let choruses: Vec<_> = truth.iter().filter(|(_, n)| *n == "chorus").map(|(t, _)| at(t + 2.0 * bar)).collect();
    assert!(choruses.iter().all(|s| s.label == SectionLabel::Chorus), "{}", a.label_summary());
    assert!(choruses.iter().all(|s| s.cluster == choruses[0].cluster));
    let verse = at(truth[1].0 + 2.0 * bar);
    assert_eq!(verse.label, SectionLabel::Verse, "{}", a.label_summary());
    assert_eq!(a.sections[0].label, SectionLabel::Intro);
    assert_eq!(a.sections.last().unwrap().label, SectionLabel::Outro);
}

