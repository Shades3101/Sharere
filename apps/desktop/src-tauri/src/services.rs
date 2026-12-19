//! macOS: the "Send with Sharere" Service in Finder's right-click menu.
//!
//! Info.plist declares the Service (`NSServices`, message
//! `sendWithSharere`). When it's chosen, macOS starts Sharere if needed and
//! calls `sendWithSharere:userData:error:` on the object registered here,
//! with the selected files and folders on a pasteboard. They're handed over
//! like files opened any other way: the window asks which device to send
//! them to (or sends to the only one online).

use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{define_class, msg_send, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSPasteboard};
use objc2_foundation::NSString;
use tauri::AppHandle;

static APP: OnceLock<AppHandle> = OnceLock::new();

/// Local paths of the file URLs on the pasteboard, in order.
fn pasteboard_paths(pboard: &NSPasteboard) -> Vec<String> {
    let file_url = NSString::from_str("public.file-url");
    let Some(items) = pboard.pasteboardItems() else {
        return Vec::new();
    };
    let urls: Vec<tauri::Url> = items
        .iter()
        .filter_map(|item| item.stringForType(&file_url))
        .filter_map(|s| tauri::Url::parse(&s.to_string()).ok())
        .collect();
    crate::file_paths(&urls)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SharereServiceProvider"]
    struct ServiceProvider;

    impl ServiceProvider {
        #[unsafe(method(sendWithSharere:userData:error:))]
        fn send_with_sharere(&self, pboard: &NSPasteboard, _user_data: Option<&NSString>, _error: *mut *mut NSString) {
            let paths = pasteboard_paths(pboard);
            tracing::info!(count = paths.len(), "Send with Sharere (Service)");
            if let Some(app) = APP.get() {
                crate::state::show_window(app);
                crate::hand_over_paths(app, paths);
            }
        }
    }
);

/// Registers the Service handler. Call once, on the main thread, while the
/// app starts (macOS delivers a Service that launched Sharere right after).
pub fn register(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("Services not registered: not on the main thread");
        return;
    };
    let provider: Retained<ServiceProvider> = unsafe { msg_send![ServiceProvider::alloc(mtm), init] };
    let ns_app = NSApplication::sharedApplication(mtm);
    unsafe { ns_app.setServicesProvider(Some(&provider as &AnyObject)) };
    // NSApplication doesn't keep the provider alive; it lives as long as the app.
    std::mem::forget(provider);
}
