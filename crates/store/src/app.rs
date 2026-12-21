//! The Store's state and its internal API (`atmosify://api/<name>?…`), which only the Store's own
//! page can reach: the scheme is registered on the left webview's context alone (store pages run
//! in a separate context), and every call carries a per-launch token.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use atmosify_shop::config::tilde;
use atmosify_shop::queue::{self, JobState};
use atmosify_shop::wants::{self, Recipe, WantState};
use atmosify_shop::{Event, Log, Make, Outcome, Shop, http, search, spend, store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Asks for the GTK thread (the event loop owns the webviews).
#[derive(Debug, Clone)]
pub enum UserEvent {
    /// Show this page in the store pane.
    Navigate(String),
    StoreBack,
    StoreForward,
    StoreReload,
}

#[derive(Debug, Clone, Serialize)]
pub struct Download {
    pub id: u64,
    pub url: String,
    pub name: String,
    pub path: PathBuf,
    pub want: Option<u64>,
    /// `downloading`, `importing`, `filed`, `not used`, `failed`.
    pub state: String,
    pub note: String,
}

/// Who renders: this window, or another Atmosify inbox (`atmosify inbox watch`, a second Store).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Runner {
    Here,
    Elsewhere,
}

#[derive(Default)]
pub struct Activity {
    /// Render stage per job id.
    pub stages: HashMap<u64, (String, f32)>,
    /// Recent log lines, newest last.
    pub lines: VecDeque<String>,
    /// New prices were read off a store page: the page refreshes its results.
    pub prices_changed: bool,
}

/// What the Store remembers between runs: the recipe you last chose.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prefs {
    pub recipe: Recipe,
}

pub struct App {
    pub shop: Shop,
    pub token: String,
    pub proxy: tao::event_loop::EventLoopProxy<UserEvent>,
    pub activity: Mutex<Activity>,
    pub recipe: Mutex<Recipe>,
    /// The Want behind the page in the store pane (set by Buy / Open).
    pub current_want: Mutex<Option<u64>>,
    pub downloads: Mutex<Vec<Download>>,
    pub runner: Mutex<Runner>,
    /// The store pane's address, for the toolbar and the status.
    pub store_url: Mutex<String>,
}

const PREFS: &str = "store.json";

impl App {
    pub fn new(shop: Shop, token: String, proxy: tao::event_loop::EventLoopProxy<UserEvent>) -> App {
        let recipe = store::load::<Option<Prefs>>(&shop.home, PREFS).ok().flatten().map(|p| p.recipe).unwrap_or_else(|| Recipe::from(&shop.cfg.render));
        App {
            shop,
            token,
            proxy,
            activity: Mutex::default(),
            recipe: Mutex::new(recipe),
            current_want: Mutex::default(),
            downloads: Mutex::default(),
            runner: Mutex::new(Runner::Elsewhere),
            store_url: Mutex::default(),
        }
    }

    /// The shop's log, feeding the activity panel.
    pub fn log(self: &Arc<App>) -> Log {
        let app = Arc::downgrade(self);
        Arc::new(move |e: &Event| {
            let Some(app) = app.upgrade() else { return };
            let mut a = app.activity.lock().unwrap();
            let line = match e {
                Event::Arrived(p) => Some(format!("Download finished: {}", p.file_name().unwrap_or_default().to_string_lossy())),
                Event::Imported(o) => Some(match o {
                    Outcome::Filed { entry, .. } => format!("Filed {} → {}", entry.tags.display().unwrap_or_else(|| entry.origin.clone()), tilde(&entry.path)),
                    Outcome::Duplicate { name, existing, .. } => format!("{name}: already in your library ({})", tilde(existing)),
                    Outcome::Rejected { name, reason } => format!("Not used: {name}: {reason}"),
                    Outcome::Skipped { name, reason } => format!("Skipped {name}: {reason}"),
                }),
                Event::Queued { name, .. } => Some(format!("Atmosifying {name}")),
                Event::Stage { id, stage, fraction, .. } => {
                    a.stages.insert(*id, (stage.clone(), *fraction));
                    None
                }
                Event::Rendered { id, name, outputs, note } => {
                    a.stages.remove(id);
                    Some(if outputs.is_empty() { format!("{name}: {note}") } else { format!("Ready: {name} ({note})") })
                }
                Event::Held { id, name, reason } => {
                    a.stages.remove(id);
                    Some(format!("Waiting: {name}: {reason}"))
                }
                Event::Failed { id, name, error } => {
                    a.stages.remove(id);
                    Some(format!("Failed: {name}: {error}"))
                }
                Event::Error { path, error } => Some(format!("{}: {error}", path.display())),
            };
            if let Some(l) = line {
                a.lines.push_back(l);
                while a.lines.len() > 40 {
                    a.lines.pop_front();
                }
            }
        })
    }

