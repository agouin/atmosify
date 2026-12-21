//! Google Cast output (DESIGN §14.4 "Cast"): the Player sends a render to a Cast device on the
//! network, untouched. The Atmos `.mp4` (DD+JOC) goes as it is, so a TV decodes it or passes it
//! to its AVR over (e)ARC; multichannel FLAC goes as it is too. Nothing is downmixed or
//! transcoded here: what the device does with the stream is its business.
//!
//! - [`discover`]: mDNS through Avahi.
//! - [`serve`]: a token-guarded HTTP server the device fetches the file from.
//! - [`Session`]: one Cast v2 connection (TLS, port 8009) on its own thread. It launches the
//!   Default Media Receiver, LOADs the URL and then follows the media status; play, pause,
//!   seek, volume and stop are commands.

pub mod discover;
pub mod proto;
pub mod serve;

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use serde_json::{Value, json};

pub use discover::{Destination, discover, find};

const NS_CONN: &str = "urn:x-cast:com.google.cast.tp.connection";
const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
/// Google's Default Media Receiver.
const DMR: &str = "CC1AD845";
const SENDER: &str = "sender-atmosify";
const PLATFORM: &str = "receiver-0";

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const PING_EVERY: Duration = Duration::from_secs(5);
const STATUS_EVERY: Duration = Duration::from_secs(2);
/// No message at all for this long (the device pings every 5 s): the connection is dead.
const SILENT_LIMIT: Duration = Duration::from_secs(20);

/// What to cast.
#[derive(Clone, Debug)]
pub struct Media {
    pub path: PathBuf,
    pub title: String,
    /// Shown under the title on the device (the version: `Atmos 5.1.2-FH`, …).
    pub subtitle: String,
}

/// Which device: one just discovered, or one remembered by id (found again over mDNS).
#[derive(Clone, Debug)]
pub enum Lookup {
    Known(Destination),
    Find { id: String, name: String },
}

/// Where a session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Finding the device, connecting, launching the receiver app, loading.
    Starting = 0,
    Buffering = 1,
    Playing = 2,
    Paused = 3,
    Done = 4,
}

impl Phase {
    fn from_u8(v: u8) -> Phase {
        match v {
            1 => Phase::Buffering,
            2 => Phase::Playing,
            3 => Phase::Paused,
            4 => Phase::Done,
            _ => Phase::Starting,
        }
    }
}

/// How a session ended.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// Played to the end.
    Finished,
    /// [`Session::stop`].
    Stopped,
    /// Stopped from elsewhere: the TV's remote, another phone casting, the app closed.
    Interrupted(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The device accepted the media. `describe`: where it plays and where it is served from.
    Started { describe: String, duration_s: Option<f64> },
    /// The device's volume (0–1), on connect and whenever it changes.
    Volume { level: f32, muted: bool },
    Ended(End),
}

enum Cmd {
    Play,
    Pause,
    Seek(f64),
    Volume(f32),
    /// `close`: also stop the media and quit the receiver app; else just let go (the next
    /// session's LOAD replaces the media, without the app restarting in between).
    Stop { close: bool },
}

#[derive(Default)]
struct Shared {
    pos_ms: AtomicU64,
    phase: AtomicU8,
}

/// One cast of one file. Dropping it stops the cast.
pub struct Session {
    cmd: Sender<Cmd>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// Start casting `media` from `start_s` on its own thread. `events` is called from that
    /// thread; the last event is always [`Event::Ended`].
    pub fn start(lookup: Lookup, media: Media, start_s: f64, mut events: impl FnMut(Event) + Send + 'static) -> Session {
        let (tx, rx) = unbounded();
        let shared = Arc::new(Shared { pos_ms: AtomicU64::new((start_s.max(0.0) * 1000.0) as u64), ..Default::default() });
        let sh = shared.clone();
        let thread = std::thread::Builder::new()
            .name("atmosify-cast".into())
            .spawn(move || {
                let end = run(lookup, &media, start_s, &rx, &sh, &mut events).unwrap_or_else(|e| End::Failed(format!("{e:#}")));
                sh.phase.store(Phase::Done as u8, Ordering::Relaxed);
                events(Event::Ended(end));
            })
            .ok();
        Session { cmd: tx, shared, thread }
    }

