//! `atmosify-gui`: the desktop app (DESIGN §14), in three tabs:
//! - **Studio**: Simple mode (one slider, the default) and Advanced mode (every knob);
//! - **Store**: search the stores, buy, and get it atmosified (docs/shop-design.md);
//! - **Library**: play what was made (DESIGN §14.4; also standalone as `atmosify-player`).
//!
//! egui/eframe on Wayland via wgpu. A store's own pages open in the checkout window,
//! `atmosify-gui --checkout`, a second process of this program (WebKitGTK can't live in this window).
//!
//! Usage: `atmosify-gui [song.flac… | folder | Song.atmosify.toml]`

mod app;
mod checkout;
#[allow(dead_code)]
mod player;
mod room;
mod simple;
mod store_tab;
mod theme;
mod timeline;
mod views;
mod worker;

use app::Tab;
use eframe::egui;

struct Gui {
    app: app::App,
    shot: Option<Shot>,
    library: player::PlayerApp,
    store: store_tab::StoreTab,
    /// The Atmosify folder the Library was last pointed at (either side may change it).
    synced_folder: std::path::PathBuf,
    /// The queue window (Advanced mode, Library).
    queue_open: bool,
    /// Asking whether to quit while songs are still being atmosified.
    quit_dialog: bool,
    quit_ok: bool,
}

/// Debug hook: `ATMOSIFY_SCREENSHOT=/tmp/x.ppm atmosify-gui song.flac` waits until loading and
/// rendering settle, writes a screenshot of the window (binary PPM) and exits.
/// `ATMOSIFY_SHOT_PRESET`, `ATMOSIFY_SHOT_SIDE=1`, `ATMOSIFY_SHOT_DIALOG=settings|qa|snapshot|models|atmos`,
/// `ATMOSIFY_SHOT_LAYER=vocals` (open that group in the per-layer panel), `ATMOSIFY_SHOT_OPEN=per-layer`
/// (which knob groups start open), `ATMOSIFY_SHOT_SECTION=3` (select that section, 1-based) and
/// `ATMOSIFY_SHOT_SEEK=95.5` (playhead, seconds) and `ATMOSIFY_SHOT_MODE=simple|advanced` set up
/// the state to capture. `ATMOSIFY_SHOT_FOLDER=/dir` (Atmosify folder), `ATMOSIFY_SHOT_OUTPUT=pcm|atmos|both`
/// and `ATMOSIFY_SHOT_EXPORT=1` (press Atmosify / Render once settled, capture when the queue is
/// done, or while it renders with `ATMOSIFY_SHOT_QUEUED=1`; set `ATMOSIFY_SHOP_HOME` too) test
/// the Simple-mode flow end to end. `ATMOSIFY_SHOT_TAB=studio|store|library` captures that tab, and
/// `ATMOSIFY_SHOT_SEARCH="…"` runs a Store search first.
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
        let exporting = !app.outbox.is_empty() || (self.export && !self.positioned);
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
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let app = &mut self.app;
        app.poll(&ctx);
        self.library.poll();
        self.store.poll();
        // One Atmosify folder: renders go there and the Library plays from there.
        let f = app.folder();
        if f != self.synced_folder {
            self.library.set_folder(f.clone());
            self.synced_folder = f;
        } else if self.library.folder() != f {
            self.synced_folder = self.library.folder();
            app.settings.folder = Some(self.synced_folder.clone());
        }
        // The Studio's songs join the queue; finished renders go back to it.
        if !app.outbox.is_empty() {
            let songs = std::mem::take(&mut app.outbox);
            let sent = songs.len();
            match self.store.enqueue_studio(songs) {
                Ok(added) => {
                    app.queued(sent, added);
                    // Simple mode has the queue on the page.
                    self.queue_open |= app.settings.mode == app::Mode::Advanced;
                }
                Err(e) => app.error(e),
            }
        }
        for j in self.store.take_finished() {
            app.render_done(&j);
        }
        if let Some(p) = self.store.play.take().or_else(|| app.play_in_library.take()) {
            app.settings.tab = Tab::Library;
            self.library.play_path(&p);
        }
        if let Some(s) = &mut self.shot {
            // Until the queue is done, or (`ATMOSIFY_SHOT_QUEUED=1`) while it renders.
            let queue = s.export && std::env::var_os("ATMOSIFY_SHOT_QUEUED").is_none() && self.store.queue_len() > 0;
            if queue || (app.settings.tab == Tab::Store && (self.store.settling() || self.store.busy() > 0)) {
                s.idle = 0;
            }
            s.tick(&ctx, app);
        }

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Atmosify").size(17.0).strong().color(theme::ACCENT));
                ui.add_space(14.0);
                for (t, name) in [(Tab::Studio, "✦ Studio"), (Tab::Store, "🛒 Store"), (Tab::Library, "▶ Library")] {
                    if ui.selectable_label(app.settings.tab == t, egui::RichText::new(name).size(15.0)).clicked() {
                        app.settings.tab = t;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (n, stuck) = (self.store.queue_len(), self.store.attention());
                    let mut text = if n > 0 { format!("✦ Queue · {n}") } else { "Queue".to_string() };
                    if stuck > 0 {
                        text.push_str(&format!(" · ⚠ {stuck}"));
                    }
                    let color = if stuck > 0 { theme::WARN } else if n > 0 { theme::ACCENT } else { theme::MUTED };
                    // The Store lists the queue under Activity (and its page would cover a window).
                    if app.settings.tab == Tab::Store {
                        ui.label(egui::RichText::new(text).color(color)).on_hover_text("Listed under Activity");
                    } else if ui.selectable_label(self.queue_open, egui::RichText::new(text).color(color)).on_hover_text("Songs from the Studio and the Store, rendered one at a time in order").clicked() {
                        self.queue_open = !self.queue_open;
                    }
                });
            });
            ui.add_space(3.0);
        });
        match app.settings.tab {
            Tab::Studio => {
                app.keyboard(&ctx);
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
                        egui::CentralPanel::default().show(ui, |ui| simple::body(ui, app, &mut self.store));
                    }
                    app::Mode::Advanced => advanced(ui, app),
                }
                if app.settings.mode == app::Mode::Advanced {
                    views::loading_overlay(&ctx, app);
                }
            }
            Tab::Store => self.store.show(ui, app, frame, self.quit_dialog),
            Tab::Library => {
                self.library.keyboard(&ctx);
                self.library.show(ui);
            }
        }
        if self.queue_open && app.settings.tab != Tab::Store {
            let mut open = true;
            egui::Window::new("Queue").open(&mut open).collapsible(false).default_width(420.0).anchor(egui::Align2::RIGHT_TOP, [-10.0, 44.0]).show(&ctx, |ui| {
                egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| self.store.queue_ui(ui));
            });
            self.queue_open = open;
        }
        views::dialogs(&ctx, app);
        views::toasts(&ctx, app);
        self.quit_guard(&ctx);
        self.store.end_frame();
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // A debug capture sets up its own state; it must not overwrite the user's settings.
        if self.shot.is_none() {
            self.app.save_settings(storage);
            self.library.save(storage);
        }
    }

    fn on_exit(&mut self) {
        self.library.on_exit();
        self.store.on_exit();
    }
}

