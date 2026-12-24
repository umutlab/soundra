#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;
mod setup;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use soundra_core::decode::{decode, Clip, EXTENSIONS};
use soundra_core::engine::{self, Audience, Engine, Output, Status};
use soundra_core::library::{load_candidate, Library, Settings, Sound};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

/// Sounds up to this long are decoded at startup, so the first press is instant.
const PRELOAD_SECONDS: f32 = 30.0;
/// Decoded sounds kept in memory. Others are decoded again when played.
const CACHE_BYTES: usize = 256 * 1024 * 1024;

struct App {
    library: Mutex<Library>,
    clips: Mutex<HashMap<u64, Arc<Clip>>>,
    /// Being decoded for playing; a second press must not start them twice.
    loading: Mutex<HashSet<u64>>,
    engine: Engine,
}

type Reply<T> = Result<T, String>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn text(error: impl ToString) -> String {
    error.to_string()
}

impl App {
    fn clip(&self, id: u64) -> Reply<Arc<Clip>> {
        if let Some(clip) = lock(&self.clips).get(&id) {
            return Ok(clip.clone());
        }
        let path = {
            let library = lock(&self.library);
            library.path(library.get(id).map_err(text)?)
        };
        // Decoded without holding a lock, so other sounds keep working meanwhile.
        let clip = Arc::new(decode(&path).map_err(text)?);
        self.remember(id, clip.clone());
        Ok(clip)
    }

    fn remember(&self, id: u64, clip: Arc<Clip>) {
        let size = |c: &Clip| size_of_val(c.frames.as_slice());
        let mut clips = lock(&self.clips);
        let mut total = size(&clip) + clips.values().map(|c| size(c)).sum::<usize>();
        // Drops the largest first: that frees the most for the fewest slow starts.
        while total > CACHE_BYTES {
            let Some((&largest, _)) = clips.iter().max_by_key(|(_, c)| size(c)) else {
                return;
            };
            total -= clips.remove(&largest).map_or(0, |c| size(&c));
        }
        clips.insert(id, clip);
    }

    /// Starts a sound, or stops it if it is already playing.
    fn toggle(&self, id: u64) -> Reply<()> {
        if self.engine.status().playing.iter().any(|p| p.sound == id) {
            self.engine.stop(id);
            return Ok(());
        }
        if !lock(&self.loading).insert(id) {
            return Ok(());
        }
        let clip = self.clip(id);
        lock(&self.loading).remove(&id);
        let clip = clip?;
        let (gain, alone) = {
            let library = lock(&self.library);
            let gain = library.get(id).map_err(text)?.volume;
            (gain, library.settings().one_at_a_time)
        };
        if alone {
            self.engine.stop_all();
        }
        self.engine.play(id, &clip, gain, Audience::Everyone);
        Ok(())
    }
}

/// Re-registers every shortcut. Returns those another program already owns.
/// Main thread only: the plugin deadlocks if a shortcut is pressed meanwhile.
fn sync_shortcuts(handle: &AppHandle) -> Vec<String> {
    let (sounds, stop) = {
        let app = handle.state::<App>();
        let library = lock(&app.library);
        let sounds: Vec<_> = library
            .sounds()
            .iter()
            .filter_map(|s| Some((s.id, s.hotkey.clone()?)))
            .collect();
        (sounds, library.settings().stop_hotkey.clone())
    };
    let shortcuts = handle.global_shortcut();
    let _ = shortcuts.unregister_all();
    let mut failed = Vec::new();
    let mut register = |keys: String, action: Box<dyn Fn(&AppHandle) + Send + Sync>| {
        let result = shortcuts.on_shortcut(keys.as_str(), move |handle, _, event| {
            if event.state == ShortcutState::Pressed {
                action(handle);
            }
        });
        if result.is_err() {
            failed.push(keys);
        }
    };
    for (id, keys) in sounds {
        register(
            keys,
            Box::new(move |handle| {
                // Decoding a long sound must not hold up the window or other shortcuts.
                let handle = handle.clone();
                std::thread::spawn(move || {
                    let _ = handle.state::<App>().toggle(id);
                });
            }),
        );
    }
    if let Some(keys) = stop {
        register(
            keys,
            Box::new(|handle| handle.state::<App>().engine.stop_all()),
        );
    }
    failed
}

