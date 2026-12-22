//! The window: sound list, player bar and settings.

use crate::{
    audio::{
        AtomicF32, MAX_DB, MIN_DB, db_to_gain, decode,
        engine::{DeviceRef, DeviceSetup, Engine, PlayRequest, Playback},
        gain_to_db,
        mixer::OutputControl,
    },
    hotkeys::{self, Action, Capture, Hotkeys},
    i18n::{Lang, Text},
    library::{Library, Sound, collect_audio_files},
    theme,
};
use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Sense, vec2};
use egui_extras::{Column, TableBuilder};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed, mpsc},
    thread,
    time::{Duration, Instant},
};

const SAVE_DELAY: Duration = Duration::from_millis(700);
const FRAME: Duration = Duration::from_millis(40);
const VB_CABLE: &str = "https://vb-audio.com/Cable/";

/// Results of work done on background threads.
enum Background {
    Files(Vec<PathBuf>),
    Probed(u64, Result<Option<f64>, String>),
}

#[derive(Clone, Copy, PartialEq)]
enum HotkeyTarget {
    Sound(u64),
    Stop,
}

struct Notice {
    text: String,
    error: bool,
    undo: Option<(usize, Sound)>,
    until: Instant,
}

/// Something a list row asked for; applied after the table is drawn.
enum RowAction {
    Play(u64),
    Remove(u64),
    Rename(u64),
    AssignHotkey(u64),
    ClearHotkey(u64),
    SetGain(u64, f32),
    OpenFolder(u64),
}

