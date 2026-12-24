//! Microphone effect DLL. Windows loads it into `audiodg.exe` and passes the
//! microphone signal through [`Effect`], which adds whatever the app has queued.
//!
//! If anything goes wrong the microphone passes through unchanged.
#![allow(non_snake_case)]

mod object;

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::Mutex;

use object::Object;
use soundra_shared::{Reader, Shared};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, HANDLE,
    INVALID_HANDLE_VALUE, S_FALSE,
};
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Com::{CoTaskMemAlloc, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, PAGE_READWRITE,
};
use windows_core::{implement, w, Interface, Ref, Result, BOOL, GUID, HRESULT, HSTRING, PCWSTR};

/// Keep in sync with `EFFECT_CLSID` in the app's `setup.rs`.
const CLSID: GUID = GUID::from_u128(0x7c1f0b52_93d4_4e0a_a6a7_5e9d2b8f4c31);

#[cfg(not(test))]
const SECTION: PCWSTR = w!("Global\\SoundraMicLinkV1");
// Creating `Global\` sections needs a privilege only services and admins hold.
#[cfg(test)]
const SECTION: PCWSTR = w!("Local\\SoundraMicLinkTest");

/// Lets System, Local Service and the person who connected the microphone use the
/// section. Other accounts and sandboxed (low-integrity) processes may not.
fn section_acl() -> Result<HSTRING> {
    let user = user()?;
    Ok(format!("D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GRGW;;;{user})S:(ML;;NWNR;;;ME)").into())
}

#[cfg(test)]
fn user() -> Result<String> {
    Ok("IU".into())
}

/// The account that the installer stored; only administrators can change it.
#[cfg(not(test))]
fn user() -> Result<String> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let key = HSTRING::from(format!("SOFTWARE\\Classes\\CLSID\\{{{CLSID:?}}}"));
    let mut text = [0u16; 128];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: `size` is the buffer's real size in bytes.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            w!("User"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()?;
    }
    let length = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    Ok(String::from_utf16_lossy(&text[..length]))
}

/// Maps the section once per process and keeps it for the process's lifetime,
/// so the app's view stays valid while streams come and go.
fn link() -> Option<&'static Shared> {
    static LINK: Mutex<Option<&'static Shared>> = Mutex::new(None);
    let mut slot = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = map_section().ok();
    }
    *slot
}

fn map_section() -> Result<&'static Shared> {
    let size = size_of::<Shared>();
    let acl = section_acl()?;
    // SAFETY: plain Win32 calls with valid arguments. The view is never unmapped
    // and is at least `size` bytes, otherwise MapViewOfFile fails. `Shared` holds
    // only atomics, so concurrent access from another process is sound.
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&acl, 1, &mut descriptor, None)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: BOOL(0),
        };
        let section = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            Some(&attributes),
            PAGE_READWRITE,
            0,
            size as u32,
            SECTION,
        );
        windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            descriptor.0,
        )));
        let view = MapViewOfFile(section?, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size);
        view.Value
            .cast::<Shared>()
            .as_ref()
            .ok_or_else(windows_core::Error::from_thread)
    }
}

struct Stream {
    shared: Option<&'static Shared>,
    reader: Option<Reader>,
    channels: usize,
    max_frames: usize,
}

struct Effect {
    stream: UnsafeCell<Option<Stream>>,
}

// SAFETY: the audio engine never overlaps LockForProcess, APOProcess and
// UnlockForProcess on one instance, and those are the only users of `stream`.
unsafe impl Send for Effect {}
// SAFETY: as above.
unsafe impl Sync for Effect {}

fn describe(format: &IAudioMediaType) -> Result<UNCOMPRESSEDAUDIOFORMAT> {
    let mut out = UNCOMPRESSEDAUDIOFORMAT::default();
    // SAFETY: `out` is a valid destination.
    unsafe { format.GetUncompressedAudioFormat(&mut out)? };
    Ok(out)
}

fn is_supported(f: &UNCOMPRESSEDAUDIOFORMAT) -> bool {
    f.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        && f.dwBytesPerSampleContainer == 4
        && (1..=8).contains(&f.dwSamplesPerFrame)
        && (8_000.0..=384_000.0).contains(&f.fFramesPerSecond)
}

fn accept(format: Ref<IAudioMediaType>) -> Result<IAudioMediaType> {
    let format = format.ok()?;
    if is_supported(&describe(format)?) {
        Ok(format.clone())
    } else {
        Err(APOERR_FORMAT_NOT_SUPPORTED.into())
    }
}

impl IAudioProcessingObject_Impl for Object {
    fn Reset(&self) -> Result<()> {
        Ok(())
    }

    fn GetLatency(&self) -> Result<i64> {
        Ok(0)
    }

