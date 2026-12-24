//! Installs and removes the microphone effect.
//!
//! The window runs without admin rights. For changes it starts a second,
//! elevated copy of the program with one of the arguments below. Every registry
//! value that is changed is saved first and put back on removal.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::{env, fs, io};

use serde::{Deserialize, Serialize};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
use winreg::{RegKey, HKLM};

static EFFECT_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/effect.dll"));

/// Keep in sync with `CLSID` in the effect crate.
const EFFECT_CLSID: &str = "{7C1F0B52-93D4-4E0A-A6A7-5E9D2B8F4C31}";
const CAPTURE: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";
const AUDIO: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio";
const CLASSES: &str = r"SOFTWARE\Classes\CLSID";
const APO_LIST: &str = r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects";

const INSTALL: &str = "--install-effect";
const UNINSTALL: &str = "--uninstall-effect";
const ALLOW_UNSIGNED: &str = "--allow-unsigned";
const UNPROTECTED: &str = "DisableProtectedAudioDG";

// Property names, from PKEY_FX_* and PKEY_SFX_ProcessingModes_* in the Windows SDK.
macro_rules! fx {
    ($pid:literal) => {
        concat!("{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},", $pid)
    };
}
const LEGACY_STREAM: &str = fx!("1");
const LEGACY_MODE: &str = fx!("2");
const STREAM: &str = fx!("5");
const MODE: &str = fx!("6");
const ENDPOINT: &str = fx!("7");
const STREAM_LIST: &str = fx!("13");
const MODE_LIST: &str = fx!("14");
const ENDPOINT_LIST: &str = fx!("15");
const STREAM_MODES: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5";
const EFFECTS_OFF: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";
const MODE_DEFAULT: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
const MODE_COMMUNICATIONS: &str = "{98951333-B9CD-48B1-A0A3-FF40682D73F7}";

const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Value {
    kind: u32,
    bytes: Vec<u8>,
}

impl Value {
    fn utf16(kind: u32, text: &str) -> Self {
        let bytes = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        Self { kind, bytes }
    }

    fn string(text: &str) -> Self {
        Self::utf16(REG_SZ, &format!("{text}\0"))
    }

    fn list<S: AsRef<str>>(items: &[S]) -> Self {
        let mut text: String = items.iter().map(|i| format!("{}\0", i.as_ref())).collect();
        text.push('\0');
        Self::utf16(REG_MULTI_SZ, &text)
    }

    fn number(value: u32) -> Self {
        Self {
            kind: REG_DWORD,
            bytes: value.to_le_bytes().to_vec(),
        }
    }

