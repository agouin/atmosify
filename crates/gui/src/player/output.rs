//! How the Player plays one render on one device (DESIGN §14.4), on worker threads:
//! - Dolby (Atmos .mp4) on an HDMI receiver: IEC 61937 bitstream, the AVR decodes it.
//! - PCM on an HDMI receiver: the file's channels, with the layout's channel map (5.1.2-RH is
//!   a standard 7.1 file), exclusive and bit-perfect apart from the optional level match.
//! - Anything on the system default device (PipeWire): decoded and downmixed to stereo by
//!   ffmpeg (an Atmos file plays its 5.1 bed).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail};
use atmosify_core::{Layout, RoomProfile};
use atmosify_engine::library::{DOLBY_REFERENCE_LUFS, Render};
use atmosify_engine::playback::{self, OutputDevice, PlayBuf, Player};
use atmosify_engine::{bitstream, handoff, hdmi, ingest};
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

/// Where the Player sends audio.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Device {
    /// The HDMI receiver found by its ELD (8-ch LPCM; the room's monitor name preferred).
    Auto,
    /// A specific HDMI PCM, `hw:C,D`.
    Hdmi(String),
    /// The desktop's default device (PipeWire): a stereo downmix.
    System,
}

impl Device {
    pub fn is_hdmi(&self) -> bool {
        !matches!(self, Device::System)
    }

    /// The ALSA setting the engine resolves (`auto` or `hw:C,D`).
    pub fn setting(&self) -> &str {
        match self {
            Device::Auto => "auto",
            Device::Hdmi(hw) => hw,
            Device::System => "default",
        }
    }

    pub fn label(&self, pcms: &[hdmi::HdmiPcm], receiver: Option<&hdmi::HdmiPcm>) -> String {
        match self {
            Device::Auto => match receiver {
                Some(r) => format!("AVR (auto) · {} on {}", r.monitor().unwrap_or("HDMI"), r.hw()),
                None => "AVR (auto) · none found".into(),
            },
            Device::Hdmi(hw) => match pcms.iter().find(|p| &p.hw() == hw) {
                Some(p) => format!("{} · {}", p.hw(), p.monitor().filter(|m| !m.is_empty()).unwrap_or("no monitor")),
                None => format!("{hw} (not found)"),
            },
            Device::System => "System default (stereo)".into(),
        }
    }
}

/// The level-match gain for `r`: everything plays at Dolby's reference level, which is where the
/// AVR puts the Atmos files (dialnorm). Attenuation only; bitstreams can't be touched (and are
/// already there).
pub fn match_gain_db(r: &Render, bitstreamed: bool) -> f32 {
    if bitstreamed {
        return 0.0;
    }
    r.heard_lufs(false).map_or(0.0, |l| (DOLBY_REFERENCE_LUFS - l).min(0.0))
}

/// Whether `r` is bitstreamed on `dev`.
pub fn bitstreams(r: &Render, dev: &Device) -> bool {
    r.is_dolby() && dev.is_hdmi()
}

/// Messages from the output threads. `run` identifies the start they belong to.
pub enum Msg {
    PcmOpened { run: u64, result: Result<PcmOpen, String> },
    BsStarted { run: u64, describe: String, duration_s: f64 },
    /// `stopped`: by the Player (pause, seek, next) or, with `evicted`, by another app's request.
    BsEnded { run: u64, result: Result<(), String>, stopped: bool, evicted: bool },
    Scanned(Vec<atmosify_engine::library::Song>),
}

pub struct PcmOpen {
    pub player: Player,
    pub buf: Arc<PlayBuf>,
    pub device: OutputDevice,
    pub labels: Vec<String>,
    pub describe: String,
}

/// The decoded audio of a render, ready for a device (kept across a pause that released it).
pub struct Decoded {
    pub buf: Arc<PlayBuf>,
    pub device: OutputDevice,
    pub labels: Vec<String>,
    pub describe: String,
}

/// Layout of a PCM render: the sidecar's (`5.1.2-RH`, `Stereo`, …), else from the channel count.
fn layout_of(r: &Render, channels: u32, room: &RoomProfile) -> Option<Layout> {
    let label = r.label();
    let id = match label.to_ascii_lowercase().as_str() {
        "stereo" | "binaural" => "2.0".to_string(),
        l => l.to_string(),
    };
    Layout::builtin(&id).map(|l| room.resolve(&l)).filter(|l| l.channels() == channels as usize).or_else(|| playback::layout_for_channels(channels, room))
}

