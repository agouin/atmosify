//! Panels of the Advanced-mode window (DESIGN §14.1).

use atmosify_core::{Group, Kind, ParamDef, ParamSchema, Unit, Value};
use atmosify_engine::ingest::fmt_time;
use atmosify_engine::qa::Severity;
use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};

use crate::app::{App, Output};
use crate::theme;

// ── Top bar ─────────────────────────────────────────────────────────────────────

pub fn top_bar(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        if ui.button("📂 Open…").clicked() {
            app.open_dialog();
        }
        match &app.track {
            Some(t) => {
                ui.label(RichText::new(t.display_name()).strong());
                ui.label(RichText::new(format!("· {}", t.probe.summary())).color(theme::MUTED));
                let (txt, col) = if t.qa.lossless { ("✓ lossless", theme::ACCENT) } else { ("⚠ lossy", theme::WARN) };
                ui.label(RichText::new(txt).color(col));
                let worst = t.qa.findings.iter().map(|f| f.severity).max_by_key(|s| *s as u8).unwrap_or(Severity::Info);
                let (label, color) = match worst {
                    Severity::Info => ("QA ✓", theme::MUTED),
                    Severity::Warn => ("QA ⚠", theme::WARN),
                    Severity::Strong => ("QA ⚠⚠", theme::ERROR),
                };
                if ui.add(egui::Button::new(RichText::new(label).color(color)).small()).on_hover_text("Source quality report").clicked() {
                    app.dialogs.about_qa = true;
                }
            }
            None => {
                ui.label(RichText::new("No song loaded · drop a file anywhere").color(theme::MUTED));
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("⚙").on_hover_text("Settings: room profile, HDMI device").clicked() {
                app.dialogs.settings = true;
            }
            ui.menu_button("Project ▾", |ui| {
                if ui.add_enabled(app.track.is_some(), egui::Button::new("Save project…")).clicked() {
                    app.save_project();
                    ui.close();
                }
                if ui.button("Open project…").clicked() {
                    app.load_project_dialog();
                    ui.close();
                }
            });
        });
    });
}

// ── Character / preset row ──────────────────────────────────────────────────────

pub fn character_row(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Character").strong());
        for (id, name) in [("max-faithful", "Max Faithful"), ("balanced", "Balanced"), ("max-wow", "Max Wow")] {
            let on = app.preset_id == id;
            let label = if on { format!("● {name}") } else { name.to_string() };
            if ui.add(egui::Button::new(label).selected(on)).clicked() {
                app.select_preset(id);
            }
        }
        ui.separator();
        ui.label("Preset");
        let current = app.preset_name();
        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("preset").selected_text(current).width(170.0).show_ui(ui, |ui| {
            for p in &app.lib.presets {
                let r = ui.selectable_label(app.preset_id == p.id, &p.name);
                let r = if p.description.is_empty() { r } else { r.on_hover_text(&p.description) };
                if r.clicked() {
                    pick = Some(p.id.clone());
                }
            }
        });
        if let Some(id) = pick {
            app.select_preset(&id);
        }
        let n = app.modified().len();
        if n > 0 {
            ui.label(RichText::new(format!("● {n} modified")).color(theme::MODIFIED));
        } else {
            ui.label(RichText::new("unmodified").color(theme::MUTED));
        }
        if ui.add_enabled(n > 0, egui::Button::new("Reset")).clicked() {
            app.reset_params();
        }
        if ui.button("Save as…").clicked() {
            app.dialogs.preset_name = format!("{} (mine)", app.preset_name());
            app.dialogs.save_preset = true;
        }
        if ui.add_enabled(app.track.is_some(), egui::Button::new("📌 Snapshot")).on_hover_text("Save “I like this” for the future Simple mode (P)").clicked() {
            app.dialogs.snapshot = true;
        }
    });
    ui.horizontal(|ui| {
        ui.label(RichText::new("Faithful ↔ Wow (preview of the future one-slider mode)").small().color(theme::MUTED));
        let mut t = app.character;
        let r = ui.add(egui::Slider::new(&mut t, 0.0..=1.0).show_value(false));
        if r.changed() {
            app.set_character(t);
        }
        r.on_hover_text("Interpolates every knob through the three anchors (§9.6). Overrides the preset's values.");
        if app.engine == atmosify_core::EngineKind::ClassicMatrix {
            ui.label(RichText::new("Classic Matrix reference engine: only Immersion, levels, share and LFE apply").small().color(theme::WARN));
        }
    });
}

