//! Persistent sound library. Imported files are copied into the app's own
//! folder under generated names, so user-supplied names never become paths.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::decode::{decode, Clip, DecodeError, EXTENSIONS};

const MAX_NAME: usize = 80;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sound {
    pub id: u64,
    pub name: String,
    pub extension: String,
    pub seconds: f32,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default = "one")]
    pub volume: f32,
    #[serde(default)]
    pub hotkey: Option<String>,
    /// Loudness outline drawn on the pad, 0..=255 per slice.
    #[serde(default)]
    pub peaks: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// What other people hear.
    pub send_volume: f32,
    /// What the user hears.
    pub monitor_volume: f32,
    pub mic_volume: f32,
    /// Lower the microphone to `duck_level` while a sound plays.
    pub duck: bool,
    pub duck_level: f32,
    /// Playing a sound stops the previous one.
    pub one_at_a_time: bool,
    pub output_device: Option<String>,
    pub stop_hotkey: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            send_volume: 0.8,
            monitor_volume: 0.5,
            mic_volume: 1.0,
            duck: false,
            duck_level: 0.3,
            one_at_a_time: true,
            output_device: None,
            stop_hotkey: None,
        }
    }
}

impl Settings {
    pub fn clamped(mut self) -> Self {
        self.send_volume = level(self.send_volume);
        self.monitor_volume = level(self.monitor_volume);
        self.mic_volume = level(self.mic_volume);
        self.duck_level = level(self.duck_level).min(1.0);
        self
    }
}

/// Volumes go up to 200 %.
fn level(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 2.0)
    } else {
        1.0
    }
}

fn one() -> f32 {
    1.0
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    next_id: u64,
    sounds: Vec<Sound>,
    settings: Settings,
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("Kitaplık diske yazılamadı: {0}")]
    Io(#[from] std::io::Error),
    #[error("Ses bulunamadı.")]
    NotFound,
    #[error("Bu dosya türü desteklenmiyor.")]
    Extension,
}

type Result<T> = std::result::Result<T, LibraryError>;

pub struct Library {
    dir: PathBuf,
    data: Data,
}

