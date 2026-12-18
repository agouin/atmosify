//! Per-bar view of the structure analysis (tuning aid):
//! `cargo run --release -p atmosify-engine --example structure -- song.flac [--no-stems]`

use anyhow::Result;
use atmosify_core::PresetLibrary;
use atmosify_engine::analysis::{rhythm, structure};
use atmosify_engine::separate::Device;
use atmosify_engine::{Progress, Track};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let path = std::path::PathBuf::from(&args[1]);
    let stems = !args.iter().any(|a| a == "--no-stems");
    let track = Track::load(&path, &Progress::default())?;
    if stems {
        let p = PresetLibrary::builtin().balanced().resolve();
        track.separate_for(&p, Device::from_env(), &Progress::default())?;
    }
    let f = &track.features;
    let d = track.stem_data();
    let crashes: Vec<f64> = d.as_ref().map(|d| d.crashes.iter().map(|e| e.time_s).collect()).unwrap_or_default();
    let r = rhythm::analyze(f, &crashes);
    println!("tempo {:.2} (conf {:.2}), {} beats, {} downbeats", r.tempo_bpm, r.tempo_confidence, r.beats.len(), r.downbeats.len());
    let spans = structure::bar_spans(&r.downbeats, f.duration_s, 240.0 / r.tempo_bpm as f64);
    let cues: Vec<(String, atmosify_engine::stems::Activity)> = d.as_ref().map(|d| d.names.iter().cloned().zip(d.activity.iter().cloned()).collect()).unwrap_or_default();
    let bars = structure::bar_features(f, &spans, d.as_ref().map(|_| cues.as_slice()));
    let (s, k) = structure::ssm(&bars);
    let n4 = structure::novelty(&s, 4);
    let n8 = structure::novelty(&s, 8);
    let bounds = structure::boundaries(&bars, &s);
    let names: Vec<&str> = cues.iter().map(|(n, _)| n.as_str()).collect();
    println!("bar  start    dB    n4    n8   s(i-1) {}", names.join(" "));
    for (i, b) in bars.iter().enumerate() {
        let mark = if bounds.iter().any(|(j, _)| *j == i) { "◀" } else { "" };
        let st: Vec<String> = b.stems.iter().map(|v| format!("{v:.2}")).collect();
        println!("{i:3} {:7.2} {:6.1} {:5.3} {:5.3} {:5.2}  {} {mark}", b.start, b.db, n4[i], n8[i], if i > 0 { s[i][i - 1] } else { 0.0 }, st.join(" "));
    }
    let mut segs = structure::segments(&bars, &bounds);
    for a in &segs {
        let row: Vec<String> = segs.iter().map(|b| format!("{:.2}", structure::seg_sim(a, b, &s, &bars, &k))).collect();
        println!("{:3}-{:3} {}", a.b0, a.b1, row.join(" "));
    }
    structure::cluster(&mut segs, &s, &bars, &k);
    for sg in &segs {
        println!("{:3}-{:3} {:6.1}s cluster {} db {:.1} rise {:.1} jump {:.1} stems {:?}", sg.b0, sg.b1, sg.start, sg.cluster, sg.db, sg.rise, sg.jump, sg.stems);
    }
    Ok(())
}
