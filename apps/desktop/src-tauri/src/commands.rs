//! Commands the window calls via `invoke`.

use std::path::PathBuf;

use serde::Serialize;
use sharere_core::{node::parse_id, Device, EndpointId, PairedDevice, Settings};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::state::{start_node, AppState};

type R<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn device_id(id: &str) -> R<EndpointId> {
    id.parse().map_err(|_| "unknown device".to_string())
}

#[derive(Serialize)]
pub struct AppInfo {
    id: String,
    version: &'static str,
    os: &'static str,
    settings: Settings,
    autostart: bool,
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
    })
}

#[tauri::command]
pub async fn list_devices(state: State<'_, AppState>) -> R<Vec<Device>> {
    let node = state.node().await?;
    let list = node.devices().borrow().values().cloned().collect();
    Ok(list)
}

#[tauri::command]
pub async fn pair(state: State<'_, AppState>, id: String) -> R<PairedDevice> {
    let node = state.node().await?;
    node.pair(device_id(&id)?).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn confirm_pair(state: State<'_, AppState>, pair: String, accept: bool) -> R<bool> {
    Ok(state.node().await?.confirm_pair(&pair, accept))
}

#[tauri::command]
pub async fn forget(state: State<'_, AppState>, id: String) -> R<bool> {
    state.node().await?.forget(&device_id(&id)?).map_err(err)
}

/// Sends files/folders; resolves when the transfer ends. Passing the id of
/// an earlier failed attempt resumes it.
#[tauri::command]
pub async fn send_paths(state: State<'_, AppState>, id: String, paths: Vec<String>, resume: Option<String>) -> R<String> {
    let node = state.node().await?;
    let to = device_id(&id)?;
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let selection = tokio::task::spawn_blocking(move || sharere_core::transfer::collect(&paths))
        .await
        .map_err(err)?
        .map_err(|e| format!("{e:#}"))?;
    let resume = resume.as_deref().and_then(parse_id);
    node.send_selection_with_id(to, selection, None, resume)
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

#[tauri::command]
pub async fn send_clipboard(app: AppHandle, state: State<'_, AppState>, id: String) -> R<String> {
    let text = app.clipboard().read_text().map_err(|_| "The clipboard has no text to send.".to_string())?;
    if text.trim().is_empty() {
        return Err("The clipboard has no text to send.".into());
    }
    let node = state.node().await?;
    node.send_text(device_id(&id)?, text)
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
pub async fn open_downloads(app: AppHandle, state: State<'_, AppState>) -> R<()> {
    let dir = state.settings().download_dir;
    std::fs::create_dir_all(&dir).map_err(err)?;
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
pub async fn choose_folder(app: AppHandle) -> R<Option<String>> {
    let picked = tokio::task::spawn_blocking(move || app.dialog().file().set_title("Save received files to").blocking_pick_folder())
        .await
        .map_err(err)?;
    Ok(picked.and_then(|p| p.into_path().ok()).map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, state: State<'_, AppState>, settings: Settings) -> R<()> {
    settings.validate().map_err(err)?;
    if settings == state.settings() {
        return Ok(());
    }
    settings.save(&state.data_dir).map_err(err)?;
    start_node(&app).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn set_autostart(app: AppHandle, enabled: bool) -> R<()> {
    let al = app.autolaunch();
    if enabled { al.enable() } else { al.disable() }.map_err(err)
}

/// Gives the window a hook to check the app is alive (and its state is managed).
pub fn managed(app: &AppHandle) -> bool {
    app.try_state::<AppState>().is_some()
}
