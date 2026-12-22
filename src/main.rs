#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod hotkeys;
mod i18n;
mod library;
mod theme;

use eframe::egui;
use std::{fs, path::PathBuf};

fn data_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "Soundra")
        .map_or_else(|| PathBuf::from("."), |dirs| dirs.data_dir().to_owned())
}

/// Two running copies would overwrite each other's list.
fn lock_instance(dir: &std::path::Path) -> Result<Option<fs::File>, ()> {
    let _ = fs::create_dir_all(dir);
    let Ok(file) = fs::File::create(dir.join("soundra.lock")) else { return Ok(None) };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Err(()),
        // Some file systems have no locks; that is no reason not to start.
        Err(fs::TryLockError::Error(_)) => Ok(None),
    }
}

fn message(level: rfd::MessageLevel, text: &str) {
    rfd::MessageDialog::new().set_level(level).set_title("Soundra").set_description(text).show();
}

fn main() {
    let dir = data_dir();
    let Ok(_lock) = lock_instance(&dir) else {
        message(rfd::MessageLevel::Info, i18n::Lang::system().text().already_running);
        return;
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Soundra")
        .with_app_id("soundra")
        .with_inner_size([840.0, 680.0])
        .with_min_inner_size([560.0, 380.0])
        .with_drag_and_drop(true);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let library = dir.join("library.json");
    let result = eframe::run_native("Soundra", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, library)))));
    if let Err(e) = result {
        message(rfd::MessageLevel::Error, &e.to_string());
        std::process::exit(1);
    }
}