    /// Where the store pane saves a download: the shop's own incoming folder, never ~/Downloads.
    pub fn download_started(&self, url: &str, suggested: &Path) -> PathBuf {
        let name = suggested.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "download".into());
        let dir = self.shop.home.file("incoming");
        let _ = std::fs::create_dir_all(&dir);
        let path = atmosify_shop::unzip::unique(&dir.join(atmosify_shop::library::component(&name)));
        let want = *self.current_want.lock().unwrap();
        let mut dl = self.downloads.lock().unwrap();
        let id = dl.len() as u64 + 1;
        dl.push(Download { id, url: url.to_string(), name, path: path.clone(), want, state: "downloading".into(), note: String::new() });
        path
    }

    /// A store download ended: file it (on a worker thread) and render it.
    pub fn download_finished(self: &Arc<App>, url: &str, ok: bool) {
        let d = {
            let mut dl = self.downloads.lock().unwrap();
            let Some(d) = dl.iter_mut().rev().find(|d| d.url == url && d.state == "downloading") else { return };
            d.state = if ok { "importing".into() } else { "failed".into() };
            d.clone()
        };
        if !ok {
            let _ = std::fs::remove_file(&d.path);
            return;
        }
        let app = self.clone();
        std::thread::spawn(move || {
            let recipe = *app.recipe.lock().unwrap();
            let outs = app.shop.import_download(&d.path, d.want, recipe, &app.log());
            let (state, note) = match outs.first() {
                Some(Outcome::Filed { .. }) | Some(Outcome::Duplicate { .. }) => ("filed", outs.iter().map(|o| o.describe()).collect::<Vec<_>>().join("; ")),
                Some(o @ Outcome::Rejected { .. }) if d.url.contains("beatport") => {
                    ("not used", format!("{}. Beatport sells the MP3 by default: add the FLAC/WAV upgrade to the purchase, then download that", o.describe()))
                }
                Some(o) => ("not used", o.describe()),
                None => ("failed", "couldn't import it (see Activity)".to_string()),
            };
            if let Some(x) = app.downloads.lock().unwrap().iter_mut().find(|x| x.id == d.id) {
                x.state = state.into();
                x.note = note;
            }
        });
    }

    /// A page reader's result: remember the prices for later searches.
    pub fn prices_seen(&self, url: &str, result: &str) {
        let Some(store_id) = crate::pages::store_for(url) else { return };
        let now = store::now();
        let seen: Vec<_> = crate::pages::parse(result).into_iter().filter_map(|i| i.seen(store_id, now)).collect();
        if seen.is_empty() {
            return;
        }
        match atmosify_shop::prices::record(&self.shop.home, seen) {
            Ok(n) => {
                let mut a = self.activity.lock().unwrap();
                a.lines.push_back(format!("Noted {n} price(s) from {store_id}"));
                a.prices_changed = true;
            }
            Err(e) => tracing::warn!("recording prices: {e:#}"),
        }
    }

    /// Route `atmosify://api/<name>?…`. Slow calls (search) run on their own thread.
    pub fn api(self: &Arc<App>, path: &str, q: &HashMap<String, String>) -> Result<Value> {
        if q.get("t") != Some(&self.token) {
            bail!("bad token");
        }
        let get = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
        match path {
            "search" => Ok(serde_json::to_value(search::search(&self.shop.home, &self.shop.cfg, get("q"))?)?),
            "status" => self.status(),
            "buy" => {
                let url = get("url");
                if !url.starts_with("https://") {
                    bail!("not a store page: {url}");
                }
                let recipe = *self.recipe.lock().unwrap();
                let dur = get("duration").parse().ok();
                let album = Some(get("album").to_string()).filter(|a| !a.is_empty());
                let id = wants::add(&self.shop.home, get("artist"), get("title"), album, dur, get("store"), url, recipe)?;
                *self.current_want.lock().unwrap() = Some(id);
                let _ = self.proxy.send_event(UserEvent::Navigate(url.to_string()));
                Ok(json!({ "want": id }))
            }
            "cancel" => {
                let id: u64 = get("want").parse().context("want id")?;
                wants::cancel(&self.shop.home, id)?;
                let mut cur = self.current_want.lock().unwrap();
                if *cur == Some(id) {
                    *cur = None;
                }
                Ok(json!({}))
            }
            "recipe" => {
                let mut r = self.recipe.lock().unwrap();
                if let Ok(s) = get("slider").parse::<f32>() {
                    r.slider = s.clamp(0.0, 1.0);
                }
                r.make = match get("make") {
                    "atmos" => Make::Atmos,
                    "pcm" => Make::Pcm,
                    "both" => Make::Both,
                    _ => r.make,
                };
                store::update(&self.shop.home, PREFS, |p: &mut Option<Prefs>| *p = Some(Prefs { recipe: *r }))?;
                Ok(json!({}))
            }
            "atmosify" => {
                let recipe = *self.recipe.lock().unwrap();
                let id = self.shop.atmosify(get("hash"), recipe, &self.log())?;
                Ok(json!({ "job": id }))
            }
            "retry" => {
                let id: u64 = get("job").parse().context("job id")?;
                let n = queue::retry(&self.shop.home, &[id], get("over_cap") == "1")?;
                Ok(json!({ "requeued": n }))
            }
            "play" => Ok(json!({ "message": open_player(&self.shop.cfg.renders_dir)? })),
            "reveal" => {
                let p = PathBuf::from(get("path"));
                let dir = if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or_default() };
                std::process::Command::new("xdg-open").arg(&dir).spawn().context("xdg-open")?;
                Ok(json!({}))
            }
            "log" => {
                tracing::warn!("Store page: {}", get("msg"));
                Ok(json!({}))
            }
            "nav" => {
                let ev = match get("do") {
                    "back" => UserEvent::StoreBack,
                    "forward" => UserEvent::StoreForward,
                    "reload" => UserEvent::StoreReload,
                    "home" => UserEvent::Navigate(crate::WELCOME_URL.into()),
                    _ => bail!("nav: back, forward, reload or home"),
                };
                let _ = self.proxy.send_event(ev);
                Ok(json!({}))
            }
            _ => bail!("unknown call {path}"),
        }
    }

    fn status(&self) -> Result<Value> {
        let home = &self.shop.home;
        let q = queue::load(home)?;
        let w = wants::load(home)?;
        let now = store::now();
        let prices_changed = std::mem::take(&mut self.activity.lock().unwrap().prices_changed);
        let act = self.activity.lock().unwrap();
        let jobs: Vec<Value> = q
            .jobs
            .iter()
            .rev()
            .filter(|j| j.state != JobState::Done || now.saturating_sub(j.updated) < 12 * 3600)
            .take(20)
            .map(|j| {
                let stage = act.stages.get(&j.id);
                // The file to play: the Atmos .mp4 first.
                let play = j.outputs.iter().find(|p| p.extension().is_some_and(|e| e == "mp4")).or(j.outputs.first());
                json!({
                    "id": j.id, "name": j.name, "state": j.state, "note": j.note,
                    "stage": stage.map(|s| s.0.clone()), "fraction": stage.map(|s| s.1),
                    "play": play, "outputs": j.outputs,
                })
            })
            .collect();
        let waiting: Vec<Value> = w
            .wants
            .iter()
            .rev()
            .filter(|x| x.state == WantState::Waiting && now.saturating_sub(x.created) < wants::MAX_AGE_S)
            .take(20)
            .map(|x| json!({ "id": x.id, "name": x.name(), "store": x.store, "url": x.url }))
            .collect();
        let month = spend::this_month();
        let spent = spend::spent(home, &month)?;
        let aws = atmosify_engine::atmos::AtmosConfig::load().ok().flatten().is_some();
        let downloads: Vec<Download> = self.downloads.lock().unwrap().iter().rev().take(10).cloned().collect();
        Ok(json!({
            "jobs": jobs,
            "wants": waiting,
            "downloads": downloads,
            "lines": act.lines.iter().rev().take(12).collect::<Vec<_>>(),
            "spent": spend::usd(spent),
            "cap": spend::usd(self.shop.cfg.aws_monthly_cap_usd),
            "aws": aws,
            "runner": *self.runner.lock().unwrap(),
            "recipe": *self.recipe.lock().unwrap(),
            "store_url": *self.store_url.lock().unwrap(),
            "prices_changed": prices_changed,
            "library": tilde(&self.shop.cfg.library_dir),
            "renders": tilde(&self.shop.cfg.renders_dir),
        }))
    }
}

/// Open the Player on the Atmosify folder; it selects new renders by itself. If it is already
/// running, the song is there already.
fn open_player(folder: &Path) -> Result<String> {
    if process_running("atmosify-player") {
        return Ok("The Player is open: new renders are at the top, marked NEW.".into());
    }
    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name("atmosify-player"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("atmosify-player"));
    let mut child = std::process::Command::new(&exe).arg(folder).spawn().with_context(|| format!("starting {}", exe.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(format!("Player opened on {}", tilde(folder)))
}

fn process_running(name: &str) -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else { return false };
    rd.flatten().any(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name))
}

/// `a=1&b=x%20y` → map.
pub fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&').filter(|p| !p.is_empty()).filter_map(|p| p.split_once('=').or(Some((p, "")))).map(|(k, v)| (http::decode(k), http::decode(v))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query() {
        let q = parse_query("q=bad+computer%20riddle&t=abc&flag");
        assert_eq!(q["q"], "bad computer riddle");
        assert_eq!(q["t"], "abc");
        assert_eq!(q["flag"], "");
    }
}
