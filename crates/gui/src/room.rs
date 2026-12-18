//! The room view (DESIGN §14.1): top or side view of the room profile's speakers, the scene's
//! objects, per-speaker meters, and solo/mute (click = solo, right-click = mute, `S` = solo the
//! hovered speaker).

use atmosify_core::geom::lin_to_db;
use atmosify_core::{Layout, Role, Vec3};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::app::App;
use crate::theme;

fn project(v: Vec3, r: Rect, side: bool) -> Pos2 {
    if side {
        // Side view: front on the left, up is up.
        pos2(r.left() + (1.0 - v.y) * 0.5 * r.width(), r.bottom() - v.z * r.height())
    } else {
        // Top view: front at the top.
        pos2(r.left() + (v.x + 1.0) * 0.5 * r.width(), r.top() + (1.0 - v.y) * 0.5 * r.height())
    }
}

/// Opaque blend from `a` to `b`.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn meter_db(lin: f32) -> f32 {
    lin_to_db(lin).max(-60.0)
}

/// The layout whose speakers are shown: the current render's output, or the room's live layout.
fn shown_layout(app: &App) -> Layout {
    match &app.render {
        Some(r) => r.out_layout.clone(),
        None => app.settings.output.target(&app.room).clone().into_layout(&app.room),
    }
}

