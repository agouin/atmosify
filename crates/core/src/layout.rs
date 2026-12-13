//! Speaker layouts and canonical channel order (DESIGN §11, Appendix A).
//!
//! Every layout has one canonical internal order. Output-specific orders (WAV channel mask,
//! ffmpeg, HDMI/ALSA chmap) are derived per speaker and remapped at write/playback time.
//! Linux naming rule (D14): HDMI front heights are `TFL/TFR` end to end, never ALSA `FLH/FRH`.

use serde::{Deserialize, Serialize};

use crate::geom::{Vec3, xy_to_azimuth, z_to_elevation};

/// One speaker (channel) of a layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Speaker {
    /// Canonical label, e.g. `L`, `Ls`, `Lrh`, `Ltf`.
    pub label: String,
    /// Human name, e.g. "Rear height left".
    pub name: String,
    /// Position in ADM Cartesian coordinates.
    pub pos: Vec3,
    #[serde(default)]
    pub lfe: bool,
    /// ALSA channel-map position name used on the HDMI wire (`FL`, `RLC`, `TFL`, …).
    #[serde(default)]
    pub alsa: Option<String>,
    /// ffmpeg channel name (`FL`, `SL`, `BL`, `TFL`, `WL`, …).
    #[serde(default)]
    pub ffmpeg: Option<String>,
    /// WAVE_FORMAT_EXTENSIBLE channel-mask bit index, if one exists.
    #[serde(default)]
    pub wav_bit: Option<u8>,
    /// High-pass for this speaker (room profile; heights default to ~110 Hz).
    #[serde(default)]
    pub hpf_hz: Option<f32>,
    /// Per-speaker trim (room profile).
    #[serde(default)]
    pub trim_db: f32,
}