// ── Knobs ───────────────────────────────────────────────────────────────────────

fn knob(ui: &mut Ui, app: &mut App, d: &ParamDef) {
    let cur = app.params.get(d.id).cloned().unwrap_or_else(|| d.default.clone());
    let preset = app.preset_values.get(d.id).cloned().unwrap_or_else(|| d.default.clone());
    let modified = !crate::app::same(&cur, &preset);
    let inert = d.phase > 1;
    let mut new: Option<Value> = None;
    ui.horizontal(|ui| {
        let dot = if modified { RichText::new("●").color(theme::MODIFIED) } else { RichText::new("●").color(Color32::TRANSPARENT) };
        ui.label(dot);
        let mut label = RichText::new(d.label);
        if inert {
            label = label.color(theme::MUTED);
        }
        let lr = ui
            .allocate_ui_with_layout(egui::vec2(150.0, 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_width(150.0);
                ui.add(egui::Label::new(label).truncate().sense(egui::Sense::click()))
            })
            .inner;
        let mut tip = d.help.to_string();
        if inert {
            tip = format!("{tip}\n\nStored with presets and projects; audible from Phase {} ({}).", d.phase, if d.phase == 2 { "neural stems" } else { "structure analysis" });
        }
        tip.push_str(&format!("\n\nPreset value: {} · double-click to reset", d.format(&preset)));
        if lr.on_hover_text(tip.trim()).double_clicked() {
            new = Some(preset.clone());
        }
        match (&d.kind, &cur) {
            (Kind::Num { min, max, step, unit, neg_inf_at_min }, Value::Num(v)) => {
                let mut x = *v;
                let (min, max, step, unit, ninf) = (*min, *max, *step, *unit, *neg_inf_at_min);
                let fmt_def = d.clone();
                let s = egui::Slider::new(&mut x, min..=max)
                    .step_by(step as f64)
                    .custom_formatter(move |v, _| fmt_def.format(&Value::Num(v as f32)))
                    .custom_parser(move |s| {
                        let t = s.trim().trim_end_matches(|c: char| c.is_alphabetic() || c == '%' || c == '°').trim();
                        if ninf && (t.contains('∞') || t.eq_ignore_ascii_case("-inf")) {
                            return Some(min as f64);
                        }
                        let v: f64 = t.replace('−', "-").parse().ok()?;
                        Some(if unit == Unit::Percent { v / 100.0 } else { v })
                    });
                if ui.add(s).changed() {
                    new = Some(Value::Num(x));
                }
            }
            (Kind::Choice(opts), Value::Choice(c)) => {
                egui::ComboBox::from_id_salt(d.id).selected_text(c.as_str()).width(150.0).show_ui(ui, |ui| {
                    for o in opts.iter() {
                        if ui.selectable_label(c == o, *o).clicked() {
                            new = Some(Value::Choice(o.to_string()));
                        }
                    }
                });
            }
            (Kind::Bool, Value::Bool(b)) => {
                let mut x = *b;
                if ui.checkbox(&mut x, "").changed() {
                    new = Some(Value::Bool(x));
                }
            }
            _ => {
                ui.label("?");
            }
        }
        if inert {
            ui.label(RichText::new(format!("P{}", d.phase)).small().color(theme::MUTED));
        }
    });
    if let Some(v) = new {
        app.set_param(d.id, v);
    }
}

