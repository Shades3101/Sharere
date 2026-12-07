//! Tray / menu-bar icon.

use sharere_core::Device;
use tauri::{
    menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Wry,
};
use tauri_plugin_dialog::DialogExt;

use crate::state::{show_window, AppState};

const TRAY_ID: &str = "main";

fn build_menu(app: &AppHandle, devices: &[Device]) -> tauri::Result<Menu<Wry>> {
    let mut m = MenuBuilder::new(app).item(&MenuItemBuilder::with_id("open", "Open Sharere").build(app)?);
    let online: Vec<&Device> = devices.iter().filter(|d| d.paired && d.online).collect();
    if online.is_empty() {
        m = m.item(&MenuItemBuilder::with_id("none", "No devices online").enabled(false).build(app)?);
    } else {
        let mut sub = SubmenuBuilder::new(app, "Send files to");
        for d in online {
            sub = sub.item(&MenuItemBuilder::with_id(format!("send:{}", d.id), &d.name).build(app)?);
        }
        m = m.item(&sub.build()?);
    }
    m.separator()
        .item(&MenuItemBuilder::with_id("downloads", "Open Received Files").build(app)?)
        .separator()
        .item(&MenuItemBuilder::with_id("quit", "Quit Sharere").build(app)?)
        .build()
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_menu(app, &[])?;
    let mut b = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Sharere")
        .menu(&menu)
        .on_menu_event(|app, ev| on_menu(app, ev.id().as_ref()))
        .on_tray_icon_event(|tray, ev| {
            // Windows/Linux convention: left click opens the window.
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                if !cfg!(target_os = "macos") {
                    show_window(tray.app_handle());
                }
            }
        });
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    #[cfg(not(target_os = "macos"))]
    {
        b = b.show_menu_on_left_click(false);
    }
    b.build(app)?;
    Ok(())
}

pub fn update(app: &AppHandle, devices: &[Device]) {
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), build_menu(app, devices)) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => show_window(app),
        "quit" => app.exit(0),
        "downloads" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let state = app.state::<AppState>();
                let _ = crate::commands::open_downloads(app.clone(), state).await;
            });
        }
        other => {
            if let Some(device) = other.strip_prefix("send:") {
                let app = app.clone();
                let device = device.to_string();
                // Pick files, then let the window start the send so the
                // progress shows up there.
                std::thread::spawn(move || {
                    let picked = app.dialog().file().set_title("Choose files to send").blocking_pick_files();
                    let paths: Vec<String> = picked
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|p| p.into_path().ok())
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    if !paths.is_empty() {
                        // Queued: a window that is just being created picks
                        // them up when it loads.
                        app.state::<AppState>().add_pending_send(device, paths);
                        show_window(&app);
                        let _ = app.emit("sharere://send-to", ());
                    }
                });
            }
        }
    }
}
