//! Live output (DESIGN §11.1, D8): the ALSA hw device opened directly — exclusive, bit-perfect,
//! no resampling or mixing — with the channel map set by us after `prepare` and verified by
//! reading it back (refuse to play on a mismatch). On the RX-V6A the map is plain 7.1
//! (CA 0x13) carrying 5.1.2-RH; `TFL/TFR` (CA 0x2F) stays available for AVRs that accept it.
//!
//! One audio thread streams from in-memory renders (A original, B immersive). The stream keeps
//! running with digital silence while paused so the AVR stays locked. A/B switches and render
//! swaps crossfade inside the engine (no device reopen). Volume stays on the AVR: the only
//! digital gains are the loudness-matched A/B trim, the true-peak limiter in the render, and the
//! Player's optional level match (`set_gain_db`, attenuation only).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use alsa::pcm::{Access, ChmapPosition, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{Context, Result, anyhow, bail};
use arc_swap::ArcSwapOption;
use atmosify_core::{Layout, RoomProfile};
use atmosify_dsp::XorShift;
use parking_lot::Mutex;

pub const MAX_CH: usize = 16;

/// The output device is held by another program (EBUSY). If that program is another Atmosify
/// app, [`crate::handoff`] asks it to let go.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DeviceBusy(pub String);

/// Whether `e` (or anything in its chain) is a [`DeviceBusy`].
pub fn is_busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<DeviceBusy>().is_some())
}

/// The layout of an exported multichannel file, from its channel count (the room's live
/// layout for 8 channels: on the V6A that is 5.1.2-RH, written as a standard 7.1 file).
pub fn layout_for_channels(channels: u32, room: &RoomProfile) -> Option<Layout> {
    let id = match channels {
        2 => "2.0",
        6 => "5.1",
        8 => room.live.layout.as_str(),
        10 => "5.1.4",
        12 => "7.1.4",
        14 => "9.1.4",
        16 => "9.1.6",
        _ => return None,
    };
    Layout::builtin(id).map(|l| room.resolve(&l))
}

/// Interleaved audio as ffmpeg decodes it (the file's WAV-mask order) → planar, canonical order.
pub fn file_to_canonical(x: &[f32], layout: &Layout, n: usize) -> Vec<Vec<f32>> {
    let frames = x.len() / n.max(1);
    let order = layout.wav_order().map(|(o, _)| o).unwrap_or_else(|| (0..n).collect());
    let mut chans = vec![vec![0f32; frames]; layout.channels()];
    for (file_ch, &canon) in order.iter().enumerate().take(n) {
        if canon >= chans.len() {
            continue;
        }
        for f in 0..frames {
            chans[canon][f] = x[f * n + file_ch];
        }
    }
    chans
}

/// Interleaved audio ready for the device.
#[derive(Debug)]
pub struct PlayBuf {
    pub channels: usize,
    pub rate: u32,
    pub frames: usize,
    pub data: Vec<f32>,
}

impl PlayBuf {
    pub fn from_planar(ch: &[Vec<f32>], rate: u32) -> PlayBuf {
        let channels = ch.len();
        let frames = ch.first().map_or(0, |c| c.len());
        let mut data = vec![0f32; frames * channels];
        for (c, buf) in ch.iter().enumerate() {
            for (i, v) in buf.iter().enumerate() {
                data[i * channels + c] = *v;
            }
        }
        PlayBuf { channels, rate, frames, data }
    }

