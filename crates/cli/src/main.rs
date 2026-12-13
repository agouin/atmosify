//! `atmosify`: the command-line front end (DESIGN §15.6). Same engine as the GUI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use atmosify_core::{EngineKind, Layout, ParamSchema, ParamValues, PresetLibrary, RoomProfile};
use atmosify_engine::export::{self, Bits, ExportOptions, FileFormat};
use atmosify_engine::playback::{OutputDevice, PlayBuf, Player};
use atmosify_engine::{Progress, Target, Track, hdmi, ingest, qc, session, testgen};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "atmosify", version, about = "Stereo → immersive (5.1.2-RH live, 7.1.4, 9.1.6, binaural…)")]
struct Cli {
    /// Room profile TOML (default: the built-in living-room-v6a).
    #[arg(long, global = true)]
    room: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args, Clone)]
struct Knobs {
    /// Preset id or name (balanced, max-faithful, max-wow, room-fill, stage, …).
    #[arg(long, default_value = "balanced")]
    preset: String,
    /// Override a knob: --set immersion=0.6 --set center=focused --set height_level=-2dB
    #[arg(long = "set", value_name = "KNOB=VALUE")]
    set: Vec<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Probe a file and run source QA.
    Info {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Render to one or more layouts and write files.
    Render {
        file: PathBuf,
        #[command(flatten)]
        knobs: Knobs,
        /// Comma-separated: 5.1.2-rh,7.1.4,9.1.6,binaural,stereo …
        #[arg(long, default_value = "5.1.2-rh,stereo")]
        layouts: String,
        #[arg(long, default_value = "flac")]
        format: String,
        #[arg(long, default_value_t = 24)]
        bits: u8,
        #[arg(long, default_value = ".")]
        out: PathBuf,
    },
    /// Render live to the room (or play an already-rendered multichannel file).
    Play {
        file: PathBuf,
        #[command(flatten)]
        knobs: Knobs,
        /// auto (HDMI receiver), hw:C,D, or default (PipeWire, stereo).
        #[arg(long, default_value = "auto")]
        device: String,
        /// Play the original (A) instead of the immersive render (B).
        #[arg(long)]
        original: bool,
        /// Start position in seconds.
        #[arg(long, default_value_t = 0.0)]
        start: f64,
    },
    /// Generate (or play) speaker test signals.
    Testgen {
        #[arg(long, default_value = "5.1.2-rh")]
        layout: String,
        /// channel-id | fly-around
        #[arg(long, default_value = "channel-id")]
        kind: String,
        #[arg(long, default_value_t = -20.0)]
        level: f32,
        /// Write to this WAV instead of playing.
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value = "auto")]
        device: String,
    },
    /// QC report for rendered files.
    Qc { files: Vec<PathBuf> },
    /// Null test: Immersion 0 must reproduce the input (≤ −90 dB).
    Null {
        file: PathBuf,
        #[arg(long, default_value = "5.1.2-rh")]
        layout: String,
    },
    /// List presets.
    Presets,
    /// List every knob with its range and Balanced default.
    Params,
    /// List layouts and their channel orders.
    Layouts,
    /// List HDMI devices and their ELDs.
    Devices,
    /// Open the live HDMI output, set and verify the channel map, stream digital silence, close.
    CheckOutput {
        #[arg(long, default_value = "auto")]
        device: String,
        #[arg(long, default_value_t = 2.0)]
        seconds: f32,
    },
    /// Print the scene (objects, positions, gains, speaker gains) for a preset and layout.
    Scene {
        #[command(flatten)]
        knobs: Knobs,
        #[arg(long, default_value = "5.1.2-rh")]
        layout: String,
    },
    /// Time the knob-change re-render path (decomposition cached) for a file.
    Bench {
        file: PathBuf,
        #[arg(long, default_value = "balanced")]
        preset: String,
    },
}

