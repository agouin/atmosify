//! What a download is: its tags (ffprobe), with the file name as a fallback for the thinly
//! tagged WAVs DJ stores sell (`Artist - Title (Original Mix).wav`).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tags {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// MusicBrainz recording id (Picard's `MUSICBRAINZ_TRACKID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mb_recording: Option<String>,
}

impl Tags {
    /// Fill what `self` lacks from `other`.
    pub fn or(mut self, other: &Tags) -> Tags {
        fn fill<T: Clone>(a: &mut Option<T>, b: &Option<T>) {
            if a.is_none() {
                a.clone_from(b);
            }
        }
        fill(&mut self.artist, &other.artist);
        fill(&mut self.album_artist, &other.album_artist);
        fill(&mut self.album, &other.album);
        fill(&mut self.title, &other.title);
        fill(&mut self.track, &other.track);
        fill(&mut self.disc, &other.disc);
        fill(&mut self.date, &other.date);
        fill(&mut self.isrc, &other.isrc);
        fill(&mut self.label, &other.label);
        fill(&mut self.mb_recording, &other.mb_recording);
        self
    }

    /// `Artist - Title`, as the engine names renders (`Track::display_name`).
    pub fn display(&self) -> Option<String> {
        match (&self.artist, &self.title) {
            (Some(a), Some(t)) if t.starts_with(&format!("{a} - ")) => Some(t.clone()),
            (Some(a), Some(t)) => Some(format!("{a} - {t}")),
            (None, Some(t)) => Some(t.clone()),
            _ => None,
        }
    }

    /// Tags as Vorbis-comment-style ffmpeg `-metadata` pairs.
    pub fn ffmpeg_metadata(&self) -> Vec<(String, String)> {
        let mut v = vec![];
        let mut put = |k: &str, val: &Option<String>| {
            if let Some(x) = val {
                v.push((k.to_string(), x.clone()));
            }
        };
        put("artist", &self.artist);
        put("album_artist", &self.album_artist);
        put("album", &self.album);
        put("title", &self.title);
        put("track", &self.track.map(|n| n.to_string()));
        put("disc", &self.disc.map(|n| n.to_string()));
        put("date", &self.date);
        put("ISRC", &self.isrc);
        put("LABEL", &self.label);
        put("MUSICBRAINZ_TRACKID", &self.mb_recording);
        v
    }
}

/// The file's own tags (format and stream level; keys case-insensitive).
pub fn read(path: &Path) -> Result<Tags> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams", "-select_streams", "a:0"])
        .arg(path)
        .output()
        .context("running ffprobe")?;
    if !out.status.success() {
        bail!("ffprobe failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let mut pairs: Vec<(String, String)> = vec![];
    for tags in [&v["format"]["tags"], &v["streams"][0]["tags"]] {
        if let Some(o) = tags.as_object() {
            for (k, val) in o {
                if let Some(s) = val.as_str() {
                    pairs.push((k.to_ascii_lowercase(), s.trim().to_string()));
                }
            }
        }
    }
    Ok(from_pairs(&pairs))
}

fn from_pairs(pairs: &[(String, String)]) -> Tags {
    let get = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| pairs.iter().find(|(pk, v)| pk == k && !v.is_empty()).map(|(_, v)| v.clone()))
    };
    // "3/12" → 3
    let num = |keys: &[&str]| get(keys).and_then(|s| s.split('/').next().and_then(|n| n.trim().parse().ok()));
    Tags {
        artist: get(&["artist"]),
        album_artist: get(&["album_artist", "albumartist", "album artist"]),
        album: get(&["album"]),
        title: get(&["title"]),
        track: num(&["track", "tracknumber"]),
        disc: num(&["disc", "discnumber"]),
        date: get(&["date", "year", "originaldate"]),
        isrc: get(&["isrc", "tsrc"]).map(|s| s.replace('-', "").to_ascii_uppercase()),
        label: get(&["label", "publisher", "organization"]),
        mb_recording: get(&["musicbrainz_trackid", "musicbrainz track id", "musicbrainz_recordingid"]),
    }
}

/// Best guess from a file name (without extension):
/// `Artist - Title`, `Artist - Album - 01 Title` (Bandcamp), `01. Title`, `01 Artist - Title`,
/// `Artist_-_Title_(Original_Mix)`. `(Original Mix)` is dropped (it is the default mix); other
/// mixes (`(Extended Mix)`, `(VIP)`, remixes) are different recordings and stay.
pub fn from_filename(stem: &str) -> Tags {
    let mut s = stem.trim().to_string();
    if !s.contains(' ') && s.contains('_') {
        s = s.replace('_', " ");
    } else {
        s = s.replace("_-_", " - ");
    }
    let mut t = Tags::default();
    let (num, rest) = split_track_number(&s, false);
    t.track = num;
    let parts: Vec<&str> = rest.split(" - ").map(str::trim).filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [] => {}
        [title] => t.title = Some(title.to_string()),
        [artist, title] => {
            t.artist = Some(artist.to_string());
            t.title = Some(title.to_string());
        }
        [artist, middle @ .., last] => {
            t.artist = Some(artist.to_string());
            t.album = Some(middle.join(" - "));
            // Bandcamp: `Artist - Album - 03 Title`: here a lone space does separate a number.
            let (n, title) = split_track_number(last, true);
            t.track = t.track.or(n);
            t.title = Some(title.to_string());
        }
    }
    t.title = t.title.map(|x| clean_title(&x)).filter(|x| !x.is_empty());
    t
}

