//! Search across stores (docs/shop-design.md §4.3–4.4): one row per song, with what each store
//! offers, what you already own and what is already atmosified.
//!
//! - **iTunes Search API** (official, keyless): song identity, artwork, genre, a preview. Its
//!   own downloads are lossy AAC, so it is never offered.
//! - **Bandcamp** (its search and mobile-app endpoints, undocumented but keyless): real prices
//!   for lossless downloads (FLAC, WAV, AIFF…), and a full-length preview stream.
//! - **Beatport, Qobuz, Traxsource, SoundScout** turn automated requests away (bot protection,
//!   or app-only search), so they are offered as links that open in the Store's own browser,
//!   where their price is on the page.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::config::{Home, ShopConfig};
use crate::http::{agent, encode};
use crate::{library, text};

#[derive(Clone, Debug, Serialize)]
pub struct Offer {
    /// `bandcamp`, `beatport`, `qobuz`, `traxsource`, `soundscout`.
    pub store: &'static str,
    pub name: &'static str,
    /// `buy` (price known), `seen` (price read off the store's page when you opened it; the
    /// checkout may differ, e.g. a lossless fee), `subscription`, `search` (price on its page).
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// `track` or `album`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per: Option<&'static str>,
    pub formats: &'static str,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The cheapest priced offer for this song.
    pub best: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct RenderRef {
    pub label: String,
    pub path: PathBuf,
    pub atmos: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Owned {
    pub path: PathBuf,
    pub hash: String,
    pub format: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Song {
    pub key: String,
    pub artist: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artwork: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    pub offers: Vec<Offer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned: Option<Owned>,
    pub renders: Vec<RenderRef>,
    #[serde(skip)]
    monstercat: bool,
    #[serde(skip)]
    bandcamp: Vec<BcOffer>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Results {
    pub songs: Vec<Song>,
    /// Sources that failed this time (the rest still answered).
    pub notes: Vec<String>,
}

pub fn search(home: &Home, cfg: &ShopConfig, q: &str) -> Result<Results> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Results::default());
    }
    let (it, bc) = std::thread::scope(|s| {
        let a = s.spawn(|| itunes(q));
        let b = s.spawn(|| bandcamp_search(q));
        (a.join().unwrap_or_else(|_| Err(anyhow!("panicked"))), b.join().unwrap_or_else(|_| Err(anyhow!("panicked"))))
    });
    let mut out = Results::default();
    let it = it.unwrap_or_else(|e| {
        out.notes.push(format!("iTunes search: {e:#}"));
        vec![]
    });
    let bc = bc.unwrap_or_else(|e| {
        out.notes.push(format!("Bandcamp search: {e:#}"));
        vec![]
    });
    let mut songs: Vec<Song> = vec![];
    for t in it.into_iter().filter(|t| t.kind == "song" && !t.track_name.is_empty()) {
        match songs.iter_mut().find(|s| text::same_song(&s.artist, &s.title, &t.artist_name, &t.track_name)) {
            Some(s) => s.merge_itunes(&t),
            None => songs.push(Song::from_itunes(&t)),
        }
    }
    // Bandcamp tracks: attach to their song, or start one.
    let mut items: Vec<(usize, BcItem)> = vec![];
    for b in bc.into_iter().filter(|b| b.kind == "t").take(12) {
        let i = match songs.iter().position(|s| text::same_song(&s.artist, &s.title, &b.band_name, &b.name)) {
            Some(i) => i,
            None => {
                songs.push(Song::from_bandcamp(&b));
                songs.len() - 1
            }
        };
        items.push((i, b));
    }
    let details: Vec<(usize, Result<Option<BcOffer>>)> = std::thread::scope(|s| {
        let hs: Vec<_> = items.iter().map(|(i, b)| (*i, s.spawn(move || bandcamp_offer(b)))).collect();
        hs.into_iter().map(|(i, h)| (i, h.join().unwrap_or_else(|_| Err(anyhow!("panicked"))))).collect()
    });
    for (i, d) in details {
        match d {
            Ok(Some(o)) => songs[i].bandcamp.push(o),
            Ok(None) => {}
            Err(e) => {
                let n = format!("Bandcamp prices: {e:#}");
                if !out.notes.contains(&n) {
                    out.notes.push(n);
                }
            }
        }
    }
    let ix = library::Index::load(home).unwrap_or_default();
    let renders = scan_renders(&cfg.renders_dir);
    let seen = crate::prices::load(home).unwrap_or_default();
    for s in &mut songs {
        s.finish(&ix, &renders, &seen);
    }
    out.songs = relevant(songs, q);
    Ok(out)
}

/// iTunes also returns loose matches ("Bad Guys … Meat Computer" for "bad computer riddle"):
/// keep the songs that contain every word of the query, unless that leaves none.
fn relevant(songs: Vec<Song>, q: &str) -> Vec<Song> {
    let words: Vec<String> = text::fold(q).split(' ').filter(|w| w.len() > 1).map(str::to_string).collect();
    let hit = |s: &Song| {
        let hay = text::fold(&format!("{} {} {}", s.artist, s.title, s.album.as_deref().unwrap_or("")));
        let hay: Vec<&str> = hay.split(' ').collect();
        words.iter().all(|w| hay.iter().any(|h| h.starts_with(w.as_str())))
    };
    if songs.iter().any(hit) { songs.into_iter().filter(hit).collect() } else { songs }
}

impl Song {
    fn from_itunes(t: &ItTrack) -> Song {
        let mut s = Song { key: text::key(&t.artist_name, &t.track_name), artist: t.artist_name.clone(), title: t.track_name.clone(), ..Default::default() };
        s.merge_itunes(t);
        s
    }

