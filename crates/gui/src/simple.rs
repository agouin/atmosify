//! Simple mode (DESIGN §14.2), the default view: pick a song, set the Faithful ↔ Wow slider,
//! preview it, and Atmosify it into the Atmosify folder, where the Library tab picks it up. Advanced mode
//! (every knob) is one click away and shares all state.

use std::path::Path;

use atmosify_engine::ingest::fmt_time;
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::app::{App, Mode, Output, SepStatus, SimpleOutput};
use crate::store_tab::StoreTab;
use crate::theme;

const COLUMN: f32 = 860.0;

/// `~/Music` instead of `/home/me/Music`.
pub fn tilde(p: &Path) -> String {
    if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
        && let Ok(rest) = p.strip_prefix(&home)
    {
        return if rest.as_os_str().is_empty() { "~".into() } else { format!("~/{}", rest.display()) };
    }
    p.display().to_string()
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(Color32::from_gray(28))
        .stroke(Stroke::new(1.0, Color32::from_gray(42)))
        .corner_radius(8.0)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).small().color(theme::MUTED)
}

// ── Top and status bars ─────────────────────────────────────────────────────────

pub fn top_bar(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Atmosify folder").color(theme::MUTED));
        let dir = app.folder();
        if ui
            .button(format!("📁 {}", tilde(&dir)))
            .on_hover_text("Renders go here, and the Library tab plays from here. Click to change.")
            .clicked()
        {
            app.pick_folder();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Advanced ▸").on_hover_text("Every knob, the timeline, per-layer edits, all export formats").clicked() {
                app.set_mode(Mode::Advanced);
            }
        });
    });
}

pub fn status_bar(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        let dot = |ok: bool| RichText::new("●").color(if ok { theme::ACCENT } else { theme::MUTED });
        match &app.receiver {
            Some(r) => {
                ui.label(dot(true));
                ui.label(muted(format!("Receiver: {} on {}", r.monitor().unwrap_or("HDMI"), r.hw()))).on_hover_text(r.describe());
            }
            None => {
                ui.label(dot(false));
                ui.label(muted("No HDMI receiver found (is the AVR on?)"));
            }
        }
        ui.separator();
        match &app.atmos {
            Some(c) => {
                ui.label(dot(true));
                ui.label(muted(format!("AWS Atmos ready · s3://{} · {} kbit/s", c.bucket, c.bitrate_kbps)));
            }
            None => {
                ui.label(dot(false));
                ui.label(muted("AWS Atmos not set up (run `atmosify atmos setup` once)"));
            }
        }
        if let Some(r) = &app.render {
            ui.separator();
            ui.label(muted(format!("preview {} · {:.1} LUFS · {} ms", r.out_layout.name, r.report.b_lufs, r.report.ms)));
        }
    });
}

// ── Body ────────────────────────────────────────────────────────────────────────

pub fn body(ui: &mut Ui, app: &mut App, store: &mut StoreTab) {
    egui::ScrollArea::vertical().id_salt("simple-scroll").show(ui, |ui| {
        let w = ui.available_width().min(COLUMN);
        let pad = ((ui.available_width() - w) / 2.0).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(pad);
            ui.vertical(|ui| {
                ui.set_width(w);
                ui.add_space(10.0);
                song_card(ui, app);
                ui.add_space(10.0);
                slider_card(ui, app);
                ui.add_space(10.0);
                output_card(ui, app);
                ui.add_space(14.0);
                action(ui, app);
                ui.add_space(14.0);
                card(ui, |ui| {
                    ui.label(RichText::new("Queue").strong()).on_hover_text("Shared with the Store: one song at a time, first in, first out");
                    ui.add_space(4.0);
                    store.queue_ui(ui);
                });
                ui.add_space(16.0);
            });
        });
    });
}