/// Drop the default-mix suffix stores add: `Riddle (Original Mix)` → `Riddle`.
pub fn clean_title(t: &str) -> String {
    let lower = t.to_ascii_lowercase();
    for suffix in [" (original mix)", " [original mix]", " - original mix"] {
        if lower.ends_with(suffix) {
            return t[..t.len() - suffix.len()].trim().to_string();
        }
    }
    t.trim().to_string()
}

/// `01. Title`, `01 - Title`, `1_Title` → (1, "Title"). A bare number (`4D`, `1999`) is a title.
/// A lone space only separates a track number when `lenient`, or when an `Artist - Title` follows
/// (`01 Artist - Title`); otherwise `99 Luftballons` stays a title.
fn split_track_number(s: &str, lenient: bool) -> (Option<u32>, &str) {
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 3 {
        return (None, s);
    }
    let rest = &s[digits..];
    let sep = rest.chars().take_while(|c| matches!(c, ' ' | '.' | '-' | '_')).count();
    if sep == 0 || sep == rest.len() {
        return (None, s);
    }
    if !lenient && &rest[..sep] == " " && !rest[sep..].contains(" - ") {
        return (None, s);
    }
    (s[..digits].parse().ok(), rest[sep..].trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fname(s: &str) -> (Option<String>, Option<String>, Option<String>, Option<u32>) {
        let t = from_filename(s);
        (t.artist, t.album, t.title, t.track)
    }

    #[test]
    fn beatport_style() {
        assert_eq!(fname("Bad Computer - Riddle (Original Mix)"), (Some("Bad Computer".into()), None, Some("Riddle".into()), None));
        assert_eq!(fname("Bad_Computer_-_Riddle_(Original_Mix)"), (Some("Bad Computer".into()), None, Some("Riddle".into()), None));
        assert_eq!(fname("Bad Computer_-_Riddle"), (Some("Bad Computer".into()), None, Some("Riddle".into()), None));
        let t = from_filename("Bad Computer - Riddle (Extended Mix)");
        assert_eq!(t.title.as_deref(), Some("Riddle (Extended Mix)"));
    }

    #[test]
    fn bandcamp_style() {
        let t = from_filename("Bad Computer - Somewhere New - 03 Your Spell");
        assert_eq!(t.artist.as_deref(), Some("Bad Computer"));
        assert_eq!(t.album.as_deref(), Some("Somewhere New"));
        assert_eq!(t.title.as_deref(), Some("Your Spell"));
        assert_eq!(t.track, Some(3));
    }

    #[test]
    fn numbered_and_bare_titles() {
        let t = from_filename("01. Paradigm");
        assert_eq!((t.track, t.title.as_deref(), t.artist.as_deref()), (Some(1), Some("Paradigm"), None));
        let t = from_filename("07 - Bad Computer - Clarity");
        assert_eq!((t.track, t.artist.as_deref(), t.title.as_deref()), (Some(7), Some("Bad Computer"), Some("Clarity")));
        // A title that starts with a number is not a track number.
        let t = from_filename("Bad Computer & Ryan Coss - 4D");
        assert_eq!((t.track, t.title.as_deref()), (None, Some("4D")));
        let t = from_filename("4D");
        assert_eq!((t.track, t.title.as_deref()), (None, Some("4D")));
        let t = from_filename("1999");
        assert_eq!((t.track, t.title.as_deref()), (None, Some("1999")));
        let t = from_filename("99 Luftballons");
        assert_eq!((t.track, t.title.as_deref()), (None, Some("99 Luftballons")));
    }

    #[test]
    fn tag_pairs() {
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        let t = from_pairs(&[p("artist", "Bad Computer"), p("title", "Riddle"), p("track", "1/2"), p("tsrc", "ca-6d2-20-00057"), p("albumartist", "Bad Computer")]);
        assert_eq!(t.track, Some(1));
        assert_eq!(t.isrc.as_deref(), Some("CA6D22000057"));
        assert_eq!(t.album_artist.as_deref(), Some("Bad Computer"));
        assert_eq!(t.display().as_deref(), Some("Bad Computer - Riddle"));
    }

    #[test]
    fn file_tags_win_over_the_name() {
        let file = Tags { title: Some("Riddle".into()), ..Default::default() };
        let name = from_filename("Bad Computer - Riddle (Original Mix)");
        let t = file.or(&name);
        assert_eq!(t.artist.as_deref(), Some("Bad Computer"));
        assert_eq!(t.title.as_deref(), Some("Riddle"));
    }
}