    #[inline]
    fn at(&self, frame: usize, c: usize) -> f32 {
        if frame < self.frames && c < self.channels { self.data[frame * self.channels + c] } else { 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OutputDevice {
    /// Direct ALSA hw PCM with an explicit channel map (HDMI to the AVR).
    Hw { pcm: String, chmap: Vec<String> },
    /// A shared device (PipeWire's ALSA `default`), for stereo/headphones at the desk.
    Shared { pcm: String },
}

impl OutputDevice {
    pub fn name(&self) -> &str {
        match self {
            OutputDevice::Hw { pcm, .. } | OutputDevice::Shared { pcm } => pcm,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlayerStatus {
    pub description: String,
    pub chmap_readback: Option<String>,
    pub error: Option<String>,
    pub xruns: u32,
}

pub struct Shared {
    a: ArcSwapOption<PlayBuf>,
    b: ArcSwapOption<PlayBuf>,
    pos: AtomicU64,
    playing: AtomicBool,
    use_b: AtomicBool,
    seek: AtomicU64,
    loop_on: AtomicBool,
    loop_a: AtomicU64,
    loop_b: AtomicU64,
    solo: AtomicU32,
    mute: AtomicU32,
    meters: [AtomicU32; MAX_CH],
    /// Linear output gain (f32 bits), smoothed in the audio thread. 1.0 = unity.
    gain: AtomicU32,
    /// Another Atmosify app asked for the device and this player let go (see `release_on_request`).
    evicted: AtomicBool,
    stop: AtomicBool,
    status: Mutex<PlayerStatus>,
}

pub struct Player {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    pub device: OutputDevice,
    pub channels: usize,
    pub rate: u32,
}

pub fn chmap_position(name: &str) -> Option<ChmapPosition> {
    use ChmapPosition as P;
    Some(match name {
        "NA" => P::NA,
        "MONO" => P::Mono,
        "FL" => P::FL,
        "FR" => P::FR,
        "RL" => P::RL,
        "RR" => P::RR,
        "FC" => P::FC,
        "LFE" => P::LFE,
        "SL" => P::SL,
        "SR" => P::SR,
        "RC" => P::RC,
        "FLC" => P::FLC,
        "FRC" => P::FRC,
        "RLC" => P::RLC,
        "RRC" => P::RRC,
        "FLW" => P::FLW,
        "FRW" => P::FRW,
        "TC" => P::TC,
        "TFL" => P::TFL,
        "TFR" => P::TFR,
        "TFC" => P::TFC,
        "TRL" => P::TRL,
        "TRR" => P::TRR,
        "TRC" => P::TRC,
        "TSL" => P::TSL,
        "TSR" => P::TSR,
        // Deliberately absent: FLH/FRH/FCH — not mapped by the kernel's HDMI driver (D14).
        _ => return None,
    })
}

/// Short ALSA name of a channel position (`FL`, `RLC`, `TFL`, …).
pub fn chmap_name(p: ChmapPosition) -> String {
    const NAMES: &[&str] = &[
        "NA", "MONO", "FL", "FR", "RL", "RR", "FC", "LFE", "SL", "SR", "RC", "FLC", "FRC", "RLC", "RRC", "FLW", "FRW", "TC", "TFL",
        "TFR", "TFC", "TRL", "TRR", "TRC", "TSL", "TSR",
    ];
    NAMES.iter().find(|n| chmap_position(n) == Some(p)).map(|n| n.to_string()).unwrap_or_else(|| p.to_string())
}

enum Sample {
    S32,
    F32,
}

fn open_pcm(dev: &OutputDevice, channels: usize, rate: u32) -> Result<(PCM, Sample, usize, String, Option<String>)> {
    let name = dev.name();
    let pcm = PCM::new(name, Direction::Playback, false).map_err(|e| {
        if e.errno() == 16 {
            anyhow::Error::new(DeviceBusy(format!(
                "{name} is busy: another Atmosify app, or PipeWire (an `hdmi-*-extra1` profile selected in Settings → Sound), \
                 or another player holds it. Stop the other player or switch the NVIDIA card's profile back."
            )))
        } else {
            anyhow!("opening {name}: {e}")
        }
    })?;
    let sample;
    let period;
    {
        let hwp = HwParams::any(&pcm).context("hw params")?;
        hwp.set_access(Access::RWInterleaved)?;
        hwp.set_channels(channels as u32).with_context(|| format!("{name} does not accept {channels} channels"))?;
        hwp.set_rate(rate, ValueOr::Nearest).with_context(|| format!("{name} does not accept {rate} Hz"))?;
        sample = match dev {
            OutputDevice::Hw { .. } => {
                hwp.set_format(Format::S32LE).context("S32_LE not supported")?;
                Sample::S32
            }
            OutputDevice::Shared { .. } => {
                if hwp.set_format(Format::FloatLE).is_ok() {
                    Sample::F32
                } else {
                    hwp.set_format(Format::S32LE)?;
                    Sample::S32
                }
            }
        };
        hwp.set_period_size_near(1024, ValueOr::Nearest)?;
        hwp.set_buffer_size_near(4096)?;
        pcm.hw_params(&hwp).context("applying hw params")?;
        period = hwp.get_period_size()? as usize;
    }
    pcm.prepare()?;
    let mut readback = None;
    if let OutputDevice::Hw { chmap, .. } = dev {
        let positions: Vec<ChmapPosition> = chmap
            .iter()
            .map(|n| chmap_position(n).ok_or_else(|| anyhow!("unsupported channel position `{n}`")))
            .collect::<Result<_>>()?;
        if positions.len() != channels {
            bail!("channel map has {} positions for {channels} channels", positions.len());
        }
        let map = alsa::pcm::Chmap::from(&positions[..]);
        pcm.set_chmap(&map).with_context(|| format!("setting channel map {} on {name}", chmap.join(",")))?;
        let back = pcm.get_chmap().context("reading the channel map back")?;
        let back: Vec<ChmapPosition> = Vec::from(&back);
        let text = back.iter().map(|p| chmap_name(*p)).collect::<Vec<_>>().join(",");
        if back != positions {
            bail!("refusing to play: the driver reports channel map [{text}] instead of [{}]", chmap.join(","));
        }
        readback = Some(text);
    }
    let rate_real = pcm.hw_params_current()?.get_rate()?;
    let desc = format!(
        "{name} · {channels} ch · {} · {} Hz · period {period}",
        match sample {
            Sample::S32 => "S32_LE (24-bit)",
            Sample::F32 => "FLOAT_LE",
        },
        rate_real
    );
    Ok((pcm, sample, period, desc, readback))
}

impl Player {
    /// Open `device` and start streaming (silence until buffers are set and play is pressed).
    pub fn open(device: OutputDevice, channels: usize, rate: u32) -> Result<Player> {
        let shared = Arc::new(Shared {
            a: ArcSwapOption::empty(),
            b: ArcSwapOption::empty(),
            pos: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            use_b: AtomicBool::new(true),
            seek: AtomicU64::new(u64::MAX),
            loop_on: AtomicBool::new(false),
            loop_a: AtomicU64::new(0),
            loop_b: AtomicU64::new(0),
            solo: AtomicU32::new(0),
            mute: AtomicU32::new(0),
            meters: Default::default(),
            gain: AtomicU32::new(1f32.to_bits()),
            evicted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            status: Mutex::new(PlayerStatus::default()),
        });
        let (tx, rx) = crossbeam_channel::bounded::<Result<()>>(1);
        let sh = shared.clone();
        let dev = device.clone();
        let thread = std::thread::Builder::new()
            .name("atmosify-audio".into())
            .spawn(move || run(sh, dev, channels, rate, tx))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Player { shared, thread: Some(thread), device, channels, rate }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(anyhow!("timed out opening {}", device.name())),
        }
    }

    pub fn set_buffers(&self, a: Option<Arc<PlayBuf>>, b: Option<Arc<PlayBuf>>) {
        self.shared.a.store(a);
        self.shared.b.store(b);
    }

    /// Replace only B (a re-render): crossfades from the old render at the same position.
    pub fn set_b(&self, b: Option<Arc<PlayBuf>>) {
        self.shared.b.store(b);
    }

    pub fn set_a(&self, a: Option<Arc<PlayBuf>>) {
        self.shared.a.store(a);
    }

    pub fn play(&self) {
        self.shared.playing.store(true, Ordering::Relaxed);
    }
    pub fn pause(&self) {
        self.shared.playing.store(false, Ordering::Relaxed);
    }
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }
    pub fn toggle(&self) {
        self.shared.playing.fetch_xor(true, Ordering::Relaxed);
    }
    pub fn seek(&self, frame: u64) {
        self.shared.seek.store(frame, Ordering::Relaxed);
        self.shared.pos.store(frame, Ordering::Relaxed);
    }
    pub fn position(&self) -> u64 {
        self.shared.pos.load(Ordering::Relaxed)
    }
    pub fn set_b_active(&self, b: bool) {
        self.shared.use_b.store(b, Ordering::Relaxed);
    }
    pub fn b_active(&self) -> bool {
        self.shared.use_b.load(Ordering::Relaxed)
    }
    pub fn set_loop(&self, region: Option<(u64, u64)>) {
        if let Some((a, b)) = region {
            self.shared.loop_a.store(a, Ordering::Relaxed);
            self.shared.loop_b.store(b, Ordering::Relaxed);
        }
        self.shared.loop_on.store(region.is_some(), Ordering::Relaxed);
    }
    pub fn set_solo_mask(&self, m: u32) {
        self.shared.solo.store(m, Ordering::Relaxed);
    }
    pub fn set_mute_mask(&self, m: u32) {
        self.shared.mute.store(m, Ordering::Relaxed);
    }
    /// Let another Atmosify app take the device (DESIGN §14.4): when one asks through
    /// [`crate::handoff`], playback stops and the device is closed, and [`Player::evicted`]
    /// turns true. A watcher thread does this, so it works while the owner's UI is asleep
    /// (a minimised window). For the exclusive HDMI output; PipeWire shares the default device.
    pub fn release_on_request(&self) {
        let sh = self.shared.clone();
        let since = SystemTime::now();
        let spawned = std::thread::Builder::new().name("atmosify-handoff".into()).spawn(move || {
            while !sh.stop.load(Ordering::Relaxed) {
                std::thread::sleep(crate::handoff::POLL);
                if !sh.stop.load(Ordering::Relaxed) && crate::handoff::requested_since(since) {
                    sh.playing.store(false, Ordering::Relaxed);
                    sh.evicted.store(true, Ordering::Relaxed);
                    sh.stop.store(true, Ordering::Relaxed);
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("handoff watcher: {e}");
        }
    }

    /// The device was handed to another Atmosify app: the stream is closed; drop this player
    /// (its position is kept) and open a new one to resume.
    pub fn evicted(&self) -> bool {
        self.shared.evicted.load(Ordering::Relaxed)
    }

    /// Output gain in dB (≤ 0 in practice: the Player's level match), glided over ~50 ms.
    pub fn set_gain_db(&self, db: f32) {
        self.shared.gain.store(10f32.powf(db / 20.0).to_bits(), Ordering::Relaxed);
    }
    /// Peak per channel over the last period (linear).
    pub fn meters(&self) -> Vec<f32> {
        (0..self.channels).map(|c| f32::from_bits(self.shared.meters[c].load(Ordering::Relaxed))).collect()
    }
    pub fn status(&self) -> PlayerStatus {
        self.shared.status.lock().clone()
    }
    pub fn duration_frames(&self) -> u64 {
        self.shared.b.load().as_ref().or(self.shared.a.load().as_ref()).map_or(0, |b| b.frames as u64)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[allow(clippy::needless_range_loop)]
fn run(sh: Arc<Shared>, dev: OutputDevice, channels: usize, rate: u32, ready: crossbeam_channel::Sender<Result<()>>) {
    let (pcm, sample, period, desc, readback) = match open_pcm(&dev, channels, rate) {
        Ok(x) => x,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    {
        let mut st = sh.status.lock();
        st.description = desc;
        st.chmap_readback = readback;
    }
    let _ = ready.send(Ok(()));

    let mut rng = XorShift::new(0xA7);
    let mut out_i = vec![0i32; period * channels];
    let mut out_f = vec![0f32; period * channels];
    let mut x_ab: f32 = if sh.use_b.load(Ordering::Relaxed) { 1.0 } else { 0.0 };
    let ab_step = 1.0 / (0.03 * rate as f32);
    let mut cur_b: Option<Arc<PlayBuf>> = None;
    let mut old_b: Option<Arc<PlayBuf>> = None;
    let mut swap = 1.0f32;
    let swap_step = 1.0 / (0.08 * rate as f32);
    let mut ramp = 1.0f32;
    let ramp_step = 1.0 / (0.01 * rate as f32);
    let mut gain = f32::from_bits(sh.gain.load(Ordering::Relaxed));
    let gain_coef = 1.0 - (-1.0 / (0.015 * rate as f32)).exp();
    let mut pos = sh.pos.load(Ordering::Relaxed) as usize;

    while !sh.stop.load(Ordering::Relaxed) {
        let s = sh.seek.swap(u64::MAX, Ordering::Relaxed);
        if s != u64::MAX {
            pos = s as usize;
            ramp = 0.0;
        }
        let a = sh.a.load_full();
        let b = sh.b.load_full();
        let changed = match (&b, &cur_b) {
            (Some(x), Some(y)) => !Arc::ptr_eq(x, y),
            (None, None) => false,
            _ => true,
        };
        if changed {
            old_b = cur_b.take();
            cur_b = b.clone();
            swap = if old_b.is_some() && cur_b.is_some() { 0.0 } else { 1.0 };
        }
        let playing = sh.playing.load(Ordering::Relaxed);
        let target = if sh.use_b.load(Ordering::Relaxed) { 1.0 } else { 0.0 };
        let (solo, mute) = (sh.solo.load(Ordering::Relaxed), sh.mute.load(Ordering::Relaxed));
        let (lo, la, lb) = (sh.loop_on.load(Ordering::Relaxed), sh.loop_a.load(Ordering::Relaxed) as usize, sh.loop_b.load(Ordering::Relaxed) as usize);
        let frames = cur_b.as_ref().or(a.as_ref()).map_or(0, |x| x.frames);
        let gain_target = f32::from_bits(sh.gain.load(Ordering::Relaxed));
        let mut peaks = [0f32; MAX_CH];
        for f in 0..period {
            let active = playing && pos < frames;
            gain += (gain_target - gain) * gain_coef;
            for c in 0..channels {
                let mut v = 0.0;
                if active {
                    let av = a.as_ref().map_or(0.0, |x| x.at(pos, c));
                    let mut bv = cur_b.as_ref().map_or(0.0, |x| x.at(pos, c));
                    if swap < 1.0 {
                        let ov = old_b.as_ref().map_or(0.0, |x| x.at(pos, c));
                        bv = ov + (bv - ov) * swap;
                    }
                    v = (av + (bv - av) * x_ab) * ramp * gain;
                }
                let bit = 1u32 << c;
                if (solo != 0 && solo & bit == 0) || mute & bit != 0 {
                    v = 0.0;
                }
                peaks[c] = peaks[c].max(v.abs());
                let i = f * channels + c;
                match sample {
                    Sample::F32 => out_f[i] = v,
                    Sample::S32 => {
                        // 24 significant bits with TPDF dither (the HDMI wire carries 24).
                        let q = (v.clamp(-1.0, 1.0) * 8_388_607.0 + if v != 0.0 { rng.tpdf() } else { 0.0 }).round();
                        out_i[i] = (q.clamp(-8_388_608.0, 8_388_607.0) as i32) << 8;
                    }
                }
            }
            if active {
                pos += 1;
                if lo && lb > la && pos >= lb {
                    pos = la;
                    ramp = 0.0;
                }
                x_ab += (target - x_ab).clamp(-ab_step, ab_step);
                swap = (swap + swap_step).min(1.0);
                ramp = (ramp + ramp_step).min(1.0);
            }
        }
        if playing && pos >= frames && frames > 0 {
            sh.playing.store(false, Ordering::Relaxed);
        }
        if swap >= 1.0 {
            old_b = None;
        }
        if s == u64::MAX || sh.seek.load(Ordering::Relaxed) == u64::MAX {
            sh.pos.store(pos as u64, Ordering::Relaxed);
        }
        for (c, p) in peaks.iter().enumerate().take(channels) {
            sh.meters[c].store(p.to_bits(), Ordering::Relaxed);
        }
        let res = match sample {
            Sample::S32 => pcm.io_i32().and_then(|io| io.writei(&out_i)),
            Sample::F32 => pcm.io_f32().and_then(|io| io.writei(&out_f)),
        };
        if let Err(e) = res {
            sh.status.lock().xruns += 1;
            if let Err(e2) = pcm.try_recover(e, true) {
                sh.status.lock().error = Some(format!("audio device error: {e2}"));
                break;
            }
        }
    }
    let _ = pcm.drop();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An exported 5.1.2-RH file (WAV mask order, as ffmpeg decodes it) maps back onto the
    /// canonical speakers: what the Player sends to the AVR with the layout's channel map.
    #[test]
    fn exported_files_map_back_to_their_speakers() {
        let room = RoomProfile::living_room();
        let layout = layout_for_channels(8, &room).unwrap();
        assert_eq!(layout.name, room.live_layout().name);
        let frames = 4800;
        let canon: Vec<Vec<f32>> = (0..8).map(|c| vec![(c as f32 + 1.0) / 10.0; frames]).collect();
        let (order, mask) = layout.wav_order().unwrap();
        let file: Vec<&[f32]> = order.iter().map(|&i| canon[i].as_slice()).collect();
        let dir = std::env::temp_dir().join(format!("atmosify-pb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x [5.1.2-RH].wav");
        crate::export::write_wav_with(&path, &file, 48_000, crate::export::Bits::F32, mask, None).unwrap();
        let (x, rate) = crate::ingest::decode_interleaved(&path, 8, None, None).unwrap();
        assert_eq!(rate, 48_000);
        let back = file_to_canonical(&x, &layout, 8);
        for (c, ch) in back.iter().enumerate() {
            assert!((ch[100] - (c as f32 + 1.0) / 10.0).abs() < 1e-6, "{}: {}", layout.speakers[c].label, ch[100]);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn busy_is_recognised_through_context() {
        let e = anyhow::Error::new(DeviceBusy("hw:1,7 is busy".into())).context("opening the AVR");
        assert!(is_busy(&e));
        assert!(!is_busy(&anyhow!("no such device")));
    }
}