pub struct App {
    engine: Engine,
    hotkeys: Hotkeys,
    library: Library,
    library_path: PathBuf,
    unsaved_since: Option<Instant>,
    gains: HashMap<u64, Arc<AtomicF32>>,
    broken: HashMap<u64, String>,
    to_ui: mpsc::Sender<Background>,
    from_background: mpsc::Receiver<Background>,
    to_probe: mpsc::Sender<(u64, PathBuf)>,
    selected: Option<u64>,
    scroll_to_selected: bool,
    search: String,
    settings_open: bool,
    capturing: Option<HotkeyTarget>,
    capture_hint: Option<&'static str>,
    renaming: Option<(u64, String)>,
    notice: Option<Notice>,
    seeking: Option<f64>,
    meters: [f32; 2],
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, library_path: PathBuf) -> Self {
        theme::apply(&cc.egui_ctx);
        let (library, backup) = Library::load(&library_path);
        let ctx = cc.egui_ctx.clone();
        let engine = Engine::start(device_setup(&library), move || ctx.request_repaint());
        let hotkeys = Hotkeys::new(engine.remote.clone());

        let (to_ui, from_background) = mpsc::channel();
        let (to_probe, jobs) = mpsc::channel::<(u64, PathBuf)>();
        let (results, ctx) = (to_ui.clone(), cc.egui_ctx.clone());
        thread::spawn(move || {
            for (id, path) in jobs {
                if results.send(Background::Probed(id, decode::probe(&path))).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });

        let mut app = Self {
            engine,
            hotkeys,
            library,
            library_path,
            unsaved_since: None,
            gains: HashMap::new(),
            broken: HashMap::new(),
            to_ui,
            from_background,
            to_probe,
            selected: None,
            scroll_to_selected: false,
            search: String::new(),
            settings_open: false,
            capturing: None,
            capture_hint: None,
            renaming: None,
            notice: None,
            seeking: None,
            meters: [0.0; 2],
        };
        for sound in &app.library.sounds {
            app.gains.insert(sound.id, Arc::new(AtomicF32::new(db_to_gain(sound.gain_db))));
            let _ = app.to_probe.send((sound.id, sound.path.clone()));
        }
        app.apply_levels();
        app.sync_hotkeys();
        if let Some(backup) = backup {
            app.notify(format!("{} {}", app.text().library_damaged, backup.display()), true);
        }
        app
    }

    fn text(&self) -> &'static Text {
        self.library.settings.language.text()
    }

    fn changed(&mut self) {
        self.unsaved_since.get_or_insert_with(Instant::now);
    }

    fn notify(&mut self, text: String, error: bool) {
        let seconds = if error { 10 } else { 5 };
        self.notice = Some(Notice { text, error, undo: None, until: Instant::now() + Duration::from_secs(seconds) });
    }

    fn save(&mut self) {
        self.unsaved_since = None;
        if let Err(e) = self.library.save(&self.library_path) {
            self.notify(format!("{} {e}", self.text().save_failed), true);
        }
    }

    /// Hands the current level settings to the audio thread.
    fn apply_levels(&self) {
        let (s, shared) = (&self.library.settings, &self.engine.shared);
        shared.speakers.gain.set(db_to_gain(s.volume_db));
        shared.virtual_mic.gain.set(db_to_gain(s.virtual_mic_volume_db));
        shared.microphone_gain.set(db_to_gain(s.microphone_db));
        shared.speakers.limiter.store(s.limiter, Relaxed);
        shared.virtual_mic.limiter.store(s.limiter, Relaxed);
        shared.overlap.store(s.overlap, Relaxed);
    }

    fn sync_hotkeys(&mut self) {
        let mut wanted: Vec<(String, Action)> = self
            .library
            .sounds
            .iter()
            .filter_map(|s| Some((s.hotkey.clone()?, Action::Play(self.request(s, 0.0, false)?))))
            .collect();
        wanted.extend(self.library.settings.stop_hotkey.clone().map(|h| (h, Action::StopAll)));
        let refused = self.hotkeys.set(wanted);
        if !refused.is_empty() {
            self.notify(format!("{} {}", self.text().hotkey_refused, refused.join(", ")), true);
        }
    }

    fn request(&self, sound: &Sound, start: f64, paused: bool) -> Option<PlayRequest> {
        let gain = self.gains.get(&sound.id)?.clone();
        Some(PlayRequest { sound_id: sound.id, path: sound.path.clone(), start, paused, gain })
    }

    fn play(&self, id: u64) {
        if let Some(request) = self.library.get(id).and_then(|s| self.request(s, 0.0, false)) {
            self.engine.remote.play(request);
        }
    }

    fn add_files(&mut self, paths: Vec<PathBuf>) {
        let added = self.library.add(paths);
        for id in &added {
            self.gains.insert(*id, Arc::new(AtomicF32::new(1.0)));
            if let Some(sound) = self.library.get(*id) {
                let _ = self.to_probe.send((*id, sound.path.clone()));
            }
        }
        let t = self.text();
        if added.is_empty() {
            self.notify(t.nothing_added.into(), false);
        } else {
            self.changed();
            self.notify(format!("{} {}", added.len(), t.added), false);
        }
    }

    fn remove(&mut self, id: u64) {
        let Some(index) = self.library.sounds.iter().position(|s| s.id == id) else { return };
        self.engine.shared.playing().iter().filter(|p| p.sound_id == id).for_each(|p| p.stop());
        let sound = self.library.sounds.remove(index);
        self.selected = None;
        self.changed();
        self.notify(format!("{} {}", self.text().removed, sound.name), false);
        let had_hotkey = sound.hotkey.is_some();
        if let Some(notice) = &mut self.notice {
            notice.undo = Some((index, sound));
        }
        if had_hotkey {
            self.sync_hotkeys();
        }
    }

    fn undo_remove(&mut self, index: usize, mut sound: Sound) {
        // The combination may have been given to another sound in the meantime.
        let taken = |h: &String| {
            self.library.settings.stop_hotkey.as_ref() == Some(h)
                || self.library.sounds.iter().any(|s| s.hotkey.as_ref() == Some(h))
        };
        if sound.hotkey.as_ref().is_some_and(taken) {
            sound.hotkey = None;
        }
        // So may the id, or the file may have been added again.
        if self.library.get(sound.id).is_some() || self.library.sounds.iter().any(|s| s.path == sound.path) {
            return;
        }
        self.selected = Some(sound.id);
        self.library.sounds.insert(index.min(self.library.sounds.len()), sound);
        self.changed();
        self.sync_hotkeys();
    }

    /// Opens a system file dialog without blocking the window.
    fn choose_files(&self, ctx: &egui::Context, folders: bool) {
        let dialog = rfd::AsyncFileDialog::new();
        let (to_ui, ctx) = (self.to_ui.clone(), ctx.clone());
        let deliver = move |handles: Option<Vec<rfd::FileHandle>>| {
            let paths: Vec<_> = handles.into_iter().flatten().map(|h| h.path().to_owned()).collect();
            if !paths.is_empty() {
                let _ = to_ui.send(Background::Files(collect_audio_files(paths)));
                ctx.request_repaint();
            }
        };
        if folders {
            let picked = dialog.pick_folders();
            thread::spawn(move || deliver(pollster::block_on(picked)));
        } else {
            let picked = dialog.add_filter("Audio", decode::EXTENSIONS).pick_files();
            thread::spawn(move || deliver(pollster::block_on(picked)));
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.from_background.try_recv() {
            match message {
                Background::Files(paths) => self.add_files(paths),
                Background::Probed(id, Ok(duration)) => {
                    self.broken.remove(&id);
                    if let Some(sound) = self.library.get_mut(id)
                        && sound.duration != duration
                    {
                        sound.duration = duration;
                        self.changed();
                    }
                }
                Background::Probed(id, Err(e)) => {
                    self.broken.insert(id, e);
                }
            }
        }
        let failed = std::mem::take(&mut self.engine.shared.status().failed_sounds);
        for (id, error) in failed {
            if let Some(sound) = self.library.get(id) {
                let reason = if sound.path.exists() { error } else { self.text().file_missing.to_owned() };
                self.notify(format!("{} {} ({reason})", self.text().cannot_play, sound.name), true);
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        if !dropped.is_empty() {
            let (to_ui, ctx) = (self.to_ui.clone(), ctx.clone());
            thread::spawn(move || {
                let _ = to_ui.send(Background::Files(collect_audio_files(dropped)));
                ctx.request_repaint();
            });
        }
    }

    fn visible_sounds(&self) -> Vec<usize> {
        let needle = self.search.trim().to_lowercase();
        let sounds = self.library.sounds.iter().enumerate();
        sounds.filter(|(_, s)| needle.is_empty() || s.name.to_lowercase().contains(&needle)).map(|(i, _)| i).collect()
    }

    // ---- keyboard -------------------------------------------------------

    fn keyboard(&mut self, ctx: &egui::Context, visible: &[usize]) {
        if self.settings_open || self.renaming.is_some() || self.capturing.is_some() || ctx.egui_wants_keyboard_input()
        {
            return;
        }
        let pressed = |key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let step = i64::from(pressed(Key::ArrowDown)) - i64::from(pressed(Key::ArrowUp));
        if step != 0 && !visible.is_empty() {
            let ids: Vec<u64> = visible.iter().map(|i| self.library.sounds[*i].id).collect();
            let current = ids.iter().position(|id| Some(*id) == self.selected);
            let next = current.map_or(0, |c| (c as i64 + step).clamp(0, ids.len() as i64 - 1) as usize);
            self.selected = Some(ids[next]);
            self.scroll_to_selected = true;
        }
        if let Some(id) = self.selected {
            if pressed(Key::Enter) {
                self.play(id);
            } else if pressed(Key::Delete) {
                self.remove(id);
            }
        }
        if pressed(Key::Escape) {
            self.engine.remote.stop_all();
        }
        if pressed(Key::Space)
            && let Some(current) = self.engine.shared.playing().last()
        {
            current.set_paused(!current.paused());
        }
    }

    fn capture_keys(&mut self, ctx: &egui::Context) {
        let Some(target) = self.capturing else { return };
        let pressed = ctx.input_mut(|i| {
            let found = i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            });
            i.events.retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
            found
        });
        let Some((key, modifiers)) = pressed else { return };
        if key == Key::Escape {
            self.end_capture();
            return;
        }
        match hotkeys::capture(key, modifiers) {
            Capture::NeedsModifier => self.capture_hint = Some(self.text().hotkey_modifier),
            Capture::Unsupported => self.capture_hint = Some(self.text().hotkey_unsupported),
            Capture::Combo(combo) => {
                self.library.release_hotkey(&combo);
                self.set_hotkey(target, Some(combo));
                self.end_capture();
            }
        }
    }

    fn begin_capture(&mut self, target: HotkeyTarget) {
        // Existing shortcuts would fire (or swallow the keys) while choosing.
        self.hotkeys.clear();
        self.capturing = Some(target);
        self.capture_hint = None;
    }

    fn end_capture(&mut self) {
        self.capturing = None;
        self.sync_hotkeys();
    }

    fn set_hotkey(&mut self, target: HotkeyTarget, hotkey: Option<String>) {
        match target {
            HotkeyTarget::Stop => self.library.settings.stop_hotkey = hotkey,
            HotkeyTarget::Sound(id) => {
                if let Some(sound) = self.library.get_mut(id) {
                    sound.hotkey = hotkey;
                }
            }
        }
        self.changed();
    }

    // ---- drawing --------------------------------------------------------

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let t = self.text();
        ui.horizontal(|ui| {
            let add = egui::Button::new(RichText::new(format!("+  {}", t.add_files)).color(Color32::BLACK).strong())
                .fill(theme::AMBER);
            if ui.add(add).clicked() {
                self.choose_files(ui.ctx(), false);
            }
            if ui.button(t.add_folder).clicked() {
                self.choose_files(ui.ctx(), true);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(t.settings).clicked() {
                    self.settings_open = true;
                    self.engine.remote.refresh_devices();
                }
                let width = ui.available_width().min(240.0);
                let edit = egui::TextEdit::singleline(&mut self.search).hint_text(t.search).margin(vec2(10.0, 6.0));
                ui.add_sized([width, 30.0], edit);
            });
        });
    }

    fn sound_table(&mut self, ui: &mut egui::Ui, visible: &[usize], playing: &[Arc<Playback>]) {
        let t = self.text();
        if visible.is_empty() {
            let (title, hint) =
                if self.library.sounds.is_empty() { (t.empty_title, t.empty_hint) } else { (t.no_match, "") };
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.36);
                ui.heading(title);
                ui.label(RichText::new(hint).color(theme::DIM));
            });
            return;
        }
        let mut action = None;
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .auto_shrink(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(26.0))
            .column(Column::remainder().at_least(140.0).clip(true))
            .column(Column::exact(64.0))
            .column(Column::exact(92.0))
            .column(Column::exact(130.0));
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(row) = visible.iter().position(|i| Some(self.library.sounds[*i].id) == self.selected)
        {
            table = table.scroll_to_row(row, None);
        }
        table
            .header(26.0, |mut header| {
                for title in ["", t.col_name, t.col_length, t.col_level, t.col_hotkey] {
                    header.col(|ui| {
                        ui.label(RichText::new(title).small().color(theme::DIM));
                    });
                }
            })
            .body(|body| {
                body.rows(36.0, visible.len(), |mut row| {
                    let sound = &self.library.sounds[visible[row.index()]];
                    let id = sound.id;
                    let is_playing = playing.iter().any(|p| p.sound_id == id);
                    row.set_selected(self.selected == Some(id));
                    row.col(|ui| {
                        if is_playing {
                            // Painted, because not every font has a play symbol.
                            let c = ui.max_rect().center();
                            let corners = [vec2(-4.0, -6.0), vec2(6.0, 0.0), vec2(-4.0, 6.0)].map(|d| c + d);
                            let fill = egui::Shape::convex_polygon(corners.to_vec(), theme::AMBER, egui::Stroke::NONE);
                            ui.painter().add(fill);
                        }
                    });
                    row.col(|ui| {
                        let broken = self.broken.get(&id);
                        let color = match (broken, is_playing) {
                            (Some(_), _) => theme::RED,
                            (None, true) => theme::AMBER,
                            (None, false) => theme::TEXT,
                        };
                        let label = ui.add(egui::Label::new(RichText::new(&sound.name).color(color)).truncate());
                        if let Some(error) = broken {
                            let reason = if sound.path.exists() { error } else { t.file_missing };
                            label.on_hover_text(format!("{reason}\n{}", sound.path.display()));
                        }
                    });
                    row.col(|ui| {
                        let length = sound.duration.map_or_else(|| "–".into(), format_time);
                        ui.label(RichText::new(length).color(theme::DIM));
                    });
                    row.col(|ui| {
                        let mut db = sound.gain_db;
                        if ui.add(level_value(&mut db, t)).changed() {
                            action = Some(RowAction::SetGain(id, db));
                        }
                    });
                    row.col(|ui| {
                        let text = sound.hotkey.as_deref().unwrap_or(t.assign);
                        let color = if sound.hotkey.is_some() { theme::TEXT } else { theme::DIM };
                        let button = egui::Button::new(RichText::new(text).color(color)).frame_when_inactive(false);
                        if ui.add(button).on_hover_text(t.hotkey_assign).clicked() {
                            action = Some(RowAction::AssignHotkey(id));
                        }
                    });
                    let response = row.response();
                    if response.clicked() || response.secondary_clicked() {
                        self.selected = Some(id);
                    }
                    if response.double_clicked() {
                        action = Some(RowAction::Play(id));
                    }
                    response.context_menu(|ui| {
                        let mut item = |ui: &mut egui::Ui, text, value| {
                            if ui.button(text).clicked() {
                                action = Some(value);
                            }
                        };
                        item(ui, t.play, RowAction::Play(id));
                        item(ui, t.rename, RowAction::Rename(id));
                        item(ui, t.reset_level, RowAction::SetGain(id, 0.0));
                        item(ui, t.hotkey_assign, RowAction::AssignHotkey(id));
                        if sound.hotkey.is_some() {
                            item(ui, t.hotkey_clear, RowAction::ClearHotkey(id));
                        }
                        item(ui, t.open_folder, RowAction::OpenFolder(id));
                        ui.separator();
                        item(ui, t.remove, RowAction::Remove(id));
                    });
                });
            });
        if let Some(action) = action {
            self.apply_row_action(action);
        }
    }

    fn apply_row_action(&mut self, action: RowAction) {
        match action {
            RowAction::Play(id) => self.play(id),
            RowAction::Remove(id) => self.remove(id),
            RowAction::Rename(id) => {
                self.renaming = self.library.get(id).map(|s| (id, s.name.clone()));
            }
            RowAction::AssignHotkey(id) => self.begin_capture(HotkeyTarget::Sound(id)),
            RowAction::ClearHotkey(id) => {
                self.set_hotkey(HotkeyTarget::Sound(id), None);
                self.sync_hotkeys();
            }
            RowAction::SetGain(id, db) => {
                if let Some(sound) = self.library.get_mut(id) {
                    sound.gain_db = db;
                }
                if let Some(gain) = self.gains.get(&id) {
                    gain.set(db_to_gain(db));
                }
                self.changed();
            }
            RowAction::OpenFolder(id) => {
                if let Some(sound) = self.library.get(id) {
                    reveal(&sound.path);
                }
            }
        }
    }

    fn player(&mut self, ui: &mut egui::Ui, playing: &[Arc<Playback>]) {
        let t = self.text();
        let current = playing.last();
        ui.horizontal(|ui| {
            let paused = current.is_some_and(|c| c.paused());
            let size = vec2(98.0, 32.0);
            ui.add_enabled_ui(current.is_some(), |ui| {
                if ui.add_sized(size, egui::Button::new(if paused { t.resume } else { t.pause })).clicked() {
                    playing.iter().for_each(|p| p.set_paused(!paused));
                }
                if ui.add_sized(size, egui::Button::new(t.stop)).clicked() {
                    self.engine.remote.stop_all();
                }
            });
            let sound = current.and_then(|c| self.library.get(c.sound_id));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let length = sound.and_then(|s| s.duration);
                let position = self.seeking.or(current.map(|c| c.position()));
                if let Some(position) = position {
                    let position = length.map_or(position, |l| position.min(l));
                    let total = length.map_or_else(|| "–".into(), format_time);
                    ui.label(RichText::new(format!("{} / {total}", format_time(position))).color(theme::DIM));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let (name, color) =
                        sound.map_or((t.nothing_playing, theme::DIM), |s| (s.name.as_str(), theme::TEXT));
                    ui.add(egui::Label::new(RichText::new(name).color(color)).truncate());
                });
            });
        });
        self.seek_bar(ui, current);
        ui.add_space(2.0);

        let settings = &mut self.library.settings;
        let mut changed = level_strip(ui, t.volume, &mut settings.volume_db, self.meters[0], t);
        if settings.virtual_mic.is_some() {
            changed |= level_strip(ui, t.volume_mic, &mut settings.virtual_mic_volume_db, self.meters[1], t);
        }
        if changed {
            self.apply_levels();
            self.changed();
        }
    }

    fn seek_bar(&mut self, ui: &mut egui::Ui, current: Option<&Arc<Playback>>) {
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::click_and_drag());
        let bar = egui::Rect::from_center_size(rect.center(), vec2(rect.width(), 5.0));
        let sound = current.and_then(|c| self.library.get(c.sound_id));
        let length = sound.and_then(|s| s.duration).filter(|l| *l > 0.0);
        ui.painter().rect_filled(bar, 2.5, theme::RAISED);
        let (Some(current), Some(sound), Some(length)) = (current, sound, length) else {
            self.seeking = None;
            return;
        };
        if let Some(pointer) = response.interact_pointer_pos() {
            self.seeking = Some(f64::from((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * length);
        }
        let position = self.seeking.unwrap_or_else(|| current.position()).min(length);
        let x = rect.left() + rect.width() * (position / length) as f32;
        ui.painter().rect_filled(bar.with_max_x(x), 2.5, theme::AMBER);
        if response.hovered() || response.dragged() {
            ui.painter().circle_filled(egui::pos2(x, bar.center().y), 6.0, theme::AMBER);
        }
        if (response.drag_stopped() || response.clicked())
            && let Some(target) = self.seeking.take()
        {
            // Restarting at the new position keeps the audio thread simple.
            current.stop();
            if let Some(request) = self.request(sound, target, current.paused()) {
                self.engine.remote.play(request);
            }
        }
    }

    fn notice_bar(&mut self, ui: &mut egui::Ui) {
        let Some(notice) = &self.notice else { return };
        if notice.until <= Instant::now() {
            self.notice = None;
            return;
        }
        ui.ctx().request_repaint_after(notice.until - Instant::now());
        let mut undo = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                undo = notice.undo.is_some() && ui.button(self.text().undo).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let color = if notice.error { theme::RED } else { theme::DIM };
                    let label = ui.add(egui::Label::new(RichText::new(&notice.text).color(color)).truncate());
                    label.on_hover_text(&notice.text);
                });
            });
        });
        if undo && let Some((index, sound)) = self.notice.take().and_then(|n| n.undo) {
            self.undo_remove(index, sound);
        }
    }

    fn rename_dialog(&mut self, ctx: &egui::Context) {
        let t = self.text();
        let Some((id, name)) = &mut self.renaming else { return };
        let mut done = None;
        let modal = dialog("rename").show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(t.rename);
            let edit = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
            if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                done = Some(true);
            } else if !edit.has_focus() {
                edit.request_focus();
            }
            ui.horizontal(|ui| {
                if ui.button(t.rename).clicked() {
                    done = Some(true);
                }
                if ui.button(t.close).clicked() {
                    done = Some(false);
                }
            });
        });
        if modal.should_close() {
            done.get_or_insert(false);
        }
        let Some(accept) = done else { return };
        let (id, name) = (*id, name.trim().to_owned());
        self.renaming = None;
        if accept
            && !name.is_empty()
            && let Some(sound) = self.library.get_mut(id)
        {
            sound.name = name;
            self.changed();
        }
    }

    fn capture_dialog(&mut self, ctx: &egui::Context) {
        let Some(target) = self.capturing else { return };
        let t = self.text();
        let subject = match target {
            HotkeyTarget::Stop => t.stop_hotkey,
            HotkeyTarget::Sound(id) => self.library.get(id).map_or("", |s| s.name.as_str()),
        };
        let mut clear = false;
        let modal = dialog("capture").show(ctx, |ui| {
            ui.set_width(340.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Label::new(RichText::new(subject).color(theme::DIM)).truncate());
                ui.heading(RichText::new(t.hotkey_press).color(theme::AMBER));
                ui.label(self.capture_hint.unwrap_or(t.hotkey_cancel));
                clear = ui.button(t.hotkey_clear).clicked();
            });
        });
        if clear {
            self.set_hotkey(target, None);
        }
        if clear || modal.backdrop_response.clicked() {
            self.end_capture();
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let before = self.library.settings.clone();
        let mut capture = false;
        let mut close = false;
        let t = self.text();
        let modal = dialog("settings").show(ctx, |ui| {
            let screen = ui.ctx().content_rect().size();
            ui.set_width((screen.x - 60.0).min(480.0));
            let height = (screen.y - 130.0).max(120.0);
            egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).show(ui, |ui| {
                ui.heading(t.settings);
                let settings = &mut self.library.settings;
                let status = self.engine.shared.status();

                device_picker(
                    ui,
                    t,
                    t.speakers,
                    t.system_default,
                    &mut settings.speakers,
                    &status.outputs,
                    &status.speakers_error,
                );
                ui.separator();
                device_picker(
                    ui,
                    t,
                    t.virtual_mic,
                    t.off,
                    &mut settings.virtual_mic,
                    &status.outputs,
                    &status.virtual_mic_error,
                );
                ui.label(RichText::new(t.virtual_mic_hint).small().color(theme::DIM));
                if cfg!(any(windows, target_os = "macos")) {
                    ui.hyperlink_to(RichText::new(t.virtual_mic_link).small(), VB_CABLE);
                }
                ui.add_enabled_ui(settings.virtual_mic.is_some(), |ui| {
                    device_picker(
                        ui,
                        t,
                        t.microphone,
                        t.off,
                        &mut settings.microphone,
                        &status.inputs,
                        &status.microphone_error,
                    );
                    ui.horizontal(|ui| {
                        ui.label(t.microphone_level);
                        ui.add(level_value(&mut settings.microphone_db, t));
                    });
                });
                drop(status);
                if ui.button(t.refresh).clicked() {
                    self.engine.remote.refresh_devices();
                }
                ui.separator();
                ui.checkbox(&mut settings.limiter, t.limiter);
                ui.checkbox(&mut settings.overlap, t.overlap);
                ui.horizontal(|ui| {
                    ui.label(t.stop_hotkey);
                    capture = ui.button(settings.stop_hotkey.as_deref().unwrap_or(t.assign)).clicked();
                });
                ui.horizontal(|ui| {
                    ui.label(t.language);
                    ui.selectable_value(&mut settings.language, Lang::Tr, "Türkçe");
                    ui.selectable_value(&mut settings.language, Lang::En, "English");
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                close = ui.button(t.close).clicked();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let version = concat!("Soundra ", env!("CARGO_PKG_VERSION"));
                    ui.hyperlink_to(RichText::new(version).small(), env!("CARGO_PKG_REPOSITORY"));
                });
            });
        });
        if close || (modal.should_close() && self.capturing.is_none()) {
            self.settings_open = false;
        }
        if self.library.settings != before {
            self.engine.remote.setup(device_setup(&self.library));
            self.apply_levels();
            self.changed();
        }
        if capture {
            self.begin_capture(HotkeyTarget::Stop);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive(ctx);
        if let Some(since) = self.unsaved_since {
            match SAVE_DELAY.checked_sub(since.elapsed()) {
                Some(wait) => ctx.request_repaint_after(wait),
                None => self.save(),
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.capture_keys(&ctx);
        let playing = self.engine.shared.playing();
        let mut visible = self.visible_sounds();
        self.keyboard(&ctx, &visible);
        if visible.iter().any(|i| *i >= self.library.sounds.len()) {
            visible = self.visible_sounds();
        }

        let shared = &self.engine.shared;
        let elapsed = ctx.input(|i| i.stable_dt).min(0.1);
        for (meter, output) in self.meters.iter_mut().zip([&shared.speakers, &shared.virtual_mic]) {
            *meter = take_peak(output).max(*meter - elapsed * 1.6);
        }
        // The window only redraws continuously while there is something to show.
        if !playing.is_empty() || self.meters.iter().any(|m| *m > 0.0) {
            ctx.request_repaint_after(FRAME);
        }

        let bar = egui::Frame::new().fill(theme::PANEL).inner_margin(12);
        egui::Panel::top("toolbar").frame(bar).show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("player").frame(bar).show(ui, |ui| {
            self.notice_bar(ui);
            self.player(ui, &playing);
        });
        let list = egui::Frame::new().fill(theme::BACKGROUND).inner_margin(egui::Margin::symmetric(8, 4));
        egui::CentralPanel::default().frame(list).show(ui, |ui| self.sound_table(ui, &visible, &playing));

        self.settings_dialog(&ctx);
        self.rename_dialog(&ctx);
        self.capture_dialog(&ctx);
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop"));
            let (painter, rect) = (ctx.layer_painter(layer), ctx.content_rect());
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(190));
            let font = egui::FontId::proportional(24.0);
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, self.text().drop_here, font, theme::AMBER);
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if self.unsaved_since.is_some() {
            self.save();
        }
    }
}

