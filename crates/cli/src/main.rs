//! `atmosify`: the command-line front end (DESIGN §15.6). Same engine as the GUI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use atmosify_core::project::Project;
use atmosify_core::{EngineKind, Layout, ParamSchema, ParamValues, PresetLibrary, RoomProfile};
use atmosify_engine::export::{self, Bits, ExportOptions, FileFormat};
use atmosify_engine::playback::{OutputDevice, PlayBuf, Player};
use atmosify_engine::separate::{self, Device};
use atmosify_engine::{Progress, SceneEdits, Target, Track, hdmi, ingest, qc, session, testgen};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "atmosify", version, about = "Stereo → immersive (5.1.2-RH live, 7.1.4, 9.1.6, binaural…)")]
struct Cli {
    /// Room profile TOML (default: the built-in living-room-v6a).
    #[arg(long, global = true)]
    room: Option<PathBuf>,
    /// Where stem separation runs: auto (CUDA if available), cpu, cuda. Default: $ATMOSIFY_DEVICE or auto.
    #[arg(long, global = true)]
    sep_device: Option<String>,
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
    /// Render to one or more layouts and write files. FILE may be a `.atmosify.toml` project.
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
        /// Preview the stem-based scene (4 stems) instead of the DSP-only one.
        #[arg(long)]
        stems: bool,
    },
    /// List separation models: installed or not, and how to install (DESIGN §8.3a).
    Models,
    /// Separate a song into stems (cached), print levels and timing; optionally write the stems.
    Separate {
        file: PathBuf,
        /// Draft | High | Max (Separation quality).
        #[arg(long, default_value = "High")]
        quality: String,
        /// Write the stems (as separated, plus the Wiener-consistent ones and the residual) as FLAC here.
        #[arg(long)]
        write: Option<PathBuf>,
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

fn sep_device(flag: &Option<String>) -> Device {
    match flag.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("cpu") => Device::Cpu,
        Some("cuda") | Some("gpu") => Device::Cuda,
        Some(_) => Device::Auto,
        None => Device::from_env(),
    }
}

