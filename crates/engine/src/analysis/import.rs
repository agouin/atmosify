//! External analysis import (DESIGN §7.5, "escape hatch").
//!
//! Accepted:
//! - Atmosify's own `analysis.json` (`atmosify analyze --json`, GUI *Export analysis…*);
//! - [All-In-One](https://github.com/mir-aidj/all-in-one) JSON: `bpm`, `beats`, `downbeats`,
//!   `segments: [{start, end, label}]` (its `start` / `end` silence labels are dropped);
//! - segment lists as SongFormer and similar tools write them: a top-level array, or an object
//!   with `segments` / `sections`, of `{start, end, label}` (also `start_time`/`end_time`,
//!   `begin`, `name`; a missing end runs to the next start);
//! - Audacity label tracks (`start<TAB>end<TAB>label` per line; point labels mark section starts).
//!
//! Sections come from the file; beats and downbeats too when it has them, else they are kept
//! from Atmosify's own analysis. Labels map through [`SectionLabel::parse`]; sections with the
//! same label share a cluster letter.

use std::path::Path;

use anyhow::{Context, Result, bail};
use atmosify_core::analysis::{Analysis, Section, SectionLabel};
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct Imported {
    pub format: &'static str,
    pub sections: Vec<Section>,
    pub beats: Option<Vec<f64>>,
    pub downbeats: Option<Vec<f64>>,
    pub tempo_bpm: Option<f32>,
}

impl Imported {
    /// The imported structure over `auto` (Atmosify's analysis of the same song).
    pub fn apply(self, auto: &Analysis) -> Analysis {
        let mut a = auto.clone();
        a.sections = self.sections;
        if let Some(b) = self.beats.filter(|b| !b.is_empty()) {
            a.beats = b;
            a.tempo_bpm = self.tempo_bpm.or_else(|| median_tempo(&a.beats)).or(a.tempo_bpm);
        } else if let Some(t) = self.tempo_bpm {
            a.tempo_bpm = Some(t);
        }
        if let Some(d) = self.downbeats.filter(|d| !d.is_empty()) {
            a.downbeats = d;
        }
        // Drop/build events follow the new sections.
        a.events.retain(|e| e.kind != "drop" && e.kind != "build");
        for s in &a.sections {
            let kind = match s.label {
                SectionLabel::Drop => "drop",
                SectionLabel::Build => "build",
                _ => continue,
            };
            a.events.push(atmosify_core::analysis::Event { time_s: s.start_s, kind: kind.into(), confidence: 1.0 });
        }
        a.source = format!("import:{}", self.format);
        a.edited = false;
        a.normalize();
        a
    }
}

fn median_tempo(beats: &[f64]) -> Option<f32> {
    if beats.len() < 4 {
        return None;
    }
    let mut ibi: Vec<f64> = beats.windows(2).map(|w| w[1] - w[0]).filter(|d| *d > 0.0).collect();
    ibi.sort_by(f64::total_cmp);
    ibi.get(ibi.len() / 2).map(|d| (60.0 / d) as f32)
}

fn num(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_f64))
}

fn text(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| v.get(*k).and_then(|x| x.as_str().map(str::to_string).or_else(|| x.as_i64().map(|i| i.to_string()))))
}

fn floats(v: Option<&Value>) -> Option<Vec<f64>> {
    let a = v?.as_array()?;
    let out: Vec<f64> = a.iter().filter_map(|x| x.as_f64().or_else(|| x.get("time").and_then(Value::as_f64))).collect();
    (!out.is_empty()).then_some(out)
}

/// Is this label one of the "not a section" markers (silence at the ends)?
fn filler(label: &str) -> bool {
    matches!(label.trim().to_ascii_lowercase().as_str(), "start" | "end" | "silence" | "sil" | "")
}

fn sections_from(list: &[Value]) -> Vec<Section> {
    let mut raw: Vec<(f64, Option<f64>, String)> = list
        .iter()
        .filter_map(|s| {
            let start = num(s, &["start", "start_s", "start_time", "begin", "onset", "time"])?;
            let end = num(s, &["end", "end_s", "end_time", "offset", "stop"]);
            let label = text(s, &["label", "name", "section", "segment", "type"]).unwrap_or_default();
            Some((start, end, label))
        })
        .collect();
    raw.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n = raw.len();
    let mut out = vec![];
    for i in 0..n {
        let (start, end, label) = &raw[i];
        if filler(label) {
            continue;
        }
        let end = end.unwrap_or_else(|| raw.get(i + 1).map_or(f64::MAX, |r| r.0));
        let mut s = Section::new(*start, end, SectionLabel::parse(label));
        s.confidence = 1.0;
        out.push(s);
    }
    assign_clusters(&mut out);
    out
}

fn assign_clusters(secs: &mut [Section]) {
    let mut seen: Vec<String> = vec![];
    for s in secs.iter_mut() {
        let id = s.label.id().to_string();
        let k = seen.iter().position(|x| *x == id).unwrap_or_else(|| {
            seen.push(id);
            seen.len() - 1
        });
        s.cluster = Some(char::from(b'A' + (k % 26) as u8));
    }
}

