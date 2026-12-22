//! The Library (DESIGN §14.4): the Atmosify GUI's *Library* tab, and on its own the
//! `atmosify-player` window. It plays the Atmosify renders in a folder: it watches the
//! folder and lists each finished render as soon as its sidecar lands, grouped by song: real
//! Atmos `.mp4`s are bitstreamed to the AVR, PCM renders go out as multichannel HDMI, the
//! system default device gets a stereo downmix, and a Google Cast device gets the file as it is
//! (an Atmos .mp4 stays Atmos for the TV or its AVR). In the GUI it follows the Atmosify folder:
//! atmosify (or buy) a song in another tab, and it appears here ready to play.
//!
//! Standalone: `atmosify-player [folder]` (default: the last folder, else `~/Music/atmosify`)

mod output;
mod playlists;
mod shuffle;

use crate::picker::Picker;
use crate::theme;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use atmosify_core::RoomProfile;
use atmosify_engine::cast::{self, Destination};
use atmosify_engine::hdmi::{self, HdmiPcm};
use atmosify_engine::ingest::fmt_time;
use atmosify_engine::library::{Render, Scanner, Song};
use atmosify_engine::playback::Player;
use atmosify_engine::playlists::Playlists;
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, RichText, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use serde::{Deserialize, Serialize};

use output::{BsRun, Decoded, Device, Msg};
use shuffle::Shuffle;

const SETTINGS_KEY: &str = "atmosify-player-settings";
const EVICTED: &str = "Paused: Atmosify's live preview took the HDMI output";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    folder: Option<PathBuf>,
    device: Device,
    /// Play PCM at the level the AVR plays the Atmos files (Dolby reference, −31 LUFS).
    match_level: bool,
    /// Play the next song when one ends.
    continue_play: bool,
    /// ⏮, ⏭ and Continue go through the songs in random order.
    shuffle: bool,
    /// The playlist on screen (`None`: all songs).
    playlist: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { folder: None, device: Device::Auto, match_level: true, continue_play: true, shuffle: false, playlist: None }
    }
}

/// `~/Music/atmosify`, where `atmosify-gui` renders by default.
fn default_folder() -> PathBuf {
    directories::UserDirs::new()
        .map(|u| u.audio_dir().map(Path::to_path_buf).unwrap_or_else(|| u.home_dir().join("Music")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("atmosify")
}

fn tilde(p: &Path) -> String {
    if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
        && let Ok(rest) = p.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
    }
    p.display().to_string()
}

fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).map_or(0, |d| d.as_secs());
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

enum State {
    /// Decoding / opening the device on a worker.
    Opening,
    Pcm { player: Player, decoded: Decoded },
    /// Paused with the device let go (another app took it); resumes from the decoded audio.
    PcmReleased(Decoded),
    Bitstream { bs: BsRun },
    /// Casting (connecting, buffering, playing or paused on the device).
    Cast { cs: cast::Session },
    /// A bitstream paused (the AVR gets nothing; resuming restarts at `pos_s`), or a cast that
    /// was stopped on the device (resuming casts again from `pos_s`).
    Paused,
    Ended,
    Failed(String),
}

struct Now {
    key: String,
    title: String,
    render: Render,
    device: Device,
    state: State,
    /// The worker run whose messages count (0: none).
    run: u64,
    pos_s: f64,
    duration_s: f64,
    describe: String,
    labels: Vec<String>,
    gain_db: f32,
    note: Option<String>,
}

impl Now {
    fn bitstreamed(&self) -> bool {
        output::bitstreams(&self.render, &self.device)
    }

    /// Played by a Dolby decoder at its dialnorm (bitstreamed, or a cast Dolby file).
    fn dialnormed(&self) -> bool {
        output::dialnormed(&self.render, &self.device)
    }

    fn playing(&self) -> bool {
        match &self.state {
            State::Pcm { player, .. } => player.is_playing(),
            State::Bitstream { .. } | State::Opening => true,
            State::Cast { cs } => !matches!(cs.phase(), cast::Phase::Paused | cast::Phase::Done),
            _ => false,
        }
    }

    fn position_s(&self) -> f64 {
        match &self.state {
            State::Pcm { player, decoded, .. } => player.position() as f64 / decoded.buf.rate as f64,
            State::Bitstream { bs, .. } => bs.position_s(),
            State::Cast { cs } => cs.position_s(),
            _ => self.pos_s,
        }
    }
}

enum CastSearch {
    Searching,
    Done,
    Failed(String),
}

struct Toast {
    text: String,
    error: bool,
    at: Instant,
}

pub(crate) struct PlayerApp {
    settings: Settings,
    /// A tab in the GUI (no window title of its own).
    pub(crate) embedded: bool,
    /// A render to play as soon as the scanner lists it (the Store's ▶ Play on a fresh render).
    pending_play: Option<PathBuf>,
    /// Scroll this song into view (a new arrival, or the one that started playing).
    scroll_to: Option<String>,
    room: RoomProfile,
    pcms: Vec<HdmiPcm>,
    receiver: Option<HdmiPcm>,
    /// Cast devices found on the network.
    casts: Vec<Destination>,
    cast_search: CastSearch,
    /// The cast device's volume (0–1) and mute, while casting.
    cast_volume: Option<(f32, bool)>,
    songs: Vec<Song>,
    scanned: bool,
    /// Sidecar → finish time, for spotting new renders.
    known: HashMap<PathBuf, SystemTime>,
    new_keys: HashSet<String>,
    selected: Option<String>,
    /// The random order, followed while `settings.shuffle` is on.
    shuffle: Shuffle,
    playlists: Playlists,
    /// The playlist ⏮, ⏭ and Continue follow (`None`: all songs): the list the song was started from.
    queue: Option<String>,
    /// Where the playing song was in that list, once it has been removed from it.
    gap: Option<usize>,
    dialog: Option<playlists::Dialog>,
    now: Option<Now>,
    run_seq: u64,
    bs_prev: Option<JoinHandle<()>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    scan_tx: Sender<PathBuf>,
    meters: Vec<f32>,
    toasts: Vec<Toast>,
    /// Loudness (as heard) of the last thing played, for the loud-jump guard.
    last_heard: Option<f32>,
    /// (list, song, render, jump dB) waiting for "play anyway".
    confirm_loud: Option<(Option<String>, String, usize, f32)>,
    /// Seek-bar drag in progress (seconds), committed on release.
    drag_s: Option<f64>,
    ctx: egui::Context,
    picker: Picker<()>,
}

