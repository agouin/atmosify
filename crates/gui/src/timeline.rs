//! The timeline (DESIGN §14.1): sections, waveform with playhead and preview loop, beats and
//! events, stems.
//!
//! Sections are editable: click to select (the section editor is in *Sections & motion*),
//! double-click to play from there, drag a boundary to move it (snaps to downbeats; Shift: to
//! beats; Alt: free), right-click for label / split / merge / delete / Director off.
//! Low-confidence sections are hatched.

use std::sync::Arc;

use atmosify_core::analysis::{Analysis, SectionLabel};
use atmosify_engine::ingest::fmt_time;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::app::{App, SepStatus};
use crate::theme;

const LABEL_W: f32 = 74.0;

fn hatch(p: &egui::Painter, r: Rect, text: &str) {
    p.rect_filled(r, 2.0, Color32::from_gray(28));
    hatch_over(p, r, Color32::from_gray(40));
    p.text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(11.0), theme::MUTED);
}

fn hatch_over(p: &egui::Painter, r: Rect, c: Color32) {
    let step = 9.0;
    let mut x = r.left() - r.height();
    while x < r.right() {
        let a = pos2(x.max(r.left()), r.bottom() - (x.max(r.left()) - x));
        let b = pos2((x + r.height()).min(r.right()), r.bottom() - ((x + r.height()).min(r.right()) - x));
        p.line_segment([a, b], Stroke::new(1.0, c));
        x += step;
    }
}

fn lane(ui: &mut Ui, label: &str, h: f32) -> (Rect, egui::Painter) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(rect);
    p.text(pos2(rect.left() + 4.0, rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(12.0), theme::MUTED);
    (Rect::from_min_max(pos2(rect.left() + LABEL_W, rect.top()), rect.max), p)
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let dur = app.duration_s().max(1e-6);
    ui.spacing_mut().item_spacing.y = 2.0;
    let analysis = app.analysis();

    sections_lane(ui, app, analysis.as_ref(), dur);

    // Waveform.
    let (full, _) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::hover());
    let painter = ui.painter_at(full);
    painter.text(pos2(full.left() + 4.0, full.center().y), Align2::LEFT_CENTER, "Waveform", FontId::proportional(12.0), theme::MUTED);
    let wave = Rect::from_min_max(pos2(full.left() + LABEL_W, full.top()), full.max);
    let resp = ui.interact(wave, ui.scope_id().with("wave"), Sense::click_and_drag());
    painter.rect_filled(wave, 3.0, Color32::from_gray(16));
    let to_x = |t: f64| wave.left() + (t / dur) as f32 * wave.width();
    let to_t = |x: f32| ((x - wave.left()) / wave.width()) as f64 * dur;
    // Section tint behind the waveform.
    if let Some(a) = &analysis {
        for s in &a.sections {
            let r = Rect::from_min_max(pos2(to_x(s.start_s), wave.top()), pos2(to_x(s.end_s), wave.bottom()));
            painter.rect_filled(r, 0.0, theme::section_color(&s.label).gamma_multiply(0.08));
        }
    }
    if let Some(track) = &app.track {
        let ov = &track.overview;
        let n = ov.min.len().max(1);
        let cols = wave.width().max(1.0) as usize;
        let mid = wave.center().y;
        // Display-normalise to the overview's peak (up to ×8) so quiet tracks stay readable.
        let peak = ov.max.iter().chain(ov.min.iter()).fold(0f32, |m, v| m.max(v.abs())).max(1.0 / 8.0);
        let h = wave.height() * 0.48 / peak;
        let color = if app.b_active { theme::ACCENT } else { theme::A_COLOR };
        let rms_color = color.gamma_multiply(0.45);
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
            painter.line_segment([pos2(x, mid - hi * h), pos2(x, mid - lo * h)], Stroke::new(1.0, rms_color));
            painter.line_segment([pos2(x, mid - rms * h), pos2(x, mid + rms * h)], Stroke::new(1.0, color));
        }
    } else {
        painter.text(wave.center(), Align2::CENTER_CENTER, "Drop a song here, or Open…", FontId::proportional(14.0), theme::MUTED);
    }
    // Loop region.
    if let Some((a, b)) = app.loop_region {
        let lr = Rect::from_min_max(pos2(to_x(a), wave.top()), pos2(to_x(b), wave.bottom()));
        let fill = if app.loop_on { Color32::from_rgba_unmultiplied(79, 195, 199, 36) } else { Color32::from_rgba_unmultiplied(160, 160, 160, 18) };
        painter.rect_filled(lr, 0.0, fill);
        painter.rect_stroke(lr, 0.0, Stroke::new(1.0, fill.gamma_multiply(3.0)), StrokeKind::Inside);
    }
    // Playhead.
    let x = to_x(app.position_s());
    painter.line_segment([pos2(x, wave.top()), pos2(x, wave.bottom())], Stroke::new(1.5, Color32::WHITE));
    if app.track.is_some() {
        if let Some(pos) = resp.hover_pos() {
            let t = to_t(pos.x);
            let bar = analysis.as_ref().and_then(|a| a.bar_number(t)).map(|b| format!(" · bar {b}")).unwrap_or_default();
            painter.text(pos2(pos.x + 6.0, wave.top() + 2.0), Align2::LEFT_TOP, format!("{}{bar}", fmt_time(t)), FontId::monospace(11.0), Color32::from_gray(200));
        }
        if (resp.clicked() || resp.dragged_by(egui::PointerButton::Primary)) && resp.interact_pointer_pos().is_some() {
            let t = to_t(resp.interact_pointer_pos().unwrap().x);
            app.seek(t);
        }
        // Right-drag paints the preview-loop region.
        let id = ui.scope_id().with("loop-drag");
        if resp.drag_started_by(egui::PointerButton::Secondary)
            && let Some(p) = resp.interact_pointer_pos()
        {
            ui.data_mut(|d| d.insert_temp(id, to_t(p.x)));
        }
        if resp.dragged_by(egui::PointerButton::Secondary)
            && let (Some(start), Some(p)) = (ui.data(|d| d.get_temp::<f64>(id)), resp.interact_pointer_pos())
        {
            let (a, b) = (start.min(to_t(p.x)).max(0.0), start.max(to_t(p.x)).min(dur));
            if b - a > 0.25 {
                app.set_loop(true, Some((a, b)));
            }
        }
        resp.on_hover_text("Click/drag: seek · Right-drag: set the preview loop");
    }

    beats_lane(ui, app, analysis.as_ref(), dur);
    stems_lane(ui, app, dur);
}

