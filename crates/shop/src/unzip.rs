//! Album downloads come as ZIPs. They are untrusted: only audio and cover images are extracted,
//! names that would escape the staging folder (absolute, `..`, symlinks) are skipped, and the
//! entry count and the bytes actually inflated are capped (docs/shop-design.md §4.4).

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::import::{AUDIO_EXT, IMAGE_EXT, ext_of};

pub const MAX_ENTRIES: usize = 2000;
pub const MAX_FILES: usize = 500;
pub const MAX_TOTAL: u64 = 4 << 30;

#[derive(Debug, Default)]
pub struct Extracted {
    pub audio: Vec<PathBuf>,
    pub images: Vec<PathBuf>,
    pub skipped: Vec<String>,
}

impl Extracted {
    /// The cover to embed: `cover.*` / `folder.*` / `front.*` first, else the largest image.
    pub fn cover(&self) -> Option<&Path> {
        let named = self.images.iter().find(|p| {
            let s = p.file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            ["cover", "folder", "front"].iter().any(|n| s == *n)
        });
        named.or_else(|| self.images.iter().max_by_key(|p| p.metadata().map(|m| m.len()).unwrap_or(0))).map(PathBuf::as_path)
    }
}

pub fn extract(zip: &Path, dest: &Path) -> Result<Extracted> {
    let f = File::open(zip).with_context(|| format!("opening {}", zip.display()))?;
    let mut ar = zip::ZipArchive::new(f).with_context(|| format!("{} is not a readable ZIP", zip.display()))?;
    if ar.len() > MAX_ENTRIES {
        bail!("{} has {} entries (limit {MAX_ENTRIES})", zip.display(), ar.len());
    }
    std::fs::create_dir_all(dest)?;
    let mut out = Extracted::default();
    let mut total = 0u64;
    let mut files = 0usize;
    for i in 0..ar.len() {
        let mut e = ar.by_index(i)?;
        if e.is_dir() {
            continue;
        }
        let raw = e.name().map(|c| c.into_owned()).unwrap_or_else(|_| "?".into());
        if e.is_symlink() {
            out.skipped.push(format!("{raw} (symlink)"));
            continue;
        }
        let Some(rel) = e.enclosed_name() else {
            out.skipped.push(format!("{raw} (unsafe path)"));
            continue;
        };
        let ext = ext_of(&rel);
        let is_audio = AUDIO_EXT.contains(&ext.as_str()) && ext != "zip";
        let is_image = IMAGE_EXT.contains(&ext.as_str());
        if !is_audio && !is_image {
            out.skipped.push(raw);
            continue;
        }
        // macOS resource forks: `__MACOSX/…/._name.flac`.
        if rel.components().any(|c| c.as_os_str() == "__MACOSX") || rel.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._")) {
            continue;
        }
        files += 1;
        if files > MAX_FILES {
            bail!("{} has more than {MAX_FILES} audio/image files", zip.display());
        }
        // Flatten: album ZIPs are flat anyway, and a flat staging folder can't collide with
        // anything outside it. Same-named files in different folders get a numeric suffix.
        let name = rel.file_name().map(PathBuf::from).context("entry without a file name")?;
        let target = unique(&dest.join(name));
        let mut w = File::create(&target).with_context(|| format!("creating {}", target.display()))?;
        // Count what actually inflates, not the header's claim.
        let budget = MAX_TOTAL.saturating_sub(total);
        let n = copy_limited(&mut e, &mut w, budget)?;
        total += n;
        if n > budget {
            drop(w);
            let _ = std::fs::remove_file(&target);
            bail!("{} inflates past {} GiB", zip.display(), MAX_TOTAL >> 30);
        }
        if is_audio {
            out.audio.push(target);
        } else {
            out.images.push(target);
        }
    }
    out.audio.sort();
    Ok(out)
}

/// Copy at most `budget + 1` bytes; the result tells the caller whether the budget was exceeded.
fn copy_limited(r: &mut impl Read, w: &mut impl Write, budget: u64) -> Result<u64> {
    let mut lim = r.take(budget.saturating_add(1));
    Ok(std::io::copy(&mut lim, w)?)
}

/// `a.flac` → `a (2).flac` while the name is taken.
pub fn unique(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| p.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|c| !c.exists())
        .expect("unbounded")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A stored (uncompressed) ZIP written by hand, so the test needs no zip writer: local
    /// headers + central directory + end record. Names are taken verbatim, `../` included.
    fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
                }
            }
            !c
        }
        let mut out = vec![];
        let mut central = vec![];
        for (name, data) in entries {
            let off = out.len() as u32;
            let crc = crc32(data);
            let n = name.len() as u16;
            let sz = data.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
            out.extend_from_slice(&sz.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&[20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&sz.to_le_bytes());
            central.extend_from_slice(&sz.to_le_bytes());
            central.extend_from_slice(&n.to_le_bytes());
            central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
            central.extend_from_slice(&off.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        let cd_len = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        let k = entries.len() as u16;
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("atmosify-shop-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn extracts_audio_and_covers_only_and_never_escapes() {
        let d = scratch("unzip");
        let zip = d.join("album.zip");
        std::fs::write(
            &zip,
            stored_zip(&[
                ("Artist - Album - 01 One.flac", b"one"),
                ("sub/Artist - Album - 02 Two.flac", b"two"),
                ("../../evil.flac", b"evil"),
                ("/abs/evil2.flac", b"evil"),
                ("cover.jpg", b"jpg"),
                ("run.sh", b"#!/bin/sh"),
                ("__MACOSX/._Artist - Album - 01 One.flac", b"fork"),
            ]),
        )
        .unwrap();
        let dest = d.join("staging");
        let x = extract(&zip, &dest).unwrap();
        let names: Vec<String> = x.audio.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        // `../../evil.flac` is refused; zip makes `/abs/evil2.flac` relative, so it stays inside.
        assert_eq!(names, vec!["Artist - Album - 01 One.flac", "Artist - Album - 02 Two.flac", "evil2.flac"]);
        assert_eq!(x.cover().unwrap().file_name().unwrap(), "cover.jpg");
        assert!(x.skipped.iter().any(|s| s.contains("../../evil.flac")));
        assert!(x.skipped.iter().any(|s| s == "run.sh"));
        // Nothing outside the staging folder.
        assert!(!d.join("evil.flac").exists() && !d.parent().unwrap().join("evil.flac").exists());
        for e in std::fs::read_dir(&dest).unwrap() {
            assert!(e.unwrap().path().starts_with(&dest));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn limited_copy_reports_overrun() {
        let mut out = vec![];
        let n = copy_limited(&mut Cursor::new(vec![0u8; 100]), &mut out, 10).unwrap();
        assert!(n > 10);
        let n = copy_limited(&mut Cursor::new(vec![0u8; 10]), &mut out, 10).unwrap();
        assert_eq!(n, 10);
    }

    #[test]
    fn unique_names() {
        let d = scratch("unique");
        let p = d.join("a.flac");
        assert_eq!(unique(&p), p);
        std::fs::write(&p, b"x").unwrap();
        assert_eq!(unique(&p), d.join("a (2).flac"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
