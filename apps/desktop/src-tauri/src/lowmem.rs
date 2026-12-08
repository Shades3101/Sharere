//! The window is a web view (WebView2 on Windows), Sharere's biggest
//! memory user: about 150-330 MB. While the window isn't in front, ask
//! WebView2 to keep its memory low, so a PC short of memory has more for
//! the app in use (and pushes less of Sharere's window out to disk, which
//! made it lag when clicked). Back to normal when it's in front again.
//! Other systems manage their web views themselves: nothing to do.

use tauri::AppHandle;

#[cfg(windows)]
pub fn set_low(app: &AppHandle, low: bool) {
    use tauri::Manager;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows_core::Interface;

    let Some(window) = app.get_webview_window("main") else { return };
    let _ = window.with_webview(move |webview| {
        let level = if low {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        // SAFETY: COM calls on the web view's own thread (with_webview runs
        // there). Older WebView2 runtimes lack ICoreWebView2_19: then
        // nothing happens.
        unsafe {
            if let Ok(core) = webview.controller().CoreWebView2() {
                if let Ok(core) = core.cast::<ICoreWebView2_19>() {
                    let _ = core.SetMemoryUsageTargetLevel(level);
                }
            }
        }
    });
}

#[cfg(not(windows))]
pub fn set_low(_app: &AppHandle, _low: bool) {}