fn device_setup(library: &Library) -> DeviceSetup {
    let s = &library.settings;
    DeviceSetup { speakers: s.speakers.clone(), virtual_mic: s.virtual_mic.clone(), microphone: s.microphone.clone() }
}

fn dialog(id: &'static str) -> egui::Modal {
    let frame = egui::Frame::new().fill(theme::PANEL).stroke(egui::Stroke::new(1.0, theme::LINE));
    egui::Modal::new(egui::Id::unique(id)).frame(frame.corner_radius(10).inner_margin(20))
}

fn take_peak(output: &OutputControl) -> f32 {
    let peak = output.peak.get();
    output.peak.set(0.0);
    meter_position(peak)
}

/// Maps a linear peak to 0..1 on a decibel scale.
fn meter_position(peak: f32) -> f32 {
    ((gain_to_db(peak) - MIN_DB) / -MIN_DB).clamp(0.0, 1.0)
}

fn format_db(db: f32, t: &Text) -> String {
    match db {
        _ if db <= MIN_DB => t.muted.into(),
        _ if db.abs() < 0.05 => "0.0 dB".into(),
        _ => format!("{db:+.1} dB"),
    }
}

fn level_value<'a>(db: &'a mut f32, t: &'a Text) -> egui::DragValue<'a> {
    egui::DragValue::new(db)
        .range(MIN_DB..=MAX_DB)
        .speed(0.15)
        .custom_formatter(|v, _| format_db(v as f32, t))
        .custom_parser(parse_db)
}

