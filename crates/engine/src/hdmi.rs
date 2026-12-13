//! HDMI receiver detection (DESIGN §11.1): find the HDMI PCM whose ELD is valid and advertises
//! 8-channel LPCM. On this PC that is `hw:1,7` ("HDMI 1", monitor name `S90H` passed through
//! by the RX-V6A, speaker allocation 0x5f = plain 7.1).

use std::ffi::CString;
use std::fs;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Eld {
    pub monitor: String,
    pub speaker_alloc: u8,
    /// Max LPCM channels from the short audio descriptors (0 if none).
    pub lpcm_max_ch: u8,
    pub formats: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HdmiPcm {
    pub card: u32,
    pub device: u32,
    pub card_id: String,
    pub pcm_id: String,
    pub eld: Option<Eld>,
}

impl HdmiPcm {
    pub fn hw(&self) -> String {
        format!("hw:{},{}", self.card, self.device)
    }

    pub fn monitor(&self) -> Option<&str> {
        self.eld.as_ref().map(|e| e.monitor.as_str())
    }

    pub fn describe(&self) -> String {
        match &self.eld {
            Some(e) => format!(
                "{} {} [{}] · {}-ch LPCM · speakers 0x{:02x} ({})",
                self.hw(),
                self.pcm_id,
                e.monitor,
                e.lpcm_max_ch,
                e.speaker_alloc,
                speakers_text(e.speaker_alloc)
            ),
            None => format!("{} {} (no monitor)", self.hw(), self.pcm_id),
        }
    }
}

pub fn speakers_text(a: u8) -> String {
    let names = ["FL/FR", "LFE", "FC", "RL/RR", "RC", "FLC/FRC", "RLC/RRC"];
    names.iter().enumerate().filter(|(i, _)| a & (1 << i) != 0).map(|(_, n)| *n).collect::<Vec<_>>().join(" ")
}

const CODING: [&str; 16] = ["?", "LPCM", "AC-3", "MPEG1", "MP3", "MPEG2", "AAC", "DTS", "ATRAC", "DSD", "DD+", "DTS-HD", "TrueHD", "DST", "WMA Pro", "ext"];

/// Parse a CEA-861 ELD (HDA baseline block).
pub fn parse_eld(b: &[u8]) -> Option<Eld> {
    if b.len() < 20 || b.iter().take(24).all(|&x| x == 0) {
        return None;
    }
    let base = 4;
    let mnl = (b[base] & 0x1f) as usize;
    let sad_count = (b[base + 1] >> 4) as usize;
    let speaker_alloc = b[base + 3];
    let name_start = base + 16;
    let monitor = String::from_utf8_lossy(b.get(name_start..name_start + mnl)?).trim_end_matches('\0').to_string();
    let mut lpcm_max_ch = 0;
    let mut formats = vec![];
    for i in 0..sad_count {
        let o = name_start + mnl + i * 3;
        let Some(sad) = b.get(o..o + 3) else { break };
        let code = ((sad[0] >> 3) & 0x0f) as usize;
        let ch = (sad[0] & 0x07) + 1;
        if code == 1 {
            lpcm_max_ch = lpcm_max_ch.max(ch);
        }
        formats.push(format!("{} {}ch", CODING[code], ch));
    }
    Some(Eld { monitor, speaker_alloc, lpcm_max_ch, formats })
}

fn read_eld(card: u32, device: u32) -> Option<Eld> {
    use alsa::ctl::{Ctl, ElemId, ElemIface, ElemType, ElemValue};
    let ctl = Ctl::new(&format!("hw:{card}"), false).ok()?;
    let mut id = ElemId::new(ElemIface::PCM);
    id.set_device(device);
    id.set_name(&CString::new("ELD").ok()?);
    let mut v = ElemValue::new(ElemType::Bytes).ok()?;
    v.set_id(&id);
    ctl.elem_read(&mut v).ok()?;
    parse_eld(v.get_bytes()?)
}

/// All HDMI playback PCMs on the system, with their ELDs.
pub fn list() -> Vec<HdmiPcm> {
    let mut out = vec![];
    let Ok(rd) = fs::read_dir("/proc/asound") else { return out };
    let mut cards: Vec<u32> = rd.flatten().filter_map(|e| e.file_name().to_str()?.strip_prefix("card")?.parse().ok()).collect();
    cards.sort();
    for card in cards {
        let dir = format!("/proc/asound/card{card}");
        let card_id = fs::read_to_string(format!("{dir}/id")).unwrap_or_default().trim().to_string();
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut devs: Vec<u32> = rd
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.strip_prefix("pcm")?.strip_suffix('p')?.parse().ok())
            .collect();
        devs.sort();
        for device in devs {
            let info = fs::read_to_string(format!("{dir}/pcm{device}p/info")).unwrap_or_default();
            let pcm_id = info.lines().find_map(|l| l.strip_prefix("id: ")).unwrap_or_default().to_string();
            if !pcm_id.contains("HDMI") {
                continue;
            }
            out.push(HdmiPcm { card, device, card_id: card_id.clone(), pcm_id, eld: read_eld(card, device) });
        }
    }
    out
}

/// The AVR link: a valid ELD with ≥ 8-ch LPCM, preferring `monitor` by name.
pub fn find_receiver(monitor: Option<&str>) -> Option<HdmiPcm> {
    let all = list();
    let ok = |p: &&HdmiPcm| p.eld.as_ref().is_some_and(|e| e.lpcm_max_ch >= 8);
    if let Some(m) = monitor
        && let Some(p) = all.iter().filter(ok).find(|p| p.monitor().is_some_and(|n| n.eq_ignore_ascii_case(m))) {
            return Some(p.clone());
        }
    all.iter().find(ok).cloned()
}

/// Resolve a room's live device setting (`auto` or `hw:C,D`).
pub fn resolve_device(setting: &str, monitor: Option<&str>) -> Option<(String, Option<HdmiPcm>)> {
    if setting.eq_ignore_ascii_case("auto") {
        find_receiver(monitor).map(|p| (p.hw(), Some(p)))
    } else {
        let found = list().into_iter().find(|p| p.hw() == setting);
        Some((setting.to_string(), found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_v6a_like_eld() {
        // Header (4) + baseline: MNL=4, 2 SADs, speaker alloc 0x5f, name "S90H".
        let mut b = vec![0x10, 0, 0x08, 0, 0x04, 0x20, 0, 0x5f];
        b.extend([0u8; 12]);
        b.extend(b"S90H");
        b.extend([0x0f, 0x7f, 0x07]); // LPCM, 8 ch
        b.extend([0x15, 0x07, 0x50]); // AC-3, 6 ch
        let e = parse_eld(&b).unwrap();
        assert_eq!(e.monitor, "S90H");
        assert_eq!(e.speaker_alloc, 0x5f);
        assert_eq!(e.lpcm_max_ch, 8);
        assert_eq!(speakers_text(0x5f), "FL/FR LFE FC RL/RR RC RLC/RRC");
    }
}