fn song_card(ui: &mut Ui, app: &mut App) {
    card(ui, |ui| {
        if app.picks.len() > 1 {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} songs", app.picks.len())).size(19.0).strong());
                ui.label(muted("all atmosified with the settings below · click one to preview it"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
                        app.clear_picks();
                    }
                    if ui.button("➕ Add songs…").clicked() {
                        app.add_dialog();
                    }
                });
            });
            egui::ScrollArea::vertical().id_salt("song-list").max_height(190.0).min_scrolled_height(190.0).show(ui, |ui| song_list(ui, app, false));
            ui.separator();
            if app.open_path.is_none() {
                return;
            }
        }
        if let Some(p) = app.load_progress.clone() {
            let (stage, f) = p.get();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Opening…").strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        p.cancel();
                        app.load_progress = None;
                        app.open_path = None;
                        if app.picks.len() == 1 {
                            app.picks.clear();
                        }
                    }
                });
            });
            ui.add(egui::ProgressBar::new(f).text(stage).desired_width(ui.available_width()));
            ui.label(muted("Decoding and analysing; decoded audio is cached, so reopening is fast."));
            return;
        }
        let Some(t) = app.track.clone() else {
            drop_zone(ui, app);
            return;
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(t.display_name()).size(19.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if app.picks.len() <= 1 {
                    if ui.button("Change song…").clicked() {
                        app.open_dialog();
                    }
                    if ui.button("➕ Add songs…").on_hover_text("Atmosify several songs with the same settings").clicked() {
                        app.add_dialog();
                    }
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new(t.probe.summary()).color(theme::MUTED));
            let (txt, col, tip) = if t.qa.lossless {
                ("✓ lossless", theme::ACCENT, "A lossless source: the best starting point")
            } else {
                ("⚠ lossy source", theme::WARN, "MP3/AAC: separation and placement work, but a lossless copy sounds cleaner in 3D")
            };
            ui.label(RichText::new(txt).color(col)).on_hover_text(tip);
            if ui.add(egui::Button::new(muted("QA")).small()).on_hover_text("Source quality report").clicked() {
                app.dialogs.about_qa = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            stems_status(ui, app);
            if let Some(a) = app.analysis() {
                ui.separator();
                let bpm = a.tempo_bpm.map(|b| format!("{b:.0} BPM · ")).unwrap_or_default();
                ui.label(muted(format!("{bpm}{} sections", a.sections.len())))
                    .on_hover_text("The song's structure drives how the mix evolves (verse, chorus, bridge…)");
            }
        });
        ui.add_space(4.0);
        waveform(ui, app);
        ui.add_space(2.0);
        preview_row(ui, app);
    });
}

/// The selected songs: click one to preview it, ✕ to leave it out. `compact`: names only.
pub fn song_list(ui: &mut Ui, app: &mut App, compact: bool) {
    let (mut open, mut remove) = (None, None);
    for p in &app.picks {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("✕").on_hover_text("Leave this song out").clicked() {
                    remove = Some(p.path.clone());
                }
                if !compact {
                    match &p.info {
                        None => {
                            ui.label(muted("reading…"));
                        }
                        Some(Ok(s)) => {
                            ui.label(RichText::new(&s.summary).small().color(if s.lossless { theme::MUTED } else { theme::WARN }))
                                .on_hover_text(if s.lossless { "Lossless" } else { "A lossy source: a lossless copy sounds cleaner in 3D" });
                        }
                        Some(Err(_)) => {
                            ui.label(RichText::new("can't be read: skipped").small().color(theme::ERROR));
                        }
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let name = p.name();
                    let on = app.open_path.as_ref() == Some(&p.path);
                    let mut text = RichText::new(&name);
                    if compact {
                        text = text.small();
                    }
                    if p.failed().is_some() {
                        text = text.color(theme::ERROR);
                    }
                    let r = ui.add_enabled(p.failed().is_none(), egui::Button::selectable(on, text).truncate());
                    if r.on_hover_text(p.failed().map_or_else(|| format!("Preview {name}"), str::to_string)).clicked() {
                        open = Some(p.path.clone());
                    }
                });
            });
        });
    }
    if let Some(p) = open {
        app.preview_pick(p);
    }
    if let Some(p) = remove {
        app.remove_pick(&p);
    }
}

fn drop_zone(ui: &mut Ui, app: &mut App) {
    let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 130.0), Sense::click());
    let p = ui.painter();
    let c = if hovering || resp.hovered() { theme::ACCENT } else { Color32::from_gray(70) };
    p.rect_filled(rect, 6.0, if hovering { theme::ACCENT_DIM.gamma_multiply(0.5) } else { Color32::from_gray(22) });
    p.rect_stroke(rect, 6.0, Stroke::new(1.5, c), StrokeKind::Inside);
    p.text(rect.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, "Drop songs here", FontId::proportional(20.0), Color32::from_gray(220));
    p.text(
        rect.center() + vec2(0.0, 16.0),
        Align2::CENTER_CENTER,
        "one or many, or a folder · or click to choose".to_string(),
        FontId::proportional(13.0),
        theme::MUTED,
    );
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        app.open_dialog();
    }
}