    fn items(&self) -> Vec<String> {
        if self.kind != REG_SZ && self.kind != REG_MULTI_SZ {
            return Vec::new();
        }
        let units: Vec<u16> = self
            .bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect();
        String::from_utf16_lossy(&units)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn mentions(&self, clsid: &str) -> bool {
        self.items().iter().any(|i| i.eq_ignore_ascii_case(clsid))
    }
}

/// Whether Windows will run our effect: a list, when present, overrides the single value.
fn is_joined(get: impl Fn(&str) -> Option<Value>) -> bool {
    match get(STREAM_LIST) {
        Some(list) if !list.items().is_empty() => list.mentions(EFFECT_CLSID),
        _ => get(STREAM).is_some_and(|v| v.mentions(EFFECT_CLSID)),
    }
}

/// Decides what to write so the effect joins the ones already on the microphone.
fn plan(get: impl Fn(&str) -> Option<Value>) -> Vec<(&'static str, Value)> {
    let empty = "{00000000-0000-0000-0000-000000000000}";
    let ids = |name: &str| -> Vec<String> {
        let items = get(name).map(|v| v.items()).unwrap_or_default();
        items.into_iter().filter(|i| i != empty).collect()
    };
    let mut changes = Vec::new();
    if get(EFFECTS_OFF).is_some_and(|v| v.kind == REG_DWORD && v.bytes != [0; 4]) {
        changes.push((EFFECTS_OFF, Value::number(0)));
    }
    let any = |names: &[&str]| names.iter().any(|n| !ids(n).is_empty());
    let has_list = any(&[STREAM_LIST, MODE_LIST, ENDPOINT_LIST]);
    let has_modern = has_list || any(&[STREAM, MODE, ENDPOINT]);
    let has_legacy = !has_modern && any(&[LEGACY_STREAM, LEGACY_MODE]);

    if !is_joined(&get) {
        if !has_list && !has_legacy && ids(STREAM).is_empty() {
            changes.push((STREAM, Value::string(EFFECT_CLSID)));
        } else {
            // Lists take precedence over single values, so carry existing effects over.
            let mut stream = ids(STREAM_LIST);
            if stream.is_empty() {
                stream = ids(if has_legacy { LEGACY_STREAM } else { STREAM });
                stream.retain(|i| !i.eq_ignore_ascii_case(EFFECT_CLSID));
            }
            stream.push(EFFECT_CLSID.into());
            changes.push((STREAM_LIST, Value::list(&stream)));
            if !has_list {
                let mode = ids(if has_legacy { LEGACY_MODE } else { MODE });
                for (name, items) in [(MODE_LIST, mode), (ENDPOINT_LIST, ids(ENDPOINT))] {
                    if !items.is_empty() {
                        changes.push((name, Value::list(&items)));
                    }
                }
            }
        }
    }

    // An effect only runs in the processing modes listed here.
    let mut modes = ids(STREAM_MODES);
    let before = modes.len();
    for mode in [MODE_DEFAULT, MODE_COMMUNICATIONS] {
        if !modes.iter().any(|m| m.eq_ignore_ascii_case(mode)) {
            modes.push(mode.into());
        }
    }
    if modes.len() != before {
        changes.push((STREAM_MODES, Value::list(&modes)));
    }
    changes
}

/// Accepts exactly `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`; it becomes part of a registry path.
fn is_guid(id: &str) -> bool {
    id.len() == 38
        && id.bytes().enumerate().all(|(i, b)| match i {
            0 => b == b'{',
            37 => b == b'}',
            9 | 14 | 19 | 24 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Accepts the SID of one person's account, never a group such as Everyone.
fn is_user_sid(sid: &str) -> bool {
    let rest = sid
        .strip_prefix("S-1-5-21-")
        .or_else(|| sid.strip_prefix("S-1-12-1-"));
    rest.is_some_and(|r| r.len() < 60 && r.split('-').all(|n| n.parse::<u32>().is_ok()))
}

fn read(key: &RegKey, name: &str) -> Option<Value> {
    let raw = key.get_raw_value(name).ok()?;
    Some(Value {
        kind: raw.vtype as u32,
        bytes: raw.bytes.to_vec(),
    })
}

pub fn is_installed(microphone: &str) -> bool {
    is_guid(microphone)
        && HKLM
            .open_subkey(format!(r"{CAPTURE}\{microphone}\FxProperties"))
            .is_ok_and(|key| is_joined(|name| read(&key, name)))
}

/// Whether Windows currently loads unsigned effects, whoever switched that on.
pub fn unsigned_allowed() -> bool {
    HKLM.open_subkey(AUDIO)
        .is_ok_and(|key| read(&key, UNPROTECTED) == Some(Value::number(1)))
}

// ---- Unprivileged side -------------------------------------------------

pub fn request_install(microphone: &str, allow_unsigned: bool) -> Result<(), String> {
    if !is_guid(microphone) {
        return Err("Mikrofon tanınmadı. Listeyi yenileyip tekrar seç.".into());
    }
    let extra = if allow_unsigned { ALLOW_UNSIGNED } else { "" };
    // Taken here because the elevated copy may run as a different administrator.
    let user = current_user().map_err(|e| e.message())?;
    run_elevated(&format!("{INSTALL} {microphone} {user} {extra}"))
}

fn current_user() -> windows::core::Result<String> {
    use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the buffer is aligned for TOKEN_USER and its real size is passed;
    // the SID points into it. The token and the string are each released once.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut buffer = [0u64; 32];
        let mut length = 0;
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut length,
        );
        let _ = CloseHandle(token);
        result?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = windows::core::PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = String::from_utf16_lossy(text.as_wide());
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid)
    }
}

pub fn request_uninstall() -> Result<(), String> {
    run_elevated(UNINSTALL)
}

fn run_elevated(arguments: &str) -> Result<(), String> {
    let program = HSTRING::from(env::current_exe().map_err(|e| e.to_string())?.as_os_str());
    let arguments = HSTRING::from(arguments);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: windows::core::PCWSTR(program.as_ptr()),
        lpParameters: windows::core::PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, and the process handle returned with
    // SEE_MASK_NOCLOSEPROCESS is closed once.
    let code = unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() {
                "Yönetici izni verilmedi, hiçbir şey değişmedi.".into()
            } else {
                e.message()
            });
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1;
        let result = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        result.map_err(|e| e.message())?;
        code
    };
    match Failure::from_code(code) {
        None => Ok(()),
        Some(failure) => Err(failure.message().into()),
    }
}