pub fn parse_json(text: &str, duration_s: f64) -> Result<Imported> {
    let v: Value = serde_json::from_str(text).context("not JSON")?;
    // Our own format.
    if v.get("version").is_some() && v.get("sections").and_then(|s| s.as_array()).is_some_and(|a| a.iter().all(|x| x.get("start_s").is_some())) {
        let a: Analysis = serde_json::from_value(v).context("Atmosify analysis JSON")?;
        return Ok(Imported { format: "atmosify", sections: a.sections, beats: Some(a.beats), downbeats: Some(a.downbeats), tempo_bpm: a.tempo_bpm });
    }
    let (list, format) = if let Some(a) = v.as_array() {
        (a.clone(), "segments")
    } else if let Some(a) = v.get("segments").and_then(Value::as_array) {
        (a.clone(), if v.get("beats").is_some() || v.get("bpm").is_some() { "allin1" } else { "segments" })
    } else if let Some(a) = v.get("sections").and_then(Value::as_array) {
        (a.clone(), "segments")
    } else if let Some(a) = v.get("structure").and_then(Value::as_array) {
        (a.clone(), "segments")
    } else {
        bail!("no `segments`/`sections` list found (expected All-In-One, SongFormer-style or Atmosify JSON)");
    };
    let mut sections = sections_from(&list);
    for s in &mut sections {
        if s.end_s == f64::MAX {
            s.end_s = duration_s;
        }
    }
    if sections.is_empty() {
        bail!("the file has no sections");
    }
    Ok(Imported {
        format,
        sections,
        beats: floats(v.get("beats")),
        downbeats: floats(v.get("downbeats")),
        tempo_bpm: num(&v, &["bpm", "tempo", "tempo_bpm"]).map(|t| t as f32),
    })
}

/// Audacity label track: `start\tend\tlabel` (or `start\tlabel`, a point label).
pub fn parse_labels(text: &str, duration_s: f64) -> Result<Imported> {
    let mut list = vec![];
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('\\') || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        let start: f64 = parts.first().and_then(|s| s.trim().parse().ok()).with_context(|| format!("line {}: no start time", n + 1))?;
        let (end, label) = match parts.len() {
            0 | 1 => (None, String::new()),
            2 => (None, parts[1].to_string()),
            _ => (parts[1].trim().parse::<f64>().ok().filter(|e| *e > start), parts[2..].join(" ")),
        };
        let mut o = serde_json::json!({ "start": start, "label": label });
        if let Some(e) = end {
            o["end"] = e.into();
        }
        list.push(o);
    }
    let mut sections = sections_from(&list);
    for s in &mut sections {
        if s.end_s == f64::MAX {
            s.end_s = duration_s;
        }
    }
    if sections.is_empty() {
        bail!("no labels found");
    }
    Ok(Imported { format: "audacity", sections, ..Default::default() })
}

pub fn import(path: &Path, duration_s: f64) -> Result<Imported> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let is_json = text.trim_start().starts_with(['{', '[']);
    if is_json { parse_json(&text, duration_s) } else { parse_labels(&text, duration_s) }.with_context(|| format!("importing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allin1_json() {
        let j = r#"{"path": "x.mp3", "bpm": 128, "beats": [0.5, 0.97, 1.44, 1.91, 2.38], "downbeats": [0.5, 2.38],
            "beat_positions": [1,2,3,4,1],
            "segments": [{"start": 0.0, "end": 0.5, "label": "start"}, {"start": 0.5, "end": 30.0, "label": "intro"},
                         {"start": 30.0, "end": 60.0, "label": "verse"}, {"start": 60.0, "end": 90.0, "label": "chorus"},
                         {"start": 90.0, "end": 100.0, "label": "inst"}, {"start": 100.0, "end": 130.0, "label": "chorus"},
                         {"start": 130.0, "end": 131.0, "label": "end"}]}"#;
        let imp = parse_json(j, 131.0).unwrap();
        assert_eq!(imp.format, "allin1");
        assert_eq!(imp.tempo_bpm, Some(128.0));
        let labels: Vec<_> = imp.sections.iter().map(|s| s.label.clone()).collect();
        use SectionLabel::*;
        assert_eq!(labels, vec![Intro, Verse, Chorus, Solo, Chorus]);
        assert_eq!(imp.sections[2].cluster, imp.sections[4].cluster);
        let auto = Analysis { duration_s: 131.0, beats: vec![1.0], ..Default::default() };
        let a = imp.apply(&auto);
        assert_eq!(a.sections[0].start_s, 0.0);
        assert_eq!(a.sections.last().unwrap().end_s, 131.0);
        assert_eq!(a.beats.len(), 5);
        assert_eq!(a.source, "import:allin1");
    }

    #[test]
    fn segment_list_and_labels() {
        let j = r#"[{"start_time": 0, "label": "Intro"}, {"start_time": 12.5, "label": "Verse 1"}, {"start_time": 40, "label": "Pre-Chorus"}, {"start_time": 50, "label": "Chorus"}]"#;
        let imp = parse_json(j, 80.0).unwrap();
        assert_eq!(imp.sections.len(), 4);
        assert_eq!(imp.sections[1].label, SectionLabel::Verse);
        assert_eq!(imp.sections[2].label, SectionLabel::PreChorus);
        assert_eq!(imp.sections[3].end_s, 80.0);
        let txt = "0.000000\t15.000000\tintro\n15.0\t45.0\tverse\n45.0\t75.0\tchorus\n";
        let imp = parse_labels(txt, 75.0).unwrap();
        assert_eq!(imp.sections.len(), 3);
        assert_eq!(imp.sections[2].label, SectionLabel::Chorus);
        let pts = "0\tintro\n20\tdrop\n";
        let imp = parse_labels(pts, 60.0).unwrap();
        assert_eq!((imp.sections[1].start_s, imp.sections[1].end_s), (20.0, 60.0));
    }

    #[test]
    fn own_json_roundtrips() {
        let mut a = Analysis { duration_s: 10.0, tempo_bpm: Some(100.0), beats: vec![0.6, 1.2], source: "dsp".into(), ..Default::default() };
        a.sections = vec![Section::new(0.0, 10.0, SectionLabel::Chorus)];
        let imp = parse_json(&serde_json::to_string(&a).unwrap(), 10.0).unwrap();
        assert_eq!(imp.format, "atmosify");
        assert_eq!(imp.sections, a.sections);
    }
}
