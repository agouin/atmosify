//! The render queue (docs/shop-design.md §4.8), shared by the Studio, the Store and the inbox:
//! one job at a time, first in, first out. A Store or inbox job is a recipe (the anchors at the
//! slider position); a Studio job carries every setting as it was when it was queued. Real-Atmos
//! jobs respect the monthly AWS cap and wait as *held* past it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use atmosify_core::{Accent, Analysis, EngineKind, Overrides, ParamValues, PresetLibrary, RoomProfile};
use atmosify_engine::atmos::{self, AtmosConfig};
use atmosify_engine::export::{self, Bits, ExportOptions, FileFormat};
use atmosify_engine::qa::Severity;
use atmosify_engine::separate::Device;
use atmosify_engine::{Progress, SceneEdits, Target, Track, ingest};
use serde::{Deserialize, Serialize};

use crate::config::{Home, Make, ShopConfig};
use crate::library::Entry;
use crate::wants::Recipe;
use crate::{spend, store};

pub const FILE: &str = "queue.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    /// Waiting for you: past the AWS cap, or AWS not set up.
    Held,
}

/// Everything a Studio render needs, as it was when it was queued: later changes in the Studio
/// don't touch it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Studio {
    pub targets: Vec<String>,
    /// FLAC where the layout allows it (else WAV).
    pub flac: bool,
    pub bits: u8,
    pub out_dir: PathBuf,
    pub room: RoomProfile,
    pub preset: String,
    pub params: ParamValues,
    pub engine: EngineKind,
    pub layers: Overrides,
    pub accents: Vec<Accent>,
    /// This song's structure as edited on the timeline; `None`: its own analysis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<Analysis>,
    pub device: Device,
}

/// A song the Studio queues.
#[derive(Clone, Debug)]
pub struct StudioSong {
    pub path: PathBuf,
    pub name: String,
    pub make: Make,
    pub slider: f32,
    pub studio: Studio,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    /// Library hash of the source (empty for a Studio job: its song needn't be in the library).
    pub hash: String,
    pub path: PathBuf,
    pub name: String,
    pub make: Make,
    pub slider: f32,
    pub state: JobState,
    pub added: u64,
    pub updated: u64,
    #[serde(default)]
    pub outputs: Vec<PathBuf>,
    #[serde(default)]
    pub note: String,
    /// Render even past the monthly AWS cap (`atmosify inbox retry --over-cap`).
    #[serde(default)]
    pub over_cap: bool,
    /// Asked to stop while running: the runner cancels it and drops it.
    #[serde(default)]
    pub cancel: bool,
    /// Queued by the Studio (dropped once done; the sidecar keeps the settings).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio: Option<Box<Studio>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Queue {
    pub next_id: u64,
    pub jobs: Vec<Job>,
}

impl Queue {
    /// Keep the file bounded: drop the oldest finished jobs beyond 500.
    fn trim(&mut self) {
        while self.jobs.len() > 500 {
            let Some(i) = self.jobs.iter().position(|j| j.state == JobState::Done) else { break };
            self.jobs.remove(i);
        }
    }
}

pub fn load(home: &Home) -> Result<Queue> {
    store::load(home, FILE)
}

/// Queue a render of a filed source with the config's recipe. An identical job already waiting
/// or running is reused.
pub fn enqueue(home: &Home, cfg: &ShopConfig, e: &Entry) -> Result<u64> {
    enqueue_with(home, e, Recipe::from(&cfg.render))
}