/// Poll the folder every second (and at once when it changes); send the songs when they change.
fn spawn_scanner(folder: PathBuf, tx: Sender<Msg>, ctx: egui::Context) -> Sender<PathBuf> {
    let (ftx, frx) = unbounded::<PathBuf>();
    std::thread::Builder::new()
        .name("atmosify-library".into())
        .spawn(move || {
            let mut sc = Scanner::new(folder);
            let mut first = true;
            let mut lists = None;
            loop {
                // Playlists edited here or by another window.
                let stamp = atmosify_engine::playlists::stamp(sc.root());
                if first || stamp != lists {
                    lists = stamp;
                    if tx.send(Msg::PlaylistsChanged).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                let changed = sc.scan();
                let probed = sc.probe_some(6);
                if changed || probed > 0 || first {
                    first = false;
                    if tx.send(Msg::Scanned(sc.songs())).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                let wait = if probed > 0 { Duration::from_millis(20) } else { Duration::from_secs(1) };
                match frx.recv_timeout(wait) {
                    Ok(f) => {
                        sc = Scanner::new(f);
                        first = true;
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(_) => return,
                }
            }
        })
        .expect("spawning the library scanner");
    ftx
}

impl PlayerApp {
    /// `folder`: play from here (the GUI's Atmosify folder; the command-line folder standalone).
    pub(crate) fn new(ctx: &egui::Context, storage: Option<&dyn eframe::Storage>, folder: Option<PathBuf>) -> PlayerApp {
        let mut settings: Settings = storage.and_then(|s| eframe::get_value(s, SETTINGS_KEY)).unwrap_or_default();
        if let Some(f) = folder {
            settings.folder = Some(std::fs::canonicalize(&f).unwrap_or(f));
        }
        let room = RoomProfile::living_room();
        let (tx, rx) = unbounded();
        let folder = settings.folder.clone().unwrap_or_else(default_folder);
        let scan_tx = spawn_scanner(folder, tx.clone(), ctx.clone());
        let receiver = hdmi::find_receiver(room.live.monitor_name.as_deref());
        output::discover_casts(tx.clone(), ctx.clone());
        PlayerApp {
            settings,
            embedded: false,
            pending_play: None,
            scroll_to: None,
            pcms: hdmi::list(),
            receiver,
            casts: vec![],
            cast_search: CastSearch::Searching,
            cast_volume: None,
            room,
            songs: vec![],
            scanned: false,
            known: HashMap::new(),
            new_keys: HashSet::new(),
            selected: None,
            shuffle: Shuffle::default(),
            playlists: Playlists::default(),
            queue: None,
            gap: None,
            dialog: None,
            now: None,
            run_seq: 0,
            bs_prev: None,
            tx,
            rx,
            scan_tx,
            meters: vec![],
            toasts: vec![],
            last_heard: None,
            confirm_loud: None,
            drag_s: None,
            ctx: ctx.clone(),
            picker: Picker::default(),
        }
    }

    pub(crate) fn folder(&self) -> PathBuf {
        self.settings.folder.clone().unwrap_or_else(default_folder)
    }

    /// Play from another folder (the GUI's Atmosify folder changed).
    pub(crate) fn set_folder(&mut self, d: PathBuf) {
        if self.settings.folder.as_ref() == Some(&d) {
            return;
        }
        self.change_folder(d);
    }

    fn change_folder(&mut self, d: PathBuf) {
        self.settings.folder = Some(d.clone());
        self.songs.clear();
        self.known.clear();
        self.new_keys.clear();
        self.scanned = false;
        // The playlists are the folder's too.
        self.playlists = Playlists::default();
        self.settings.playlist = None;
        self.set_queue(None);
        self.gap = None;
        self.dialog = None;
        let _ = self.scan_tx.send(d);
    }

    /// Select and play the song this render belongs to, now or as soon as it is listed.
    pub(crate) fn play_path(&mut self, path: &Path) {
        let hit = self.songs.iter().find_map(|s| s.renders.iter().position(|r| r.media == path).map(|i| (s.key.clone(), i)));
        match hit {
            Some((key, i)) => {
                self.pending_play = None;
                self.selected = Some(key.clone());
                self.settings.playlist = None;
                self.play(None, &key, i, 0.0, false);
            }
            None => self.pending_play = Some(path.to_path_buf()),
        }
    }

    /// The Library's panels, list, dialogs and toasts, inside `ui` (a tab, or the whole window).
    pub(crate) fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("player-top").show(ui, |ui| {
            ui.add_space(5.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("player-transport").show(ui, |ui| {
            ui.add_space(6.0);
            self.transport(ui);
            ui.add_space(6.0);
        });
        egui::Panel::left("player-playlists").default_size(190.0).size_range(130.0..=340.0).show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().show(ui, |ui| self.list(ui));
        self.dialogs(&ctx);
        self.playlist_dialog(&ctx);
        self.toasts(&ctx);
    }

    pub(crate) fn save(&self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, SETTINGS_KEY, &self.settings);
    }

    /// Something is playing (the GUI asks before quitting).
    pub(crate) fn playing(&self) -> bool {
        self.now.as_ref().is_some_and(|n| n.playing())
    }

    /// Stop a cast before the media server goes away with the process.
    pub(crate) fn on_exit(&mut self) {
        if let Some(n) = self.now.take()
            && let State::Cast { cs } = n.state
        {
            cs.stop_and_wait(Duration::from_millis(1500));
        }
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast { text: text.into(), error, at: Instant::now() });
    }

    fn pick_folder(&mut self) {
        let cur = self.folder();
        let start = if cur.is_dir() { cur } else { cur.parent().map(Path::to_path_buf).unwrap_or_default() };
        self.picker.show(&self.ctx, (), move || rfd::FileDialog::new().set_directory(start).pick_folder().map(|d| vec![d]));
    }

    fn rescan_devices(&mut self) {
        self.pcms = hdmi::list();
        self.receiver = hdmi::find_receiver(self.room.live.monitor_name.as_deref());
        if !matches!(self.cast_search, CastSearch::Searching) {
            self.cast_search = CastSearch::Searching;
            output::discover_casts(self.tx.clone(), self.ctx.clone());
        }
    }

    fn song(&self, key: &str) -> Option<&Song> {
        self.songs.iter().find(|s| s.key == key)
    }

    // ── Playback ────────────────────────────────────────────────────────────────

    fn stop_current(&mut self) {
        if let Some(n) = self.now.take() {
            match n.state {
                State::Bitstream { bs } => output::stop(&bs),
                State::Pcm { player, .. } => drop(player),
                State::Cast { cs } => cs.stop(),
                _ => {}
            }
        }
        self.meters.clear();
        self.cast_volume = None;
    }

    /// Play `song`'s render `idx` from `start_s`, then go on through `list` (a playlist, or all
    /// songs). `force` skips the loud-jump guard.
    fn play(&mut self, list: Option<String>, key: &str, idx: usize, start_s: f64, force: bool) {
        let Some(song) = self.song(key).cloned() else { return };
        let Some(r) = song.renders.get(idx).cloned() else { return };
        let dev = self.settings.device.clone();
        let bitstreamed = output::bitstreams(&r, &dev);
        if dev.is_hdmi() && !r.is_dolby() && r.channels() > 8 {
            self.toast(format!("{}: {} channels can't go over HDMI PCM (8 max)", r.label(), r.channels()), true);
            return;
        }
        // A cast file plays as it is: no level match there.
        let gain_db = if self.settings.match_level && !dev.is_cast() { output::match_gain_db(&r, bitstreamed) } else { 0.0 };
        let heard = r.heard_lufs(output::dialnormed(&r, &dev)).map(|l| l + gain_db);
        if !force
            && let (Some(h), Some(last)) = (heard, self.last_heard)
            && h - last > 10.0
        {
            self.confirm_loud = Some((list, key.to_string(), idx, h - last));
            return;
        }
        // The next song on the same cast device: its LOAD replaces this one (closing the
        // receiver app first would race the new session's launch).
        if let Some(Now { state: State::Cast { cs }, device, .. }) = &self.now
            && *device == dev
        {
            cs.detach();
        }
        self.stop_current();
        self.last_heard = heard.or(self.last_heard);
        self.selected = Some(key.to_string());
        self.scroll_to = Some(key.to_string());
        self.new_keys.remove(key);
        self.set_queue(list);
        self.gap = None;
        if self.settings.shuffle {
            let songs = self.songs_in(self.queue.as_deref());
            self.shuffle.started(key, &song_keys(&songs));
        }
        self.now = Some(Now {
            key: key.to_string(),
            title: song.title.clone(),
            duration_s: r.duration_s().unwrap_or(0.0),
            render: r,
            device: dev,
            state: State::Opening,
            run: 0,
            pos_s: start_s,
            describe: String::new(),
            labels: vec![],
            gain_db,
            note: None,
        });
        self.start_output(None);
    }

    /// Start (or resume) the current item's output from its `pos_s`.
    fn start_output(&mut self, decoded: Option<Decoded>) {
        self.run_seq += 1;
        let run = self.run_seq;
        let (tx, ctx, room) = (self.tx.clone(), self.ctx.clone(), self.room.clone());
        let prev = self.bs_prev.take();
        let Some(n) = self.now.as_mut() else { return };
        n.run = run;
        n.note = None;
        if n.device.is_cast() {
            self.bs_prev = prev;
            let lookup = output::cast_lookup(&n.device, &self.casts);
            n.describe = format!("{} · connecting…", output::cast_what(&n.render));
            let cs = output::start_cast(run, &n.render, &n.title, lookup, n.pos_s, tx, ctx);
            n.state = State::Cast { cs };
        } else if n.bitstreamed() {
            let (bs, h) = output::start_bitstream(run, n.render.media.clone(), n.device.clone(), &room, n.pos_s, prev, tx, ctx);
            self.bs_prev = Some(h);
            n.state = State::Bitstream { bs };
        } else {
            self.bs_prev = prev;
            n.state = State::Opening;
            output::open_pcm(run, n.render.clone(), n.device.clone(), room, decoded, tx, ctx);
        }
    }

    /// Play a song's preferred version, then go on through `list`.
    fn play_from(&mut self, list: Option<String>, key: &str) {
        if let Some(i) = self.song(key).and_then(|s| s.preferred(self.settings.device.immersive())) {
            self.play(list, key, i, 0.0, false);
        }
    }

    /// The selected song, if it's in the list on screen.
    fn selected_in_view(&self) -> Option<String> {
        let songs = self.songs_in(self.view().as_deref());
        self.selected.clone().filter(|k| songs.iter().any(|s| &s.key == k))
    }

    fn play_selected_or_first(&mut self) {
        let list = self.view();
        self.set_queue(list.clone());
        let key = self.selected_in_view().or_else(|| {
            let songs = self.songs_in(list.as_deref());
            if self.settings.shuffle { self.shuffle.next_or_reshuffle(&song_keys(&songs)) } else { songs.first().map(|s| s.key.clone()) }
        });
        if let Some(k) = key {
            self.play_from(list, &k);
        }
    }

    fn toggle_pause(&mut self) {
        let Some(n) = self.now.as_mut() else { return self.play_selected_or_first() };
        match std::mem::replace(&mut n.state, State::Opening) {
            State::Pcm { player, decoded } => {
                if player.is_playing() {
                    player.pause();
                } else {
                    if player.position() >= player.duration_frames() {
                        player.seek(0);
                    }
                    player.play();
                }
                n.state = State::Pcm { player, decoded };
            }
            State::PcmReleased(d) => self.start_output(Some(d)),
            State::Bitstream { bs } => {
                n.pos_s = bs.position_s();
                output::stop(&bs);
                n.run = 0;
                n.state = State::Paused;
            }
            State::Cast { cs } => {
                if cs.phase() == cast::Phase::Paused {
                    cs.play();
                } else {
                    cs.pause();
                }
                n.state = State::Cast { cs };
            }
            State::Paused => self.start_output(None),
            State::Opening => n.state = State::Opening,
            State::Ended | State::Failed(_) => {
                let (key, render) = (n.key.clone(), n.render.sidecar.clone());
                let idx = self.song(&key).and_then(|s| s.renders.iter().position(|r| r.sidecar == render));
                if let Some(i) = idx {
                    self.play(self.queue.clone(), &key, i, 0.0, true);
                }
            }
        }
    }

    fn seek(&mut self, t: f64) {
        let Some(n) = self.now.as_mut() else { return };
        let t = t.clamp(0.0, n.duration_s.max(0.0));
        match &n.state {
            State::Pcm { player, decoded, .. } => player.seek((t * decoded.buf.rate as f64) as u64),
            State::Cast { cs } => cs.seek(t),
            State::Bitstream { bs } => {
                output::stop(bs);
                n.pos_s = t;
                self.start_output(None);
            }
            _ => n.pos_s = t,
        }
    }

    /// ⏭ / ⏮: the next (or previous) song, its preferred version.
    fn skip(&mut self, delta: i64) {
        if self.now.is_none() {
            self.set_queue(self.view());
        }
        let songs = self.songs_in(self.queue.as_deref());
        let key = if !self.settings.shuffle {
            self.neighbour(delta)
        } else if delta < 0 {
            self.shuffle.previous(&song_keys(&songs))
        } else {
            self.shuffle.next_or_reshuffle(&song_keys(&songs))
        };
        self.play_preferred(key);
    }

    /// A song ended: with Continue on, play the next one (until the list, or the shuffled round, is over).
    fn advance(&mut self) {
        if self.settings.continue_play {
            let songs = self.songs_in(self.queue.as_deref());
            let key = if self.settings.shuffle { self.shuffle.next(&song_keys(&songs)) } else { self.neighbour(1) };
            self.play_preferred(key);
        }
    }

    fn play_preferred(&mut self, key: Option<String>) {
        if let Some(k) = key
            && let Some(i) = self.song(&k).and_then(|s| s.preferred(self.settings.device.immersive()))
        {
            self.play(self.queue.clone(), &k, i, 0.0, true);
        }
    }

    /// Shuffle on: a new random round from the song that's playing. Off: on down the list from it.
    fn set_shuffle(&mut self, on: bool) {
        self.settings.shuffle = on;
        self.shuffle = Shuffle::starting_at(self.now.as_ref().map(|n| n.key.clone()));
    }

    fn set_device(&mut self, d: Device) {
        if self.settings.device == d {
            return;
        }
        self.settings.device = d;
        // Same song and version on the new device, from where it was.
        if let Some(n) = &self.now {
            let (key, sc, pos, was) = (n.key.clone(), n.render.sidecar.clone(), n.position_s(), n.playing());
            self.stop_current();
            if was && let Some(i) = self.song(&key).and_then(|s| s.renders.iter().position(|r| r.sidecar == sc)) {
                self.play(self.queue.clone(), &key, i, pos, false);
            }
        }
    }

    fn set_match_level(&mut self, on: bool) {
        self.settings.match_level = on;
        if let Some(n) = self.now.as_mut() {
            n.gain_db = if on && !n.device.is_cast() { output::match_gain_db(&n.render, n.bitstreamed()) } else { 0.0 };
            if let State::Pcm { player, .. } = &n.state {
                player.set_gain_db(n.gain_db);
            }
            self.last_heard = n.render.heard_lufs(n.dialnormed()).map(|l| l + n.gain_db);
        }
    }

    // ── Per frame ───────────────────────────────────────────────────────────────

    fn on_scanned(&mut self, songs: Vec<Song>) {
        let mut fresh = vec![];
        for s in &songs {
            for r in &s.renders {
                let prev = self.known.insert(r.sidecar.clone(), r.finished);
                if self.scanned && prev != Some(r.finished) {
                    self.new_keys.insert(s.key.clone());
                    fresh.push((s.key.clone(), format!("{} [{}]", s.title, r.label())));
                }
            }
        }
        self.scanned = true;
        self.songs = songs;
        if let Some(p) = self.pending_play.clone() {
            self.play_path(&p);
        }
        // Keep the item that's playing pointing at the current render data (probe filled in).
        if let Some(n) = self.now.as_mut()
            && let Some(r) = self.songs.iter().find(|s| s.key == n.key).and_then(|s| s.renders.iter().find(|r| r.sidecar == n.render.sidecar))
        {
            n.render = r.clone();
            if n.duration_s <= 0.0 {
                n.duration_s = r.duration_s().unwrap_or(0.0);
            }
        }
        if let Some((key, _)) = fresh.first() {
            let names: Vec<String> = fresh.iter().map(|(_, n)| n.clone()).collect();
            self.toast(format!("New: {}", names.join(", ")), false);
            let idle = self.now.as_ref().is_none_or(|n| !n.playing());
            if idle {
                self.selected = Some(key.clone());
                self.scroll_to = Some(key.clone());
            }
        }
    }

    fn on_cast(&mut self, run: u64, ev: cast::Event) {
        let Some(n) = self.now.as_mut().filter(|n| n.run == run) else { return };
        match ev {
            cast::Event::Started { describe, duration_s } => {
                n.describe = format!("{} · {describe}", output::cast_what(&n.render));
                if let Some(d) = duration_s {
                    n.duration_s = d;
                }
            }
            cast::Event::Volume { level, muted } => self.cast_volume = Some((level, muted)),
            cast::Event::Ended(end) => {
                if let State::Cast { cs } = &n.state {
                    n.pos_s = cs.position_s();
                }
                n.run = 0;
                self.cast_volume = None;
                match end {
                    cast::End::Finished => {
                        n.pos_s = n.duration_s;
                        n.state = State::Ended;
                        self.advance();
                    }
                    cast::End::Stopped => n.state = State::Paused,
                    cast::End::Interrupted(why) => {
                        n.note = Some(format!("Paused: {why}"));
                        n.state = State::Paused;
                    }
                    cast::End::Failed(e) => {
                        n.state = State::Failed(e.clone());
                        self.toast(e, true);
                    }
                }
            }
        }
    }

    pub(crate) fn poll(&mut self) {
        if let Some((_, d)) = self.picker.poll() {
            self.change_folder(d[0].clone());
        }
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Scanned(songs) => self.on_scanned(songs),
                Msg::PlaylistsChanged => self.load_playlists(),
                Msg::CastFound(r) => match r {
                    Ok(found) => {
                        // A remembered device keeps its id; show its current name.
                        if let output::Device::Cast { id, name } = &mut self.settings.device
                            && let Some(d) = found.iter().find(|d| &d.id == id)
                        {
                            name.clone_from(&d.name);
                        }
                        self.casts = found;
                        self.cast_search = CastSearch::Done;
                    }
                    Err(e) => self.cast_search = CastSearch::Failed(e),
                },
                Msg::Cast { run, ev } => self.on_cast(run, ev),
                Msg::PcmOpened { run, result } => {
                    let Some(n) = self.now.as_mut().filter(|n| n.run == run) else { continue };
                    match result {
                        Ok(o) => {
                            let p = o.player;
                            p.set_buffers(None, Some(o.buf.clone()));
                            p.set_b_active(true);
                            p.set_gain_db(n.gain_db);
                            p.seek((n.pos_s * o.buf.rate as f64) as u64);
                            p.play();
                            n.duration_s = o.buf.frames as f64 / o.buf.rate as f64;
                            n.describe = o.describe.clone();
                            n.labels = o.labels.clone();
                            n.state = State::Pcm { player: p, decoded: Decoded { buf: o.buf, device: o.device, labels: o.labels, describe: o.describe } };
                        }
                        Err(e) => {
                            n.state = State::Failed(e.clone());
                            self.toast(e, true);
                        }
                    }
                }
                Msg::BsStarted { run, describe, duration_s } => {
                    if let Some(n) = self.now.as_mut().filter(|n| n.run == run) {
                        n.describe = describe;
                        if duration_s > 0.0 {
                            n.duration_s = duration_s;
                        }
                    }
                }
                Msg::BsEnded { run, result, stopped, evicted } => {
                    let Some(n) = self.now.as_mut().filter(|n| n.run == run) else { continue };
                    if let State::Bitstream { bs } = &n.state {
                        n.pos_s = bs.position_s();
                    }
                    n.run = 0;
                    if evicted {
                        n.note = Some(EVICTED.into());
                    }
                    match result {
                        Ok(()) if !stopped => {
                            n.state = State::Ended;
                            self.advance();
                        }
                        Ok(()) => n.state = State::Paused,
                        Err(e) => {
                            n.state = State::Failed(e.clone());
                            self.toast(e, true);
                        }
                    }
                }
            }
        }
        // End of a PCM render.
        let mut ended = false;
        if let Some(n) = self.now.as_mut()
            && let State::Pcm { player, .. } = &n.state
            && !player.is_playing()
            && player.duration_frames() > 0
            && player.position() >= player.duration_frames()
        {
            n.pos_s = n.duration_s;
            n.state = State::Ended; // drops the player: the device is free again
            ended = true;
        }
        if ended {
            self.advance();
        }
        // Atmosify's live preview took the HDMI output: the player already let go.
        if let Some(n) = self.now.as_mut()
            && matches!(&n.state, State::Pcm { player, .. } if player.evicted())
            && let State::Pcm { player, decoded } = std::mem::replace(&mut n.state, State::Opening)
        {
            n.pos_s = player.position() as f64 / decoded.buf.rate as f64;
            drop(player);
            n.run = 0;
            n.note = Some(EVICTED.into());
            n.state = State::PcmReleased(decoded);
        }
        // Meters (PCM only) with UI-side decay.
        match self.now.as_ref().map(|n| &n.state) {
            Some(State::Pcm { player, .. }) => {
                let m = player.meters();
                self.meters.resize(m.len(), 0.0);
                for (s, v) in self.meters.iter_mut().zip(m) {
                    *s = v.max(*s * 0.86);
                }
            }
            _ => self.meters.iter_mut().for_each(|m| *m *= 0.8),
        }
        let playing = self.now.as_ref().is_some_and(|n| n.playing());
        if playing {
            self.ctx.request_repaint_after(Duration::from_millis(33));
        }
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 12 } else { 6 }));
        if !self.toasts.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(crate) fn keyboard(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (space, enter, up, down, left, right) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
            )
        });
        if space {
            self.toggle_pause();
        }
        if enter
            && let Some(k) = self.selected_in_view()
        {
            self.play_from(self.view(), &k);
        }
        if up || down {
            let songs = self.songs_in(self.view().as_deref());
            let i = self.selected.as_ref().and_then(|k| songs.iter().position(|s| &s.key == k));
            let j = match (i, up) {
                (Some(i), true) => i.saturating_sub(1),
                (Some(i), false) => (i + 1).min(songs.len().saturating_sub(1)),
                (None, _) => 0,
            };
            self.selected = songs.get(j).map(|s| s.key.clone());
        }
        if (left || right)
            && let Some(n) = &self.now
        {
            let t = n.position_s() + if right { 10.0 } else { -10.0 };
            self.seek(t);
        }
    }

    // ── Drawing ─────────────────────────────────────────────────────────────────

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if !self.embedded {
                ui.label(RichText::new("Atmosify Player").size(17.0).strong().color(theme::ACCENT));
                ui.separator();
            }
            if ui.button(format!("📁 {}", tilde(&self.folder()))).on_hover_text("The folder to watch (and its subfolders): the Atmosify folder. Click to change.").clicked() {
                self.pick_folder();
            }
            let n = self.songs.len();
            let txt = if !self.scanned {
                "scanning…".to_string()
            } else {
                format!("watching · {n} song{}{}", if n == 1 { "" } else { "s" }, if self.new_keys.is_empty() { String::new() } else { format!(" · {} new", self.new_keys.len()) })
            };
            ui.label(RichText::new(txt).small().color(theme::MUTED))
                .on_hover_text("Renders appear here as soon as Atmosify finishes them (it writes the .atmosify.json sidecar last)");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("⟳").on_hover_text("Rescan HDMI devices and search the network for Cast devices").clicked() {
                    self.rescan_devices();
                }
                let cur = self.settings.device.label(&self.pcms, self.receiver.as_ref(), &self.casts);
                let mut pick = None;
                egui::ComboBox::from_id_salt("device").selected_text(cur).width(300.0).show_ui(ui, |ui| {
                    let mut opts = vec![Device::Auto];
                    opts.extend(self.pcms.iter().filter(|p| p.eld.is_some()).map(|p| Device::Hdmi(p.hw())));
                    if let Device::Hdmi(hw) = &self.settings.device
                        && !opts.contains(&Device::Hdmi(hw.clone()))
                    {
                        opts.push(Device::Hdmi(hw.clone()));
                    }
                    opts.push(Device::System);
                    for d in opts {
                        let l = d.label(&self.pcms, self.receiver.as_ref(), &self.casts);
                        if ui.selectable_label(self.settings.device == d, l).clicked() {
                            pick = Some(d);
                        }
                    }
                    ui.separator();
                    ui.label(RichText::new("Cast (the file as it is: Atmos stays Atmos)").small().color(theme::MUTED));
                    let mut casts: Vec<Device> = self.casts.iter().map(Device::cast).collect();
                    if self.settings.device.is_cast() && !casts.contains(&self.settings.device) {
                        casts.push(self.settings.device.clone());
                    }
                    for d in casts {
                        let l = d.label(&self.pcms, self.receiver.as_ref(), &self.casts);
                        let found = matches!(&d, Device::Cast { id, .. } if self.casts.iter().any(|c| &c.id == id));
                        let l = if found { l } else { format!("{l} (not found)") };
                        if ui.selectable_label(self.settings.device == d, l).clicked() {
                            pick = Some(d);
                        }
                    }
                    match &self.cast_search {
                        CastSearch::Searching => {
                            ui.label(RichText::new("searching the network…").small().color(theme::MUTED));
                        }
                        CastSearch::Failed(e) => {
                            ui.label(RichText::new(format!("⚠ {e}")).small().color(theme::WARN));
                        }
                        CastSearch::Done if self.casts.is_empty() => {
                            ui.label(RichText::new("no Cast devices found (⟳ searches again)").small().color(theme::MUTED));
                        }
                        CastSearch::Done => {}
                    }
                });
                if let Some(d) = pick {
                    self.set_device(d);
                }
                ui.label(RichText::new("Output").color(theme::MUTED));
            });
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        if self.songs.is_empty() {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(if self.scanned { "No Atmosify renders here yet" } else { "Scanning…" }).size(18.0).color(Color32::from_gray(200)));
                ui.add_space(6.0);
                let folder = self.folder();
                let extra = if folder.is_dir() { "" } else { " (Atmosify creates the folder with the first render)" };
                ui.label(
                    RichText::new(format!(
                        "Atmosify a song with atmosify-gui saving to {}: each finished render shows up here, ready to play{extra}.",
                        tilde(&folder)
                    ))
                    .color(theme::MUTED),
                );
            });
            return;
        }
        let view = self.view();
        let songs = self.songs_in(view.as_deref());
        if let Some(name) = &view {
            self.playlist_header(ui, name, &songs);
            if songs.is_empty() {
                ui.label(RichText::new("No songs in this playlist yet: click ➕ on a song in All songs to add it.").color(theme::MUTED));
            }
        }
        // Oldest first, newest at the bottom (the play order): stay at the bottom as songs arrive.
        egui::ScrollArea::vertical().id_salt(("songs", &view)).auto_shrink([false, false]).stick_to_bottom(view.is_none()).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (i, s) in songs.iter().enumerate() {
                self.song_row(ui, s, i, view.as_deref());
            }
            if let Some(name) = &view {
                self.missing_songs(ui, name);
            }
        });
    }

    /// `view`: the playlist it's listed in (`None`: all songs).
    fn song_row(&mut self, ui: &mut Ui, s: &Song, i: usize, view: Option<&str>) {
        let dev = self.settings.device.clone();
        let hdmi = dev.is_hdmi();
        let immersive = dev.immersive();
        let playing_here = self.now.as_ref().filter(|n| n.key == s.key);
        let selected = self.selected.as_deref() == Some(s.key.as_str());
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::click());
        if self.scroll_to.as_deref() == Some(s.key.as_str()) {
            resp.scroll_to_me(Some(Align::Center));
            self.scroll_to = None;
        }
        let bg = if playing_here.is_some() {
            theme::ACCENT_DIM.gamma_multiply(0.7)
        } else if selected {
            Color32::from_gray(40)
        } else if resp.hovered() {
            Color32::from_gray(32)
        } else if i.is_multiple_of(2) {
            Color32::from_gray(25)
        } else {
            Color32::from_gray(22)
        };
        ui.painter().rect_filled(rect, 6.0, bg);
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 6.0))).layout(Layout::left_to_right(Align::Center)));
        let ui = &mut child;
        let icon = match playing_here.map(|n| n.playing()) {
            Some(true) => "▶",
            Some(false) => "⏸",
            None => " ",
        };
        ui.add_sized([16.0, 20.0], egui::Label::new(RichText::new(icon).color(theme::ACCENT)));
        let mut play_idx: Option<usize> = None;
        let mut remove = false;
        let now_sidecar = playing_here.map(|n| n.render.sidecar.clone());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if view.is_some() {
                remove = ui.button("✖").on_hover_text("Remove from this playlist").clicked();
            }
            ui.menu_button("➕", |ui| self.song_menu(ui, s)).response.on_hover_text("Add to a playlist, or remove from one");
            let pref = s.preferred(immersive);
            for (j, r) in s.renders.iter().enumerate().rev() {
                let now_this = now_sidecar.as_ref() == Some(&r.sidecar);
                let color = if r.is_dolby() {
                    theme::HEIGHT
                } else if r.channels() > 2 {
                    theme::ACCENT
                } else {
                    Color32::from_gray(170)
                };
                let too_many = hdmi && !r.is_dolby() && r.channels() > 8;
                let mut text = RichText::new(r.label()).color(if now_this { Color32::BLACK } else { color });
                if Some(j) == pref {
                    text = text.strong();
                }
                let b = egui::Button::new(text).fill(if now_this { color } else { Color32::from_gray(34) }).stroke(Stroke::new(1.0, color.gamma_multiply(0.6)));
                let resp = ui.add_enabled(!too_many, b).on_hover_ui(|ui| render_details(ui, r, &dev, Some(j) == pref));
                if resp.clicked() {
                    play_idx = Some(j);
                }
            }
            // The title gets what the buttons leave.
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.horizontal(|ui| {
                        let new = self.new_keys.contains(&s.key);
                        let title = egui::Label::new(RichText::new(&s.title).size(15.0).strong()).truncate();
                        ui.scope(|ui| {
                            ui.set_max_width(ui.available_width() - if new { 48.0 } else { 0.0 });
                            ui.add(title);
                        });
                        if new {
                            ui.label(RichText::new(" NEW ").small().strong().color(Color32::BLACK).background_color(theme::ACCENT));
                        }
                    });
                    let newest = s.renders.iter().max_by_key(|r| r.finished);
                    let preset = newest.map(|r| r.info.preset.clone()).filter(|p| !p.is_empty());
                    let mut meta = vec![];
                    if let Some(p) = preset {
                        meta.push(p);
                    }
                    if let Some(d) = s.duration_s() {
                        meta.push(fmt_time(d));
                    }
                    meta.push(ago(s.newest));
                    ui.label(RichText::new(meta.join(" · ")).small().color(theme::MUTED));
                });
            });
        });
        resp.context_menu(|ui| self.song_menu(ui, s));
        let list = view.map(str::to_string);
        if remove && let Some(name) = view {
            self.remove_from_playlist(name, &s.key);
        } else if let Some(j) = play_idx {
            self.play(list, &s.key, j, 0.0, false);
        } else if resp.double_clicked() {
            self.play_from(list, &s.key);
        } else if resp.clicked() {
            self.selected = Some(s.key.clone());
        }
    }

    fn transport(&mut self, ui: &mut Ui) {
        let playing = self.now.as_ref().is_some_and(|n| n.playing());
        let opening = self.now.as_ref().is_some_and(|n| match &n.state {
            State::Opening => true,
            State::Cast { cs } => matches!(cs.phase(), cast::Phase::Starting | cast::Phase::Buffering),
            _ => false,
        });
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("⏮").size(16.0)).min_size(vec2(34.0, 30.0))).on_hover_text("Previous song").clicked() {
                let restart = self.now.as_ref().is_some_and(|n| n.position_s() > 3.0);
                if restart { self.seek(0.0) } else { self.skip(-1) }
            }
            let icon = if playing { "⏸" } else { "▶" };
            if ui
                .add(egui::Button::new(RichText::new(icon).size(20.0).color(Color32::BLACK)).fill(theme::ACCENT).min_size(vec2(46.0, 34.0)).corner_radius(17.0))
                .on_hover_text("Play / pause (Space)")
                .clicked()
            {
                self.toggle_pause();
            }
            if ui.add(egui::Button::new(RichText::new("⏭").size(16.0)).min_size(vec2(34.0, 30.0))).on_hover_text("Next song").clicked() {
                self.skip(1);
            }
            let on = self.settings.shuffle;
            let icon = RichText::new("🔀").size(16.0).color(if on { Color32::BLACK } else { theme::MUTED });
            let mut b = egui::Button::new(icon).min_size(vec2(34.0, 30.0));
            if on {
                b = b.fill(theme::ACCENT);
            }
            let hover = if on { "Shuffle is on: every song once, in random order. Click to play in list order." } else { "Shuffle: play the songs in random order" };
            if ui.add(b).on_hover_text(hover).clicked() {
                self.set_shuffle(!on);
            }
            if opening {
                ui.add(egui::Spinner::new().size(16.0));
            }
            let (pos, dur) = self.now.as_ref().map_or((0.0, 0.0), |n| (self.drag_s.unwrap_or_else(|| n.position_s()), n.duration_s));
            ui.label(RichText::new(fmt_time(pos)).monospace());
            let bar_w = (ui.available_width() - 60.0).max(80.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(bar_w, 18.0), Sense::click_and_drag());
            let p = ui.painter();
            let rail = egui::Rect::from_center_size(rect.center(), vec2(rect.width(), 6.0));
            p.rect_filled(rail, 3.0, Color32::from_gray(48));
            if dur > 0.0 {
                let f = (pos / dur).clamp(0.0, 1.0) as f32;
                let filled = egui::Rect::from_min_max(rail.min, pos2(rail.left() + f * rail.width(), rail.bottom()));
                p.rect_filled(filled, 3.0, theme::ACCENT);
                p.circle_filled(pos2(filled.right(), rail.center().y), if resp.hovered() || resp.dragged() { 7.0 } else { 5.0 }, Color32::WHITE);
                let to_t = |x: f32| (((x - rail.left()) / rail.width()).clamp(0.0, 1.0) as f64) * dur;
                if resp.dragged()
                    && let Some(pp) = resp.interact_pointer_pos()
                {
                    self.drag_s = Some(to_t(pp.x));
                }
                if (resp.drag_stopped() || resp.clicked())
                    && let Some(pp) = resp.interact_pointer_pos()
                {
                    self.drag_s = None;
                    self.seek(to_t(pp.x));
                }
                if let Some(hp) = resp.hover_pos() {
                    resp.on_hover_text_at_pointer(fmt_time(to_t(hp.x)));
                }
            }
            ui.label(RichText::new(fmt_time(dur)).monospace());
        });
        ui.horizontal(|ui| {
            match &self.now {
                Some(n) => {
                    ui.label(RichText::new(&n.title).strong());
                    let col = if n.render.is_dolby() { theme::HEIGHT } else { theme::ACCENT };
                    ui.label(RichText::new(n.render.label()).color(col));
                    let state = match &n.state {
                        State::Opening if n.bitstreamed() => "starting the bitstream…".to_string(),
                        State::Opening => "loading…".to_string(),
                        State::Cast { cs } => match cs.phase() {
                            cast::Phase::Starting => "connecting…".into(),
                            cast::Phase::Buffering => "buffering on the device…".into(),
                            cast::Phase::Paused => "paused".into(),
                            _ => String::new(),
                        },
                        State::Failed(e) => format!("⚠ {e}"),
                        State::Ended => "ended".into(),
                        State::Paused | State::PcmReleased(_) => "paused".into(),
                        _ => String::new(),
                    };
                    if !state.is_empty() {
                        let c = if matches!(n.state, State::Failed(_)) { theme::ERROR } else { theme::MUTED };
                        ui.label(RichText::new(state).small().color(c));
                    }
                }
                None => {
                    ui.label(RichText::new("Nothing playing · double-click a song, or click a version").color(theme::MUTED));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut cont = self.settings.continue_play;
                if ui.checkbox(&mut cont, "Continue").on_hover_text("Play the next song when one ends").changed() {
                    self.settings.continue_play = cont;
                }
                let mut ml = self.settings.match_level;
                let casting = self.settings.device.is_cast();
                if ui
                    .add_enabled(!casting, egui::Checkbox::new(&mut ml, "Match levels"))
                    .on_disabled_hover_text("Not on Cast: the device plays the file as it is (Atmos at its dialnorm, PCM at its own level)")
                    .on_hover_text(
                        "The AVR plays the Atmos files at their dialnorm, about −31 LUFS: much quieter than the PCM renders at the same volume. \
                         On, PCM is turned down to that level (attenuation only), so switching never jumps ~20 dB. Off: bit-perfect PCM.",
                    )
                    .changed()
                {
                    self.set_match_level(ml);
                }
                if let (Some((level, muted)), Some(Now { state: State::Cast { cs }, .. })) = (self.cast_volume, &self.now) {
                    let mut pct = level * 100.0;
                    let r = ui
                        .add(egui::Slider::new(&mut pct, 0.0..=100.0).show_value(true).suffix(" %").integer())
                        .on_hover_text("The Cast device's own volume (a TV passing audio to its AVR may ignore it)");
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        cs.set_volume(pct / 100.0);
                    }
                    ui.label(if muted { "🔇" } else { "🔊" });
                }
            });
        });
        if let Some(n) = &self.now {
            let mut bits = vec![];
            if !n.describe.is_empty() {
                bits.push(n.describe.clone());
            }
            if n.bitstreamed() && n.render.is_atmos() {
                bits.push("expect “Dolby Atmos” on the AVR (any sound mode)".into());
            }
            if n.device.is_cast() && n.render.is_atmos() {
                bits.push("Atmos needs the TV to pass it to the AVR (eARC, audio output Pass-through/Auto): then the AVR shows “Dolby Atmos”".into());
            }
            if n.gain_db < -0.05 {
                bits.push(format!("level match {:+.1} dB", n.gain_db));
            }
            if let Some(h) = n.render.heard_lufs(n.dialnormed()) {
                bits.push(format!("≈ {:.0} LUFS at the speakers", h + n.gain_db));
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(bits.join(" · ")).small().color(theme::MUTED));
                if let Some(note) = &n.note {
                    ui.label(RichText::new(note).small().color(theme::WARN));
                }
            });
            if !self.meters.is_empty() {
                meters(ui, &self.meters, &n.labels);
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some((list, key, idx, jump)) = self.confirm_loud.clone() else { return };
        let casting = self.settings.device.is_cast();
        let mut open = true;
        let mut choice = 0;
        egui::Window::new("Much louder")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                if casting {
                    ui.label(format!("This version plays about {jump:.0} dB louder than what you just heard (a cast file plays as it is)."));
                    ui.label(RichText::new("Turn the volume down first.").small().color(theme::MUTED));
                } else {
                    ui.label(format!("This version plays about {jump:.0} dB louder than what you just heard (Match levels is off)."));
                    ui.label(RichText::new("Turn the AVR down first, or let the Player match the level.").small().color(theme::MUTED));
                }
                ui.horizontal(|ui| {
                    if !casting && ui.button(RichText::new("Match the level and play").strong()).clicked() {
                        choice = 1;
                    }
                    if ui.button("Play anyway").clicked() {
                        choice = 2;
                    }
                });
            });
        match choice {
            1 => {
                self.confirm_loud = None;
                self.settings.match_level = true;
                self.play(list, &key, idx, 0.0, true);
            }
            2 => {
                self.confirm_loud = None;
                self.play(list, &key, idx, 0.0, true);
            }
            _ if !open => self.confirm_loud = None,
            _ => {}
        }
    }

    fn toasts(&self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts")).anchor(Align2::RIGHT_BOTTOM, [-12.0, -110.0]).show(ctx, |ui| {
            for t in &self.toasts {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(RichText::new(&t.text).color(if t.error { theme::ERROR } else { Color32::from_gray(220) }));
                });
            }
        });
    }
}