/// Decode `r` for `dev` (blocking, ~1 s for an 8-ch FLAC song).
pub fn decode(r: &Render, dev: &Device, room: &RoomProfile) -> Result<Decoded> {
    let probe = ingest::probe(&r.media)?;
    if !dev.is_hdmi() {
        let (x, rate) = ingest::decode_interleaved(&r.media, 2, None, None)?;
        let chans = vec![x.iter().step_by(2).copied().collect::<Vec<f32>>(), x.iter().skip(1).step_by(2).copied().collect()];
        let what = if probe.channels > 2 { format!("{}-ch → stereo downmix", probe.channels) } else { "stereo".into() };
        let what = if r.is_dolby() { format!("{} decoded (bed only, no Atmos) → stereo", probe.codec.to_uppercase()) } else { what };
        return Ok(Decoded {
            buf: Arc::new(PlayBuf::from_planar(&chans, rate)),
            device: OutputDevice::Shared { pcm: "default".into() },
            labels: vec!["L".into(), "R".into()],
            describe: format!("{what} · system default (PipeWire) · {rate} Hz"),
        });
    }
    if r.is_dolby() {
        bail!("internal: a Dolby stream on HDMI is bitstreamed, not decoded");
    }
    let layout = layout_of(r, probe.channels, room).with_context(|| format!("can't play {} channels", probe.channels))?;
    if layout.channels() > 8 {
        bail!("{} channels can't go over HDMI PCM (8 max): use the Atmos (AWS) version", layout.channels());
    }
    let chmap = layout.alsa_chmap().with_context(|| format!("{} can't be sent as HDMI PCM", layout.name))?;
    let (pcm, found) = hdmi::resolve_device(dev.setting(), room.live.monitor_name.as_deref())
        .context("no HDMI receiver found (no HDMI PCM with a valid ELD advertising 8-ch LPCM): is the AVR on?")?;
    if let Some(f) = &found
        && f.eld.is_none()
    {
        bail!("{} has no valid ELD: keep the TV/AVR output enabled (NVIDIA HDMI audio needs a video mode)", f.hw());
    }
    let (x, rate) = ingest::decode_interleaved(&r.media, probe.channels, None, None)?;
    let chans = playback::file_to_canonical(&x, &layout, probe.channels as usize);
    let labels = layout.speakers.iter().map(|s| s.label.clone()).collect();
    let straight = if layout.channels() > 2 { " · keep the AVR in Straight" } else { "" };
    Ok(Decoded {
        buf: Arc::new(PlayBuf::from_planar(&chans, rate)),
        describe: format!("{}-ch PCM {} → {pcm} [{}]{straight}", layout.channels(), layout.name, chmap.join(",")),
        device: OutputDevice::Hw { pcm, chmap },
        labels,
    })
}

/// Decode (unless already decoded) and open the device, asking another Atmosify app to let go
/// of it if needed. Sends [`Msg::PcmOpened`].
pub fn open_pcm(run: u64, r: Render, dev: Device, room: RoomProfile, decoded: Option<Decoded>, tx: Sender<Msg>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let result = (|| -> Result<PcmOpen> {
            let d = match decoded {
                Some(d) => d,
                None => decode(&r, &dev, &room)?,
            };
            let player = handoff::open_with_handoff(|| Player::open(d.device.clone(), d.buf.channels, d.buf.rate))?;
            if matches!(d.device, OutputDevice::Hw { .. }) {
                // Atmosify's live preview may ask for the HDMI output: let go (and pause) then.
                player.release_on_request();
            }
            Ok(PcmOpen { player, buf: d.buf, device: d.device, labels: d.labels, describe: d.describe })
        })()
        .map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::PcmOpened { run, result });
        ctx.request_repaint();
    });
}

/// A running bitstream.
pub struct BsRun {
    pub stop: Arc<AtomicBool>,
    pub pos_ms: Arc<AtomicU64>,
}

/// Stop a bitstream and its handoff watcher.
pub fn stop(bs: &BsRun) {
    bs.stop.store(true, Ordering::Relaxed);
}

impl BsRun {
    pub fn position_s(&self) -> f64 {
        self.pos_ms.load(Ordering::Relaxed) as f64 / 1000.0
    }
}

/// Bitstream `r` from `start_s` to the receiver on `dev`. Waits for `prev` (the previous run,
/// stopping) to release the device first. Sends [`Msg::BsStarted`] and [`Msg::BsEnded`].
#[allow(clippy::too_many_arguments)]
pub fn start_bitstream(
    run: u64,
    path: PathBuf,
    dev: Device,
    room: &RoomProfile,
    start_s: f64,
    prev: Option<JoinHandle<()>>,
    tx: Sender<Msg>,
    ctx: eframe::egui::Context,
) -> (BsRun, JoinHandle<()>) {
    let bs = BsRun { stop: Arc::default(), pos_ms: Arc::new(AtomicU64::new((start_s * 1000.0) as u64)) };
    let (stop, pos) = (bs.stop.clone(), bs.pos_ms.clone());
    let monitor = room.live.monitor_name.clone();
    let h = std::thread::spawn(move || {
        if let Some(p) = prev {
            let _ = p.join();
        }
        let evicted = Arc::new(AtomicBool::new(false));
        let result = (|| -> Result<()> {
            let info = bitstream::prepare(&path, dev.setting(), monitor.as_deref())?;
            let _ = tx.send(Msg::BsStarted { run, describe: info.describe(), duration_s: info.duration_s });
            ctx.request_repaint();
            // Let go of the HDMI output when Atmosify's live preview asks for it.
            handoff::watch(stop.clone(), evicted.clone());
            handoff::open_with_handoff(|| bitstream::play(&info, &path, start_s, &stop, |t| pos.store((t * 1000.0) as u64, Ordering::Relaxed)))
        })()
        .map_err(|e| format!("{e:#}"));
        let stopped = stop.swap(true, Ordering::Relaxed);
        let _ = tx.send(Msg::BsEnded { run, result, stopped, evicted: evicted.load(Ordering::Relaxed) });
        ctx.request_repaint();
    });
    (bs, h)
}
