//! Atmosify engine (DESIGN §15.1): ingest (ffmpeg), DSP decomposition, the placement engine,
//! rendering, live ALSA playback, export, QC, test signals and the knob journal.
//! Shared by the `atmosify` CLI and the `atmosify-gui` app.

pub mod decompose;
pub mod export;
pub mod hdmi;
pub mod ingest;
pub mod journal;
pub mod panner;
pub mod placement;
pub mod playback;
pub mod progress;
pub mod qa;
pub mod qc;
pub mod render;
pub mod session;
pub mod testgen;

pub use progress::Progress;
pub use session::{Rendered, Target, Track};