impl Speaker {
    pub fn is_height(&self) -> bool {
        self.pos.z > 0.3
    }
    /// Azimuth in degrees, positive = right.
    pub fn azimuth(&self) -> f32 {
        xy_to_azimuth(self.pos.x, self.pos.y)
    }
    pub fn elevation(&self) -> f32 {
        z_to_elevation(self.pos.z)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// Registry id, e.g. `5.1.2-rh`. Lower-case.
    pub id: String,
    /// Display name, e.g. `5.1.2-RH`.
    pub name: String,
    pub speakers: Vec<Speaker>,
    /// Can this layout be sent as LPCM over HDMI (≤ 8 channels, a CEA allocation exists)?
    #[serde(default)]
    pub hdmi: bool,
    #[serde(default)]
    pub note: String,
}

struct Cat {
    label: &'static str,
    name: &'static str,
    pos: [f32; 3],
    alsa: Option<&'static str>,
    ffmpeg: Option<&'static str>,
    wav_bit: Option<u8>,
}

// WAV mask bits: FL 0, FR 1, FC 2, LFE 3, BL 4, BR 5, FLC 6, FRC 7, BC 8, SL 9, SR 10,
// TC 11, TFL 12, TFC 13, TFR 14, TBL 15, TBC 16, TBR 17.
const CATALOG: &[Cat] = &[
    Cat { label: "L", name: "Front left", pos: [-1.0, 1.0, 0.0], alsa: Some("FL"), ffmpeg: Some("FL"), wav_bit: Some(0) },
    Cat { label: "R", name: "Front right", pos: [1.0, 1.0, 0.0], alsa: Some("FR"), ffmpeg: Some("FR"), wav_bit: Some(1) },
    Cat { label: "C", name: "Center", pos: [0.0, 1.0, 0.0], alsa: Some("FC"), ffmpeg: Some("FC"), wav_bit: Some(2) },
    Cat { label: "LFE", name: "LFE", pos: [0.0, 1.0, 0.0], alsa: Some("LFE"), ffmpeg: Some("LFE"), wav_bit: Some(3) },
    // 5.x surrounds (±110°). On HDMI they are CEA RL/RR; in files ffmpeg's side pair (5.1(side)).
    Cat { label: "Ls", name: "Surround left", pos: [-1.0, -0.45, 0.0], alsa: Some("RL"), ffmpeg: Some("SL"), wav_bit: Some(9) },
    Cat { label: "Rs", name: "Surround right", pos: [1.0, -0.45, 0.0], alsa: Some("RR"), ffmpeg: Some("SR"), wav_bit: Some(10) },
    // 7.x side and rear surrounds.
    Cat { label: "Lss", name: "Side surround left", pos: [-1.0, 0.0, 0.0], alsa: Some("RL"), ffmpeg: Some("SL"), wav_bit: Some(9) },
    Cat { label: "Rss", name: "Side surround right", pos: [1.0, 0.0, 0.0], alsa: Some("RR"), ffmpeg: Some("SR"), wav_bit: Some(10) },
    Cat { label: "Lrs", name: "Rear surround left", pos: [-1.0, -1.0, 0.0], alsa: Some("RLC"), ffmpeg: Some("BL"), wav_bit: Some(4) },
    Cat { label: "Rrs", name: "Rear surround right", pos: [1.0, -1.0, 0.0], alsa: Some("RRC"), ffmpeg: Some("BR"), wav_bit: Some(5) },
    Cat { label: "Lw", name: "Wide left", pos: [-1.0, 0.5, 0.0], alsa: Some("FLW"), ffmpeg: Some("WL"), wav_bit: None },
    Cat { label: "Rw", name: "Wide right", pos: [1.0, 0.5, 0.0], alsa: Some("FRW"), ffmpeg: Some("WR"), wav_bit: None },
    // Ceiling heights (Dolby top front / middle / rear).
    Cat { label: "Ltf", name: "Top front left", pos: [-1.0, 0.5, 1.0], alsa: Some("TFL"), ffmpeg: Some("TFL"), wav_bit: Some(12) },
    Cat { label: "Rtf", name: "Top front right", pos: [1.0, 0.5, 1.0], alsa: Some("TFR"), ffmpeg: Some("TFR"), wav_bit: Some(14) },
    Cat { label: "Ltm", name: "Top middle left", pos: [-1.0, 0.0, 1.0], alsa: None, ffmpeg: Some("TSL"), wav_bit: None },
    Cat { label: "Rtm", name: "Top middle right", pos: [1.0, 0.0, 1.0], alsa: None, ffmpeg: Some("TSR"), wav_bit: None },
    Cat { label: "Ltr", name: "Top rear left", pos: [-1.0, -0.5, 1.0], alsa: Some("TRL"), ffmpeg: Some("TBL"), wav_bit: Some(15) },
    Cat { label: "Rtr", name: "Top rear right", pos: [1.0, -0.5, 1.0], alsa: Some("TRR"), ffmpeg: Some("TBR"), wav_bit: Some(17) },
    // Wall-mounted heights (the living room). Front heights are CEA FLH/FRH = ALSA TFL/TFR.
    Cat { label: "Lfh", name: "Front height left", pos: [-1.0, 1.0, 0.7], alsa: Some("TFL"), ffmpeg: Some("TFL"), wav_bit: Some(12) },
    Cat { label: "Rfh", name: "Front height right", pos: [1.0, 1.0, 0.7], alsa: Some("TFR"), ffmpeg: Some("TFR"), wav_bit: Some(14) },
    // Rear heights carried as 7.1 backs (5.1.2-RH): RLC/RRC on HDMI, BL/BR in files.
    Cat { label: "Lrh", name: "Rear height left", pos: [-1.0, -1.0, 0.7], alsa: Some("RLC"), ffmpeg: Some("BL"), wav_bit: Some(4) },
    Cat { label: "Rrh", name: "Rear height right", pos: [1.0, -1.0, 0.7], alsa: Some("RRC"), ffmpeg: Some("BR"), wav_bit: Some(5) },
];

fn speaker(label: &str) -> Speaker {
    let c = CATALOG.iter().find(|c| c.label == label).unwrap_or_else(|| panic!("unknown speaker {label}"));
    Speaker {
        label: c.label.into(),
        name: c.name.into(),
        pos: c.pos.into(),
        lfe: c.label == "LFE",
        alsa: c.alsa.map(Into::into),
        ffmpeg: c.ffmpeg.map(Into::into),
        wav_bit: c.wav_bit,
        hpf_hz: None,
        trim_db: 0.0,
    }
}

struct Def {
    id: &'static str,
    name: &'static str,
    labels: &'static [&'static str],
    hdmi: bool,
    note: &'static str,
}

const DEFS: &[Def] = &[
    Def { id: "2.0", name: "2.0", labels: &["L", "R"], hdmi: true, note: "Stereo" },
    Def { id: "3.1", name: "3.1", labels: &["L", "R", "C", "LFE"], hdmi: false, note: "" },
    Def { id: "5.1", name: "5.1", labels: &["L", "R", "C", "LFE", "Ls", "Rs"], hdmi: true, note: "CEA 0x0B" },
    Def { id: "7.1", name: "7.1", labels: &["L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs"], hdmi: true, note: "CEA 0x13" },
    Def {
        id: "5.1.2-rh",
        name: "5.1.2-RH",
        labels: &["L", "R", "C", "LFE", "Ls", "Rs", "Lrh", "Rrh"],
        hdmi: true,
        note: "Live on the RX-V6A: plain 7.1 PCM (CA 0x13); the backs drive the rear-height 500SAs in Straight",
    },
    Def {
        id: "5.1.2-fh",
        name: "5.1.2-FH",
        labels: &["L", "R", "C", "LFE", "Ls", "Rs", "Lfh", "Rfh"],
        hdmi: true,
        note: "CA 0x2F (TFL/TFR). Rejected by the RX-V6A over PCM (→ 2.0); reach it via an Atmos bitstream",
    },
    Def { id: "5.1.2", name: "5.1.2", labels: &["L", "R", "C", "LFE", "Ls", "Rs", "Ltm", "Rtm"], hdmi: false, note: "Top-middle heights" },
    Def {
        id: "5.1.4",
        name: "5.1.4",
        labels: &["L", "R", "C", "LFE", "Ls", "Rs", "Ltf", "Rtf", "Ltr", "Rtr"],
        hdmi: false,
        note: "The MediaConvert Atmos feed (CODING_MODE_5_1_4); the RX-A6A target",
    },
    Def { id: "7.1.2", name: "7.1.2", labels: &["L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Ltm", "Rtm"], hdmi: false, note: "" },
    Def {
        id: "7.1.4",
        name: "7.1.4",
        labels: &["L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Ltf", "Rtf", "Ltr", "Rtr"],
        hdmi: false,
        note: "",
    },
    Def {
        id: "9.1.4",
        name: "9.1.4",
        labels: &["L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Lw", "Rw", "Ltf", "Rtf", "Ltr", "Rtr"],
        hdmi: false,
        note: "",
    },
    Def {
        id: "9.1.6",
        name: "9.1.6",
        labels: &["L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Lw", "Rw", "Ltf", "Rtf", "Ltm", "Rtm", "Ltr", "Rtr"],
        hdmi: false,
        note: "Wides and top-middles have no WAV mask bit: sidecar/ADM/IAMF label them",
    },
];