pub fn knobs(ui: &mut Ui, app: &mut App) {
    let schema = ParamSchema::get();
    for g in Group::ALL {
        let defs: Vec<&ParamDef> = schema.in_group(g).collect();
        let n_mod = defs.iter().filter(|d| app.is_modified(d.id)).count();
        let title = if n_mod > 0 { format!("{}  ● {n_mod}", g.label()) } else { g.label().to_string() };
        egui::CollapsingHeader::new(RichText::new(title).strong())
            .id_salt(g.label())
            .default_open(g == Group::Spatial)
            .show(ui, |ui| {
                for d in defs {
                    knob(ui, app, d);
                }
            });
    }
    egui::CollapsingHeader::new(RichText::new("Per-layer").strong()).id_salt("per-layer").show(ui, |ui| {
        ui.label(RichText::new("Per-layer gain, EQ, position, size and anchor overrides arrive with stems (Phase 2), when layers become instruments.").small().color(theme::MUTED));
        if let Some(r) = &app.render {
            egui::ScrollArea::vertical().max_height(220.0).id_salt("objects").show(ui, |ui| {
                egui::Grid::new("objs").striped(true).num_columns(4).show(ui, |ui| {
                    for o in &r.scene.objects {
                        ui.label(RichText::new("●").color(theme::role_color(o.role)));
                        ui.label(RichText::new(&o.name).small());
                        let p = o.first_pos();
                        ui.label(RichText::new(format!("{:+.2} {:+.2} {:.2}", p.x, p.y, p.z)).small().monospace());
                        ui.label(RichText::new(format!("{:+.1} dB", o.first_gain_db().max(-99.0))).small().monospace());
                        ui.end_row();
                    }
                });
            });
        }
    });
}

// ── Export ──────────────────────────────────────────────────────────────────────

pub fn export_panel(ui: &mut Ui, app: &mut App) {
    ui.label(RichText::new("Export").strong());
    for (id, label, tip) in [
        ("5.1.2-rh", "5.1.2-RH", "Your live layout: a standard 7.1 file whose backs are the rear heights"),
        ("5.1.2-fh", "5.1.2-FH", "Front heights (TFL/TFR)"),
        ("5.1", "5.1", ""),
        ("7.1", "7.1", ""),
        ("5.1.4", "5.1.4", "The MediaConvert Atmos feed / RX-A6A layout (WAV, > 8 ch)"),
        ("7.1.4", "7.1.4", ""),
        ("9.1.6", "9.1.6", "Wides/top-middles have no WAV mask bit: see the sidecar"),
        ("binaural", "Binaural", "Headphones: spherical-head model (SOFA HRIRs later)"),
        ("stereo", "Stereo", "Original (remastered): the identity render + tone + master"),
    ] {
        let mut on = app.settings.export_targets.contains(id);
        let r = ui.checkbox(&mut on, label);
        let r = if tip.is_empty() { r } else { r.on_hover_text(tip) };
        if r.changed() {
            if on {
                app.settings.export_targets.insert(id.to_string());
            } else {
                app.settings.export_targets.remove(id);
            }
        }
    }
    ui.add_enabled(false, egui::Checkbox::new(&mut false, "Real Atmos (AWS)"))
        .on_disabled_hover_text("Phase 5 helper: 5.1.4 channel WAVs → S3 → MediaConvert EAC3_ATMOS (DESIGN §13.3). Recipe validated; app integration pending.");
    ui.separator();
    ui.horizontal(|ui| {
        ui.selectable_value(&mut app.settings.export_flac, true, "FLAC");
        ui.selectable_value(&mut app.settings.export_flac, false, "WAV");
    });
    ui.label(RichText::new("> 8 ch always WAV").small().color(theme::MUTED));
    ui.horizontal(|ui| {
        for b in [16u8, 24, 32] {
            ui.selectable_value(&mut app.settings.export_bits, b, if b == 32 { "32f".to_string() } else { b.to_string() });
        }
    });
    ui.label(RichText::new("48 kHz project rate").small().color(theme::MUTED));
    let dir = app
        .settings
        .export_dir
        .clone()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "next to the song /atmosify".into());
    if ui.button("📁 Folder…").on_hover_text(dir.clone()).clicked()
        && let Some(d) = rfd::FileDialog::new().pick_folder() {
            app.settings.export_dir = Some(d);
        }
    ui.label(RichText::new(dir).small().color(theme::MUTED));
    ui.add_space(6.0);
    match app.export_progress.clone() {
        Some(p) => {
            let (stage, f) = p.get();
            ui.add(egui::ProgressBar::new(f).text(stage).desired_width(140.0));
            if ui.button("Cancel").clicked() {
                p.cancel();
            }
        }
        None => {
            if ui.add_enabled(app.track.is_some(), egui::Button::new(RichText::new("⏺ Render").strong()).min_size(egui::vec2(120.0, 28.0))).clicked() {
                app.export();
            }
        }
    }
    for f in &app.exported {
        ui.label(RichText::new(f.file_name().unwrap_or_default().to_string_lossy()).small()).on_hover_text(f.display().to_string());
    }
    if let Some(r) = &app.render {
        ui.separator();
        ui.label(RichText::new("Live render").strong());
        let rep = &r.report;
        egui::Grid::new("report").num_columns(2).show(ui, |ui| {
            ui.label("B");
            ui.label(format!("{:.1} LUFS", rep.b_lufs));
            ui.end_row();
            ui.label("target");
            ui.label(format!("{:.1} LUFS", rep.target_lufs));
            ui.end_row();
            ui.label("true peak");
            ui.label(format!("{:.1} dBTP", rep.b_true_peak_db));
            ui.end_row();
            ui.label("limiter");
            ui.label(format!("{:.1} dB", rep.limiter_gr_db));
            ui.end_row();
            ui.label("A trim");
            ui.label(format!("{:+.1} dB", rep.a_gain_db));
            ui.end_row();
            ui.label("objects");
            ui.label(format!("{}", rep.objects));
            ui.end_row();
            ui.label("render");
            ui.label(format!("{} ms", rep.ms));
            ui.end_row();
        });
    }
}