/// Queue a render with a given recipe (a Want's).
pub fn enqueue_with(home: &Home, e: &Entry, recipe: Recipe) -> Result<u64> {
    let now = store::now();
    let name = e.tags.display().unwrap_or_else(|| e.path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    let (make, slider) = (recipe.make, recipe.slider);
    store::update(home, FILE, |q: &mut Queue| {
        if let Some(j) = q.jobs.iter().find(|j| j.hash == e.hash && j.make == make && j.slider == slider && matches!(j.state, JobState::Queued | JobState::Running)) {
            return j.id;
        }
        q.next_id += 1;
        let id = q.next_id;
        q.jobs.push(Job { id, hash: e.hash.clone(), path: e.path.clone(), name, make, slider, state: JobState::Queued, added: now, updated: now, outputs: vec![], note: String::new(), over_cap: false, cancel: false, studio: None });
        q.trim();
        id
    })
}

/// Queue the Studio's songs, in order, behind whatever is waiting. One already waiting or running
/// with exactly these settings isn't queued twice. Returns the new jobs' ids and names.
pub fn enqueue_studio(home: &Home, songs: Vec<StudioSong>) -> Result<Vec<(u64, String)>> {
    let now = store::now();
    store::update(home, FILE, |q: &mut Queue| {
        let mut added = vec![];
        for s in songs {
            let studio = Box::new(s.studio);
            if q.jobs.iter().any(|j| j.path == s.path && !j.cancel && matches!(j.state, JobState::Queued | JobState::Running) && j.studio.as_ref() == Some(&studio)) {
                continue;
            }
            q.next_id += 1;
            added.push((q.next_id, s.name.clone()));
            q.jobs.push(Job {
                id: q.next_id,
                hash: String::new(),
                path: s.path,
                name: s.name,
                make: s.make,
                slider: s.slider,
                state: JobState::Queued,
                added: now,
                updated: now,
                outputs: vec![],
                note: String::new(),
                over_cap: false,
                cancel: false,
                studio: Some(studio),
            });
        }
        q.trim();
        added
    })
}

/// Take a job off the queue. A running one is asked to stop; the runner then drops it.
pub fn cancel(home: &Home, id: u64) -> Result<()> {
    store::update(home, FILE, |q: &mut Queue| {
        q.jobs.retain_mut(|j| {
            if j.id == id && j.state == JobState::Running {
                j.cancel = true;
            }
            j.id != id || matches!(j.state, JobState::Running | JobState::Done)
        });
    })
}

/// Was this (running) job asked to stop?
pub fn cancel_requested(home: &Home, id: u64) -> bool {
    load(home).is_ok_and(|q| q.jobs.iter().any(|j| j.id == id && j.cancel))
}

/// Drop a job whose render was cancelled.
pub fn remove(home: &Home, id: u64) -> Result<()> {
    store::update(home, FILE, |q: &mut Queue| q.jobs.retain(|j| j.id != id))
}

/// A job left *running* by a watcher that stopped goes back to the queue.
pub fn recover(home: &Home) -> Result<usize> {
    store::update(home, FILE, |q: &mut Queue| {
        let mut n = 0;
        q.jobs.retain(|j| !(j.state == JobState::Running && j.cancel));
        for j in q.jobs.iter_mut().filter(|j| j.state == JobState::Running) {
            j.state = JobState::Queued;
            j.note = "restarted".into();
            n += 1;
        }
        n
    })
}

/// Take the oldest queued job.
pub fn claim(home: &Home) -> Result<Option<Job>> {
    let now = store::now();
    store::update(home, FILE, |q: &mut Queue| {
        let j = q.jobs.iter_mut().find(|j| j.state == JobState::Queued)?;
        j.state = JobState::Running;
        j.updated = now;
        Some(j.clone())
    })
}

pub fn finish(home: &Home, id: u64, state: JobState, outputs: Vec<PathBuf>, note: String) -> Result<()> {
    let now = store::now();
    store::update(home, FILE, |q: &mut Queue| {
        if let Some(j) = q.jobs.iter_mut().find(|j| j.id == id) {
            j.state = state;
            j.outputs = outputs;
            j.note = note;
            j.updated = now;
            if state == JobState::Done {
                j.studio = None;
            }
        }
    })
}

/// Back to the end of the queue: the given failed/held jobs (all of them when `ids` is empty).
pub fn retry(home: &Home, ids: &[u64], over_cap: bool) -> Result<usize> {
    store::update(home, FILE, |q: &mut Queue| {
        let (mut back, rest): (Vec<Job>, Vec<Job>) =
            std::mem::take(&mut q.jobs).into_iter().partition(|j| matches!(j.state, JobState::Failed | JobState::Held) && (ids.is_empty() || ids.contains(&j.id)));
        for j in &mut back {
            j.state = JobState::Queued;
            j.over_cap |= over_cap;
            j.note.clear();
        }
        let n = back.len();
        q.jobs = rest;
        q.jobs.extend(back);
        n
    })
}

/// What `run` did.
pub enum Rendered {
    Done { outputs: Vec<PathBuf>, note: String },
    Held(String),
}

/// The name a render at slider `t` carries, as Simple mode's `character_name`.
pub fn character_name(lib: &PresetLibrary, t: f32) -> String {
    let id = [(0.0, "max-faithful"), (0.5, "balanced"), (1.0, "max-wow")].into_iter().find(|(a, _)| (t - a).abs() < 1e-4).map(|(_, id)| id);
    match id.and_then(|id| lib.get(id)) {
        Some(p) => p.name.clone(),
        None => format!("Faithful ↔ Wow {:.0}%", t * 100.0),
    }
}

/// The sidecar `layout` label an export target produces (`Atmos 5.1.2-FH`, `5.1.2-RH`).
fn target_label(id: &str, room: &RoomProfile) -> Result<String> {
    if let Some(l) = atmos::target_layout(id, room)? {
        return Ok(format!("Atmos {}", l.name));
    }
    Ok(Target::from_id(id).map(|t| t.name()).unwrap_or_else(|| id.to_string()))
}

/// Layout labels already rendered from this source with this preset, by their sidecars.
fn existing(renders: &Path, input_hash: &str, preset: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(rd) = std::fs::read_dir(renders) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if !p.to_string_lossy().ends_with(atmosify_engine::library::SIDECAR_SUFFIX) {
            continue;
        }
        let Ok(v) = std::fs::read(&p).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<serde_json::Value>(&b)?)) else { continue };
        // Only while the media file is still there.
        if v["input_hash"] == input_hash
            && v["preset"] == preset
            && let Some(l) = v["layout"].as_str()
            && atmosify_engine::library::media_for(&p).is_some()
        {
            out.insert(l.to_string());
        }
    }
    out
}