impl Layout {
    pub fn builtin_ids() -> Vec<&'static str> {
        DEFS.iter().map(|d| d.id).collect()
    }

    pub fn all_builtin() -> Vec<Layout> {
        DEFS.iter().map(Self::from_def).collect()
    }

    /// Look up a built-in layout by id (case-insensitive; `5.1.2-RH` == `5.1.2-rh`).
    pub fn builtin(id: &str) -> Option<Layout> {
        let id = id.to_ascii_lowercase();
        DEFS.iter().find(|d| d.id == id).map(Self::from_def)
    }

    fn from_def(d: &Def) -> Layout {
        Layout {
            id: d.id.into(),
            name: d.name.into(),
            speakers: d.labels.iter().map(|l| speaker(l)).collect(),
            hdmi: d.hdmi,
            note: d.note.into(),
        }
    }

    pub fn channels(&self) -> usize {
        self.speakers.len()
    }

    pub fn index_of(&self, label: &str) -> Option<usize> {
        self.speakers.iter().position(|s| s.label == label)
    }

    pub fn lfe_index(&self) -> Option<usize> {
        self.speakers.iter().position(|s| s.lfe)
    }

    pub fn has_heights(&self) -> bool {
        self.speakers.iter().any(|s| s.is_height())
    }

    /// ALSA chmap to set on the HDMI PCM, in canonical order (D8, D14).
    pub fn alsa_chmap(&self) -> Option<Vec<String>> {
        if !self.hdmi {
            return None;
        }
        self.speakers.iter().map(|s| s.alsa.clone()).collect()
    }

    /// File channel order for a WAV channel mask: (canonical index per file channel, mask).
    /// `None` if some speaker has no mask bit (then write canonical order, mask 0, plus sidecar).
    pub fn wav_order(&self) -> Option<(Vec<usize>, u32)> {
        let mut bits: Vec<(u8, usize)> = Vec::with_capacity(self.channels());
        for (i, s) in self.speakers.iter().enumerate() {
            bits.push((s.wav_bit?, i));
        }
        bits.sort();
        if bits.windows(2).any(|w| w[0].0 == w[1].0) {
            return None;
        }
        let mask = bits.iter().fold(0u32, |m, (b, _)| m | (1 << b));
        Some((bits.into_iter().map(|(_, i)| i).collect(), mask))
    }

    /// ffmpeg channel names in canonical order.
    pub fn ffmpeg_names(&self) -> Vec<String> {
        self.speakers.iter().map(|s| s.ffmpeg.clone().unwrap_or_else(|| s.label.clone())).collect()
    }

    /// Speaker indices excluding LFE.
    pub fn main_indices(&self) -> Vec<usize> {
        (0..self.channels()).filter(|&i| !self.speakers[i].lfe).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rh_is_plain_71_on_the_wire() {
        let l = Layout::builtin("5.1.2-RH").unwrap();
        assert_eq!(l.alsa_chmap().unwrap(), ["FL", "FR", "FC", "LFE", "RL", "RR", "RLC", "RRC"]);
        let (order, mask) = l.wav_order().unwrap();
        assert_eq!(mask, 0x63F); // ffmpeg/WAV 7.1
        // file order FL FR FC LFE BL BR SL SR → canonical L R C LFE Lrh Rrh Ls Rs
        assert_eq!(order, [0, 1, 2, 3, 6, 7, 4, 5]);
    }

    #[test]
    fn fh_uses_tfl_not_flh() {
        let l = Layout::builtin("5.1.2-fh").unwrap();
        let map = l.alsa_chmap().unwrap();
        assert_eq!(&map[6..], ["TFL", "TFR"]);
    }

    #[test]
    fn wide_layouts_have_no_mask() {
        assert!(Layout::builtin("9.1.6").unwrap().wav_order().is_none());
        let (_, m) = Layout::builtin("7.1.4").unwrap().wav_order().unwrap();
        assert_eq!(m, 0x2D63F);
    }
}