    fn merge_itunes(&mut self, t: &ItTrack) {
        let single = t.collection_name.ends_with(" - Single") || t.collection_name.ends_with(" - EP");
        if self.album.is_none() || single {
            self.album = Some(t.collection_name.trim_end_matches(" - Single").to_string()).filter(|a| !a.is_empty());
            self.year = t.release_date.get(..4).map(str::to_string);
        }
        if t.collection_name.to_lowercase().contains("monstercat") {
            self.monstercat = true;
        }
        self.duration_s = self.duration_s.or((t.track_time_millis > 0).then(|| t.track_time_millis as f64 / 1000.0));
        self.genre = self.genre.clone().or(Some(t.primary_genre_name.clone()).filter(|g| !g.is_empty()));
        self.artwork = self.artwork.clone().or(Some(t.artwork_url100.replace("100x100bb", "300x300bb")).filter(|a| !a.is_empty()));
        self.preview = self.preview.clone().or(Some(t.preview_url.clone()).filter(|p| !p.is_empty()));
    }

    fn from_bandcamp(b: &BcItem) -> Song {
        Song {
            key: text::key(&b.band_name, &b.name),
            artist: b.band_name.clone(),
            title: b.name.clone(),
            album: b.album_name.clone(),
            artwork: b.img.as_ref().map(|i| i.replace("_3.jpg", "_7.jpg")),
            ..Default::default()
        }
    }

