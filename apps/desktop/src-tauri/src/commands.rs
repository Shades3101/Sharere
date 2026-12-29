//! Commands the window calls via `invoke`.

use std::path::PathBuf;

use serde::Serialize;
use sharere_core::{node::parse_id, transfer::Skipped, Device, EndpointId, PairedDevice, Settings, TransferInfo};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::state::{apply_settings, AppState};

type R<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn device_id(id: &str) -> R<EndpointId> {
    id.parse().map_err(|_| "unknown device".to_string())
}

fn transfer_id(id: &str) -> R<[u8; 16]> {
    parse_id(id).ok_or_else(|| "invalid transfer id".to_string())
}

#[derive(Serialize)]
pub struct AppInfo {
    id: String,
    version: &'static str,
    os: &'static str,
    settings: Settings,
    autostart: bool,
    /// Installed as a Linux package (removing it needs one more step).
    package: bool,
}

/// `Ok(false)` while starting, `Ok(true)` once running; `Err` if starting failed.
#[tauri::command]
pub async fn startup_status(state: State<'_, AppState>) -> R<bool> {
    match state.start_error() {
        Some(e) => Err(e),
        None => Ok(state.node().await.is_ok()),
    }
}

#[tauri::command]
pub async fn app_info(app: AppHandle, state: State<'_, AppState>) -> R<AppInfo> {
    let node = state.node().await?;
    Ok(AppInfo {
        id: node.id().to_string(),
        version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        settings: state.settings(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        package: crate::remove::from_package(),
    })
}

#[tauri::command]
pub async fn list_devices(state: State<'_, AppState>) -> R<Vec<Device>> {
    let node = state.node().await?;
    let list = node.devices().borrow().values().cloned().collect();
    Ok(list)
}

/// Incoming offers waiting for an answer (the window may have opened after
/// they arrived).
#[tauri::command]
pub async fn pending_offers(state: State<'_, AppState>) -> R<Vec<TransferInfo>> {
    Ok(state.node().await?.pending_offers())
}

/// What a newly opened window replays: recent transfers, open pairing
/// requests, received texts.
#[tauri::command]
pub fn journal(state: State<'_, AppState>) -> Vec<crate::journal::Entry> {
    state.journal.lock().unwrap().replay()
}

/// Files picked in the tray's "Send files to ▸" for the window to send.
#[tauri::command]
pub fn take_pending_sends(state: State<'_, AppState>) -> Vec<serde_json::Value> {
    state
        .take_pending_sends()
        .into_iter()
        .map(|(device, paths)| serde_json::json!({ "device": device, "paths": paths }))
        .collect()
}

/// Files the app was opened with, if the window hasn't taken them yet.
#[tauri::command]
pub fn take_pending_paths(state: State<'_, AppState>) -> Vec<String> {
    state.take_pending_paths()
}

#[tauri::command]
pub async fn pair(state: State<'_, AppState>, id: String) -> R<PairedDevice> {
    let node = state.node().await?;
    node.pair(device_id(&id)?).await.map_err(|e| format!("{e:#}"))
}

/// An invite for pairing with someone on another network, for the user to
/// send them.
#[tauri::command]
pub async fn create_invite(state: State<'_, AppState>) -> R<String> {
    state.node().await?.create_invite().await.map_err(|e| format!("{e:#}"))
}

#[derive(serde::Serialize)]
pub struct OpenInvite {
    code: String,
    ms_left: u64,
}

/// The invite that is open now, for a window opened after it was made.
#[tauri::command]
pub async fn open_invite(state: State<'_, AppState>) -> R<Option<OpenInvite>> {
    let open = state.node().await?.open_invite();
    Ok(open.map(|(code, left)| OpenInvite { code, ms_left: left.as_millis() as u64 }))
}

#[tauri::command]
pub async fn cancel_invite(state: State<'_, AppState>) -> R<()> {
    state.node().await?.cancel_invite();
    Ok(())
}

/// The ID of the device an invite comes from; an error if it isn't one.
#[tauri::command]
pub async fn invite_device(state: State<'_, AppState>, invite: String) -> R<String> {
    state.node().await?.invite_device(&invite).map(|id| id.to_string()).map_err(|e| format!("{e:#}"))
}

/// Pairs with the device that made `invite`.
#[tauri::command]
pub async fn join_invite(state: State<'_, AppState>, invite: String) -> R<PairedDevice> {
    state.node().await?.join_invite(&invite).await.map_err(|e| format!("{e:#}"))
}

/// Answers a pairing code. `own`: the user said it's their own device, so
/// its files are accepted without asking.
#[tauri::command]
pub async fn confirm_pair(state: State<'_, AppState>, pair: String, accept: bool, own: Option<bool>) -> R<bool> {
    Ok(state.node().await?.confirm_pair_own(&pair, accept, own.unwrap_or(false)))
}

/// Whether files from a paired device are accepted without asking.
#[tauri::command]
pub async fn set_auto_accept(state: State<'_, AppState>, id: String, on: bool) -> R<bool> {
    state.node().await?.set_auto_accept(&device_id(&id)?, on).map_err(err)
}

#[tauri::command]
pub async fn forget(state: State<'_, AppState>, id: String) -> R<bool> {
    state.node().await?.forget(&device_id(&id)?).map_err(err)
}

/// Sends files/folders as transfer `transfer` (an id the window chose, so
/// it can follow it from the start; reusing a failed transfer's id resumes
/// it). Items that will be left out are reported right away as
/// `sharere://skipped`. Resolves when the transfer ends.
#[tauri::command]
pub async fn send_paths(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    paths: Vec<String>,
    transfer: String,
) -> R<String> {
    let node = state.node().await?;
    let to = device_id(&id)?;
    let tid = transfer_id(&transfer)?;
    state.journal.lock().unwrap().record_send(&transfer, &id, &paths);
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    // Registered before the files are scanned, so Cancel works right away.
    let report = |skipped: &[Skipped]| {
        if skipped.is_empty() {
            return;
        }
        // Lossy text: a name that isn't valid Unicode can't go into JSON as is.
        let items: Vec<_> = skipped
            .iter()
            .map(|s| serde_json::json!({ "path": s.path.to_string_lossy(), "reason": s.reason }))
            .collect();
        let _ = app.emit("sharere://skipped", serde_json::json!({ "transfer": transfer, "items": items }));
    };
    node.send_paths_with_id(to, paths, tid, report)
        .await
        .map(|id| sharere_core::proto::hex(&id))
        .map_err(|e| format!("{e:#}"))
}

/// Opens a file (or folder) picker. Returns the chosen paths.
#[tauri::command]
pub async fn pick(app: AppHandle, folders: bool) -> R<Vec<String>> {
    let picked = tokio::task::spawn_blocking(move || {
        let d = app.dialog().file();
        if folders {
            d.set_title("Choose folders to send").blocking_pick_folders()
        } else {
            d.set_title("Choose files to send").blocking_pick_files()
        }
    })
    .await
    .map_err(err)?;
    Ok(picked
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect())
}

/// What's on the clipboard: copied files, an image (saved as a PNG, its
/// path returned) or text. Files and images are then sent with
/// `send_paths`, text with `send_clipboard`.
#[tauri::command]
pub async fn clipboard_contents(state: State<'_, AppState>) -> R<crate::clip::Contents> {
    let dir = state.data_dir.join("clipboard");
    tokio::task::spawn_blocking(move || crate::clip::read(&dir)).await.map_err(err)?
}

#[tauri::command]
pub async fn send_clipboard(app: AppHandle, state: State<'_, AppState>, id: String, transfer: String) -> R<String> {
    let text = app.clipboard().read_text().map_err(|_| "The clipboard has no text to send.".to_string())?;
    if text.trim().is_empty() {
        return Err("The clipboard has no text to send.".into());
    }
    let node = state.node().await?;
    node.send_selection_with_id(
        device_id(&id)?,
        sharere_core::transfer::Selection::empty(),
        Some(text),
        Some(transfer_id(&transfer)?),
    )
    .await
    .map(|id| sharere_core::proto::hex(&id))
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn respond(state: State<'_, AppState>, id: String, accept: bool) -> R<bool> {
    Ok(state.node().await?.respond(&id, accept))
}

#[tauri::command]
pub async fn cancel(state: State<'_, AppState>, id: String) -> R<bool> {
    Ok(state.node().await?.cancel(&id))
}

#[tauri::command]
pub async fn reveal(app: AppHandle, path: String) -> R<()> {
    app.opener().reveal_item_in_dir(path).map_err(err)
}

#[tauri::command]
pub async fn copy_text(app: AppHandle, text: String) -> R<()> {
    app.clipboard().write_text(text).map_err(err)
}

/// A plain-text report for troubleshooting: versions, settings, devices
/// and the end of the log. Shown to the user before they share it.
#[tauri::command]
pub async fn diagnostics(app: AppHandle, state: State<'_, AppState>) -> R<String> {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ =
        writeln!(out, "Sharere {} on {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);
    let s = state.settings();
    let _ = writeln!(
        out,
        "Settings: ask before receiving: {}, visible: {}, internet: {}, open at login: {}",
        s.ask_before_receiving,
        s.visible,
        s.internet,
        app.autolaunch().is_enabled().unwrap_or(false)
    );
    match state.node().await {
        Ok(node) => {
            let _ = writeln!(out, "This device: {} ({})", node.device_name(), node.id());
            let _ = writeln!(out, "Listening on: {:?}", node.local_addrs());
            let _ = writeln!(out, "Internet: {}", node.network_summary());
            let _ = writeln!(out, "Devices:");
            for d in node.devices().borrow().values() {
                let _ = writeln!(
                    out,
                    "  {} ({}, Sharere {}) {} {}{} {:?} {:?}",
                    d.name,
                    d.os,
                    if d.version.is_empty() { "?" } else { &d.version },
                    if d.paired { "paired" } else { "not paired" },
                    if d.online { "online" } else { "offline" },
                    if d.compatible { "" } else { " NEEDS UPDATE" },
                    d.path,
                    d.addrs
                );
            }
        }
        Err(e) => {
            let _ = writeln!(out, "Not running: {e}");
        }
    }
    let _ = writeln!(out, "\n--- recent log ---");
    out.push_str(&crate::logs::recent(&state.data_dir));
    if let Some(crashes) = crate::logs::crashes(&state.data_dir) {
        let _ = writeln!(out, "\n--- crashes ---");
        out.push_str(&crashes);
    }
    Ok(out)
}

/// A newer Sharere, if one has been published.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> R<Option<crate::update::UpdateInfo>> {
    crate::update::check(&app).await
}

/// Installs the newer Sharere and restarts into it.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> R<()> {
    crate::update::install(&app).await
}

#[tauri::command]
pub async fn open_logs(app: AppHandle, state: State<'_, AppState>) -> R<()> {
    let dir = crate::logs::dir(&state.data_dir);
    std::fs::create_dir_all(&dir).map_err(err)?;
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
pub async fn open_downloads(app: AppHandle, state: State<'_, AppState>) -> R<()> {
    let dir = state.settings().download_dir;
    std::fs::create_dir_all(&dir).map_err(err)?;
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
pub async fn choose_folder(app: AppHandle) -> R<Option<String>> {
    let picked = tokio::task::spawn_blocking(move || {
        app.dialog().file().set_title("Save received files to").blocking_pick_folder()
    })
    .await
    .map_err(err)?;
    Ok(picked.and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, state: State<'_, AppState>, mut settings: Settings) -> R<()> {
    settings.validate().map_err(err)?;
    // Saved from the window, so the user has seen the name.
    settings.name_confirmed = true;
    let old = state.settings();
    if settings == old {
        return Ok(());
    }
    settings.save(&state.data_dir).map_err(err)?;
    apply_settings(&app, &settings, &old).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn set_autostart(app: AppHandle, enabled: bool) -> R<()> {
    let al = app.autolaunch();
    if enabled {
        // On macOS the login item records where the app is right now; a
        // disk image or quarantine copy disappears later.
        #[cfg(target_os = "macos")]
        if let Ok(exe) = std::env::current_exe() {
            let p = exe.to_string_lossy();
            if p.starts_with("/Volumes/") || p.contains("/AppTranslocation/") {
                return Err("Move Sharere to your Applications folder first, then turn this on.".into());
            }
        }
        al.enable()
    } else {
        al.disable()
    }
    .map_err(err)
}

/// Tries to start the network side again after it failed (for example
/// because the command-line tool was using the same data folder).
#[tauri::command]
pub async fn retry_start(app: AppHandle) -> R<()> {
    crate::state::start_if_stopped(&app).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn quit(app: AppHandle) {
    app.exit(0);
}

/// Removes Sharere from this computer and quits.
#[tauri::command]
pub async fn remove_app(app: AppHandle, with_data: bool) -> R<()> {
    crate::remove::remove(&app, with_data).await
}

/// Gives the window a hook to check the app is alive (and its state is managed).
pub fn managed(app: &AppHandle) -> bool {
    app.try_state::<AppState>().is_some()
}
