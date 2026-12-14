//! Application state and logic. Drawing lives in `views`, `room` and `timeline`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use atmosify_core::project::{ExportSettings, Project};
use atmosify_core::{EngineKind, LayerOverride, Layout, ParamSchema, ParamValues, Preset, PresetLibrary, RoomProfile, Value};
use atmosify_engine::export::{Bits, ExportOptions, FileFormat};
use atmosify_engine::hdmi::{self, HdmiPcm};
use atmosify_engine::playback::{OutputDevice, PlayBuf, Player};
use atmosify_engine::separate::{self, Device, SepPlan};
use atmosify_engine::stems::StemData;
use atmosify_engine::{Progress, SceneEdits, Target, Track, ingest, journal};
use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::worker::{Msg, RenderInfo, Worker};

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

/// Settings persisted between sessions.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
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
    pub track: Option<Arc<Track>>,
    pub load_gen: u64,
    pub load_progress: Option<Arc<Progress>>,
    pub render_gen: u64,
    pub render_progress: Option<Arc<Progress>>,
    pub dirty_at: Option<Instant>,
    pub render: Option<Arc<RenderInfo>>,
    pub render_error: Option<String>,
    pub bufs: Option<(Arc<PlayBuf>, Arc<PlayBuf>)>,
    pub export_progress: Option<Arc<Progress>>,
    pub exported: Vec<PathBuf>,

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
    /// Knob edits not yet journaled: one entry per knob once the edit settles, not per frame.
    pending_journal: std::collections::BTreeMap<String, Value>,
    /// Per-layer overrides and accent rules (saved with the project).
    pub edits: SceneEdits,
    pub sep_gen: u64,
    pub sep: SepStatus,
    /// The layer group open in the per-layer panel.
    pub layer_sel: Option<String>,
}