impl Gui {
    /// Closing while songs are still downloading or rendering here: ask first (a render
    /// would be cancelled and run again next time).
    fn quit_guard(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_ok && self.store.busy() > 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit_dialog = true;
        }
        if !self.quit_dialog {
            return;
        }
        let n = self.store.busy();
        if n == 0 {
            self.quit_dialog = false;
            return;
        }
        egui::Window::new("Still atmosifying").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(format!("{n} song{} still in the queue. Quit, and the queue carries on the next time Atmosify opens.", if n == 1 { " is" } else { "s are" }));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(egui::RichText::new("Keep Atmosify open").strong()).clicked() {
                    self.quit_dialog = false;
                }
                if ui.button("Quit anyway").clicked() {
                    self.quit_ok = true;
                    self.quit_dialog = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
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
    // The Store tab's panel puts the stores' pages in an X11 child window, which a Wayland window
    // can't host: run through XWayland when there is one (crisp with GNOME's native XWayland
    // scaling). ATMOSIFY_WAYLAND=1 keeps native Wayland; store pages then open in the checkout
    // window. Before any thread exists, so changing the environment is sound.
    // GTK too: with WAYLAND_DISPLAY unset, libwayland would still find the default socket.
    if std::env::args().nth(1).as_deref() != Some("--checkout") && std::env::var_os("DISPLAY").is_some() && std::env::var_os("ATMOSIFY_WAYLAND").is_none() {
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::set_var("GDK_BACKEND", "x11");
            // On NVIDIA, WebKit can't allocate the GPU buffers it shares with GTK under X11
            // ("Failed to create GBM buffer") and pages stay black: share them through memory.
            if std::path::Path::new("/proc/driver/nvidia/version").exists() && std::env::var_os("WEBKIT_DMABUF_RENDERER_FORCE_SHM").is_none() {
                std::env::set_var("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1");
            }
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,atmosify=info".into()))
        .init();
    // The checkout window: a store's pages, opened by the Store tab's Buy.
    if std::env::args().nth(1).as_deref() == Some("--checkout") {
        if let Err(e) = checkout::run(std::env::args().nth(2)) {
            eprintln!("atmosify checkout: {e:#}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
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
            let mut library = player::PlayerApp::new(&cc.egui_ctx, cc.storage, Some(app.folder()));
            library.embedded = true;
            let mut store = store_tab::StoreTab::new(&cc.egui_ctx);
            if shot.is_some() {
                match std::env::var("ATMOSIFY_SHOT_TAB").as_deref() {
                    Ok("store") => app.settings.tab = Tab::Store,
                    Ok("library") => app.settings.tab = Tab::Library,
                    _ => app.settings.tab = Tab::Studio,
                }
                if let Ok(q) = std::env::var("ATMOSIFY_SHOT_SEARCH") {
                    store.start_search(q);
                }
            }
            let synced_folder = app.folder();
            Ok(Box::new(Gui { app, shot, library, store, synced_folder, queue_open: false, quit_dialog: false, quit_ok: false }))
        }),
    )
}