fn stems_status(ui: &mut Ui, app: &mut App) {
    match app.sep.clone() {
        SepStatus::Running(plan, p) => {
            let (stage, f) = p.get();
            // One separation at a time: the queue may have the GPU.
            let text = if stage == atmosify_engine::separate::WAITING { "Stems: waiting for the queue".to_string() } else { format!("Separating stems {:.0}%", f * 100.0) };
            ui.label(RichText::new(text).small().color(theme::ACCENT)).on_hover_text(format!(
                "{} · {stage}\n\nVocals, drums, bass and the rest are placed one by one. The preview plays the DSP-only version until they're ready; stems are cached per song.",
                plan.describe()
            ));
        }
        SepStatus::Ready(d) => {
            let live = app.stems_live();
            ui.label(RichText::new(format!("✓ stems: {}", d.names.join(" · "))).small().color(if live { theme::ACCENT } else { theme::MUTED }))
                .on_hover_text(d.plan.describe());
        }
        SepStatus::NoModel => {
            ui.label(RichText::new("No separation model installed: DSP-only").small().color(theme::WARN))
                .on_hover_text("Install HTDemucs once (Advanced ▸ Stems & separation ▸ Models…)");
        }
        SepStatus::Failed(e) => {
            ui.label(RichText::new("Stem separation failed").small().color(theme::ERROR)).on_hover_text(e);
            if ui.small_button("Retry").clicked() {
                app.retry_stems();
            }
        }
        SepStatus::Off => {
            ui.label(muted("DSP-only (no stems at this setting)"));
        }
    }
}

/// Waveform with the sections above it; click or drag to seek.
fn waveform(ui: &mut Ui, app: &mut App) {
    let dur = app.duration_s().max(1e-6);
    let (full, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), Sense::click_and_drag());
    let p = ui.painter_at(full);
    let strip = egui::Rect::from_min_max(full.min, pos2(full.right(), full.top() + 16.0));
    let wave = egui::Rect::from_min_max(pos2(full.left(), strip.bottom() + 2.0), full.max);
    p.rect_filled(wave, 4.0, Color32::from_gray(16));
    let to_x = |t: f64| full.left() + (t / dur) as f32 * full.width();
    if let Some(a) = app.analysis() {
        for s in &a.sections {
            let r = egui::Rect::from_min_max(pos2(to_x(s.start_s) + 0.5, strip.top()), pos2(to_x(s.end_s) - 0.5, strip.bottom()));
            let c = theme::section_color(&s.label);
            p.rect_filled(r, 2.0, c.gamma_multiply(0.55));
            p.rect_filled(egui::Rect::from_min_max(pos2(r.left(), wave.top()), pos2(r.right(), wave.bottom())), 0.0, c.gamma_multiply(0.06));
            let name = s.label.name();
            if r.width() > 9.0 * name.len() as f32 {
                p.text(r.center(), Align2::CENTER_CENTER, name, FontId::proportional(10.5), Color32::from_gray(235));
            }
        }
    }
    if let Some(track) = &app.track {
        let ov = &track.overview;
        let n = ov.min.len().max(1);
        let cols = wave.width().max(1.0) as usize;
        let mid = wave.center().y;
        let peak = ov.max.iter().chain(ov.min.iter()).fold(0f32, |m, v| m.max(v.abs())).max(1.0 / 8.0);
        let h = wave.height() * 0.48 / peak;
        let color = if app.b_active { theme::ACCENT } else { theme::A_COLOR };
        for c in 0..cols {
            let b0 = c * n / cols;
            let b1 = ((c + 1) * n / cols).max(b0 + 1).min(n);
            let (mut lo, mut hi, mut rms) = (0f32, 0f32, 0f32);
            for b in b0..b1 {
                lo = lo.min(ov.min[b]);
                hi = hi.max(ov.max[b]);
                rms = rms.max(ov.rms[b]);
            }
            let x = wave.left() + c as f32 + 0.5;
            p.line_segment([pos2(x, mid - hi * h), pos2(x, mid - lo * h)], Stroke::new(1.0, color.gamma_multiply(0.4)));
            p.line_segment([pos2(x, mid - rms * h), pos2(x, mid + rms * h)], Stroke::new(1.0, color));
        }
    }
    let x = to_x(app.position_s());
    p.line_segment([pos2(x, full.top()), pos2(x, full.bottom())], Stroke::new(1.5, Color32::WHITE));
    if let Some(pos) = resp.hover_pos() {
        let t = ((pos.x - full.left()) / full.width()) as f64 * dur;
        let sec = app.analysis().and_then(|a| a.section_at(t).map(|i| a.sections[i].title())).map(|s| format!(" · {s}")).unwrap_or_default();
        p.text(pos2(pos.x + 6.0, wave.top() + 2.0), Align2::LEFT_TOP, format!("{}{sec}", fmt_time(t)), FontId::monospace(11.0), Color32::from_gray(210));
    }
    if (resp.clicked() || resp.dragged()) && let Some(pos) = resp.interact_pointer_pos() {
        app.seek(((pos.x - full.left()) / full.width()).clamp(0.0, 1.0) as f64 * dur);
    }
}