/// Rejects a shortcut that is malformed or already used inside Soundra.
fn check_shortcut(library: &Library, keys: Option<&str>, owner: Option<u64>) -> Reply<()> {
    let Some(keys) = keys.filter(|k| !k.is_empty()) else {
        return Ok(());
    };
    let parse = |k: &str| k.parse::<Shortcut>().ok();
    let wanted = parse(keys).ok_or("Bu kısayol kullanılamıyor.")?;
    let clash = library
        .sounds()
        .iter()
        .find(|s| Some(s.id) != owner && s.hotkey.as_deref().and_then(parse) == Some(wanted));
    if let Some(sound) = clash {
        return Err(format!("Bu kısayolu “{}” kullanıyor.", sound.name));
    }
    let stop = library.settings().stop_hotkey.as_deref().and_then(parse);
    if owner.is_some() && stop == Some(wanted) {
        return Err("Bu kısayolu “Hepsini durdur” kullanıyor.".into());
    }
    Ok(())
}

fn report_taken(handle: &AppHandle, keys: Option<&str>) -> Reply<()> {
    let (done, result) = std::sync::mpsc::channel();
    let main = handle.clone();
    handle
        .run_on_main_thread(move || {
            let _ = done.send(sync_shortcuts(&main));
        })
        .map_err(text)?;
    let failed = result.recv().map_err(text)?;
    match keys {
        Some(k) if failed.iter().any(|f| f == k) => {
            Err("Kaydedildi, ama bu kısayolu başka bir program kullanıyor.".into())
        }
        _ => Ok(()),
    }
}

#[derive(Serialize)]
struct Snapshot {
    sounds: Vec<Sound>,
    settings: Settings,
}

#[tauri::command(async)]
fn snapshot(app: State<App>) -> Snapshot {
    let library = lock(&app.library);
    Snapshot {
        sounds: library.sounds().to_vec(),
        settings: library.settings().clone(),
    }
}

#[tauri::command]
fn status(app: State<App>) -> Status {
    app.engine.status()
}

#[derive(Serialize)]
struct Imported {
    added: usize,
    errors: Vec<String>,
}

#[tauri::command(async)]
fn import(app: State<App>, paths: Vec<PathBuf>) -> Imported {
    let mut result = Imported {
        added: 0,
        errors: Vec::new(),
    };
    for path in paths {
        let outcome = load_candidate(&path).and_then(|clip| {
            let sound = lock(&app.library).add(&path, &clip)?;
            app.remember(sound.id, Arc::new(clip));
            Ok(())
        });
        match outcome {
            Ok(()) => result.added += 1,
            Err(e) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                result.errors.push(format!("{name}: {e}"));
            }
        }
    }
    result
}

#[tauri::command(async)]
fn pick_files(handle: AppHandle) -> Vec<PathBuf> {
    handle
        .dialog()
        .file()
        .set_title("Ses ekle")
        .add_filter("Ses dosyaları", &EXTENSIONS)
        .blocking_pick_files()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .collect()
}

#[tauri::command(async)]
fn toggle(app: State<App>, id: u64) -> Reply<()> {
    app.toggle(id)
}

/// Plays a sound for the user only.
#[tauri::command(async)]
fn preview(app: State<App>, id: u64, volume: f32) -> Reply<()> {
    let clip = app.clip(id)?;
    let gain = if volume.is_finite() {
        volume.clamp(0.0, 2.0)
    } else {
        1.0
    };
    app.engine.stop(id);
    app.engine.play(id, &clip, gain, Audience::OnlyMe);
    Ok(())
}

#[tauri::command]
fn stop_all(app: State<App>) {
    app.engine.stop_all();
}

#[tauri::command(async)]
fn update_sound(handle: AppHandle, app: State<App>, sound: Sound) -> Reply<()> {
    let sound = {
        let mut library = lock(&app.library);
        check_shortcut(&library, sound.hotkey.as_deref(), Some(sound.id))?;
        library.update(sound).map_err(text)?
    };
    app.engine.set_gain(sound.id, sound.volume);
    report_taken(&handle, sound.hotkey.as_deref())
}

