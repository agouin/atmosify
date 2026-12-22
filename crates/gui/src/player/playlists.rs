//! The Library's playlists: the sidebar that picks the list on screen, the ➕ menu on each song,
//! and which list ⏮, ⏭ and Continue follow (the one the playing song was started from).

use atmosify_engine::library::Song;
use atmosify_engine::playlists::{self, Playlists};
use eframe::egui::{self, Align, Align2, Color32, Layout, RichText, Sense, Ui, UiBuilder, vec2};

use super::shuffle::Shuffle;
use super::{PlayerApp, song_keys};
use crate::theme;

/// An open playlist dialog.
pub(super) enum Dialog {
    /// Name a new playlist (`song`: its first song, key and title) or rename one.
    Name { rename: Option<String>, song: Option<(String, String)>, text: String, error: Option<String>, focus: bool },
    Delete(String),
}

impl Dialog {
    pub(super) fn create(song: Option<(String, String)>) -> Dialog {
        Dialog::Name { rename: None, song, text: String::new(), error: None, focus: true }
    }

    fn rename(name: &str) -> Dialog {
        Dialog::Name { rename: Some(name.into()), song: None, text: name.into(), error: None, focus: true }
    }
}

/// The index to play `delta` songs on in `keys` from `current`. `gap`: where `current` was, when
/// it has been taken off the list since it started; the song that followed it is there now.
fn step(keys: &[&str], current: Option<&str>, gap: Option<usize>, delta: i64) -> Option<usize> {
    let Some(cur) = current else { return (!keys.is_empty()).then_some(0) };
    let j = match keys.iter().position(|k| *k == cur) {
        Some(i) => i as i64 + delta,
        None => gap? as i64 + if delta > 0 { delta - 1 } else { delta },
    };
    usize::try_from(j).ok().filter(|j| *j < keys.len())
}

/// `gap` after the song at `removed` is taken off the list (`current`: it's the one playing).
fn gap_after(gap: Option<usize>, removed: usize, current: bool) -> Option<usize> {
    if current { Some(removed) } else { gap.map(|g| if removed < g { g - 1 } else { g }) }
}

impl PlayerApp {
    /// The playlist on screen; `None` for all songs (also when the one picked is gone).
    pub(super) fn view(&self) -> Option<String> {
        self.settings.playlist.clone().filter(|n| self.playlists.get(n).is_some())
    }

    /// The songs of a list that are in the folder, in play order. A playlist that's gone plays on
    /// as all songs.
    pub(super) fn songs_in(&self, list: Option<&str>) -> Vec<Song> {
        match list.and_then(|n| self.playlists.get(n)) {
            Some(p) => p.songs.iter().filter_map(|e| self.song(&e.key)).cloned().collect(),
            None => self.songs.clone(),
        }
    }

    fn count(&self, name: &str) -> usize {
        self.playlists.get(name).map_or(0, |p| p.songs.iter().filter(|e| self.song(&e.key).is_some()).count())
    }

    /// ⏮, ⏭ and Continue follow `list` from now on.
    pub(super) fn set_queue(&mut self, list: Option<String>) {
        if self.queue != list {
            self.queue = list;
            self.shuffle = Shuffle::default();
        }
    }

    /// The song `delta` places on from the current one in the list that's playing.
    pub(super) fn neighbour(&self, delta: i64) -> Option<String> {
        let songs = self.songs_in(self.queue.as_deref());
        let cur = self.now.as_ref().map(|n| &n.key).or(self.selected.as_ref());
        // Nothing playing and the selection is in another list: from the top.
        let cur = cur.filter(|k| self.now.is_some() || songs.iter().any(|s| &s.key == *k));
        let j = step(&song_keys(&songs), cur.map(String::as_str), self.gap, delta)?;
        Some(songs[j].key.clone())
    }

    /// (Re)read the folder's playlists.
    pub(super) fn load_playlists(&mut self) {
        match playlists::load(&self.folder()) {
            Ok(p) => self.playlists = p,
            Err(e) => self.toast(format!("Playlists: {e:#}"), true),
        }
    }

    fn edit_playlists(&mut self, edit: impl FnOnce(&mut Playlists) -> anyhow::Result<()>) -> anyhow::Result<()> {
        self.playlists = playlists::update(&self.folder(), edit)?;
        Ok(())
    }

