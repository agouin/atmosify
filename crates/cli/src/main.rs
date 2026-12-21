//! `atmosify`: the command-line front end (DESIGN §15.6). Same engine as the GUI.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use atmosify_core::project::Project;
use atmosify_core::{EngineKind, Layout, ParamSchema, ParamValues, PresetLibrary, RoomProfile};
use atmosify_engine::atmos::{self, AtmosConfig};
use atmosify_engine::export::{self, Bits, ExportOptions, FileFormat};
use atmosify_engine::playback::{self, OutputDevice, PlayBuf, Player};
use atmosify_engine::separate::{self, Device};
use atmosify_engine::{Progress, SceneEdits, Target, Track, bitstream, cast, hdmi, ingest, qc, session, testgen};
use clap::{Parser, Subcommand};

mod shop;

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
    /// Analyse a song's structure: tempo, beats, downbeats, sections, events (DESIGN §7).
    Analyze {
        file: PathBuf,
        /// Print the analysis as JSON (what --import, --analysis and the GUI read back).
        #[arg(long)]
        json: bool,
        /// Also write the analysis JSON to this file.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Use an external analysis: All-In-One or SongFormer-style JSON, an Atmosify analysis
        /// JSON, or an Audacity label track (sections; beats too when the file has them).
        #[arg(long)]
        import: Option<PathBuf>,
        /// Don't use stems (DSP-only analysis). By default the stem activity (vocals!) is used
        /// when a separation model is installed (stems are cached per song).
        #[arg(long)]
        no_stems: bool,
        /// Separation quality for the stems: Draft | High | Max.
        #[arg(long, default_value = "High")]
        quality: String,
    },
    /// Render to one or more layouts and write files. FILE may be a `.atmosify.toml` project.
    Render {
        file: PathBuf,
        #[command(flatten)]
        knobs: Knobs,
        /// Use this structure (sections drive the Director): an `atmosify analyze --json` file,
        /// All-In-One / SongFormer JSON or Audacity labels.
        #[arg(long)]
        analysis: Option<PathBuf>,
        /// Comma-separated: 5.1.2-rh,7.1.4,9.1.6,binaural,stereo … and `atmos` (real Dolby Atmos
        /// via AWS MediaConvert: the room's Atmos layout, 5.1.2-FH in the living room → DD+JOC
        /// .mp4; or a fixed feed: atmos-5.1.4, atmos-7.1.4, atmos-9.1.6).
        #[arg(long, default_value = "5.1.2-rh,stereo")]
        layouts: String,
        #[arg(long, default_value = "flac")]
        format: String,
        #[arg(long, default_value_t = 24)]
        bits: u8,
        #[arg(long, default_value = ".")]
        out: PathBuf,
        /// Submit Atmos jobs without asking (they are billed to your AWS account).
        #[arg(long, short)]
        yes: bool,
    },
    /// Real Dolby Atmos via AWS MediaConvert (DESIGN §13.3): setup, status, encode.
    Atmos {
        #[command(subcommand)]
        cmd: AtmosCmd,
    },
    /// Google Cast devices on the network: list them, or send a render to one as it is (an
    /// Atmos .mp4 stays DD+JOC for the TV or its AVR to decode; nothing is downmixed).
    Cast {
        #[command(subcommand)]
        cmd: CastCmd,
    },
    /// Render live to the room, play an already-rendered multichannel file, or bitstream an
    /// AC-3 / E-AC-3 / Dolby Atmos (DD+JOC) / TrueHD file to the AVR (IEC 61937).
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
    /// The Downloads inbox: lossless downloads are filed under your music folder and rendered
    /// (real Atmos by default) into the Atmosify folder for the Player (docs/shop-design.md).
    Inbox {
        #[command(subcommand)]
        cmd: shop::InboxCmd,
    },
    /// Search the stores: songs with each store's lossless offer and price (the Store window's search).
    Search {
        query: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// File lossless songs (or album ZIPs) into the library as the inbox does, and render them.
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Leave the originals where they are (default: move them into the library).
        #[arg(long)]
        copy: bool,
        /// File only; don't render.
        #[arg(long)]
        no_render: bool,
    },
}

