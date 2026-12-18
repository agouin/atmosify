//! `~/.config/atmosify/shop.toml`: where downloads are watched, where sources are filed and
//! renders go, and what a new arrival is rendered as (docs/shop-design.md §4.9).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use atmosify_core::RoomProfile;
use atmosify_engine::separate::Device;
use serde::{Deserialize, Serialize};

/// Where the shop keeps its config and state. `ATMOSIFY_SHOP_HOME=DIR` moves both into `DIR`
/// (tests, trial runs): `DIR/shop.toml` and `DIR/state/`.
#[derive(Clone, Debug)]
pub struct Home {
    pub config: PathBuf,
    pub state: PathBuf,
}

impl Home {
    pub fn locate() -> Result<Home> {
        if let Some(d) = std::env::var_os("ATMOSIFY_SHOP_HOME") {
            let d = PathBuf::from(d);
            return Ok(Home { config: d.join("shop.toml"), state: d.join("state") });
        }
        let config = atmosify_engine::ingest::config_dir().context("no config directory")?.join("shop.toml");
        let state = atmosify_engine::ingest::data_dir().context("no data directory")?.join("shop");
        Ok(Home { config, state })
    }

    pub fn at(dir: &Path) -> Home {
        Home { config: dir.join("shop.toml"), state: dir.join("state") }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.state.join(name)
    }

    pub fn staging(&self) -> PathBuf {
        self.state.join("staging")
    }
}

/// What happens to a download once it is filed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InboxAction {
    /// Move it into the library (a packed WAV is deleted once its FLAC verifies).
    #[default]
    Move,
    /// Leave the download where it is and file a copy.
    Copy,
}

/// What a new arrival is rendered as: Simple mode's *Make* (§14.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Make {
    /// Real Dolby Atmos via AWS MediaConvert: the room's Atmos feed (5.1.2-FH in the living room).
    #[default]
    Atmos,
    /// The room's live layout as lossless FLAC (5.1.2-RH).
    Pcm,
    Both,
}

impl Make {
    /// Export target ids, as Simple mode's `SimpleOutput::targets`.
    pub fn targets(self, room: &RoomProfile) -> Vec<String> {
        let pcm = room.live.layout.to_ascii_lowercase();
        match self {
            Make::Atmos => vec!["atmos".into()],
            Make::Pcm => vec![pcm],
            Make::Both => vec!["atmos".into(), pcm],
        }
    }