fn preview_row(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        let playing = app.is_playing();
        let ready = app.bufs.is_some();
        let icon = if playing || app.play_retry.is_some() { "⏸" } else { "▶" };
        if ui
            .add_enabled(ready, egui::Button::new(RichText::new(icon).size(16.0)).min_size(vec2(34.0, 26.0)))
            .on_hover_text("Preview (Space): plays live, re-rendered as you move the slider")
            .clicked()
        {
            app.toggle_play();
        }
        ui.label(RichText::new(format!("{} / {}", fmt_time(app.position_s()), fmt_time(app.duration_s()))).monospace());
        let a = ui.add(egui::Button::new("Original").selected(!app.b_active));
        if a.on_hover_text("The original stereo, loudness-matched (A)").clicked() {
            app.set_b(false);
        }
        let b = ui.add(egui::Button::new("Atmosified").selected(app.b_active));
        if b.on_hover_text("The immersive render (B)").clicked() {
            app.set_b(true);
        }
        if app.render_progress.is_some() || app.dirty_at.is_some() {
            ui.add(egui::Spinner::new().size(14.0));
            ui.label(muted("updating preview…"));
        }
        if app.play_retry.is_some() {
            ui.label(muted("waiting for the HDMI output…"));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut pick = None;
            egui::ComboBox::from_id_salt("simple-output").selected_text(app.settings.output.label(&app.room)).width(200.0).show_ui(ui, |ui| {
                for o in [Output::Hdmi, Output::Stereo, Output::Headphones] {
                    if ui.selectable_label(app.settings.output == o, o.label(&app.room)).clicked() {
                        pick = Some(o);
                    }
                }
            });
            if let Some(o) = pick {
                app.set_output(o);
            }
            ui.label(muted("preview on"));
            if let Some(e) = &app.player_error {
                ui.label(RichText::new("●").color(theme::ERROR)).on_hover_text(e);
            }
        });
    });
}

// ── Faithful ↔ Wow ──────────────────────────────────────────────────────────────

/// Snap to the anchors (Max Faithful, Balanced, Max Wow) within this distance.
const SNAP: f32 = 0.025;

fn slider_card(ui: &mut Ui, app: &mut App) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("How immersive?").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let name = if app.is_custom() { "Custom (Advanced)".to_string() } else { app.character_name() };
                ui.label(RichText::new(name).size(15.0).strong().color(theme::ACCENT));
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Faithful").color(Color32::from_gray(200)));
            let label_w = 56.0;
            let w = (ui.available_width() - label_w - ui.spacing().item_spacing.x).max(100.0);
            ui.spacing_mut().slider_width = w;
            ui.spacing_mut().slider_rail_height = 10.0;
            ui.spacing_mut().interact_size.y = 26.0;
            let mut t = app.character;
            let r = ui.add(egui::Slider::new(&mut t, 0.0..=1.0).show_value(false));
            if r.changed() {
                for a in [0.0, 0.5, 1.0] {
                    if (t - a).abs() < SNAP {
                        t = a;
                    }
                }
                app.set_character_force(t);
            }
            r.on_hover_text(format!("{:.0}% · snaps to Max Faithful, Balanced and Max Wow", app.character * 100.0));
            ui.label(RichText::new("Wow").color(Color32::from_gray(200)));
        });
        // Tick marks under the anchors.
        let desc = nearest_anchor_desc(app);
        ui.label(RichText::new(desc).color(Color32::from_gray(190)));
        ui.label(muted(facts(app)));
        if app.is_custom() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Using Advanced settings ({}{})", app.preset_name(), if app.modified().is_empty() { "" } else { ", modified" }))
                        .small()
                        .color(theme::MODIFIED),
                );
                if ui.small_button("Back to the slider").on_hover_text("Drop the Advanced edits; use exactly what the slider sets").clicked() {
                    app.reset_to_slider();
                }
            });
        }
    });
}

fn nearest_anchor_desc(app: &App) -> String {
    let t = app.character;
    let id = if t < 0.25 {
        "max-faithful"
    } else if t < 0.75 {
        "balanced"
    } else {
        "max-wow"
    };
    app.lib.get(id).map(|p| p.description.clone()).unwrap_or_default()
}

