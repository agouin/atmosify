//! One download → the library (docs/shop-design.md §4.6): unzip, probe, lossless gate, tags
//! (file, else file name), WAV/AIFF → FLAC bit-exact, file under the music folder, index.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use atmosify_engine::ingest;

use crate::config::{Home, InboxAction, ShopConfig};
use crate::library::{self, Entry, Index};
use crate::store;
use crate::tags::{self, Tags};
use crate::wants::{self, Want};
use crate::{pack, unzip};

/// Lossless containers (and ZIPs of them) the inbox files.
pub const AUDIO_EXT: &[&str] = &["flac", "wav", "wave", "aif", "aiff", "aifc", "m4a", "wv", "ape", "zip"];
/// Lossy formats the inbox recognizes only to say "this one is lossy".
pub const LOSSY_EXT: &[&str] = &["mp3", "aac", "ogg", "opus"];
pub const IMAGE_EXT: &[&str] = &["jpg", "jpeg", "png"];

pub fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

#[derive(Clone, Debug)]
pub enum Outcome {
    /// Filed into the library (`packed`: WAV/AIFF became FLAC); `want`: the purchase it answers.
    Filed { entry: Box<Entry>, packed: bool, want: Option<Box<Want>> },
    /// The same bytes are already in the library (`hash`); `want` as for `Filed`.
    Duplicate { name: String, existing: PathBuf, hash: String, want: Option<Box<Want>> },
    /// Not usable: lossy, not audio, multichannel. The download is left where it is.
    Rejected { name: String, reason: String },
    /// Usable but not wanted here (too short). Left where it is.
    Skipped { name: String, reason: String },
}

impl Outcome {
    pub fn word(&self) -> &'static str {
        match self {
            Outcome::Filed { .. } => "filed",
            Outcome::Duplicate { .. } => "duplicate",
            Outcome::Rejected { .. } => "rejected",
            Outcome::Skipped { .. } => "skipped",
        }
    }

    /// One line for logs and the inbox state.
    pub fn describe(&self) -> String {
        match self {
            Outcome::Filed { entry, .. } => format!(
                "{} ({}) → {}",
                entry.tags.display().unwrap_or_else(|| entry.origin.clone()),
                entry.format,
                crate::config::tilde(&entry.path)
            ),
            Outcome::Duplicate { name, existing, .. } => format!("{name}: already filed as {}", crate::config::tilde(existing)),
            Outcome::Rejected { name, reason } | Outcome::Skipped { name, reason } => format!("{name}: {reason}"),
        }
    }
}

