//! Atmosify shop (docs/shop-design.md): search stores (`search`), remember what you are buying
//! (`wants`), and file each lossless download under the music folder and render it as Simple mode
//! would (real Atmos by default) into the Atmosify folder, where the Player picks it up. Buying
//! itself happens on the store's own pages, in the Store window or your browser (DS1); the inbox
//! is the one path every store shares (DS2).

pub mod config;
pub mod downloads;
pub mod http;
pub mod import;
pub mod inbox;
pub mod library;
pub mod pack;
pub mod prices;
pub mod queue;
pub mod search;
pub mod spend;
pub mod store;
pub mod tags;
pub mod text;
pub mod unzip;
pub mod wants;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use atmosify_engine::Progress;

pub use config::{Home, InboxAction, Make, ShopConfig};
pub use import::Outcome;
use queue::{JobState, Rendered};

/// Something the inbox did, for the CLI log (and notifications).
#[derive(Clone, Debug)]
pub enum Event {
    /// A finished download was picked up.
    Arrived(PathBuf),
    Imported(Outcome),
    Queued { id: u64, name: String },
    /// A render moved to a new stage (`Separating stems`, `Encoding Atmos (AWS)` …).
    Stage { id: u64, name: String, stage: String, fraction: f32 },
    /// How far the current stage is.
    Progress { id: u64, fraction: f32 },
    Rendered { id: u64, name: String, outputs: Vec<PathBuf>, note: String },
    Held { id: u64, name: String, reason: String },
    Failed { id: u64, name: String, error: String },
    /// Taken off the queue while it was rendering.
    Cancelled { id: u64, name: String },
    /// Couldn't import a download (I/O and the like); it will not be retried automatically.
    Error { path: PathBuf, error: String },
}

pub type Log = Arc<dyn Fn(&Event) + Send + Sync>;

pub struct Shop {
    pub home: Home,
    pub cfg: ShopConfig,
}

impl Shop {
    /// The user's shop (`~/.config/atmosify/shop.toml`, written with defaults on first use).
    pub fn open() -> Result<Shop> {
        let home = Home::locate()?;
        let cfg = ShopConfig::load_or_init(&home)?;
        Ok(Shop { home, cfg })
    }

    /// Import files or ZIPs by hand (same gate, filing and queue as the inbox).
    pub fn import(&self, paths: &[PathBuf], action: InboxAction, render: bool, log: &Log) -> Result<()> {
        let default = render.then(|| wants::Recipe::from(&self.cfg.render));
        for p in paths {
            self.import_one(p, action, default, None, log);
        }
        Ok(())
    }

    /// A download the Store window caught: moved in, matched to the Want it was bought for;
    /// one no Want claims is rendered with `recipe` (the Store's current choice).
    pub fn import_download(&self, p: &Path, hint: Option<u64>, recipe: wants::Recipe, log: &Log) -> Vec<Outcome> {
        self.import_one(p, InboxAction::Move, Some(recipe), hint, log)
    }

    /// Queue a filed song for rendering with a recipe (the Store's ✦ Atmosify).
    pub fn atmosify(&self, hash: &str, recipe: wants::Recipe, log: &Log) -> Result<u64> {
        let ix = library::Index::load(&self.home)?;
        let e = ix.entries.get(hash).with_context(|| format!("{hash} is not in the library"))?;
        let id = queue::enqueue_with(&self.home, e, recipe)?;
        log(&Event::Queued { id, name: e.tags.display().unwrap_or_else(|| e.origin.clone()) });
        Ok(id)
    }

    /// Queue the Studio's songs behind whatever is waiting; returns how many were new.
    pub fn enqueue_studio(&self, songs: Vec<queue::StudioSong>, log: &Log) -> Result<usize> {
        let added = queue::enqueue_studio(&self.home, songs)?;
        for (id, name) in &added {
            log(&Event::Queued { id: *id, name: name.clone() });
        }
        Ok(added.len())
    }

