//! The Store tab (docs/shop-design.md §4.13): search the stores, compare their lossless offers
//! and prices, buy (the store's page opens in the panel on the right, or the checkout window when
//! the app window can't host it), and watch each purchase get
//! filed and atmosified; ▶ Play hands it to the Library tab. This process also runs the shop's
//! inbox and render queue while the app is open (unless `atmosify inbox watch` already does).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use atmosify_shop::config::tilde;
use atmosify_shop::queue::{self, Job, JobState, StudioSong};
use atmosify_shop::search::{Offer, Results, Song};
use atmosify_shop::wants::{self, Recipe, Want, WantState};
use atmosify_shop::{Event, Log, Make, Shop, downloads, prices, spend, store};
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke, Ui, vec2};

use crate::app::{App, SimpleOutput};
use crate::checkout::embed::Browser;
use crate::theme;

enum Msg {
    Results(String, Result<Results, String>),
    Art(String, Option<egui::ColorImage>),
}

enum Art {
    Loading,
    Ready(egui::TextureHandle),
    Failed,
}

#[derive(Default)]
struct Activity {
    /// Render stage per job id (from this process's runner).
    stages: HashMap<u64, (String, f32)>,
}

#[derive(Default)]
struct Status {
    jobs: Vec<Job>,
    wants: Vec<Want>,
    downloads: Vec<downloads::Download>,
    spent: f64,
    aws: bool,
}

pub struct StoreTab {
    shop: Option<Arc<Shop>>,
    error: Option<String>,
    query: String,
    last_query: String,
    searching: bool,
    results: Option<Results>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    art: HashMap<String, Art>,
    activity: Arc<Mutex<Activity>>,
    /// This process runs the inbox and render queue.
    here: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    runner: Option<std::thread::JoinHandle<()>>,
    status: Status,
    status_at: Option<Instant>,
    prices_mtime: Option<SystemTime>,
    done_seen: Option<HashSet<u64>>,
    /// Renders that finished since the window last looked (`take_finished`).
    finished: Vec<Job>,
    runner_tried: Instant,
    checkout: Option<Child>,
    /// The store pages' panel (`None` until first shown, or when the window can't host it).
    browser: Option<Browser>,
    browser_tried: bool,
    preview: Option<(String, Child)>,
    banner: Option<(String, bool)>,
    /// A render to play: the GUI switches to the Library tab and plays it.
    pub play: Option<PathBuf>,
    ctx: egui::Context,
}

impl StoreTab {
    pub fn new(ctx: &egui::Context) -> StoreTab {
        let (tx, rx) = unbounded();
        let (shop, error) = match Shop::open() {
            Ok(s) => (Some(Arc::new(s)), None),
            Err(e) => (None, Some(format!("The shop's settings couldn't be read: {e:#}"))),
        };
        let mut t = StoreTab {
            shop,
            error,
            query: String::new(),
            last_query: String::new(),
            searching: false,
            results: None,
            tx,
            rx,
            art: HashMap::new(),
            activity: Arc::default(),
            here: Arc::default(),
            stop: Arc::default(),
            runner: None,
            status: Status::default(),
            status_at: None,
            prices_mtime: None,
            done_seen: None,
            finished: vec![],
            runner_tried: Instant::now(),
            checkout: None,
            browser: None,
            browser_tried: false,
            preview: None,
            banner: None,
            play: None,
            ctx: ctx.clone(),
        };
        t.start_runner();
        t
    }