/// Load a track and, when the knobs use stems and a model is installed, separate it (cached).
fn load_track(file: &Path, p: &ParamValues, device: Device, pr: &Progress) -> Result<Track> {
    let track = Track::load(file, pr)?;
    if p.b("use_stems") {
        match track.separate_for(p, device, pr)? {
            Some(d) => {
                pr.stage("done");
                let how = if d.seconds > 0.0 { format!("on {} in {:.1} s", d.device, d.seconds) } else { "from the stem cache".into() };
                eprintln!("\r\x1b[KStems: {} {how}, unexplained residual {:.1} dB re the mix", d.plan.describe(), d.residual_db);
            }
            None => eprintln!("\r\x1b[KNo separation model installed: DSP-only layers (see `atmosify models`)"),
        }
    }
    Ok(track)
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
    let sep = sep_device(&cli.sep_device);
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
            let (mut p, mut engine, mut preset_name) = resolve_knobs(&knobs)?;
            let mut edits = SceneEdits::default();
            let mut file = file;
            if file.to_string_lossy().ends_with(".atmosify.toml") {
                let proj = Project::load(&file).with_context(|| format!("loading {}", file.display()))?;
                let (base, e, name) = resolve_knobs(&Knobs { preset: proj.preset.clone(), set: vec![] })?;
                p = proj.edits.over(&base);
                for kv in &knobs.set {
                    let (key, val) = kv.split_once('=').context("--set expects KNOB=VALUE")?;
                    let def = ParamSchema::get().def(key.trim()).with_context(|| format!("unknown knob `{key}`"))?;
                    p.set(def.id, def.parse(val).with_context(|| format!("bad value `{val}` for {key}"))?);
                }
                (engine, preset_name) = (e, name);
                edits.overrides = proj.layers.clone();
                if let Some(a) = proj.accents.clone() {
                    edits.accents = a;
                }
                file = proj.input.clone();
            }
            let opts = ExportOptions {
                targets: layouts.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                format: if format.eq_ignore_ascii_case("wav") { FileFormat::Wav } else { FileFormat::Flac },
                bits: Bits::from_u8(bits),
                out_dir: out,
                room: room.clone(),
                preset_name,
                edits,
            };
            let files = with_progress(|pr| {
                let track = load_track(&file, &p, sep, pr)?;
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
                let track = load_track(&file, &p, sep, pr)?;
                let r = session::render_for(&track, &p, engine, &target, &room, &SceneEdits::default(), pr)?;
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
            let lib = PresetLibrary::builtin();
            let track = with_progress(|p| load_track(&file, &lib.balanced().resolve(), sep, p))?;
            println!("layers: {}", if track.stem_data().is_some() { "stems (+ residual)" } else { "DSP-only" });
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
        Cmd::Scene { knobs, layout, stems } => {
            let (p, engine, name) = resolve_knobs(&knobs)?;
            let l = room.resolve(&Layout::builtin(&layout).context("unknown layout")?);
            let info = atmosify_engine::placement::preview_stems(&["drums", "bass", "other", "vocals"]);
            let mut ctx = atmosify_engine::placement::SceneCtx::new(&l, atmosify_core::PROJECT_RATE, 0);
            if stems {
                ctx.stems = Some(&info);
            }
            let scene = atmosify_engine::placement::build_scene(&ctx, &p, engine);
            let panner = atmosify_engine::panner::Panner::new(&l);
            println!("{name} → {} ({} objects)", l.name, scene.objects.len());
            println!("{:<22} {:<9} {:>22} {:>8}  speaker gains ({})", "object", "role", "position", "gain", l.speakers.iter().map(|s| s.label.as_str()).collect::<Vec<_>>().join(" "));
            for o in &scene.objects {
                let pos = o.first_pos();
                let g = if o.fx.lfe_only { vec![] } else { panner.gains_vec(pos, 0.0) };
                let gs: Vec<String> = g.iter().map(|v| if *v < 1e-3 { "  .  ".into() } else { format!("{v:5.2}") }).collect();
                println!("{:<26} {:<9} {:>22} {:>7.1}  {}", o.name, format!("{:?}", o.role), format!("({:+.2},{:+.2},{:.2})", pos.x, pos.y, pos.z), o.first_gain_db().max(-99.0), gs.join(" "));
            }
        }
        Cmd::Models => {
            let dir = separate::models_dir().map(|d| d.display().to_string()).unwrap_or_default();
            println!("models directory: {dir}");
            for (e, inst) in separate::catalog() {
                let status = match &inst {
                    Some(m) => format!("installed ({} net{}, {})", m.models.len(), if m.models.len() == 1 { "" } else { "s" }, m.fingerprint()),
                    None => "not installed".into(),
                };
                let q = if e.quality.is_empty() { String::new() } else { format!(" · quality {}", e.quality.join("/")) };
                println!("{:<12} {:<52} {}{q}", e.id, e.name, status);
                println!("             stems {} · {} Hz · {} · {}", e.stems.join(", "), e.rate, e.hf_repo, e.license);
                if inst.is_none() {
                    println!("             install: {}", separate::install_hint(&e.id));
                }
            }
            for q in ["Draft", "High", "Max"] {
                println!("{q:<6} → {}", separate::plan_for(q).map(|p| p.describe()).unwrap_or_else(|| "(no model installed)".into()));
            }
        }
        Cmd::Bench { file, preset } => {
            let (p, engine, _) = resolve_knobs(&Knobs { preset, set: vec![] })?;
            let t0 = std::time::Instant::now();
            let track = load_track(&file, &p, sep, &Progress::default())?;
            println!("load (decode/cache + QA + decomposition + stems): {} ms · {:.1} s of audio", t0.elapsed().as_millis(), track.audio.duration_s());
            if track.uses_stems(&p) {
                let t1 = std::time::Instant::now();
                track.layers_for(&p, None)?;
                println!("stem layers (Wiener blend + per-stem split): {} ms", t1.elapsed().as_millis());
            }
            let edits = SceneEdits::default();
            for target in [Target::Speakers(room.live_layout()), Target::Speakers(Layout::builtin("7.1.4").unwrap()), Target::Binaural] {
                for _ in 0..2 {
                    let r = session::render_for(&track, &p, engine, &target, &room, &edits, &Progress::default())?;
                    println!("re-render {:<9} {:>5} ms  ({} objects, B {:.1} LUFS)", r.target.name(), r.report.ms, r.report.objects, r.report.b_lufs);
                }
            }
        }
        Cmd::Separate { file, quality, write } => {
            let plan = separate::plan_for(&quality).context("no separation model installed (see `atmosify models`)")?;
            let mut p = PresetLibrary::builtin().balanced().resolve();
            p.set("separation_quality", atmosify_core::Value::Choice(quality.clone()));
            let (track, data) = with_progress(|pr| {
                let track = Track::load(&file, pr)?;
                let d = track.separate(&plan, sep, pr)?;
                Ok((track, d))
            })?;
            println!("{} · {} · {}", track.display_name(), data.plan.describe(), data.device);
            if data.seconds > 0.0 {
                println!("separated {:.1} s of audio in {:.1} s ({:.1}× real time)", track.audio.duration_s(), data.seconds, track.audio.duration_s() as f32 / data.seconds);
            } else {
                println!("loaded from the stem cache");
            }
            let db = |x: &[f32]| 20.0 * atmosify_dsp::rms(x).max(1e-9).log10();
            for (i, n) in data.names.iter().enumerate() {
                let a = &data.activity[i];
                let active = a.db.iter().filter(|v| **v > a.threshold_db).count() as f32 / a.db.len().max(1) as f32;
                println!("{n:<8} {:>6.1} dB  active {:>3.0}% of the song", db(&data.raw[i].l).max(db(&data.raw[i].r)), active * 100.0);
            }
            println!("unexplained residual (mix − Σ stems): {:.1} dB re the mix · {} cymbal crashes", data.residual_db, data.crashes.len());
            if let Some(dir) = write {
                std::fs::create_dir_all(&dir)?;
                let base = track.display_name();
                let (blend, res) = atmosify_engine::stems::blend(&data, &track.audio, 1.0);
                let rate = track.rate();
                let put = |label: String, s: &ingest::Stereo| -> Result<()> {
                    let wav = dir.join(format!(".{label}.tmp.wav"));
                    export::write_wav(&wav, &[&s.l, &s.r], rate, Bits::S24, 0x3)?;
                    let out = dir.join(format!("{label}.flac"));
                    let r = export::wav_to_flac(&wav, &track.path, &out, false);
                    let _ = std::fs::remove_file(&wav);
                    r?;
                    println!("{}", out.display());
                    Ok(())
                };
                for (i, n) in data.names.iter().enumerate() {
                    put(format!("{base} [{n}]"), &data.raw[i])?;
                    put(format!("{base} [{n}, consistent]"), &blend[i])?;
                }
                put(format!("{base} [residual, consistent]"), &res)?;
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
