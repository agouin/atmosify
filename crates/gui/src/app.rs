//! Application state and logic. Drawing lives in `views`, `room` and `timeline`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use atmosify_core::project::{ExportSettings, Project};
use atmosify_core::{Analysis, EngineKind, LayerOverride, Layout, ParamSchema, ParamValues, Preset, PresetLibrary, RoomProfile, Value};
use atmosify_engine::atmos::{self, AtmosConfig};
use atmosify_engine::hdmi::{self, HdmiPcm};
use atmosify_engine::playback::{OutputDevice, PlayBuf, Player};
use atmosify_engine::separate::{self, Device, SepPlan};
use atmosify_engine::stems::StemData;
use atmosify_engine::{Progress, SceneEdits, Target, Track, bitstream, handoff, ingest, journal};
use atmosify_shop::Make;
use atmosify_shop::queue::{Job, Studio, StudioSong};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::picker::Picker;
use crate::worker::{Msg, RenderInfo, SongInfo, Worker};

/// What the file dialog offers and a dropped folder is searched for.
pub const AUDIO_EXT: &[&str] = &["flac", "wav", "mp3", "ogg", "opus", "m4a", "aac", "aiff", "aif", "alac", "wv", "ape"];

/// What an open file chooser is for. Saves carry what was there when it opened.
enum Choice {
    Folder,
    Open,
    Add,
    /// For the song at this path.
    ImportAnalysis(PathBuf),
    ExportAnalysis(Arc<Analysis>),
    SaveProject(Box<Project>),
    LoadProject,
    Room,
}

/// A song selected in the Studio.
pub struct Pick {
    pub path: PathBuf,
    /// Tags and length; `None` while they are read, an error if it isn't playable audio.
    pub info: Option<Result<SongInfo, String>>,
    /// Already sent to the queue (a single song stays open afterwards).
    pub queued: bool,
}

impl Pick {
    pub fn song(&self) -> Option<&SongInfo> {
        self.info.as_ref()?.as_ref().ok()
    }

    pub fn failed(&self) -> Option<&str> {
        self.info.as_ref()?.as_ref().err().map(String::as_str)
    }

    pub fn name(&self) -> String {
        match self.song() {
            Some(s) => s.name.clone(),
            None => self.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        }
    }
}

/// The songs among `paths`: files as they are, folders searched (sorted by path, hidden ones
/// skipped).
fn expand_songs(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn is_song(p: &Path) -> bool {
        p.extension().is_some_and(|e| AUDIO_EXT.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
    }
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            // The entry's own type: links to folders aren't followed (they could loop).
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if depth > 0 {
                    walk(&p, depth - 1, out);
                }
            } else if is_song(&p) {
                out.push(p);
            }
        }
    }
    let mut out = vec![];
    for p in paths {
        if p.is_dir() {
            walk(p, 4, &mut out);
        } else if is_song(p) {
            out.push(p.clone());
        }
    }
    out
}

/// Where live playback goes (DESIGN §14.1 output selector).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Output {
    /// The room's live layout over HDMI (5.1.2-RH on the V6A).
    Hdmi,
    /// 5.1.2-FH as CA 0x2F (TFL/TFR): for AVRs that accept PCM heights. The V6A does not.
    HdmiFh,
    /// Stereo downmix of the immersive render on the system default device.
    Stereo,
    /// Binaural (virtual 7.1.4) on the system default device.
    Headphones,
}

impl Output {
    pub const ALL: [Output; 4] = [Output::Hdmi, Output::HdmiFh, Output::Stereo, Output::Headphones];

    pub fn label(self, room: &RoomProfile) -> String {
        match self {
            Output::Hdmi => format!("HDMI {}", room.live_layout().name),
            Output::HdmiFh => "HDMI 5.1.2-FH (CA 0x2F; not on the V6A)".into(),
            Output::Stereo => "Stereo (system default)".into(),
            Output::Headphones => "Headphones (binaural)".into(),
        }
    }

    pub fn target(self, room: &RoomProfile) -> Target {
        match self {
            Output::Hdmi => Target::Speakers(room.live_layout()),
            Output::HdmiFh => Target::Speakers(room.resolve(&Layout::builtin("5.1.2-fh").unwrap())),
            Output::Stereo => Target::Speakers(Layout::builtin("2.0").unwrap()),
            Output::Headphones => Target::Binaural,
        }
    }

    pub fn is_hdmi(self) -> bool {
        matches!(self, Output::Hdmi | Output::HdmiFh)
    }
}

/// The app's tabs: Studio (Simple / Advanced), the Store, the Library (the player).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tab {
    /// Was "Atmosify" (settings saved before the rename still load).
    #[default]
    #[serde(alias = "Atmosify")]
    Studio,
    Store,
    Library,
}

/// Simple mode (the default: one slider, DESIGN §14.2) or Advanced (every knob, §14.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Simple,
    Advanced,
}

/// What Simple mode makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SimpleOutput {
    /// Real Dolby Atmos via AWS MediaConvert (the room's Atmos feed → DD+JOC .mp4).
    #[default]
    Atmos,
    /// The room's live layout as lossless FLAC (5.1.2-RH: 8-ch PCM over HDMI).
    Pcm,
    Both,
}

impl SimpleOutput {
    pub const ALL: [SimpleOutput; 3] = [SimpleOutput::Atmos, SimpleOutput::Pcm, SimpleOutput::Both];

    pub fn targets(self, room: &RoomProfile) -> Vec<String> {
        let pcm = room.live.layout.to_ascii_lowercase();
        match self {
            SimpleOutput::Atmos => vec!["atmos".into()],
            SimpleOutput::Pcm => vec![pcm],
            SimpleOutput::Both => vec!["atmos".into(), pcm],
        }
    }

    pub fn label(self, room: &RoomProfile) -> String {
        match self {
            SimpleOutput::Atmos => "Dolby Atmos (AWS)".into(),
            SimpleOutput::Pcm => format!("{} lossless", room.live_layout().name),
            SimpleOutput::Both => "Both".into(),
        }
    }

    pub fn uses_atmos(self) -> bool {
        self != SimpleOutput::Pcm
    }

    pub fn make(self) -> Make {
        match self {
            SimpleOutput::Atmos => Make::Atmos,
            SimpleOutput::Pcm => Make::Pcm,
            SimpleOutput::Both => Make::Both,
        }
    }
}