    pub fn uses_atmos(self) -> bool {
        self != Make::Pcm
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RenderCfg {
    /// Render every new arrival (off: only file it; `atmosify inbox render` later).
    pub auto: bool,
    pub make: Make,
    /// Faithful ↔ Wow, 0…1 (0 Max Faithful · 0.5 Balanced · 1 Max Wow), as Simple mode's slider.
    pub slider: f32,
    /// Where stem separation runs: auto (CUDA when there is room on the GPU), cpu, cuda.
    pub device: String,
    /// Room profile TOML; empty = the built-in living room.
    pub room: Option<PathBuf>,
}

impl Default for RenderCfg {
    fn default() -> Self {
        RenderCfg { auto: true, make: Make::Atmos, slider: 1.0, device: "auto".into(), room: None }
    }
}

impl RenderCfg {
    pub fn device(&self) -> Device {
        match self.device.to_ascii_lowercase().as_str() {
            "cpu" => Device::Cpu,
            "cuda" | "gpu" => Device::Cuda,
            _ => Device::Auto,
        }
    }

    pub fn room(&self) -> Result<RoomProfile> {
        match &self.room {
            Some(p) => RoomProfile::load(&expand(p)).map_err(|e| anyhow::anyhow!("room profile {}: {e}", p.display())),
            None => Ok(RoomProfile::living_room()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShopConfig {
    /// Folders watched for new downloads (top level only; files older than the first run are
    /// never touched).
    pub inbox: Vec<PathBuf>,
    /// Where sources are filed: `<library_dir>/<Album Artist>/<Album>/<NN> <Title>.flac`.
    pub library_dir: PathBuf,
    /// Where renders go: the GUI's Atmosify folder, which the Player watches.
    pub renders_dir: PathBuf,
    pub inbox_action: InboxAction,
    /// Pack 16/24-bit WAV and AIFF into FLAC (bit-exact, checked) and tag it.
    pub pack_wav: bool,
    /// Lossless files shorter than this are left alone (samples, sound effects).
    pub min_duration_s: f64,
    /// Real-Atmos encodes stop for the month at this estimated AWS spend.
    pub aws_monthly_cap_usd: f64,
    pub poll_ms: u64,
    /// A download counts as finished once its size and mtime hold this long.
    pub settle_ms: u64,
    /// Desktop notifications (`notify-send`).
    pub notify: bool,
    pub render: RenderCfg,
}

impl Default for ShopConfig {
    fn default() -> Self {
        let music = music_dir();
        ShopConfig {
            inbox: vec![download_dir()],
            library_dir: music.clone(),
            renders_dir: music.join("atmosify"),
            inbox_action: InboxAction::Move,
            pack_wav: true,
            min_duration_s: 60.0,
            aws_monthly_cap_usd: 5.0,
            poll_ms: 2000,
            settle_ms: 2000,
            notify: true,
            render: RenderCfg::default(),
        }
    }
}

impl ShopConfig {
    /// Load the config, writing the commented default the first time.
    pub fn load_or_init(home: &Home) -> Result<ShopConfig> {
        if !home.config.exists() {
            if let Some(d) = home.config.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&home.config, template()).with_context(|| format!("writing {}", home.config.display()))?;
        }
        Self::load(&home.config)
    }

    pub fn load(path: &Path) -> Result<ShopConfig> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut c: ShopConfig = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        c.inbox = c.inbox.iter().map(|p| expand(p)).collect();
        c.library_dir = expand(&c.library_dir);
        c.renders_dir = expand(&c.renders_dir);
        c.render.slider = c.render.slider.clamp(0.0, 1.0);
        Ok(c)
    }
}

/// `~/…` → the home directory.
pub fn expand(p: &Path) -> PathBuf {
    match p.strip_prefix("~") {
        Ok(rest) => home_dir().join(rest),
        Err(_) => p.to_path_buf(),
    }
}

/// The home directory → `~/…`, for messages and the config template.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home_dir()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

fn home_dir() -> PathBuf {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from("/"))
}

/// The XDG music folder (`~/Music`), as the GUI's `default_music_dir`.
pub fn music_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|u| u.audio_dir().map(Path::to_path_buf).unwrap_or_else(|| u.home_dir().join("Music")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The XDG download folder (`~/Downloads`).
pub fn download_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|u| u.download_dir().map(Path::to_path_buf).unwrap_or_else(|| u.home_dir().join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The first-run config: the defaults, written out with comments.
pub fn template() -> String {
    let d = ShopConfig::default();
    let q = |p: &Path| toml::Value::String(tilde(p)).to_string();
    format!(
        r#"# Atmosify shop (docs/shop-design.md): the Downloads inbox, the source library and what new
# arrivals are rendered as. `atmosify inbox status` shows what is in effect.

# Folders watched for new downloads. Top level only; files that were already there the first
# time the inbox ran are never touched.
inbox = [{inbox}]

# Lossless downloads are filed here as <Album Artist>/<Album>/<NN> <Title>.flac
library_dir = {library}
# Renders go here: the GUI's Atmosify folder, which the Player watches.
renders_dir = {renders}

inbox_action = "move"        # move | copy (leave the download where it is)
pack_wav = true              # 16/24-bit WAV/AIFF → FLAC, checked bit-exact, then tagged
min_duration_s = 60          # shorter lossless files are left alone
aws_monthly_cap_usd = 5.0    # real-Atmos encodes pause for the month past this estimate
poll_ms = 2000
settle_ms = 2000             # a download is finished once size and mtime hold this long
notify = true                # desktop notifications

[render]
auto = true                  # render every arrival (false: file only)
make = "atmos"               # atmos (real Dolby Atmos via AWS, 5.1.2-FH) | pcm (5.1.2-RH FLAC) | both
slider = 1.0                 # Faithful ↔ Wow: 0 Max Faithful · 0.5 Balanced · 1 Max Wow
device = "auto"              # stem separation: auto | cpu | cuda
# room = "~/.config/atmosify/rooms/living-room.toml"   # default: the built-in living room
"#,
        inbox = d.inbox.iter().map(|p| q(p)).collect::<Vec<_>>().join(", "),
        library = q(&d.library_dir),
        renders = q(&d.renders_dir),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_to_the_defaults() {
        let c: ShopConfig = toml::from_str(&template()).unwrap();
        let d = ShopConfig::default();
        assert_eq!(c.inbox.iter().map(|p| expand(p)).collect::<Vec<_>>(), d.inbox);
        assert_eq!(expand(&c.library_dir), d.library_dir);
        assert_eq!(expand(&c.renders_dir), d.renders_dir);
        assert_eq!(c.render, d.render);
        assert_eq!((c.pack_wav, c.min_duration_s, c.aws_monthly_cap_usd), (d.pack_wav, d.min_duration_s, d.aws_monthly_cap_usd));
    }

    #[test]
    fn tilde_round_trips() {
        let p = home_dir().join("Music/atmosify");
        assert_eq!(tilde(&p), "~/Music/atmosify");
        assert_eq!(expand(Path::new(&tilde(&p))), p);
        assert_eq!(expand(Path::new("/abs/path")), PathBuf::from("/abs/path"));
    }

    #[test]
    fn make_targets_follow_the_room() {
        let room = RoomProfile::living_room();
        assert_eq!(Make::Atmos.targets(&room), vec!["atmos"]);
        assert_eq!(Make::Both.targets(&room).len(), 2);
        assert!(!Make::Pcm.uses_atmos());
    }
}
