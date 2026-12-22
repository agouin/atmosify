//! `atmosify-player`: the Atmosify GUI's Library tab in its own window (DESIGN §14.4).
//!
//! Usage: `atmosify-player [folder]` (default: the last folder, else `~/Music/atmosify`)

#[allow(dead_code)]
#[path = "../theme.rs"]
mod theme;

#[path = "../picker.rs"]
mod picker;

#[allow(dead_code)]
#[path = "mod.rs"]
mod player;

fn main() -> eframe::Result {
    player::run_standalone()
}