/// The user's music folder: `~/Music` (XDG), else `~/Music` anyway. Songs are picked from here.
pub fn default_music_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|u| u.audio_dir().map(Path::to_path_buf).unwrap_or_else(|| u.home_dir().join("Music")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The default Atmosify folder (renders; the Player's folder too): `~/Music/atmosify`.
pub fn default_folder() -> PathBuf {
    default_music_dir().join("atmosify")
}

/// Settings persisted between sessions.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    pub tab: Tab,
    /// The Atmosify folder: renders go here (both modes) and the Library plays from here.
    /// `None`: `~/Music/atmosify`.
    pub folder: Option<PathBuf>,
    pub simple_output: SimpleOutput,
    /// Faithful ↔ Wow slider position (Simple mode), 0…1.
    pub slider: f32,
    /// The user ticked "don't ask again" on the AWS cost confirmation.
    pub atmos_skip_confirm: bool,
    pub output: Output,
    pub hdmi_device: String,
    pub room_path: Option<PathBuf>,
    pub export_targets: BTreeSet<String>,
    pub export_flac: bool,
    pub export_bits: u8,
    pub export_dir: Option<PathBuf>,
    pub last_dir: Option<PathBuf>,
    pub room_side_view: bool,
    /// Where stem separation runs.
    pub sep_device: Device,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: Mode::Simple,
            tab: Tab::Studio,
            folder: None,
            simple_output: SimpleOutput::Atmos,
            // Max Wow: the in-room favourite so far (first real-Atmos listen, 2026-12-13).
            slider: 1.0,
            atmos_skip_confirm: false,
            output: Output::Hdmi,
            hdmi_device: "auto".into(),
            room_path: None,
            export_targets: ["5.1.2-rh", "stereo"].iter().map(|s| s.to_string()).collect(),
            export_flac: true,
            export_bits: 24,
            export_dir: None,
            last_dir: None,
            room_side_view: false,
            sep_device: Device::Auto,
        }
    }
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

#[derive(Default)]
pub struct Dialogs {
    pub snapshot: bool,
    pub snapshot_slider: f32,
    pub snapshot_note: String,
    pub save_preset: bool,
    pub preset_name: String,
    pub settings: bool,
    pub about_qa: bool,
    pub models: bool,
    /// Confirm the AWS MediaConvert cost before a real-Atmos export.
    pub atmos_confirm: bool,
}

/// An Atmos (or other Dolby) file being bitstreamed to the AVR.
pub struct BitstreamRun {
    pub path: PathBuf,
    pub stop: Arc<AtomicBool>,
    /// Stopped because the Player asked for the HDMI output.
    pub evicted: Arc<AtomicBool>,
    pub pos_ms: Arc<AtomicU64>,
    pub duration_s: f64,
    pub info: String,
}

impl BitstreamRun {
    pub fn position_s(&self) -> f64 {
        self.pos_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }
}

/// Neural stems for the loaded song (Phase 2).
#[derive(Clone)]
pub enum SepStatus {
    /// Use stems is off, or nothing loaded.
    Off,
    /// No separation model is installed.
    NoModel,
    Running(SepPlan, Arc<Progress>),
    Ready(Arc<StemData>),
    Failed(String),
}

pub struct App {
    pub lib: PresetLibrary,
    pub room: RoomProfile,
    pub settings: Settings,

    pub preset_id: String,
    /// The active preset's full values (for "modified" dots and Reset).
    pub preset_values: ParamValues,
    pub engine: EngineKind,
    pub params: ParamValues,
    /// Preview of the future one-slider mode (§9.6): set when the user drags it.
    pub character: f32,

    pub worker: Worker,
    picker: Picker<Choice>,
    /// The songs Atmosify / Render queues, all with the current settings.
    pub picks: Vec<Pick>,
    /// The song open (or opening) for the preview: one of `picks`.
    pub open_path: Option<PathBuf>,
    /// Songs to queue; the window hands them to the shared queue.
    pub outbox: Vec<StudioSong>,
    pub track: Option<Arc<Track>>,
    pub load_gen: u64,
    pub load_progress: Option<Arc<Progress>>,
    pub render_gen: u64,
    pub render_progress: Option<Arc<Progress>>,
    pub dirty_at: Option<Instant>,
    pub render: Option<Arc<RenderInfo>>,
    pub render_error: Option<String>,
    pub bufs: Option<(Arc<PlayBuf>, Arc<PlayBuf>)>,
    /// The open song's files from its last queued render.
    pub exported: Vec<PathBuf>,
    /// A render for the Library tab to play (the GUI switches to it).
    pub play_in_library: Option<PathBuf>,
    /// Real-Atmos (AWS MediaConvert) settings from `atmosify atmos setup`; `None` until then.
    pub atmos: Option<AtmosConfig>,
    pub bitstream: Option<BitstreamRun>,

    pub player: Option<Player>,
    pub player_error: Option<String>,
    pub hdmi: Vec<HdmiPcm>,
    pub receiver: Option<HdmiPcm>,

    pub b_active: bool,
    pub solo: u32,
    pub mute: u32,
    pub hovered_speaker: Option<usize>,
    pub meters: Vec<f32>,
    pub loop_on: bool,
    pub loop_region: Option<(f64, f64)>,
    /// Playhead (seconds) when no player is open.
    pub cursor_s: f64,
    pub project_path: Option<PathBuf>,
    pub toasts: Vec<Toast>,
    pub dialogs: Dialogs,
    /// Output changed while playing: resume once the new render arrives.
    pub resume_after_render: bool,
    /// Play was pressed while another app held the HDMI output: retry until this deadline.
    pub play_retry: Option<Instant>,
    /// Knob edits not yet journaled: one entry per knob once the edit settles, not per frame.
    pending_journal: std::collections::BTreeMap<String, Value>,
    /// Per-layer overrides and accent rules (saved with the project).
    pub edits: SceneEdits,
    pub sep_gen: u64,
    pub sep: SepStatus,
    /// The layer group open in the per-layer panel.
    pub layer_sel: Option<String>,
    /// The section selected on the timeline (index into the current analysis).
    pub section_sel: Option<usize>,
}

const SETTINGS_KEY: &str = "atmosify-settings";

/// Result of opening the live player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opened {
    Ready,
    /// The device is held by another program (maybe the Player: a handoff was requested).
    Busy,
    Failed,
}

/// The anchor preset at slider position `t`, if `t` is on one.
fn anchor_id(t: f32) -> Option<&'static str> {
    [(0.0, "max-faithful"), (0.5, "balanced"), (1.0, "max-wow")].into_iter().find(|(a, _)| (t - a).abs() < 1e-4).map(|(_, id)| id)
}