const SETTINGS_KEY: &str = "atmosify-settings";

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
        let settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, SETTINGS_KEY)).unwrap_or_default();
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
            track: None,
            load_gen: 0,
            load_progress: None,
            render_gen: 0,
            render_progress: None,
            dirty_at: None,
            render: None,
            render_error: None,
            bufs: None,
            export_progress: None,
            exported: vec![],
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
            pending_journal: Default::default(),
            edits: SceneEdits::default(),
            sep_gen: 0,
            sep: SepStatus::Off,
            layer_sel: None,
        };
        if let Some(path) = std::env::args_os().nth(1).map(PathBuf::from) {
            app.open(path);
        }
        app
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast { text: text.into(), error: false, at: Instant::now() });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast { text: text.into(), error: true, at: Instant::now() });
    }

    // ── Track ───────────────────────────────────────────────────────────────────

    pub fn open_dialog(&mut self) {
        let mut d = rfd::FileDialog::new().add_filter(
            "Audio",
            &["flac", "wav", "mp3", "ogg", "opus", "m4a", "aac", "aiff", "aif", "alac", "wv", "ape"],
        );
        if let Some(dir) = &self.settings.last_dir {
            d = d.set_directory(dir);
        }
        if let Some(p) = d.pick_file() {
            self.open(p);
        }
    }

    pub fn open(&mut self, path: PathBuf) {
        if path.extension().is_some_and(|e| e == "toml") && path.to_string_lossy().ends_with(".atmosify.toml") {
            return self.load_project(path);
        }
        // A plain song starts without per-layer edits (projects restore theirs after this).
        self.edits.overrides = Default::default();
        self.layer_sel = None;
        self.open_audio(path);
    }

    fn open_audio(&mut self, path: PathBuf) {
        if let Some(p) = &self.load_progress {
            p.cancel();
        }
        self.settings.last_dir = path.parent().map(|p| p.to_path_buf());
        self.stop_playback();
        self.load_gen += 1;
        let progress = Progress::new();
        self.load_progress = Some(progress.clone());
        self.track = None;
        self.render = None;
        self.bufs = None;
        self.exported.clear();
        self.cursor_s = 0.0;
        self.loop_region = None;
        self.cancel_separation();
        self.sep = SepStatus::Off;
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
        self.character = t;
        self.params = self.lib.anchors.at(t);
        self.mark_dirty();
        self.ensure_stems();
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
    fn ensure_player(&mut self) -> bool {
        let Some((a, b)) = self.bufs.clone() else { return false };
        if let Some(p) = &self.player {
            if p.channels == b.channels {
                return true;
            }
            self.stop_playback();
        }
        match self.device().and_then(|d| Player::open(d, b.channels, b.rate).map_err(|e| format!("{e:#}"))) {
            Ok(p) => {
                p.set_buffers(Some(a), Some(b));
                p.set_b_active(self.b_active);
                p.set_solo_mask(self.solo);
                p.set_mute_mask(self.mute);
                p.seek((self.cursor_s * self.rate() as f64) as u64);
                self.apply_loop_to(&p);
                self.player_error = None;
                self.player = Some(p);
                true
            }
            Err(e) => {
                self.player_error = Some(e.clone());
                self.error(e);
                false
            }
        }
    }

    pub fn toggle_play(&mut self) {
        if self.is_playing() {
            if let Some(p) = &self.player {
                p.pause();
            }
        } else if self.ensure_player() {
            let p = self.player.as_ref().unwrap();
            if p.position() >= p.duration_frames() {
                p.seek(0);
            }
            p.play();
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

    pub fn export(&mut self) {
        let Some(track) = self.track.clone() else { return };
        let out_dir = self
            .settings
            .export_dir
            .clone()
            .or_else(|| track.path.parent().map(|p| p.join("atmosify")))
            .unwrap_or_else(|| PathBuf::from("."));
        let opts = ExportOptions {
            targets: self.settings.export_targets.iter().cloned().collect(),
            format: if self.settings.export_flac { FileFormat::Flac } else { FileFormat::Wav },
            bits: Bits::from_u8(self.settings.export_bits),
            out_dir,
            room: self.room.clone(),
            preset_name: self.preset_name(),
            edits: self.edits.clone(),
        };
        if opts.targets.is_empty() {
            return self.error("Pick at least one export target");
        }
        let progress = Progress::new();
        self.export_progress = Some(progress.clone());
        self.exported.clear();
        self.worker.export(track, self.params.clone(), self.engine, opts, progress);
    }

    // ── Project ─────────────────────────────────────────────────────────────────

    pub fn save_project(&mut self) {
        let Some(t) = &self.track else { return };
        let default = Project::path_for(&t.path);
        let Some(path) = rfd::FileDialog::new()
            .set_directory(default.parent().unwrap_or(std::path::Path::new(".")))
            .set_file_name(default.file_name().unwrap_or_default().to_string_lossy())
            .save_file()
        else {
            return;
        };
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
        };
        match proj.save(&path) {
            Ok(()) => {
                self.project_path = Some(path.clone());
                self.toast(format!("Saved {}", path.display()));
            }
            Err(e) => self.error(format!("Saving project: {e}")),
        }
    }

    pub fn load_project_dialog(&mut self) {
        if let Some(p) = rfd::FileDialog::new().add_filter("Atmosify project", &["toml"]).pick_file() {
            self.load_project(p);
        }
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
                self.layer_sel = None;
                self.open_audio(input);
            }
            Err(e) => self.error(format!("Loading project: {e}")),
        }
    }

    pub fn load_room_dialog(&mut self) {
        if let Some(p) = rfd::FileDialog::new().add_filter("Room profile", &["toml"]).pick_file() {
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
                        Err(e) => self.error(format!("Opening: {e}")),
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
                        self.mark_dirty();
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) => {
                        self.error(format!("Stems: {e}"));
                        self.sep = SepStatus::Failed(e);
                    }
                },
                Msg::Exported(res) => {
                    self.export_progress = None;
                    match res {
                        Ok(files) => {
                            self.toast(format!("Exported {} file(s)", files.len()));
                            self.exported = files;
                        }
                        Err(e) if e == "cancelled" => {}
                        Err(e) => self.error(format!("Export: {e}")),
                    }
                }
                _ => {}
            }
        }
        // Debounced re-render after knob edits.
        if let Some(t) = self.dirty_at {
            if t.elapsed() >= Duration::from_millis(150) && self.track.is_some() {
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
        if self.load_progress.is_some() || self.render_progress.is_some() || self.export_progress.is_some() || matches!(self.sep, SepStatus::Running(..)) {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 12 } else { 5 }));
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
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
        if let Some(path) = dropped.into_iter().next() {
            self.open(path);
        }
    }

    pub fn save_settings(&self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
    }
}