    fn GetRegistrationProperties(&self) -> Result<*mut APO_REG_PROPERTIES> {
        let mut props = APO_REG_PROPERTIES {
            clsid: CLSID,
            Flags: APO_FLAG(APO_FLAG_INPLACE.0 | APO_FLAG_DEFAULT.0),
            u32MajorVersion: 1,
            u32MinInputConnections: 1,
            u32MaxInputConnections: 1,
            u32MinOutputConnections: 1,
            u32MaxOutputConnections: 1,
            u32MaxInstances: u32::MAX,
            u32NumAPOInterfaces: 1,
            iidAPOInterfaceList: [IAudioProcessingObject::IID],
            ..Default::default()
        };
        for (dst, src) in props
            .szFriendlyName
            .iter_mut()
            .zip("Soundra".encode_utf16())
        {
            *dst = src;
        }
        // SAFETY: the allocation is checked and large enough; the caller frees it.
        unsafe {
            let out = CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()).cast::<APO_REG_PROPERTIES>();
            if out.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            out.write(props);
            Ok(out)
        }
    }

    fn Initialize(&self, _size: u32, _data: *const u8) -> Result<()> {
        Ok(())
    }

    fn IsInputFormatSupported(
        &self,
        _opposite: Ref<IAudioMediaType>,
        requested: Ref<IAudioMediaType>,
    ) -> Result<IAudioMediaType> {
        accept(requested)
    }

    fn IsOutputFormatSupported(
        &self,
        _opposite: Ref<IAudioMediaType>,
        requested: Ref<IAudioMediaType>,
    ) -> Result<IAudioMediaType> {
        accept(requested)
    }

    fn GetInputChannelCount(&self) -> Result<u32> {
        // SAFETY: see the Sync impl.
        match unsafe { &*self.effect.stream.get() } {
            Some(s) => Ok(s.channels as u32),
            None => Err(APOERR_NOT_INITIALIZED.into()),
        }
    }
}

impl IAudioProcessingObjectConfiguration_Impl for Object {
    fn LockForProcess(
        &self,
        inputs: u32,
        input: *const *const APO_CONNECTION_DESCRIPTOR,
        outputs: u32,
        output: *const *const APO_CONNECTION_DESCRIPTOR,
    ) -> Result<()> {
        if inputs != 1 || outputs != 1 {
            return Err(APOERR_NUM_CONNECTIONS_INVALID.into());
        }
        // SAFETY: the engine passes arrays of the lengths checked above.
        let (input, output) = unsafe {
            (
                input.as_ref().and_then(|p| p.as_ref()).ok_or(E_POINTER)?,
                output.as_ref().and_then(|p| p.as_ref()).ok_or(E_POINTER)?,
            )
        };
        let from = describe(input.pFormat.as_ref().ok_or(E_POINTER)?)?;
        let to = describe(output.pFormat.as_ref().ok_or(E_POINTER)?)?;
        if !is_supported(&from)
            || !is_supported(&to)
            || from.dwSamplesPerFrame != to.dwSamplesPerFrame
            || from.fFramesPerSecond != to.fFramesPerSecond
        {
            return Err(APOERR_INVALID_CONNECTION_FORMAT.into());
        }
        let rate = from.fFramesPerSecond as u32;
        let shared = link();
        if let Some(shared) = shared {
            shared.init();
        }
        // SAFETY: see the Sync impl.
        unsafe {
            *self.effect.stream.get() = Some(Stream {
                reader: shared.map(|s| Reader::new(s, rate)),
                shared,
                channels: from.dwSamplesPerFrame as usize,
                max_frames: input.u32MaxFrameCount.min(output.u32MaxFrameCount) as usize,
            });
        }
        Ok(())
    }

    fn UnlockForProcess(&self) -> Result<()> {
        // SAFETY: see the Sync impl.
        unsafe { *self.effect.stream.get() = None };
        Ok(())
    }
}

