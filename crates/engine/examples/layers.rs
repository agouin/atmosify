//! Debug: per-layer RMS of the decomposition, and per-object contribution for a preset/layout.
//! `cargo run --release -p atmosify-engine --example layers -- song.flac [preset] [layout] [--stems]`
//! With `--stems` the song is separated (or loaded from the stem cache) first.
use atmosify_core::{Layout, PresetLibrary, RoomProfile};
use atmosify_engine::placement::{self, SceneCtx};
use atmosify_engine::separate::Device;
use atmosify_engine::{Progress, SceneEdits, Track, render};

fn db(x: &[f32]) -> f32 {
    20.0 * atmosify_dsp::rms(x).max(1e-9).log10()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().filter(|a| a != "--stems").collect();
    let want_stems = std::env::args().any(|a| a == "--stems");
    let track = Track::load(args[1].as_ref(), &Progress::default())?;
    let lib = PresetLibrary::builtin();
    let preset = lib.get(args.get(2).map(String::as_str).unwrap_or("balanced")).unwrap();
    let p = preset.resolve();
    if want_stems {
        match track.separate_for(&p, Device::from_env(), &Progress::default())? {
            Some(d) => println!("stems: {} ({}), raw residual {:.1} dB", d.plan.describe(), d.device, d.residual_db),
            None => println!("no separation model installed"),
        }
    }
    let layers = track.layers_for(&p, None)?;
    for (name, l) in &layers.layers {
        println!("{name:<14} L {:>7.1} dB  R {:>7.1} dB", db(&l.l), db(&l.r));
    }
    let room = RoomProfile::living_room();
    let layout = room.resolve(&Layout::builtin(args.get(3).map(String::as_str).unwrap_or("5.1.4")).unwrap());
    let edits = SceneEdits::default();
    let analysis = track.analysis();
    let cues = track.cues(&analysis);
    let mut ctx = SceneCtx::new(&layout, track.rate(), layers.len as u64);
    ctx.stems = layers.stems.as_ref();
    ctx.cues = Some(&cues);
    ctx.accents = &edits.accents;
    ctx.analysis = Some(&analysis);
    let scene = placement::build_scene(&ctx, &p, preset.engine);
    for o in &scene.objects {
        let one = atmosify_core::Scene { rate: scene.rate, len: scene.len, objects: vec![o.clone()] };
        let out = render::render_scene(&one, &layers, &layout, None)?;
        let per: Vec<String> = out.iter().zip(&layout.speakers).filter(|(c, _)| db(c) > -100.0).map(|(c, s)| format!("{} {:.1}", s.label, db(c))).collect();
        println!("{:<34} {}", o.name, per.join("  "));
    }
    Ok(())
}
