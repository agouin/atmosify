//! `atmosify-gui`: the desktop app (DESIGN §14): Simple mode (one slider, the default) and
//! Advanced mode (every knob). egui/eframe on Wayland via wgpu. Its companion, `atmosify-player`,
//! plays the renders.
//!
//! Usage: `atmosify-gui [song.flac | Song.atmosify.toml]`

mod app;
mod room;
mod simple;
mod theme;
mod timeline;
mod views;
mod worker;

use eframe::egui;

struct Gui(app::App, Option<Shot>);

/// Debug hook: `ATMOSIFY_SCREENSHOT=/tmp/x.ppm atmosify-gui song.flac` waits until loading and
/// rendering settle, writes a screenshot of the window (binary PPM) and exits.
/// `ATMOSIFY_SHOT_PRESET`, `ATMOSIFY_SHOT_SIDE=1`, `ATMOSIFY_SHOT_DIALOG=settings|qa|snapshot|models|atmos`,
/// `ATMOSIFY_SHOT_LAYER=vocals` (open that group in the per-layer panel), `ATMOSIFY_SHOT_OPEN=per-layer`
/// (which knob groups start open), `ATMOSIFY_SHOT_SECTION=3` (select that section, 1-based) and
/// `ATMOSIFY_SHOT_SEEK=95.5` (playhead, seconds) and `ATMOSIFY_SHOT_MODE=simple|advanced` set up
/// the state to capture. `ATMOSIFY_SHOT_FOLDER=/dir` (Atmosify folder), `ATMOSIFY_SHOT_OUTPUT=pcm|atmos|both`
/// and `ATMOSIFY_SHOT_EXPORT=1` (press Atmosify / Render once settled, capture when it's done) test
/// the Simple-mode flow end to end.
struct Shot {
    path: std::path::PathBuf,
    idle: u32,
    positioned: bool,
    export: bool,
    requested: bool,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Shot {
    fn tick(&mut self, ctx: &egui::Context, app: &mut app::App) {
        let exporting = app.export_progress.is_some() || app.pending_export || (self.export && self.positioned && app.exported.is_empty());
        let busy = app.load_progress.is_some() || app.render_progress.is_some() || app.dirty_at.is_some() || matches!(app.sep, app::SepStatus::Running(..)) || exporting;
        if !busy && app.track.is_some() && !self.positioned {
            self.positioned = true;
            if self.export {
                app.export();
            }
            if let Some(t) = std::env::var("ATMOSIFY_SHOT_SEEK").ok().and_then(|v| v.parse::<f64>().ok()) {
                app.seek(t);
            }
            if let Some(i) = std::env::var("ATMOSIFY_SHOT_SECTION").ok().and_then(|v| v.parse::<usize>().ok()) {
                app.section_sel = i.checked_sub(1);
            }
            self.idle = 0;
        }
        self.idle = if busy { 0 } else { self.idle + 1 };
        if self.idle > 20 && !self.requested {
            self.requested = true;
            let (path, done, c2) = (self.path.clone(), self.done.clone(), ctx.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let [w, h] = img.resolution();
                let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
                for p in img.pixels() {
                    out.extend_from_slice(&[p.r(), p.g(), p.b()]);
                }
                if let Err(e) = std::fs::write(&path, out) {
                    eprintln!("screenshot: {e}");
                }
                done.store(true, std::sync::atomic::Ordering::SeqCst);
                c2.request_repaint();
            })));
        }
        if self.done.load(std::sync::atomic::Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint();
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let app = &mut self.0;
        app.poll(&ctx);
        app.keyboard(&ctx);
        if let Some(s) = &mut self.1 {
            s.tick(&ctx, app);
        }

        match app.settings.mode {
            app::Mode::Simple => {
                egui::Panel::top("simple-top").show(ui, |ui| {
                    ui.add_space(5.0);
                    simple::top_bar(ui, app);
                    ui.add_space(4.0);
                });
                egui::Panel::bottom("simple-status").show(ui, |ui| {
                    ui.add_space(3.0);
                    simple::status_bar(ui, app);
                    ui.add_space(3.0);
                });
                egui::CentralPanel::default().show(ui, |ui| simple::body(ui, app));
            }
            app::Mode::Advanced => advanced(ui, app),
        }
        views::dialogs(&ctx, app);
        if app.settings.mode == app::Mode::Advanced {
            views::loading_overlay(&ctx, app);
        }
        views::toasts(&ctx, app);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // A debug capture sets up its own state; it must not overwrite the user's settings.
        if self.1.is_none() {
            self.0.save_settings(storage);
        }
    }
}

