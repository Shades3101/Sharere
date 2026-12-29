//! "Remove Sharere from this computer" (Settings). Windows has its own
//! uninstaller, which this starts; elsewhere Sharere removes itself.
//!
//! The data folder is only cleared when the user asks for it. Files are
//! deleted by name and the folder only when it's empty then: on Windows
//! Sharere is installed in that same folder, and people keep odd things in
//! odd places. Received files are never touched.

use std::path::{Path, PathBuf};

#[cfg(windows)]
use tauri::Emitter;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use crate::state::{stop_node, AppState};

/// Everything Sharere keeps in its data folder. `windows/hooks.nsh` deletes
/// the same ones (a test compares them).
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
/// And in folders inside it: (folder, how the names start, how they end).
const DATA_IN_FOLDERS: &[(&str, &str, &str)] =
    &[("logs", "sharere.log.", ""), ("logs", "crash.log", ""), ("clipboard", "Clipboard image ", ".png")];

/// Deletes Sharere's own files from its data folder, then the folders if
/// nothing else is in them. Returns what couldn't be deleted.
fn delete_data(dir: &Path) -> Vec<PathBuf> {
    let mut ours: Vec<PathBuf> = DATA_FILES.iter().map(|f| dir.join(f)).collect();
    for (folder, start, end) in DATA_IN_FOLDERS {
        for e in std::fs::read_dir(dir.join(folder)).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(start) && name.ends_with(end) {
                ours.push(e.path());
            }
        }
    }
    let mut left = Vec::new();
    for path in ours {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("couldn't delete {}: {e}", path.display());
                left.push(path);
            }
            _ => {}
        }
    }
    let folders = DATA_IN_FOLDERS.iter().map(|(f, ..)| dir.join(f)).chain([dir.to_path_buf()]);
    for folder in folders {
        #[cfg(target_os = "macos")]
        let _ = std::fs::remove_file(folder.join(".DS_Store"));
        let _ = std::fs::remove_dir(folder); // only if empty
    }
    left
}

/// Removes the app. With `with_data` also pairings, settings, logs, this
/// device's key and unfinished downloads. Sharere quits when it worked;
/// after an error it's still installed.
pub async fn remove(app: &AppHandle, with_data: bool) -> Result<(), String> {
    #[cfg(windows)]
    remove_with_uninstaller(app, with_data).await?;
    #[cfg(not(windows))]
    {
        remove_program()?;
        let left = clean_up(app, with_data).await;
        if !left.is_empty() {
            let list: Vec<_> = left.iter().map(|p| p.display().to_string()).collect();
            let text = format!("Sharere was removed, but these couldn't be deleted:\n\n{}", list.join("\n"));
            tell(app, MessageDialogKind::Warning, text).await;
        }
        #[cfg(target_os = "linux")]
        if from_package() {
            let text = format!("To finish removing Sharere, run this in a terminal:\n\n{PACKAGE_COMMAND}");
            tell(app, MessageDialogKind::Info, text).await;
        }
    }
    tracing::info!(with_data, "Sharere removed from this computer");
    app.exit(0);
    Ok(())
}

/// A message that stays until it's read: the window is about to go.
#[cfg(not(windows))]
async fn tell(app: &AppHandle, kind: MessageDialogKind, text: String) {
    let dialog = app.dialog().message(text).title("Sharere").kind(kind);
    let _ = tokio::task::spawn_blocking(move || dialog.blocking_show()).await;
}

/// Unfinished downloads: nothing can resume them without the data.
/// Not with a data folder of its own: the usual identity may keep its
/// downloads in the same place, and the names don't say whose they are.
fn delete_partials(state: &AppState) {
    if state.data_dir != sharere_core::default_data_dir() {
        return;
    }
    sharere_core::transfer::remove_all_partials(&state.settings().download_dir);
}

