//! The source library: lossless originals filed under the music folder, and an index of them
//! keyed by content hash (blake3, as `ingest::hash_file`), so nothing is filed or bought twice.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::Home;
use crate::store;
use crate::tags::Tags;

pub const FILE: &str = "library.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Content hash of the filed file (the render's `input_hash`).
    pub hash: String,
    /// Content hash of the download, when packing changed the bytes (WAV → FLAC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    pub path: PathBuf,
    pub tags: Tags,
    /// e.g. `FLAC 44.1k/16 · 3:48`.
    pub format: String,
    pub duration_s: f64,
    /// Where it came from: the download's file name (and the ZIP it was in).
    pub origin: String,
    pub added: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Index {
    pub entries: BTreeMap<String, Entry>,
}

impl Index {
    pub fn load(home: &Home) -> Result<Index> {
        store::load(home, FILE)
    }

    /// An entry whose filed or downloaded bytes have this hash.
    pub fn find(&self, hash: &str) -> Option<&Entry> {
        self.entries.get(hash).or_else(|| self.entries.values().find(|e| e.source_hash.as_deref() == Some(hash)))
    }
}

pub fn add(home: &Home, e: Entry) -> Result<()> {
    store::update(home, FILE, |ix: &mut Index| {
        ix.entries.insert(e.hash.clone(), e);
    })
}

/// `<library>/<Album Artist>/<Album>/<NN> <Title>.<ext>`; singles without an album go to
/// `<Artist>/Singles/`, and anything without tags keeps its own name under `Unsorted/`.
pub fn dest_path(library: &Path, tags: &Tags, fallback_name: &str, ext: &str) -> PathBuf {
    let artist = tags.album_artist.as_deref().or(tags.artist.as_deref());
    let Some(title) = tags.title.as_deref() else {
        return library.join("Unsorted").join(format!("{}.{ext}", component(fallback_name)));
    };
    let artist = artist.map(component).unwrap_or_else(|| "Unknown Artist".into());
    let album = tags.album.as_deref().map(component).unwrap_or_else(|| "Singles".into());
    let name = match (tags.disc, tags.track) {
        (Some(d), Some(n)) if d > 1 => format!("{d}-{n:02} {}", component(title)),
        (_, Some(n)) => format!("{n:02} {}", component(title)),
        _ => component(title),
    };
    library.join(artist).join(album).join(format!("{name}.{ext}"))
}

/// A safe single path component: no separators or control characters, no leading dots,
/// at most 120 characters.
pub fn component(s: &str) -> String {
    let mut out: String = s.chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c }).collect();
    out = out.trim().trim_start_matches('.').trim().to_string();
    if out.chars().count() > 120 {
        out = out.chars().take(120).collect::<String>().trim_end().to_string();
    }
    if out.is_empty() { "_".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let lib = Path::new("/m");
        let t = Tags { artist: Some("Bad Computer".into()), title: Some("Riddle".into()), ..Default::default() };
        assert_eq!(dest_path(lib, &t, "x", "flac"), PathBuf::from("/m/Bad Computer/Singles/Riddle.flac"));
        let t = Tags { album: Some("Somewhere New".into()), track: Some(3), title: Some("Your Spell".into()), ..t };
        assert_eq!(dest_path(lib, &t, "x", "flac"), PathBuf::from("/m/Bad Computer/Somewhere New/03 Your Spell.flac"));
        let t = Tags { album_artist: Some("Various Artists".into()), disc: Some(2), track: Some(1), ..t };
        assert_eq!(dest_path(lib, &t, "x", "flac"), PathBuf::from("/m/Various Artists/Somewhere New/2-01 Your Spell.flac"));
        assert_eq!(dest_path(lib, &Tags::default(), "track 7", "wav"), PathBuf::from("/m/Unsorted/track 7.wav"));
    }

    #[test]
    fn components_are_safe() {
        assert_eq!(component("AC/DC"), "AC_DC");
        assert_eq!(component("../etc"), "_etc");
        assert_eq!(component("..."), "_");
        assert_eq!(component("  .hidden "), "hidden");
        assert_eq!(component(&"x".repeat(300)).len(), 120);
    }
}