trait IntoLayout {
    fn into_layout(self, room: &atmosify_core::RoomProfile) -> Layout;
}
impl IntoLayout for atmosify_engine::Target {
    fn into_layout(self, room: &atmosify_core::RoomProfile) -> Layout {
        match self {
            atmosify_engine::Target::Speakers(l) => room.resolve(&l),
            atmosify_engine::Target::Binaural => Layout::builtin("2.0").unwrap(),
        }
    }
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let layout = shown_layout(app);
    let scene_layout = app.render.as_ref().map(|r| r.scene_layout.clone()).unwrap_or_else(|| layout.clone());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(format!("Room: {}", app.room.name)).strong());
        ui.label(egui::RichText::new(format!("· {}", layout.name)).color(theme::MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.selectable_value(&mut app.settings.room_side_view, true, "side");
            ui.selectable_value(&mut app.settings.room_side_view, false, "top");
        });
    });
    let side = app.settings.room_side_view;
    let avail = ui.available_width();
    let h = (avail * if side { 0.42 } else { 0.8 }).min(ui.available_height() - 140.0).max(160.0);
    let w = if side { avail - 60.0 } else { h.min(avail) };
    let (outer, _) = ui.allocate_exact_size(vec2(avail, h), Sense::hover());
    let room = Rect::from_center_size(outer.center() - vec2(0.0, if side { 6.0 } else { 0.0 }), vec2(w - 40.0, h - if side { 56.0 } else { 36.0 }));
    // In the side view, left/right pairs would overlap: fan them out by x.
    let fan = |v: Vec3, p: Pos2| if side { p + vec2(v.x * 15.0, -v.x.abs() * 0.0) } else { p };
    let p = ui.painter_at(outer);
    p.rect_filled(room.expand(14.0), 6.0, Color32::from_gray(18));
    p.rect_stroke(room, 2.0, Stroke::new(1.0, Color32::from_gray(60)), StrokeKind::Middle);
    let (front_lbl, front_pos) = if side { ("front", pos2(room.left() - 4.0, room.bottom())) } else { ("front · screen", pos2(room.center().x, room.top() - 11.0)) };
    p.text(front_pos, if side { Align2::RIGHT_BOTTOM } else { Align2::CENTER_BOTTOM }, front_lbl, FontId::proportional(10.0), theme::MUTED);
    if side {
        p.text(pos2(room.right() + 4.0, room.bottom()), Align2::LEFT_BOTTOM, "back", FontId::proportional(10.0), theme::MUTED);
        p.text(pos2(room.left(), room.top() - 2.0), Align2::LEFT_BOTTOM, "ceiling", FontId::proportional(10.0), theme::MUTED);
    }
    // Listener.
    let head = project(Vec3::new(0.0, 0.0, 0.0), room, side);
    p.circle_stroke(head, 7.0, Stroke::new(1.0, Color32::from_gray(90)));
    p.text(head + vec2(0.0, 12.0), Align2::CENTER_TOP, "you", FontId::proportional(9.0), theme::MUTED);

    // Registered before the speakers so their click/solo stays on top of it.
    let room_resp = ui.interact(room, ui.scope_id().with("room-objects"), Sense::click_and_drag());

    // Speakers.
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let mut hovered = None;
    for (i, s) in layout.speakers.iter().enumerate() {
        let pos = if s.lfe { pos2(room.right() + 4.0, room.top() + 40.0) } else { fan(s.pos, project(s.pos, room, side)) };
        let lvl = app.meters.get(i).copied().unwrap_or(0.0);
        let glow = ((meter_db(lvl) + 60.0) / 60.0).clamp(0.0, 1.0);
        let base = if s.is_height() { theme::HEIGHT } else { theme::EAR };
        let solo = app.solo & (1 << i) != 0;
        let mute = app.mute & (1 << i) != 0;
        let fill = if mute { Color32::from_gray(50) } else { mix(Color32::from_gray(40), base, 0.45 + 0.55 * glow) };
        let rect = Rect::from_center_size(pos, vec2(26.0, 18.0));
        p.rect_filled(rect, 4.0, fill);
        if solo {
            p.rect_stroke(rect.expand(2.0), 5.0, Stroke::new(2.0, theme::WARN), StrokeKind::Outside);
        }
        p.text(pos, Align2::CENTER_CENTER, &s.label, FontId::proportional(10.5), if mute { Color32::from_gray(110) } else { Color32::BLACK });
        let resp = ui.interact(rect, ui.scope_id().with(("spk", i)), Sense::click());
        if pointer.is_some_and(|pt| rect.contains(pt)) {
            hovered = Some(i);
        }
        if resp.clicked() {
            app.toggle_solo(i);
        }
        if resp.secondary_clicked() {
            app.toggle_mute(i);
        }
        resp.on_hover_text(format!(
            "{} ({})\nx {:.2} · y {:.2} · z {:.2}{}\n{:.1} dBFS\nclick: solo · right-click: mute · S: solo",
            s.name,
            s.label,
            s.pos.x,
            s.pos.y,
            s.pos.z,
            s.hpf_hz.map(|f| format!(" · HPF {f:.0} Hz")).unwrap_or_default(),
            meter_db(lvl)
        ));
    }
    app.hovered_speaker = hovered;

    // Objects (from the current scene; positions in the scene layout's space), over the speakers. Diffuse roles
    // first so direct sound stays on top; an air slice at its direct slice's spot isn't drawn. With stems the
    // colour is the stem's; click an object to open its group in the per-layer panel, and drag a stem whose
    // position override is on to place it.
    let mut groups: Vec<String> = vec![];
    if let Some(r) = app.render.clone() {
        let _ = &scene_layout;
        let by_group = r.stems;
        let rank = |role: Role| match role {
            Role::Ambience | Role::Mirror | Role::Low | Role::Matrix | Role::Residual => 0,
            Role::Air | Role::Pad => 1,
            _ => 2,
        };
        let mut objs: Vec<&atmosify_core::AudioObject> = r.scene.objects.iter().collect();
        objs.sort_by_key(|o| rank(o.role));
        // Positions and gains at the playhead: the Director, motion and accents move objects.
        let now = (app.position_s() * app.rate() as f64) as u64;
        let mut hits: Vec<(Pos2, String)> = vec![];
        for o in objs {
            if !o.group.is_empty() && !groups.contains(&o.group) {
                groups.push(o.group.clone());
            }
            let at = o.pos_at(now);
            if o.fx.lfe_only || (o.role == Role::Air && at.z < 0.05) {
                continue;
            }
            let g = o.gain_db_at(now);
            if g < -40.0 {
                continue;
            }
            let pos = fan(at, project(at, room, side));
            let rad = (3.0 + (g + 40.0) / 40.0 * 4.0).clamp(2.0, 7.0);
            let base = if by_group { theme::group_color(&o.group) } else { theme::role_color(o.role) };
            let selected = app.layer_sel.as_deref() == Some(o.group.as_str());
            let c = base.gamma_multiply(0.35 + 0.65 * ((g + 30.0) / 30.0).clamp(0.0, 1.0));
            // Rings, drawn over the speakers, so objects sitting on a speaker stay visible.
            p.circle_stroke(pos, rad + 1.0, Stroke::new(if selected { 3.0 } else { 2.0 }, c));
            p.circle_filled(pos, rad * 0.45, c);
            if matches!(o.role, Role::Direct | Role::Pad | Role::Low) {
                hits.push((pos, o.group.clone()));
            }
        }
        // Click to select a group; drag the selected stem when its position is overridden.
        let resp = room_resp;
        if resp.clicked()
            && let Some(pt) = resp.interact_pointer_pos()
            && let Some((_, g)) = hits.iter().filter(|(q, _)| q.distance(pt) < 10.0).min_by(|a, b| a.0.distance(pt).total_cmp(&b.0.distance(pt)))
        {
            app.layer_sel = Some(g.clone());
        }
        if by_group
            && !side
            && resp.dragged()
            && let (Some(g), Some(pt)) = (app.layer_sel.clone(), resp.interact_pointer_pos())
        {
            let mut ov = app.layer(&g);
            if let Some(pos) = ov.pos.as_mut() {
                pos.x = ((pt.x - room.left()) / room.width() * 2.0 - 1.0).clamp(-1.0, 1.0);
                pos.y = (1.0 - (pt.y - room.top()) / room.height() * 2.0).clamp(-1.0, 1.0);
                app.set_layer(&g, ov);
            }
        }
    }

    // Legend.
    ui.horizontal_wrapped(|ui| {
        if app.render.as_ref().is_some_and(|r| r.stems) {
            for g in &groups {
                ui.label(egui::RichText::new("●").color(theme::group_color(g)));
                let sel = app.layer_sel.as_deref() == Some(g.as_str());
                if ui.selectable_label(sel, egui::RichText::new(g).small()).on_hover_text("open in the per-layer panel").clicked() {
                    app.layer_sel = if sel { None } else { Some(g.clone()) };
                }
            }
        } else {
            for r in [Role::Direct, Role::Air, Role::Ambience, Role::Low, Role::Mirror, Role::Matrix] {
                ui.label(egui::RichText::new("●").color(theme::role_color(r)));
                ui.label(egui::RichText::new(theme::role_name(r)).small().color(theme::MUTED));
            }
        }
    });
    ui.add_space(4.0);
    meters(ui, app, &layout);
}

