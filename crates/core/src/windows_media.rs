//! Decodes whatever Windows itself can play: WMA, AMR, HE-AAC, the sound of videos.
//!
//! Media Foundation is loaded on demand, because Windows "N" editions lack it and
//! a normal link would stop the whole program from starting there.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{s, w, Interface, Result, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use crate::decode::{Clip, Collector, DecodeError};

type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type CreateMediaType = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateReader = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT;

const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

pub fn decode(path: &Path) -> std::result::Result<Clip, DecodeError> {
    // On its own thread, so its COM setup cannot clash with the caller's.
    std::thread::scope(|scope| scope.spawn(|| on_own_thread(path)).join())
        .unwrap_or(Err(DecodeError::Unsupported))
}

fn on_own_thread(path: &Path) -> std::result::Result<Clip, DecodeError> {
    // SAFETY: paired with CoUninitialize below, after every COM object is gone.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|_| DecodeError::Unsupported)?;
    let mut collector = Collector::default();
    // An error midway means a damaged file; keep what came before it.
    let _ = read(path, &mut collector);
    // SAFETY: see above.
    unsafe { CoUninitialize() };
    collector.finish()
}

fn load(library: PCWSTR) -> Result<HMODULE> {
    // SAFETY: a constant name, looked up in System32 only. It stays loaded.
    unsafe { LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

fn function(library: HMODULE, name: PCSTR) -> Result<unsafe extern "system" fn() -> isize> {
    // SAFETY: a live module and a constant name.
    unsafe { GetProcAddress(library, name) }.ok_or_else(windows::core::Error::from_thread)
}

fn read(path: &Path, collector: &mut Collector) -> Result<()> {
    let platform = load(w!("mfplat.dll"))?;
    let readers = load(w!("mfreadwrite.dll"))?;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the signatures match the Windows SDK, and every pointer passed to
    // these functions outlives the call.
    unsafe {
        let startup: Startup = std::mem::transmute(function(platform, s!("MFStartup"))?);
        let create_type: CreateMediaType =
            std::mem::transmute(function(platform, s!("MFCreateMediaType"))?);
        let create_reader: CreateReader =
            std::mem::transmute(function(readers, s!("MFCreateSourceReaderFromURL"))?);
        // Never shut down: repeated calls are only counted.
        startup(MF_VERSION, MFSTARTUP_LITE).ok()?;

        let mut raw = std::ptr::null_mut();
        create_reader(PCWSTR(path.as_ptr()), std::ptr::null_mut(), &mut raw).ok()?;
        if raw.is_null() {
            return Err(E_FAIL.into());
        }
        let reader = IMFSourceReader::from_raw(raw);
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(AUDIO, true)?;

        // Some decoders only offer 16-bit samples.
        let request = |subtype: &GUID| -> Result<()> {
            let mut raw = std::ptr::null_mut();
            create_type(&mut raw).ok()?;
            if raw.is_null() {
                return Err(E_FAIL.into());
            }
            let wanted = IMFMediaType::from_raw(raw);
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            reader.SetCurrentMediaType(AUDIO, None, &wanted)
        };
        request(&MFAudioFormat_Float).or_else(|_| request(&MFAudioFormat_PCM))?;

        let mut format = Format::of(&reader)?;
        let mut block = Vec::new();
        loop {
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(AUDIO, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                format = Format::of(&reader)?;
            }
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut length))?;
                block.clear();
                if !data.is_null() {
                    let bytes = std::slice::from_raw_parts(data, length as usize);
                    format.samples(bytes, &mut block);
                }
                buffer.Unlock()?;
                if !collector.push(&block, format.channels, format.rate) {
                    return Ok(());
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(());
            }
        }
    }
}

struct Format {
    channels: usize,
    rate: u32,
    float: bool,
}

impl Format {
    fn of(reader: &IMFSourceReader) -> Result<Self> {
        // SAFETY: plain COM calls on live objects.
        unsafe {
            let current = reader.GetCurrentMediaType(AUDIO)?;
            let float = current.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_Float;
            let bits = current.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)?;
            if bits != if float { 32 } else { 16 } {
                return Err(E_FAIL.into());
            }
            Ok(Self {
                channels: current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize,
                rate: current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
                float,
            })
        }
    }

    fn samples(&self, bytes: &[u8], out: &mut Vec<f32>) {
        if self.float {
            out.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
        } else {
            let whole = bytes.as_chunks::<2>().0.iter();
            out.extend(whole.map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0));
        }
    }
}