/// Import a download (a file or a ZIP). `action` says what happens to it once filed. `hint`:
/// the Want it was bought for (the Store window knows); otherwise Wants are matched by song.
pub fn import_path(home: &Home, cfg: &ShopConfig, src: &Path, action: InboxAction, hint: Option<u64>) -> Result<Vec<Outcome>> {
    let name = file_name(src);
    if ext_of(src) != "zip" {
        return Ok(vec![import_file(home, cfg, src, action, None, &name, hint, true)?]);
    }
    let staging = home.staging().join(&blake3::hash(src.as_os_str().as_encoded_bytes()).to_hex()[..16]);
    let _ = std::fs::remove_dir_all(&staging);
    let res = (|| -> Result<Vec<Outcome>> {
        let x = unzip::extract(src, &staging)?;
        for s in &x.skipped {
            tracing::info!("{name}: skipped {s}");
        }
        if x.audio.is_empty() {
            return Ok(vec![Outcome::Rejected { name: name.clone(), reason: "the ZIP holds no audio".into() }]);
        }
        let mut outs = vec![];
        for f in &x.audio {
            // From staging the file is always moved: the ZIP itself is the download.
            // A Want for one track of an album ZIP claims only the file that matches it.
            outs.push(import_file(home, cfg, f, InboxAction::Move, x.cover(), &format!("{name} › {}", file_name(f)), hint, false)?);
        }
        Ok(outs)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    let outs = res?;
    let all_in = outs.iter().all(|o| matches!(o, Outcome::Filed { .. } | Outcome::Duplicate { .. }));
    if action == InboxAction::Move && all_in && outs.iter().any(|o| matches!(o, Outcome::Filed { .. })) {
        std::fs::remove_file(src).with_context(|| format!("removing {}", src.display()))?;
    }
    Ok(outs)
}

#[allow(clippy::too_many_arguments)]
fn import_file(home: &Home, cfg: &ShopConfig, src: &Path, action: InboxAction, cover: Option<&Path>, origin: &str, hint: Option<u64>, trust_hint: bool) -> Result<Outcome> {
    let name = file_name(src);
    let probe = match ingest::probe(src) {
        Ok(p) => p,
        Err(e) => return Ok(Outcome::Rejected { name, reason: format!("not readable audio ({e:#})") }),
    };
    if !probe.lossless() {
        return Ok(Outcome::Rejected { name, reason: format!("{} is lossy: get the WAV, FLAC or AIFF instead", probe.summary()) });
    }
    if !(1..=2).contains(&probe.channels) {
        return Ok(Outcome::Rejected { name, reason: format!("{} channels: Atmosify takes stereo", probe.channels) });
    }
    if probe.duration_s < cfg.min_duration_s {
        return Ok(Outcome::Skipped { name, reason: format!("{:.0} s is shorter than min_duration_s ({:.0} s)", probe.duration_s, cfg.min_duration_s) });
    }
    // Tags: the file's own, else the file name. The Want it was bought for (`hint`, from the Store
    // window) names it only when the file has no title of its own (a bare WAV); otherwise the
    // tags must agree with a Want, so a second song bought on the same page isn't mislabelled.
    let stem = src.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let file_tags = tags::read(src).unwrap_or_default();
    let name_tags = tags::from_filename(&stem);
    let untitled = file_tags.title.is_none();
    let mut t: Tags = file_tags.clone().or(&name_tags);
    t.title = t.title.map(|x| tags::clean_title(&x));
    let all = wants::load(home)?;
    let want = wants::find(&all, hint, trust_hint && untitled, &t, Some(probe.duration_s));
    if let Some(w) = &want {
        t = if trust_hint && untitled && hint == Some(w.id) { file_tags.or(&w.tags()).or(&name_tags) } else { t.or(&w.tags()) };
        t.title = t.title.map(|x| tags::clean_title(&x));
    }
    let hash = ingest::hash_file(src)?;
    if let Some(e) = Index::load(home)?.find(&hash) {
        if let Some(w) = &want {
            wants::mark_matched(home, w.id, &e.hash)?;
        }
        return Ok(Outcome::Duplicate { name, existing: e.path.clone(), hash: e.hash.clone(), want: want.map(Box::new) });
    }
    let packed = cfg.pack_wav && pack::can_pack(&probe.codec);
    let ext = if packed { "flac".to_string() } else { ext_of(src) };
    let dest = unzip::unique(&library::dest_path(&cfg.library_dir, &t, &stem, &ext));
    let dir = dest.parent().context("library path without a folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let final_hash = if packed {
        let tmp = dir.join(format!(".{}.partial.flac", dest.file_stem().unwrap_or_default().to_string_lossy()));
        pack::to_flac(src, &tmp, &t, cover)?;
        std::fs::rename(&tmp, &dest)?;
        if action == InboxAction::Move {
            std::fs::remove_file(src).with_context(|| format!("removing {}", src.display()))?;
        }
        ingest::hash_file(&dest)?
    } else {
        match action {
            InboxAction::Move => move_file(src, &dest)?,
            InboxAction::Copy => {
                std::fs::copy(src, &dest)?;
            }
        }
        hash.clone()
    };
    let format = if packed {
        // `PCM_S16LE 44.1k/16 · 3:48` → `WAV 44.1k/16 · 3:48 → FLAC`
        let container = if probe.format_name.starts_with("aiff") { "AIFF" } else { "WAV" };
        format!("{} → FLAC", probe.summary().replacen(&probe.codec.to_uppercase(), container, 1))
    } else {
        probe.summary()
    };
    let entry = Entry {
        hash: final_hash,
        source_hash: packed.then_some(hash),
        path: dest,
        tags: t,
        format,
        duration_s: probe.duration_s,
        origin: origin.to_string(),
        added: store::now(),
    };
    library::add(home, entry.clone())?;
    if let Some(w) = &want {
        wants::mark_matched(home, w.id, &entry.hash)?;
    }
    Ok(Outcome::Filed { entry: Box::new(entry), packed, want: want.map(Box::new) })
}

/// Rename, or copy + delete across filesystems.
fn move_file(src: &Path, dst: &Path) -> Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            std::fs::copy(src, dst)?;
            std::fs::remove_file(src)?;
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("moving {} → {}", src.display(), dst.display())),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