fn load_room(path: &Option<PathBuf>) -> Result<RoomProfile> {
    match path {
        Some(p) => RoomProfile::load(p).map_err(|e| anyhow::anyhow!("room profile {}: {e}", p.display())),
        None => Ok(RoomProfile::living_room()),
    }
}

fn resolve_knobs(k: &Knobs) -> Result<(ParamValues, EngineKind, String)> {
    let mut lib = PresetLibrary::builtin();
    if let Some(d) = ingest::config_dir() {
        for w in lib.load_user_dir(&d.join("presets")) {
            eprintln!("warning: {w}");
        }
    }
    let preset = lib.get(&k.preset).with_context(|| format!("unknown preset `{}` (see `atmosify presets`)", k.preset))?;
    let mut p = preset.resolve();
    let schema = ParamSchema::get();
    for kv in &k.set {
        let (key, val) = kv.split_once('=').with_context(|| format!("--set expects KNOB=VALUE, got `{kv}`"))?;
        let def = schema.def(key.trim()).with_context(|| format!("unknown knob `{key}` (see `atmosify params`)"))?;
        let v = def.parse(val).with_context(|| format!("bad value `{val}` for {key}"))?;
        p.set(def.id, v);
    }
    Ok((p, preset.engine, preset.name.clone()))
}