fn song_keys(songs: &[Song]) -> Vec<&str> {
    songs.iter().map(|s| s.key.as_str()).collect()
}

fn render_details(ui: &mut Ui, r: &Render, dev: &Device, preferred: bool) {
    ui.label(RichText::new(r.label()).strong());
    let hdmi = dev.is_hdmi();
    let how = match (r.is_dolby(), hdmi) {
        _ if dev.is_cast() && r.is_dolby() => "Cast as it is: the TV decodes it, or passes it to its AVR over eARC (Atmos intact)".to_string(),
        _ if dev.is_cast() => format!("{}-ch cast as it is: whether it stays multichannel is up to the device", r.channels().max(2)),
        (true, true) => "Bitstreamed to the AVR, which decodes it (IEC 61937)".to_string(),
        (true, false) => "Decoded to stereo (the 5.1 bed: Atmos needs the AVR)".to_string(),
        (false, true) if r.channels() > 8 => format!("{} channels: too many for HDMI PCM", r.channels()),
        (false, true) => format!("{}-ch PCM over HDMI", r.channels().max(2)),
        (false, false) if r.channels() > 2 => format!("{}-ch, downmixed to stereo", r.channels()),
        (false, false) => "Stereo".to_string(),
    };
    ui.label(how);
    if preferred {
        ui.label(RichText::new("Double-clicking the song plays this one").small().color(theme::MUTED));
    }
    let i = &r.info;
    let mut lines = vec![];
    if !i.preset.is_empty() {
        lines.push(format!("Setting: {}", i.preset));
    }
    if let Some(l) = i.integrated_lufs {
        let tp = i.true_peak_dbtp.map(|t| format!(", {t:.1} dBTP")).unwrap_or_default();
        lines.push(format!("Master: {l:.1} LUFS{tp}"));
    }
    if let Some(h) = r.heard_lufs(dev.immersive()) {
        lines.push(format!("At a fixed AVR volume: ≈ {h:.0} LUFS"));
    }
    if let Some(a) = &i.atmos {
        lines.push(format!("{} · {} kbit/s · {}", a.stream_profile, a.bitrate_kbps, a.coding_mode));
    }
    if let Some(s) = &i.separation {
        lines.push(format!("Stems: {s}"));
    }
    if let Some(p) = &r.probe
        && !p.codec.is_empty()
    {
        lines.push(p.summary());
    }
    lines.push(format!("Finished {}", ago(r.finished)));
    for l in lines {
        ui.label(RichText::new(l).small());
    }
    ui.label(RichText::new(r.media.display().to_string()).small().color(theme::MUTED));
}

