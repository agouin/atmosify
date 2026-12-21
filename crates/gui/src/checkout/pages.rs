//! Reading prices off store pages you opened (docs/shop-design.md §4.4). Each reader is a small
//! script run in the page after it loads; it only reads, and returns JSON:
//! `[{title, mix, artists, price, currency, isrc, length_ms, id, slug}]`.

/// Beatport (Next.js): its search and track pages carry the listing in `__NEXT_DATA__`.
const BEATPORT: &str = r#"(() => {
  try {
    const d = JSON.parse(document.getElementById('__NEXT_DATA__').textContent);
    const out = [];
    const walk = (x, depth) => {
      if (!x || depth > 14 || out.length >= 150) return;
      if (Array.isArray(x)) { for (const y of x.slice(0, 300)) walk(y, depth + 1); return; }
      if (typeof x !== 'object') return;
      if (typeof x.track_name === 'string' && x.price && typeof x.price.value === 'number') {
        out.push({
          title: x.track_name, mix: x.mix_name || '',
          artists: (x.artists || []).map(a => a.artist_name || a.name).filter(Boolean),
          price: x.price.value, currency: x.price.code || 'USD',
          isrc: x.isrc || null, length_ms: x.length || null, id: x.track_id || null, slug: x.slug || null,
        });
        return;
      }
      for (const k in x) walk(x[k], depth + 1);
    };
    walk(d, 0);
    return JSON.stringify(out);
  } catch (e) { return '[]'; }
})()"#;

/// The reader for a page, by its host.
pub fn reader_for(url: &str) -> Option<&'static str> {
    let host = url.strip_prefix("https://")?.split('/').next()?;
    match host {
        "www.beatport.com" | "beatport.com" => Some(BEATPORT),
        _ => None,
    }
}

/// The store id of a page with a reader.
pub fn store_for(url: &str) -> Option<&'static str> {
    reader_for(url).map(|_| "beatport")
}

#[derive(Debug, serde::Deserialize)]
pub struct Item {
    pub title: String,
    #[serde(default)]
    pub mix: String,
    #[serde(default)]
    pub artists: Vec<String>,
    pub price: f64,
    #[serde(default)]
    pub currency: String,
    pub isrc: Option<String>,
    pub length_ms: Option<f64>,
    pub id: Option<u64>,
    pub slug: Option<String>,
}

/// The script's result: WebKit hands back the JSON of the returned string, so it is decoded twice.
pub fn parse(result: &str) -> Vec<Item> {
    let inner: String = serde_json::from_str(result).unwrap_or_default();
    serde_json::from_str(&inner).unwrap_or_default()
}

impl Item {
    /// As a sighting: the default mix drops from the title, others stay (`Clarity (Extended Mix)`).
    pub fn seen(self, store: &str, now: u64) -> Option<atmosify_shop::prices::Seen> {
        let artist = self.artists.join(" & ");
        if artist.is_empty() || self.title.is_empty() || self.price.is_nan() || self.price <= 0.0 {
            return None;
        }
        let title = if self.mix.is_empty() || self.mix.eq_ignore_ascii_case("original mix") { self.title.clone() } else { format!("{} ({})", self.title, self.mix) };
        let id = self.id?;
        let slug = self.slug.unwrap_or_else(|| atmosify_shop::text::fold(&self.title).replace(' ', "-"));
        Some(atmosify_shop::prices::Seen {
            store: store.to_string(),
            artist,
            title,
            price: self.price,
            currency: if self.currency.is_empty() { "USD".into() } else { self.currency },
            isrc: self.isrc,
            duration_s: self.length_ms.map(|ms| ms / 1000.0),
            url: format!("https://www.beatport.com/track/{slug}/{id}"),
            at: now,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_and_parsing() {
        assert!(reader_for("https://www.beatport.com/search/tracks?q=x").is_some());
        assert!(reader_for("https://music.monstercat.com/track/riddle").is_none());
        assert!(reader_for("http://www.beatport.com/").is_none(), "only over https");
        let raw = serde_json::to_string(r#"[{"title":"Clarity","mix":"Original Mix","artists":["Bad Computer"],"price":1.49,"currency":"USD","isrc":"CA6D22000023","length_ms":200624,"id":13255260,"slug":null},{"title":"Clarity","mix":"Extended Mix","artists":["Zedd","Foxes"],"price":1.49,"currency":"USD","isrc":null,"length_ms":343125,"id":15726860,"slug":"clarity"}]"#).unwrap();
        let items = parse(&raw);
        assert_eq!(items.len(), 2);
        let seen: Vec<_> = items.into_iter().filter_map(|i| i.seen("beatport", 1)).collect();
        assert_eq!(seen[0].title, "Clarity");
        assert_eq!(seen[0].url, "https://www.beatport.com/track/clarity/13255260");
        assert_eq!(seen[1].title, "Clarity (Extended Mix)");
        assert_eq!(seen[1].artist, "Zedd & Foxes");
        assert!(parse("\"not json\"").is_empty() && parse("garbage").is_empty());
    }
}