// ---- Elevated side -----------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Failure {
    Unknown = 1,
    Files = 10,
    Registry = 11,
    AudioService = 12,
    MissingDll = 13,
    Refused = 14,
}

impl Failure {
    fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => None,
            10 => Some(Self::Files),
            11 => Some(Self::Registry),
            12 => Some(Self::AudioService),
            13 => Some(Self::MissingDll),
            14 => Some(Self::Refused),
            _ => Some(Self::Unknown),
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Unknown => "Kurulum tamamlanamadı.",
            Self::Files => "Efekt dosyası yazılamadı. Bilgisayarı yeniden başlatıp tekrar dene.",
            Self::Registry => "Mikrofon ayarları değiştirilemedi. Yapılan değişiklikler geri alındı.",
            Self::AudioService => {
                "Ayarlar kaydedildi ama ses hizmeti yeniden başlatılamadı. Bilgisayarı yeniden başlat."
            }
            Self::Refused => {
                "Windows bu mikrofonun ayarlarını değiştirmeye izin vermiyor. Başka bir mikrofon seç."
            }
            Self::MissingDll => "Bu sürüm efekt dosyasını içermiyor. Release sürümünü kullan.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Change {
    key: String,
    name: String,
    before: Option<Value>,
    after: Value,
}

/// Runs an elevated job if the program was started for one, returning its exit code.
pub fn run_from_arguments() -> Option<i32> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let job = arguments.first().map(String::as_str)?;
    if job == INSTALL || job == UNINSTALL {
        use windows::Win32::System::LibraryLoader::{
            SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };
        // SAFETY: no pointers involved. Covers DLLs loaded later, while elevated.
        if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
            return Some(Failure::Unknown as i32);
        }
    }
    let result = match job {
        INSTALL => match (arguments.get(1), arguments.get(2)) {
            (Some(id), Some(user)) if is_guid(id) && is_user_sid(user) => {
                install(id, user, arguments.iter().any(|a| a == ALLOW_UNSIGNED))
            }
            _ => Err(Failure::Unknown),
        },
        UNINSTALL => uninstall(),
        _ => return None,
    };
    Some(result.err().map_or(0, |f| f as i32))
}

/// Only administrators can write here, which matters: Windows loads the DLL
/// into a system service.
fn folder() -> Result<PathBuf, Failure> {
    // Read from the registry, not from the caller's environment.
    let base: String = HKLM
        .open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion")
        .and_then(|k| k.get_value("ProgramFilesDir"))
        .map_err(|_| Failure::Files)?;
    Ok(PathBuf::from(base).join("Soundra"))
}

fn write(key: &str, name: &str, value: &Value) -> io::Result<()> {
    use windows::Win32::System::Registry::{RegSetValueExW, REG_VALUE_TYPE};
    let key =
        RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(key, KEY_READ | KEY_SET_VALUE)?;
    // SAFETY: `key` is open for writing and both buffers outlive the call.
    let result = unsafe {
        RegSetValueExW(
            windows::Win32::System::Registry::HKEY(key.raw_handle() as _),
            &HSTRING::from(name),
            None,
            REG_VALUE_TYPE(value.kind),
            Some(&value.bytes),
        )
    };
    result.ok().map_err(io::Error::from)
}

