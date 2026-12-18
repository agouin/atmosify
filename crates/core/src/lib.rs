//! Atmosify core types (DESIGN §15.2): layouts, room profiles, the parameter schema,
//! presets and Character anchors, the scene model, analysis and project files.
//!
//! No audio processing lives here; see `atmosify-dsp` and `atmosify-engine`.

pub mod accents;
pub mod analysis;
pub mod director;
pub mod geom;
pub mod layout;
pub mod overrides;
pub mod params;
pub mod presets;
pub mod project;
pub mod room;
pub mod scene;

pub use geom::Vec3;
pub use layout::{Layout, Speaker};
pub use accents::Accent;
pub use analysis::{Analysis, Section, SectionLabel};
pub use director::{DirectorRules, MotionKind};
pub use overrides::{LayerOverride, Overrides};
pub use params::{CURRENT_PHASE, Group, Kind, ParamDef, ParamSchema, ParamValues, Unit, Value};
pub use presets::{CharacterAnchors, EngineKind, Preset, PresetLibrary};
pub use room::RoomProfile;
pub use scene::{AudioObject, LayerRef, ObjectBlock, ObjectFx, Role, Scene};

pub const APP_NAME: &str = "Atmosify";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Internal project rate (D2).
pub const PROJECT_RATE: u32 = 48_000;