fn parse_db(text: &str) -> Option<f64> {
    let number = text.trim().to_lowercase().replace("db", "").replace(',', ".").replace('−', "-");
    number.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Volume slider with its meter underneath. Double-click returns to 0 dB.
fn level_strip(ui: &mut egui::Ui, label: &str, db: &mut f32, meter: f32, t: &Text) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(98.0, 28.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(98.0);
            ui.label(RichText::new(label).color(theme::DIM));
        });
        let value_width = 92.0;
        let width = (ui.available_width() - value_width - 8.0).max(80.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.spacing_mut().slider_width = width;
            ui.spacing_mut().interact_size.y = 20.0;
            let slider = ui.add(egui::Slider::new(db, MIN_DB..=MAX_DB).show_value(false));
            slider.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, label));
            changed |= slider.changed();
            if slider.double_clicked() {
                *db = 0.0;
                changed = true;
            }
            let (rect, _) = ui.allocate_exact_size(vec2(width, 4.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 2.0, theme::RAISED);
            for (from, to, color) in [(0.0, 0.75, theme::GREEN), (0.75, 0.93, theme::AMBER), (0.93, 1.0, theme::RED)] {
                if meter > from {
                    let x = |v: f32| rect.left() + rect.width() * v;
                    let zone = egui::Rect::from_x_y_ranges(x(from)..=x(meter.min(to)), rect.y_range());
                    painter.rect_filled(zone, 2.0, color);
                }
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            changed |= ui.add(level_value(db, t)).changed();
        });
    });
    changed
}