fn spinner(progress: &Arc<Progress>) -> std::thread::JoinHandle<()> {
    let p = progress.clone();
    std::thread::spawn(move || {
        let mut last = String::new();
        loop {
            let (stage, f) = p.get();
            if stage == "done" {
                eprint!("\r\x1b[K");
                break;
            }
            let line = format!("{stage} {:>3.0}%", f * 100.0);
            if line != last {
                eprint!("\r\x1b[K{line}");
                last = line;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })
}

fn with_progress<T>(f: impl FnOnce(&Progress) -> Result<T>) -> Result<T> {
    let p = Progress::new();
    let h = spinner(&p);
    let r = f(&p);
    p.stage("done");
    let _ = h.join();
    r
}

fn open_output(device: &str, layout: &Layout, room: &RoomProfile, rate: u32) -> Result<Player> {
    let dev = if device == "default" || device == "pipewire" {
        OutputDevice::Shared { pcm: "default".into() }
    } else {
        let (pcm, found) = hdmi::resolve_device(device, room.live.monitor_name.as_deref()).context("no HDMI receiver found (valid ELD with 8-ch LPCM); pass --device hw:C,D or --device default")?;
        if let Some(f) = &found {
            eprintln!("Output: {}", f.describe());
        }
        let chmap = layout.alsa_chmap().with_context(|| format!("layout {} can't be sent as HDMI PCM", layout.name))?;
        OutputDevice::Hw { pcm, chmap }
    };
    Player::open(dev, layout.channels(), rate)
}

fn play_blocking(player: &Player, start_frame: u64, rate: u32, schedule: &[(f32, String)]) {
    player.seek(start_frame);
    player.play();
    let total = player.duration_frames();
    let mut next = 0;
    while player.is_playing() {
        let pos = player.position();
        let t = pos as f32 / rate as f32;
        while next < schedule.len() && schedule[next].0 <= t {
            eprintln!("\r\x1b[K  {}  ▶ {}", ingest::fmt_time(schedule[next].0 as f64), schedule[next].1);
            next += 1;
        }
        eprint!("\r\x1b[K{} / {}", ingest::fmt_time(t as f64), ingest::fmt_time(total as f64 / rate as f64));
        std::io::stderr().flush().ok();
        if let Some(e) = player.status().error {
            eprintln!("\n{e}");
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!();
}

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let cli = Cli::parse();
    let room = load_room(&cli.room)?;
    match cli.cmd {
        Cmd::Info { file, json } => {
            let probe = ingest::probe(&file)?;
            let track = with_progress(|p| Track::load(&file, p))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "probe": probe, "qa": track.qa }))?);
            } else {
                println!("{}  ·  {}", track.display_name(), probe.summary());
                println!(
                    "loudness {:.1} LUFS · LRA {:.1} LU · true peak {:.1} dBTP · L/R correlation {:.3} · content to {:.1} kHz",
                    track.qa.integrated_lufs, track.qa.lra, track.qa.true_peak_db, track.qa.correlation, track.qa.cutoff_hz / 1000.0
                );
                for f in &track.qa.findings {
                    println!("  [{:?}] {}{}", f.severity, f.title, if f.detail.is_empty() { String::new() } else { format!(": {}", f.detail) });
                }
            }
        }
        Cmd::Render { file, knobs, layouts, format, bits, out } => {
            let (p, engine, preset_name) = resolve_knobs(&knobs)?;
            let opts = ExportOptions {
                targets: layouts.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                format: if format.eq_ignore_ascii_case("wav") { FileFormat::Wav } else { FileFormat::Flac },
                bits: Bits::from_u8(bits),
                out_dir: out,
                room: room.clone(),
                preset_name,
            };
            let files = with_progress(|pr| {
                let track = Track::load(&file, pr)?;
                export::export(&track, &p, engine, &opts, pr)
            })?;
            for f in files {
                println!("{}", f.display());
            }
        }
        Cmd::Play { file, knobs, device, original, start } => {
            let probe = ingest::probe(&file)?;
            if probe.channels > 2 {
                return play_file(&file, &probe, &device, &room);
            }
            let (p, engine, _) = resolve_knobs(&knobs)?;
            let (target, layout) = if device == "default" || device == "pipewire" {
                (Target::Speakers(Layout::builtin("2.0").unwrap()), Layout::builtin("2.0").unwrap())
            } else {
                let l = room.live_layout();
                (Target::Speakers(l.clone()), l)
            };
            let (track, r) = with_progress(|pr| {
                let track = Track::load(&file, pr)?;
                let r = session::render_for(&track, &p, engine, &target, &room, pr)?;
                Ok((track, r))
            })?;
            eprintln!(
                "{} · {} · B {:.1} LUFS (TP {:.1} dBTP, limiter {:.1} dB) · A trimmed {:+.1} dB · render {} ms",
                track.display_name(),
                r.out_layout.name,
                r.report.b_lufs,
                r.report.b_true_peak_db,
                r.report.limiter_gr_db,
                r.report.a_gain_db,
                r.report.ms
            );
            let player = open_output(&device, &layout, &room, track.rate())?;
            if let Some(c) = player.status().chmap_readback {
                eprintln!("Channel map (driver readback): {c}");
            }
            let rate = track.rate();
            player.set_buffers(Some(Arc::new(PlayBuf::from_planar(&r.a, rate))), Some(Arc::new(PlayBuf::from_planar(&r.b, rate))));
            player.set_b_active(!original);
            play_blocking(&player, (start * rate as f64) as u64, rate, &[]);
        }
        Cmd::Testgen { layout, kind, level, out, device } => {
            let l = room.resolve(&Layout::builtin(&layout).with_context(|| format!("unknown layout {layout}"))?);
            let rate = atmosify_core::PROJECT_RATE;
            let sig = match kind.as_str() {
                "fly-around" => testgen::fly_around(&l, rate, level, 20.0),
                _ => testgen::channel_id(&l, rate, level, 3.0, 2.0, 0.5),
            };
            match out {
                Some(path) => {
                    let (order, mask) = l.wav_order().unwrap_or_else(|| ((0..l.channels()).collect(), 0));
                    let chans: Vec<&[f32]> = order.iter().map(|&i| sig.chans[i].as_slice()).collect();
                    export::write_wav(&path, &chans, rate, Bits::S24, mask)?;
                    for (t, label) in &sig.schedule {
                        println!("{t:.1}\t{label}");
                    }
                }
                None => {
                    let player = open_output(&device, &l, &room, rate)?;
                    if let Some(c) = player.status().chmap_readback {
                        eprintln!("Channel map (driver readback): {c}");
                    }
                    player.set_buffers(None, Some(Arc::new(PlayBuf::from_planar(&sig.chans, rate))));
                    play_blocking(&player, 0, rate, &sig.schedule);
                }
            }
        }
        Cmd::Qc { files } => {
            for f in files {
                let probe = ingest::probe(&f)?;
                let layout = layout_for_file(&probe, &room).with_context(|| format!("{}: can't infer a layout for {} channels", f.display(), probe.channels))?;
                let (x, rate) = ingest::decode_interleaved(&f, probe.channels, None, None)?;
                let chans = file_to_canonical(&x, &layout, probe.channels as usize);
                let rep = qc::report(&chans, &layout, rate);
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        }
        Cmd::Null { file, layout } => {
            let l = room.resolve(&Layout::builtin(&layout).context("unknown layout")?);
            let track = with_progress(|p| Track::load(&file, p))?;
            let lib = PresetLibrary::builtin();
            for preset in &lib.presets {
                let db = session::null_test(&track, &l, &preset.resolve(), preset.engine)?;
                println!("{:<18} {:>8.1} dB  {}", preset.name, db, if db <= -90.0 { "PASS" } else { "FAIL" });
            }
        }
        Cmd::Presets => {
            let lib = PresetLibrary::builtin();
            for p in &lib.presets {
                println!("{:<18} {:<18} {}", p.id, p.name, p.description);
            }
        }
        Cmd::Params => {
            for d in &ParamSchema::get().params {
                let range = match &d.kind {
                    atmosify_core::Kind::Num { min, max, .. } => format!("{} … {}", d.format(&atmosify_core::Value::Num(*min)), d.format(&atmosify_core::Value::Num(*max))),
                    atmosify_core::Kind::Choice(o) => o.join(" / "),
                    atmosify_core::Kind::Bool => "on / off".into(),
                };
                println!("{:<24} {:<28} default {:<14} {}{}", d.id, range, d.format(&d.default), d.group.label(), if d.phase > 1 { format!("  (phase {})", d.phase) } else { String::new() });
            }
        }
        Cmd::Layouts => {
            for l in Layout::all_builtin() {
                let order: Vec<_> = l.speakers.iter().map(|s| s.label.as_str()).collect();
                let wire = l.alsa_chmap().map(|m| format!("  HDMI chmap {}", m.join(","))).unwrap_or_default();
                println!("{:<9} {:>2} ch  {}{}  {}", l.name, l.channels(), order.join(" "), wire, l.note);
            }
        }
        Cmd::CheckOutput { device, seconds } => {
            let l = room.live_layout();
            let rate = atmosify_core::PROJECT_RATE;
            let player = open_output(&device, &l, &room, rate)?;
            let st = player.status();
            println!("opened: {}", st.description);
            println!("channel map requested: {}", l.alsa_chmap().unwrap_or_default().join(","));
            println!("channel map readback:  {}", st.chmap_readback.unwrap_or_else(|| "(n/a)".into()));
            let silence = vec![vec![0f32; (seconds * rate as f32) as usize]; l.channels()];
            player.set_buffers(None, Some(Arc::new(PlayBuf::from_planar(&silence, rate))));
            play_blocking(&player, 0, rate, &[]);
            let st = player.status();
            println!("streamed {seconds} s of digital silence · xruns {} · {}", st.xruns, st.error.unwrap_or_else(|| "ok".into()));
        }
        Cmd::Scene { knobs, layout } => {
            let (p, engine, name) = resolve_knobs(&knobs)?;
            let l = room.resolve(&Layout::builtin(&layout).context("unknown layout")?);
            let ctx = atmosify_engine::placement::SceneCtx { layout: &l, rate: atmosify_core::PROJECT_RATE, len: 0 };
            let scene = atmosify_engine::placement::build_scene(&ctx, &p, engine);
            let panner = atmosify_engine::panner::Panner::new(&l);
            println!("{name} → {} ({} objects)", l.name, scene.objects.len());
            println!("{:<22} {:<9} {:>22} {:>8}  speaker gains ({})", "object", "role", "position", "gain", l.speakers.iter().map(|s| s.label.as_str()).collect::<Vec<_>>().join(" "));
            for o in &scene.objects {
                let pos = o.first_pos();
                let g = if o.fx.lfe_only { vec![] } else { panner.gains_vec(pos, 0.0) };
                let gs: Vec<String> = g.iter().map(|v| if *v < 1e-3 { "  .  ".into() } else { format!("{v:5.2}") }).collect();
                println!("{:<22} {:<9} {:>22} {:>7.1}  {}", o.name, format!("{:?}", o.role), format!("({:+.2},{:+.2},{:.2})", pos.x, pos.y, pos.z), o.first_gain_db().max(-99.0), gs.join(" "));
            }
        }
        Cmd::Bench { file, preset } => {
            let (p, engine, _) = resolve_knobs(&Knobs { preset, set: vec![] })?;
            let t0 = std::time::Instant::now();
            let track = Track::load(&file, &Progress::default())?;
            println!("load (decode/cache + QA + decomposition): {} ms · {:.1} s of audio", t0.elapsed().as_millis(), track.audio.duration_s());
            for target in [Target::Speakers(room.live_layout()), Target::Speakers(Layout::builtin("7.1.4").unwrap()), Target::Binaural] {
                for _ in 0..2 {
                    let r = session::render_for(&track, &p, engine, &target, &room, &Progress::default())?;
                    println!("re-render {:<9} {:>5} ms  ({} objects, B {:.1} LUFS)", r.target.name(), r.report.ms, r.report.objects, r.report.b_lufs);
                }
            }
        }
        Cmd::Devices => {
            let all = hdmi::list();
            if all.is_empty() {
                println!("no HDMI PCMs found");
            }
            let rx = hdmi::find_receiver(room.live.monitor_name.as_deref());
            for d in all {
                let mark = if rx.as_ref() == Some(&d) { "★" } else { " " };
                println!("{mark} {}", d.describe());
                if let Some(e) = &d.eld {
                    println!("    {}", e.formats.join(", "));
                }
            }
        }
    }
    Ok(())
}