impl Library {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir.join("sounds"))?;
        let index = dir.join("library.json");
        let mut data = match fs::read(&index) {
            Ok(bytes) => serde_json::from_slice::<Data>(&bytes).or_else(|_| {
                // Keep the unreadable file so nothing is silently lost.
                fs::rename(&index, dir.join("library.corrupt.json"))?;
                Ok::<_, std::io::Error>(Data::default())
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(e) => return Err(e.into()),
        };
        data.settings = data.settings.clamped();
        data.sounds
            .retain(|s| EXTENSIONS.contains(&s.extension.as_str()));
        data.sounds
            .iter_mut()
            .for_each(|s| s.volume = level(s.volume));
        let highest = data.sounds.iter().map(|s| s.id).max().unwrap_or(0);
        data.next_id = data.next_id.max(highest.saturating_add(1));
        Ok(Self {
            dir: dir.to_owned(),
            data,
        })
    }

    pub fn sounds(&self) -> &[Sound] {
        &self.data.sounds
    }

    pub fn settings(&self) -> &Settings {
        &self.data.settings
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<()> {
        self.data.settings = settings.clamped();
        self.save()
    }

    pub fn get(&self, id: u64) -> Result<&Sound> {
        self.data
            .sounds
            .iter()
            .find(|s| s.id == id)
            .ok_or(LibraryError::NotFound)
    }

    pub fn path(&self, sound: &Sound) -> PathBuf {
        self.dir
            .join("sounds")
            .join(format!("{}.{}", sound.id, sound.extension))
    }

    /// Adds an already decoded file, copying it into the library.
    pub fn add(&mut self, source: &Path, clip: &Clip) -> Result<Sound> {
        let extension = supported_extension(source).ok_or(LibraryError::Extension)?;
        let name = source.file_stem().unwrap_or_default().to_string_lossy();
        let sound = Sound {
            id: self.data.next_id,
            name: clean_name(&name).unwrap_or_else(|| "Adsız".into()),
            extension,
            seconds: clip.seconds(),
            category: String::new(),
            favorite: false,
            volume: 1.0,
            hotkey: None,
            peaks: clip.outline(),
        };
        let target = self.path(&sound);
        fs::copy(source, &target)?;
        self.data.next_id += 1;
        self.data.sounds.push(sound.clone());
        if let Err(e) = self.save() {
            self.data.sounds.pop();
            let _ = fs::remove_file(target);
            return Err(e);
        }
        Ok(sound)
    }

    /// Replaces the user-editable fields of a sound.
    pub fn update(&mut self, new: Sound) -> Result<Sound> {
        let sound = self
            .data
            .sounds
            .iter_mut()
            .find(|s| s.id == new.id)
            .ok_or(LibraryError::NotFound)?;
        if let Some(name) = clean_name(&new.name) {
            sound.name = name;
        }
        sound.category = clean_name(&new.category).unwrap_or_default();
        sound.favorite = new.favorite;
        sound.volume = level(new.volume);
        sound.hotkey = new.hotkey.filter(|h| !h.is_empty());
        let result = sound.clone();
        self.save()?;
        Ok(result)
    }

    pub fn remove(&mut self, id: u64) -> Result<()> {
        let path = self.path(self.get(id)?);
        self.data.sounds.retain(|s| s.id != id);
        self.save()?;
        match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Writes to a temporary file first, so a crash cannot truncate the library.
    fn save(&self) -> Result<()> {
        let temporary = self.dir.join("library.json.tmp");
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(&self.data).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        fs::rename(temporary, self.dir.join("library.json"))?;
        Ok(())
    }
}

pub fn supported_extension(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    EXTENSIONS
        .contains(&extension.as_str())
        .then_some(extension)
}

/// Decodes a file the user picked, checking its type first.
pub fn load_candidate(path: &Path) -> Result<Clip> {
    supported_extension(path).ok_or(LibraryError::Extension)?;
    Ok(decode(path)?)
}

fn clean_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::wav;

    fn import(library: &mut Library, dir: &Path, name: &str) -> Sound {
        let source = dir.join(name);
        fs::write(&source, wav(48_000, 1, &[1000; 4800])).unwrap();
        let clip = load_candidate(&source).unwrap();
        library.add(&source, &clip).unwrap()
    }

    #[test]
    fn survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let mut library = Library::open(&home).unwrap();
        let mut sound = import(&mut library, dir.path(), "Kahkaha şğü.WAV");
        assert_eq!(
            (sound.name.as_str(), sound.extension.as_str()),
            ("Kahkaha şğü", "wav")
        );
        sound.volume = 99.0;
        sound.favorite = true;
        library.update(sound).unwrap();
        fs::remove_file(dir.path().join("Kahkaha şğü.WAV")).unwrap();

        let library = Library::open(&home).unwrap();
        let sound = &library.sounds()[0];
        assert_eq!((sound.volume, sound.favorite), (2.0, true));
        assert!(
            decode(&library.path(sound)).is_ok(),
            "library keeps its own copy"
        );
    }

    #[test]
    fn ids_are_not_reused_and_files_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = Library::open(dir.path()).unwrap();
        let first = import(&mut library, dir.path(), "a.wav");
        let path = library.path(&first);
        library.remove(first.id).unwrap();
        assert!(!path.exists());
        assert!(library.remove(first.id).is_err());
        assert_ne!(import(&mut library, dir.path(), "a.wav").id, first.id);
    }

    #[test]
    fn corrupt_index_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("library.json"), "{ bozuk").unwrap();
        assert!(Library::open(dir.path()).unwrap().sounds().is_empty());
        assert!(dir.path().join("library.corrupt.json").exists());
    }

    #[test]
    fn tampered_index_cannot_point_outside_the_library() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("library.json"),
            r#"{"sounds":[{"id":1,"name":"x","extension":"/../../../secret","seconds":1}]}"#,
        )
        .unwrap();
        assert!(Library::open(dir.path()).unwrap().sounds().is_empty());
        assert!(load_candidate(Path::new("C:/Windows/win.ini")).is_err());
    }
}
