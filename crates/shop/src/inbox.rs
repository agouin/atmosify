//! The Downloads watcher (docs/shop-design.md §4.6). It polls, like the Player (D21): no inotify
//! dependency, and it works on any filesystem. Only the top level of each inbox folder is read,
//! and only files that arrived after the inbox first ran; a download counts once its size and
//! mtime have held for `settle_ms` and the browser's `.part`/`.crdownload` is gone.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::{Home, ShopConfig};
use crate::import::{AUDIO_EXT, LOSSY_EXT, ext_of};
use crate::store;

pub const FILE: &str = "inbox.json";

/// Browser download-in-progress suffixes.
const TEMP_EXT: &[&str] = &["part", "crdownload", "tmp", "download", "partial", "opdownload"];

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// Unix seconds when the inbox first ran: anything older is never touched.
    pub watermark: u64,
    /// Files already handled, by path: (size, mtime) tell a re-download apart.
    pub seen: BTreeMap<String, Seen>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Seen {
    pub size: u64,
    pub mtime_ns: i128,
    pub at: u64,
    pub outcome: String,
}

/// A file's identity for settling and for `seen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub mtime_ns: i128,
}

pub struct Watcher {
    home: Home,
    folders: Vec<PathBuf>,
    settle: Duration,
    pending: HashMap<PathBuf, (Stamp, Instant)>,
    missing_warned: Vec<PathBuf>,
}

impl Watcher {
    /// Starts the inbox; the first run ever sets the watermark to now.
    pub fn new(home: &Home, cfg: &ShopConfig) -> Result<Watcher> {
        let now = store::now();
        store::update(home, FILE, |s: &mut State| {
            if s.watermark == 0 {
                s.watermark = now;
            }
        })?;
        Ok(Watcher { home: home.clone(), folders: cfg.inbox.clone(), settle: Duration::from_millis(cfg.settle_ms), pending: HashMap::new(), missing_warned: vec![] })
    }

    /// Downloads that are finished and not handled yet.
    pub fn poll(&mut self) -> Result<Vec<(PathBuf, Stamp)>> {
        let state: State = store::load(&self.home, FILE)?;
        let mut ready = vec![];
        let mut alive = vec![];
        for dir in self.folders.clone() {
            let rd = match std::fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    if !self.missing_warned.contains(&dir) {
                        tracing::warn!("inbox {}: {e}", dir.display());
                        self.missing_warned.push(dir.clone());
                    }
                    continue;
                }
            };
            for e in rd.flatten() {
                let path = e.path();
                let Some((stamp, changed_s)) = candidate(&path) else { continue };
                // ctime as well as mtime: browsers may stamp a download with the server's
                // Last-Modified, but the rename that finishes it sets ctime to now.
                if changed_s < state.watermark as i64 {
                    continue;
                }
                if state.seen.get(&path.to_string_lossy().into_owned()).is_some_and(|s| s.size == stamp.size && s.mtime_ns == stamp.mtime_ns) {
                    continue;
                }
                alive.push(path.clone());
                match self.pending.get(&path) {
                    Some((s, since)) if *s == stamp => {
                        if since.elapsed() >= self.settle {
                            ready.push((path, stamp));
                        }
                    }
                    _ => {
                        self.pending.insert(path, (stamp, Instant::now()));
                    }
                }
            }
        }
        self.pending.retain(|p, _| alive.contains(p));
        for (p, _) in &ready {
            self.pending.remove(p);
        }
        Ok(ready)
    }

    /// Downloads still settling.
    pub fn settling(&self) -> usize {
        self.pending.len()
    }

    pub fn mark(&self, path: &Path, stamp: Stamp, outcome: &str) -> Result<()> {
        let key = path.to_string_lossy().into_owned();
        let seen = Seen { size: stamp.size, mtime_ns: stamp.mtime_ns, at: store::now(), outcome: outcome.to_string() };
        store::update(&self.home, FILE, |s: &mut State| {
            s.seen.insert(key, seen);
            // Keep the file bounded: forget the oldest beyond 2000.
            while s.seen.len() > 2000 {
                let Some(k) = s.seen.iter().min_by_key(|(_, v)| v.at).map(|(k, _)| k.clone()) else { break };
                s.seen.remove(&k);
            }
        })
    }
}