fn facts(app: &App) -> String {
    let p = &app.params;
    let pct = |id: &str| format!("{:.0}%", p.f(id) * 100.0);
    let stems = if p.b("use_stems") { format!("stems {}", p.choice("separation_quality")) } else { "no stems".into() };
    format!(
        "Immersion {} · heights {:+.0} dB · surrounds {:+.0} dB · ambience overhead {} · section moves {} · motion {} · {stems}",
        pct("immersion"),
        p.f("height_level"),
        p.f("surround_level"),
        pct("ambience_height_share"),
        pct("director_depth"),
        pct("motion"),
    )
}

// ── Output and the Atmosify button ──────────────────────────────────────────────

fn output_card(ui: &mut Ui, app: &mut App) {
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Make").strong());
            for o in SimpleOutput::ALL {
                let enabled = !o.uses_atmos() || app.atmos.is_some();
                let r = ui.add_enabled(enabled, egui::Button::new(o.label(&app.room)).selected(app.settings.simple_output == o));
                let r = if enabled { r } else { r.on_disabled_hover_text("Needs the one-time AWS setup: run `atmosify atmos setup` in a terminal") };
                if r.clicked() {
                    app.settings.simple_output = o;
                }
            }
        });
        let feed = app.room.atmos_layout().name;
        let live = app.room.live_layout().name;
        let out = app.settings.simple_output;
        if out.uses_atmos() {
            let cost = match (app.songs().count(), app.atmos_estimate()) {
                (1, Some(usd)) => format!("≈ ${usd:.2} for this song"),
                (n, Some(usd)) if n > 1 => format!("≈ ${usd:.2} for {n} songs"),
                _ => "≈ $0.01 per minute of audio".into(),
            };
            ui.label(muted(format!(
                "Dolby Atmos (DD+ JOC, .mp4): a {feed} mix encoded by Dolby's encoder in AWS MediaConvert · {cost}, billed to your AWS account · ~1–2 min a song. The Library bitstreams it to the AVR."
            )));
        }
        if out != SimpleOutput::Atmos {
            ui.label(muted(format!("{live} lossless (24-bit FLAC): plays as 8-channel PCM over HDMI; keep the AVR in Straight.")));
        }
        if out == SimpleOutput::Both {
            ui.label(muted("The AVR plays Atmos at its dialnorm, about 20 dB quieter than the PCM file; the Library level-matches them."));
        }
        ui.horizontal(|ui| {
            ui.label(muted(format!("Saves to {}", tilde(&app.folder()))));
        });
    });
}

fn action(ui: &mut Ui, app: &mut App) {
    ui.vertical_centered(|ui| {
        let out = app.settings.simple_output;
        let atmos_missing = out.uses_atmos() && app.atmos.is_none();
        let n = app.songs().count();
        let can = n > 0 && !app.probing() && !atmos_missing;
        let mut text = if n > 1 { format!("✦  Atmosify {n} songs") } else { "✦  Atmosify".to_string() };
        if out.uses_atmos()
            && n > 0
            && let Some(usd) = app.atmos_estimate()
        {
            text.push_str(&format!("   ≈ ${usd:.2}"));
        }
        let b = egui::Button::new(RichText::new(text).size(18.0).strong().color(if can { Color32::BLACK } else { theme::MUTED }))
            .fill(if can { theme::ACCENT } else { Color32::from_gray(40) })
            .min_size(vec2(260.0, 46.0))
            .corner_radius(8.0);
        let r = ui.add_enabled(can, b);
        let r = if n == 0 {
            r.on_disabled_hover_text("Choose a song first")
        } else if atmos_missing {
            r.on_disabled_hover_text("Real Atmos needs the one-time AWS setup: run `atmosify atmos setup`")
        } else {
            r.on_hover_text(format!("Add to the queue: {} into {}", out.label(&app.room), tilde(&app.folder())))
        };
        if r.clicked() {
            app.export();
        }
        if !app.exported.is_empty() {
            ui.add_space(8.0);
            let files = app.exported.clone();
            for f in &files {
                ui.label(RichText::new(format!("✓ {}", f.file_name().unwrap_or_default().to_string_lossy())).color(theme::ACCENT)).on_hover_text(f.display().to_string());
            }
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - 300.0).max(0.0) / 2.0);
                ui.label(muted("Ready in the Library"));
                if ui.small_button("▶ Play").clicked() {
                    let play = files.iter().find(|f| f.extension().is_some_and(|e| e == "mp4")).or(files.first()).cloned();
                    app.open_library(play);
                }
                if ui.small_button("📁 Show folder").clicked()
                    && let Some(d) = files.first().and_then(|f| f.parent())
                {
                    app.show_folder(d);
                }
            });
        }
    });
}
