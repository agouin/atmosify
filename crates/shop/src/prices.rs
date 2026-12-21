//! Prices seen on store pages you opened in the Store window (docs/shop-design.md §4.4). Stores
//! that turn automated requests away (Beatport) still show their prices to you; the Store reads
//! them off the page you are looking at, like a price-comparison extension, and later searches
//! show them. Nothing is fetched for this.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::Home;
use crate::{store, text};

pub const FILE: &str = "prices.json";
/// Older sightings aren't shown.
pub const MAX_AGE_S: u64 = 60 * 86_400;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub store: String,
    pub artist: String,
    /// With its mix when it isn't the default one: `Clarity (Extended Mix)`.
    pub title: String,
    pub price: f64,
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    /// The item's own page.
    pub url: String,
    pub at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Prices {
    pub seen: Vec<Seen>,
}

pub fn load(home: &Home) -> Result<Prices> {
    store::load(home, FILE)
}

/// Remember what a page showed (newer sightings of the same item replace older ones).
pub fn record(home: &Home, items: Vec<Seen>) -> Result<usize> {
    let n = items.len();
    store::update(home, FILE, |p: &mut Prices| {
        for s in items {
            p.seen.retain(|x| !(x.store == s.store && x.url == s.url));
            p.seen.push(s);
        }
        let cut = p.seen.len().saturating_sub(3000);
        p.seen.drain(..cut);
    })?;
    Ok(n)
}

impl Prices {
    /// The latest sighting of this song at this store: the lowest price among its listings.
    pub fn lookup(&self, store_id: &str, artist: &str, title: &str) -> Option<&Seen> {
        let now = store::now();
        self.seen
            .iter()
            .filter(|s| s.store == store_id && now.saturating_sub(s.at) <= MAX_AGE_S && text::same_song(&s.artist, &s.title, artist, title))
            .min_by(|a, b| a.price.total_cmp(&b.price))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_finds() {
        let d = std::env::temp_dir().join(format!("atmosify-shop-prices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let home = Home::at(&d);
        let seen = |title: &str, price: f64, url: &str| Seen {
            store: "beatport".into(),
            artist: "Bad Computer".into(),
            title: title.into(),
            price,
            currency: "USD".into(),
            isrc: None,
            duration_s: None,
            url: url.into(),
            at: store::now(),
        };
        record(&home, vec![seen("Clarity", 1.49, "a"), seen("Clarity (Extended Mix)", 1.99, "b"), seen("Clarity", 1.29, "c")]).unwrap();
        record(&home, vec![seen("Clarity", 1.39, "c")]).unwrap();
        let p = load(&home).unwrap();
        assert_eq!(p.seen.len(), 3);
        let s = p.lookup("beatport", "Bad Computer", "Clarity (Original Mix)").unwrap();
        assert_eq!((s.price, s.url.as_str()), (1.39, "c"));
        assert!(p.lookup("qobuz", "Bad Computer", "Clarity").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
