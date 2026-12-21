//! Wants (docs/shop-design.md §4.5): what you were buying when you clicked *Buy*, and how to
//! atmosify it. When its download arrives, the Want names it (thin WAV tags), and its recipe
//! renders it, so a song bought on Max Wow is rendered on Max Wow.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::{Home, Make, RenderCfg};
use crate::tags::Tags;
use crate::{store, text};

pub const FILE: &str = "wants.json";
/// Waiting Wants older than this no longer claim downloads.
pub const MAX_AGE_S: u64 = 30 * 86_400;

/// How a song is atmosified: Simple mode's *Make* and slider.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    pub make: Make,
    pub slider: f32,
}

impl From<&RenderCfg> for Recipe {
    fn from(r: &RenderCfg) -> Recipe {
        Recipe { make: r.make, slider: r.slider }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WantState {
    Waiting,
    Matched,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Want {
    pub id: u64,
    pub created: u64,
    pub artist: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    /// Store id (`bandcamp`, `beatport`, …) and the page it was bought on.
    pub store: String,
    pub url: String,
    pub recipe: Recipe,
    pub state: WantState,
    /// Library hash of the file it matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

impl Want {
    pub fn tags(&self) -> Tags {
        Tags { artist: Some(self.artist.clone()), title: Some(self.title.clone()), album: self.album.clone(), ..Default::default() }
    }

    pub fn name(&self) -> String {
        format!("{} - {}", self.artist, self.title)
    }

    /// Does a download with these tags (and length) answer this Want?
    pub fn matches(&self, t: &Tags, duration_s: Option<f64>) -> bool {
        let Some(title) = &t.title else { return false };
        let title_ok = text::norm_title(title) == text::norm_title(&self.title);
        let artist_ok = match &t.artist {
            Some(a) => text::same_song(a, title, &self.artist, &self.title),
            None => title_ok,
        };
        let length_ok = match (duration_s, self.duration_s) {
            (Some(a), Some(b)) => (a - b).abs() <= 5.0,
            _ => true,
        };
        title_ok && artist_ok && length_ok
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Wants {
    pub next_id: u64,
    pub wants: Vec<Want>,
}

pub fn load(home: &Home) -> Result<Wants> {
    store::load(home, FILE)
}

/// Record a Want; an identical waiting one (same song and store) is reused, with the new recipe.
#[allow(clippy::too_many_arguments)]
pub fn add(home: &Home, artist: &str, title: &str, album: Option<String>, duration_s: Option<f64>, store_id: &str, url: &str, recipe: Recipe) -> Result<u64> {
    let now = store::now();
    store::update(home, FILE, |w: &mut Wants| {
        if let Some(x) = w.wants.iter_mut().find(|x| x.state == WantState::Waiting && x.store == store_id && text::same_song(&x.artist, &x.title, artist, title)) {
            x.recipe = recipe;
            x.url = url.to_string();
            x.created = now;
            return x.id;
        }
        w.next_id += 1;
        let id = w.next_id;
        w.wants.push(Want {
            id,
            created: now,
            artist: artist.to_string(),
            title: title.to_string(),
            album,
            duration_s,
            store: store_id.to_string(),
            url: url.to_string(),
            recipe,
            state: WantState::Waiting,
            file: None,
        });
        // Bounded: forget the oldest settled ones beyond 500.
        while w.wants.len() > 500 {
            let Some(i) = w.wants.iter().position(|x| x.state != WantState::Waiting) else { break };
            w.wants.remove(i);
        }
        id
    })
}

pub fn cancel(home: &Home, id: u64) -> Result<bool> {
    store::update(home, FILE, |w: &mut Wants| {
        let Some(x) = w.wants.iter_mut().find(|x| x.id == id && x.state == WantState::Waiting) else { return false };
        x.state = WantState::Cancelled;
        true
    })
}

/// The Want a download answers: `hint` (the window it was bought in) when given and still
/// waiting, if `trust_hint` or its tags agree; else the newest waiting Want whose song matches.
pub fn find(w: &Wants, hint: Option<u64>, trust_hint: bool, t: &Tags, duration_s: Option<f64>) -> Option<Want> {
    let now = store::now();
    let live = |x: &&Want| x.state == WantState::Waiting && now.saturating_sub(x.created) <= MAX_AGE_S;
    if let Some(h) = hint
        && let Some(x) = w.wants.iter().filter(live).find(|x| x.id == h)
        && (trust_hint || x.matches(t, duration_s))
    {
        return Some(x.clone());
    }
    w.wants.iter().filter(live).filter(|x| x.matches(t, duration_s)).max_by_key(|x| x.created).cloned()
}

pub fn mark_matched(home: &Home, id: u64, file_hash: &str) -> Result<()> {
    store::update(home, FILE, |w: &mut Wants| {
        if let Some(x) = w.wants.iter_mut().find(|x| x.id == id) {
            x.state = WantState::Matched;
            x.file = Some(file_hash.to_string());
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(id: u64, artist: &str, title: &str, dur: Option<f64>) -> Want {
        Want {
            id,
            created: store::now(),
            artist: artist.into(),
            title: title.into(),
            album: None,
            duration_s: dur,
            store: "bandcamp".into(),
            url: String::new(),
            recipe: Recipe { make: Make::Atmos, slider: 1.0 },
            state: WantState::Waiting,
            file: None,
        }
    }

    fn tags(artist: Option<&str>, title: &str) -> Tags {
        Tags { artist: artist.map(Into::into), title: Some(title.into()), ..Default::default() }
    }

    #[test]
    fn matching() {
        let w = Wants { next_id: 3, wants: vec![want(1, "Bad Computer", "Riddle", Some(228.3)), want(2, "Bad Computer & Danyka Nadeau", "Chasing Clouds", None)] };
        assert_eq!(find(&w, None, false, &tags(Some("Bad Computer"), "Riddle (Original Mix)"), Some(229.0)).map(|x| x.id), Some(1));
        // An Extended Mix is another recording, and so is a different length.
        assert!(find(&w, None, false, &tags(Some("Bad Computer"), "Riddle (Extended Mix)"), None).is_none());
        assert!(find(&w, None, false, &tags(Some("Bad Computer"), "Riddle"), Some(300.0)).is_none());
        assert_eq!(find(&w, None, false, &tags(Some("Bad Computer"), "Chasing Clouds"), None).map(|x| x.id), Some(2));
        // A trusted hint names an untagged download.
        assert_eq!(find(&w, Some(1), true, &Tags::default(), None).map(|x| x.id), Some(1));
        // An untrusted hint (a file inside an album ZIP) must agree with the tags.
        assert!(find(&w, Some(1), false, &tags(Some("Bad Computer"), "Paradigm"), None).is_none());
    }

    #[test]
    fn lifecycle() {
        let d = std::env::temp_dir().join(format!("atmosify-shop-wants-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let home = Home::at(&d);
        let r = Recipe { make: Make::Atmos, slider: 1.0 };
        let a = add(&home, "Bad Computer", "Riddle", None, Some(228.0), "bandcamp", "u1", r).unwrap();
        let b = add(&home, "Bad Computer", "Riddle (Original Mix)", None, None, "bandcamp", "u2", Recipe { slider: 0.5, ..r }).unwrap();
        assert_eq!(a, b, "same song, same store: one Want, newest recipe");
        assert_eq!(load(&home).unwrap().wants[0].recipe.slider, 0.5);
        mark_matched(&home, a, "h").unwrap();
        assert!(!cancel(&home, a).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }
}