fn sections_lane(ui: &mut Ui, app: &mut App, analysis: Option<&Arc<Analysis>>, dur: f64) {
    let (r, p) = lane(ui, "Sections", 22.0);
    let Some(a) = analysis.filter(|a| !a.sections.is_empty()) else {
        let msg = if app.track.is_some() { "no sections (no steady structure found) · import an analysis in Sections & motion" } else { "intro / verse / chorus… (editable here)" };
        hatch(&p, r, msg);
        return;
    };
    let to_x = |t: f64| r.left() + (t / dur) as f32 * r.width();
    let to_t = |x: f32| ((x - r.left()) / r.width()).clamp(0.0, 1.0) as f64 * dur;
    let playing = a.section_at(app.position_s());
    for (i, s) in a.sections.iter().enumerate() {
        let sr = Rect::from_min_max(pos2(to_x(s.start_s) + 0.5, r.top()), pos2(to_x(s.end_s) - 0.5, r.bottom()));
        let c = theme::section_color(&s.label);
        let now = playing == Some(i);
        p.rect_filled(sr, 3.0, c.gamma_multiply(if now { 0.75 } else { 0.5 }));
        if s.confidence < 0.5 {
            hatch_over(&p.with_clip_rect(sr), sr, Color32::from_black_alpha(70));
        }
        if app.section_sel == Some(i) {
            p.rect_stroke(sr, 3.0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Inside);
        }
        let mut title = s.title();
        if s.director.off {
            title.push_str(" ⊘");
        } else if !s.director.is_default() {
            title.push_str(" ●");
        }
        let galley = p.layout_no_wrap(title, FontId::proportional(11.5), Color32::from_gray(235));
        if galley.size().x + 6.0 < sr.width() {
            p.galley(pos2(sr.left() + 4.0, sr.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
        }
    }
    let px = to_x(app.position_s());
    p.line_segment([pos2(px, r.top()), pos2(px, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(160)));

    // Interaction.
    let resp = ui.interact(r, ui.scope_id().with("sections"), Sense::click_and_drag());
    let drag_id = ui.scope_id().with("boundary-drag");
    let menu_id = ui.scope_id().with("section-menu");
    let near_boundary = |x: f32| -> Option<usize> {
        (1..a.sections.len()).filter(|&i| (to_x(a.sections[i].start_s) - x).abs() <= 5.0).min_by(|&i, &j| {
            (to_x(a.sections[i].start_s) - x).abs().total_cmp(&(to_x(a.sections[j].start_s) - x).abs())
        })
    };
    let hover_b = resp.hover_pos().and_then(|pt| near_boundary(pt.x));
    let dragging: Option<usize> = ui.data(|d| d.get_temp(drag_id));
    if hover_b.is_some() || dragging.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(b) = resp.interact_pointer_pos().and_then(|pt| near_boundary(pt.x))
    {
        ui.data_mut(|d| d.insert_temp(drag_id, b));
    }
    if let (Some(b), Some(pt)) = (dragging, resp.interact_pointer_pos())
        && resp.dragged_by(egui::PointerButton::Primary)
    {
        let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
        let t = to_t(pt.x);
        let t = if alt { t } else { a.snap(t, 0.6 * a.bar_s(), shift) };
        let min = a.bar_s().min(4.0);
        app.edit_analysis(|x| {
            x.move_boundary(b, t, min);
        });
        app.section_sel = Some(b);
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove::<usize>(drag_id));
    }
    let at = |x: f32| a.section_at(to_t(x));
    if resp.clicked()
        && let Some(i) = resp.interact_pointer_pos().and_then(|pt| at(pt.x))
    {
        app.section_sel = if app.section_sel == Some(i) && !resp.double_clicked() { None } else { Some(i) };
    }
    if resp.double_clicked()
        && let Some(i) = resp.interact_pointer_pos().and_then(|pt| at(pt.x))
    {
        app.section_sel = Some(i);
        app.seek(a.sections[i].start_s);
    }
    if resp.secondary_clicked()
        && let Some(i) = resp.interact_pointer_pos().and_then(|pt| at(pt.x))
    {
        ui.data_mut(|d| d.insert_temp(menu_id, i));
        app.section_sel = Some(i);
    }
    let menu_sec: Option<usize> = ui.data(|d| d.get_temp(menu_id));
    let pos = app.position_s();
    resp.context_menu(|ui| {
        let Some(i) = menu_sec.filter(|i| *i < a.sections.len()) else { return };
        let s = &a.sections[i];
        ui.label(egui::RichText::new(format!("{} · {} – {}", s.title(), fmt_time(s.start_s), fmt_time(s.end_s))).strong());
        ui.menu_button("Label", |ui| {
            for l in SectionLabel::all() {
                if ui.selectable_label(s.label == l, l.name()).clicked() {
                    app.edit_analysis(|x| {
                        x.sections[i].label = l.clone();
                        x.sections[i].confidence = 1.0;
                    });
                    ui.close();
                }
            }
        });
        let split_t = if pos > s.start_s && pos < s.end_s { pos } else { 0.5 * (s.start_s + s.end_s) };
        let split_t = a.snap(split_t, 0.6 * a.bar_s(), true);
        if ui.button(format!("Split at {}", fmt_time(split_t))).clicked() {
            app.edit_analysis(|x| {
                x.split_at(split_t);
            });
            ui.close();
        }
        if ui.add_enabled(i + 1 < a.sections.len(), egui::Button::new("Merge with next")).clicked() {
            app.edit_analysis(|x| {
                x.merge_next(i);
            });
            ui.close();
        }
        if ui.add_enabled(a.sections.len() > 1, egui::Button::new("Delete (joins the one before)")).clicked() {
            app.edit_analysis(|x| {
                x.remove(i);
            });
            app.section_sel = None;
            ui.close();
        }
        let mut off = s.director.off;
        if ui.checkbox(&mut off, "Director off here").changed() {
            app.edit_analysis(|x| x.sections[i].director.off = off);
            ui.close();
        }
    });
    if dragging.is_none() {
        resp.on_hover_ui(|ui| {
            let Some(pt) = ui.ctx().pointer_hover_pos() else { return };
            let Some(i) = at(pt.x) else { return };
            let s = &a.sections[i];
            ui.label(egui::RichText::new(s.title()).strong());
            ui.label(format!(
                "{} – {} · {:.0} bars · confidence {:.0}%{}",
                fmt_time(s.start_s),
                fmt_time(s.end_s),
                a.bars_in(s.start_s, s.end_s),
                s.confidence * 100.0,
                if s.confidence < 0.5 { " (hatched: check it)" } else { "" }
            ));
            if s.director.off {
                ui.label("Director off for this section");
            }
            ui.label(egui::RichText::new("click: select · double-click: play from here · drag a boundary (Shift: beats, Alt: free) · right-click: edit").small().color(theme::MUTED));
        });
    }
}

fn event_glyph(kind: &str) -> (&'static str, Color32) {
    match kind {
        "drop" => ("▼", Color32::from_rgb(0xf0, 0x5a, 0x5a)),
        "build" => ("↗", Color32::from_rgb(0xf0, 0xa0, 0x40)),
        "hit" => ("◆", Color32::from_rgb(0xf0, 0xe0, 0x80)),
        "stop" => ("■", Color32::from_gray(200)),
        "vocal" => ("♪", theme::group_color("vocals")),
        "crash" => ("✱", theme::group_color("drums")),
        _ => ("•", Color32::from_gray(180)),
    }
}

fn beats_lane(ui: &mut Ui, app: &App, analysis: Option<&Arc<Analysis>>, dur: f64) {
    let label = analysis.and_then(|a| a.tempo_bpm).map(|t| format!("{t:.0} BPM")).unwrap_or_else(|| "Beats".into());
    let (r, p) = lane(ui, &label, 20.0);
    let Some(a) = analysis.filter(|a| !a.beats.is_empty()) else {
        hatch(&p, r, if app.track.is_some() { "no steady beat found" } else { "beats / bars" });
        return;
    };
    p.rect_filled(r, 2.0, Color32::from_gray(16));
    let to_x = |t: f64| r.left() + (t / dur) as f32 * r.width();
    let beat_px = (a.beat_s() / dur) as f32 * r.width();
    if beat_px >= 2.5 {
        for &b in &a.beats {
            let x = to_x(b);
            p.line_segment([pos2(x, r.bottom() - 4.0), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_gray(70)));
        }
    }
    let bar_px = beat_px * a.beats_per_bar as f32;
    let every = [1usize, 2, 4, 8, 16, 32, 64].into_iter().find(|k| *k as f32 * bar_px >= 30.0).unwrap_or(64);
    for (i, &d) in a.downbeats.iter().enumerate() {
        let x = to_x(d);
        let major = i % every == 0;
        p.line_segment([pos2(x, r.bottom() - if major { 9.0 } else { 6.0 }), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_gray(if major { 170 } else { 110 })));
        if major {
            p.text(pos2(x + 2.0, r.bottom() - 9.0), Align2::LEFT_BOTTOM, format!("{}", i + 1), FontId::monospace(9.0), Color32::from_gray(140));
        }
    }
    // Events (analysis + the drum stem's crashes) along the top.
    let crashes: Vec<atmosify_core::analysis::Event> = app.track.as_ref().and_then(|t| t.stem_data()).map(|d| d.crashes.clone()).unwrap_or_default();
    let events: Vec<&atmosify_core::analysis::Event> = a.events.iter().chain(crashes.iter()).collect();
    for e in &events {
        let (g, c) = event_glyph(&e.kind);
        p.text(pos2(to_x(e.time_s), r.top() - 1.0), Align2::CENTER_TOP, g, FontId::proportional(9.5), c.gamma_multiply(0.4 + 0.6 * e.confidence));
    }
    let px = to_x(app.position_s());
    p.line_segment([pos2(px, r.top()), pos2(px, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(140)));
    let resp = ui.interact(r, ui.scope_id().with("beats-lane"), Sense::hover());
    resp.on_hover_ui(|ui| {
        let Some(pt) = ui.ctx().pointer_hover_pos() else { return };
        let t = ((pt.x - r.left()) / r.width()) as f64 * dur;
        ui.label(format!(
            "{} · {}/4 · {} beats · {} bars · source: {}{}",
            a.tempo_bpm.map(|t| format!("{t:.1} BPM")).unwrap_or_default(),
            a.beats_per_bar,
            a.beats.len(),
            a.downbeats.len(),
            a.source,
            if a.edited { " (edited)" } else { "" }
        ));
        if let Some(b) = a.bar_number(t) {
            ui.label(format!("bar {b} at {}", fmt_time(t)));
        }
        let tol = dur / r.width() as f64 * 6.0;
        for e in events.iter().filter(|e| (e.time_s - t).abs() <= tol) {
            ui.label(format!("{} {} at {} ({:.0}%)", event_glyph(&e.kind).0, e.kind, fmt_time(e.time_s), e.confidence * 100.0));
        }
        ui.label(egui::RichText::new("ticks: beats · numbered: bars · ▼ drop ↗ build ◆ hit ■ stop ♪ vocal ✱ crash").small().color(theme::MUTED));
    });
}

fn stems_lane(ui: &mut Ui, app: &App, dur: f64) {
    let data = app.track.as_ref().and_then(|t| t.stem_data());
    let Some(d) = data else {
        let (r, p) = lane(ui, "Stems", 16.0);
        let msg = match &app.sep {
            SepStatus::Running(plan, pr) => {
                let (stage, f) = pr.get();
                let done = Rect::from_min_max(r.min, pos2(r.left() + r.width() * f, r.bottom()));
                p.rect_filled(r, 2.0, Color32::from_gray(28));
                p.rect_filled(done, 2.0, theme::ACCENT_DIM);
                format!("{stage} · {} · {:.0}%", plan.model, f * 100.0)
            }
            SepStatus::NoModel => {
                hatch(&p, r, "");
                "no separation model installed (Stems & separation → Models…)".into()
            }
            SepStatus::Failed(e) => {
                hatch(&p, r, "");
                format!("separation failed: {e}")
            }
            SepStatus::Off if !app.params.b("use_stems") => {
                hatch(&p, r, "");
                "Use stems is off".into()
            }
            _ => {
                hatch(&p, r, "");
                "vocals · drums · bass · other".into()
            }
        };
        p.text(r.center(), Align2::CENTER_CENTER, msg, FontId::proportional(11.0), Color32::from_gray(190));
        return;
    };
    let row_h = 7.0;
    let h = row_h * d.names.len() as f32 + 2.0;
    let (r, p) = lane(ui, "Stems", h.max(16.0));
    p.rect_filled(r, 2.0, Color32::from_gray(16));
    let live = app.stems_live();
    for (i, (name, act)) in d.names.iter().zip(&d.activity).enumerate() {
        let y0 = r.top() + 1.0 + i as f32 * row_h;
        let c = theme::group_color(name).gamma_multiply(if live { 1.0 } else { 0.4 });
        let cols = r.width().max(1.0) as usize;
        let n = act.db.len().max(1);
        for col in 0..cols {
            let (a, b) = (col * n / cols, ((col + 1) * n / cols).max(col * n / cols + 1).min(n));
            let lvl = act.db[a..b].iter().copied().fold(-120f32, f32::max);
            if lvl <= act.threshold_db {
                continue;
            }
            let t = ((lvl - act.threshold_db) / 25.0).clamp(0.15, 1.0);
            let x = r.left() + col as f32 + 0.5;
            p.line_segment([pos2(x, y0 + row_h - 1.0 - (row_h - 2.0) * t), pos2(x, y0 + row_h - 1.0)], Stroke::new(1.0, c));
        }
    }
    // Cymbal crashes (element-accent triggers).
    for e in &d.crashes {
        let x = r.left() + (e.time_s / dur) as f32 * r.width();
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, theme::group_color("drums").gamma_multiply(0.7)));
    }
    let x = r.left() + (app.position_s() / dur) as f32 * r.width();
    p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(140)));
    let tip = format!(
        "{} · {}\n{}\nbars: activity above each stem's threshold · ticks: cymbal crashes",
        d.names.join(" · "),
        d.plan.describe(),
        if live { "in use" } else { "not in use (Use stems is off)" }
    );
    ui.interact(r, ui.scope_id().with("stems-lane"), Sense::hover()).on_hover_text(tip);
}