fn layout_for_file(probe: &ingest::Probe, room: &RoomProfile) -> Option<Layout> {
    let id = match probe.channels {
        2 => "2.0",
        6 => "5.1",
        8 => room.live.layout.as_str(),
        10 => "5.1.4",
        12 => "7.1.4",
        14 => "9.1.4",
        16 => "9.1.6",
        _ => return None,
    };
    Layout::builtin(id).map(|l| room.resolve(&l))
}

/// ffmpeg decodes in the file's (mask) order; map back to canonical order.
fn file_to_canonical(x: &[f32], layout: &Layout, n: usize) -> Vec<Vec<f32>> {
    let frames = x.len() / n;
    let order = layout.wav_order().map(|(o, _)| o).unwrap_or_else(|| (0..n).collect());
    let mut chans = vec![vec![0f32; frames]; layout.channels()];
    for (file_ch, &canon) in order.iter().enumerate().take(n) {
        for f in 0..frames {
            chans[canon][f] = x[f * n + file_ch];
        }
    }
    chans
}

fn play_file(file: &Path, probe: &ingest::Probe, device: &str, room: &RoomProfile) -> Result<()> {
    let layout = layout_for_file(probe, room).with_context(|| format!("can't play {} channels", probe.channels))?;
    if layout.channels() > 8 {
        bail!("{} channels can't go over HDMI PCM (8 max). Use the AWS Atmos path for 5.1.4+.", layout.channels());
    }
    let (x, rate) = ingest::decode_interleaved(file, probe.channels, None, None)?;
    let chans = file_to_canonical(&x, &layout, probe.channels as usize);
    let player = open_output(device, &layout, room, rate)?;
    if let Some(c) = player.status().chmap_readback {
        eprintln!("Channel map (driver readback): {c}");
    }
    player.set_buffers(None, Some(Arc::new(PlayBuf::from_planar(&chans, rate))));
    play_blocking(&player, 0, rate, &[]);
    Ok(())
}