    fn add_to_playlist(&mut self, name: &str, key: &str, title: &str) {
        match self.edit_playlists(|p| p.add(name, key, title)) {
            Ok(()) => self.toast(format!("Added to {name}: {title}"), false),
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    pub(super) fn remove_from_playlist(&mut self, name: &str, key: &str) {
        let at = (self.queue.as_deref() == Some(name)).then(|| self.songs_in(Some(name)).iter().position(|s| s.key == key)).flatten();
        match self.edit_playlists(|p| p.remove(name, key)) {
            Ok(()) => {
                if let Some(i) = at {
                    self.gap = gap_after(self.gap, i, self.now.as_ref().is_some_and(|n| n.key == key));
                }
            }
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    // ── Drawing ─────────────────────────────────────────────────────────────────

    /// All songs, the playlists, and a button to make one.
    pub(super) fn sidebar(&mut self, ui: &mut Ui) {
        let view = self.view();
        let mut pick = None;
        ui.add_space(4.0);
        if list_row(ui, "All songs", self.songs.len(), view.is_none(), self.now.is_some() && self.queue.is_none()).clicked() {
            pick = Some(None);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(RichText::new("Playlists").small().color(theme::MUTED));
        });
        let names: Vec<String> = self.playlists.playlists.iter().map(|p| p.name.clone()).collect();
        egui::ScrollArea::vertical().id_salt("playlists").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for n in &names {
                let playing = self.now.is_some() && self.queue.as_ref() == Some(n);
                let r = list_row(ui, n, self.count(n), view.as_ref() == Some(n), playing);
                if r.clicked() {
                    pick = Some(Some(n.clone()));
                }
                r.context_menu(|ui| {
                    if ui.button("Rename…").clicked() {
                        self.dialog = Some(Dialog::rename(n));
                    }
                    if ui.button("Delete…").clicked() {
                        self.dialog = Some(Dialog::Delete(n.clone()));
                    }
                });
            }
            ui.add_space(4.0);
            if ui.button("➕ New playlist").clicked() {
                self.dialog = Some(Dialog::create(None));
            }
        });
        if let Some(v) = pick {
            self.settings.playlist = v;
        }
    }

    /// Above a playlist's songs: its name, and what can be done with it.
    pub(super) fn playlist_header(&mut self, ui: &mut Ui, name: &str, songs: &[Song]) {
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(name).size(18.0).strong()).truncate());
            let play = egui::Button::new(RichText::new("▶ Play").color(Color32::BLACK)).fill(theme::ACCENT);
            let hover = if self.settings.shuffle { "Play this playlist, shuffled" } else { "Play this playlist from the top" };
            if ui.add_enabled(!songs.is_empty(), play).on_hover_text(hover).clicked() {
                let key = if self.settings.shuffle { Shuffle::default().next(&song_keys(songs)) } else { songs.first().map(|s| s.key.clone()) };
                if let Some(k) = key {
                    // A fresh start, also when this playlist is already the one playing.
                    self.shuffle = Shuffle::default();
                    self.play_from(Some(name.to_string()), &k);
                }
            }
            if ui.button("Rename…").clicked() {
                self.dialog = Some(Dialog::rename(name));
            }
            if ui.button("Delete…").on_hover_text("Delete the playlist (its songs stay in the library)").clicked() {
                self.dialog = Some(Dialog::Delete(name.to_string()));
            }
        });
        ui.add_space(4.0);
    }

    /// Below a playlist's songs: the ones whose renders aren't in the folder.
    pub(super) fn missing_songs(&mut self, ui: &mut Ui, name: &str) {
        let Some(p) = self.playlists.get(name).filter(|_| self.scanned) else { return };
        let gone: Vec<_> = p.songs.iter().filter(|e| self.song(&e.key).is_none()).cloned().collect();
        for e in gone {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                if ui.small_button("✖").on_hover_text("Remove from this playlist").clicked() {
                    self.remove_from_playlist(name, &e.key);
                }
                let title = if e.title.is_empty() { "A song" } else { &e.title };
                ui.label(RichText::new(format!("{title}: not in this folder any more")).small().color(theme::MUTED));
            });
        }
    }

    /// The ➕ (and right-click) menu of a song: tick the playlists it's in.
    pub(super) fn song_menu(&mut self, ui: &mut Ui, s: &Song) {
        let lists: Vec<(String, bool)> = self.playlists.playlists.iter().map(|p| (p.name.clone(), p.contains(&s.key))).collect();
        if !lists.is_empty() {
            ui.label(RichText::new("Playlists").small().color(theme::MUTED));
        }
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for (name, mut on) in lists {
                if ui.checkbox(&mut on, &name).changed() {
                    if on { self.add_to_playlist(&name, &s.key, &s.title) } else { self.remove_from_playlist(&name, &s.key) }
                }
            }
        });
        if ui.button("➕ New playlist…").clicked() {
            self.dialog = Some(Dialog::create(Some((s.key.clone(), s.title.clone()))));
            ui.close();
        }
    }

    pub(super) fn playlist_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let title = match &dialog {
            Dialog::Name { rename: None, .. } => "New playlist",
            Dialog::Name { .. } => "Rename playlist",
            Dialog::Delete(_) => "Delete playlist",
        };
        let mut open = true;
        let (mut ok, mut cancel) = (false, ctx.input(|i| i.key_pressed(egui::Key::Escape)));
        egui::Window::new(title).collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).open(&mut open).show(ctx, |ui| {
            let verb = match &mut dialog {
                Dialog::Name { rename, song, text, error, focus } => {
                    if let Some((_, t)) = song {
                        ui.label(RichText::new(format!("With {t}")).small().color(theme::MUTED));
                    }
                    let r = ui.add(egui::TextEdit::singleline(text).hint_text("Name").desired_width(280.0));
                    if std::mem::take(focus) {
                        r.request_focus();
                    }
                    ok = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if let Some(e) = error {
                        ui.label(RichText::new(e.as_str()).small().color(theme::ERROR));
                    }
                    if rename.is_some() { "Rename" } else { "Create" }
                }
                Dialog::Delete(n) => {
                    ui.label(format!("Delete “{n}”? Its songs stay in the library."));
                    "Delete"
                }
            };
            ui.horizontal(|ui| {
                ok |= ui.button(RichText::new(verb).strong()).clicked();
                cancel |= ui.button("Cancel").clicked();
            });
        });
        if ok {
            self.dialog = self.apply(dialog);
        } else if open && !cancel {
            self.dialog = Some(dialog);
        }
    }

    /// Do what the dialog asks; returns it, with the reason, to stay open when that fails.
    fn apply(&mut self, dialog: Dialog) -> Option<Dialog> {
        match dialog {
            Dialog::Name { rename, song, text, .. } => {
                let name = text.trim().to_string();
                let done = self.edit_playlists(|p| match (&rename, &song) {
                    (Some(from), _) => p.rename(from, &name),
                    (None, Some((key, title))) => p.create(&name).and_then(|()| p.add(&name, key, title)),
                    (None, None) => p.create(&name),
                });
                if let Err(e) = done {
                    return Some(Dialog::Name { rename, song, text, error: Some(format!("{e:#}")), focus: true });
                }
                match (rename, song) {
                    (Some(from), _) => {
                        // Still the same list on screen and playing.
                        for l in [&mut self.settings.playlist, &mut self.queue] {
                            if l.as_ref() == Some(&from) {
                                *l = Some(name.clone());
                            }
                        }
                    }
                    (None, Some((_, title))) => self.toast(format!("Added to {name}: {title}"), false),
                    (None, None) => self.settings.playlist = Some(name),
                }
            }
            Dialog::Delete(name) => {
                let done = self.edit_playlists(|p| {
                    p.delete(&name);
                    Ok(())
                });
                match done {
                    Ok(()) => {
                        if self.settings.playlist.as_ref() == Some(&name) {
                            self.settings.playlist = None;
                        }
                        if self.queue.as_ref() == Some(&name) {
                            // What's playing plays on; all songs follow.
                            self.queue = None;
                            self.gap = None;
                            self.shuffle = Shuffle::starting_at(self.now.as_ref().map(|n| n.key.clone()));
                        }
                    }
                    Err(e) => self.toast(format!("{e:#}"), true),
                }
            }
        }
        None
    }
}