    /// `default`: the recipe for arrivals no Want claims (`None`: file them only). Wants always
    /// render, with their own recipe.
    fn import_one(&self, p: &Path, action: InboxAction, default: Option<wants::Recipe>, hint: Option<u64>, log: &Log) -> Vec<Outcome> {
        match import::import_path(&self.home, &self.cfg, p, action, hint) {
            Ok(outs) => {
                for o in &outs {
                    log(&Event::Imported(o.clone()));
                    self.notify_import(o);
                    let (entry, recipe) = match o {
                        Outcome::Filed { entry, want, .. } => (Some((**entry).clone()), want.as_ref().map(|w| w.recipe).or(default)),
                        // Bought again (or already filed): render the copy we have, as the Want asks.
                        Outcome::Duplicate { hash, want: Some(w), .. } => (library::Index::load(&self.home).ok().and_then(|ix| ix.entries.get(hash).cloned()), Some(w.recipe)),
                        _ => (None, None),
                    };
                    if let (Some(entry), Some(recipe)) = (entry, recipe) {
                        match queue::enqueue_with(&self.home, &entry, recipe) {
                            Ok(id) => log(&Event::Queued { id, name: entry.tags.display().unwrap_or_else(|| entry.origin.clone()) }),
                            Err(e) => log(&Event::Error { path: entry.path.clone(), error: format!("queueing: {e:#}") }),
                        }
                    }
                }
                outs
            }
            Err(e) => {
                log(&Event::Error { path: p.to_path_buf(), error: format!("{e:#}") });
                self.notify("Atmosify: couldn't import a download", &format!("{}: {e:#}", file_name(p)));
                vec![]
            }
        }
    }

    /// Watch the inbox and render arrivals until `stop` (Ctrl-C) — or, with `once`, until the
    /// downloads present now are handled and the queue is empty.
    pub fn run(&self, once: bool, stop: Arc<AtomicBool>, log: Log) -> Result<()> {
        let _runner = self.runner_lock()?.context("another Atmosify inbox is already running (the Store window or `atmosify inbox watch`)")?;
        let mut w = inbox::Watcher::new(&self.home, &self.cfg)?;
        let n = queue::recover(&self.home)?;
        if n > 0 {
            tracing::info!("{n} interrupted render(s) back in the queue");
        }
        let idle = Arc::new(AtomicBool::new(false));
        let worker = {
            let (home, cfg, stop, idle, log) = (self.home.clone(), self.cfg.clone(), stop.clone(), idle.clone(), log.clone());
            std::thread::Builder::new().name("shop-render".into()).spawn(move || render_loop(&home, &cfg, &stop, &idle, &log))?
        };
        let poll = Duration::from_millis(if once { 250 } else { self.cfg.poll_ms.max(250) });
        let start = Instant::now();
        let auto = self.cfg.render.auto;
        while !stop.load(Ordering::Relaxed) {
            for (path, stamp) in w.poll()? {
                log(&Event::Arrived(path.clone()));
                let outs = self.import_one(&path, self.cfg.inbox_action, auto.then(|| wants::Recipe::from(&self.cfg.render)), None, &log);
                let word = outs.first().map(|o| o.word()).unwrap_or("error");
                w.mark(&path, stamp, word)?;
            }
            // `once`: done when nothing is settling (after one settle period) and the queue is idle.
            if once && w.settling() == 0 && start.elapsed() > Duration::from_millis(self.cfg.settle_ms + 500) && idle.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(poll);
        }
        stop.store(true, Ordering::Relaxed);
        let _ = worker.join();
        Ok(())
    }

    /// Render queued jobs until the queue is empty, or until `stop` (no inbox).
    pub fn drain(&self, stop: Arc<AtomicBool>, log: Log) -> Result<()> {
        let idle = AtomicBool::new(false);
        render_queue(&self.home, &self.cfg, &stop, &idle, &log, true);
        Ok(())
    }

    /// The inbox and render loop run in one process at a time: `None` when another holds them.
    pub fn runner_lock(&self) -> Result<Option<std::fs::File>> {
        std::fs::create_dir_all(&self.home.state)?;
        let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.home.file("runner.lock"))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    fn notify_import(&self, o: &Outcome) {
        match o {
            Outcome::Rejected { name, reason } => self.notify("Atmosify: download not used", &format!("{name}: {reason}")),
            Outcome::Filed { entry, .. } if !self.cfg.render.auto => {
                self.notify("Atmosify: filed", &entry.tags.display().unwrap_or_else(|| entry.origin.clone()))
            }
            _ => {}
        }
    }

    fn notify(&self, summary: &str, body: &str) {
        notify(self.cfg.notify, summary, body);
    }
}