/// Knob values equal within float noise (sliders round-trip through f64 and step rounding).
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => (x - y).abs() <= 1e-5 * y.abs().max(1.0),
        _ => a == b,
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> App {
        crate::theme::apply(&cc.egui_ctx);
        let mut settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, SETTINGS_KEY)).unwrap_or_default();
        // One folder for both modes now: an older Advanced export folder becomes the Atmosify
        // folder; a project's own folder only lasts while it's open.
        let legacy = settings.export_dir.take();
        if settings.folder.is_none() {
            settings.folder = legacy;
        }
        let mut lib = PresetLibrary::builtin();
        let mut toasts = vec![];
        if let Some(d) = ingest::config_dir() {
            for w in lib.load_user_dir(&d.join("presets")) {
                toasts.push(Toast { text: w, error: true, at: Instant::now() });
            }
        }
        let room = settings
            .room_path
            .as_ref()
            .and_then(|p| RoomProfile::load(p).ok())
            .unwrap_or_else(RoomProfile::living_room);
        let balanced = lib.balanced().clone();
        let hdmi = hdmi::list();
        let receiver = hdmi::find_receiver(room.live.monitor_name.as_deref());
        let mut app = App {
            preset_values: balanced.resolve(),
            params: balanced.resolve(),
            preset_id: balanced.id.clone(),
            engine: balanced.engine,
            character: 0.5,
            lib,
            room,
            settings,
            worker: Worker::new(cc.egui_ctx.clone()),
            picker: Picker::default(),
            picks: vec![],
            open_path: None,
            outbox: vec![],
            track: None,
            load_gen: 0,
            load_progress: None,
            render_gen: 0,
            render_progress: None,
            dirty_at: None,
            render: None,
            render_error: None,
            bufs: None,
            exported: vec![],
            play_in_library: None,
            atmos: AtmosConfig::load().unwrap_or_else(|e| {
                toasts.push(Toast { text: format!("Atmos config: {e:#}"), error: true, at: Instant::now() });
                None
            }),
            bitstream: None,
            player: None,
            player_error: None,
            hdmi,
            receiver,
            b_active: true,
            solo: 0,
            mute: 0,
            hovered_speaker: None,
            meters: vec![],
            loop_on: false,
            loop_region: None,
            cursor_s: 0.0,
            project_path: None,
            toasts,
            dialogs: Dialogs { snapshot_slider: 0.5, ..Default::default() },
            resume_after_render: false,
            play_retry: None,
            pending_journal: Default::default(),
            edits: SceneEdits::default(),
            sep_gen: 0,
            sep: SepStatus::Off,
            layer_sel: None,
            section_sel: None,
        };
        if app.settings.mode == Mode::Simple {
            app.set_character_force(app.settings.slider);
        }
        let songs: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        if !songs.is_empty() {
            app.open_many(songs);
        }
        app
    }

    // ── Mode, Atmosify folder, Player ───────────────────────────────────────────

    /// Where renders go (and the Player looks).
    pub fn folder(&self) -> PathBuf {
        self.settings.folder.clone().unwrap_or_else(default_folder)
    }

    pub fn pick_folder(&mut self) {
        let cur = self.folder();
        let start = if cur.is_dir() { cur } else { cur.parent().map(Path::to_path_buf).unwrap_or_else(default_music_dir) };
        self.choose(Choice::Folder, move || rfd::FileDialog::new().set_directory(start).pick_folder().map(|d| vec![d]));
    }

    /// Open a file chooser; `chosen` gets the answer in a later frame.
    fn choose(&mut self, what: Choice, run: impl FnOnce() -> Option<Vec<PathBuf>> + Send + 'static) {
        if !self.picker.show(&self.worker.ctx, what, run) {
            self.toast("A file chooser is already open");
        }
    }

    /// A chooser was answered. The app stayed usable meanwhile, so the song may have changed.
    fn chosen(&mut self, what: Choice, paths: Vec<PathBuf>) {
        let first = paths[0].clone();
        match what {
            Choice::Folder => {
                self.settings.folder = Some(first);
                self.settings.export_dir = None;
            }
            Choice::Open => self.open_many(paths),
            Choice::Add => self.add_songs(paths),
            Choice::ImportAnalysis(song) => {
                if self.open_path.as_ref() == Some(&song) {
                    self.import_analysis(&first);
                } else {
                    self.error("Import: that song isn't open any more");
                }
            }
            Choice::ExportAnalysis(a) => match serde_json::to_string_pretty(&*a).map_err(std::io::Error::other).and_then(|t| std::fs::write(&first, t)) {
                Ok(()) => self.toast(format!("Saved {}", first.display())),
                Err(e) => self.error(format!("Export analysis: {e}")),
            },
            Choice::SaveProject(proj) => match proj.save(&first) {
                Ok(()) => {
                    self.toast(format!("Saved {}", first.display()));
                    if self.open_path.as_ref() == Some(&proj.input) {
                        self.project_path = Some(first);
                    }
                }
                Err(e) => self.error(format!("Saving project: {e}")),
            },
            Choice::LoadProject => self.load_project(first),
            Choice::Room => self.load_room(first),
        }
    }

    pub fn set_mode(&mut self, m: Mode) {
        self.settings.mode = m;
    }

    /// Switch to the Library tab, playing `play` (a render) if given.
    pub fn open_library(&mut self, play: Option<PathBuf>) {
        self.settings.tab = Tab::Library;
        self.play_in_library = play;
    }

    /// Show the render folder in the file manager.
    pub fn show_folder(&mut self, dir: &Path) {
        if let Err(e) = std::process::Command::new("xdg-open").arg(dir).spawn() {
            self.error(format!("xdg-open: {e}"));
        }
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast { text: text.into(), error: false, at: Instant::now() });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast { text: text.into(), error: true, at: Instant::now() });
    }

    // ── Track ───────────────────────────────────────────────────────────────────

    fn song_dialog(&mut self, what: Choice) {
        let dir = self.settings.last_dir.clone().filter(|p| p.is_dir()).unwrap_or_else(default_music_dir);
        self.choose(what, move || rfd::FileDialog::new().add_filter("Audio", AUDIO_EXT).set_directory(dir).pick_files());
    }

    /// Choose one song, or several to atmosify alike.
    pub fn open_dialog(&mut self) {
        self.song_dialog(Choice::Open);
    }

    /// Choose more songs for the current selection.
    pub fn add_dialog(&mut self) {
        self.song_dialog(Choice::Add);
    }

    /// Open a song (or project), replacing the selection.
    pub fn open(&mut self, path: PathBuf) {
        if path.extension().is_some_and(|e| e == "toml") && path.to_string_lossy().ends_with(".atmosify.toml") {
            return self.load_project(path);
        }
        // A plain song starts without per-layer or structure edits (projects restore theirs).
        self.edits.overrides = Default::default();
        self.edits.analysis = None;
        self.layer_sel = None;
        self.picks.clear();
        self.select(vec![path.clone()]);
        self.open_audio(path);
    }

    /// Select these songs (folders: the songs in them), replacing the selection; the first one
    /// opens for the preview.
    pub fn open_many(&mut self, paths: Vec<PathBuf>) {
        if let [p] = paths.as_slice()
            && !p.is_dir()
        {
            return self.open(p.clone());
        }
        let songs = expand_songs(&paths);
        let Some(first) = songs.first().cloned() else { return self.error("No songs in there") };
        self.open(first);
        self.select(songs);
    }

    /// Add songs to the selection. One that was already queued on its own makes way.
    pub fn add_songs(&mut self, paths: Vec<PathBuf>) {
        self.picks.retain(|p| !p.queued);
        if self.picks.is_empty() {
            return self.open_many(paths);
        }
        let songs = expand_songs(&paths);
        self.select(songs);
    }

    /// Add to the selection (once each) and read their tags and lengths in the background.
    fn select(&mut self, songs: Vec<PathBuf>) {
        let mut new = vec![];
        for path in songs {
            if !self.picks.iter().any(|p| p.path == path) {
                self.picks.push(Pick { path: path.clone(), info: None, queued: false });
                new.push(path);
            }
        }
        self.worker.probe(new);
    }

    /// Preview another song of the selection. The knobs and per-layer edits stay (they apply to
    /// the whole selection); a structure edited on the timeline belongs to its song.
    pub fn preview_pick(&mut self, path: PathBuf) {
        if self.open_path.as_ref() != Some(&path) {
            self.edits.analysis = None;
            self.open_audio(path);
        }
    }

    pub fn remove_pick(&mut self, path: &Path) {
        self.picks.retain(|p| p.path != path);
        if self.open_path.as_deref() == Some(path) {
            match self.picks.iter().find(|p| p.failed().is_none()).map(|p| p.path.clone()) {
                Some(next) => self.preview_pick(next),
                None => self.close_song(),
            }
        }
    }

    /// Drop the selection and close the open song.
    pub fn clear_picks(&mut self) {
        self.picks.clear();
        self.close_song();
    }

    fn close_song(&mut self) {
        if let Some(p) = self.load_progress.take() {
            p.cancel();
        }
        if let Some(p) = self.render_progress.take() {
            p.cancel();
        }
        self.stop_playback();
        // Results still on their way belong to the song that was closed.
        self.load_gen += 1;
        self.render_gen += 1;
        self.sep_gen += 1;
        self.open_path = None;
        self.track = None;
        self.render = None;
        self.bufs = None;
        self.exported.clear();
        self.cursor_s = 0.0;
        self.loop_region = None;
        self.section_sel = None;
        self.edits.analysis = None;
        self.cancel_separation();
        self.sep = SepStatus::Off;
    }

    fn open_audio(&mut self, path: PathBuf) {
        let analysis = self.edits.analysis.take();
        self.close_song();
        self.edits.analysis = analysis;
        self.settings.last_dir = path.parent().map(|p| p.to_path_buf());
        let progress = Progress::new();
        self.load_progress = Some(progress.clone());
        self.open_path = Some(path.clone());
        self.worker.load(self.load_gen, path, progress);
    }

    // ── Stems ───────────────────────────────────────────────────────────────────

    fn cancel_separation(&mut self) {
        if let SepStatus::Running(_, p) = &self.sep {
            p.cancel();
        }
    }

    /// Start (or reuse) the separation the current knobs ask for. The DSP-only render plays
    /// meanwhile; the stems take over when they arrive.
    pub fn ensure_stems(&mut self) {
        let Some(track) = self.track.clone() else { return };
        if !self.params.b("use_stems") {
            return;
        }
        let Some(plan) = separate::plan_for(&self.params.choice("separation_quality")) else {
            self.sep = SepStatus::NoModel;
            return;
        };
        match &self.sep {
            SepStatus::Running(p, _) if *p == plan => return,
            // A failure waits for Retry (or a quality change) instead of retrying on every edit.
            SepStatus::Failed(_) => return,
            _ => {}
        }
        if let Some(d) = track.stem_data().filter(|d| d.plan == plan) {
            self.sep = SepStatus::Ready(d);
            return;
        }
        self.cancel_separation();
        self.sep_gen += 1;
        let progress = Progress::new();
        self.sep = SepStatus::Running(plan.clone(), progress.clone());
        self.worker.separate(self.sep_gen, track, plan, self.settings.sep_device, progress);
    }

    pub fn retry_stems(&mut self) {
        self.sep = SepStatus::Off;
        self.ensure_stems();
    }

    /// Stems are present and in use for the current knobs.
    pub fn stems_live(&self) -> bool {
        self.params.b("use_stems") && self.track.as_ref().is_some_and(|t| t.stem_data().is_some())
    }

    // ── Per-layer edits ─────────────────────────────────────────────────────────

    pub fn layer(&self, group: &str) -> LayerOverride {
        self.edits.overrides.get(group).cloned().unwrap_or_default()
    }

    pub fn set_layer(&mut self, group: &str, o: LayerOverride) {
        if self.layer(group) == o {
            return;
        }
        *self.edits.overrides.entry(group) = o;
        self.edits.overrides.prune();
        self.pending_journal.insert(format!("layer.{group}"), Value::Choice(serde_json::to_string(&self.layer(group)).unwrap_or_default()));
        self.mark_dirty();
    }

    pub fn set_accent(&mut self, i: usize, enabled: bool, amount: f32) {
        let Some(a) = self.edits.accents.get_mut(i) else { return };
        if a.enabled == enabled && (a.amount - amount).abs() < 1e-5 {
            return;
        }
        a.enabled = enabled;
        a.amount = amount;
        self.mark_dirty();
    }

    // ── Structure (Phase 3) ─────────────────────────────────────────────────────

    /// The structure in use: edited/imported, else the track's own analysis.
    pub fn analysis(&self) -> Option<Arc<Analysis>> {
        let t = self.track.as_ref()?;
        Some(self.edits.analysis_for(t))
    }

    /// Change the structure (timeline editor): a copy is edited, marked edited and re-tiled.
    pub fn edit_analysis(&mut self, f: impl FnOnce(&mut Analysis)) {
        let Some(cur) = self.analysis() else { return };
        let mut a = (*cur).clone();
        f(&mut a);
        if a == *cur {
            return;
        }
        a.edited = true;
        a.normalize();
        if let Some(i) = self.section_sel
            && i >= a.sections.len()
        {
            self.section_sel = a.sections.len().checked_sub(1);
        }
        self.pending_journal.insert("sections".into(), Value::Choice(a.label_summary()));
        self.edits.analysis = Some(Arc::new(a));
        self.mark_dirty();
    }

    /// Back to Atmosify's own analysis (drops edits and imports).
    pub fn reset_analysis(&mut self) {
        if self.edits.analysis.take().is_some() {
            self.section_sel = None;
            self.mark_dirty();
        }
    }

    pub fn import_analysis_dialog(&mut self) {
        let Some(track) = &self.track else { return };
        let song = track.path.clone();
        self.choose(Choice::ImportAnalysis(song), || {
            rfd::FileDialog::new().add_filter("Analysis (JSON, Audacity labels)", &["json", "txt", "lab"]).pick_file().map(|p| vec![p])
        });
    }

    fn import_analysis(&mut self, path: &Path) {
        let Some(track) = self.track.clone() else { return };
        match atmosify_engine::analysis::import::import(path, track.audio.duration_s()) {
            Ok(imp) => {
                let fmt = imp.format;
                let a = imp.apply(&track.analysis());
                let n = a.sections.len();
                self.edits.analysis = Some(Arc::new(a));
                self.section_sel = None;
                self.mark_dirty();
                self.toast(format!("Imported {n} sections ({fmt}) from {}", path.file_name().unwrap_or_default().to_string_lossy()));
            }
            Err(e) => self.error(format!("Import: {e:#}")),
        }
    }

    pub fn export_analysis_dialog(&mut self) {
        let (Some(track), Some(a)) = (self.track.clone(), self.analysis()) else { return };
        let stem = track.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let dir = track.path.parent().unwrap_or(Path::new(".")).to_path_buf();
        self.choose(Choice::ExportAnalysis(a), move || {
            rfd::FileDialog::new().set_directory(dir).set_file_name(format!("{stem}.analysis.json")).save_file().map(|p| vec![p])
        });
    }

    // ── Presets & knobs ─────────────────────────────────────────────────────────

    pub fn select_preset(&mut self, id: &str) {
        let Some(p) = self.lib.get(id).cloned() else { return };
        self.apply_preset(&p);
    }

    fn apply_preset(&mut self, p: &Preset) {
        self.preset_id = p.id.clone();
        self.engine = p.engine;
        self.preset_values = p.resolve();
        self.params = self.preset_values.clone();
        if let Some(c) = p.character {
            self.character = c;
        }
        if let Some(t) = &self.track {
            journal::preset(&t.hash, &p.id);
        }
        self.mark_dirty();
        self.ensure_stems();
    }

    pub fn preset_name(&self) -> String {
        self.lib.get(&self.preset_id).map(|p| p.name.clone()).unwrap_or_else(|| self.preset_id.clone())
    }

    pub fn set_character(&mut self, t: f32) {
        if (t - self.character).abs() < 1e-4 {
            return;
        }
        self.set_character_force(t);
    }

    /// Every knob from the Faithful ↔ Wow slider (the anchors, §9.6). At an anchor the preset
    /// becomes that anchor, so Advanced mode shows it unmodified.
    pub fn set_character_force(&mut self, t: f32) {
        let t = t.clamp(0.0, 1.0);
        self.character = t;
        self.settings.slider = t;
        self.engine = EngineKind::Parametric;
        self.params = self.lib.anchors.at(t);
        if let Some(p) = anchor_id(t).and_then(|id| self.lib.get(id)).cloned() {
            self.preset_id = p.id.clone();
            self.preset_values = p.resolve();
        }
        self.mark_dirty();
        self.ensure_stems();
    }

    /// The knobs (or per-layer / structure / accent edits) differ from what the slider sets:
    /// something was changed in Advanced mode.
    pub fn is_custom(&self) -> bool {
        let at = self.lib.anchors.at(self.character);
        let knobs = ParamSchema::get().params.iter().any(|d| match (self.params.get(d.id), at.get(d.id)) {
            (Some(a), Some(b)) => !same(a, b),
            (a, b) => a != b,
        });
        knobs
            || self.engine != EngineKind::Parametric
            || !self.edits.overrides.0.is_empty()
            || self.edits.analysis.as_ref().is_some_and(|a| a.edited)
            || self.edits.accents != atmosify_core::accents::builtin()
    }

    /// Back to exactly what the slider sets (drops Advanced edits).
    pub fn reset_to_slider(&mut self) {
        self.edits.overrides = Default::default();
        self.edits.analysis = None;
        self.edits.accents = atmosify_core::accents::builtin();
        self.layer_sel = None;
        self.section_sel = None;
        self.set_character_force(self.character);
    }

    /// The name a render made at slider position `t` carries (sidecar `preset`).
    pub fn character_name(&self) -> String {
        match anchor_id(self.character).and_then(|id| self.lib.get(id)) {
            Some(p) => p.name.clone(),
            None => format!("Faithful ↔ Wow {:.0}%", self.character * 100.0),
        }
    }

    pub fn set_param(&mut self, id: &str, v: Value) {
        if self.params.get(id).is_some_and(|cur| same(cur, &v)) {
            return;
        }
        self.pending_journal.insert(id.to_string(), v.clone());
        self.params.set(id, v);
        self.mark_dirty();
        if id == "use_stems" || id == "separation_quality" {
            if matches!(self.sep, SepStatus::Failed(_)) {
                self.sep = SepStatus::Off;
            }
            self.ensure_stems();
        }
    }

    pub fn is_modified(&self, id: &str) -> bool {
        match (self.params.get(id), self.preset_values.get(id)) {
            (Some(a), Some(b)) => !same(a, b),
            (a, b) => a != b,
        }
    }

    pub fn modified(&self) -> Vec<&'static str> {
        ParamSchema::get().params.iter().filter(|d| self.is_modified(d.id)).map(|d| d.id).collect()
    }

    pub fn reset_params(&mut self) {
        self.params = self.preset_values.clone();
        self.mark_dirty();
        self.ensure_stems();
    }

    pub fn save_preset(&mut self, name: &str) {
        let id: String = name.trim().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
        if id.is_empty() {
            return;
        }
        let p = Preset {
            id: id.clone(),
            name: name.trim().to_string(),
            description: format!("Saved from {}", self.preset_name()),
            engine: self.engine,
            character: None,
            values: self.params.diff(&ParamSchema::get().defaults()),
            builtin: false,
        };
        let Some(dir) = ingest::config_dir().map(|d| d.join("presets")) else { return };
        let res = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(format!("{id}.toml")), PresetLibrary::to_toml(&p)));
        match res {
            Ok(()) => {
                self.lib.presets.retain(|q| q.id != id || q.builtin);
                self.lib.presets.push(p.clone());
                self.preset_id = p.id.clone();
                self.preset_values = p.resolve();
                self.toast(format!("Saved preset “{}”", p.name));
            }
            Err(e) => self.error(format!("Saving preset: {e}")),
        }
    }

    pub fn snapshot(&mut self) {
        let Some(t) = self.track.clone() else { return };
        let name = t.display_name();
        let preset = self.preset_name();
        let snap = journal::Snapshot {
            ts: journal::timestamp(),
            track_hash: &t.hash,
            track: &name,
            genre: None,
            preset: &preset,
            slider: self.dialogs.snapshot_slider,
            note: &self.dialogs.snapshot_note,
            params: &self.params,
            layers: &self.edits.overrides,
            stems: self.stems_live(),
        };
        match journal::snapshot(&snap) {
            Ok(p) => self.toast(format!("📌 Snapshot saved ({})", p.file_name().unwrap_or_default().to_string_lossy())),
            Err(e) => self.error(format!("Snapshot: {e}")),
        }
        self.dialogs.snapshot_note.clear();
    }

    // ── Rendering ───────────────────────────────────────────────────────────────

    pub fn mark_dirty(&mut self) {
        self.dirty_at = Some(Instant::now());
    }

    fn flush_journal(&mut self) {
        let pending = std::mem::take(&mut self.pending_journal);
        if let Some(t) = &self.track {
            for (id, v) in pending {
                journal::knob(&t.hash, &self.preset_id, &id, &v, self.preset_values.get(&id));
            }
        }
    }

    fn start_render(&mut self) {
        self.flush_journal();
        let Some(track) = self.track.clone() else { return };
        if let Some(p) = &self.render_progress {
            p.cancel();
        }
        self.render_gen += 1;
        let progress = Progress::new();
        self.render_progress = Some(progress.clone());
        let target = self.settings.output.target(&self.room);
        self.worker.render(self.render_gen, track, self.params.clone(), self.engine, target, self.room.clone(), self.edits.clone(), progress);
    }

    // ── Playback ────────────────────────────────────────────────────────────────

    pub fn rate(&self) -> u32 {
        self.track.as_ref().map_or(atmosify_core::PROJECT_RATE, |t| t.rate())
    }

    pub fn duration_s(&self) -> f64 {
        self.track.as_ref().map_or(0.0, |t| t.audio.duration_s())
    }

    pub fn position_s(&self) -> f64 {
        match &self.player {
            Some(p) => p.position() as f64 / self.rate() as f64,
            None => self.cursor_s,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.is_playing())
    }

    pub fn stop_playback(&mut self) {
        if let Some(p) = &self.player {
            self.cursor_s = p.position() as f64 / self.rate() as f64;
        }
        self.player = None;
        self.play_retry = None;
    }

    /// Send an AC-3 / E-AC-3 (Atmos) / TrueHD file to the AVR untouched (IEC 61937). Closes the
    /// live player first: both need the same HDMI PCM.
    pub fn bitstream(&mut self, path: PathBuf) {
        if self.bitstream.is_some() {
            return;
        }
        self.stop_playback();
        match bitstream::prepare(&path, &self.settings.hdmi_device, self.room.live.monitor_name.as_deref()) {
            Ok(info) => {
                let run = BitstreamRun {
                    path: path.clone(),
                    stop: Arc::default(),
                    evicted: Arc::default(),
                    pos_ms: Arc::default(),
                    duration_s: info.duration_s,
                    info: info.describe(),
                };
                self.worker.bitstream(info, path, run.stop.clone(), run.evicted.clone(), run.pos_ms.clone());
                self.bitstream = Some(run);
            }
            Err(e) => self.error(format!("Bitstream: {e:#}")),
        }
    }

    pub fn stop_bitstream(&mut self) {
        if let Some(b) = &self.bitstream {
            b.stop.store(true, Ordering::Relaxed);
        }
    }

    fn device(&mut self) -> Result<OutputDevice, String> {
        let out = self.settings.output;
        if !out.is_hdmi() {
            return Ok(OutputDevice::Shared { pcm: "default".into() });
        }
        let layout = match out.target(&self.room) {
            Target::Speakers(l) => l,
            Target::Binaural => unreachable!(),
        };
        let chmap = layout.alsa_chmap().ok_or("this layout can't be sent as HDMI PCM")?;
        let (pcm, found) = hdmi::resolve_device(&self.settings.hdmi_device, self.room.live.monitor_name.as_deref())
            .ok_or("No HDMI receiver found (no HDMI PCM with a valid ELD advertising 8-ch LPCM). Is the AVR on, and HDMI-A-1 enabled as a display?")?;
        if let Some(f) = found {
            if f.eld.is_none() {
                return Err(format!("{} has no valid ELD: keep the TV/AVR output enabled (NVIDIA HDMI audio needs a video mode)", f.hw()));
            }
            self.receiver = Some(f);
        }
        Ok(OutputDevice::Hw { pcm, chmap })
    }

    /// Make sure the player is open for the current output and holds the current buffers.
    fn ensure_player(&mut self) -> Opened {
        let Some((a, b)) = self.bufs.clone() else { return Opened::Failed };
        if let Some(p) = &self.player {
            if p.channels == b.channels {
                return Opened::Ready;
            }
            self.stop_playback();
        }
        let hdmi = self.settings.output.is_hdmi();
        let opened = match self.device() {
            Ok(d) => Player::open(d, b.channels, b.rate).map_err(|e| (atmosify_engine::playback::is_busy(&e), format!("{e:#}"))),
            Err(e) => Err((false, e)),
        };
        match opened {
            Ok(p) => {
                p.set_buffers(Some(a), Some(b));
                p.set_b_active(self.b_active);
                p.set_solo_mask(self.solo);
                p.set_mute_mask(self.mute);
                p.seek((self.cursor_s * self.rate() as f64) as u64);
                self.apply_loop_to(&p);
                // The exclusive HDMI output goes to the Player when it asks for it.
                if hdmi {
                    p.release_on_request();
                }
                self.player_error = None;
                self.player = Some(p);
                Opened::Ready
            }
            // Maybe the Player holds it: ask it to let go, and retry from `poll`.
            Err((true, e)) => {
                self.player_error = Some(e);
                Opened::Busy
            }
            Err((false, e)) => {
                self.player_error = Some(e.clone());
                self.error(e);
                Opened::Failed
            }
        }
    }

    fn start_playing(&mut self) {
        if let Some(p) = &self.player {
            if p.position() >= p.duration_frames() {
                p.seek(0);
            }
            p.play();
        }
    }

    pub fn toggle_play(&mut self) {
        if self.bitstream.is_some() {
            return self.error("Stop the Atmos bitstream first (■ in the Export panel)");
        }
        if self.is_playing() {
            if let Some(p) = &self.player {
                p.pause();
            }
            return;
        }
        if self.play_retry.is_some() {
            // A second press while waiting for the device cancels the wait.
            self.play_retry = None;
            return;
        }
        match self.ensure_player() {
            Opened::Ready => self.start_playing(),
            Opened::Busy => {
                handoff::request();
                self.play_retry = Some(Instant::now() + handoff::WAIT);
            }
            Opened::Failed => {}
        }
    }

    pub fn seek(&mut self, s: f64) {
        let s = s.clamp(0.0, self.duration_s());
        self.cursor_s = s;
        if let Some(p) = &self.player {
            p.seek((s * self.rate() as f64) as u64);
        }
    }

    pub fn set_b(&mut self, b: bool) {
        self.b_active = b;
        if let Some(p) = &self.player {
            p.set_b_active(b);
        }
    }

    pub fn toggle_solo(&mut self, ch: usize) {
        self.solo ^= 1 << ch;
        if let Some(p) = &self.player {
            p.set_solo_mask(self.solo);
        }
    }

    pub fn toggle_mute(&mut self, ch: usize) {
        self.mute ^= 1 << ch;
        if let Some(p) = &self.player {
            p.set_mute_mask(self.mute);
        }
    }

    pub fn set_output(&mut self, o: Output) {
        if self.settings.output == o {
            return;
        }
        self.settings.output = o;
        let playing = self.is_playing();
        self.stop_playback();
        self.solo = 0;
        self.mute = 0;
        self.bufs = None;
        self.mark_dirty();
        if playing {
            self.resume_after_render = true;
        }
    }

    fn apply_loop_to(&self, p: &Player) {
        let r = self.rate() as f64;
        p.set_loop(if self.loop_on { self.loop_region.map(|(a, b)| ((a * r) as u64, (b * r) as u64)) } else { None });
    }

    pub fn set_loop(&mut self, on: bool, region: Option<(f64, f64)>) {
        self.loop_on = on;
        if region.is_some() {
            self.loop_region = region;
        }
        if self.loop_on && self.loop_region.is_none() {
            let t = self.position_s();
            self.loop_region = Some(((t - 4.0).max(0.0), (t + 4.0).min(self.duration_s())));
        }
        if let Some(p) = &self.player {
            self.apply_loop_to(p);
        }
    }

    // ── Export ──────────────────────────────────────────────────────────────────

    /// What Render / Atmosify makes: the Export panel's ticks, or Simple mode's choice.
    pub fn export_targets(&self) -> Vec<String> {
        match self.settings.mode {
            Mode::Advanced => self.settings.export_targets.iter().cloned().collect(),
            Mode::Simple => self.settings.simple_output.targets(&self.room),
        }
    }

    /// Real-Atmos targets selected for export.
    pub fn atmos_targets(&self) -> usize {
        self.export_targets().iter().filter(|t| atmos::is_target(t)).count()
    }

    /// The selected songs that can be rendered.
    pub fn songs(&self) -> impl Iterator<Item = &Pick> {
        self.picks.iter().filter(|p| p.failed().is_none())
    }

    /// Tags and lengths are still being read.
    pub fn probing(&self) -> bool {
        self.picks.iter().any(|p| p.info.is_none())
    }

    /// Length of the selected songs together.
    pub fn selected_s(&self) -> f64 {
        self.songs().filter_map(|p| p.song()).map(|s| s.duration_s).sum()
    }

    /// Estimated MediaConvert cost of the selected Atmos targets for the selected songs.
    pub fn atmos_estimate(&self) -> Option<f64> {
        let cfg = self.atmos.as_ref()?;
        let usd: f64 = self.songs().filter_map(|p| p.song()).map(|s| cfg.estimate_usd(s.duration_s)).sum();
        Some(usd * self.atmos_targets() as f64)
    }

    /// Render button: real-Atmos targets are billed to the user's AWS account, so ask first.
    pub fn export(&mut self) {
        if self.atmos_targets() > 0 {
            // Pick up a setup done while the app is open.
            match AtmosConfig::load() {
                Ok(c) => self.atmos = c,
                Err(e) => return self.error(format!("Atmos config: {e:#}")),
            }
            if self.atmos.is_none() {
                return self.error("Real Atmos needs a one-time AWS setup: run `atmosify atmos setup` in a terminal");
            }
            if !self.settings.atmos_skip_confirm {
                self.dialogs.atmos_confirm = true;
                return;
            }
        }
        self.submit_export();
    }

    /// Confirmed: queue the selected songs with the settings as they are now. They render in the
    /// queue shared with the Store, in order, while the Studio stays free for the next ones.
    pub fn submit_export(&mut self) {
        let targets = self.export_targets();
        if targets.is_empty() {
            return self.error("Pick at least one export target");
        }
        let simple = self.settings.mode == Mode::Simple;
        let studio = Studio {
            targets,
            flac: simple || self.settings.export_flac,
            bits: if simple { 24 } else { self.settings.export_bits },
            out_dir: self.export_dir(),
            room: self.room.clone(),
            preset: if simple && !self.is_custom() { self.character_name() } else { self.preset_name() },
            params: self.params.clone(),
            engine: self.engine,
            layers: self.edits.overrides.clone(),
            accents: self.edits.accents.clone(),
            analysis: None,
            device: self.settings.sep_device,
        };
        let make = self.settings.simple_output.make();
        let songs: Vec<StudioSong> = self
            .songs()
            .filter_map(|p| Some((p, p.song()?)))
            .map(|(p, s)| {
                let mut studio = studio.clone();
                // The timeline's edits are the open song's alone.
                if self.open_path.as_ref() == Some(&p.path) {
                    studio.analysis = self.edits.analysis.as_deref().cloned();
                }
                StudioSong { path: p.path.clone(), name: s.name.clone(), make, slider: self.character, studio }
            })
            .collect();
        if songs.is_empty() {
            return;
        }
        self.exported.clear();
        self.outbox.extend(songs);
    }

    /// The songs are in the queue. A single song stays open (to try another setting); after a
    /// batch the Studio is ready for the next songs.
    pub fn queued(&mut self, sent: usize, added: usize) {
        self.toast(match (sent, added) {
            (_, 0) => "Already in the queue with these settings".to_string(),
            (1, _) => "Added to the queue".to_string(),
            (s, a) if a < s => format!("{a} songs added to the queue ({} already in it)", s - a),
            (_, a) => format!("{a} songs added to the queue"),
        });
        if self.picks.len() > 1 {
            self.clear_picks();
        } else {
            self.picks.iter_mut().for_each(|p| p.queued = true);
        }
    }

    /// A queued render finished: the open song shows its files.
    pub fn render_done(&mut self, job: &Job) {
        if job.outputs.is_empty() {
            return;
        }
        self.toast(format!("✓ {}", job.name));
        if self.open_path.as_ref() == Some(&job.path) {
            self.exported = job.outputs.clone();
        }
    }

    /// Where the export goes: the Atmosify folder, or in Advanced mode a loaded project's own.
    pub fn export_dir(&self) -> PathBuf {
        match (self.settings.mode, &self.settings.export_dir) {
            (Mode::Advanced, Some(d)) => d.clone(),
            _ => self.folder(),
        }
    }

    // ── Project ─────────────────────────────────────────────────────────────────

    pub fn save_project(&mut self) {
        let Some(t) = &self.track else { return };
        let default = Project::path_for(&t.path);
        let proj = Project {
            input: t.path.clone(),
            input_hash: t.hash.clone(),
            preset: self.preset_id.clone(),
            edits: self.params.diff(&self.preset_values),
            room: Some(self.room.id.clone()),
            export: ExportSettings {
                targets: self.settings.export_targets.iter().cloned().collect(),
                format: if self.settings.export_flac { "flac".into() } else { "wav".into() },
                bits: self.settings.export_bits,
                out_dir: self.settings.export_dir.clone(),
            },
            layers: self.edits.overrides.clone(),
            accents: (self.edits.accents != atmosify_core::accents::builtin()).then(|| self.edits.accents.clone()),
            analysis: self.edits.analysis.as_deref().cloned(),
        };
        let dir = default.parent().unwrap_or(Path::new(".")).to_path_buf();
        let name = default.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.choose(Choice::SaveProject(Box::new(proj)), move || rfd::FileDialog::new().set_directory(dir).set_file_name(name).save_file().map(|p| vec![p]));
    }

    pub fn load_project_dialog(&mut self) {
        self.choose(Choice::LoadProject, || rfd::FileDialog::new().add_filter("Atmosify project", &["toml"]).pick_file().map(|p| vec![p]));
    }

    fn load_project(&mut self, path: PathBuf) {
        match Project::load(&path) {
            Ok(proj) => {
                self.select_preset(&proj.preset);
                self.params = proj.edits.over(&self.preset_values);
                self.settings.export_targets = proj.export.targets.into_iter().collect();
                self.settings.export_flac = proj.export.format != "wav";
                self.settings.export_bits = proj.export.bits;
                self.settings.export_dir = proj.export.out_dir;
                self.project_path = Some(path);
                let input = proj.input.clone();
                self.edits.overrides = proj.layers.clone();
                self.edits.accents = proj.accents.clone().unwrap_or_else(atmosify_core::accents::builtin);
                self.edits.analysis = proj.analysis.clone().map(Arc::new);
                self.layer_sel = None;
                self.picks.clear();
                self.select(vec![input.clone()]);
                self.open_audio(input);
            }
            Err(e) => self.error(format!("Loading project: {e}")),
        }
    }

    pub fn load_room_dialog(&mut self) {
        self.choose(Choice::Room, || rfd::FileDialog::new().add_filter("Room profile", &["toml"]).pick_file().map(|p| vec![p]));
    }

    fn load_room(&mut self, p: PathBuf) {
        match RoomProfile::load(&p) {
            Ok(r) => {
                self.room = r;
                self.settings.room_path = Some(p);
                self.stop_playback();
                self.bufs = None;
                self.mark_dirty();
            }
            Err(e) => self.error(format!("Room profile: {e}")),
        }
    }

    pub fn use_builtin_room(&mut self) {
        self.room = RoomProfile::living_room();
        self.settings.room_path = None;
        self.stop_playback();
        self.bufs = None;
        self.mark_dirty();
    }

    // ── Per-frame logic ─────────────────────────────────────────────────────────

    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some((what, paths)) = self.picker.poll() {
            self.chosen(what, paths);
        }
        while let Ok(msg) = self.worker.rx.try_recv() {
            match msg {
                Msg::Loaded { seq, result } if seq == self.load_gen => {
                    self.load_progress = None;
                    match result {
                        Ok(t) => {
                            self.track = Some(t);
                            self.mark_dirty();
                            self.dirty_at = Some(Instant::now() - Duration::from_secs(1));
                            self.ensure_stems();
                        }
                        Err(e) if e == "cancelled" => {}
                        Err(e) => {
                            self.error(format!("Opening: {e}"));
                            if self.picks.len() <= 1 {
                                self.picks.clear();
                            }
                            self.open_path = None;
                        }
                    }
                }
                Msg::Rendered { seq, result } if seq == self.render_gen => {
                    self.render_progress = None;
                    match result {
                        Ok(done) => {
                            self.render_error = None;
                            self.render = Some(done.info);
                            self.bufs = Some((done.a.clone(), done.b.clone()));
                            match &self.player {
                                Some(p) if p.channels == done.b.channels => {
                                    p.set_a(Some(done.a));
                                    p.set_b(Some(done.b));
                                }
                                _ => {
                                    if self.resume_after_render {
                                        self.resume_after_render = false;
                                        self.toggle_play();
                                    }
                                }
                            }
                        }
                        Err(e) if e == "cancelled" => {}
                        Err(e) => {
                            self.render_error = Some(e.clone());
                            self.error(format!("Render: {e}"));
                        }
                    }
                }
                Msg::Separated { seq, result } if seq == self.sep_gen => match result {
                    Ok(d) => {
                        self.toast(format!("Stems ready: {} {}", d.plan.describe(), if d.seconds > 0.0 { format!("on {} in {:.0} s", d.device, d.seconds) } else { "from the stem cache".into() }));
                        self.sep = SepStatus::Ready(d);
                        // The structure was re-analysed with the stems: the old selection may point elsewhere.
                        if self.edits.analysis.is_none() {
                            self.section_sel = None;
                        }
                        self.mark_dirty();
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) => {
                        self.error(format!("Stems: {e}"));
                        self.sep = SepStatus::Failed(e);
                    }
                },
                Msg::Bitstreamed(res) => {
                    if self.bitstream.take().is_some_and(|b| b.evicted.load(Ordering::Relaxed)) {
                        self.toast("Stopped: the Atmosify Player took the HDMI output");
                    }
                    if let Err(e) = res {
                        self.error(format!("Bitstream: {e}"));
                    }
                }
                Msg::Probed(path, info) => {
                    if let (Err(e), true) = (&info, self.picks.len() > 1) {
                        self.error(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()));
                    }
                    if let Some(p) = self.picks.iter_mut().find(|p| p.path == path) {
                        p.info = Some(info);
                    }
                }
                _ => {}
            }
        }
        self.hdmi_handoff(ctx);
        // Debounced re-render after knob edits. Without a song there's nothing to render (loading
        // one renders anyway), and waiting would repaint every 50 ms for nothing.
        if self.track.is_none() {
            self.dirty_at = None;
        }
        if let Some(t) = self.dirty_at {
            if t.elapsed() >= Duration::from_millis(150) {
                self.dirty_at = None;
                self.start_render();
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        // Meters with UI-side decay.
        if let Some(p) = &self.player {
            let m = p.meters();
            self.meters.resize(m.len(), 0.0);
            for (s, v) in self.meters.iter_mut().zip(m) {
                *s = v.max(*s * 0.86);
            }
            if let Some(e) = p.status().error {
                self.player_error = Some(e);
            }
            if p.is_playing() {
                ctx.request_repaint_after(Duration::from_millis(33));
            }
        } else {
            self.meters.iter_mut().for_each(|m| *m *= 0.8);
        }
        if self.load_progress.is_some()
            || self.render_progress.is_some()
            || self.bitstream.is_some()
            || matches!(self.sep, SepStatus::Running(..))
        {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 12 } else { 5 }));
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// The Player took the HDMI output (the live player let go on its own thread), and retry a
    /// play that found the output busy.
    fn hdmi_handoff(&mut self, ctx: &egui::Context) {
        if self.player.as_ref().is_some_and(|p| p.evicted()) {
            self.stop_playback();
            self.toast("Paused: the Atmosify Player took the HDMI output");
        }
        if let Some(deadline) = self.play_retry {
            match self.ensure_player() {
                Opened::Ready => {
                    self.play_retry = None;
                    self.start_playing();
                }
                Opened::Busy if Instant::now() < deadline => ctx.request_repaint_after(Duration::from_millis(150)),
                Opened::Busy => {
                    self.play_retry = None;
                    let e = self.player_error.clone().unwrap_or_default();
                    self.error(e);
                }
                Opened::Failed => self.play_retry = None,
            }
        }
    }

    pub fn keyboard(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (space, a, b, s, p) = ctx.input(|i| {
            (i.key_pressed(egui::Key::Space), i.key_pressed(egui::Key::A), i.key_pressed(egui::Key::B), i.key_pressed(egui::Key::S), i.key_pressed(egui::Key::P))
        });
        if space {
            self.toggle_play();
        }
        if a {
            self.set_b(false);
        }
        if b {
            self.set_b(true);
        }
        if s
            && let Some(h) = self.hovered_speaker {
                self.toggle_solo(h);
            }
        if p && self.track.is_some() {
            self.dialogs.snapshot = true;
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        // A drop joins a selection of several songs; otherwise it replaces what's open.
        if !dropped.is_empty() {
            if self.picks.len() > 1 { self.add_songs(dropped) } else { self.open_many(dropped) }
        }
    }

    pub fn save_settings(&self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
    }
}

#[cfg(test)]
mod song_tests {
    use super::expand_songs;

    #[test]
    fn folders_give_their_songs_in_order() {
        let d = std::env::temp_dir().join(format!("atmosify-gui-songs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("CD2")).unwrap();
        for f in ["02 b.FLAC", "01 a.flac", "cover.jpg", ".hidden.flac", "CD2/01 c.wav"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        std::os::unix::fs::symlink(&d, d.join("CD2/loop")).unwrap();
        let got = expand_songs(&[d.clone(), d.join("cover.jpg"), "/x/z.mp3".into()]);
        let want: Vec<std::path::PathBuf> = vec![d.join("01 a.flac"), d.join("02 b.FLAC"), d.join("CD2/01 c.wav"), "/x/z.mp3".into()];
        assert_eq!(got, want);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod tab_tests {
    use super::Tab;

    #[test]
    fn settings_saved_before_the_rename_still_load() {
        assert_eq!(serde_json::from_str::<Tab>("\"Atmosify\"").unwrap(), Tab::Studio);
        assert_eq!(serde_json::from_str::<Tab>("\"Studio\"").unwrap(), Tab::Studio);
        assert_eq!(serde_json::to_string(&Tab::Studio).unwrap(), "\"Studio\"");
    }
}