#[derive(Subcommand)]
enum CastCmd {
    /// Find Cast devices (mDNS via Avahi).
    List,
    /// Read-only: what a device is running and its volume (nothing is launched or played).
    Status {
        /// Device name (as listed) or Cast id.
        name: String,
    },
    /// Cast a file to a device as it is, and follow it until it ends (Ctrl-C stops it).
    Play {
        file: PathBuf,
        /// Device name (as listed) or Cast id.
        #[arg(long)]
        to: String,
        /// Start position in seconds.
        #[arg(long, default_value_t = 0.0)]
        start: f64,
    },
}

#[derive(Subcommand)]
enum AtmosCmd {
    /// One-time AWS setup: find the private S3 bucket (`atmosify-atmos-*`) and the
    /// MediaConvert role, or make them with --create; writes ~/.config/atmosify/atmos.toml.
    Setup {
        /// Use this bucket (default: the one `atmosify-atmos-*` bucket in the account).
        #[arg(long)]
        bucket: Option<String>,
        /// Create the bucket and role if missing (private bucket, role scoped to it).
        #[arg(long)]
        create: bool,
        /// AWS region for new resources (default: the AWS CLI's).
        #[arg(long)]
        region: Option<String>,
        /// AWS CLI profile (default: the CLI's default credentials).
        #[arg(long)]
        profile: Option<String>,
        /// DD+JOC bitrate in kbit/s: 384 (5.1.4/7.1.4), 448, 576, 640, 768, 1024.
        #[arg(long)]
        bitrate: Option<u32>,
        /// Keep each job's S3 objects after download (default: delete them).
        #[arg(long)]
        keep_remote: Option<bool>,
    },
    /// Check credentials, bucket and role; show leftovers and how to revoke the setup.
    Status,
    /// Encode an exported multichannel WAV (5.1.4, 7.1.4, 9.1.6, or 5.1.2-RH/-FH) to real Atmos.
    Encode {
        file: PathBuf,
        /// Layout of FILE (default: its `.atmosify.json` sidecar, else by channel count).
        #[arg(long)]
        layout: Option<String>,
        /// Output folder (default: next to FILE).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Submit without asking (billed to your AWS account).
        #[arg(long, short)]
        yes: bool,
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
        Cmd::Analyze { file, json, out, import, no_stems, quality } => {
            let mut p = PresetLibrary::builtin().balanced().resolve();
            p.set("separation_quality", atmosify_core::Value::Choice(quality));
            p.set("use_stems", atmosify_core::Value::Bool(!no_stems));
            let track = with_progress(|pr| load_track(&file, &p, sep, pr))?;
            let mut a = (*track.analysis()).clone();
            if let Some(path) = import {
                a = atmosify_engine::analysis::import::import(&path, track.audio.duration_s())?.apply(&a);
            }
            let text = serde_json::to_string_pretty(&a)?;
            if let Some(o) = &out {
                std::fs::write(o, &text).with_context(|| format!("writing {}", o.display()))?;
            }
            if json {
                println!("{text}");
            } else {
                print_analysis(&track.display_name(), &a);
                if let Some(o) = out {
                    println!("→ {}", o.display());
                }
            }
        }
        Cmd::Render { file, knobs, analysis, layouts, format, bits, out, yes } => {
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
                if let Some(a) = proj.analysis.clone() {
                    edits.analysis = Some(Arc::new(a));
                }
                file = proj.input.clone();
            }
            let import = analysis;
            let targets: Vec<String> = layouts.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            let n_atmos = targets.iter().filter(|t| atmos::is_target(t)).count();
            let atmos_cfg = if n_atmos > 0 {
                let cfg = atmos_config()?;
                confirm_atmos(&cfg, ingest::probe(&file)?.duration_s, n_atmos, yes)?;
                Some(cfg)
            } else {
                None
            };
            let opts = ExportOptions {
                targets,
                format: if format.eq_ignore_ascii_case("wav") { FileFormat::Wav } else { FileFormat::Flac },
                bits: Bits::from_u8(bits),
                out_dir: out,
                room: room.clone(),
                preset_name,
                edits,
                atmos: atmos_cfg,
            };
            let mut opts = opts;
            let files = with_progress(|pr| {
                let track = load_track(&file, &p, sep, pr)?;
                if let Some(path) = &import {
                    let a = atmosify_engine::analysis::import::import(path, track.audio.duration_s())?.apply(&track.analysis());
                    opts.edits.analysis = Some(Arc::new(a));
                }
                export::export(&track, &p, engine, &opts, pr)
            })?;
            for f in files {
                println!("{}", f.display());
            }
        }
        Cmd::Play { file, knobs, device, original, start } => {
            let probe = ingest::probe(&file)?;
            if bitstream::burst_for(&probe.codec).is_some() {
                return play_bitstream(&file, &device, &room);
            }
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
                let chans = playback::file_to_canonical(&x, &layout, probe.channels as usize);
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
        Cmd::Search { query, json } => return shop::search(&query.join(" "), json),
        Cmd::Inbox { cmd } => return shop::inbox(cmd, &cli.room, &cli.sep_device),
        Cmd::Import { files, copy, no_render } => return shop::import(files, copy, no_render, &cli.room, &cli.sep_device),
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
        Cmd::Atmos { cmd } => atmos_cmd(cmd, &room)?,
        Cmd::Cast { cmd } => cast_cmd(cmd)?,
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

fn print_analysis(name: &str, a: &atmosify_core::Analysis) {
    let bars = a.downbeats.len();
    println!(
        "{name} · {} · {} · {}/4 · {} beats, {bars} bars · source: {}{}",
        ingest::fmt_time(a.duration_s),
        a.tempo_bpm.map(|t| format!("{t:.1} BPM")).unwrap_or_else(|| "no steady beat".into()),
        a.beats_per_bar,
        a.beats.len(),
        a.source,
        if a.edited { " (edited)" } else { "" }
    );
    println!("  {:>2}  {:>8}  {:>8}  {:>4}  {:<13} conf", "#", "start", "end", "bars", "section");
    for (i, s) in a.sections.iter().enumerate() {
        println!(
            "  {:>2}  {:>8}  {:>8}  {:>4.0}  {:<13} {:.2}{}",
            i + 1,
            ingest::fmt_time(s.start_s),
            ingest::fmt_time(s.end_s),
            a.bars_in(s.start_s, s.end_s),
            s.title(),
            s.confidence,
            if s.director.is_default() { "" } else { "  (Director override)" }
        );
    }
    let mut kinds: Vec<&str> = a.events.iter().map(|e| e.kind.as_str()).collect();
    kinds.sort();
    kinds.dedup();
    let ev: Vec<String> = kinds
        .iter()
        .map(|k| {
            let times: Vec<String> = a.events.iter().filter(|e| e.kind == *k).take(6).map(|e| ingest::fmt_time(e.time_s)).collect();
            let n = a.events.iter().filter(|e| e.kind == *k).count();
            format!("{k} ×{n} ({}{})", times.join(", "), if n > 6 { ", …" } else { "" })
        })
        .collect();
    println!("events: {}", if ev.is_empty() { "none".into() } else { ev.join(" · ") });
}

fn layout_for_file(probe: &ingest::Probe, room: &RoomProfile) -> Option<Layout> {
    playback::layout_for_channels(probe.channels, room)
}

fn play_file(file: &Path, probe: &ingest::Probe, device: &str, room: &RoomProfile) -> Result<()> {
    let layout = layout_for_file(probe, room).with_context(|| format!("can't play {} channels", probe.channels))?;
    if layout.channels() > 8 {
        bail!("{} channels can't go over HDMI PCM (8 max). Use the AWS Atmos path for 5.1.4+.", layout.channels());
    }
    let (x, rate) = ingest::decode_interleaved(file, probe.channels, None, None)?;
    let chans = playback::file_to_canonical(&x, &layout, probe.channels as usize);
    let player = open_output(device, &layout, room, rate)?;
    if let Some(c) = player.status().chmap_readback {
        eprintln!("Channel map (driver readback): {c}");
    }
    player.set_buffers(None, Some(Arc::new(PlayBuf::from_planar(&chans, rate))));
    play_blocking(&player, 0, rate, &[]);
    Ok(())
}

// ── Real Atmos (AWS MediaConvert, DESIGN §13.3) ──────────────────────────────────────

fn atmos_config() -> Result<AtmosConfig> {
    AtmosConfig::load()?.context("real Atmos needs a one-time AWS setup first: run `atmosify atmos setup` (see `atmosify atmos setup --help`)")
}

/// Show the cost estimate and ask before anything is uploaded or billed.
fn confirm_atmos(cfg: &AtmosConfig, seconds: f64, jobs: usize, yes: bool) -> Result<()> {
    let usd = cfg.estimate_usd(seconds) * jobs as f64;
    eprintln!(
        "Real Atmos: {jobs} AWS MediaConvert job{} · {} of audio · ≈ ${usd:.3} (estimate) billed to your AWS account · uploads to s3://{}",
        if jobs == 1 { "" } else { "s" },
        ingest::fmt_time(seconds),
        cfg.bucket
    );
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("not submitted: pass --yes to submit Atmos jobs without a prompt");
    }
    eprint!("Submit? [y/N] ");
    std::io::stderr().flush().ok();
    let mut a = String::new();
    std::io::stdin().read_line(&mut a)?;
    if matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes") { Ok(()) } else { bail!("not submitted") }
}

fn atmos_cmd(cmd: AtmosCmd, room: &RoomProfile) -> Result<()> {
    match cmd {
        AtmosCmd::Setup { bucket, create, region, profile, bitrate, keep_remote } => {
            let mut cfg = AtmosConfig::load()?.unwrap_or_default();
            if let Some(p) = profile {
                cfg.profile = p;
            }
            let aws = atmos::Aws { region: region.clone().unwrap_or_default(), profile: cfg.profile.clone() };
            let found = atmos::discover(&aws)?;
            println!("AWS account {}", found.account);
            let bucket = match bucket {
                Some(b) => b,
                None => match found.buckets.as_slice() {
                    [b] => b.clone(),
                    [] if create => {
                        let r = region.clone().or(found.default_region.clone()).context("no region: pass --region")?;
                        let b = atmos::create_bucket(&aws, &r)?;
                        println!("created private bucket s3://{b} ({r})");
                        b
                    }
                    [] => bail!("no `{}*` bucket in this account: rerun with --create to make one (private; job files expire after 7 days)", atmos::BUCKET_PREFIX),
                    many => bail!("several Atmosify buckets ({}): pick one with --bucket", many.join(", ")),
                },
            };
            cfg.bucket = bucket.clone();
            cfg.region = atmos::bucket_region(&aws, &bucket)?;
            let aws = atmos::Aws { region: cfg.region.clone(), profile: cfg.profile.clone() };
            cfg.role_arn = match (found.role_arn, create) {
                (Some(arn), false) => arn,
                (_, true) => {
                    let arn = atmos::create_role(&aws, &bucket)?;
                    println!("role {arn}: MediaConvert may read/write s3://{bucket} only");
                    arn
                }
                (None, false) => bail!("no IAM role `{}`: rerun with --create to make it (scoped to s3://{bucket})", atmos::ROLE_NAME),
            };
            if let Some(b) = bitrate {
                if !atmos::BITRATES_KBPS.contains(&b) {
                    bail!("bitrate must be one of {:?} kbit/s", atmos::BITRATES_KBPS);
                }
                cfg.bitrate_kbps = b;
            }
            if let Some(k) = keep_remote {
                cfg.keep_remote = k;
            }
            let path = cfg.save()?;
            println!("bucket  s3://{} ({})", cfg.bucket, cfg.region);
            println!("role    {}", cfg.role_arn);
            println!("encode  EAC3_ATMOS {} kbit/s · ≈ ${:.4}/min (estimate) · S3 job files {}", cfg.bitrate_kbps, cfg.usd_per_minute, if cfg.keep_remote { "kept" } else { "deleted after download" });
            println!("saved   {}", path.display());
        }
        AtmosCmd::Status => {
            let cfg = atmos_config()?;
            let st = atmos::status(&cfg)?;
            let show = |r: &Result<String, String>| match r {
                Ok(s) => format!("ok   {s}"),
                Err(e) => format!("FAIL {e}"),
            };
            println!("config   {}", AtmosConfig::path().map(|p| p.display().to_string()).unwrap_or_default());
            println!("account  {}{}", st.account, if cfg.profile.is_empty() { String::new() } else { format!(" (profile {})", cfg.profile) });
            println!("bucket   {}", show(&st.bucket));
            println!("role     {}", show(&st.role));
            println!("encode   EAC3_ATMOS {} kbit/s in {} · ≈ ${:.4}/output min (estimate)", cfg.bitrate_kbps, cfg.region, cfg.usd_per_minute);
            match st.leftovers {
                Some(0) => println!("jobs/    empty"),
                Some(n) => println!("jobs/    {n} object(s) left over: `aws s3 rm s3://{}/jobs/ --recursive` removes them", cfg.bucket),
                None => {}
            }
            println!("revoke   aws s3 rb s3://{} --force && aws iam delete-role-policy --role-name {} --policy-name {} && aws iam delete-role --role-name {}", cfg.bucket, atmos::ROLE_NAME, atmos::ROLE_POLICY, atmos::ROLE_NAME);
        }
        AtmosCmd::Encode { file, layout, out, yes } => {
            let cfg = atmos_config()?;
            let probe = ingest::probe(&file)?;
            let side = file.with_extension("atmosify.json");
            let prov: Option<atmosify_core::project::Provenance> = std::fs::read_to_string(&side).ok().and_then(|s| serde_json::from_str(&s).ok());
            let l = match layout.or_else(|| prov.as_ref().map(|p| p.layout.clone())) {
                Some(id) => room.resolve(&Layout::builtin(&id).with_context(|| format!("unknown layout `{id}`"))?),
                None => layout_for_file(&probe, room).with_context(|| format!("can't infer a layout for {} channels: pass --layout", probe.channels))?,
            };
            if l.channels() != probe.channels as usize {
                bail!("{} has {} channels, layout {} has {}", file.display(), probe.channels, l.name, l.channels());
            }
            confirm_atmos(&cfg, probe.duration_s, 1, yes)?;
            let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let tag = format!("[{}]", l.name);
            let label = format!("[Atmos {}]", l.name);
            let name = if stem.contains(&tag) { stem.replace(&tag, &label) } else { format!("{stem} {label}") };
            let dir = out.unwrap_or_else(|| file.parent().map(Path::to_path_buf).unwrap_or_default());
            let dst = dir.join(format!("{name}.mp4"));
            let enc = with_progress(|pr| {
                pr.stage("Decoding");
                let (x, rate) = ingest::decode_interleaved(&file, probe.channels, Some(atmosify_core::PROJECT_RATE), None)?;
                let chans = playback::file_to_canonical(&x, &l, probe.channels as usize);
                atmos::encode(&cfg, &chans, &l, rate, &dst, pr)
            })?;
            if let Some(mut p) = prov {
                p.layout = format!("Atmos {}", l.name);
                p.channel_order = atmos::SLOTS.iter().map(|s| s.to_string()).collect();
                p.atmos = Some(enc.provenance());
                std::fs::write(dst.with_extension("atmosify.json"), serde_json::to_string_pretty(&p)?)?;
            }
            print_encoded(&enc);
        }
    }
    Ok(())
}

fn print_encoded(e: &atmos::Encoded) {
    eprintln!(
        "{} · {} kbit/s · {} · job {} · billed {} (≈ ${:.3}) · {:.0} MB up · {:.0} s{}",
        e.mode.api(),
        e.bitrate_kbps,
        e.profile,
        e.job_id,
        ingest::fmt_time(e.billed_seconds),
        e.estimated_usd,
        e.upload_bytes as f64 / 1e6,
        e.seconds,
        if e.reused { " (reused a kept output)" } else { "" }
    );
    println!("{}", e.path.display());
}

// ── Google Cast (DESIGN §14.4) ────────────────────────────────────────────────────────

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_sigint(_: libc::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn cast_cmd(cmd: CastCmd) -> Result<()> {
    match cmd {
        CastCmd::List => {
            let all = cast::discover(Duration::from_secs(6))?;
            if all.is_empty() {
                println!("no Cast devices found");
            }
            for d in all {
                println!("{:<24} {:<10} {}:{}  id {}", d.name, d.model, d.host, d.port, d.id);
            }
        }
        CastCmd::Status { name } => {
            let d = cast::find(&name, &name)?;
            let v = cast::receiver_status(&d)?;
            let st = &v["status"];
            println!("{}", d.describe());
            let vol = &st["volume"];
            if let Some(l) = vol["level"].as_f64() {
                println!("  volume {:.0} %{}", l * 100.0, if vol["muted"].as_bool() == Some(true) { " (muted)" } else { "" });
            }
            match st["applications"].as_array() {
                Some(apps) if !apps.is_empty() => {
                    for a in apps {
                        println!("  running: {} ({})", a["displayName"].as_str().unwrap_or("?"), a["appId"].as_str().unwrap_or("?"));
                    }
                }
                _ => println!("  idle (no receiver app running)"),
            }
        }
        CastCmd::Play { file, to, start } => {
            let probe = ingest::probe(&file)?;
            let d = cast::find(&to, &to)?;
            let title = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let what = probe.profile.clone().unwrap_or_else(|| format!("{} {} ch", probe.codec, probe.channels));
            eprintln!("Casting {} ({what}) to {} as it is", file.display(), d.describe());
            let (tx, rx) = crossbeam_channel::unbounded();
            let media = cast::Media { path: file.clone(), title, subtitle: what };
            let s = cast::Session::start(cast::Lookup::Known(d), media, start, move |e| {
                let _ = tx.send(e);
            });
            let total = probe.duration_s;
            // Ctrl-C stops the device too (exiting alone would leave it playing until it ran out
            // of buffered audio from the server that went away).
            // SAFETY: the handler only stores to an atomic.
            unsafe { libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t) };
            let mut stopping = false;
            loop {
                if INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) && !stopping {
                    stopping = true;
                    eprint!("\r\x1b[Kstopping…");
                    s.stop();
                }
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(cast::Event::Started { describe, .. }) => eprintln!("\r\x1b[K{describe}"),
                    Ok(cast::Event::Volume { level, muted }) => {
                        eprintln!("\r\x1b[Kdevice volume {:.0} %{}", level * 100.0, if muted { " (muted)" } else { "" })
                    }
                    Ok(cast::Event::Ended(end)) => {
                        eprintln!();
                        match end {
                            cast::End::Finished | cast::End::Stopped => return Ok(()),
                            cast::End::Interrupted(why) => bail!("{why}"),
                            cast::End::Failed(e) => bail!("{e}"),
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(_) => bail!("the cast session ended unexpectedly"),
                }
                let phase = match s.phase() {
                    cast::Phase::Starting => "starting",
                    cast::Phase::Buffering => "buffering",
                    cast::Phase::Paused => "paused",
                    _ => "",
                };
                eprint!("\r\x1b[K{} / {} {phase}", ingest::fmt_time(s.position_s()), ingest::fmt_time(total));
                std::io::stderr().flush().ok();
            }
        }
    }
    Ok(())
}

/// IEC 61937 passthrough to the AVR (the Atmos files from `atmos`, or any AC-3/E-AC-3/TrueHD).
fn play_bitstream(file: &Path, device: &str, room: &RoomProfile) -> Result<()> {
    let setting = if device == "auto" { room.live.device.as_str() } else { device };
    let info = bitstream::prepare(file, setting, room.live.monitor_name.as_deref())?;
    eprintln!("Bitstreaming {} · {}", file.display(), info.describe());
    if info.profile.contains("Atmos") {
        eprintln!("Expect \"Dolby Atmos\" on the AVR (any sound mode: the AVR decodes and renders it).");
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    let total = info.duration_s;
    let mut last = -1i64;
    bitstream::play(&info, file, 0.0, &stop, |t| {
        if t as i64 != last {
            last = t as i64;
            eprint!("\r\x1b[K{} / {}", ingest::fmt_time(t), ingest::fmt_time(total));
            std::io::stderr().flush().ok();
        }
    })?;
    eprintln!();
    Ok(())
}
