//! The timeline (DESIGN §14.1): sections, waveform with playhead and preview loop, beats, stems.
//! Stem activity (Phase 2) is drawn per stem with cymbal crashes marked; sections and beats are
//! Phase 3 and drawn as hatched placeholders.

use atmosify_engine::ingest::fmt_time;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::app::{App, SepStatus};
use crate::theme;

const LABEL_W: f32 = 74.0;

fn hatch(p: &egui::Painter, r: Rect, text: &str) {
    p.rect_filled(r, 2.0, Color32::from_gray(28));
    let step = 9.0;
    let mut x = r.left() - r.height();
    while x < r.right() {
        let a = pos2(x.max(r.left()), r.bottom() - (x.max(r.left()) - x));
        let b = pos2((x + r.height()).min(r.right()), r.bottom() - ((x + r.height()).min(r.right()) - x));
        p.line_segment([a, b], Stroke::new(1.0, Color32::from_gray(40)));
        x += step;
    }
    p.text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(11.0), theme::MUTED);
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

    let (r, p) = lane(ui, "Sections", 20.0);
    hatch(&p, r, "Structure analysis (intro / verse / chorus…) arrives in Phase 3 · editable here");

    // Waveform.
    let (full, _) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::hover());
    let painter = ui.painter_at(full);
    painter.text(pos2(full.left() + 4.0, full.center().y), Align2::LEFT_CENTER, "Waveform", FontId::proportional(12.0), theme::MUTED);
    let wave = Rect::from_min_max(pos2(full.left() + LABEL_W, full.top()), full.max);
    let resp = ui.interact(wave, ui.scope_id().with("wave"), Sense::click_and_drag());
    painter.rect_filled(wave, 3.0, Color32::from_gray(16));
    let to_x = |t: f64| wave.left() + (t / dur) as f32 * wave.width();
    let to_t = |x: f32| ((x - wave.left()) / wave.width()) as f64 * dur;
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
            painter.text(pos2(pos.x + 6.0, wave.top() + 2.0), Align2::LEFT_TOP, fmt_time(to_t(pos.x)), FontId::monospace(11.0), Color32::from_gray(200));
        }
        if (resp.clicked() || resp.dragged_by(egui::PointerButton::Primary)) && resp.interact_pointer_pos().is_some() {
            let t = to_t(resp.interact_pointer_pos().unwrap().x);
            app.seek(t);
        }
        // Right-drag paints the preview-loop region.
        let id = ui.scope_id().with("loop-drag");
        if resp.drag_started_by(egui::PointerButton::Secondary)
            && let Some(p) = resp.interact_pointer_pos() {
                ui.data_mut(|d| d.insert_temp(id, to_t(p.x)));
            }
        if resp.dragged_by(egui::PointerButton::Secondary)
            && let (Some(start), Some(p)) = (ui.data(|d| d.get_temp::<f64>(id)), resp.interact_pointer_pos()) {
                let (a, b) = (start.min(to_t(p.x)).max(0.0), start.max(to_t(p.x)).min(dur));
                if b - a > 0.25 {
                    app.set_loop(true, Some((a, b)));
                }
            }
        resp.on_hover_text("Click/drag: seek · Right-drag: set the preview loop");
    }

    let (r, p) = lane(ui, "Beats", 12.0);
    hatch(&p, r, "beats / bars (Phase 3)");
    stems_lane(ui, app, dur);
    let _ = Pos2::ZERO;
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
