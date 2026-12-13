//! Live output (DESIGN §11.1, D8): the ALSA hw device opened directly — exclusive, bit-perfect,
//! no resampling or mixing — with the channel map set by us after `prepare` and verified by
//! reading it back (refuse to play on a mismatch). On the RX-V6A the map is plain 7.1
//! (CA 0x13) carrying 5.1.2-RH; `TFL/TFR` (CA 0x2F) stays available for AVRs that accept it.
//!
//! One audio thread streams from in-memory renders (A original, B immersive). The stream keeps
//! running with digital silence while paused so the AVR stays locked. A/B switches and render
//! swaps crossfade inside the engine (no device reopen). Volume stays on the AVR: the only
//! digital gains are the loudness-matched A/B trim and the true-peak limiter in the render.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use alsa::pcm::{Access, ChmapPosition, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{Context, Result, anyhow, bail};
use arc_swap::ArcSwapOption;
use atmosify_dsp::XorShift;
use parking_lot::Mutex;

pub const MAX_CH: usize = 16;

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
            anyhow!(
                "{name} is busy. PipeWire probably holds it (an `hdmi-*-extra1` profile is selected in Settings → Sound), \
                 or another player is using it. Switch the NVIDIA card's profile back or stop the other player."
            )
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
        let mut peaks = [0f32; MAX_CH];
        for f in 0..period {
            let active = playing && pos < frames;
            for c in 0..channels {
                let mut v = 0.0;
                if active {
                    let av = a.as_ref().map_or(0.0, |x| x.at(pos, c));
                    let mut bv = cur_b.as_ref().map_or(0.0, |x| x.at(pos, c));
                    if swap < 1.0 {
                        let ov = old_b.as_ref().map_or(0.0, |x| x.at(pos, c));
                        bv = ov + (bv - ov) * swap;
                    }
                    v = (av + (bv - av) * x_ab) * ramp;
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
