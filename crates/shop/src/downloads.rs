//! Downloads from the checkout window (docs/shop-design.md §4.13): it records each one here so
//! the GUI's Store tab, another process, can show it in Activity.

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::Home;
use crate::store;

pub const FILE: &str = "downloads.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Download {
    pub id: u64,
    pub at: u64,
    pub url: String,
    pub name: String,
    pub path: PathBuf,
    pub want: Option<u64>,
    /// `downloading`, `importing`, `filed`, `not used`, `failed`.
    pub state: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Downloads {
    pub next_id: u64,
    pub items: Vec<Download>,
}

pub fn load(home: &Home) -> Result<Downloads> {
    store::load(home, FILE)
}

pub fn start(home: &Home, url: &str, name: &str, path: PathBuf, want: Option<u64>) -> Result<u64> {
    let now = store::now();
    store::update(home, FILE, |d: &mut Downloads| {
        d.next_id += 1;
        let id = d.next_id;
        d.items.push(Download { id, at: now, url: url.to_string(), name: name.to_string(), path, want, state: "downloading".into(), note: String::new() });
        let cut = d.items.len().saturating_sub(50);
        d.items.drain(..cut);
        id
    })
}

pub fn set(home: &Home, id: u64, state: &str, note: &str) -> Result<()> {
    store::update(home, FILE, |d: &mut Downloads| {
        if let Some(x) = d.items.iter_mut().find(|x| x.id == id) {
            x.state = state.to_string();
            x.note = note.to_string();
        }
    })
}

/// Still on its way: downloading, or being filed (in the last half hour: an entry a crash left
/// behind doesn't count forever).
pub fn busy(home: &Home) -> bool {
    let now = store::now();
    load(home).is_ok_and(|d| d.items.iter().any(|x| (x.state == "downloading" || x.state == "importing") && now.saturating_sub(x.at) < 1800))
}