impl IAudioProcessingObjectRT_Impl for Object {
    fn APOProcess(
        &self,
        inputs: u32,
        input: *const *const APO_CONNECTION_PROPERTY,
        outputs: u32,
        output: *mut *mut APO_CONNECTION_PROPERTY,
    ) {
        if inputs != 1 || outputs != 1 {
            return;
        }
        // SAFETY: the engine passes live connections whose buffers hold
        // `max_frames` frames of the format agreed in LockForProcess. Input and
        // output may be the same buffer, so the mutable slice is created only
        // after the copy. See the Sync impl for exclusive access to `stream`.
        unsafe {
            let (Some(input), Some(output)) = (
                input.as_ref().and_then(|p| p.as_ref()),
                output.as_ref().and_then(|p| p.as_mut()),
            ) else {
                return;
            };
            let Some(stream) = (*self.effect.stream.get()).as_mut() else {
                return;
            };
            let frames = (input.u32ValidFrameCount as usize).min(stream.max_frames);
            let samples = frames * stream.channels;
            let (src, dst) = (input.pBuffer as *const f32, output.pBuffer as *mut f32);
            output.u32ValidFrameCount = frames as u32;
            output.u32BufferFlags = input.u32BufferFlags;
            if input.u32BufferFlags == BUFFER_INVALID || dst.is_null() || src.is_null() {
                return;
            }
            let silent = input.u32BufferFlags == BUFFER_SILENT;
            if silent {
                // A silent buffer's contents are undefined.
                dst.write_bytes(0, samples);
            } else if !std::ptr::eq(src, dst) {
                std::ptr::copy(src, dst, samples);
            }
            if let (Some(shared), Some(reader)) = (stream.shared, stream.reader.as_mut()) {
                let buffer = std::slice::from_raw_parts_mut(dst, samples);
                let peak = reader.process(shared, buffer, stream.channels);
                if silent && peak > 0.0 {
                    output.u32BufferFlags = BUFFER_VALID;
                }
            }
        }
    }

    fn CalcInputFrames(&self, output_frames: u32) -> u32 {
        output_frames
    }

    fn CalcOutputFrames(&self, input_frames: u32) -> u32 {
        input_frames
    }
}

impl IAudioSystemEffects_Impl for Object {}

impl IAudioSystemEffects2_Impl for Object {
    fn GetEffectsList(&self, ids: *mut *mut GUID, count: *mut u32, _event: HANDLE) -> Result<()> {
        if ids.is_null() || count.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: both pointers were just checked.
        unsafe {
            *ids = std::ptr::null_mut();
            *count = 0;
        }
        Ok(())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<windows_core::IUnknown>,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> Result<()> {
        if iid.is_null() || object.is_null() {
            return Err(E_POINTER.into());
        }
        let effect = Effect {
            stream: UnsafeCell::new(None),
        };
        // SAFETY: both pointers were just checked. COM requires an outer object to
        // outlive the ones it contains, and to ask for their identity first.
        unsafe {
            *object = std::ptr::null_mut();
            let outer = outer.as_ref().map_or(std::ptr::null_mut(), |o| o.as_raw());
            if !outer.is_null() && *iid != windows_core::IUnknown::IID {
                return Err(E_NOINTERFACE.into());
            }
            object::create(effect, outer).query(iid, object).ok()
        }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM with valid pointers.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    if clsid.is_null() || iid.is_null() || object.is_null() {
        return E_POINTER;
    }
    // SAFETY: the pointers were just checked and COM guarantees their validity.
    unsafe {
        *object = std::ptr::null_mut();
        if *clsid != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = Factory.into();
        factory.query(iid, object)
    }
}

/// The shared section must outlive individual streams, so the DLL stays loaded.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::ManuallyDrop;
    use std::sync::atomic::Ordering;
    use windows::Win32::Media::Audio::WAVEFORMATEX;

    #[implement(IAudioMediaType)]
    struct Format(UNCOMPRESSEDAUDIOFORMAT);

    impl IAudioMediaType_Impl for Format_Impl {
        fn IsCompressedFormat(&self) -> Result<BOOL> {
            Ok(BOOL(0))
        }
        fn IsEqual(&self, _other: Ref<IAudioMediaType>) -> Result<u32> {
            Ok(0)
        }
        fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
            std::ptr::null_mut()
        }
        fn GetUncompressedAudioFormat(&self, out: *mut UNCOMPRESSEDAUDIOFORMAT) -> Result<()> {
            // SAFETY: tests pass a valid destination.
            unsafe { *out = self.0 };
            Ok(())
        }
    }

    fn format(channels: u32, bytes: u32) -> IAudioMediaType {
        Format(UNCOMPRESSEDAUDIOFORMAT {
            guidFormatType: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            dwSamplesPerFrame: channels,
            dwBytesPerSampleContainer: bytes,
            dwValidBitsPerSample: bytes * 8,
            fFramesPerSecond: 48_000.0,
            dwChannelMask: 0,
        })
        .into()
    }

    fn create() -> IAudioProcessingObject {
        // SAFETY: standard COM activation with valid pointers.
        unsafe {
            let mut raw = std::ptr::null_mut();
            DllGetClassObject(&CLSID, &IClassFactory::IID, &mut raw)
                .ok()
                .unwrap();
            IClassFactory::from_raw(raw).CreateInstance(None).unwrap()
        }
    }