fn meters(ui: &mut Ui, app: &mut App, layout: &Layout) {
    let n = layout.channels();
    let w = ((ui.available_width() - 8.0) / n as f32).min(46.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (i, s) in layout.speakers.iter().enumerate() {
            ui.vertical(|ui| {
                ui.set_width(w - 4.0);
                let (r, _) = ui.allocate_exact_size(vec2(w - 4.0, 64.0), Sense::hover());
                let p = ui.painter_at(r);
                p.rect_filled(r, 2.0, Color32::from_gray(16));
                let lvl = app.meters.get(i).copied().unwrap_or(0.0);
                let f = ((meter_db(lvl) + 60.0) / 60.0).clamp(0.0, 1.0);
                let bar = Rect::from_min_max(pos2(r.left() + 3.0, r.bottom() - f * r.height()), pos2(r.right() - 3.0, r.bottom()));
                let c = if meter_db(lvl) > -1.0 { theme::ERROR } else if meter_db(lvl) > -12.0 { theme::WARN } else if s.is_height() { theme::HEIGHT } else { theme::ACCENT };
                p.rect_filled(bar, 1.0, c);
                for db in [-12.0, -24.0, -36.0, -48.0] {
                    let y = r.bottom() - (db + 60.0) / 60.0 * r.height();
                    p.line_segment([pos2(r.left(), y), pos2(r.left() + 3.0, y)], Stroke::new(1.0, Color32::from_gray(70)));
                }
                ui.label(egui::RichText::new(&s.label).small());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 1.0;
                    let solo = app.solo & (1 << i) != 0;
                    let mute = app.mute & (1 << i) != 0;
                    if ui.add(egui::Button::new(egui::RichText::new("S").small()).selected(solo).small()).on_hover_text("solo").clicked() {
                        app.toggle_solo(i);
                    }
                    if ui.add(egui::Button::new(egui::RichText::new("M").small()).selected(mute).small()).on_hover_text("mute").clicked() {
                        app.toggle_mute(i);
                    }
                });
            });
        }
    });
}
