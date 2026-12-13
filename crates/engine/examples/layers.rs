//! Debug: per-layer RMS of the decomposition, and per-object contribution for a preset/layout.
//! `cargo run -p atmosify-engine --example layers -- song.flac [preset] [layout]`
use atmosify_core::{Layout, PresetLibrary, RoomProfile};
use atmosify_engine::{Progress, Track, placement, render};

fn db(x: &[f32]) -> f32 {
    20.0 * atmosify_dsp::rms(x).max(1e-9).log10()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let track = Track::load(args[1].as_ref(), &Progress::default())?;
    for (name, l) in &track.layers.layers {
        println!("{name:<8} L {:>7.1} dB  R {:>7.1} dB", db(&l.l), db(&l.r));
    }
    let lib = PresetLibrary::builtin();
    let preset = lib.get(args.get(2).map(String::as_str).unwrap_or("balanced")).unwrap();
    let room = RoomProfile::living_room();
    let layout = room.resolve(&Layout::builtin(args.get(3).map(String::as_str).unwrap_or("5.1.4")).unwrap());
    let ctx = placement::SceneCtx { layout: &layout, rate: track.rate(), len: track.layers.len as u64 };
    let scene = placement::build_scene(&ctx, &preset.resolve(), preset.engine);
    for o in &scene.objects {
        let one = atmosify_core::Scene { rate: scene.rate, len: scene.len, objects: vec![o.clone()] };
        let out = render::render_scene(&one, &track.layers, &layout, None)?;
        let per: Vec<String> = out.iter().zip(&layout.speakers).filter(|(c, _)| db(c) > -100.0).map(|(c, s)| format!("{} {:.1}", s.label, db(c))).collect();
        println!("{:<22} {}", o.name, per.join("  "));
    }
    Ok(())
}