    /// Run the inbox and render queue on a thread, unless another Atmosify process holds them.
    fn start_runner(&mut self) {
        self.runner_tried = Instant::now();
        let Some(shop) = &self.shop else { return };
        match shop.runner_lock() {
            Ok(Some(lock)) => drop(lock),
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("shop runner lock: {e:#}");
                return;
            }
        }
        self.here.store(true, Ordering::Relaxed);
        let s = Shop { home: shop.home.clone(), cfg: shop.cfg.clone() };
        let (stop, here, log) = (self.stop.clone(), self.here.clone(), self.log());
        self.runner = std::thread::Builder::new()
            .name("shop-runner".into())
            .spawn(move || {
                if let Err(e) = s.run(false, stop, log) {
                    tracing::warn!("shop inbox: {e:#}");
                    here.store(false, Ordering::Relaxed);
                }
            })
            .ok();
    }

    fn log(&self) -> Log {
        let (a, ctx) = (self.activity.clone(), self.ctx.clone());
        Arc::new(move |e: &Event| {
            let mut a = a.lock().unwrap();
            match e {
                Event::Stage { id, stage, fraction, .. } => {
                    a.stages.insert(*id, (stage.clone(), *fraction));
                }
                Event::Progress { id, fraction } => {
                    if let Some(s) = a.stages.get_mut(id) {
                        s.1 = *fraction;
                    }
                }
                Event::Rendered { id, .. } | Event::Held { id, .. } | Event::Failed { id, .. } | Event::Cancelled { id, .. } => {
                    a.stages.remove(id);
                }
                _ => {}
            }
            ctx.request_repaint();
        })
    }

    /// Run a search (also the screenshot hook's `ATMOSIFY_SHOT_SEARCH`).
    pub fn start_search(&mut self, q: String) {
        self.query = q.clone();
        self.search(q, false);
    }

    /// Results or cover art still loading (the screenshot hook waits).
    pub fn settling(&self) -> bool {
        self.searching || self.art.values().any(|a| matches!(a, Art::Loading))
    }

    /// Work that quitting would interrupt: a download, or a render this process runs.
    pub fn busy(&self) -> usize {
        let renders = if self.here.load(Ordering::Relaxed) { self.status.jobs.iter().filter(|j| matches!(j.state, JobState::Queued | JobState::Running)).count() } else { 0 };
        renders + self.status.downloads.iter().filter(|d| d.state == "downloading" || d.state == "importing").count()
    }

    pub fn take_finished(&mut self) -> Vec<Job> {
        std::mem::take(&mut self.finished)
    }

    /// Stop the runner (a render in flight is cancelled and requeued) and the preview.
    pub fn on_exit(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some((_, mut c)) = self.preview.take() {
            let _ = c.kill();
        }
        if let Some(h) = self.runner.take() {
            let _ = h.join();
        }
    }

    // ── Every frame ─────────────────────────────────────────────────────────────

    pub fn poll(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Results(q, r) => {
                    if q != self.last_query {
                        continue;
                    }
                    self.searching = false;
                    match r {
                        Ok(r) => {
                            for s in &r.songs {
                                if let Some(u) = &s.artwork {
                                    self.fetch_art(u);
                                }
                            }
                            self.results = Some(r);
                        }
                        Err(e) => self.banner = Some((format!("Search failed: {e}"), true)),
                    }
                }
                Msg::Art(url, img) => {
                    let a = match img {
                        Some(img) => Art::Ready(self.ctx.load_texture(&url, img, egui::TextureOptions::LINEAR)),
                        None => Art::Failed,
                    };
                    self.art.insert(url, a);
                }
            }
        }
        if let Some((_, c)) = &mut self.preview
            && c.try_wait().ok().flatten().is_some()
        {
            self.preview = None;
        }
        if self.status_at.is_none_or(|t| t.elapsed() > Duration::from_millis(900)) {
            self.refresh_status();
        }
    }

    fn refresh_status(&mut self) {
        self.status_at = Some(Instant::now());
        let Some(shop) = self.shop.clone() else { return };
        let home = &shop.home;
        let now = store::now();
        self.status.jobs = queue::load(home).map(|q| q.jobs).unwrap_or_default();
        self.status.wants = wants::load(home).map(|w| w.wants).unwrap_or_default();
        self.status.downloads = downloads::load(home).map(|d| d.items.into_iter().filter(|x| now.saturating_sub(x.at) < 6 * 3600).collect()).unwrap_or_default();
        self.status.spent = spend::spent(home, &spend::this_month()).unwrap_or(0.0);
        self.status.aws = atmosify_engine::atmos::AtmosConfig::load().ok().flatten().is_some();
        // Refresh the results (quietly) when a render finished or a store page showed new prices.
        let done: HashSet<u64> = self.status.jobs.iter().filter(|j| j.state == JobState::Done).map(|j| j.id).collect();
        let mtime = std::fs::metadata(home.file(prices::FILE)).and_then(|m| m.modified()).ok();
        let mut new_done = false;
        if let Some(seen) = &self.done_seen {
            for j in self.status.jobs.iter().filter(|j| j.state == JobState::Done && !seen.contains(&j.id)) {
                new_done = true;
                self.finished.push(j.clone());
            }
        }
        // Another process had the queue (`atmosify inbox watch`) and may have quit: take over.
        if !self.here.load(Ordering::Relaxed) && self.runner_tried.elapsed() > Duration::from_secs(5) {
            self.start_runner();
        }
        let new_prices = self.prices_mtime.is_some() && mtime != self.prices_mtime;
        self.done_seen = Some(done);
        self.prices_mtime = mtime.or(Some(SystemTime::UNIX_EPOCH));
        if (new_done || new_prices) && !self.last_query.is_empty() && !self.searching {
            self.search(self.last_query.clone(), true);
        }
        if self.queue_len() > 0 || self.busy() > 0 {
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn search(&mut self, q: String, quiet: bool) {
        let Some(shop) = self.shop.clone() else { return };
        self.last_query = q.clone();
        if !quiet {
            self.searching = true;
            self.results = None;
            self.banner = None;
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = atmosify_shop::search::search(&shop.home, &shop.cfg, &q).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Results(q, r));
            ctx.request_repaint();
        });
    }

    fn fetch_art(&mut self, url: &str) {
        if self.art.contains_key(url) {
            return;
        }
        self.art.insert(url.to_string(), Art::Loading);
        let (tx, ctx, url) = (self.tx.clone(), self.ctx.clone(), url.to_string());
        std::thread::spawn(move || {
            let img = atmosify_shop::http::get_bytes(&url, 4 << 20).ok().and_then(|b| image::load_from_memory(&b).ok()).map(|i| {
                let i = i.thumbnail(160, 160).to_rgba8();
                egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], i.as_raw())
            });
            let _ = tx.send(Msg::Art(url, img));
            ctx.request_repaint();
        });
    }

    // ── Actions ─────────────────────────────────────────────────────────────────

    /// The recipe new purchases get: Simple mode's slider and *Make*.
    fn recipe(app: &App) -> Recipe {
        Recipe { make: app.settings.simple_output.make(), slider: app.character }
    }

    fn buy(&mut self, app: &App, s: &Song, o: &Offer) {
        let Some(shop) = self.shop.clone() else { return };
        let recipe = Self::recipe(app);
        let id = match wants::add(&shop.home, &s.artist, &s.title, s.album.clone(), s.duration_s, o.store, &o.url, recipe) {
            Ok(id) => id,
            Err(e) => return self.banner = Some((format!("{e:#}"), true)),
        };
        let place = if let Some(b) = &mut self.browser {
            b.open(&o.url, Some(id), recipe);
            "on the right"
        } else {
            let cmd = serde_json::json!({ "open": o.url, "want": id, "make": recipe.make, "slider": recipe.slider }).to_string();
            if let Err(e) = self.open_checkout(&cmd) {
                return self.banner = Some((format!("Opening the checkout window: {e:#}"), true));
            }
            "in the checkout window"
        };
        let how = match o.store {
            "bandcamp" => "On Bandcamp: Buy Digital Track, pay, pick FLAC, Download.",
            "beatport" => "On Beatport: add the FLAC/WAV upgrade to the purchase, pay, then download the lossless file.",
            _ => "Buy the lossless (FLAC or WAV) download, then download it.",
        };
        self.banner = Some((format!("{} – {}: the store opened {place}. {how} It comes back here and is atmosified as {}.", s.artist, s.title, recipe_label(recipe)), false));
        self.status_at = None;
    }

    /// Show a page in the checkout window: tell the running one, or start it.
    fn open_checkout(&mut self, cmd: &str) -> anyhow::Result<()> {
        if let Some(c) = &mut self.checkout {
            let alive = c.try_wait().ok().flatten().is_none();
            if alive && let Some(stdin) = c.stdin.as_mut() && writeln!(stdin, "{cmd}").and_then(|_| stdin.flush()).is_ok() {
                return Ok(());
            }
        }
        let exe = std::env::current_exe()?;
        let child = Command::new(exe).arg("--checkout").arg(cmd).stdin(Stdio::piped()).spawn()?;
        self.checkout = Some(child);
        Ok(())
    }

    fn preview(&mut self, url: &str) {
        if let Some((u, mut c)) = self.preview.take() {
            let _ = c.kill();
            let _ = c.wait();
            if u == url {
                return;
            }
        }
        match Command::new("ffplay").args(["-nodisp", "-autoexit", "-loglevel", "quiet", url]).stdin(Stdio::null()).spawn() {
            Ok(c) => self.preview = Some((url.to_string(), c)),
            Err(e) => self.banner = Some((format!("Preview needs ffplay: {e}"), true)),
        }
    }

    // ── UI ──────────────────────────────────────────────────────────────────────

    /// `modal`: a dialog is up; the page (a window of its own) stays hidden so it can't cover it.
    pub fn show(&mut self, ui: &mut Ui, app: &mut App, frame: &eframe::Frame, modal: bool) {
        self.ctx.request_repaint_after(Duration::from_secs(1));
        if !self.browser_tried
            && let Some(shop) = self.shop.clone()
        {
            self.browser_tried = true;
            match Browser::new(frame, shop, Self::recipe(app)) {
                Ok(mut b) => {
                    // Test hook: open a page in the panel at once.
                    if let Ok(u) = std::env::var("ATMOSIFY_STORE_OPEN") {
                        b.open(&u, None, Self::recipe(app));
                    }
                    self.browser = Some(b);
                }
                Err(e) => tracing::info!("store pages open in the checkout window: {e:#}"),
            }
        }
        // A click back in the app takes the keyboard back from the page.
        if let Some(b) = &self.browser
            && b.visible()
            && ui.input(|i| i.pointer.any_pressed())
        {
            b.focus_app();
        }
        if let Some(e) = &self.error {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.add_space(24.0);
                ui.label(RichText::new(e).color(theme::ERROR));
            });
            return;
        }
        egui::Panel::top("store-top").show(ui, |ui| {
            ui.add_space(6.0);
            self.top(ui, app);
            ui.add_space(6.0);
        });
        if self.browser.is_some() {
            let half = ui.available_width() * 0.52;
            egui::Panel::right("store-browser").resizable(true).default_size(half).min_size(480.0).show(ui, |ui| self.browser_ui(ui, modal));
            egui::Panel::bottom("store-activity-bottom").resizable(true).default_size(230.0).min_size(90.0).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("store-activity-scroll").show(ui, |ui| {
                    ui.add_space(6.0);
                    self.activity_ui(ui);
                });
            });
        } else {
            egui::Panel::right("store-activity").resizable(true).default_size(380.0).min_size(300.0).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("store-activity-scroll").show(ui, |ui| {
                    ui.add_space(6.0);
                    self.activity_ui(ui);
                });
            });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some((text, bad)) = self.banner.clone() {
                egui::Frame::new().fill(if bad { Color32::from_rgb(0x4a, 0x23, 0x23) } else { theme::ACCENT_DIM }).corner_radius(6.0).inner_margin(9.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(text).color(Color32::from_gray(230))).wrap());
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                            if ui.small_button("✕").clicked() {
                                self.banner = None;
                            }
                        });
                    });
                });
                ui.add_space(8.0);
            }
            egui::ScrollArea::vertical().id_salt("store-results").show(ui, |ui| self.results_ui(ui, app));
        });
    }

    /// The panel: a toolbar (back, forward, reload, the page's real address) over the page.
    fn browser_ui(&mut self, ui: &mut Ui, modal: bool) {
        let Some(b) = &mut self.browser else { return };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("⏴").on_hover_text("Back").clicked() {
                b.back();
            }
            if ui.button("⏵").on_hover_text("Forward").clicked() {
                b.forward();
            }
            if ui.button("⟳").on_hover_text("Reload").clicked() {
                b.reload();
            }
            let url = b.url();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!url.is_empty(), egui::Button::new("Open in browser")).clicked() {
                    let _ = Command::new("xdg-open").arg(&url).spawn();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if url.is_empty() {
                        ui.label(RichText::new("Store pages open here").color(theme::MUTED));
                    } else {
                        let secure = url.starts_with("https://");
                        ui.label(RichText::new(if secure { "🔒" } else { "⚠" }).color(if secure { theme::ACCENT } else { theme::WARN }))
                            .on_hover_text(if secure { "A secure connection to this address" } else { "Not a secure connection" });
                        ui.add(egui::Label::new(RichText::new(&url).monospace().small()).truncate()).on_hover_text(&url);
                    }
                });
            });
        });
        ui.add_space(4.0);
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, egui::Sense::hover());
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(0x1b, 0x1c, 0x1e));
        if !modal {
            b.place(rect, ui.ctx().pixels_per_point());
        }
    }

    /// After the frame's UI: hide the page if it wasn't shown, and run its GTK loop.
    pub fn end_frame(&mut self) {
        if let Some(b) = &mut self.browser {
            b.end_frame();
            // The page lives on the app's frames: keep them coming (fast while it's on screen).
            self.ctx.request_repaint_after(Duration::from_millis(if b.visible() { 16 } else { 250 }));
        }
    }

    fn top(&mut self, ui: &mut Ui, app: &mut App) {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.query).hint_text("Search songs or artists: “bad computer riddle”").desired_width(440.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button(RichText::new("Search").strong()).clicked() || enter) && !self.query.trim().is_empty() {
                self.search(self.query.trim().to_string(), false);
            }
        });
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Atmosify purchases as").color(theme::MUTED));
            for (t, name) in [(0.0, "Max Faithful"), (0.5, "Balanced"), (1.0, "Max Wow")] {
                if ui.selectable_label((app.character - t).abs() < 1e-4, name).clicked() {
                    app.set_character_force(t);
                }
            }
            ui.add_space(10.0);
            ui.label(RichText::new("Make").color(theme::MUTED));
            for o in SimpleOutput::ALL {
                if ui.selectable_label(app.settings.simple_output == o, o.label(&app.room)).clicked() {
                    app.settings.simple_output = o;
                }
            }
        });
        let note = if app.settings.simple_output == SimpleOutput::Pcm {
            "Purchases are rendered as lossless 5.1.2-RH FLAC (no AWS cost).".to_string()
        } else if !self.status.aws {
            "Real Atmos needs the one-time AWS setup: run `atmosify atmos setup` in a terminal.".to_string()
        } else {
            let cap = self.shop.as_ref().map(|s| s.cfg.aws_monthly_cap_usd).unwrap_or(0.0);
            format!("Purchases become Dolby Atmos 5.1.2-FH: ≈ $0.03 a song on your AWS account ({} of {} this month).", spend::usd(self.status.spent), spend::usd(cap))
        };
        ui.label(RichText::new(note).small().color(theme::MUTED));
    }

    fn results_ui(&mut self, ui: &mut Ui, app: &mut App) {
        if self.searching {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Searching for “{}”…", self.last_query));
            });
            return;
        }
        let Some(r) = self.results.clone() else {
            ui.add_space(12.0);
            ui.label(RichText::new("Search for a song. Each store's lossless offer is listed with its price: Bandcamp's from the store, Beatport's once you've opened its page (“seen”), the others on their pages.").color(Color32::from_gray(190)));
            ui.add_space(6.0);
            let place = if self.browser.is_some() { "on the right" } else { "in the checkout window" };
            ui.label(RichText::new(format!("Buy opens the store {place}: sign in once, pay in the store's own checkout, download FLAC or WAV. The download comes straight back, is filed in your music folder and atmosified; ▶ Play opens it in the Library.")).color(theme::MUTED));
            return;
        };
        for n in &r.notes {
            ui.label(RichText::new(n).small().color(theme::WARN));
        }
        if r.songs.is_empty() {
            ui.label(format!("No songs found for “{}”.", self.last_query));
        }
        for s in &r.songs {
            self.song_card(ui, app, s);
            ui.add_space(8.0);
        }
    }

    fn song_card(&mut self, ui: &mut Ui, app: &mut App, s: &Song) {
        egui::Frame::new().fill(Color32::from_gray(28)).stroke(Stroke::new(1.0, Color32::from_gray(42))).corner_radius(8.0).inner_margin(12.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                // Cover, with ▶ preview.
                let size = vec2(84.0, 84.0);
                ui.vertical(|ui| {
                    match s.artwork.as_ref().and_then(|u| self.art.get(u)) {
                        Some(Art::Ready(t)) => {
                            ui.add(egui::Image::new(t).fit_to_exact_size(size).corner_radius(6.0));
                        }
                        _ => {
                            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                            ui.painter().rect_filled(rect, 6.0, Color32::from_gray(38));
                        }
                    }
                    if let Some(p) = &s.preview {
                        let on = self.preview.as_ref().is_some_and(|(u, _)| u == p);
                        if ui.small_button(if on { "■ Stop" } else { "▶ Preview" }).clicked() {
                            self.preview(p);
                        }
                    }
                });
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&s.title).size(16.0).strong());
                    let mut sub = vec![s.artist.clone()];
                    if let Some(d) = s.duration_s {
                        sub.push(atmosify_engine::ingest::fmt_time(d));
                    }
                    sub.extend([s.album.clone(), s.year.clone(), s.label.clone(), s.genre.clone()].into_iter().flatten());
                    ui.label(RichText::new(sub.join(" · ")).color(theme::MUTED));
                    // What you have.
                    if !s.renders.is_empty() || s.owned.is_some() {
                        ui.horizontal_wrapped(|ui| {
                            for r in &s.renders {
                                ui.label(RichText::new(format!("✓ {}", r.label)).color(theme::ACCENT));
                                if ui.small_button("▶ Play").on_hover_text("Play it in the Library").clicked() {
                                    self.play = Some(r.path.clone());
                                }
                            }
                            if let Some(o) = &s.owned {
                                ui.label(RichText::new(format!("✓ In your library · {}", o.format)).color(theme::ACCENT)).on_hover_text(tilde(&o.path));
                                if ui.small_button("✦ Atmosify").on_hover_text(format!("Render it as {}", recipe_label(Self::recipe(app)))).clicked() {
                                    self.atmosify(app, &o.hash);
                                }
                            }
                        });
                    }
                    ui.add_space(4.0);
                    for o in &s.offers {
                        self.offer_row(ui, app, s, o);
                    }
                });
            });
        });
    }

    fn offer_row(&mut self, ui: &mut Ui, app: &mut App, s: &Song, o: &Offer) {
        let mut name = RichText::new(o.name).strong();
        if o.best {
            name = name.color(theme::ACCENT);
        }
        let price = match (o.kind, o.price) {
            ("buy", Some(p)) => RichText::new(format!("{}{}", money(p, o.currency.as_deref()), if o.per == Some("album") { " · album" } else { "" })),
            ("seen", Some(p)) => RichText::new(format!("{} seen", money(p, o.currency.as_deref()))),
            ("subscription", _) => RichText::new("Subscription").color(theme::MUTED),
            _ => RichText::new("Price on page").color(theme::MUTED),
        };
        let detail = match &o.note {
            Some(n) => format!("{} · {n}", o.formats),
            None => o.formats.to_string(),
        };
        let h = 24.0;
        ui.horizontal(|ui| {
            let left = Layout::left_to_right(Align::Center);
            ui.allocate_ui_with_layout(vec2(130.0, h), left, |ui| {
                ui.set_min_width(130.0);
                ui.label(name);
                if o.best {
                    ui.label(RichText::new("best").small().color(theme::ACCENT));
                }
            });
            ui.allocate_ui_with_layout(vec2(150.0, h), left, |ui| {
                ui.set_min_width(150.0);
                ui.label(price);
            });
            // The button pinned right; the details take what's left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if o.kind == "buy" { "Buy" } else { "Open" };
                let b = egui::Button::new(if o.best { RichText::new(label).strong().color(Color32::BLACK) } else { RichText::new(label) })
                    .fill(if o.best { theme::ACCENT } else { Color32::from_gray(48) })
                    .min_size(vec2(64.0, 0.0));
                if ui.add(b).on_hover_text(format!("Open {} in the checkout window", o.url)).clicked() {
                    self.buy(app, s, o);
                }
                ui.with_layout(left, |ui| {
                    ui.add(egui::Label::new(RichText::new(&detail).small().color(theme::MUTED)).truncate()).on_hover_text(&detail);
                });
            });
        });
    }

    fn atmosify(&mut self, app: &App, hash: &str) {
        let Some(shop) = self.shop.clone() else { return };
        let recipe = Self::recipe(app);
        match shop.atmosify(hash, recipe, &self.log()) {
            Ok(_) => self.banner = Some((format!("Atmosifying as {}…", recipe_label(recipe)), false)),
            Err(e) => self.banner = Some((format!("{e:#}"), true)),
        }
        self.status_at = None;
    }

    /// Queue the Studio's songs behind whatever is waiting; returns how many were new.
    pub fn enqueue_studio(&mut self, songs: Vec<StudioSong>) -> Result<usize, String> {
        let shop = self.shop.clone().ok_or_else(|| self.error.clone().unwrap_or_default())?;
        self.status_at = None;
        shop.enqueue_studio(songs, &self.log()).map_err(|e| format!("Queueing: {e:#}"))
    }

    /// Renders waiting or running, whoever queued them.
    pub fn queue_len(&self) -> usize {
        self.status.jobs.iter().filter(|j| matches!(j.state, JobState::Queued | JobState::Running)).count()
    }

    /// Renders waiting for you (AWS cap, failed).
    pub fn attention(&self) -> usize {
        self.status.jobs.iter().filter(|j| matches!(j.state, JobState::Held | JobState::Failed)).count()
    }

    /// The whole queue, for the Studio.
    pub fn queue_ui(&mut self, ui: &mut Ui) {
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(theme::ERROR));
            return;
        }
        let a = self.jobs_ui(ui, true);
        let b = self.jobs_ui(ui, false);
        if !a && !b {
            ui.label(RichText::new("Nothing queued. Songs from the Studio and the Store render here one at a time, in the order they were added.").small().color(theme::MUTED));
        }
    }

    /// The queue's rows: with `open` what's rendering, waiting (in the order it will run) or
    /// needs you; else what's done. Returns whether there were any.
    fn jobs_ui(&mut self, ui: &mut Ui, open: bool) -> bool {
        enum Act {
            Retry(u64, bool),
            Cancel(u64),
            Play(PathBuf),
        }
        let mut act = None;
        let mut any = false;
        let jobs = &self.status.jobs;
        if open {
            let stages = self.activity.lock().unwrap().stages.clone();
            for j in jobs.iter().filter(|j| j.state == JobState::Running) {
                any = true;
                let (stage, f) = stages.get(&j.id).cloned().unwrap_or_else(|| ("Rendering…".into(), 0.0));
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if ui.add_enabled(!j.cancel, egui::Button::new("Cancel").small()).clicked() {
                            act = Some(Act::Cancel(j.id));
                        }
                        ui.with_layout(Layout::left_to_right(Align::Min), |ui| row(ui, "✦", theme::ACCENT, &j.name, if j.cancel { "Cancelling…" } else { &stage }));
                    });
                });
                ui.add(egui::ProgressBar::new(f).desired_height(4.0).desired_width(ui.available_width()));
            }
            for (i, j) in jobs.iter().filter(|j| j.state == JobState::Queued).enumerate() {
                any = true;
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if ui.small_button("✕").on_hover_text("Take it off the queue").clicked() {
                            act = Some(Act::Cancel(j.id));
                        }
                        ui.with_layout(Layout::left_to_right(Align::Min), |ui| row(ui, &format!("{}.", i + 1), theme::MUTED, &j.name, &format!("Waiting · {}", job_label(j))));
                    });
                });
            }
            for j in jobs.iter().rev().filter(|j| matches!(j.state, JobState::Held | JobState::Failed)) {
                any = true;
                let held = j.state == JobState::Held;
                row(ui, if held { "⏸" } else { "✗" }, if held { theme::WARN } else { theme::ERROR }, &j.name, &j.note);
                let cap = j.note.contains("AWS cap");
                ui.horizontal(|ui| {
                    if ui.small_button(if cap { "Render anyway" } else { "Retry" }).on_hover_text("Back to the end of the queue").clicked() {
                        act = Some(Act::Retry(j.id, cap));
                    }
                    if ui.small_button("Remove").clicked() {
                        act = Some(Act::Cancel(j.id));
                    }
                });
            }
        } else {
            let now = store::now();
            let mut done: Vec<&Job> = jobs.iter().filter(|j| j.state == JobState::Done && !j.outputs.is_empty() && now.saturating_sub(j.updated) < 12 * 3600).collect();
            done.sort_by_key(|j| std::cmp::Reverse(j.updated));
            for j in done.into_iter().take(10) {
                any = true;
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        let p = j.outputs.iter().find(|p| p.extension().is_some_and(|e| e == "mp4")).or(j.outputs.first());
                        if let Some(p) = p
                            && ui.button(RichText::new("▶ Play").strong()).on_hover_text("Play it in the Library").clicked()
                        {
                            act = Some(Act::Play(p.clone()));
                        }
                        ui.with_layout(Layout::left_to_right(Align::Min), |ui| row(ui, "✓", theme::ACCENT, &j.name, &j.note));
                    });
                });
            }
        }
        if let (Some(a), Some(shop)) = (act, self.shop.clone()) {
            let res = match a {
                Act::Retry(id, cap) => queue::retry(&shop.home, &[id], cap).map(|_| ()),
                Act::Cancel(id) => queue::cancel(&shop.home, id),
                Act::Play(p) => {
                    self.play = Some(p);
                    Ok(())
                }
            };
            if let Err(e) = res {
                self.banner = Some((format!("{e:#}"), true));
            }
            self.status_at = None;
        }
        any
    }

    fn activity_ui(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("ACTIVITY").small().strong().color(theme::MUTED));
        ui.add_space(4.0);
        let st = &self.status;
        let mut any = false;
        for d in st.downloads.iter().rev().filter(|d| d.state == "downloading" || d.state == "importing") {
            any = true;
            row(ui, "⇣", theme::WARN, &d.name, if d.state == "downloading" { "Downloading…" } else { "Filing into your library…" });
        }
        any |= self.jobs_ui(ui, true);
        let st = &self.status;
        let now = store::now();
        let mut forget = None;
        for w in st.wants.iter().rev().filter(|w| w.state == WantState::Waiting && now.saturating_sub(w.created) < wants::MAX_AGE_S).take(8) {
            any = true;
            row(ui, "⏳", theme::WARN, &w.name(), &format!("Waiting for your {} download", w.store));
            if ui.small_button("Forget").clicked() {
                forget = Some(w.id);
            }
        }
        for d in st.downloads.iter().rev().filter(|d| d.state == "not used" || d.state == "failed").take(4) {
            any = true;
            row(ui, "✗", theme::ERROR, &d.name, &d.note);
        }
        any |= self.jobs_ui(ui, false);
        if !any {
            ui.label(RichText::new("Nothing yet. Buy a song and it shows up here.").color(theme::MUTED));
        }
        if let Some(shop) = self.shop.clone() {
            if let Some(id) = forget {
                let _ = wants::cancel(&shop.home, id);
                self.status_at = None;
            }
            ui.add_space(12.0);
            ui.separator();
            let who = if self.here.load(Ordering::Relaxed) { "Rendering here" } else { "Rendering in another Atmosify inbox (`atmosify inbox watch`)" };
            ui.label(RichText::new(format!("{who}. Library {} · renders {}", tilde(&shop.cfg.library_dir), tilde(&shop.cfg.renders_dir))).small().color(theme::MUTED));
        }
    }
}

