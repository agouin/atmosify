//! Atmosify engine (DESIGN §15.1): ingest (ffmpeg), DSP decomposition, the placement engine,
//! rendering, live ALSA playback, Google Cast output, export (including real Atmos via AWS MediaConvert and IEC 61937
//! bitstream playback), QC, test signals and the knob journal.
//! Shared by the `atmosify` CLI, the `atmosify-gui` app and the `atmosify-player`.

pub mod analysis;
pub mod atmos;
pub mod bitstream;
pub mod cast;
pub mod decompose;
pub mod director;
pub mod export;
pub mod handoff;
pub mod hdmi;
pub mod ingest;
pub mod journal;
pub mod library;
pub mod panner;
pub mod placement;
pub mod playback;
pub mod playlists;
pub mod progress;
pub mod qa;
pub mod qc;
pub mod render;
pub mod separate;
pub mod session;
pub mod stems;
pub mod testgen;

pub use progress::Progress;
pub use session::{Rendered, SceneEdits, Target, Track};
