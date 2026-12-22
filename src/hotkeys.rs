//! System-wide keyboard shortcuts.

use crate::audio::engine::{PlayRequest, Remote};
use eframe::egui::{self, Key};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

#[derive(Clone)]
pub enum Action {
    Play(PlayRequest),
    StopAll,
}

type Actions = Arc<Mutex<HashMap<u32, Action>>>;

pub struct Hotkeys {
    manager: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    actions: Actions,
}

impl Hotkeys {
    /// Must be created on the UI thread. Events go straight to the engine, so
    /// shortcuts work while the window is minimised.
    pub fn new(remote: Remote) -> Self {
        let actions = Actions::default();
        let lookup = actions.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state() != HotKeyState::Pressed {
                return;
            }
            let action = lookup.lock().unwrap_or_else(PoisonError::into_inner).get(&event.id()).cloned();
            match action {
                Some(Action::Play(request)) => remote.play(request),
                Some(Action::StopAll) => remote.stop_all(),
                None => {}
            }
        }));
        Self { manager: GlobalHotKeyManager::new().ok(), registered: Vec::new(), actions }
    }

    /// Replaces all shortcuts. Returns the ones the system refused, usually
    /// because another program already owns them.
    pub fn set(&mut self, wanted: Vec<(String, Action)>) -> Vec<String> {
        self.clear();
        let mut refused = Vec::new();
        for (text, action) in wanted {
            let hotkey = text.parse::<HotKey>().ok();
            let registered = match (&self.manager, hotkey) {
                (Some(manager), Some(hotkey)) => manager.register(hotkey).is_ok(),
                _ => false,
            };
            if let (true, Some(hotkey)) = (registered, hotkey) {
                self.registered.push(hotkey);
                self.actions.lock().unwrap_or_else(PoisonError::into_inner).insert(hotkey.id(), action);
            } else {
                refused.push(text);
            }
        }
        refused
    }

    pub fn clear(&mut self) {
        self.actions.lock().unwrap_or_else(PoisonError::into_inner).clear();
        for hotkey in self.registered.drain(..) {
            if let Some(manager) = &self.manager {
                let _ = manager.unregister(hotkey);
            }
        }
    }
}

/// Outcome of a key press while the user is choosing a shortcut.
#[derive(Debug, PartialEq)]
pub enum Capture {
    Combo(String),
    /// A plain letter would be swallowed while typing in other programs.
    NeedsModifier,
    Unsupported,
}

pub fn capture(key: Key, modifiers: egui::Modifiers) -> Capture {
    let name = key.name();
    let function_key = name.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok_and(|n| n <= 24));
    let plain = name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric());
    let navigation = matches!(
        key,
        Key::ArrowUp
            | Key::ArrowDown
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::Insert
            | Key::Space
    );
    if !(function_key || plain || navigation) {
        return Capture::Unsupported;
    }
    let mut combo = String::new();
    for (held, label) in
        [(modifiers.ctrl, "Ctrl+"), (modifiers.alt, "Alt+"), (modifiers.mac_cmd, "Cmd+"), (modifiers.shift, "Shift+")]
    {
        if held {
            combo.push_str(label);
        }
    }
    if !function_key && !(modifiers.ctrl || modifiers.alt || modifiers.mac_cmd) {
        return Capture::NeedsModifier;
    }
    combo.push_str(name);
    Capture::Combo(combo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Modifiers;

    #[test]
    fn every_captured_combo_can_be_registered() {
        let mut combos = 0;
        for key in Key::ALL {
            for m in [Modifiers::NONE, Modifiers::CTRL, Modifiers::ALT | Modifiers::SHIFT] {
                if let Capture::Combo(text) = capture(*key, m) {
                    text.parse::<HotKey>().unwrap_or_else(|e| panic!("{text}: {e}"));
                    combos += 1;
                }
            }
        }
        assert!(combos > 100);
    }

    #[test]
    fn typing_keys_need_a_modifier() {
        assert_eq!(capture(Key::A, Modifiers::SHIFT), Capture::NeedsModifier);
        assert_eq!(capture(Key::A, Modifiers::CTRL), Capture::Combo("Ctrl+A".into()));
        assert_eq!(capture(Key::F5, Modifiers::NONE), Capture::Combo("F5".into()));
        assert_eq!(capture(Key::Tab, Modifiers::CTRL), Capture::Unsupported);
    }
}