/// Advanced mode (DESIGN §14.1): every knob, the timeline, the room view, all exports.
fn advanced(ui: &mut egui::Ui, app: &mut app::App) {
    egui::Panel::top("top").show(ui, |ui| {
        ui.add_space(4.0);
        views::top_bar(ui, app);
        ui.add_space(2.0);
    });
    egui::Panel::top("timeline").show(ui, |ui| {
        ui.add_space(2.0);
        timeline::show(ui, app);
        ui.add_space(4.0);
    });
    egui::Panel::top("character").show(ui, |ui| {
        ui.add_space(3.0);
        views::character_row(ui, app);
        ui.add_space(3.0);
    });
    egui::Panel::bottom("transport").show(ui, |ui| {
        ui.add_space(4.0);
        views::transport(ui, app);
        ui.add_space(4.0);
    });
    egui::Panel::left("knobs").resizable(true).default_size(430.0).min_size(360.0).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("knobs-scroll").show(ui, |ui| {
            ui.add_space(4.0);
            views::knobs(ui, app);
        });
    });
    egui::Panel::right("export").resizable(false).exact_size(200.0).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("export-scroll").show(ui, |ui| {
            ui.add_space(4.0);
            views::export_panel(ui, app);
        });
    });
    egui::CentralPanel::default().show(ui, |ui| {
        room::show(ui, app);
    });
}

fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,atmosify=info".into()))
        .init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Atmosify")
            .with_app_id("atmosify")
            .with_inner_size([1480.0, 940.0])
            .with_min_inner_size([1100.0, 700.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Atmosify",
        options,
        Box::new(|cc| {
            let mut app = app::App::new(cc);
            let shot = std::env::var_os("ATMOSIFY_SCREENSHOT").map(|p| Shot {
                path: p.into(),
                idle: 0,
                positioned: false,
                export: std::env::var("ATMOSIFY_SHOT_EXPORT").is_ok_and(|v| v == "1"),
                requested: false,
                done: Default::default(),
            });
            if shot.is_some() {
                if let Some(d) = std::env::var_os("ATMOSIFY_SHOT_FOLDER") {
                    app.settings.folder = Some(d.into());
                }
                match std::env::var("ATMOSIFY_SHOT_OUTPUT").as_deref() {
                    Ok("pcm") => app.settings.simple_output = app::SimpleOutput::Pcm,
                    Ok("atmos") => app.settings.simple_output = app::SimpleOutput::Atmos,
                    Ok("both") => app.settings.simple_output = app::SimpleOutput::Both,
                    _ => {}
                }
                match std::env::var("ATMOSIFY_SHOT_MODE").as_deref() {
                    Ok("advanced") => app.settings.mode = app::Mode::Advanced,
                    Ok("simple") => app.settings.mode = app::Mode::Simple,
                    _ => {}
                }
                if let Ok(p) = std::env::var("ATMOSIFY_SHOT_PRESET") {
                    app.select_preset(&p);
                }
                app.settings.room_side_view = std::env::var("ATMOSIFY_SHOT_SIDE").is_ok_and(|v| v == "1");
                app.layer_sel = std::env::var("ATMOSIFY_SHOT_LAYER").ok();
                match std::env::var("ATMOSIFY_SHOT_DIALOG").as_deref() {
                    Ok("settings") => app.dialogs.settings = true,
                    Ok("qa") => app.dialogs.about_qa = true,
                    Ok("snapshot") => app.dialogs.snapshot = true,
                    Ok("models") => app.dialogs.models = true,
                    Ok("atmos") => {
                        app.settings.export_targets.insert("atmos".into());
                        app.dialogs.atmos_confirm = true;
                    }
                    _ => {}
                }
            }
            Ok(Box::new(Gui(app, shot)))
        }),
    )
}
