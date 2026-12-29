//! "Remove Sharere from this computer" (Settings). Windows has its own
//! uninstaller, which this starts; elsewhere Sharere removes itself.
//!
//! The data folder is only cleared when the user asks for it. Files are
//! deleted by name and the folder only when it's empty then: on Windows
//! Sharere is installed in that same folder, and people keep odd things in
//! odd places. Received files are never touched.

#[cfg(any(not(windows), test))]
use std::path::{Path, PathBuf};

use tauri::AppHandle;
#[cfg(not(windows))]
use tauri::Manager;

#[cfg(not(windows))]
use crate::state::AppState;

/// Everything Sharere keeps in its data folder. `windows/hooks.nsh` deletes
/// the same ones (a test compares them).
#[cfg(any(not(windows), test))]
const DATA_FILES: &[&str] = &[
    "secret.key",
    "secret.tmp",
    "devices.json",
    "devices.tmp",
    "devices.json.corrupt",
    "ask_first.json",
    "ask_first.tmp",
    "settings.json",
    "settings.tmp",
    "port",
    "lock",
];
#[cfg(any(not(windows), test))]
const DATA_DIRS: &[&str] = &["logs", "clipboard"];

/// Deletes Sharere's own files from its data folder, then the folder if
/// nothing else is in it. Returns what couldn't be deleted.
#[cfg(any(not(windows), test))]
fn delete_data(dir: &Path) -> Vec<PathBuf> {
    let files = DATA_FILES.iter().map(|f| (dir.join(f), false));
    let dirs = DATA_DIRS.iter().map(|d| (dir.join(d), true));
    let mut left = Vec::new();
    for (path, is_dir) in files.chain(dirs) {
        let r = if is_dir { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        match r {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("couldn't delete {}: {e}", path.display());
                left.push(path);
            }
            _ => {}
        }
    }
    #[cfg(target_os = "macos")]
    let _ = std::fs::remove_file(dir.join(".DS_Store"));
    let _ = std::fs::remove_dir(dir);
    left
}

/// Removes the app. With `with_data` also pairings, settings, logs and this
/// device's key. Sharere quits when it worked; after an error nothing has
/// changed.
pub async fn remove(app: &AppHandle, with_data: bool) -> Result<(), String> {
    remove_program(with_data)?;
    tracing::info!(with_data, "Sharere removed from this computer");
    #[cfg(not(windows))]
    clean_up(app, with_data).await;
    app.exit(0);
    Ok(())
}

/// The uninstaller deletes the rest too, once Sharere has quit.
#[cfg(windows)]
fn remove_program(with_data: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let uninstaller = exe.with_file_name("uninstall.exe");
    if !uninstaller.is_file() {
        return Err("Sharere isn't installed here (its uninstaller is missing), so there's nothing to remove.".into());
    }
    let mut cmd = std::process::Command::new(uninstaller);
    // Shows its progress but asks nothing: the user has just confirmed.
    cmd.arg("/P");
    if with_data {
        cmd.arg("/DELETEAPPDATA");
    }
    cmd.spawn().map_err(|e| format!("Couldn't start the uninstaller: {e}"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn remove_program(_with_data: bool) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bundle = installed_bundle(&exe)?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(&bundle.to_string_lossy()));
    NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None).map_err(|e| {
        format!(
            "Couldn't move Sharere to the Trash: {}. Quit Sharere and drag it there yourself.",
            e.localizedDescription()
        )
    })
}

/// The `.app` the program runs from, unless it's a copy that can't be
/// removed this way.
#[cfg(any(target_os = "macos", test))]
fn installed_bundle(exe: &Path) -> Result<PathBuf, String> {
    let bundle = exe
        .ancestors()
        .find(|p| p.extension().is_some_and(|x| x == "app"))
        .ok_or("Sharere isn't installed as an app here, so there's nothing to remove.")?;
    if bundle.starts_with("/Volumes") || bundle.to_string_lossy().contains("/AppTranslocation/") {
        return Err("This copy of Sharere isn't in your Applications folder. Quit it and drag it to the Trash.".into());
    }
    Ok(bundle.to_path_buf())
}