fn restore(change: &Change) -> io::Result<()> {
    let key = HKLM.open_subkey_with_flags(&change.key, KEY_READ | KEY_SET_VALUE)?;
    // Leave values alone that something else, such as a driver update, has changed since.
    if read(&key, &change.name).as_ref() != Some(&change.after) {
        return Ok(());
    }
    match &change.before {
        Some(value) => write(&change.key, &change.name, value),
        None => key.delete_value(&change.name),
    }
}

fn save_backup(path: &PathBuf, changes: &[Change]) -> Result<(), Failure> {
    // Written beside the old file and swapped in, so a crash never leaves half a backup.
    let temporary = path.with_extension("tmp");
    let json = serde_json::to_vec_pretty(changes).map_err(|_| Failure::Files)?;
    fs::File::create(&temporary)
        .and_then(|mut file| {
            io::Write::write_all(&mut file, &json)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, path))
        .map_err(|_| Failure::Files)
}

fn load_backup(path: &PathBuf) -> Result<Vec<Change>, Failure> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| Failure::Files),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(Failure::Files),
    }
}

fn install(microphone: &str, user: &str, allow_unsigned: bool) -> Result<(), Failure> {
    if EFFECT_DLL.is_empty() {
        return Err(Failure::MissingDll);
    }
    let folder = folder()?;
    let dll = folder.join("soundra_apo.dll");
    let backup_path = folder.join("backup.json");
    fs::create_dir_all(&folder).map_err(|_| Failure::Files)?;
    let mut backup = load_backup(&backup_path)?;

    let fx_path = format!(r"{CAPTURE}\{microphone}\FxProperties");
    // Some microphones have no effects yet, and so no key for them.
    let fx = HKLM
        .open_subkey(format!(r"{CAPTURE}\{microphone}"))
        .and_then(|_| HKLM.create_subkey_with_flags(&fx_path, KEY_READ | KEY_SET_VALUE))
        .map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => Failure::Refused,
            _ => Failure::Registry,
        })?
        .0;
    let mut new: Vec<Change> = plan(|name| read(&fx, name))
        .into_iter()
        .map(|(name, after)| Change {
            key: fx_path.clone(),
            name: name.into(),
            before: read(&fx, name),
            after,
        })
        .collect();
    if allow_unsigned {
        let audio = HKLM.open_subkey(AUDIO).map_err(|_| Failure::Registry)?;
        let (before, after) = (read(&audio, UNPROTECTED), Value::number(1));
        if before.as_ref() != Some(&after) {
            new.push(Change {
                key: AUDIO.into(),
                name: UNPROTECTED.into(),
                before,
                after,
            });
        }
    }

    if !allow_unsigned {
        // Switches the protection back on if an earlier connection switched it off.
        for change in backup.iter().rev().filter(|c| c.name == UNPROTECTED) {
            restore(change).map_err(|_| Failure::Registry)?;
        }
        backup.retain(|c| c.name != UNPROTECTED);
    }

    // Saved before anything changes, so an interrupted install can still be undone.
    backup.extend(new.iter().cloned());
    save_backup(&backup_path, &backup)?;

    // Audio is stopped so that an older DLL is not in use while it is replaced.
    stop_audio();
    let result = place(&dll)
        .map_err(|_| Failure::Files)
        .and_then(|()| register(&dll.to_string_lossy(), user).map_err(|_| Failure::Registry))
        .and_then(|()| {
            new.iter()
                .try_for_each(|c| write(&c.key, &c.name, &c.after))
                .map_err(|_| Failure::Registry)
        });
    if result.is_err() {
        let undone = new.iter().rev().filter(|c| restore(c).is_ok()).count();
        // Forget these, or a later removal could undo another program's change.
        if undone == new.len() {
            backup.truncate(backup.len() - new.len());
            let _ = save_backup(&backup_path, &backup);
        }
    }
    let started = start_audio();
    result.and(started)
}

/// Writes the DLL unless it is already there. The audio engine can hold the old
/// file for a moment after its service stops, so this tries for two seconds.
fn place(dll: &PathBuf) -> io::Result<()> {
    if fs::read(dll).is_ok_and(|old| old == EFFECT_DLL) {
        return Ok(());
    }
    let mut result = fs::write(dll, EFFECT_DLL);
    for _ in 0..10 {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        result = fs::write(dll, EFFECT_DLL);
    }
    result
}

