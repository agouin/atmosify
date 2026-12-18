//! Song analysis results (DESIGN §7.5): tempo, beats, downbeats, sections and events, versioned,
//! with a confidence on every boundary and label. Editable in the GUI timeline and importable
//! from external tools (All-In-One, SongFormer, Audacity labels); the engine computes them
//! (`atmosify_engine::analysis`) and the Director reads them (§9.5).
//!
//! Sections are kept contiguous: they tile `[0, duration_s]`. The editing helpers below keep it
//! that way (split, merge, move a boundary, relabel).

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// v2 (Phase 3): labels as strings, meter, source, per-section Director overrides.
pub const ANALYSIS_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SectionLabel {
    Intro,
    Verse,
    PreChorus,
    Chorus,
    Bridge,
    Solo,
    Breakdown,
    Build,
    Drop,
    Outro,
    Other(String),
}

impl SectionLabel {
    /// The built-in labels, in timeline-menu order.
    pub fn all() -> [SectionLabel; 10] {
        use SectionLabel::*;
        [Intro, Verse, PreChorus, Chorus, Bridge, Solo, Breakdown, Build, Drop, Outro]
    }

    /// Stable id (file formats, `presets/director.toml`, accent rules).
    pub fn id(&self) -> &str {
        match self {
            SectionLabel::Intro => "intro",
            SectionLabel::Verse => "verse",
            SectionLabel::PreChorus => "pre-chorus",
            SectionLabel::Chorus => "chorus",
            SectionLabel::Bridge => "bridge",
            SectionLabel::Solo => "solo",
            SectionLabel::Breakdown => "breakdown",
            SectionLabel::Build => "build",
            SectionLabel::Drop => "drop",
            SectionLabel::Outro => "outro",
            SectionLabel::Other(s) => s,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            SectionLabel::Intro => "Intro",
            SectionLabel::Verse => "Verse",
            SectionLabel::PreChorus => "Pre-chorus",
            SectionLabel::Chorus => "Chorus",
            SectionLabel::Bridge => "Bridge",
            SectionLabel::Solo => "Solo",
            SectionLabel::Breakdown => "Breakdown",
            SectionLabel::Build => "Build",
            SectionLabel::Drop => "Drop",
            SectionLabel::Outro => "Outro",
            SectionLabel::Other(s) => s,
        }
    }

    /// Tolerant parse: our ids and names, plus the vocabularies of external tools
    /// (All-In-One: `inst`, `break`; SongFormer: `pre-chorus`, `instrumental`, …).
    pub fn parse(s: &str) -> SectionLabel {
        let k: String = s.trim().to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let base = k.trim_end_matches(|c: char| c.is_ascii_digit());
        match base {
            "intro" | "start" | "opening" => SectionLabel::Intro,
            "verse" | "v" => SectionLabel::Verse,
            "prechorus" | "pre" | "prechoruses" | "lift" => SectionLabel::PreChorus,
            "chorus" | "refrain" | "hook" | "c" => SectionLabel::Chorus,
            "bridge" | "b" | "middle8" => SectionLabel::Bridge,
            "solo" | "inst" | "instrumental" | "interlude" => SectionLabel::Solo,
            "breakdown" | "break" => SectionLabel::Breakdown,
            "build" | "buildup" | "riser" => SectionLabel::Build,
            "drop" => SectionLabel::Drop,
            "outro" | "end" | "ending" | "coda" | "fadeout" => SectionLabel::Outro,
            _ => SectionLabel::Other(s.trim().to_string()),
        }
    }
}

impl Serialize for SectionLabel {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for SectionLabel {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(SectionLabel::parse(&s))
    }
}

/// What you changed about the Director for one section (timeline editor).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SectionOverride {
    /// No Director deltas or motion here: the base knobs.
    pub off: bool,
    /// Replaces individual knob deltas of the label's rule (knob id → delta at 100 % depth).
    pub delta: BTreeMap<String, f32>,
    /// Replaces the label's motion (`static`, `drift`, `orbit`, `fly_over`, `lift`, `bloom`).
    pub motion: Option<String>,
}