#[tauri::command(async)]
fn remove_sound(handle: AppHandle, app: State<App>, id: u64) -> Reply<()> {
    app.engine.stop(id);
    lock(&app.library).remove(id).map_err(text)?;
    lock(&app.clips).remove(&id);
    report_taken(&handle, None)
}

#[tauri::command(async)]
fn set_settings(handle: AppHandle, app: State<App>, settings: Settings) -> Reply<()> {
    let (old, new) = {
        let mut library = lock(&app.library);
        let old = library.settings().clone();
        if settings.stop_hotkey != old.stop_hotkey {
            check_shortcut(&library, settings.stop_hotkey.as_deref(), None)?;
        }
        library.set_settings(settings).map_err(text)?;
        (old, library.settings().clone())
    };
    app.engine.set_levels(&new);
    if old.output_device != new.output_device {
        app.engine.set_output(new.output_device.clone());
    }
    if old.stop_hotkey != new.stop_hotkey {
        report_taken(&handle, new.stop_hotkey.as_deref())?;
    }
    Ok(())
}

#[tauri::command(async)]
fn outputs() -> Vec<Output> {
    engine::outputs()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Mic {
    id: String,
    name: String,
    is_default: bool,
    installed: bool,
}

#[tauri::command(async)]
fn microphones() -> Vec<Mic> {
    engine::microphones()
        .into_iter()
        .map(|m| Mic {
            installed: setup::is_installed(&m.id),
            id: m.id,
            name: m.name,
            is_default: m.is_default,
        })
        .collect()
}

#[tauri::command]
fn unsigned_allowed() -> bool {
    setup::unsigned_allowed()
}

#[tauri::command(async)]
fn connect_microphone(id: String, allow_unsigned: bool) -> Reply<()> {
    setup::request_install(&id, allow_unsigned)
}

#[tauri::command(async)]
fn disconnect_microphones() -> Reply<()> {
    setup::request_uninstall()
}

/// The program has no console, so without this a failed start would look like nothing happened.
fn explain_failed_start() {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        default(panic);
        if std::thread::current().name() == Some("main") {
            let text = HSTRING::from(format!(
                "Soundra beklenmedik bir hatayla karşılaştı. Biraz bekleyip yeniden aç.\n\n{panic}"
            ));
            // SAFETY: both strings outlive the call.
            unsafe { MessageBoxW(None, &text, w!("Soundra"), MB_OK | MB_ICONERROR) };
        }
    }));
}

fn main() {
    // The elevated copy started by `setup` does its job and exits without a window.
    if let Some(code) = setup::run_from_arguments() {
        std::process::exit(code);
    }

    explain_failed_start();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| {
            if let Some(window) = handle.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(|tauri| {
            // SOUNDRA_DATA lets tests and portable copies keep their own library.
            let folder = match std::env::var_os("SOUNDRA_DATA") {
                Some(folder) => PathBuf::from(folder),
                None => tauri.path().app_local_data_dir()?,
            };
            let library = Library::open(&folder)?;
            let engine = Engine::start(library.settings())?;
            tauri.manage(App {
                library: Mutex::new(library),
                clips: Mutex::default(),
                loading: Mutex::default(),
                engine,
            });
            sync_shortcuts(tauri.handle());
            if let Some(window) = tauri.get_webview_window("main") {
                window.with_webview(|webview| {
                    // Not essential: without it only a restart after a crash is slower.
                    let _ = browser::end_with_us(&webview);
                })?;
            }

            let handle = tauri.handle().clone();
            std::thread::spawn(move || {
                let app = handle.state::<App>();
                let short: Vec<u64> = lock(&app.library)
                    .sounds()
                    .iter()
                    .filter(|s| s.seconds <= PRELOAD_SECONDS)
                    .map(|s| s.id)
                    .collect();
                for id in short {
                    let _ = app.clip(id);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            status,
            import,
            pick_files,
            toggle,
            preview,
            stop_all,
            update_sound,
            remove_sound,
            set_settings,
            outputs,
            microphones,
            unsigned_allowed,
            connect_microphone,
            disconnect_microphones,
        ])
        .run(tauri::generate_context!())
        .expect("Soundra başlatılamadı");
}