    pub fn play(&self) {
        let _ = self.cmd.send(Cmd::Play);
    }
    pub fn pause(&self) {
        let _ = self.cmd.send(Cmd::Pause);
    }
    pub fn seek(&self, t: f64) {
        self.shared.pos_ms.store((t.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
        let _ = self.cmd.send(Cmd::Seek(t.max(0.0)));
    }
    /// The device's volume, 0–1.
    pub fn set_volume(&self, level: f32) {
        let _ = self.cmd.send(Cmd::Volume(level.clamp(0.0, 1.0)));
    }
    /// Stop playback and close the receiver app on the device.
    pub fn stop(&self) {
        let _ = self.cmd.send(Cmd::Stop { close: true });
    }

    /// Let go of the device without stopping it: for the next song on the same device, whose
    /// LOAD replaces this one. (Stopping would race the next session's launch.)
    pub fn detach(&self) {
        let _ = self.cmd.send(Cmd::Stop { close: false });
    }

    /// Stop and wait (up to `timeout`) until the device was told: for exiting the process,
    /// which would otherwise take the media server down under a playing device.
    pub fn stop_and_wait(mut self, timeout: Duration) {
        self.stop();
        if let Some(h) = self.thread.take() {
            let t0 = Instant::now();
            while !h.is_finished() && t0.elapsed() < timeout {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    pub fn phase(&self) -> Phase {
        Phase::from_u8(self.shared.phase.load(Ordering::Relaxed))
    }

    pub fn position_s(&self) -> f64 {
        self.shared.pos_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // After stop() or detach() the thread has gone and this goes nowhere.
        let _ = self.cmd.send(Cmd::Stop { close: true });
    }
}

// ── The connection ──────────────────────────────────────────────────────────────────

struct Conn {
    tls: native_tls::TlsStream<TcpStream>,
    framer: proto::Framer,
    next_id: u64,
    last_rx: Instant,
}

impl Conn {
    fn open(d: &Destination) -> Result<Conn> {
        let addr = SocketAddr::new(d.host, d.port);
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).with_context(|| format!("connecting to {}", d.describe()))?;
        tcp.set_read_timeout(Some(Duration::from_secs(8)))?;
        tcp.set_nodelay(true)?;
        // Cast devices present a self-signed certificate (device auth is a separate, optional
        // challenge that senders like this one skip), so the certificate isn't verified.
        let connector = native_tls::TlsConnector::builder().danger_accept_invalid_certs(true).danger_accept_invalid_hostnames(true).build()?;
        let tls = connector.connect(&d.host.to_string(), tcp).map_err(|e| anyhow!("TLS handshake with {}: {e}", d.describe()))?;
        tls.get_ref().set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(Conn { tls, framer: proto::Framer::default(), next_id: 1, last_rx: Instant::now() })
    }

    fn send(&mut self, dest: &str, ns: &str, payload: &Value) -> Result<()> {
        let m = proto::Message::new(SENDER, dest, ns, payload.to_string());
        self.tls.write_all(&m.encode()).context("sending to the cast device")?;
        self.tls.flush()?;
        Ok(())
    }

    /// Send with a fresh `requestId`, returned.
    fn request(&mut self, dest: &str, ns: &str, mut payload: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        payload["requestId"] = json!(id);
        self.send(dest, ns, &payload)?;
        Ok(id)
    }

    /// The next message, waiting up to ~100 ms. Heartbeat pings are answered here.
    fn recv(&mut self) -> Result<Option<(proto::Message, Value)>> {
        loop {
            if let Some(m) = self.framer.pop()? {
                self.last_rx = Instant::now();
                let v: Value = serde_json::from_str(&m.payload).unwrap_or(Value::Null);
                if m.namespace == NS_HEARTBEAT {
                    if v["type"] == "PING" {
                        let src = m.source.clone();
                        self.send(&src, NS_HEARTBEAT, &json!({"type": "PONG"}))?;
                    }
                    continue;
                }
                return Ok(Some((m, v)));
            }
            let mut buf = [0u8; 8192];
            match self.tls.read(&mut buf) {
                Ok(0) => bail!("the device closed the connection"),
                Ok(n) => self.framer.push(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                    if self.last_rx.elapsed() > SILENT_LIMIT {
                        bail!("the device stopped answering");
                    }
                    return Ok(None);
                }
                Err(e) => return Err(e).context("reading from the cast device"),
            }
        }
    }
}

/// The Default Media Receiver's `(transportId, sessionId)` in a RECEIVER_STATUS, if running.
fn dmr_app(v: &Value) -> Option<(String, String)> {
    v["status"]["applications"].as_array()?.iter().find(|a| a["appId"] == DMR).and_then(|a| {
        let t = a["transportId"].as_str()?;
        let s = a["sessionId"].as_str()?;
        Some((t.to_string(), s.to_string()))
    })
}

fn volume_of(v: &Value) -> Option<(f32, bool)> {
    let vol = &v["status"]["volume"];
    Some((vol["level"].as_f64()? as f32, vol["muted"].as_bool().unwrap_or(false)))
}

/// One media status entry (the first; the Default Media Receiver has a single player).
struct MediaState {
    session: Option<i64>,
    content: Option<String>,
    player: String,
    idle_reason: Option<String>,
    time: f64,
    duration: Option<f64>,
}

fn media_state(v: &Value) -> Option<MediaState> {
    let s = v["status"].as_array()?.first()?;
    Some(MediaState {
        session: s["mediaSessionId"].as_i64(),
        content: s["media"]["contentId"].as_str().map(str::to_string),
        player: s["playerState"].as_str().unwrap_or("").to_string(),
        idle_reason: s["idleReason"].as_str().map(str::to_string),
        time: s["currentTime"].as_f64().unwrap_or(0.0),
        duration: s["media"]["duration"].as_f64().filter(|d| *d > 0.0),
    })
}

fn connect(lookup: Lookup) -> Result<(Destination, Conn)> {
    match lookup {
        Lookup::Known(d) => match Conn::open(&d) {
            Ok(c) => Ok((d, c)),
            Err(e) => {
                // The address may have changed (DHCP): look the device up again.
                let again = discover::find(&d.id, &d.name).map_err(|_| e)?;
                let c = Conn::open(&again)?;
                Ok((again, c))
            }
        },
        Lookup::Find { id, name } => {
            let d = discover::find(&id, &name)?;
            let c = Conn::open(&d)?;
            Ok((d, c))
        }
    }
}

fn run(lookup: Lookup, media: &Media, start_s: f64, rx: &Receiver<Cmd>, sh: &Shared, events: &mut dyn FnMut(Event)) -> Result<End> {
    let mime = serve::mime_for(&media.path).with_context(|| format!("{} can't be cast (unknown media type)", media.path.display()))?;
    let published = serve::MediaServer::get()?.publish(&media.path, mime)?;
    if matches!(rx.try_recv(), Ok(Cmd::Stop { .. })) {
        return Ok(End::Stopped);
    }
    let (dest, mut c) = connect(lookup)?;
    let url = published.url_for(dest.host)?;
    tracing::info!("casting {} to {} as {url}", media.path.display(), dest.describe());

    // Launch the Default Media Receiver (reused when it's already running).
    c.send(PLATFORM, NS_CONN, &json!({"type": "CONNECT", "origin": {}}))?;
    c.request(PLATFORM, NS_RECEIVER, json!({"type": "LAUNCH", "appId": DMR}))?;
    let mut pending: Vec<Cmd> = vec![];
    let t0 = Instant::now();
    let (transport, app_session) = loop {
        match rx.try_recv() {
            Ok(Cmd::Stop { .. }) | Err(TryRecvError::Disconnected) => return Ok(End::Stopped),
            Ok(cmd) => pending.push(cmd),
            Err(TryRecvError::Empty) => {}
        }
        if t0.elapsed() > LAUNCH_TIMEOUT {
            bail!("{} didn't start its media receiver within {} s (is it switched on?)", dest.name, LAUNCH_TIMEOUT.as_secs());
        }
        let Some((m, v)) = c.recv()? else { continue };
        if m.namespace != NS_RECEIVER {
            continue;
        }
        match v["type"].as_str() {
            Some("RECEIVER_STATUS") => {
                if let Some((level, muted)) = volume_of(&v) {
                    events(Event::Volume { level, muted });
                }
                if let Some(app) = dmr_app(&v) {
                    break app;
                }
            }
            Some("LAUNCH_ERROR") => bail!("{} refused to launch its media receiver: {}", dest.name, v["reason"].as_str().unwrap_or("no reason given")),
            _ => {}
        }
    };

    // Load the file.
    c.send(&transport, NS_CONN, &json!({"type": "CONNECT", "origin": {}}))?;
    let load_id = c.request(
        &transport,
        NS_MEDIA,
        json!({
            "type": "LOAD",
            "sessionId": app_session,
            "media": {
                "contentId": url,
                "contentUrl": url,
                "streamType": "BUFFERED",
                "contentType": mime,
                "metadata": {"metadataType": 3, "title": media.title, "artist": "Atmosify", "albumName": media.subtitle},
            },
            "autoplay": true,
            "currentTime": start_s.max(0.0),
        }),
    )?;
    let stop_app = |c: &mut Conn, media_session: Option<i64>| {
        if let Some(id) = media_session {
            let _ = c.request(&transport, NS_MEDIA, json!({"type": "STOP", "mediaSessionId": id}));
        }
        let _ = c.request(PLATFORM, NS_RECEIVER, json!({"type": "STOP", "sessionId": app_session}));
        let _ = c.send(&transport, NS_CONN, &json!({"type": "CLOSE"}));
    };
    let t0 = Instant::now();
    let mut st = loop {
        match rx.try_recv() {
            Ok(Cmd::Stop { close }) => {
                if close {
                    stop_app(&mut c, None);
                }
                return Ok(End::Stopped);
            }
            Err(TryRecvError::Disconnected) => {
                stop_app(&mut c, None);
                return Ok(End::Stopped);
            }
            Ok(cmd) => pending.push(cmd),
            Err(TryRecvError::Empty) => {}
        }
        if t0.elapsed() > LOAD_TIMEOUT {
            stop_app(&mut c, None);
            bail!("{} didn't load the media within {} s (can it reach {url}?)", dest.name, LOAD_TIMEOUT.as_secs());
        }
        let Some((m, v)) = c.recv()? else { continue };
        if m.namespace != NS_MEDIA {
            continue;
        }
        match v["type"].as_str() {
            Some("MEDIA_STATUS") => {
                // Ours: the answer to the LOAD, or a status naming our URL (not media that was
                // already playing in the receiver when we connected).
                let answer = v["requestId"].as_u64() == Some(load_id);
                if let Some(s) = media_state(&v).filter(|s| s.session.is_some() && (answer || s.content.as_deref() == Some(url.as_str()))) {
                    if s.player == "IDLE" && s.idle_reason.as_deref() == Some("ERROR") {
                        bail!("{} couldn't play this {mime} file", dest.name);
                    }
                    break s;
                }
            }
            Some(t @ ("LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST" | "INVALID_PLAYER_STATE")) => {
                let why = v["detailedErrorCode"].as_i64().map(|c| format!(" (error {c})")).or_else(|| v["reason"].as_str().map(|r| format!(" ({r})"))).unwrap_or_default();
                stop_app(&mut c, None);
                bail!("{} refused the media: {t}{why}. It may not support {mime} (a TV may need its audio output set to pass-through)", dest.name);
            }
            _ => {}
        }
    };
    let media_session = st.session;
    events(Event::Started {
        describe: format!("Google Cast → {} ({}) · {mime} from {}:{}", dest.name, dest.model, serve::local_ip_for(dest.host)?, serve::MediaServer::get()?.port()),
        duration_s: st.duration,
    });

    // Follow the status; apply commands.
    let mut at = Instant::now();
    let (mut last_ping, mut last_status) = (Instant::now(), Instant::now());
    let mut volume: Option<(f32, bool)> = None;
    // Broadcast statuses often leave `media` out: announce the duration once.
    let mut have_duration = st.duration.is_some();
    let mut cmds: std::collections::VecDeque<Cmd> = pending.into();
    loop {
        // Position and phase for the UI.
        let pos = if st.player == "PLAYING" { st.time + at.elapsed().as_secs_f64() } else { st.time };
        sh.pos_ms.store((pos.max(0.0) * 1000.0) as u64, Ordering::Relaxed);
        let phase = match st.player.as_str() {
            "PLAYING" => Phase::Playing,
            "PAUSED" => Phase::Paused,
            "BUFFERING" | "LOADING" => Phase::Buffering,
            _ => Phase::Starting,
        };
        sh.phase.store(phase as u8, Ordering::Relaxed);

        loop {
            match rx.try_recv() {
                Ok(cmd) => cmds.push_back(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    cmds.push_back(Cmd::Stop { close: true });
                    break;
                }
            }
        }
        while let Some(cmd) = cmds.pop_front() {
            let id = json!(media_session);
            match cmd {
                Cmd::Play => {
                    c.request(&transport, NS_MEDIA, json!({"type": "PLAY", "mediaSessionId": id}))?;
                }
                Cmd::Pause => {
                    c.request(&transport, NS_MEDIA, json!({"type": "PAUSE", "mediaSessionId": id}))?;
                }
                Cmd::Seek(t) => {
                    c.request(&transport, NS_MEDIA, json!({"type": "SEEK", "mediaSessionId": id, "currentTime": t}))?;
                    st.time = t;
                    at = Instant::now();
                }
                Cmd::Volume(l) => {
                    c.request(PLATFORM, NS_RECEIVER, json!({"type": "SET_VOLUME", "volume": {"level": l}}))?;
                }
                Cmd::Stop { close: true } => {
                    stop_app(&mut c, media_session);
                    return Ok(End::Stopped);
                }
                Cmd::Stop { close: false } => {
                    let _ = c.send(&transport, NS_CONN, &json!({"type": "CLOSE"}));
                    return Ok(End::Stopped);
                }
            }
        }
        if last_ping.elapsed() > PING_EVERY {
            c.send(PLATFORM, NS_HEARTBEAT, &json!({"type": "PING"}))?;
            last_ping = Instant::now();
        }
        if last_status.elapsed() > STATUS_EVERY && st.player != "PAUSED" {
            c.request(&transport, NS_MEDIA, json!({"type": "GET_STATUS", "mediaSessionId": json!(media_session)}))?;
            last_status = Instant::now();
        }

        let Some((m, v)) = c.recv().map_err(|e| anyhow!("lost {}: {e:#}", dest.name))? else { continue };
        match (m.namespace.as_str(), v["type"].as_str()) {
            (NS_MEDIA, Some("MEDIA_STATUS")) => {
                let Some(s) = media_state(&v) else {
                    // An empty status: our media is gone without an idle reason.
                    if v["status"].as_array().is_some_and(Vec::is_empty) {
                        return Ok(End::Interrupted(format!("stopped on {}", dest.name)));
                    }
                    continue;
                };
                if s.session.is_some() && s.session != media_session {
                    return Ok(End::Interrupted(format!("something else is playing on {}", dest.name)));
                }
                if s.player == "IDLE" {
                    match s.idle_reason.as_deref() {
                        Some("FINISHED") => return Ok(End::Finished),
                        Some("ERROR") => return Ok(End::Failed(format!("{} stopped with a playback error", dest.name))),
                        Some("INTERRUPTED") => return Ok(End::Interrupted(format!("something else started on {}", dest.name))),
                        Some(_) => return Ok(End::Interrupted(format!("stopped on {}", dest.name))),
                        None => {}
                    }
                }
                if s.duration.is_some() && !have_duration {
                    have_duration = true;
                    events(Event::Started {
                        describe: format!("Google Cast → {} ({}) · {mime}", dest.name, dest.model),
                        duration_s: s.duration,
                    });
                }
                st = s;
                at = Instant::now();
            }
            (NS_RECEIVER, Some("RECEIVER_STATUS")) => {
                if let Some(vm) = volume_of(&v)
                    && volume != Some(vm)
                {
                    volume = Some(vm);
                    events(Event::Volume { level: vm.0, muted: vm.1 });
                }
                // A full status without our app: it was closed (remote, another app, standby).
                if v["status"].is_object() && dmr_app(&v).is_none_or(|(_, s)| s != app_session) {
                    return Ok(End::Interrupted(format!("{} closed the player", dest.name)));
                }
            }
            (NS_CONN, Some("CLOSE")) if m.source == transport => {
                return Ok(End::Interrupted(format!("{} closed the player", dest.name)));
            }
            _ => {}
        }
    }
}

/// Read-only: connect and return the device's receiver status (running apps, volume), without
/// launching or playing anything. For `atmosify cast status`.
pub fn receiver_status(d: &Destination) -> Result<Value> {
    let mut c = Conn::open(d)?;
    c.send(PLATFORM, NS_CONN, &json!({"type": "CONNECT", "origin": {}}))?;
    c.request(PLATFORM, NS_RECEIVER, json!({"type": "GET_STATUS"}))?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        if let Some((m, v)) = c.recv()?
            && m.namespace == NS_RECEIVER
            && v["type"] == "RECEIVER_STATUS"
        {
            let _ = c.send(PLATFORM, NS_CONN, &json!({"type": "CLOSE"}));
            return Ok(v);
        }
    }
    bail!("{} didn't answer GET_STATUS", d.name)
}
