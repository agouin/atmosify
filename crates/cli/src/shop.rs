//! `atmosify inbox …` and `atmosify import`: the shop's Downloads inbox (docs/shop-design.md).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result};
use atmosify_engine::atmos::AtmosConfig;
use atmosify_shop::config::tilde;
use atmosify_shop::queue::{self, JobState};
use atmosify_shop::{Event, InboxAction, Log, Outcome, Shop, inbox, library, spend, store};
use clap::Subcommand;

#[derive(Subcommand)]
pub enum InboxCmd {
    /// Watch the inbox (default ~/Downloads): file each new lossless download under your music
    /// folder and render it (real Atmos by default) into the Atmosify folder, where the Player
    /// picks it up. Runs until Ctrl-C (a second Ctrl-C quits at once).
    Watch,
    /// Handle the downloads there now, render the queue, then exit.
    Scan,
    /// Show the config, the queue, this month's AWS estimate and recent arrivals.
    Status,
    /// Put failed or held renders back in the queue (all of them without IDs) and render now.
    Retry {
        ids: Vec<u64>,
        /// Render even past `aws_monthly_cap_usd`.
        #[arg(long)]
        over_cap: bool,
    },
    /// Render whatever is queued, then exit.
    Render,
    /// Print a systemd user unit that runs `atmosify inbox watch` at login; --install writes it to
    /// ~/.config/systemd/user/atmosify-inbox.service (enable it with the command shown).
    Service {
        #[arg(long)]
        install: bool,
    },
}

/// Global `--room` / `--sep-device` override the shop config's render settings.
fn open(room: &Option<PathBuf>, sep_device: &Option<String>) -> Result<Shop> {
    let mut s = Shop::open()?;
    if let Some(r) = room {
        s.cfg.render.room = Some(r.clone());
    }
    if let Some(d) = sep_device {
        s.cfg.render.device = d.clone();
    }
    Ok(s)
}

/// Ctrl-C / SIGTERM: stop cleanly (a running render, and its AWS job, is cancelled and requeued).
/// A second one exits at once.
fn stop_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register_conditional_shutdown(sig, 130, stop.clone())?;
        signal_hook::flag::register(sig, stop.clone())?;
    }
    Ok(stop)
}

fn log() -> Log {
    Arc::new(|e: &Event| match e {
        Event::Arrived(p) => eprintln!("→ {}", p.file_name().unwrap_or_default().to_string_lossy()),
        Event::Imported(o) => {
            let mark = match o {
                Outcome::Filed { .. } => "  filed",
                Outcome::Duplicate { .. } => "  already filed",
                Outcome::Rejected { .. } => "  not used",
                Outcome::Skipped { .. } => "  skipped",
            };
            let text = match o {
                Outcome::Duplicate { name, existing, .. } => format!("{name} = {}", tilde(existing)),
                o => o.describe(),
            };
            eprintln!("{mark}: {text}");
        }
        Event::Queued { id, name } => eprintln!("  queued #{id} {name}"),
        Event::Stage { id, stage, .. } => eprintln!("  #{id} {stage}…"),
        Event::Progress { .. } => {}
        Event::Cancelled { id, name } => eprintln!("✗ #{id} {name}: cancelled"),
        Event::Rendered { id, name, outputs, note } => {
            if outputs.is_empty() {
                eprintln!("✓ #{id} {name}: {note}");
            } else {
                eprintln!("✓ #{id} {name} ({note})");
                for o in outputs {
                    eprintln!("    {}", tilde(o));
                }
            }
        }
        Event::Held { id, name, reason } => eprintln!("⏸ #{id} {name}: {reason}"),
        Event::Failed { id, name, error } => eprintln!("✗ #{id} {name}: {error}"),
        Event::Error { path, error } => eprintln!("✗ {}: {error}", path.display()),
    })
}

pub fn inbox(cmd: InboxCmd, room: &Option<PathBuf>, sep_device: &Option<String>) -> Result<()> {
    if let InboxCmd::Service { install } = cmd {
        return service(install);
    }
    let shop = open(room, sep_device)?;
    match cmd {
        InboxCmd::Watch | InboxCmd::Scan => {
            let once = matches!(cmd, InboxCmd::Scan);
            describe(&shop, once);
            shop.run(once, stop_flag()?, log())
        }
        InboxCmd::Status => status(&shop),
        InboxCmd::Retry { ids, over_cap } => {
            let n = queue::retry(&shop.home, &ids, over_cap)?;
            eprintln!("{n} render(s) back in the queue");
            shop.drain(stop_flag()?, log())
        }
        InboxCmd::Render => shop.drain(stop_flag()?, log()),
        InboxCmd::Service { .. } => unreachable!(),
    }
}