    #[test]
    fn works_as_part_of_a_larger_object_like_in_the_audio_engine() {
        // Any other COM object can play the outer part.
        let outer: IClassFactory = Factory.into();
        let factory: IClassFactory = Factory.into();
        // SAFETY: standard COM activation with valid pointers.
        unsafe {
            assert!(factory
                .CreateInstance::<_, IAudioProcessingObject>(&outer)
                .is_err());
            let inner: windows_core::IUnknown = factory.CreateInstance(&outer).unwrap();
            let apo: IAudioProcessingObject = inner.cast().unwrap();
            assert!(inner.cast::<IAudioProcessingObjectRT>().is_ok());
            assert!(inner.cast::<IAudioProcessingObjectConfiguration>().is_ok());
            assert!(inner.cast::<IAudioSystemEffects>().is_ok());
            assert!(inner.cast::<IAudioSystemEffects2>().is_ok());
            // Every interface must lead back to the outer object, not to ours.
            assert!(apo.cast::<IClassFactory>().is_ok());
            assert_eq!(
                apo.cast::<windows_core::IUnknown>().unwrap(),
                outer.cast::<windows_core::IUnknown>().unwrap()
            );
            assert!(apo.GetLatency().is_ok());
        }
    }

    fn lock(apo: &IAudioProcessingObject, channels: u32) {
        let descriptor = APO_CONNECTION_DESCRIPTOR {
            u32MaxFrameCount: 480,
            pFormat: ManuallyDrop::new(Some(format(channels, 4))),
            ..Default::default()
        };
        let list = [&descriptor as *const _];
        let config: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
        // SAFETY: one valid descriptor per side.
        unsafe { config.LockForProcess(&list, &list) }.unwrap();
    }

    fn run(
        apo: &IAudioProcessingObject,
        input: &mut [f32],
        output: &mut [f32],
        channels: usize,
        flags: APO_BUFFER_FLAGS,
    ) -> APO_CONNECTION_PROPERTY {
        let from = APO_CONNECTION_PROPERTY {
            pBuffer: input.as_mut_ptr() as usize,
            u32ValidFrameCount: (input.len() / channels) as u32,
            u32BufferFlags: flags,
            u32Signature: 0,
        };
        let mut to = APO_CONNECTION_PROPERTY {
            pBuffer: output.as_mut_ptr() as usize,
            ..Default::default()
        };
        let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
        // SAFETY: both connections point at live buffers of the stated size.
        unsafe {
            rt.APOProcess(
                1,
                [&from as *const _].as_ptr(),
                1,
                [&mut to as *mut _].as_mut_ptr(),
            )
        };
        to
    }

    #[test]
    fn full_lifecycle_through_com() {
        let apo = create();
        // SAFETY: valid interface pointers.
        unsafe {
            assert!(apo.IsInputFormatSupported(None, &format(2, 4)).is_ok());
            assert!(apo.IsInputFormatSupported(None, &format(2, 2)).is_err());
            assert!(apo.GetInputChannelCount().is_err());
            let props = apo.GetRegistrationProperties().unwrap();
            assert_eq!((*props).clsid, CLSID);
            windows::Win32::System::Com::CoTaskMemFree(Some(props.cast()));
        }
        lock(&apo, 2);
        let shared = link().expect("section");
        assert!(shared.is_compatible());

        // App absent: untouched.
        let mut input = vec![0.2f32; 960];
        let mut output = vec![9.0f32; 960];
        let done = run(&apo, &mut input, &mut output, 2, BUFFER_VALID);
        assert_eq!(output, input);
        assert_eq!(
            (done.u32ValidFrameCount, done.u32BufferFlags),
            (480, BUFFER_VALID)
        );

        // Silent microphone with garbage contents, and a queued sound.
        shared.mic_gain.store(1f32.to_bits(), Ordering::Relaxed);
        shared.app_beat.fetch_add(1, Ordering::Relaxed);
        shared.push(&[[0.5, 0.25]; 240]);
        let mut garbage = vec![f32::NAN; 960];
        let done = run(&apo, &mut garbage, &mut output, 2, BUFFER_SILENT);
        assert_eq!(done.u32BufferFlags, BUFFER_VALID);
        assert_eq!(&output[..2], &[0.5, 0.25]);
        assert_eq!(&output[900..902], &[0.0, 0.0]);

        // Nothing queued: silence stays flagged as silence.
        let done = run(&apo, &mut garbage, &mut output, 2, BUFFER_SILENT);
        assert_eq!(done.u32BufferFlags, BUFFER_SILENT);

        let config: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
        // SAFETY: matches the lock above.
        unsafe { config.UnlockForProcess() }.unwrap();
        run(&apo, &mut input, &mut output, 2, BUFFER_VALID);
    }

    #[test]
    fn unknown_class_is_refused() {
        let mut raw = std::ptr::null_mut();
        // SAFETY: valid pointers.
        let hr = unsafe { DllGetClassObject(&GUID::zeroed(), &IClassFactory::IID, &mut raw) };
        assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
        assert!(raw.is_null());
    }
}
