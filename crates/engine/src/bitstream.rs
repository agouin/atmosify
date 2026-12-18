//! IEC 61937 passthrough (DESIGN §4.1 path B, §13.3 playback): AC-3, E-AC-3 (including the
//! Dolby Atmos DD+JOC files MediaConvert makes) and TrueHD go over HDMI untouched, and the AVR
//! decodes and renders them itself. ffmpeg's `spdif` muxer packs the bursts; they are written to
//! the receiver's `hdmi:` PCM with the IEC 60958 "non-audio" channel status, exactly as
//! `tools/dd-check.sh play` does (verified on the RX-V6A: "Dolby Atmos", front heights lit).

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{Context, Result, anyhow, bail};

use crate::playback::DeviceBusy;
use crate::{hdmi, ingest};

/// How a codec travels as IEC 61937 over HDMI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Burst {
    /// PCM frame rate of the carrier.
    pub rate: u32,
    pub channels: u32,
    /// IEC 60958 channel-status byte 3 (sampling frequency code).
    pub aes3: u8,
}

/// `None` for codecs that are decoded to PCM instead.
pub fn burst_for(codec: &str) -> Option<Burst> {
    match codec {
        "ac3" => Some(Burst { rate: 48_000, channels: 2, aes3: 0x02 }),
        // IEC 61937-3: E-AC-3 runs at 4× the audio rate.
        "eac3" => Some(Burst { rate: 192_000, channels: 2, aes3: 0x0e }),
        // IEC 61937-9 MAT in HBR mode: 8 ch × 192 kHz.
        "truehd" => Some(Burst { rate: 192_000, channels: 8, aes3: 0x09 }),
        _ => None,
    }
}

/// The receiver's `hdmi:CARD=…,DEV=…` alias: alsa-lib's HDMI PCM, which sets the IEC 60958
/// channel status we pass. `device` is `auto`, `hw:C,D`, or an `hdmi:` alias already.
pub fn hdmi_alias(device: &str, monitor: Option<&str>) -> Result<String> {
    if device.starts_with("hdmi:") {
        return Ok(device.split(",AES").next().unwrap_or(device).to_string());
    }
    let (hw, found) = hdmi::resolve_device(device, monitor).context("no HDMI receiver found (valid ELD with 8-ch LPCM); pass --device hw:C,D")?;
    let pcm = found.with_context(|| format!("{hw} is not an HDMI PCM"))?;
    let prefix = format!("hdmi:CARD={},", pcm.card_id);
    // alsa-lib names each HDMI alias after the monitor on that link (the ELD name).
    if let Some(m) = pcm.monitor().filter(|m| !m.is_empty())
        && let Ok(hints) = alsa::device_name::HintIter::new_str(None, "pcm")
    {
        for h in hints {
            if let (Some(name), Some(desc)) = (&h.name, &h.desc)
                && name.starts_with(&prefix)
                && desc.contains(m)
            {
                return Ok(name.clone());
            }
        }
    }
    // Fallback: the aliases number the card's HDMI PCMs in device order.
    let ord = hdmi::list().iter().filter(|p| p.card == pcm.card).position(|p| p.device == pcm.device).context("HDMI PCM not listed")?;
    Ok(format!("{prefix}DEV={ord}"))
}

/// What is being bitstreamed.
#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub codec: String,
    pub profile: String,
    pub duration_s: f64,
    pub pcm: String,
    pub burst: Burst,
}

impl StreamInfo {
    pub fn describe(&self) -> String {
        format!(
            "{}{} · {} ({} ch × {} Hz IEC 61937, non-audio)",
            self.codec,
            if self.profile.is_empty() { String::new() } else { format!(" ({})", self.profile) },
            self.pcm,
            self.burst.channels,
            self.burst.rate
        )
    }
}

/// Inspect `path` and resolve the device without opening it.
pub fn prepare(path: &Path, device: &str, monitor: Option<&str>) -> Result<StreamInfo> {
    let probe = ingest::probe(path)?;
    let burst = burst_for(&probe.codec).with_context(|| format!("{} can't be bitstreamed (AC-3, E-AC-3 or TrueHD only)", probe.codec))?;
    Ok(StreamInfo { codec: probe.codec.clone(), profile: probe.profile.unwrap_or_default(), duration_s: probe.duration_s, pcm: hdmi_alias(device, monitor)?, burst })
}

