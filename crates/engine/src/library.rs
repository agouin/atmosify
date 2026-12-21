//! The render library (DESIGN §14.4): the finished Atmosify renders under a music folder, found by
//! their provenance sidecars (`… [Layout].atmosify.json`). Export writes the sidecar only after
//! the audio file is complete, so a sidecar means the render is ready to play. The Player polls
//! the folder: directories whose mtime hasn't changed are not re-read, so a poll of a large
//! library is one `stat` per directory.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use atmosify_core::project::AtmosEncode;
use serde::Deserialize;

use crate::bitstream;
use crate::ingest::{self, Probe};

pub const SIDECAR_SUFFIX: &str = ".atmosify.json";
/// Media extensions a sidecar can describe, in lookup order.
const MEDIA_EXT: &[&str] = &["mp4", "flac", "wav", "m4a", "mka", "mkv", "ec3", "eac3", "ac3", "thd"];
const MAX_DEPTH: usize = 16;

/// Dolby decoders play a stream at its dialnorm, which MediaConvert sets from the measured
/// loudness: dialogue (≈ programme loudness) comes out at −31 dBFS.
pub const DOLBY_REFERENCE_LUFS: f32 = -31.0;

/// The parts of a provenance sidecar the Player shows. Lenient: every field is optional, so
/// sidecars from older and newer versions still list.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SidecarInfo {
    pub version: String,
    pub input: String,
    pub input_hash: String,
    pub preset: String,
    pub layout: String,
    pub channel_order: Vec<String>,
    pub room: String,
    pub integrated_lufs: Option<f32>,
    pub true_peak_dbtp: Option<f32>,
    pub separation: Option<String>,
    pub atmos: Option<AtmosEncode>,
}

#[derive(Clone, Debug)]
pub struct Render {
    pub media: PathBuf,
    pub sidecar: PathBuf,
    pub info: SidecarInfo,
    /// The sidecar's mtime: when the render finished.
    pub finished: SystemTime,
    /// ffprobe of the media (filled in after the listing; `None` until then or on failure).
    pub probe: Option<Probe>,
}

impl Render {
    fn ext(&self) -> String {
        self.media.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
    }

    /// An AC-3 / E-AC-3 (Atmos) / TrueHD stream: bitstreamed to an AVR, decoded elsewhere.
    pub fn is_dolby(&self) -> bool {
        match &self.probe {
            Some(p) if !p.codec.is_empty() => bitstream::burst_for(&p.codec).is_some(),
            _ => self.info.atmos.is_some() || matches!(self.ext().as_str(), "mp4" | "ec3" | "eac3" | "ac3" | "thd"),
        }
    }

    pub fn is_atmos(&self) -> bool {
        self.info.atmos.is_some() || self.probe.as_ref().and_then(|p| p.profile.as_deref()).is_some_and(|p| p.contains("Atmos"))
    }

    pub fn is_binaural(&self) -> bool {
        self.info.layout.eq_ignore_ascii_case("binaural")
    }

    /// Channels in the file (PCM), or 0 when unknown / a bitstream.
    pub fn channels(&self) -> u32 {
        match &self.probe {
            Some(p) if p.channels > 0 => p.channels,
            _ if self.is_dolby() => 0,
            _ => self.info.channel_order.len() as u32,
        }
    }

    pub fn duration_s(&self) -> Option<f64> {
        self.probe.as_ref().map(|p| p.duration_s).filter(|d| *d > 0.0)
    }

    /// The layout label: `Atmos 5.1.2-FH`, `5.1.2-RH`, `Stereo`, `Binaural`, …
    pub fn label(&self) -> String {
        if !self.info.layout.is_empty() {
            return self.info.layout.clone();
        }
        bracket(&self.media).unwrap_or_else(|| self.ext().to_uppercase())
    }

    /// The song's name: the render's file name without ` [Layout]`.
    pub fn title(&self) -> String {
        let stem = self.media.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let base = match stem.rfind(" [") {
            Some(i) if stem.ends_with(']') => stem[..i].to_string(),
            _ => stem,
        };
        dedupe_artist(&base)
    }

    /// Renders of the same input file group into one song.
    pub fn song_key(&self) -> String {
        if self.info.input_hash.is_empty() { self.title() } else { self.info.input_hash.clone() }
    }