/// The uninstaller does the rest, once Sharere has quit.
#[cfg(windows)]
async fn remove_with_uninstaller(app: &AppHandle, with_data: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let uninstaller = exe.with_file_name("uninstall.exe");
    if !uninstaller.is_file() {
        return Err("Sharere isn't installed here (its uninstaller is missing), so there's nothing to remove.".into());
    }
    let mut cmd = std::process::Command::new(uninstaller);
    // Shows its progress but asks nothing: the user has just confirmed.
    cmd.arg("/P");
    let state = app.state::<AppState>();
    if with_data {
        stop_node(&state).await;
        delete_partials(&state);
        if state.data_dir == sharere_core::default_data_dir() {
            cmd.arg("/DELETEAPPDATA");
        } else {
            // The uninstaller only knows the usual folder, which then
            // belongs to another Sharere identity.
            let left = delete_data(&state.data_dir);
            if !left.is_empty() {
                let list: Vec<_> = left.iter().map(|p| p.display().to_string()).collect();
                let text = format!("These couldn't be deleted:\n\n{}", list.join("\n"));
                let dialog = app.dialog().message(text).title("Sharere").kind(MessageDialogKind::Warning);
                let _ = tokio::task::spawn_blocking(move || dialog.blocking_show()).await;
            }
        }
    }
    if let Err(e) = cmd.spawn() {
        // Transfers that were running have stopped.
        let _ = app.emit("sharere://restarted", ());
        let _ = crate::state::start_if_stopped(app).await;
        return Err(format!("Couldn't start the uninstaller: {e}. Remove Sharere in Windows Settings > Apps instead."));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn remove_program() -> Result<(), String> {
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
const PACKAGE_COMMAND: &str = "sudo apt remove sharere";

/// Whether Sharere was installed as a package, which only the package
/// manager can remove.
pub fn from_package() -> bool {
    #[cfg(target_os = "linux")]
    return appimage().is_none();
    #[cfg(not(target_os = "linux"))]
    false
}

/// The AppImage Sharere runs from. `APPIMAGE` alone isn't proof: programs
/// started from another AppImage (a terminal, say) inherit that one's.
#[cfg(target_os = "linux")]
pub fn appimage() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    appimage_of(&exe, std::env::var_os("APPIMAGE")?.as_ref(), std::env::var_os("APPDIR")?.as_ref())
}

#[cfg(any(target_os = "linux", test))]
fn appimage_of(exe: &Path, image: &Path, mounted_at: &Path) -> Option<PathBuf> {
    let inside = exe.canonicalize().ok()?.starts_with(mounted_at.canonicalize().ok()?);
    (inside && mounted_at.parent().is_some()).then(|| image.to_path_buf())
}

/// A package stays for the package manager; see [`remove`].
#[cfg(target_os = "linux")]
fn remove_program() -> Result<(), String> {
    let Some(image) = appimage() else { return Ok(()) };
    std::fs::remove_file(&image).map_err(|e| format!("Couldn't delete {}: {e}", image.display()))
}

/// What the uninstaller does on Windows. Returns what couldn't be deleted.
#[cfg(not(windows))]
async fn clean_up(app: &AppHandle, with_data: bool) -> Vec<PathBuf> {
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
    stop_node(&state).await;
    if !with_data {
        return Vec::new();
    }
    delete_partials(&state); // first: the settings say where they are
    let left = delete_data(&state.data_dir);
    for p in window_data(app) {
        let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
    }
    left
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
        std::fs::create_dir_all(data.join("clipboard")).unwrap();
        for f in ["logs/sharere.log.2026-12-29", "logs/crash.log", "clipboard/Clipboard image 2026-12-29 (1).png"] {
            std::fs::write(data.join(f), b"x").unwrap();
        }
        std::fs::write(data.join("logs/other.txt"), b"keep").unwrap();
        for f in DATA_FILES {
            std::fs::write(data.join(f), b"x").unwrap();
        }
        std::fs::write(data.join("my own.txt"), b"keep").unwrap();
        assert!(delete_data(&data).is_empty());
        let mut left: Vec<_> = std::fs::read_dir(&data).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["logs", "my own.txt"]);
        assert_eq!(std::fs::read_dir(data.join("logs")).unwrap().count(), 1, "someone else's file stays");
        std::fs::remove_file(data.join("logs/other.txt")).unwrap();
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
        for (folder, start, end) in DATA_IN_FOLDERS {
            let line = format!("Delete \"$LOCALAPPDATA\\Sharere\\{folder}\\{start}*{end}\"");
            assert!(hooks.contains(&line), "{line}");
        }
        // It would empty the target of a linked folder.
        assert!(!hooks.contains("RMDir /r \"$LOCALAPPDATA\\Sharere"));
    }

    /// Something that can't be deleted is reported, not passed over.
    #[test]
    fn what_stays_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        // A folder in the key's place can't be deleted as a file.
        std::fs::create_dir_all(dir.path().join("secret.key/x")).unwrap();
        std::fs::write(dir.path().join("devices.json"), b"x").unwrap();
        assert_eq!(delete_data(dir.path()), [dir.path().join("secret.key")]);
        assert!(!dir.path().join("devices.json").exists());
    }

    #[test]
    fn another_program_s_appimage_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        std::fs::create_dir_all(mount.join("usr/bin")).unwrap();
        let (inside, outside) = (mount.join("usr/bin/Sharere"), dir.path().join("Sharere"));
        std::fs::write(&inside, b"x").unwrap();
        std::fs::write(&outside, b"x").unwrap();
        let image = Path::new("/home/me/Some.AppImage");
        assert_eq!(appimage_of(&inside, image, &mount).as_deref(), Some(image));
        assert_eq!(appimage_of(&outside, image, &mount), None);
        assert_eq!(appimage_of(&outside, image, &dir.path().join("gone")), None);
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