    /// Choose the Bandcamp offer, add the store links, mark the best price, look up what is owned.
    fn finish(&mut self, ix: &library::Index, renders: &[(String, String, RenderRef)], seen: &crate::prices::Prices) {
        let mut bc: Vec<&BcOffer> = self.bandcamp.iter().collect();
        bc.sort_by(|a, b| a.price.total_cmp(&b.price).then((a.per == "album").cmp(&(b.per == "album"))));
        if let Some(o) = bc.first() {
            if o.seller.eq_ignore_ascii_case("monstercat") {
                self.monstercat = true;
            }
            self.label = self.label.clone().or(Some(o.seller.clone()).filter(|s| !s.eq_ignore_ascii_case(&self.artist)));
            self.preview = o.stream.clone().or(self.preview.clone());
            self.duration_s = self.duration_s.or(o.duration_s);
            let mut note = vec![];
            if o.price == 0.0 {
                note.push("name your price".to_string());
            } else if !o.set_price {
                note.push("or more, if you like".to_string());
            }
            if o.per == "album" {
                note.push(format!("album only: {}", o.title));
            }
            if bc.len() > 1 {
                note.push(format!("{} more on Bandcamp", bc.len() - 1));
            }
            self.offers.push(Offer {
                store: "bandcamp",
                name: "Bandcamp",
                kind: "buy",
                price: Some(o.price),
                currency: Some(o.currency.clone()),
                per: Some(o.per),
                formats: "FLAC · WAV · AIFF · ALAC",
                url: o.url.clone(),
                note: Some(note.join(" · ")).filter(|n| !n.is_empty()),
                best: false,
            });
        }
        let q = format!("{} {}", text::artists(&self.artist).into_iter().next().unwrap_or_default(), self.title);
        let electronic = self.monstercat
            || self.genre.as_deref().map(str::to_lowercase).is_some_and(|g| ["dance", "electronic", "house", "techno", "trance", "drum", "dubstep", "edm"].iter().any(|k| g.contains(k)));
        let link = |store, name, formats, url: String, note: Option<&str>| Offer {
            store,
            name,
            kind: "search",
            price: None,
            currency: None,
            per: None,
            formats,
            url,
            note: note.map(str::to_string),
            best: false,
        };
        if self.monstercat {
            self.offers.push(Offer {
                kind: "subscription",
                ..link("soundscout", "SoundScout", "WAV · FLAC", "https://www.soundscout.com/".into(), Some("Monstercat's catalogue, by subscription"))
            });
        }
        // Beatport's listed price is the MP3; lossless is a paid upgrade at checkout.
        let beatport = link("beatport", "Beatport", "FLAC · WAV · AIFF as a paid upgrade", format!("https://www.beatport.com/search/tracks?q={}", encode(&q)), Some("MP3 unless you add the lossless upgrade"));
        let qobuz = link("qobuz", "Qobuz", "FLAC", format!("https://www.qobuz.com/us-en/search/tracks/{}", encode(&q)), None);
        let trax = link("traxsource", "Traxsource", "WAV · AIFF", format!("https://www.traxsource.com/search?term={}", encode(&q)), None);
        if electronic {
            self.offers.extend([beatport, qobuz, trax]);
        } else {
            self.offers.extend([qobuz, beatport]);
        }
        if self.bandcamp.is_empty() {
            self.offers.push(link("bandcamp", "Bandcamp", "FLAC · WAV", format!("https://bandcamp.com/search?q={}&item_type=t", encode(&q)), Some("not found by search")));
        }
        // Prices you saw on a store's page (Beatport) fill in its link, pointing at the item itself.
        for o in self.offers.iter_mut().filter(|o| o.kind == "search") {
            if let Some(s) = seen.lookup(o.store, &self.artist, &self.title) {
                o.kind = "seen";
                o.price = Some(s.price);
                o.currency = Some(s.currency.clone());
                o.per = Some("track");
                o.url = s.url.clone();
                o.note = Some(match o.store {
                    "beatport" => "seen on its page; that's the MP3 price, add the FLAC/WAV upgrade at checkout".into(),
                    _ => "seen on its page".into(),
                });
            }
        }
        // The best price: definite lossless prices only (a seen price may not include the format).
        if let Some(best) = self.offers.iter_mut().filter(|o| o.kind == "buy" && o.price.is_some()).min_by(|a, b| a.price.unwrap_or(f64::MAX).total_cmp(&b.price.unwrap_or(f64::MAX))) {
            best.best = true;
        }
        self.owned = ix
            .entries
            .values()
            .find(|e| matches!((&e.tags.artist, &e.tags.title), (Some(a), Some(t)) if text::same_song(a, t, &self.artist, &self.title)))
            .map(|e| Owned { path: e.path.clone(), hash: e.hash.clone(), format: e.format.clone() });
        self.renders = renders.iter().filter(|(a, t, _)| text::same_song(a, t, &self.artist, &self.title)).map(|(_, _, r)| r.clone()).collect();
    }
}

/// Renders in the Atmosify folder, by their sidecars: `(artist, title, render)`, from the
/// `Artist - Title [Label]` file names export writes.
pub fn scan_renders(dir: &Path) -> Vec<(String, String, RenderRef)> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let Some(base) = name.strip_suffix(atmosify_engine::library::SIDECAR_SUFFIX) else { continue };
        let Some(media) = atmosify_engine::library::media_for(&p) else { continue };
        let Some((display, label)) = base.rsplit_once(" [").map(|(d, l)| (d, l.trim_end_matches(']'))) else { continue };
        let Some((artist, title)) = display.split_once(" - ") else { continue };
        out.push((artist.to_string(), title.to_string(), RenderRef { label: label.to_string(), path: media, atmos: label.starts_with("Atmos") }));
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.2.atmos));
    out
}