/// Bitstream the first audio track of `path` from `start_s` until it ends or `stop` is set.
/// `tick` gets the playback position in seconds. A short run of IEC 61937 stuffing (zeros) goes
/// first so the AVR's HDMI receiver has locked to the new carrier before the first burst.
/// Seeking (and resuming after a pause) is a new call with a later `start_s`: ffmpeg starts at
/// the codec frame at or before it.
pub fn play(info: &StreamInfo, path: &Path, start_s: f64, stop: &AtomicBool, mut tick: impl FnMut(f64)) -> Result<()> {
    let b = info.burst;
    let name = format!("{},AES0=0x06,AES1=0x82,AES2=0x00,AES3=0x{:02x}", info.pcm, b.aes3);
    let pcm = PCM::new(&name, Direction::Playback, false).map_err(|e| {
        if e.errno() == 16 {
            anyhow::Error::new(DeviceBusy(format!("{} is busy (another Atmosify app, PipeWire or another player holds it)", info.pcm)))
        } else {
            anyhow!("opening {name}: {e}")
        }
    })?;
    {
        let hwp = HwParams::any(&pcm).context("hw params")?;
        hwp.set_access(Access::RWInterleaved)?;
        hwp.set_format(Format::S16LE).context("S16_LE not supported")?;
        hwp.set_channels(b.channels).with_context(|| format!("{} does not accept {} channels", info.pcm, b.channels))?;
        hwp.set_rate(b.rate, ValueOr::Nearest).with_context(|| format!("{} does not accept {} Hz", info.pcm, b.rate))?;
        hwp.set_buffer_time_near(200_000, ValueOr::Nearest)?;
        pcm.hw_params(&hwp).context("applying hw params")?;
    }
    let real = pcm.hw_params_current()?.get_rate()?;
    if real != b.rate {
        bail!("{} runs at {real} Hz, not the {} Hz this bitstream needs", info.pcm, b.rate);
    }
    let start_s = start_s.max(0.0);
    let mut ff = Command::new("ffmpeg");
    ff.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if start_s > 0.0 {
        ff.args(["-ss", &format!("{start_s:.3}")]);
    }
    let mut ff = ff
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-c", "copy", "-f", "spdif", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running ffmpeg (spdif muxer)")?;
    let mut src = ff.stdout.take().unwrap();
    let io = pcm.io_i16()?;
    let ch = b.channels as usize;
    let period = 4096usize;
    let mut bytes = vec![0u8; period * ch * 2];
    let mut samples = vec![0i16; period * ch];
    let write = |s: &[i16]| -> Result<()> {
        let mut off = 0;
        while off < s.len() {
            match io.writei(&s[off..]) {
                Ok(n) => off += n * ch,
                Err(e) => pcm.try_recover(e, true).context("ALSA write")?,
            }
        }
        Ok(())
    };
    let lead = b.rate as usize / 2;
    for _ in 0..lead.div_ceil(period) {
        write(&samples)?;
    }
    let mut frames = 0u64;
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        let mut got = 0;
        while got < bytes.len() {
            match src.read(&mut bytes[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => return Err(e.into()),
            }
        }
        if got == 0 {
            let _ = pcm.drain();
            break Ok(());
        }
        let n = got.div_ceil(ch * 2) * ch;
        bytes[got..n * 2].fill(0);
        for (i, s) in samples[..n].iter_mut().enumerate() {
            *s = i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]);
        }
        if let Err(e) = write(&samples[..n]) {
            break Err(e);
        }
        frames += (n / ch) as u64;
        tick(start_s + frames as f64 / b.rate as f64);
    };
    let _ = pcm.drop();
    if stop.load(Ordering::Relaxed) || result.is_err() {
        let _ = ff.kill();
    }
    let out = ff.wait_with_output()?;
    result?;
    if !stop.load(Ordering::Relaxed) && !out.status.success() {
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carriers_match_dd_check() {
        assert_eq!(burst_for("eac3"), Some(Burst { rate: 192_000, channels: 2, aes3: 0x0e }));
        assert_eq!(burst_for("truehd").unwrap().channels, 8);
        assert!(burst_for("flac").is_none());
        assert_eq!(hdmi_alias("hdmi:CARD=NVidia,DEV=1,AES0=0x06", None).unwrap(), "hdmi:CARD=NVidia,DEV=1");
    }
}