/// Takes our effect out of every microphone that still names it, for example
/// because a driver update rewrote the value after we did.
fn detach_everywhere() -> io::Result<()> {
    let capture = HKLM.open_subkey(CAPTURE)?;
    for microphone in capture.enum_keys() {
        let path = format!(r"{CAPTURE}\{}\FxProperties", microphone?);
        let Ok(key) = HKLM.open_subkey(&path) else {
            continue;
        };
        for name in [STREAM, STREAM_LIST] {
            let Some(value) = read(&key, name).filter(|v| v.mentions(EFFECT_CLSID)) else {
                continue;
            };
            let mut rest = value.items();
            rest.retain(|i| !i.eq_ignore_ascii_case(EFFECT_CLSID));
            if rest.is_empty() {
                HKLM.open_subkey_with_flags(&path, KEY_SET_VALUE)?
                    .delete_value(name)?;
            } else {
                write(&path, name, &Value::list(&rest))?;
            }
        }
    }
    Ok(())
}

fn register(dll: &str, user: &str) -> io::Result<()> {
    let (class, _) = HKLM.create_subkey(format!(r"{CLASSES}\{EFFECT_CLSID}"))?;
    class.set_value("", &"Soundra")?;
    // The effect lets only this account send sound to the microphone.
    class.set_value("User", &user)?;
    let (server, _) = class.create_subkey("InprocServer32")?;
    server.set_value("", &dll)?;
    server.set_value("ThreadingModel", &"Both")?;

    let (apo, _) = HKLM.create_subkey(format!(r"{APO_LIST}\{EFFECT_CLSID}"))?;
    apo.set_value("FriendlyName", &"Soundra")?;
    apo.set_value("Copyright", &"Soundra")?;
    apo.set_value("APOInterface0", &"{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}")?;
    for (name, value) in [
        ("MajorVersion", 1u32),
        ("MinorVersion", 0),
        ("Flags", 15),
        ("MinInputConnections", 1),
        ("MaxInputConnections", 1),
        ("MinOutputConnections", 1),
        ("MaxOutputConnections", 1),
        ("MaxInstances", u32::MAX),
        ("NumAPOInterfaces", 1),
    ] {
        apo.set_value(name, &value)?;
    }
    Ok(())
}

fn uninstall() -> Result<(), Failure> {
    let folder = folder()?;
    let backup = load_backup(&folder.join("backup.json"))?;
    stop_audio();
    let mut failed = false;
    for change in backup.iter().rev() {
        // A microphone that no longer exists has nothing to restore.
        failed |= restore(change).is_err_and(|e| e.kind() != io::ErrorKind::NotFound);
    }
    // A microphone must never be left naming a file that is about to disappear.
    failed |= detach_everywhere().is_err();
    if !failed {
        let _ = HKLM.delete_subkey_all(format!(r"{CLASSES}\{EFFECT_CLSID}"));
        let _ = HKLM.delete_subkey_all(format!(r"{APO_LIST}\{EFFECT_CLSID}"));
        for file in ["soundra_apo.dll", "backup.json"] {
            let _ = fs::remove_file(folder.join(file));
        }
        let _ = fs::remove_dir(&folder);
    }
    let started = start_audio();
    if failed {
        return Err(Failure::Registry);
    }
    started
}