impl SectionOverride {
    pub fn is_default(&self) -> bool {
        *self == SectionOverride::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub start_s: f64,
    pub end_s: f64,
    pub label: SectionLabel,
    /// Repetition cluster (A/B/C…): sections that sound alike share a letter.
    #[serde(default)]
    pub cluster: Option<char>,
    /// 0..1: how sure the analysis is about this section's start and label (1 = edited by you).
    #[serde(default = "one")]
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "SectionOverride::is_default")]
    pub director: SectionOverride,
}

fn one() -> f32 {
    1.0
}

fn four() -> u8 {
    4
}

impl Section {
    pub fn new(start_s: f64, end_s: f64, label: SectionLabel) -> Section {
        Section { start_s, end_s, label, cluster: None, confidence: 1.0, director: SectionOverride::default() }
    }

    pub fn dur(&self) -> f64 {
        self.end_s - self.start_s
    }

    /// "Chorus A"
    pub fn title(&self) -> String {
        match self.cluster {
            Some(c) => format!("{} {c}", self.label.name()),
            None => self.label.name().to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub time_s: f64,
    /// `crash`, `drop`, `build`, `stop`, `vocal`, `hit`, …
    pub kind: String,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub version: u32,
    pub duration_s: f64,
    #[serde(default)]
    pub integrated_lufs: Option<f32>,
    #[serde(default)]
    pub true_peak_dbtp: Option<f32>,
    #[serde(default)]
    pub tempo_bpm: Option<f32>,
    /// Beats per bar (4/4 assumed by the DSP analysis).
    #[serde(default = "four")]
    pub beats_per_bar: u8,
    #[serde(default)]
    pub beats: Vec<f64>,
    #[serde(default)]
    pub downbeats: Vec<f64>,
    #[serde(default)]
    pub sections: Vec<Section>,
    #[serde(default)]
    pub events: Vec<Event>,
    /// `dsp`, `stems` (with stem activity), `import:<format>`.
    #[serde(default)]
    pub source: String,
    /// Changed by hand since it was computed or imported.
    #[serde(default)]
    pub edited: bool,
}

impl Default for Analysis {
    fn default() -> Self {
        Analysis {
            version: ANALYSIS_VERSION,
            duration_s: 0.0,
            integrated_lufs: None,
            true_peak_dbtp: None,
            tempo_bpm: None,
            beats_per_bar: 4,
            beats: vec![],
            downbeats: vec![],
            sections: vec![],
            events: vec![],
            source: String::new(),
            edited: false,
        }
    }
}

/// Index of the value in sorted `v` nearest to `t`.
fn nearest(v: &[f64], t: f64) -> Option<usize> {
    if v.is_empty() {
        return None;
    }
    let i = v.partition_point(|x| *x < t);
    match (i.checked_sub(1), (i < v.len()).then_some(i)) {
        (Some(a), Some(b)) => Some(if (t - v[a]).abs() <= (v[b] - t).abs() { a } else { b }),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

impl Analysis {
    /// Seconds per beat (0.5 s = 120 BPM when the tempo is unknown).
    pub fn beat_s(&self) -> f64 {
        self.tempo_bpm.filter(|t| *t > 1.0).map_or(0.5, |t| 60.0 / t as f64)
    }

    pub fn bar_s(&self) -> f64 {
        self.beat_s() * self.beats_per_bar.max(1) as f64
    }

    /// The section playing at `t`.
    pub fn section_at(&self, t: f64) -> Option<usize> {
        self.sections.iter().position(|s| t >= s.start_s && t < s.end_s).or_else(|| {
            // At (or past) the very end.
            self.sections.last().filter(|s| t >= s.end_s - 1e-9 && t <= self.duration_s + 1e-9).map(|_| self.sections.len() - 1)
        })
    }

    pub fn nearest_beat(&self, t: f64) -> Option<f64> {
        nearest(&self.beats, t).map(|i| self.beats[i])
    }

    pub fn nearest_downbeat(&self, t: f64) -> Option<f64> {
        nearest(&self.downbeats, t).map(|i| self.downbeats[i])
    }

    /// Bars spanned by `[a, b)` (downbeats inside; by tempo when there are none).
    pub fn bars_in(&self, a: f64, b: f64) -> f64 {
        if self.downbeats.len() >= 2 {
            let i0 = self.downbeats.partition_point(|x| *x < a - 1e-3);
            let i1 = self.downbeats.partition_point(|x| *x < b - 1e-3);
            (i1 - i0) as f64
        } else {
            (b - a) / self.bar_s()
        }
    }

    /// Bar number (1-based) of the bar containing `t`, if downbeats are known.
    pub fn bar_number(&self, t: f64) -> Option<usize> {
        if self.downbeats.is_empty() {
            return None;
        }
        Some(self.downbeats.partition_point(|x| *x <= t + 1e-6).max(1))
    }

    /// Sort, clip and tile the sections over `[0, duration_s]`: overlaps are cut, gaps go to the
    /// section before (or the first one), empty sections are dropped.
    pub fn normalize(&mut self) {
        let dur = self.duration_s.max(0.0);
        self.sections.retain(|s| s.end_s > s.start_s && s.start_s < dur);
        self.sections.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        for s in &mut self.sections {
            s.start_s = s.start_s.clamp(0.0, dur);
            s.end_s = s.end_s.clamp(0.0, dur);
        }
        let n = self.sections.len();
        for i in 0..n {
            if i == 0 {
                self.sections[0].start_s = 0.0;
            }
            if i + 1 < n {
                let next = self.sections[i + 1].start_s;
                self.sections[i].end_s = next;
            } else {
                self.sections[i].end_s = dur;
            }
        }
        self.sections.retain(|s| s.end_s - s.start_s > 1e-6);
        self.beats.sort_by(f64::total_cmp);
        self.downbeats.sort_by(f64::total_cmp);
        self.events.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
    }

    // ── Editing (GUI timeline) ─────────────────────────────────────────────────

    /// Split the section containing `t` at `t`. Returns the index of the new (second) half.
    pub fn split_at(&mut self, t: f64) -> Option<usize> {
        let i = self.section_at(t)?;
        let s = &self.sections[i];
        if t - s.start_s < 0.25 || s.end_s - t < 0.25 {
            return None;
        }
        let mut b = s.clone();
        b.start_s = t;
        b.confidence = 1.0;
        b.director = SectionOverride::default();
        self.sections[i].end_s = t;
        self.sections.insert(i + 1, b);
        self.edited = true;
        Some(i + 1)
    }

    /// Merge section `i` with the one after it (the first keeps its label).
    pub fn merge_next(&mut self, i: usize) -> bool {
        if i + 1 >= self.sections.len() {
            return false;
        }
        let end = self.sections[i + 1].end_s;
        self.sections.remove(i + 1);
        self.sections[i].end_s = end;
        self.edited = true;
        true
    }

    /// Delete section `i`: its time goes to the section before it (or after, for the first).
    pub fn remove(&mut self, i: usize) -> bool {
        if self.sections.len() <= 1 || i >= self.sections.len() {
            return false;
        }
        if i == 0 {
            self.sections[1].start_s = 0.0;
        } else {
            self.sections[i - 1].end_s = self.sections[i].end_s;
        }
        self.sections.remove(i);
        self.edited = true;
        true
    }

    /// Move the boundary between sections `i − 1` and `i` to `t` (clamped so neither gets
    /// shorter than `min_s`). Returns the new time.
    pub fn move_boundary(&mut self, i: usize, t: f64, min_s: f64) -> Option<f64> {
        if i == 0 || i >= self.sections.len() {
            return None;
        }
        let lo = self.sections[i - 1].start_s + min_s;
        let hi = self.sections[i].end_s - min_s;
        if lo > hi {
            return None;
        }
        let t = t.clamp(lo, hi);
        self.sections[i - 1].end_s = t;
        self.sections[i].start_s = t;
        self.sections[i].confidence = 1.0;
        self.edited = true;
        Some(t)
    }

    /// Snap a time to the nearest downbeat (else beat) within `tol` seconds.
    pub fn snap(&self, t: f64, tol: f64, beats_too: bool) -> f64 {
        if let Some(d) = self.nearest_downbeat(t).filter(|d| (d - t).abs() <= tol) {
            return d;
        }
        if beats_too && let Some(b) = self.nearest_beat(t).filter(|b| (b - t).abs() <= tol) {
            return b;
        }
        t
    }

    /// Distinct section labels in order of first appearance (for summaries).
    pub fn label_summary(&self) -> String {
        self.sections.iter().map(|s| s.title()).collect::<Vec<_>>().join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song() -> Analysis {
        let mut a = Analysis { duration_s: 60.0, tempo_bpm: Some(120.0), ..Default::default() };
        a.downbeats = (0..30).map(|i| i as f64 * 2.0).collect();
        a.beats = (0..120).map(|i| i as f64 * 0.5).collect();
        a.sections = vec![
            Section::new(0.0, 16.0, SectionLabel::Intro),
            Section::new(16.0, 32.0, SectionLabel::Verse),
            Section::new(32.0, 60.0, SectionLabel::Chorus),
        ];
        a
    }

    #[test]
    fn labels_roundtrip_and_parse_external_vocabularies() {
        for l in SectionLabel::all() {
            assert_eq!(SectionLabel::parse(l.id()), l);
            assert_eq!(SectionLabel::parse(l.name()), l);
        }
        assert_eq!(SectionLabel::parse("inst"), SectionLabel::Solo);
        assert_eq!(SectionLabel::parse("break"), SectionLabel::Breakdown);
        assert_eq!(SectionLabel::parse("Pre_Chorus"), SectionLabel::PreChorus);
        assert_eq!(SectionLabel::parse("chorus2"), SectionLabel::Chorus);
        assert_eq!(SectionLabel::parse("Hook"), SectionLabel::Chorus);
        assert_eq!(SectionLabel::parse("weird bit"), SectionLabel::Other("weird bit".into()));
        let a = song();
        let s = toml::to_string(&a).unwrap();
        assert!(s.contains("label = \"chorus\""), "{s}");
        let back: Analysis = toml::from_str(&s).unwrap();
        assert_eq!(back, a);
    }

    #[test]
    fn editing_keeps_the_sections_tiled() {
        let mut a = song();
        assert_eq!(a.section_at(20.0), Some(1));
        assert_eq!(a.section_at(60.0), Some(2));
        assert_eq!(a.split_at(40.0), Some(3));
        assert_eq!(a.sections.len(), 4);
        assert_eq!(a.move_boundary(1, 14.3, 2.0), Some(14.3));
        assert_eq!(a.snap(14.3, 0.5, false), 14.0);
        assert!(a.merge_next(2));
        assert!(a.remove(0));
        a.normalize();
        assert_eq!(a.sections[0].start_s, 0.0);
        assert_eq!(a.sections.last().unwrap().end_s, 60.0);
        for w in a.sections.windows(2) {
            assert_eq!(w[0].end_s, w[1].start_s);
        }
        assert!(a.edited);
        assert_eq!(a.bars_in(16.0, 32.0), 8.0);
        assert_eq!(a.bar_number(2.5), Some(2));
    }

    #[test]
    fn normalize_fills_gaps_and_cuts_overlaps() {
        let mut a = Analysis { duration_s: 30.0, ..Default::default() };
        a.sections = vec![
            Section::new(12.0, 31.0, SectionLabel::Chorus),
            Section::new(1.0, 10.0, SectionLabel::Verse),
            Section::new(9.0, 9.0, SectionLabel::Bridge),
        ];
        a.normalize();
        assert_eq!(a.sections.len(), 2);
        assert_eq!((a.sections[0].start_s, a.sections[0].end_s), (0.0, 12.0));
        assert_eq!((a.sections[1].start_s, a.sections[1].end_s), (12.0, 30.0));
    }
}