// ── Transport ───────────────────────────────────────────────────────────────────

pub fn transport(ui: &mut Ui, app: &mut App) {
    ui.horizontal(|ui| {
        let playing = app.is_playing();
        let ready = app.bufs.is_some();
        if ui.add_enabled(ready, egui::Button::new(RichText::new(if playing { "⏸" } else { "▶" }).size(18.0)).min_size(egui::vec2(36.0, 28.0))).on_hover_text("Play/pause (Space)").clicked() {
            app.toggle_play();
        }
        ui.label(RichText::new(format!("{} / {}", fmt_time(app.position_s()), fmt_time(app.duration_s()))).monospace());
        ui.separator();
        let a = ui.add(egui::Button::new(RichText::new("A  Original").color(if !app.b_active { Color32::BLACK } else { theme::A_COLOR })).selected(!app.b_active));
        if a.on_hover_text("A: the original stereo, loudness-matched (A key)").clicked() {
            app.set_b(false);
        }
        let b = ui.add(egui::Button::new(RichText::new("B  Immersive").color(if app.b_active { Color32::BLACK } else { theme::ACCENT })).selected(app.b_active));
        if b.on_hover_text("B: the immersive render (B key)").clicked() {
            app.set_b(true);
        }
        if let Some(r) = &app.render {
            ui.label(RichText::new(format!("loudness-matched (A {:+.1} dB)", r.report.a_gain_db)).small().color(theme::MUTED));
        }
        ui.separator();
        let mut lp = app.loop_on;
        if ui.toggle_value(&mut lp, "⟲ Loop").on_hover_text("Preview loop (right-drag on the waveform to set it)").changed() {
            app.set_loop(lp, None);
        }
        if let Some(p) = &app.render_progress {
            let (stage, f) = p.get();
            ui.add(egui::ProgressBar::new(f).text(stage).desired_width(160.0));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut pick = None;
            egui::ComboBox::from_id_salt("output").selected_text(app.settings.output.label(&app.room)).width(250.0).show_ui(ui, |ui| {
                for o in Output::ALL {
                    if ui.selectable_label(app.settings.output == o, o.label(&app.room)).clicked() {
                        pick = Some(o);
                    }
                }
            });
            if let Some(o) = pick {
                app.set_output(o);
            }
            ui.label("Out:");
            let status = match (&app.player, &app.player_error) {
                (_, Some(_)) => RichText::new("● error").color(theme::ERROR).into(),
                (Some(p), None) => {
                    let st = p.status();
                    let mut t = st.description.clone();
                    if let Some(c) = st.chmap_readback {
                        t.push_str(&format!("\nchmap (driver readback): {c}"));
                    }
                    if st.xruns > 0 {
                        t.push_str(&format!("\nxruns: {}", st.xruns));
                    }
                    ui.label(RichText::new("● live").color(theme::ACCENT)).on_hover_text(t);
                    None
                }
                (None, None) => Some(RichText::new("○ idle").color(theme::MUTED)),
            };
            if let Some(s) = status {
                let r = ui.label(s);
                if let Some(e) = &app.player_error {
                    r.on_hover_text(e);
                }
            }
        });
    });
    if app.settings.output == Output::Hdmi {
        ui.label(
            RichText::new(format!(
                "Keep the AVR in Straight for discrete {} (DSur/Neural:X switch the amp pair to front presence and upmix).",
                app.room.live_layout().name
            ))
            .small()
            .color(theme::MUTED),
        );
    }
}