#[cfg(target_os = "linux")]
fn remove_program(_with_data: bool) -> Result<(), String> {
    let Some(image) = std::env::var_os("APPIMAGE") else {
        return Err("Sharere was installed as a package. Remove it with: sudo apt remove sharere".into());
    };
    std::fs::remove_file(&image).map_err(|e| format!("Couldn't delete {}: {e}", Path::new(&image).display()))
}

/// What the uninstaller does on Windows.
#[cfg(not(windows))]
async fn clean_up(app: &AppHandle, with_data: bool) {
    use tauri_plugin_autostart::ManagerExt as _;
    let login = app.autolaunch();
    if login.is_enabled().unwrap_or(false) {
        if let Err(e) = login.disable() {
            tracing::warn!("couldn't turn off opening at login: {e}");
        }
    }
    #[cfg(target_os = "linux")]
    crate::shell_menu::uninstall();
    let state = app.state::<AppState>();
    // Before deleting: a running node would write its files again.
    crate::state::stop_node(&state).await;
    if with_data {
        delete_data(&state.data_dir);
        for p in window_data(app) {
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
}

/// What the system keeps for the window (caches and the like), all under
/// the app's own identifier.
#[cfg(not(windows))]
fn window_data(app: &AppHandle) -> Vec<PathBuf> {
    let id = &app.config().identifier;
    let paths = app.path();
    let mut out: Vec<PathBuf> =
        [paths.app_data_dir(), paths.app_local_data_dir(), paths.app_config_dir(), paths.app_cache_dir()]
            .into_iter()
            .flatten()
            .collect();
    if let (true, Ok(home)) = (cfg!(target_os = "macos"), paths.home_dir()) {
        let lib = home.join("Library");
        out.push(lib.join("WebKit").join(id));
        out.push(lib.join("HTTPStorages").join(id));
        out.push(lib.join("Preferences").join(format!("{id}.plist")));
        out.push(lib.join("Saved Application State").join(format!("{id}.savedState")));
    }
    // Never anything but folders and files named after the app.
    out.retain(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(id.as_str())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sharere_s_own_files_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("Sharere");
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::write(data.join("logs/sharere.log.2026-12-29"), b"x").unwrap();
        for f in DATA_FILES {
            std::fs::write(data.join(f), b"x").unwrap();
        }
        std::fs::write(data.join("my own.txt"), b"keep").unwrap();
        assert!(delete_data(&data).is_empty());
        let left: Vec<_> = std::fs::read_dir(&data).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["my own.txt"]);
        // With nothing else in it, the folder goes too, and again is fine.
        std::fs::remove_file(data.join("my own.txt")).unwrap();
        assert!(delete_data(&data).is_empty());
        assert!(!data.exists());
        assert!(delete_data(&data).is_empty());
    }

    /// A running Sharere's data folder holds nothing this doesn't know.
    #[tokio::test]
    async fn everything_a_node_writes_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let mut settings = sharere_core::Settings::load(&data);
        settings.download_dir = dir.path().join("dl");
        settings.visible = false;
        settings.internet = false;
        settings.save(&data).unwrap();
        let node = sharere_core::Node::start(settings.to_config(data.clone())).await.unwrap();
        node.shutdown().await;
        drop(node);
        delete_data(&data);
        let left: Vec<_> = std::fs::read_dir(&data).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "not known to remove.rs: {left:?}");
    }

    #[test]
    fn the_windows_uninstaller_deletes_the_same_files() {
        let hooks = include_str!("../windows/hooks.nsh");
        for f in DATA_FILES {
            assert!(hooks.contains(&format!("Delete \"$LOCALAPPDATA\\Sharere\\{f}\"")), "{f}");
        }
        for d in DATA_DIRS {
            assert!(hooks.contains(&format!("RMDir /r \"$LOCALAPPDATA\\Sharere\\{d}\"")), "{d}");
        }
    }

    #[test]
    fn only_an_installed_app_is_removed() {
        let ok = installed_bundle(Path::new("/Applications/Sharere.app/Contents/MacOS/Sharere"));
        assert_eq!(ok.unwrap(), Path::new("/Applications/Sharere.app"));
        for no in [
            "/Users/me/target/debug/Sharere",
            "/Volumes/Sharere/Sharere.app/Contents/MacOS/Sharere",
            "/private/var/folders/x/AppTranslocation/1/d/Sharere.app/Contents/MacOS/Sharere",
        ] {
            assert!(installed_bundle(Path::new(no)).is_err(), "{no}");
        }
    }
}
