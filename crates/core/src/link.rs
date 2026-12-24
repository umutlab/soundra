//! Connection to the microphone effect running inside the Windows audio engine.

use soundra_shared::{Shared, SECTION_NAME};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS,
};

/// An open view of the effect's section. Holding it keeps the section alive
/// when Windows restarts its audio engine.
pub struct Link {
    section: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

// SAFETY: the view is process-wide memory made only of atomics.
unsafe impl Send for Link {}

impl Link {
    /// `None` until the effect is installed and some app has used the microphone.
    pub fn open() -> Option<Self> {
        let access = FILE_MAP_READ | FILE_MAP_WRITE;
        // SAFETY: valid arguments; mapping fails if the section is smaller than `Shared`.
        let link = unsafe {
            let section = OpenFileMappingW(access.0, false, &HSTRING::from(SECTION_NAME)).ok()?;
            let view = MapViewOfFile(section, access, 0, 0, size_of::<Shared>());
            Self { section, view }
        };
        (!link.view.Value.is_null() && link.shared().is_compatible()).then_some(link)
    }

    pub fn shared(&self) -> &Shared {
        // SAFETY: `open` hands out only non-null views of at least `size_of::<Shared>()`
        // bytes, unmapped only in `drop`.
        unsafe { &*self.view.Value.cast::<Shared>() }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // SAFETY: both were opened by `open` and are released exactly once.
        unsafe {
            if !self.view.Value.is_null() {
                let _ = UnmapViewOfFile(self.view);
            }
            let _ = CloseHandle(self.section);
        }
    }
}