// ── Dialogs, overlays ───────────────────────────────────────────────────────────

pub fn dialogs(ctx: &egui::Context, app: &mut App) {
    if app.dialogs.snapshot {
        let mut open = true;
        let mut save = false;
        egui::Window::new("📌 Snapshot").collapsible(false).resizable(false).open(&mut open).show(ctx, |ui| {
            ui.label("Where on Faithful ↔ Wow would you put what you're hearing?");
            ui.add(egui::Slider::new(&mut app.dialogs.snapshot_slider, 0.0..=1.0).custom_formatter(|v, _| {
                if v < 0.2 { "faithful".into() } else if v > 0.8 { "wow".into() } else { format!("{:.0}%", v * 100.0) }
            }));
            ui.label("Note (optional)");
            ui.text_edit_singleline(&mut app.dialogs.snapshot_note);
            ui.label(RichText::new("Saved locally with the track, preset and every knob value; feeds Simple mode (§9.6).").small().color(theme::MUTED));
            if ui.button("Save snapshot").clicked() {
                save = true;
            }
        });
        if save {
            app.snapshot();
            open = false;
        }
        app.dialogs.snapshot = open;
    }
    if app.dialogs.save_preset {
        let mut open = true;
        let mut save = false;
        egui::Window::new("Save preset").collapsible(false).resizable(false).open(&mut open).show(ctx, |ui| {
            ui.text_edit_singleline(&mut app.dialogs.preset_name);
            ui.label(RichText::new("Stored as TOML in ~/.config/atmosify/presets").small().color(theme::MUTED));
            if ui.button("Save").clicked() {
                save = true;
            }
        });
        if save {
            let name = app.dialogs.preset_name.clone();
            app.save_preset(&name);
            open = false;
        }
        app.dialogs.save_preset = open;
    }
    if app.dialogs.settings {
        let mut open = true;
        egui::Window::new("Settings").collapsible(false).default_width(520.0).open(&mut open).show(ctx, |ui| {
            ui.label(RichText::new("Room profile").strong());
            ui.label(format!("{} ({})", app.room.name, app.room.id));
            if !app.room.description.is_empty() {
                ui.label(RichText::new(app.room.description.trim()).small().color(theme::MUTED));
            }
            ui.horizontal(|ui| {
                if ui.button("Load room TOML…").clicked() {
                    app.load_room_dialog();
                }
                if ui.button("Built-in living room").clicked() {
                    app.use_builtin_room();
                }
            });
            ui.separator();
            ui.label(RichText::new("HDMI output").strong());
            ui.horizontal(|ui| {
                ui.label("Device");
                let mut pick = None;
                egui::ComboBox::from_id_salt("hdmi-dev").selected_text(app.settings.hdmi_device.clone()).show_ui(ui, |ui| {
                    if ui.selectable_label(app.settings.hdmi_device == "auto", "auto (valid ELD, 8-ch LPCM)").clicked() {
                        pick = Some("auto".to_string());
                    }
                    for d in &app.hdmi {
                        if ui.selectable_label(app.settings.hdmi_device == d.hw(), d.describe()).clicked() {
                            pick = Some(d.hw());
                        }
                    }
                });
                if let Some(p) = pick {
                    app.settings.hdmi_device = p;
                    app.stop_playback();
                }
                if ui.button("Rescan").clicked() {
                    app.hdmi = atmosify_engine::hdmi::list();
                    app.receiver = atmosify_engine::hdmi::find_receiver(app.room.live.monitor_name.as_deref());
                }
            });
            match &app.receiver {
                Some(r) => {
                    ui.label(RichText::new(format!("Receiver: {}", r.describe())).color(theme::ACCENT));
                    if let Some(e) = &r.eld {
                        ui.label(RichText::new(e.formats.join(" · ")).small().color(theme::MUTED));
                    }
                }
                None => {
                    ui.label(RichText::new("No HDMI receiver with 8-ch LPCM found. Is the AVR on and HDMI-A-1 enabled as a display?").color(theme::WARN));
                }
            }
            ui.label(
                RichText::new("Atmosify opens the ALSA hw device directly (exclusive, bit-perfect) and sets the channel map itself; it refuses to play if the driver's readback differs.")
                    .small()
                    .color(theme::MUTED),
            );
        });
        app.dialogs.settings = open;
    }
    if app.dialogs.about_qa {
        let mut open = true;
        if let Some(t) = app.track.clone() {
            egui::Window::new("Source quality").collapsible(false).default_width(480.0).open(&mut open).show(ctx, |ui| {
                ui.label(format!(
                    "{:.1} LUFS · LRA {:.1} LU · {:.1} dBTP · L/R correlation {:.3} · content to {:.1} kHz",
                    t.qa.integrated_lufs,
                    t.qa.lra,
                    t.qa.true_peak_db,
                    t.qa.correlation,
                    t.qa.cutoff_hz / 1000.0
                ));
                ui.separator();
                for f in &t.qa.findings {
                    let c = match f.severity {
                        Severity::Info => theme::ACCENT,
                        Severity::Warn => theme::WARN,
                        Severity::Strong => theme::ERROR,
                    };
                    ui.label(RichText::new(&f.title).color(c).strong());
                    if !f.detail.is_empty() {
                        ui.label(RichText::new(&f.detail).small());
                    }
                }
            });
        }
        app.dialogs.about_qa = open;
    }
}

pub fn loading_overlay(ctx: &egui::Context, app: &mut App) {
    let Some(p) = app.load_progress.clone() else { return };
    egui::Window::new("Opening")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let (stage, f) = p.get();
            ui.label(&stage);
            ui.add(egui::ProgressBar::new(f).desired_width(320.0).show_percentage());
            ui.label(RichText::new("Decoded audio is cached; reopening is fast.").small().color(theme::MUTED));
            if ui.button("Cancel").clicked() {
                p.cancel();
                app.load_progress = None;
            }
        });
}

pub fn toasts(ctx: &egui::Context, app: &App) {
    if app.toasts.is_empty() {
        return;
    }
    egui::Area::new(egui::Id::unique("toasts")).anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -64.0]).show(ctx, |ui| {
        for t in &app.toasts {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(460.0);
                ui.label(RichText::new(&t.text).color(if t.error { theme::ERROR } else { Color32::from_gray(220) }));
            });
        }
    });
}