// ── iTunes Search API ───────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct ItResp {
    #[serde(default)]
    results: Vec<ItTrack>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ItTrack {
    kind: String,
    track_name: String,
    artist_name: String,
    collection_name: String,
    track_time_millis: u64,
    artwork_url100: String,
    preview_url: String,
    release_date: String,
    primary_genre_name: String,
}

fn itunes(q: &str) -> Result<Vec<ItTrack>> {
    let url = format!("https://itunes.apple.com/search?term={}&media=music&entity=song&limit=25", encode(q));
    let r: ItResp = agent().get(&url).call()?.body_mut().read_json()?;
    Ok(r.results)
}

// ── Bandcamp ────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct BcAuto {
    #[serde(default)]
    auto: BcResults,
}

#[derive(Debug, Default, Deserialize)]
struct BcResults {
    #[serde(default)]
    results: Vec<BcItem>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct BcItem {
    #[serde(rename = "type")]
    kind: String,
    id: u64,
    band_id: u64,
    band_name: String,
    name: String,
    album_name: Option<String>,
    item_url_path: String,
    img: Option<String>,
}

#[derive(Clone, Debug)]
struct BcOffer {
    price: f64,
    currency: String,
    set_price: bool,
    per: &'static str,
    url: String,
    title: String,
    seller: String,
    stream: Option<String>,
    duration_s: Option<f64>,
}

/// Bandcamp sends `null` for absent numbers and flags: read those as the default.
fn nul<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BcDetails {
    #[serde(deserialize_with = "nul")]
    title: String,
    #[serde(deserialize_with = "nul")]
    price: f64,
    #[serde(deserialize_with = "nul")]
    currency: String,
    #[serde(deserialize_with = "nul")]
    is_purchasable: bool,
    #[serde(deserialize_with = "nul")]
    has_digital_download: bool,
    #[serde(deserialize_with = "nul")]
    free_download: bool,
    #[serde(deserialize_with = "nul")]
    is_set_price: bool,
    #[serde(deserialize_with = "nul")]
    is_preorder: bool,
    album_id: Option<u64>,
    #[serde(deserialize_with = "nul")]
    bandcamp_url: String,
    #[serde(deserialize_with = "nul")]
    band: BcBand,
    #[serde(deserialize_with = "nul")]
    tracks: Vec<BcTrack>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BcBand {
    #[serde(deserialize_with = "nul")]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BcTrack {
    #[serde(deserialize_with = "nul")]
    duration: f64,
    streaming_url: Option<HashMap<String, String>>,
}

fn bandcamp_search(q: &str) -> Result<Vec<BcItem>> {
    let body = serde_json::json!({ "search_text": q, "search_filter": "t", "full_page": false, "fan_id": null });
    let r: BcAuto = agent().post("https://bandcamp.com/api/bcsearch_public_api/1/autocomplete_elastic").send_json(&body)?.body_mut().read_json()?;
    Ok(r.auto.results)
}

fn bandcamp_details(band_id: u64, kind: char, id: u64) -> Result<BcDetails> {
    let url = format!("https://bandcamp.com/api/mobile/24/tralbum_details?band_id={band_id}&tralbum_type={kind}&tralbum_id={id}");
    Ok(agent().get(&url).call()?.body_mut().read_json()?)
}

/// What Bandcamp sells this track for: the track itself, else its album; `None` when neither is
/// a digital download for sale now.
fn bandcamp_offer(b: &BcItem) -> Result<Option<BcOffer>> {
    let d = bandcamp_details(b.band_id, 't', b.id)?;
    let stream = d.tracks.first().and_then(|t| t.streaming_url.as_ref()).and_then(|m| m.get("mp3-128").cloned());
    let duration_s = d.tracks.first().map(|t| t.duration).filter(|x| *x > 0.0);
    let url = if d.bandcamp_url.is_empty() { b.item_url_path.clone() } else { d.bandcamp_url.clone() };
    let buyable = |x: &BcDetails| x.is_purchasable && x.has_digital_download && !x.is_preorder;
    if buyable(&d) {
        let price = if d.free_download { 0.0 } else { d.price };
        return Ok(Some(BcOffer { price, currency: d.currency, set_price: d.is_set_price, per: "track", url, title: d.title, seller: d.band.name, stream, duration_s }));
    }
    let Some(album) = d.album_id else { return Ok(None) };
    let a = bandcamp_details(b.band_id, 'a', album)?;
    if !buyable(&a) {
        return Ok(None);
    }
    Ok(Some(BcOffer {
        price: if a.free_download { 0.0 } else { a.price },
        currency: a.currency,
        set_price: a.is_set_price,
        per: "album",
        url: a.bandcamp_url,
        title: a.title,
        seller: a.band.name,
        stream,
        duration_s,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_store_json() {
        let it: ItResp = serde_json::from_str(r#"{"results":[{"kind":"song","trackName":"Riddle","artistName":"Bad Computer","collectionName":"Riddle - Single","trackTimeMillis":228281,"artworkUrl100":"https://x/100x100bb.jpg","previewUrl":"https://p","releaseDate":"2020-04-13T12:00:00Z","primaryGenreName":"Dance","trackPrice":1.29}]}"#).unwrap();
        let s = Song::from_itunes(&it.results[0]);
        assert_eq!((s.album.as_deref(), s.year.as_deref(), s.duration_s), (Some("Riddle"), Some("2020"), Some(228.281)));
        assert_eq!(s.artwork.as_deref(), Some("https://x/300x300bb.jpg"));
        let bc: BcAuto = serde_json::from_str(r#"{"auto":{"results":[{"type":"t","id":1039982196,"band_id":2981396876,"band_name":"Bad Computer","name":"Riddle","album_name":null,"item_url_path":"https://music.monstercat.com/track/riddle","img":"https://f4.bcbits.com/img/0658752452_3.jpg"}]}}"#).unwrap();
        assert_eq!(bc.auto.results[0].band_id, 2981396876);
        let n: BcDetails = serde_json::from_str(r#"{"title":"X","price":null,"is_purchasable":null,"band":null,"tracks":[{"duration":null}]}"#).unwrap();
        assert_eq!((n.price, n.is_purchasable, n.tracks[0].duration), (0.0, false, 0.0));
        let d: BcDetails = serde_json::from_str(r#"{"title":"Riddle","price":1.29,"currency":"USD","is_purchasable":true,"has_digital_download":true,"free_download":false,"is_set_price":false,"is_preorder":false,"album_id":null,"bandcamp_url":"https://music.monstercat.com/track/riddle","band":{"name":"Monstercat"},"tracks":[{"duration":228.281,"streaming_url":{"mp3-128":"https://s"}}]}"#).unwrap();
        assert_eq!((d.price, d.band.name.as_str()), (1.29, "Monstercat"));
    }

    #[test]
    fn offers_and_best_price() {
        let mut s = Song { artist: "Bad Computer".into(), title: "Riddle".into(), genre: Some("Dance".into()), ..Default::default() };
        s.bandcamp.push(BcOffer { price: 1.29, currency: "USD".into(), set_price: false, per: "track", url: "u".into(), title: "Riddle".into(), seller: "Monstercat".into(), stream: Some("s".into()), duration_s: Some(228.0) });
        s.bandcamp.push(BcOffer { price: 7.99, currency: "USD".into(), set_price: true, per: "album", url: "a".into(), title: "Uncaged".into(), seller: "Monstercat".into(), stream: None, duration_s: None });
        let p = crate::prices::Prices {
            seen: vec![crate::prices::Seen {
                store: "beatport".into(),
                artist: "Bad Computer".into(),
                title: "Riddle".into(),
                price: 1.49,
                currency: "USD".into(),
                isrc: None,
                duration_s: None,
                url: "https://www.beatport.com/track/riddle/1".into(),
                at: crate::store::now(),
            }],
        };
        s.finish(&library::Index::default(), &[], &p);
        let stores: Vec<&str> = s.offers.iter().map(|o| o.store).collect();
        assert_eq!(stores, vec!["bandcamp", "soundscout", "beatport", "qobuz", "traxsource"]);
        assert!(s.offers[0].best && s.offers[0].price == Some(1.29));
        assert_eq!(s.label.as_deref(), Some("Monstercat"));
        assert!(s.offers[0].note.as_deref().unwrap().contains("1 more on Bandcamp"));
        let bp = s.offers.iter().find(|o| o.store == "beatport").unwrap();
        assert_eq!((bp.kind, bp.price, bp.best, bp.url.as_str()), ("seen", Some(1.49), false, "https://www.beatport.com/track/riddle/1"));
    }
}
