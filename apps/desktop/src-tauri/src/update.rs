//! Updates: new versions are published to a public releases repository
//! together with a `latest.json` that lists them. Every download is checked
//! against Sharere's update key (in tauri.conf.json) before it is installed,
//! so only builds signed with the matching private key are accepted.

use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::UpdaterExt;

/// First automatic check after starting, then how often.
const FIRST_CHECK: Duration = Duration::from_secs(30);
const CHECK_EVERY: Duration = Duration::from_secs(3600);
/// While transfers run, the downloaded update waits; checked this often.
const IDLE_POLL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
}

/// The newer version on offer, if any.
pub async fn check(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    Ok(update.map(|u| UpdateInfo { version: u.version, notes: u.body }))
}

/// Downloads, verifies and installs the newer version, then restarts.
/// On Windows the installer closes the app itself.
pub async fn install(app: &AppHandle) -> Result<(), String> {
    let Some(update) = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())? else {
        return Err("Sharere is already up to date.".into());
    };
    tracing::info!(from = env!("CARGO_PKG_VERSION"), to = %update.version, "installing update");
    update.download_and_install(|_, _| {}, || {}).await.map_err(|e| format!("couldn't install the update: {e}"))?;
    app.restart();
}

/// Keeps Sharere up to date by itself, with or without the window open
/// (it lives in the tray most of the time): checks soon after starting and
/// then every hour, downloads a newer version in the background, and
/// installs it (restarting Sharere) once no transfer is running or waiting
/// for an answer, and no invite or pairing is open, so nothing is interrupted. Every download is checked
/// against the update key before it is installed.
pub fn keep_up_to_date(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if let Err(e) = update_once(&app).await {
                tracing::info!("automatic update check: {e}");
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

async fn update_once(app: &AppHandle) -> Result<(), String> {
    let Some(update) = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())? else {
        return Ok(());
    };
    tracing::info!(from = env!("CARGO_PKG_VERSION"), to = %update.version, "downloading update");
    let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| format!("download failed: {e}"))?;
    // Two idle looks in a row, a minute apart: a transfer between
    // reconnects or about to start isn't cut off.
    let mut idle = 0;
    while idle < 2 {
        tokio::time::sleep(IDLE_POLL).await;
        idle = if busy(app).await { 0 } else { idle + 1 };
    }
    tracing::info!(to = %update.version, "installing update");
    update.install(bytes).map_err(|e| format!("couldn't install the update: {e}"))?;
    app.restart();
}

async fn busy(app: &AppHandle) -> bool {
    let state = app.state::<crate::state::AppState>();
    match state.node().await {
        Ok(node) => node.busy(),
        // Not running (yet): nothing to interrupt.
        Err(_) => false,
    }
}
