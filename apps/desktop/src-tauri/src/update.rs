//! Updates: new versions are published to a public releases repository
//! together with a `latest.json` that lists them. Every download is checked
//! against Sharere's update key (in tauri.conf.json) before it is installed,
//! so only builds signed with the matching private key are accepted.

use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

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