fn device_picker(
    ui: &mut egui::Ui,
    t: &Text,
    label: &str,
    none: &str,
    choice: &mut Option<DeviceRef>,
    devices: &[DeviceRef],
    error: &Option<String>,
) {
    ui.label(label);
    let shown = choice.as_ref().map_or(none, |d| d.name.as_str()).to_owned();
    egui::ComboBox::from_id_salt(label).selected_text(shown).width(ui.available_width()).truncate().show_ui(ui, |ui| {
        ui.selectable_value(choice, None, none);
        for device in devices {
            ui.selectable_value(choice, Some(device.clone()), &device.name);
        }
    });
    if let Some(error) = error {
        ui.label(RichText::new(format!("{} {error}", t.device_missing)).small().color(theme::RED));
    }
}

fn format_time(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Shows a file in the system file manager.
fn reveal(path: &Path) {
    use std::process::Command;
    #[cfg(windows)]
    let child = {
        use std::os::windows::process::CommandExt;
        // Explorer wants the quotes around the path only, not the whole argument.
        Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn()
    };
    #[cfg(target_os = "macos")]
    let child = Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let child = Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
    if let Ok(mut child) = child {
        thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_levels_are_readable() {
        assert_eq!(format_time(0.4), "0:00");
        assert_eq!(format_time(75.9), "1:15");
        assert_eq!(format_time(3725.0), "1:02:05");
        assert_eq!(format_db(6.0, Lang::En.text()), "+6.0 dB");
        assert_eq!(format_db(-0.01, Lang::En.text()), "0.0 dB");
        assert_eq!(format_db(-60.0, Lang::En.text()), "Muted");
    }

    #[test]
    fn typed_levels_are_understood() {
        assert_eq!(parse_db("+6,5 dB"), Some(6.5));
        assert_eq!(parse_db("-12"), Some(-12.0));
        assert_eq!(parse_db("loud"), None);
        assert_eq!(parse_db("nan"), None);
    }

    #[test]
    fn meter_scale() {
        assert_eq!(meter_position(0.0), 0.0);
        assert_eq!(meter_position(1.0), 1.0);
        assert!((meter_position(0.0316) - 0.5).abs() < 0.01);
    }
}