/// A sidebar row: a list's name and how many songs it has.
fn list_row(ui: &mut Ui, name: &str, count: usize, selected: bool, playing: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    let bg = if selected {
        theme::ACCENT_DIM.gamma_multiply(0.7)
    } else if resp.hovered() {
        Color32::from_gray(36)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 5.0, bg);
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 2.0))).layout(Layout::right_to_left(Align::Center)));
    child.add(egui::Label::new(RichText::new(count.to_string()).small().color(theme::MUTED)).selectable(false));
    child.with_layout(Layout::left_to_right(Align::Center), |ui| {
        if playing {
            ui.add(egui::Label::new(RichText::new("▶").small().color(theme::ACCENT)).selectable(false));
        }
        ui.add(egui::Label::new(name).truncate().selectable(false));
    });
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_through_a_list() {
        let keys = ["a", "b", "c"];
        assert_eq!(step(&keys, None, None, 1), Some(0));
        assert_eq!(step(&keys, Some("a"), None, 1), Some(1));
        assert_eq!(step(&keys, Some("c"), None, 1), None);
        assert_eq!(step(&keys, Some("a"), None, -1), None);
        assert_eq!(step(&[], None, None, 1), None);
    }

    #[test]
    fn a_song_removed_while_it_plays_is_followed_by_the_next_one() {
        // a b [c] d e: c is removed while it plays, then a.
        let gap = gap_after(None, 2, true);
        assert_eq!(step(&["a", "b", "d", "e"], Some("c"), gap, 1), Some(2));
        assert_eq!(step(&["a", "b", "d", "e"], Some("c"), gap, -1), Some(1));
        let gap = gap_after(gap, 0, false);
        assert_eq!(step(&["b", "d", "e"], Some("c"), gap, 1), Some(1));
        // The last song, removed: the list is over.
        assert_eq!(step(&["a"], Some("b"), gap_after(None, 1, true), 1), None);
    }
}
