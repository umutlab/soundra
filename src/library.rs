//! The sound list and settings, stored as one JSON file.

use crate::{
    audio::{MAX_DB, MIN_DB, decode, engine::DeviceRef},
    i18n::Lang,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default)]
    pub hotkey: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Lang,
    pub volume_db: f32,
    pub virtual_mic_volume_db: f32,
    pub microphone_db: f32,
    pub limiter: bool,
    pub overlap: bool,
    pub stop_hotkey: Option<String>,
    pub speakers: Option<DeviceRef>,
    pub virtual_mic: Option<DeviceRef>,
    pub microphone: Option<DeviceRef>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Lang::system(),
            volume_db: 0.0,
            virtual_mic_volume_db: 0.0,
            microphone_db: 0.0,
            limiter: true,
            overlap: false,
            stop_hotkey: None,
            speakers: None,
            virtual_mic: None,
            microphone: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub settings: Settings,
    pub sounds: Vec<Sound>,
}

impl Library {
    /// Loads the library. An unreadable file is moved aside, never overwritten,
    /// and its new location is returned.
    pub fn load(path: &Path) -> (Self, Option<PathBuf>) {
        let parsed = match fs::read(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => Err(e.to_string()),
            Ok(bytes) => serde_json::from_slice::<Self>(&bytes).map_err(|e| e.to_string()),
        };
        match parsed {
            Ok(mut library) => {
                library.sanitize();
                (library, None)
            }
            Err(_) => {
                let mut backup = path.with_extension("json.bak");
                let mut n = 1;
                while backup.exists() {
                    n += 1;
                    backup = path.with_extension(format!("json.bak{n}"));
                }
                let _ = fs::rename(path, &backup);
                (Self::default(), Some(backup))
            }
        }
    }

    /// Repairs values a hand-edited file may contain.
    fn sanitize(&mut self) {
        let fix = |db: &mut f32| *db = if db.is_finite() { db.clamp(MIN_DB, MAX_DB) } else { 0.0 };
        fix(&mut self.settings.volume_db);
        fix(&mut self.settings.virtual_mic_volume_db);
        fix(&mut self.settings.microphone_db);
        let mut seen = std::collections::HashSet::new();
        let mut next = self.next_id();
        for sound in &mut self.sounds {
            fix(&mut sound.gain_db);
            if !seen.insert(sound.id) {
                sound.id = next;
                next = next.wrapping_add(1);
                seen.insert(sound.id);
            }
        }
    }

    /// Writes to a temporary file first, so a crash or a full disk cannot
    /// destroy the existing list.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension("json.tmp");
        let mut file = fs::File::create(&temp)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, path)
    }

    fn next_id(&self) -> u64 {
        self.sounds.iter().map(|s| s.id).max().map_or(1, |m| m.wrapping_add(1))
    }

    /// Adds files that are not in the list yet; returns the ids of the new entries.
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Vec<u64> {
        let mut known: std::collections::HashSet<PathBuf> = self.sounds.iter().map(|s| s.path.clone()).collect();
        let mut next = self.next_id();
        let mut added = Vec::new();
        for path in paths {
            if !known.insert(path.clone()) {
                continue;
            }
            let name = path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
            self.sounds.push(Sound { id: next, path, name, gain_db: 0.0, hotkey: None, duration: None });
            added.push(next);
            next += 1;
        }
        added
    }

    pub fn get(&self, id: u64) -> Option<&Sound> {
        self.sounds.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Sound> {
        self.sounds.iter_mut().find(|s| s.id == id)
    }

    /// Takes a key combination away from whatever is using it.
    pub fn release_hotkey(&mut self, hotkey: &str) {
        let free = |slot: &mut Option<String>| {
            if slot.as_deref() == Some(hotkey) {
                *slot = None;
            }
        };
        free(&mut self.settings.stop_hotkey);
        self.sounds.iter_mut().for_each(|s| free(&mut s.hotkey));
    }
}

/// Expands folders into the audio files below them, sorted by path.
pub fn collect_audio_files(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in roots {
        if !root.is_dir() {
            if decode::is_audio_file(&root) {
                found.push(root);
            }
            continue;
        }
        let mut files = Vec::new();
        let mut pending = vec![root];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                // `file_type` does not follow links, so link cycles are harmless.
                match entry.file_type() {
                    Ok(t) if t.is_dir() => pending.push(entry.path()),
                    Ok(_) if decode::is_audio_file(&entry.path()) && entry.path().is_file() => files.push(entry.path()),
                    _ => {}
                }
            }
        }
        files.sort();
        found.extend(files);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("soundra-lib-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn survives_a_round_trip() {
        let file = temp("round").join("nested/library.json");
        let mut lib = Library::default();
        lib.add(["/a/çığ.mp3".into(), "/a/b.wav".into()]);
        lib.sounds[0].gain_db = 12.5;
        lib.sounds[0].hotkey = Some("Ctrl+F1".into());
        lib.settings.virtual_mic = Some(DeviceRef { id: "x:y".into(), name: "Cable".into() });
        lib.save(&file).unwrap();
        lib.save(&file).unwrap();
        assert_eq!(Library::load(&file), (lib, None));
    }

    #[test]
    fn damaged_file_is_kept_as_backup() {
        let dir = temp("damaged");
        let file = dir.join("library.json");
        for expected in ["library.json.bak", "library.json.bak2"] {
            fs::write(&file, "{ nope").unwrap();
            let (lib, backup) = Library::load(&file);
            assert!(lib.sounds.is_empty());
            assert_eq!(backup, Some(dir.join(expected)));
            assert_eq!(fs::read_to_string(dir.join(expected)).unwrap(), "{ nope");
        }
    }

    #[test]
    fn repairs_bad_values_and_accepts_missing_ones() {
        let file = temp("repair").join("library.json");
        let json =
            r#"{"sounds":[{"id":1,"path":"a.mp3","name":"a","gain_db":999},{"id":1,"path":"b.mp3","name":"b"}]}"#;
        fs::write(&file, json).unwrap();
        let (lib, backup) = Library::load(&file);
        assert!(backup.is_none());
        assert_eq!(lib.sounds[0].gain_db, MAX_DB);
        assert_ne!(lib.sounds[0].id, lib.sounds[1].id);
        assert!(lib.settings.limiter);
    }

    #[test]
    fn adding_skips_duplicates() {
        let mut lib = Library::default();
        assert_eq!(lib.add(["a.mp3".into(), "a.mp3".into(), "b.mp3".into()]), [1, 2]);
        assert!(lib.add(["b.mp3".into()]).is_empty());
        assert_eq!(lib.get(2).unwrap().name, "b");
    }

    #[test]
    fn a_hotkey_has_one_owner() {
        let mut lib = Library::default();
        lib.add(["a.mp3".into()]);
        lib.sounds[0].hotkey = Some("F5".into());
        lib.settings.stop_hotkey = Some("F6".into());
        lib.release_hotkey("F5");
        assert_eq!(lib.sounds[0].hotkey, None);
        assert!(lib.settings.stop_hotkey.is_some());
    }

    #[test]
    fn finds_files_in_folders() {
        let dir = temp("scan");
        fs::create_dir_all(dir.join("x/y")).unwrap();
        for f in ["b.mp3", "a.WAV", "notes.txt", "x/y/c.ogg"] {
            fs::write(dir.join(f), "").unwrap();
        }
        let found = collect_audio_files(vec![dir.clone(), dir.join("notes.txt")]);
        assert_eq!(found, [dir.join("a.WAV"), dir.join("b.mp3"), dir.join("x/y/c.ogg")]);
    }
}
