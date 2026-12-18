//! Director/motion cost on a real song: scene build time, block counts, render time.
//! `cargo run --release -p atmosify-engine --example director -- song.flac max-wow 5.1.2-rh`

use std::time::Instant;

use anyhow::Result;
use atmosify_core::{Layout, PresetLibrary, RoomProfile};
use atmosify_engine::placement::{self, SceneCtx};
use atmosify_engine::separate::Device;
use atmosify_engine::{Progress, SceneEdits, Track, render};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let track = Track::load(std::path::Path::new(&args[1]), &Progress::default())?;
    let preset = PresetLibrary::builtin().get(args.get(2).map_or("max-wow", String::as_str)).unwrap().clone();
    let p = preset.resolve();
    track.separate_for(&p, Device::from_env(), &Progress::default())?;
    let layers = track.layers_for(&p, None)?;
    let layout = RoomProfile::living_room().resolve(&Layout::builtin(args.get(3).map_or("5.1.2-rh", String::as_str)).unwrap());
    let edits = SceneEdits::default();
    let analysis = track.analysis();
    let cues = track.cues(&analysis);
    let mut ctx = SceneCtx::new(&layout, track.rate(), layers.len as u64);
    ctx.stems = layers.stems.as_ref();
    ctx.cues = Some(&cues);
    ctx.accents = &edits.accents;
    ctx.analysis = Some(&analysis);
    for pass in 0..2 {
        let t0 = Instant::now();
        let scene = placement::build_scene(&ctx, &p, preset.engine);
        let t1 = t0.elapsed();
        let blocks: usize = scene.objects.iter().map(|o| o.blocks.len()).sum();
        let moving = scene.objects.iter().filter(|o| o.moves()).count();
        let t2 = Instant::now();
        render::render_scene(&scene, &layers, &layout, None)?;
        println!(
            "pass {pass}: scene {:.0} ms · {} objects, {moving} moving, {blocks} blocks · render {:.0} ms",
            t1.as_secs_f64() * 1e3,
            scene.objects.len(),
            t2.elapsed().as_secs_f64() * 1e3
        );
    }
    if let Some(t) = std::env::var("AT").ok().and_then(|v| v.parse::<f64>().ok()) {
        let scene = placement::build_scene(&ctx, &p, preset.engine);
        let n = (t * track.rate() as f64) as u64;
        for o in scene.objects.iter().filter(|o| o.name.contains('↑') || o.name.contains("→ S")) {
            println!("{:<34} at {t:>5}s: {:+6.1} dB  z {:.2}   first {:+6.1} dB", o.name, o.gain_db_at(n), o.pos_at(n).z, o.first_gain_db());
        }
    }
    let mut q = p.clone();
    q.set("director_depth", atmosify_core::Value::Num(0.0));
    q.set("motion", atmosify_core::Value::Num(0.0));
    let scene = placement::build_scene(&ctx, &q, preset.engine);
    let t2 = Instant::now();
    render::render_scene(&scene, &layers, &layout, None)?;
    println!("static (Director 0, Motion 0): {} objects · render {:.0} ms", scene.objects.len(), t2.elapsed().as_secs_f64() * 1e3);
    Ok(())
}