fn net(arguments: &[&str]) -> bool {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(windows) = HKLM
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .and_then(|k| k.get_value::<String, _>("SystemRoot"))
    else {
        return false;
    };
    Command::new(PathBuf::from(windows).join(r"System32\net.exe"))
        .args(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn stop_audio() {
    // Also stops the Windows Audio service, which depends on this one.
    net(&["stop", "AudioEndpointBuilder", "/y"]);
}

fn start_audio() -> Result<(), Failure> {
    // Also starts AudioEndpointBuilder.
    if net(&["start", "Audiosrv"]) {
        Ok(())
    } else {
        Err(Failure::AudioService)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn planned(current: &[(&str, Value)]) -> HashMap<&'static str, Vec<String>> {
        let current: HashMap<_, _> = current.iter().cloned().collect();
        plan(|name| current.get(name).cloned())
            .into_iter()
            .map(|(name, value)| (name, value.items()))
            .collect()
    }

    #[test]
    fn free_slot_leaves_vendor_effects_alone() {
        // The layout found on a Realtek microphone.
        let plan = planned(&[
            (MODE, Value::string("{A}")),
            (ENDPOINT, Value::string("{B}")),
            (STREAM_MODES, Value::string(MODE_DEFAULT)),
        ]);
        assert_eq!(plan[STREAM], [EFFECT_CLSID]);
        assert_eq!(plan[STREAM_MODES], [MODE_DEFAULT, MODE_COMMUNICATIONS]);
        assert_eq!(plan.len(), 2);
    }

    #[test]
    fn occupied_slot_keeps_every_vendor_effect() {
        let plan = planned(&[
            (STREAM, Value::string("{S}")),
            (MODE, Value::string("{M}")),
            (ENDPOINT, Value::string("{E}")),
            (STREAM_MODES, Value::list(&[MODE_DEFAULT])),
        ]);
        assert_eq!(plan[STREAM_LIST], ["{S}", EFFECT_CLSID]);
        assert_eq!(
            (&plan[MODE_LIST][..], &plan[ENDPOINT_LIST][..]),
            (&["{M}".into()][..], &["{E}".into()][..])
        );
        assert!(!plan.contains_key(STREAM));
    }

    #[test]
    fn existing_lists_are_extended_and_reinstall_changes_nothing() {
        let plan = planned(&[
            (STREAM_LIST, Value::list(&["{S}"])),
            (STREAM_MODES, Value::list(&["{X}"])),
        ]);
        assert_eq!(plan[STREAM_LIST], ["{S}", EFFECT_CLSID]);
        assert_eq!(
            plan[STREAM_MODES],
            ["{X}", MODE_DEFAULT, MODE_COMMUNICATIONS]
        );
        let ours = Value::string(&EFFECT_CLSID.to_lowercase());
        let modes = Value::list(&[MODE_DEFAULT, MODE_COMMUNICATIONS]);
        let installed = [(STREAM, ours), (STREAM_MODES, modes)];
        assert!(planned(&installed).is_empty());

        // A driver update that adds a list switches our single value off.
        let updated = [&installed[..], &[(STREAM_LIST, Value::list(&["{S}"]))]].concat();
        assert_eq!(planned(&updated)[STREAM_LIST], ["{S}", EFFECT_CLSID]);
    }

    #[test]
    fn legacy_effects_are_carried_over_and_effects_are_switched_on() {
        let plan = planned(&[
            (LEGACY_STREAM, Value::string("{L}")),
            (LEGACY_MODE, Value::string("{G}")),
            (EFFECTS_OFF, Value::number(1)),
        ]);
        assert_eq!(plan[STREAM_LIST], ["{L}", EFFECT_CLSID]);
        assert_eq!(plan[MODE_LIST], ["{G}"]);
        assert!(plan.contains_key(EFFECTS_OFF));
    }

    #[test]
    fn only_a_single_persons_account_may_send_sound() {
        assert!(is_user_sid(&current_user().unwrap()));
        assert!(is_user_sid("S-1-12-1-1-2-3-4"));
        for bad in [
            "",
            "S-1-1-0",
            "S-1-5-32-545",
            "S-1-5-21-",
            "S-1-5-21-1)(A;;GA;;;WD",
        ] {
            assert!(!is_user_sid(bad), "{bad}");
        }
    }

    #[test]
    fn only_real_guids_reach_the_registry_path() {
        assert!(is_guid("{01234567-89ab-4cde-8f01-23456789ae67}"));
        for bad in [
            "",
            "{01234567-89ab-4cde-8f01-23456789ae6}",
            r"{01234567-89ab-4cde-8f01-23456789a\..}",
            "{01234567-89ab-4cde-8f01-23456789ae67} --allow-unsigned",
            "ş",
        ] {
            assert!(!is_guid(bad), "{bad}");
        }
    }
}
