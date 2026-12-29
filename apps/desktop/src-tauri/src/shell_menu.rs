//! Linux: "Send with Sharere" in the file manager's right-click menu.
//!
//! Linux has no one place for this, so Sharere adds itself (for this user)
//! to the common file managers when it starts:
//! - Files / Nautilus (GNOME): Scripts › Send with Sharere
//! - Dolphin (KDE): a service menu entry
//! - Nemo (Cinnamon): an action
//!
//! Each runs Sharere with the selected paths; the running Sharere takes
//! them over (single instance). The files are rewritten only when they
//! differ, e.g. when an AppImage moved.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const LABEL: &str = "Send with Sharere";

/// The program to run: the AppImage itself when running from one (its
/// mounted inside path changes on every start).
fn program() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())
}

/// Quotes for a POSIX shell.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Quotes for an Exec= line in a .desktop file (the spec's double quotes).
fn desktop_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    // In .desktop files a literal % must be doubled.
    out.replace('%', "%%")
}

fn entries(exe: &str) -> Vec<(PathBuf, String, bool)> {
    let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))
    else {
        return Vec::new();
    };
    let exec = desktop_quote(exe);
    vec![
        (
            data.join("nautilus/scripts").join(LABEL),
            format!("#!/bin/sh\n# Added by Sharere: sends the selected files to one of your devices.\nexec {} \"$@\"\n", sh_quote(exe)),
            true,
        ),
        (
            data.join("kio/servicemenus/sharere.desktop"),
            format!(
                "[Desktop Entry]\nType=Service\nMimeType=application/octet-stream;inode/directory;all/allfiles;\nActions=send\nX-KDE-Priority=TopLevel\n\n[Desktop Action send]\nName={LABEL}\nIcon=sharere\nExec={exec} %F\n"
            ),
            // Plasma 6 runs only executable service menus.
            true,
        ),
        (
            data.join("nemo/actions/sharere.nemo_action"),
            format!(
                "[Nemo Action]\nName={LABEL}\nComment=Send the selected files to one of your devices\nExec={exec} %F\nIcon-Name=sharere\nSelection=notnone\nExtensions=any;dir;\n"
            ),
            false,
        ),
    ]
}

fn write_if_changed(path: &Path, content: &str, executable: bool) -> std::io::Result<()> {
    if fs::read_to_string(path).ok().as_deref() != Some(content) {
        fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
        fs::write(path, content)?;
    }
    if executable {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Adds (or updates) the menu entries. Failures are only logged.
pub fn install() {
    let Some(exe) = program() else { return };
    let Some(exe) = exe.to_str().map(str::to_owned) else { return };
    for (path, content, executable) in entries(&exe) {
        if let Err(e) = write_if_changed(&path, &content, executable) {
            tracing::warn!("couldn't add {LABEL} to {}: {e}", path.display());
        }
    }
}

/// Removes the menu entries (Sharere is being removed).
pub fn uninstall() {
    for (path, ..) in entries("") {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_with_odd_characters_are_quoted() {
        assert_eq!(sh_quote("/opt/it's here/Sharere"), r"'/opt/it'\''s here/Sharere'");
        assert_eq!(desktop_quote("/a b/$x\"100%"), r#""/a b/\$x\"100%%""#);
    }
}