fn row(ui: &mut Ui, icon: &str, color: Color32, title: &str, sub: &str) {
    ui.horizontal_top(|ui| {
        ui.label(RichText::new(icon).color(color));
        ui.vertical(|ui| {
            ui.label(title);
            if !sub.is_empty() {
                ui.add(egui::Label::new(RichText::new(sub).small().color(theme::MUTED)).wrap());
            }
        });
    });
}

fn money(p: f64, currency: Option<&str>) -> String {
    match currency {
        _ if p == 0.0 => "Name your price".into(),
        Some("USD") | None => format!("${p:.2}"),
        Some(c) => format!("{p:.2} {c}"),
    }
}

/// What a queued job makes: `Max Wow → Dolby Atmos`, or a Studio job's preset and targets.
fn job_label(j: &Job) -> String {
    match &j.studio {
        Some(s) => {
            let t: Vec<&str> = s.targets.iter().map(|t| if t == "atmos" { "Dolby Atmos" } else { t }).collect();
            format!("{} → {}", s.preset, t.join(" + "))
        }
        None => recipe_label(Recipe { make: j.make, slider: j.slider }),
    }
}

fn recipe_label(r: Recipe) -> String {
    let character = match r.slider {
        t if t.abs() < 1e-4 => "Max Faithful".to_string(),
        t if (t - 0.5).abs() < 1e-4 => "Balanced".to_string(),
        t if (t - 1.0).abs() < 1e-4 => "Max Wow".to_string(),
        t => format!("{:.0}% Wow", t * 100.0),
    };
    let make = match r.make {
        Make::Atmos => "Dolby Atmos",
        Make::Pcm => "5.1.2-RH",
        Make::Both => "Atmos + 5.1.2-RH",
    };
    format!("{character} → {make}")
}