    /// Loudness at a fixed volume: a Dolby stream bitstreamed to the AVR plays at its dialnorm
    /// (MediaConvert sets it from the measured loudness, so it lands near −31 LUFS); everything
    /// else plays at its own integrated loudness.
    pub fn heard_lufs(&self, bitstreamed: bool) -> Option<f32> {
        let l = self.info.integrated_lufs.filter(|l| l.is_finite() && *l < 0.0)?;
        Some(if bitstreamed && self.is_dolby() { dialnormed(l) } else { l })
    }

    /// Sort rank for a song's versions (lower first): on HDMI, Atmos, then multichannel by
    /// channel count, then stereo and binaural; elsewhere stereo and binaural first.
    pub fn rank(&self, hdmi: bool) -> u32 {
        let ch = self.channels();
        let class = if self.is_dolby() {
            0
        } else if self.is_binaural() {
            3
        } else if ch == 2 {
            2
        } else {
            1
        };
        let class = if hdmi {
            class
        } else {
            match class {
                2 => 0,
                3 => 1,
                0 => 2,
                _ => 3,
            }
        };
        class * 100 + (99 - ch.min(99))
    }
}

/// What a Dolby decoder does with a stream whose dialnorm was set to its loudness `l`: dialnorm
/// spans −31…−1 dB, and the decoder attenuates by 31 + dialnorm.
pub fn dialnormed(l: f32) -> f32 {
    l - (31.0 + l.clamp(-31.0, -1.0))
}

/// `Artist - Artist - Title` (a title tag that already carried the artist) → `Artist - Title`.
fn dedupe_artist(s: &str) -> String {
    let parts: Vec<&str> = s.splitn(3, " - ").collect();
    if parts.len() == 3 && parts[0] == parts[1] { format!("{} - {}", parts[0], parts[2]) } else { s.to_string() }
}

fn bracket(p: &Path) -> Option<String> {
    let stem = p.file_stem()?.to_string_lossy().into_owned();
    let i = stem.rfind(" [")?;
    stem.ends_with(']').then(|| stem[i + 2..stem.len() - 1].to_string())
}

/// One song and its renders (best first for HDMI).
#[derive(Clone, Debug)]
pub struct Song {
    pub key: String,
    pub title: String,
    pub renders: Vec<Render>,
    /// The latest render's finish time.
    pub newest: SystemTime,
    /// When the song first appeared: its earliest render's finish time. Songs are listed in this
    /// order, oldest first, so a new song joins the end of the list (the play order) and a new
    /// version of a song already there keeps its place.
    pub added: SystemTime,
}

impl Song {
    /// Index of the version to play on this kind of output.
    pub fn preferred(&self, hdmi: bool) -> Option<usize> {
        (0..self.renders.len()).min_by_key(|&i| self.renders[i].rank(hdmi))
    }

    pub fn duration_s(&self) -> Option<f64> {
        self.renders.iter().find_map(|r| r.duration_s())
    }
}

#[derive(Clone)]
struct DirEntry {
    mtime: SystemTime,
    subdirs: Vec<PathBuf>,
    sidecars: Vec<PathBuf>,
}

/// Incremental scanner of one folder.
pub struct Scanner {
    root: PathBuf,
    dirs: HashMap<PathBuf, DirEntry>,
    renders: HashMap<PathBuf, Render>,
}

fn read_dir(dir: &Path, mtime: SystemTime) -> DirEntry {
    let mut e = DirEntry { mtime, subdirs: vec![], sidecars: vec![] };
    let Ok(rd) = std::fs::read_dir(dir) else { return e };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = ent.path();
        let is_dir = match ent.file_type() {
            Ok(t) if t.is_symlink() => path.is_dir(),
            Ok(t) => t.is_dir(),
            Err(_) => false,
        };
        if is_dir {
            e.subdirs.push(path);
        } else if name.ends_with(SIDECAR_SUFFIX) {
            e.sidecars.push(path);
        }
    }
    e
}

