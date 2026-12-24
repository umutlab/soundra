//! Ties the WebView2 browser process to this one.
//!
//! WebView2 outlives a program that crashes or is ended from Task Manager, and
//! for about half a minute the program then cannot open its window again.

use tauri::webview::PlatformWebview;
use windows::core::Result;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

pub fn end_with_us(webview: &PlatformWebview) -> Result<()> {
    // SAFETY: plain COM and Win32 calls with valid arguments. The job handle is
    // deliberately kept open: Windows closes it when this process ends, however
    // that happens, and closing it ends the browser.
    unsafe {
        let mut id = 0;
        webview
            .controller()
            .CoreWebView2()?
            .BrowserProcessId(&mut id)?;
        let job = CreateJobObjectW(None, None)?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        )?;
        let browser = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, id)?;
        let result = AssignProcessToJobObject(job, browser);
        let _ = CloseHandle(browser);
        result
    }
}