/// A regular, visible, non-empty file with an audio or ZIP extension whose download is done:
/// its stamp and its last change (max of mtime and ctime, Unix seconds).
fn candidate(path: &Path) -> Option<(Stamp, i64)> {
    let name = path.file_name()?.to_string_lossy();
    if name.starts_with('.') {
        return None;
    }
    let ext = ext_of(path);
    if TEMP_EXT.contains(&ext.as_str()) || !(AUDIO_EXT.contains(&ext.as_str()) || LOSSY_EXT.contains(&ext.as_str())) {
        return None;
    }
    let md = std::fs::symlink_metadata(path).ok()?;
    if !md.file_type().is_file() || md.len() == 0 {
        return None;
    }
    // Firefox makes the final (empty) file first and writes `name.part`; Chrome `.crdownload`.
    for t in ["part", "crdownload"] {
        if path.with_file_name(format!("{name}.{t}")).exists() {
            return None;
        }
    }
    let mtime_ns = md.mtime() as i128 * 1_000_000_000 + md.mtime_nsec() as i128;
    Some((Stamp { size: md.len(), mtime_ns }, md.mtime().max(md.ctime())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> (PathBuf, Home, ShopConfig) {
        let d = std::env::temp_dir().join(format!("atmosify-shop-inbox-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Downloads")).unwrap();
        let home = Home::at(&d);
        let cfg = ShopConfig { inbox: vec![d.join("Downloads")], settle_ms: 150, ..ShopConfig::default() };
        (d, home, cfg)
    }

    #[test]
    fn settles_ignores_old_temp_and_seen_files() {
        let (d, home, cfg) = setup("settle");
        let dl = d.join("Downloads");
        // There before the first run: never touched.
        std::fs::write(dl.join("old.wav"), b"old").unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let mut w = Watcher::new(&home, &cfg).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(dl.join("new.flac"), b"new").unwrap();
        std::fs::write(dl.join("notes.txt"), b"text").unwrap();
        std::fs::write(dl.join("song.wav"), b"").unwrap();
        std::fs::write(dl.join("song.wav.part"), b"partial").unwrap();
        std::fs::write(dl.join("x.flac.crdownload"), b"partial").unwrap();
        assert!(w.poll().unwrap().is_empty(), "first sight only starts the settle timer");
        assert_eq!(w.settling(), 1);
        std::thread::sleep(Duration::from_millis(200));
        let r = w.poll().unwrap();
        assert_eq!(r.iter().map(|(p, _)| p.file_name().unwrap().to_str().unwrap()).collect::<Vec<_>>(), vec!["new.flac"]);
        w.mark(&r[0].0, r[0].1, "filed").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(w.poll().unwrap().is_empty() && w.settling() == 0, "a handled file is not offered again");
        // The browser finishes the Firefox-style download: it now appears.
        std::fs::remove_file(dl.join("song.wav.part")).unwrap();
        std::fs::write(dl.join("song.wav"), b"done").unwrap();
        w.poll().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(w.poll().unwrap().len(), 1);
        // A watermark survives restarts.
        let s: State = store::load(&home, FILE).unwrap();
        let w2 = Watcher::new(&home, &cfg).unwrap();
        drop(w2);
        let s2: State = store::load(&home, FILE).unwrap();
        assert_eq!(s.watermark, s2.watermark);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_growing_file_is_not_ready() {
        let (d, home, cfg) = setup("growing");
        let dl = d.join("Downloads");
        let mut w = Watcher::new(&home, &cfg).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let f = dl.join("album.zip");
        std::fs::write(&f, b"PK").unwrap();
        w.poll().unwrap();
        for i in 0..3 {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::write(&f, vec![0u8; 10 + i]).unwrap();
            assert!(w.poll().unwrap().is_empty());
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(w.poll().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