/// The media file a sidecar describes (`X.atmosify.json` → `X.mp4`, `X.flac`, …).
pub fn media_for(sidecar: &Path) -> Option<PathBuf> {
    let name = sidecar.file_name()?.to_string_lossy();
    let base = name.strip_suffix(SIDECAR_SUFFIX)?;
    MEDIA_EXT.iter().map(|e| sidecar.with_file_name(format!("{base}.{e}"))).find(|p| p.is_file())
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Scanner {
    pub fn new(root: impl Into<PathBuf>) -> Scanner {
        Scanner { root: root.into(), dirs: HashMap::new(), renders: HashMap::new() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Re-scan the folder. Returns whether the set of renders (or any sidecar) changed.
    pub fn scan(&mut self) -> bool {
        let mut live_dirs = HashSet::new();
        let mut sidecars = vec![];
        let mut stack = vec![(self.root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Some(m) = mtime(&dir) else { continue };
            if !live_dirs.insert(dir.clone()) {
                continue;
            }
            let entry = match self.dirs.get(&dir) {
                Some(e) if e.mtime == m => e.clone(),
                _ => {
                    let e = read_dir(&dir, m);
                    self.dirs.insert(dir.clone(), e.clone());
                    e
                }
            };
            sidecars.extend(entry.sidecars);
            if depth < MAX_DEPTH {
                stack.extend(entry.subdirs.into_iter().map(|d| (d, depth + 1)));
            }
        }
        self.dirs.retain(|d, _| live_dirs.contains(d));

        let mut changed = false;
        let mut live = HashSet::new();
        for sc in sidecars {
            let Some(m) = mtime(&sc) else { continue };
            let Some(media) = media_for(&sc) else { continue };
            live.insert(sc.clone());
            if self.renders.get(&sc).is_some_and(|r| r.finished == m && r.media == media) {
                continue;
            }
            let info = match std::fs::read_to_string(&sc).map_err(anyhow::Error::from).and_then(|t| Ok(serde_json::from_str::<SidecarInfo>(&t)?)) {
                Ok(i) => i,
                Err(e) => {
                    tracing::debug!("skipping {}: {e:#}", sc.display());
                    live.remove(&sc);
                    continue;
                }
            };
            self.renders.insert(sc.clone(), Render { media, sidecar: sc, info, finished: m, probe: None });
            changed = true;
        }
        let before = self.renders.len();
        self.renders.retain(|k, _| live.contains(k));
        changed || self.renders.len() != before
    }

    /// Probe renders that haven't been yet (ffprobe, ~50 ms each), up to `max`. Returns how many
    /// were probed.
    pub fn probe_some(&mut self, max: usize) -> usize {
        let todo: Vec<PathBuf> = self.renders.iter().filter(|(_, r)| r.probe.is_none()).map(|(k, _)| k.clone()).take(max).collect();
        for k in &todo {
            let media = self.renders[k].media.clone();
            let p = ingest::probe(&media).unwrap_or_else(|e| {
                tracing::debug!("probe {}: {e:#}", media.display());
                // Remember the failure so it isn't retried every poll.
                Probe::default()
            });
            if let Some(r) = self.renders.get_mut(k) {
                r.probe = Some(p);
            }
        }
        todo.len()
    }

    /// The renders grouped by song, most recently finished first.
    pub fn songs(&self) -> Vec<Song> {
        let mut by_key: HashMap<String, Song> = HashMap::new();
        for r in self.renders.values() {
            let s = by_key.entry(r.song_key()).or_insert_with(|| Song { key: r.song_key(), title: r.title(), renders: vec![], newest: r.finished, added: r.finished });
            s.newest = s.newest.max(r.finished);
            s.added = s.added.min(r.finished);
            s.renders.push(r.clone());
        }
        let mut songs: Vec<Song> = by_key.into_values().collect();
        for s in &mut songs {
            s.renders.sort_by(|a, b| a.rank(true).cmp(&b.rank(true)).then_with(|| a.label().cmp(&b.label())));
            // The newest render names the song (its tags may have been fixed since).
            if let Some(r) = s.renders.iter().max_by_key(|r| r.finished) {
                s.title = r.title();
            }
        }
        songs.sort_by(|a, b| a.added.cmp(&b.added).then_with(|| a.title.cmp(&b.title)));
        songs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sidecar(layout: &str, hash: &str, lufs: f32, atmos: bool) -> String {
        let a = if atmos {
            r#","atmos":{"encoder":"x","coding_mode":"CODING_MODE_5_1_4","bitrate_kbps":768,"job_id":"j","region":"r","stream_profile":"Dolby Digital Plus + Dolby Atmos","billed_seconds":10.0,"estimated_usd":0.01}"#
        } else {
            ""
        };
        let order = if layout == "Stereo" { r#"["L","R"]"# } else { r#"["L","R","C","LFE","Ls","Rs","Lrh","Rrh"]"# };
        format!(r#"{{"input":"Song.flac","input_hash":"{hash}","preset":"Max Wow","layout":"{layout}","channel_order":{order},"integrated_lufs":{lufs},"params":{{}}{a}}}"#)
    }

    #[test]
    fn finds_renders_by_sidecar_and_tracks_changes() {
        let root = std::env::temp_dir().join(format!("atmosify-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let out = root.join("Artist/atmosify");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        // A render whose sidecar isn't written yet is not listed.
        std::fs::write(out.join("A - A - Song [Atmos 5.1.2-FH].mp4"), b"x").unwrap();
        std::fs::write(root.join(".hidden/X [5.1].flac"), b"x").unwrap();
        std::fs::write(root.join(".hidden/X [5.1].atmosify.json"), sidecar("5.1", "h2", -10.0, false)).unwrap();
        let mut s = Scanner::new(&root);
        assert!(!s.scan());
        assert!(s.songs().is_empty());

        std::fs::write(out.join("A - A - Song [Atmos 5.1.2-FH].atmosify.json"), sidecar("Atmos 5.1.2-FH", "h1", -18.0, true)).unwrap();
        assert!(s.scan(), "the sidecar's arrival is a change");
        std::fs::write(out.join("A - A - Song [5.1.2-RH].flac"), b"x").unwrap();
        std::fs::write(out.join("A - A - Song [5.1.2-RH].atmosify.json"), sidecar("5.1.2-RH", "h1", -9.0, false)).unwrap();
        std::fs::write(out.join("A - A - Song [Stereo].flac"), b"x").unwrap();
        std::fs::write(out.join("A - A - Song [Stereo].atmosify.json"), sidecar("Stereo", "h1", -9.0, false)).unwrap();
        assert!(s.scan());
        assert!(!s.scan(), "nothing changed");

        let songs = s.songs();
        assert_eq!(songs.len(), 1, "versions of one input group together");
        let song = &songs[0];
        assert_eq!(song.title, "A - Song");
        let labels: Vec<String> = song.renders.iter().map(|r| r.label()).collect();
        assert_eq!(labels, ["Atmos 5.1.2-FH", "5.1.2-RH", "Stereo"]);
        assert_eq!(song.renders[song.preferred(true).unwrap()].label(), "Atmos 5.1.2-FH");
        assert_eq!(song.renders[song.preferred(false).unwrap()].label(), "Stereo");
        // The AVR plays the Atmos file at dialnorm (≈ −31), the PCM at its own −9.
        assert_eq!(song.renders[0].heard_lufs(true), Some(-31.0));
        assert_eq!(song.renders[1].heard_lufs(true), Some(-9.0));

        std::fs::remove_file(out.join("A - A - Song [Stereo].flac")).unwrap();
        assert!(s.scan(), "a deleted media file drops its render");
        assert_eq!(s.songs()[0].renders.len(), 2);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn new_songs_join_the_end_and_new_versions_keep_their_place() {
        let root = std::env::temp_dir().join(format!("atmosify-lib-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let t0 = SystemTime::now() - std::time::Duration::from_secs(3600);
        let render = |name: &str, hash: &str, layout: &str, mins: u64| {
            let media = root.join(format!("{name} [{layout}].flac"));
            let side = root.join(format!("{name} [{layout}].atmosify.json"));
            std::fs::write(&media, b"x").unwrap();
            std::fs::write(&side, sidecar(layout, hash, -9.0, false)).unwrap();
            let f = std::fs::File::options().write(true).open(&side).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(60 * mins)).unwrap();
        };
        render("A - Old", "h1", "5.1.2-RH", 0);
        render("A - New", "h2", "5.1.2-RH", 10);
        let mut s = Scanner::new(&root);
        s.scan();
        let titles = |s: &Scanner| s.songs().iter().map(|x| x.title.clone()).collect::<Vec<_>>();
        assert_eq!(titles(&s), ["A - Old", "A - New"], "oldest first: the newest is next in line");
        // A new version of the old song doesn't move it to the end.
        render("A - Old", "h1", "Stereo", 20);
        s.scan();
        assert_eq!(titles(&s), ["A - Old", "A - New"]);
        assert_eq!(s.songs()[0].renders.len(), 2);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn dialnorm_attenuation() {
        assert_eq!(dialnormed(-18.0), -31.0);
        assert_eq!(dialnormed(-9.0), -31.0);
        assert_eq!(dialnormed(-35.0), -35.0, "never boosted");
        assert_eq!(dialnormed(0.0), -30.0, "dialnorm stops at −1");
    }

    #[test]
    fn titles() {
        assert_eq!(dedupe_artist("Bad Computer - Bad Computer - Can't Heal You"), "Bad Computer - Can't Heal You");
        assert_eq!(dedupe_artist("Bad Computer - New Dawn"), "Bad Computer - New Dawn");
        assert_eq!(bracket(Path::new("/x/Song [Atmos 5.1.4].mp4")).as_deref(), Some("Atmos 5.1.4"));
    }
}