/// `atmosify search`: the Store's search, in the terminal.
pub fn search(query: &str, json: bool) -> Result<()> {
    let shop = Shop::open()?;
    let r = atmosify_shop::search::search(&shop.home, &shop.cfg, query)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    for n in &r.notes {
        eprintln!("note: {n}");
    }
    for (i, s) in r.songs.iter().enumerate() {
        let len = s.duration_s.map(|d| format!(" · {}", atmosify_engine::ingest::fmt_time(d))).unwrap_or_default();
        let extra = [s.album.clone(), s.year.clone(), s.label.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        println!("{:>2}. {} — {}{len}{}", i + 1, s.artist, s.title, if extra.is_empty() { String::new() } else { format!("  ({extra})") });
        if let Some(o) = &s.owned {
            println!("      ✓ in your library: {}", tilde(&o.path));
        }
        for r in &s.renders {
            println!("      ✓ atmosified: {}", r.label);
        }
        for o in &s.offers {
            let price = match (o.price, &o.currency) {
                (Some(p), Some(c)) => format!("{p:.2} {c}{}", o.per.map(|x| format!(" / {x}")).unwrap_or_default()),
                _ if o.kind == "subscription" => "subscription".into(),
                _ => "price on page".into(),
            };
            println!(
                "      {} {:<11} {:<22} {:<24} {}",
                if o.best { "★" } else { " " },
                o.name,
                price,
                o.formats,
                o.note.clone().unwrap_or_default()
            );
        }
    }
    Ok(())
}

pub fn import(files: Vec<PathBuf>, copy: bool, no_render: bool, room: &Option<PathBuf>, sep_device: &Option<String>) -> Result<()> {
    let shop = open(room, sep_device)?;
    let action = if copy { InboxAction::Copy } else { InboxAction::Move };
    let log = log();
    shop.import(&files, action, !no_render, &log)?;
    if no_render {
        return Ok(());
    }
    shop.drain(stop_flag()?, log)
}

fn describe(shop: &Shop, once: bool) {
    let c = &shop.cfg;
    let folders: Vec<String> = c.inbox.iter().map(|p| tilde(p)).collect();
    eprintln!(
        "{} {} · new lossless downloads → {} · renders → {}",
        if once { "Scanning" } else { "Watching" },
        folders.join(", "),
        tilde(&c.library_dir),
        tilde(&c.renders_dir)
    );
    if c.render.auto {
        eprintln!("Each arrival is rendered as {} (slider {:.2}); AWS cap {}/month. Config: {}", make_label(shop), c.render.slider, spend::usd(c.aws_monthly_cap_usd), tilde(&shop.home.config));
    } else {
        eprintln!("Arrivals are filed only (render.auto = false). Config: {}", tilde(&shop.home.config));
    }
    if !once {
        eprintln!("Ctrl-C stops (a render in progress is cancelled and runs again next time).");
    }
}

fn make_label(shop: &Shop) -> String {
    let room = shop.cfg.render.room().ok();
    let atmos = room.as_ref().map(|r| r.atmos_layout().name).unwrap_or_default();
    let pcm = room.as_ref().map(|r| r.live_layout().name).unwrap_or_default();
    match shop.cfg.render.make {
        atmosify_shop::Make::Atmos => format!("real Atmos {atmos} (AWS)"),
        atmosify_shop::Make::Pcm => format!("{pcm} FLAC"),
        atmosify_shop::Make::Both => format!("real Atmos {atmos} (AWS) + {pcm} FLAC"),
    }
}

fn status(shop: &Shop) -> Result<()> {
    let c = &shop.cfg;
    let st: inbox::State = store::load(&shop.home, inbox::FILE)?;
    let ix = library::Index::load(&shop.home)?;
    let q = queue::load(&shop.home)?;
    let month = spend::this_month();
    let spent = spend::spent(&shop.home, &month)?;
    println!("Config   {}", tilde(&shop.home.config));
    let since = if st.watermark == 0 { "not started yet".to_string() } else { format!("new files since {}", spend::fmt_utc(st.watermark)) };
    println!(
        "Inbox    {} · {since} · {}{}",
        c.inbox.iter().map(|p| tilde(p)).collect::<Vec<_>>().join(", "),
        if c.inbox_action == InboxAction::Move { "move" } else { "copy" },
        if c.pack_wav { " · WAV/AIFF → FLAC" } else { "" }
    );
    println!("Library  {} · {} file(s) filed by the inbox", tilde(&c.library_dir), ix.entries.len());
    println!(
        "Renders  {} · {} · slider {:.2}{}",
        tilde(&c.renders_dir),
        make_label(shop),
        c.render.slider,
        if c.render.auto { "" } else { " · auto off" }
    );
    let aws = match AtmosConfig::load() {
        Ok(Some(a)) => format!("s3://{} ready", a.bucket),
        Ok(None) => "not set up (run `atmosify atmos setup`)".into(),
        Err(e) => format!("config error: {e:#}"),
    };
    println!("AWS      ≈ {} of {} estimated for {month} · {aws}", spend::usd(spent), spend::usd(c.aws_monthly_cap_usd));
    let count = |s: JobState| q.jobs.iter().filter(|j| j.state == s).count();
    println!(
        "Queue    {} running · {} queued · {} held · {} failed · {} done",
        count(JobState::Running),
        count(JobState::Queued),
        count(JobState::Held),
        count(JobState::Failed),
        count(JobState::Done)
    );
    for j in q.jobs.iter().rev().filter(|j| j.state != JobState::Done).take(10) {
        println!("  #{:<4} {:<8} {}{}", j.id, format!("{:?}", j.state).to_lowercase(), j.name, if j.note.is_empty() { String::new() } else { format!(": {}", j.note) });
    }
    for j in q.jobs.iter().rev().filter(|j| j.state == JobState::Done).take(5) {
        println!("  #{:<4} done     {} ({})", j.id, j.name, j.note);
    }
    let mut recent: Vec<_> = st.seen.iter().collect();
    recent.sort_by_key(|(_, s)| std::cmp::Reverse(s.at));
    if !recent.is_empty() {
        println!("Recent downloads");
        for (p, s) in recent.into_iter().take(8) {
            println!("  {} {:<10} {}", spend::fmt_utc(s.at), s.outcome, Path::new(p).file_name().unwrap_or_default().to_string_lossy());
        }
    }
    Ok(())
}

const UNIT: &str = "atmosify-inbox.service";

fn service(install: bool) -> Result<()> {
    // The installed launcher (tools/install.sh), if that build has the inbox; else this binary.
    let installed = directories::BaseDirs::new().map(|b| b.home_dir().join(".local/bin/atmosify")).filter(|p| {
        std::process::Command::new(p).args(["inbox", "--help"]).output().is_ok_and(|o| o.status.success())
    });
    let exe = match installed {
        Some(_) => "%h/.local/bin/atmosify".to_string(),
        None => {
            let me = std::env::current_exe()?;
            eprintln!("note: the installed `atmosify` has no inbox yet, so the unit runs this build: {}
      (re-run with --install after tools/install.sh)", me.display());
            me.display().to_string()
        }
    };
    let unit = format!(
        "# Atmosify inbox: file lossless downloads under the music folder and render them\n\
         # (docs/shop-design.md). Written by `atmosify inbox service --install`.\n\
         [Unit]\n\
         Description=Atmosify inbox (Downloads → music folder → Atmos)\n\
         After=graphical-session.target\n\n\
         [Service]\n\
         ExecStart={exe} inbox watch\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         Nice=10\n\
         # SIGINT cancels a render cleanly (and its MediaConvert job); give AWS time to answer.\n\
         KillSignal=SIGINT\n\
         TimeoutStopSec=90\n\n\
         [Install]\n\
         WantedBy=default.target\n"
    );
    if !install {
        print!("{unit}");
        eprintln!("\n(--install writes this to ~/.config/systemd/user/{UNIT})");
        return Ok(());
    }
    let dir = directories::BaseDirs::new().context("no home directory")?.config_dir().join("systemd/user");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(UNIT);
    std::fs::write(&path, unit).with_context(|| format!("writing {}", path.display()))?;
    eprintln!("Wrote {}\nStart it now and at every login:\n  systemctl --user daemon-reload && systemctl --user enable --now {UNIT}\nLogs:\n  journalctl --user -u {UNIT} -f", tilde(&path));
    Ok(())
}
