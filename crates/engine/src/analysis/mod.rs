//! Song analysis (DESIGN §7, Phase 3): "identify the sections of the song".
//!
//! [`features::compute`] runs once per song (two STFT passes over the mono mix, < 1 s for a
//! 4-minute song on 48 threads). [`analyze`] turns the features into tempo, beats, downbeats,
//! sections and events. With stems it also uses each stem's activity (vocals on/off is the
//! strongest verse/chorus cue) and the drum stem's crashes, so the GUI re-runs it when the stems
//! arrive. [`import`] reads external analyses (All-In-One, SongFormer-style, Audacity labels).
//!
//! The DSP baseline assumes 4/4 and a steady tempo; the editable timeline and the import cover
//! the rest.

#![allow(clippy::needless_range_loop)] // frame/bar/beat indices address several parallel arrays

pub mod events;
pub mod features;
pub mod import;
pub mod rhythm;
pub mod structure;

use atmosify_core::analysis::{ANALYSIS_VERSION, Analysis};

pub use features::Features;

use crate::stems::{Activity, StemData};

/// Analyse a song from its features (and stems, when separated).
pub fn analyze(f: &Features, stems: Option<&StemData>) -> Analysis {
    let crashes: Vec<f64> = stems.map(|d| d.crashes.iter().map(|e| e.time_s).collect()).unwrap_or_default();
    let r = rhythm::analyze(f, &crashes);
    let has_beats = r.beats.len() >= 8;
    let bar_s = if has_beats { 240.0 / r.tempo_bpm as f64 } else { 2.0 };
    let spans = structure::bar_spans(if has_beats { &r.downbeats } else { &[] }, f.duration_s, bar_s);
    let cues: Vec<(String, Activity)> = stems.map(|d| d.names.iter().cloned().zip(d.activity.iter().cloned()).collect()).unwrap_or_default();
    let bars = structure::bar_features(f, &spans, stems.map(|_| cues.as_slice()));
    let mut sections = vec![];
    if !bars.is_empty() {
        let (s, k) = structure::ssm(&bars);
        let bounds = structure::boundaries(&bars, &s);
        let mut segs = structure::segments(&bars, &bounds);
        structure::cluster(&mut segs, &s, &bars, &k);
        let vocal_idx = cues.iter().position(|(n, _)| n == "vocals");
        sections = structure::label(&segs, &bars, vocal_idx);
    }
    let events = events::detect(f, &r, &sections, stems);
    let mut a = Analysis {
        version: ANALYSIS_VERSION,
        duration_s: f.duration_s,
        tempo_bpm: has_beats.then_some(r.tempo_bpm),
        beats_per_bar: 4,
        beats: if has_beats { r.beats } else { vec![] },
        downbeats: if has_beats { r.downbeats } else { vec![] },
        sections,
        events,
        source: if stems.is_some() { "stems".into() } else { "dsp".into() },
        ..Default::default()
    };
    a.normalize();
    a
}

#[cfg(test)]
mod tests;
