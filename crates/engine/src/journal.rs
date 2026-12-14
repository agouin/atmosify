//! The local knob journal and snapshots (DESIGN §9.6, §15.5): raw material for distilling the
//! future Simple mode. Local only; nothing leaves the machine.

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use atmosify_core::{Overrides, ParamValues, Value};
use serde::Serialize;

use crate::ingest::data_dir;

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Entry<'a> {
    Knob { ts: f64, track: &'a str, preset: &'a str, param: &'a str, value: &'a Value, preset_value: Option<&'a Value> },
    Preset { ts: f64, track: &'a str, preset: &'a str },
    Snapshot { ts: f64, track: &'a str, file: &'a str },
}

fn append(e: &Entry) -> Result<()> {
    let Some(dir) = data_dir() else { return Ok(()) };
    std::fs::create_dir_all(&dir)?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("journal.jsonl"))?;
    writeln!(f, "{}", serde_json::to_string(e)?)?;
    Ok(())
}

pub fn knob(track_hash: &str, preset: &str, param: &str, value: &Value, preset_value: Option<&Value>) {
    if let Err(e) = append(&Entry::Knob { ts: now(), track: track_hash, preset, param, value, preset_value }) {
        tracing::warn!("journal: {e}");
    }
}

pub fn preset(track_hash: &str, preset: &str) {
    if let Err(e) = append(&Entry::Preset { ts: now(), track: track_hash, preset }) {
        tracing::warn!("journal: {e}");
    }
}

#[derive(Serialize)]
pub struct Snapshot<'a> {
    pub ts: f64,
    pub track_hash: &'a str,
    pub track: &'a str,
    pub genre: Option<&'a str>,
    pub preset: &'a str,
    /// Where on the Faithful ↔ Wow slider you'd put this (0..1).
    pub slider: f32,
    pub note: &'a str,
    pub params: &'a ParamValues,
    /// Per-layer overrides in effect.
    pub layers: &'a Overrides,
    /// Rendered from neural stems.
    pub stems: bool,
}

/// Save a 📌 snapshot; returns its path.
pub fn snapshot(s: &Snapshot) -> Result<PathBuf> {
    let dir = data_dir().ok_or_else(|| anyhow::anyhow!("no data dir"))?.join("snapshots");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}-{}.json", s.ts as u64, &s.track_hash[..8.min(s.track_hash.len())]));
    std::fs::write(&path, serde_json::to_string_pretty(s)?)?;
    let _ = append(&Entry::Snapshot { ts: s.ts, track: s.track_hash, file: &path.to_string_lossy() });
    Ok(path)
}

pub fn timestamp() -> f64 {
    now()
}
