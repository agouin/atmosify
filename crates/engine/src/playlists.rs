//! Playlists of the render library (DESIGN §14.4): named, ordered lists of songs, kept in
//! `playlists.json` in the library's folder, so they go where the renders go. Songs are listed by
//! their library key (the input's hash), so a playlist survives re-renders and renamed files.
//!
//! The GUI and the standalone Player may both have the folder open: every edit is applied to the
//! file as it is now ([`update`]) and replaces it atomically, and each follows the other's edits
//! by the file's [`stamp`].

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const FILE: &str = "playlists.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// `library::Song::key`.
    pub key: String,
    /// The song's title when it was added (names it while its renders aren't in the folder).
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    /// Unique, ignoring case.
    pub name: String,
    /// In play order; each song once.
    #[serde(default)]
    pub songs: Vec<Entry>,
}

impl Playlist {
    pub fn contains(&self, key: &str) -> bool {
        self.songs.iter().any(|e| e.key == key)
    }
}

/// The folder's playlists, in the order they were made.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlists {
    #[serde(default)]
    pub playlists: Vec<Playlist>,
}

impl Playlists {
    pub fn get(&self, name: &str) -> Option<&Playlist> {
        self.playlists.iter().find(|p| p.name == name)
    }

    fn get_mut(&mut self, name: &str) -> Result<&mut Playlist> {
        self.playlists.iter_mut().find(|p| p.name == name).with_context(|| format!("there's no playlist “{name}” any more"))
    }

    /// `name` trimmed, if a playlist may take it (`except`: the one being renamed).
    pub fn check_name(&self, name: &str, except: Option<&str>) -> Result<String> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a playlist needs a name");
        }
        let lower = name.to_lowercase();
        if let Some(p) = self.playlists.iter().find(|p| Some(p.name.as_str()) != except && p.name.to_lowercase() == lower) {
            bail!("there's already a playlist “{}”", p.name);
        }
        Ok(name.to_string())
    }

    pub fn create(&mut self, name: &str) -> Result<()> {
        let name = self.check_name(name, None)?;
        self.playlists.push(Playlist { name, songs: vec![] });
        Ok(())
    }

    pub fn rename(&mut self, name: &str, to: &str) -> Result<()> {
        let to = self.check_name(to, Some(name))?;
        self.get_mut(name)?.name = to;
        Ok(())
    }

    pub fn delete(&mut self, name: &str) {
        self.playlists.retain(|p| p.name != name);
    }

    /// Add a song at the end; one that's already there keeps its place.
    pub fn add(&mut self, name: &str, key: &str, title: &str) -> Result<()> {
        let p = self.get_mut(name)?;
        if !p.contains(key) {
            p.songs.push(Entry { key: key.into(), title: title.into() });
        }
        Ok(())
    }

    pub fn remove(&mut self, name: &str, key: &str) -> Result<()> {
        self.get_mut(name)?.songs.retain(|e| e.key != key);
        Ok(())
    }
}

pub fn path(folder: &Path) -> PathBuf {
    folder.join(FILE)
}

/// Changes whenever the folder's playlists are written; `None` without any.
pub fn stamp(folder: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path(folder)).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The folder's playlists (none without the file).
pub fn load(folder: &Path) -> Result<Playlists> {
    let p = path(folder);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Playlists::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
    };
    serde_json::from_str(&text).with_context(|| format!("reading {}", p.display()))
}

/// Edit the folder's playlists and return them as written. Nothing is written when `edit` fails,
/// or when the file is there but can't be read.
pub fn update(folder: &Path, edit: impl FnOnce(&mut Playlists) -> Result<()>) -> Result<Playlists> {
    let mut all = load(folder)?;
    edit(&mut all)?;
    let p = path(folder);
    let tmp = folder.join(format!(".{FILE}.{}.tmp", std::process::id()));
    std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(&tmp, serde_json::to_string_pretty(&all)? + "\n"))
        .and_then(|()| std::fs::rename(&tmp, &p))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .with_context(|| format!("writing {}", p.display()))?;
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("atmosify-playlists-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn edits_are_kept_in_the_folder() {
        let d = folder("edits");
        assert_eq!(load(&d).unwrap(), Playlists::default());
        assert_eq!(stamp(&d), None);
        // The folder is made when needed.
        update(&d, |p| p.create("  Christmas ")).unwrap();
        update(&d, |p| p.add("Christmas", "h1", "Mariah Carey - All I Want")).unwrap();
        update(&d, |p| p.add("Christmas", "h2", "Brenda Lee - Rockin'")).unwrap();
        let p = update(&d, |p| p.add("Christmas", "h1", "again")).unwrap();
        assert_eq!(p, load(&d).unwrap());
        let keys = |p: &Playlists, n: &str| p.get(n).unwrap().songs.iter().map(|e| e.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&p, "Christmas"), ["h1", "h2"], "each song once, in the order added");
        assert!(stamp(&d).is_some());

        update(&d, |p| p.rename("Christmas", "christmas")).unwrap();
        let p = update(&d, |p| p.remove("christmas", "h1")).unwrap();
        assert_eq!(keys(&p, "christmas"), ["h2"]);
        let p = update(&d, |p| {
            p.delete("christmas");
            Ok(())
        })
        .unwrap();
        assert!(p.playlists.is_empty());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temporary files left");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn names_are_unique_and_not_empty() {
        let mut p = Playlists::default();
        p.create("Bass").unwrap();
        p.create("Calm").unwrap();
        assert!(p.create("bass ").is_err());
        assert!(p.create("  ").is_err());
        assert!(p.rename("Calm", "BASS").is_err());
        assert!(p.add("gone", "h", "t").is_err());
        assert_eq!(p.playlists.len(), 2);
    }

    #[test]
    fn an_unreadable_file_is_left_alone() {
        let d = folder("broken");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(path(&d), "{oops").unwrap();
        assert!(load(&d).is_err());
        assert!(update(&d, |p| p.create("x")).is_err());
        assert_eq!(std::fs::read_to_string(path(&d)).unwrap(), "{oops");
        std::fs::remove_dir_all(&d).ok();
    }
}