fn meters(ui: &mut Ui, levels: &[f32], labels: &[String]) {
    let n = levels.len().max(1);
    let w = (ui.available_width().min(26.0 * n as f32 + 8.0)).max(60.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
    let p = ui.painter_at(rect);
    let cw = rect.width() / n as f32;
    for (i, &v) in levels.iter().enumerate() {
        let db = if v > 1e-6 { 20.0 * v.log10() } else { -90.0 };
        let f = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let x0 = rect.left() + i as f32 * cw + 3.0;
        let bar = egui::Rect::from_min_max(pos2(x0, rect.top()), pos2(x0 + cw - 6.0, rect.bottom() - 12.0));
        p.rect_filled(bar, 2.0, Color32::from_gray(30));
        let fill = egui::Rect::from_min_max(pos2(bar.left(), bar.bottom() - f * bar.height()), bar.max);
        let c = if db > -1.0 { theme::ERROR } else if labels.get(i).is_some_and(|l| l.contains('h') || l.contains('t')) { theme::HEIGHT } else { theme::ACCENT };
        p.rect_filled(fill, 2.0, c);
        if let Some(l) = labels.get(i) {
            p.text(pos2(bar.center().x, rect.bottom()), Align2::CENTER_BOTTOM, l, FontId::proportional(9.5), theme::MUTED);
        }
    }
}

/// Debug hook, as in `atmosify-gui`: `ATMOSIFY_SCREENSHOT=/tmp/p.ppm atmosify-player ~/Music`
/// captures the window once the folder is scanned and probed, then exits. `ATMOSIFY_SHOT_NEW=1`
/// marks every song new; `ATMOSIFY_SHOT_SELECT=1` selects the first; `ATMOSIFY_SHOT_WAIT_NEW=1`
/// waits until a render lands after start-up (the GUI → Player flow); `ATMOSIFY_SHOT_DEVICE=NAME`
/// selects the Cast device NAME once the network search is done (nothing is cast);
/// `ATMOSIFY_SHOT_PLAYLIST=NAME` shows that playlist.
struct Shot {
    path: PathBuf,
    idle: u32,
    requested: bool,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Shot {
    fn tick(&mut self, ctx: &egui::Context, app: &mut PlayerApp) {
        let probed = app.songs.iter().all(|s| s.renders.iter().all(|r| r.probe.is_some()));
        let wait_new = std::env::var("ATMOSIFY_SHOT_WAIT_NEW").is_ok_and(|v| v == "1") && app.new_keys.is_empty();
        let want_cast = std::env::var("ATMOSIFY_SHOT_DEVICE").ok();
        let searching = want_cast.is_some() && matches!(app.cast_search, CastSearch::Searching);
        let busy = !app.scanned || !probed || wait_new || searching;
        self.idle = if busy { 0 } else { self.idle + 1 };
        if self.idle == 2 {
            if std::env::var("ATMOSIFY_SHOT_NEW").is_ok_and(|v| v == "1") {
                app.new_keys = app.songs.iter().map(|s| s.key.clone()).collect();
            }
            if std::env::var("ATMOSIFY_SHOT_SELECT").is_ok_and(|v| v == "1") {
                app.selected = app.songs.first().map(|s| s.key.clone());
            }
            if let Ok(name) = std::env::var("ATMOSIFY_SHOT_PLAYLIST") {
                app.settings.playlist = Some(name);
            }
            if let Some(name) = &want_cast
                && let Some(d) = app.casts.iter().find(|d| d.name.eq_ignore_ascii_case(name))
            {
                app.settings.device = Device::cast(d);
            }
        }
        if self.idle > 20 && !self.requested {
            self.requested = true;
            let (path, done, c2) = (self.path.clone(), self.done.clone(), ctx.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let [w, h] = img.resolution();
                let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
                for p in img.pixels() {
                    out.extend_from_slice(&[p.r(), p.g(), p.b()]);
                }
                if let Err(e) = std::fs::write(&path, out) {
                    eprintln!("screenshot: {e}");
                }
                done.store(true, std::sync::atomic::Ordering::SeqCst);
                c2.request_repaint();
            })));
        }
        if self.done.load(std::sync::atomic::Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint();
    }
}

struct Gui(PlayerApp, Option<Shot>);

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let app = &mut self.0;
        app.poll();
        app.keyboard(&ctx);
        if let Some(s) = &mut self.1 {
            s.tick(&ctx, app);
        }
        app.show(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.1.is_none() {
            self.0.save(storage);
        }
    }

    fn on_exit(&mut self) {
        self.0.on_exit();
    }
}

/// `atmosify-player`: the Library in its own window.
pub(crate) fn run_standalone() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,atmosify=info".into()))
        .init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Atmosify Player")
            .with_app_id("atmosify-player")
            .with_inner_size([1060.0, 680.0])
            .with_min_inner_size([760.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Atmosify Player",
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            let folder = std::env::args_os().nth(1).map(PathBuf::from);
            let app = PlayerApp::new(&cc.egui_ctx, cc.storage, folder);
            let shot = std::env::var_os("ATMOSIFY_SCREENSHOT").map(|p| Shot { path: p.into(), idle: 0, requested: false, done: Default::default() });
            Ok(Box::new(Gui(app, shot)))
        }),
    )
}