/// How a job renders.
struct Plan {
    params: ParamValues,
    engine: EngineKind,
    device: Device,
    opts: ExportOptions,
}

/// A Studio job: its own settings, always rendered (pressing the button again means again).
fn studio_plan(s: &Studio) -> Plan {
    let mut params = s.params.clone();
    params.sanitize();
    Plan {
        params,
        engine: s.engine,
        device: s.device,
        opts: ExportOptions {
            targets: s.targets.clone(),
            format: if s.flac { FileFormat::Flac } else { FileFormat::Wav },
            bits: Bits::from_u8(s.bits),
            out_dir: s.out_dir.clone(),
            room: s.room.clone(),
            preset_name: s.preset.clone(),
            edits: SceneEdits { overrides: s.layers.clone(), accents: s.accents.clone(), analysis: s.analysis.clone().map(Arc::new) },
            atmos: None,
        },
    }
}

/// A Store or inbox job: the config's settings at the recipe's slider, minus what's already
/// rendered (`targets` may come out empty).
fn recipe_plan(cfg: &ShopConfig, job: &Job) -> Result<Plan> {
    let room = cfg.render.room()?;
    let mut lib = PresetLibrary::builtin();
    if let Some(d) = ingest::config_dir() {
        for w in lib.load_user_dir(&d.join("presets")) {
            tracing::warn!("{w}");
        }
    }
    let mut p = lib.anchors.at(job.slider);
    p.sanitize();
    let preset = character_name(&lib, job.slider);
    let done = existing(&cfg.renders_dir, &job.hash, &preset);
    let mut targets = vec![];
    for t in job.make.targets(&room) {
        if !done.contains(&target_label(&t, &room)?) {
            targets.push(t);
        }
    }
    Ok(Plan {
        params: p,
        engine: EngineKind::Parametric,
        device: cfg.render.device(),
        opts: ExportOptions {
            targets,
            format: FileFormat::Flac,
            bits: Bits::S24,
            out_dir: cfg.renders_dir.clone(),
            room,
            preset_name: preset,
            edits: SceneEdits::default(),
            atmos: None,
        },
    })
}