/// A desktop notification, if `notify-send` is there.
pub fn notify(enabled: bool, summary: &str, body: &str) {
    if !enabled {
        return;
    }
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=Atmosify", "--icon=atmosify", summary, body])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut c| c.wait());
}

fn render_loop(home: &Home, cfg: &ShopConfig, stop: &Arc<AtomicBool>, idle: &AtomicBool, log: &Log) {
    render_queue(home, cfg, stop, idle, log, false);
}

/// Render jobs one at a time. `drain`: return when the queue is empty; else poll until `stop`.
fn render_queue(home: &Home, cfg: &ShopConfig, stop: &Arc<AtomicBool>, idle: &AtomicBool, log: &Log, drain: bool) {
    while !stop.load(Ordering::Relaxed) {
        let job = match queue::claim(home) {
            Ok(j) => j,
            Err(e) => {
                tracing::error!("render queue: {e:#}");
                None
            }
        };
        let Some(job) = job else {
            idle.store(true, Ordering::Relaxed);
            if drain {
                return;
            }
            std::thread::sleep(Duration::from_millis(1000));
            continue;
        };
        idle.store(false, Ordering::Relaxed);
        let progress = Progress::new();
        // Report stage changes while the render runs; cancel it if we are told to stop.
        let watch_done = Arc::new(AtomicBool::new(false));
        let monitor = {
            let (p, done, stop, log, id, name) = (progress.clone(), watch_done.clone(), stop.clone(), log.clone(), job.id, job.name.clone());
            let home = home.clone();
            std::thread::spawn(move || {
                let mut last = String::new();
                let mut last_f = 0.0f32;
                let mut ticks = 0u32;
                while !done.load(Ordering::Relaxed) {
                    let (stage, f) = p.get();
                    if stage != last && !stage.is_empty() {
                        log(&Event::Stage { id, name: name.clone(), stage: stage.clone(), fraction: f });
                        last = stage;
                        last_f = f;
                    } else if (f - last_f).abs() >= 0.01 {
                        log(&Event::Progress { id, fraction: f });
                        last_f = f;
                    }
                    ticks += 1;
                    if stop.load(Ordering::Relaxed) || (ticks.is_multiple_of(4) && queue::cancel_requested(&home, id)) {
                        p.cancel();
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            })
        };
        let res = queue::run(home, cfg, &job, &progress);
        watch_done.store(true, Ordering::Relaxed);
        let _ = monitor.join();
        let (state, outputs, note) = match res {
            Ok(Rendered::Done { outputs, note }) => {
                log(&Event::Rendered { id: job.id, name: job.name.clone(), outputs: outputs.clone(), note: note.clone() });
                if !outputs.is_empty() {
                    let dir = outputs[0].parent().unwrap_or(&cfg.renders_dir);
                    notify(cfg.notify, &format!("Ready: {}", job.name), &format!("{note}\nIn {}", config::tilde(dir)));
                }
                (JobState::Done, outputs, note)
            }
            Ok(Rendered::Held(reason)) => {
                log(&Event::Held { id: job.id, name: job.name.clone(), reason: reason.clone() });
                notify(cfg.notify, &format!("Waiting: {}", job.name), &reason);
                (JobState::Held, vec![], reason)
            }
            Err(_) if progress.cancelled() && queue::cancel_requested(home, job.id) => {
                if let Err(e) = queue::remove(home, job.id) {
                    tracing::error!("render queue: {e:#}");
                }
                log(&Event::Cancelled { id: job.id, name: job.name.clone() });
                continue;
            }
            Err(e) if progress.cancelled() => {
                // Stopped mid-render: back to the queue for the next run.
                let _ = queue::finish(home, job.id, JobState::Queued, vec![], "interrupted".into());
                log(&Event::Failed { id: job.id, name: job.name.clone(), error: format!("interrupted ({e:#}); it will run again next time") });
                continue;
            }
            Err(e) => {
                let error = format!("{e:#}");
                log(&Event::Failed { id: job.id, name: job.name.clone(), error: error.clone() });
                notify(cfg.notify, &format!("Render failed: {}", job.name), &error);
                (JobState::Failed, vec![], error)
            }
        };
        if let Err(e) = queue::finish(home, job.id, state, outputs, note) {
            tracing::error!("render queue: {e:#}");
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