/// Render a job (blocking; `progress` reports stages and can cancel).
pub fn run(home: &Home, cfg: &ShopConfig, job: &Job, progress: &Arc<Progress>) -> Result<Rendered> {
    let Plan { params: p, engine, device, mut opts } = match &job.studio {
        Some(s) => studio_plan(s),
        None => recipe_plan(cfg, job)?,
    };
    let preset = opts.preset_name.clone();
    if opts.targets.is_empty() {
        return Ok(Rendered::Done { outputs: vec![], note: format!("already rendered ({preset})") });
    }
    let n_atmos = opts.targets.iter().filter(|t| atmos::is_target(t)).count();
    let atmos_cfg = if n_atmos > 0 {
        match AtmosConfig::load()? {
            Some(c) => Some(c),
            None => return Ok(Rendered::Held("real Atmos needs the one-time AWS setup: run `atmosify atmos setup`, then `atmosify inbox retry`".into())),
        }
    } else {
        None
    };
    let probe = ingest::probe(&job.path).with_context(|| format!("{} is gone or unreadable", job.path.display()))?;
    let est = atmos_cfg.as_ref().map(|c| c.estimate_usd(probe.duration_s) * n_atmos as f64).unwrap_or(0.0);
    if est > 0.0 && !job.over_cap {
        let month = spend::this_month();
        let spent = spend::spent(home, &month)?;
        if spent + est > cfg.aws_monthly_cap_usd {
            return Ok(Rendered::Held(format!(
                "AWS cap: {} of {} estimated for {month}, this needs {}. Raise aws_monthly_cap_usd or run `atmosify inbox retry --over-cap`",
                spend::usd(spent),
                spend::usd(cfg.aws_monthly_cap_usd),
                spend::usd(est)
            )));
        }
    }
    let track = Track::load(&job.path, progress)?;
    if p.b("use_stems") && track.separate_for(&p, device, progress)?.is_none() {
        tracing::warn!("no separation model installed: DSP-only render (see `atmosify models`)");
    }
    opts.atmos = atmos_cfg;
    let outputs = export::export(&track, &p, engine, &opts, progress)?;
    if est > 0.0 {
        spend::add(home, est)?;
    }
    let qa: Vec<String> = track.qa.findings.iter().filter(|f| f.severity != Severity::Info).map(|f| f.title.clone()).collect();
    let mut note = preset;
    if est > 0.0 {
        note.push_str(&format!(" · AWS ≈ {}", spend::usd(est)));
    }
    if !qa.is_empty() {
        note.push_str(&format!(" · source QA: {}", qa.join("; ")));
    }
    Ok(Rendered::Done { outputs, note })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_simple_mode() {
        let lib = PresetLibrary::builtin();
        assert_eq!(character_name(&lib, 1.0), lib.get("max-wow").unwrap().name);
        assert_eq!(character_name(&lib, 0.5), lib.get("balanced").unwrap().name);
        assert_eq!(character_name(&lib, 0.75), "Faithful ↔ Wow 75%");
    }

    #[test]
    fn labels_match_export() {
        let room = RoomProfile::living_room();
        assert_eq!(target_label("atmos", &room).unwrap(), format!("Atmos {}", room.atmos_layout().name));
        let pcm = room.live.layout.to_ascii_lowercase();
        assert_eq!(target_label(&pcm, &room).unwrap(), room.live_layout().name);
    }

    #[test]
    fn queue_lifecycle() {
        let d = std::env::temp_dir().join(format!("atmosify-shop-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let home = Home::at(&d);
        let cfg = ShopConfig::default();
        let e = Entry {
            hash: "h1".into(),
            source_hash: None,
            path: "/x/a.flac".into(),
            tags: crate::tags::Tags { artist: Some("A".into()), title: Some("T".into()), ..Default::default() },
            format: "FLAC".into(),
            duration_s: 200.0,
            origin: "a.flac".into(),
            added: 0,
        };
        let id = enqueue(&home, &cfg, &e).unwrap();
        assert_eq!(enqueue(&home, &cfg, &e).unwrap(), id, "same job while queued");
        let j = claim(&home).unwrap().unwrap();
        assert_eq!((j.id, j.name.as_str()), (id, "A - T"));
        assert!(claim(&home).unwrap().is_none());
        assert_eq!(recover(&home).unwrap(), 1);
        let j = claim(&home).unwrap().unwrap();
        finish(&home, j.id, JobState::Held, vec![], "cap".into()).unwrap();
        assert_eq!(retry(&home, &[], true).unwrap(), 1);
        let q = load(&home).unwrap();
        assert!(q.jobs[0].over_cap && q.jobs[0].state == JobState::Queued);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn studio_song(path: &str, slider: f32) -> StudioSong {
        let lib = PresetLibrary::builtin();
        StudioSong {
            path: path.into(),
            name: path.into(),
            make: Make::Pcm,
            slider,
            studio: Studio {
                targets: vec!["5.1.2-rh".into()],
                flac: true,
                bits: 24,
                out_dir: "/out".into(),
                room: RoomProfile::living_room(),
                preset: "p".into(),
                params: lib.anchors.at(slider),
                engine: EngineKind::Parametric,
                layers: Overrides::default(),
                accents: atmosify_core::accents::builtin(),
                analysis: None,
                device: Device::Auto,
            },
        }
    }

    #[test]
    fn studio_and_store_share_one_fifo() {
        let d = std::env::temp_dir().join(format!("atmosify-shop-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let home = Home::at(&d);
        let bought = Entry {
            hash: "h1".into(),
            source_hash: None,
            path: "/store.flac".into(),
            tags: Default::default(),
            format: "FLAC".into(),
            duration_s: 200.0,
            origin: "store.flac".into(),
            added: 0,
        };
        let names = |home: &Home| load(home).unwrap().jobs.iter().map(|j| j.path.display().to_string()).collect::<Vec<_>>();
        assert_eq!(enqueue_studio(&home, vec![studio_song("/a", 1.0), studio_song("/b", 1.0)]).unwrap().len(), 2);
        enqueue(&home, &ShopConfig::default(), &bought).unwrap();
        // The same settings again are not queued twice (they survive the JSON round trip);
        // other settings are another render.
        assert_eq!(enqueue_studio(&home, vec![studio_song("/a", 1.0), studio_song("/a", 0.37), studio_song("/c", 1.0)]).unwrap().len(), 2);
        assert_eq!(names(&home), ["/a", "/b", "/store.flac", "/a", "/c"]);

        // Oldest first, whoever queued it; a failed one goes to the back when retried.
        let a = claim(&home).unwrap().unwrap();
        assert_eq!(a.studio.as_deref(), Some(&studio_song("/a", 1.0).studio));
        finish(&home, a.id, JobState::Failed, vec![], "x".into()).unwrap();
        retry(&home, &[a.id], false).unwrap();
        assert_eq!(names(&home), ["/b", "/store.flac", "/a", "/c", "/a"]);

        // Cancelling: a waiting job goes away, a running one is asked to stop.
        let b = claim(&home).unwrap().unwrap();
        assert_eq!(b.path, Path::new("/b"));
        cancel(&home, load(&home).unwrap().jobs[2].id).unwrap();
        assert!(!cancel_requested(&home, b.id));
        cancel(&home, b.id).unwrap();
        assert!(cancel_requested(&home, b.id));
        assert_eq!(names(&home), ["/b", "/store.flac", "/c", "/a"]);
        assert_eq!(recover(&home).unwrap(), 0, "a cancelled render doesn't come back");
        let s = claim(&home).unwrap().unwrap();
        assert_eq!(s.path, Path::new("/store.flac"));

        // Done jobs don't keep the settings, and stay when "cancelled".
        let c = claim(&home).unwrap().unwrap();
        finish(&home, c.id, JobState::Done, vec![], String::new()).unwrap();
        cancel(&home, c.id).unwrap();
        assert!(load(&home).unwrap().jobs.iter().any(|j| j.id == c.id && j.studio.is_none()));
        let _ = std::fs::remove_dir_all(&d);
    }
}
