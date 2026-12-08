//! Validation of file paths received from a peer.
//!
//! A peer sends relative paths like `Photos/2026/img.jpg` ('/'-separated).
//! Anything that could escape the download folder, or that is invalid on
//! *any* of Windows/macOS/Linux, is rejected so that a transfer behaves the
//! same on every OS.

use std::{collections::HashSet, path::PathBuf};

use anyhow::{bail, Result};

/// Max bytes in one path component (common filesystem limit).
const MAX_COMPONENT: usize = 255;
/// Max nesting depth.
const MAX_DEPTH: usize = 64;
/// Max total path length in bytes.
const MAX_PATH: usize = 4096;

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT0",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "CONIN$", "CONOUT$",
];

/// Characters forbidden in file names on at least one supported OS.
fn is_forbidden_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() || is_deceptive(c)
}

/// Invisible formatting characters that can disguise a name — e.g. a
/// right-to-left override makes "invoice\u{202E}fdp.exe" display as
/// "invoiceexe.pdf". Never legitimately needed in a file or device name.
pub fn is_deceptive(c: char) -> bool {
    matches!(c,
        '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' |
        '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Validates one path component (a single file or folder name).
pub fn check_component(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("empty name");
    }
    if name == "." || name == ".." {
        bail!("relative component {name:?}");
    }
    if name.len() > MAX_COMPONENT {
        bail!("name too long ({} bytes)", name.len());
    }
    if let Some(c) = name.chars().find(|&c| is_forbidden_char(c)) {
        bail!("name {name:?} contains forbidden character {c:?}");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        bail!("name {name:?} ends with a dot or space (invalid on Windows)");
    }
    // Windows reserved device names, with or without an extension:
    // "CON", "con.txt", "Com1.tar.gz" are all reserved.
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    if WINDOWS_RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        bail!("name {name:?} is reserved on Windows");
    }
    // Superscript digits are also reserved after COM/LPT on Windows.
    let upper = stem.to_ascii_uppercase();
    if (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(stem.chars().nth(3), Some('¹' | '²' | '³'))
        && stem.chars().count() == 4
    {
        bail!("name {name:?} is reserved on Windows");
    }
    Ok(())
}

/// Validates a '/'-separated relative path from a peer and converts it into
/// a native relative `PathBuf` that is guaranteed to stay inside the
/// destination folder.
pub fn safe_relative(path: &str) -> Result<PathBuf> {
    if path.is_empty() {
        bail!("empty path");
    }
    if path.len() > MAX_PATH {
        bail!("path too long");
    }
    if path.starts_with('/') || path.ends_with('/') {
        bail!("path {path:?} must be relative without a trailing slash");
    }
    let mut out = PathBuf::new();
    let mut depth = 0;
    for comp in path.split('/') {
        check_component(comp).map_err(|e| anyhow::anyhow!("invalid path {path:?}: {e}"))?;
        out.push(comp);
        depth += 1;
    }
    if depth > MAX_DEPTH {
        bail!("path {path:?} is nested too deeply");
    }
    debug_assert!(out.is_relative());
    Ok(out)
}

/// Key used to detect names that are "the same file" on macOS/Windows:
/// case-insensitive, and Unicode-normalized (macOS treats "é" written as
/// one character or as "e" + accent as the same name).
pub fn collision_key(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.nfc().collect::<String>().to_lowercase()
}

/// Validates a whole set of entries: each path must be safe, unique
/// (ignoring case), and no file may be a parent of another entry.
pub fn check_entries<'a>(entries: impl IntoIterator<Item = (&'a str, bool)>) -> Result<()> {
    let mut seen = HashSet::new();
    let mut files = HashSet::new();
    let mut all = Vec::new();
    for (path, is_dir) in entries {
        safe_relative(path)?;
        let key = collision_key(path);
        if !seen.insert(key.clone()) {
            bail!("duplicate path {path:?} (names differing only in case collide on macOS/Windows)");
        }
        if !is_dir {
            files.insert(key.clone());
        }
        all.push(key);
    }
    for key in &all {
        let mut parent = key.as_str();
        while let Some(pos) = parent.rfind('/') {
            parent = &parent[..pos];
            if files.contains(parent) {
                bail!("{key:?} is inside {parent:?}, which is a file");
            }
        }
    }
    Ok(())
}

/// The folder received files go in, named after the device that sent
/// them ("Kirti's PC"). The name comes from the other device, so it is
/// made safe: characters no system allows become "_", and a name that is
/// still unusable (empty, "..", "CON") becomes "Other devices".
pub fn device_folder(name: &str) -> String {
    let s: String = name.chars().map(|c| if is_forbidden_char(c) { '_' } else { c }).collect();
    let mut s = s.trim().trim_end_matches(['.', ' ']).to_string();
    while s.len() > MAX_COMPONENT {
        s.pop();
    }
    if check_component(&s).is_ok() && !s.starts_with('.') {
        s
    } else {
        "Other devices".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_paths() {
        for p in ["a.txt", "Photos/2026/img.jpg", "résumé.pdf", "日本語/ファイル.txt", ".hidden", "a b/c d.txt"]
        {
            assert!(safe_relative(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn rejects_escapes_and_bad_names() {
        for p in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "./a",
            "a//b",
            "a/",
            "C:/x",
            "C:x",
            "a\\..\\b",
            "\\\\server\\share",
            "con",
            "CON.txt",
            "a/nul",
            "aux.tar.gz",
            "COM1",
            "lpt9.log",
            "trailing.",
            "trailing ",
            "a\0b",
            "new\nline",
            "a:b",
            "what?",
            "star*",
            "pipe|",
            "<x>",
            "quote\"",
            "COM¹",
        ] {
            assert!(safe_relative(p).is_err(), "should reject {p:?}");
        }
        assert!(safe_relative(&"a".repeat(256)).is_err());
        assert!(safe_relative(&vec!["d"; 65].join("/")).is_err());
    }

    #[test]
    fn reserved_name_lookalikes_are_fine() {
        for p in ["console.txt", "CONFIG", "nullable", "com10", "auxiliary.md"] {
            assert!(safe_relative(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn entry_set_rules() {
        assert!(check_entries([("a", true), ("a/b.txt", false)]).is_ok());
        assert!(check_entries([("a.txt", false), ("A.TXT", false)]).is_err());
        assert!(check_entries([("a", false), ("a/b", false)]).is_err());
        assert!(check_entries([("x", false), ("x", false)]).is_err());
        // "Café" precomposed vs. decomposed is the same name on macOS.
        assert!(check_entries([("Caf\u{e9}.txt", false), ("Cafe\u{301}.txt", false)]).is_err());
    }

    #[test]
    fn rejects_disguised_names() {
        assert!(safe_relative("invoice\u{202E}fdp.exe").is_err());
        assert!(safe_relative("a\u{200B}b").is_err());
        assert!(safe_relative("\u{FEFF}x").is_err());
    }

    /// Regression (review 2): zero-width joiners are part of emoji
    /// sequences and of Persian and Indic spelling; they don't reorder text.
    #[test]
    fn joiners_in_real_names_are_fine() {
        assert!(safe_relative("Family \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}.jpg").is_ok());
        assert!(safe_relative("\u{06AF}\u{0632}\u{0627}\u{0631}\u{0634}\u{200C}\u{0647}\u{0627}.pdf").is_ok());
        assert!(safe_relative("a\u{200E}b").is_err(), "direction marks stay refused");
    }

    proptest::proptest! {
        #[test]
        fn accepted_paths_never_escape(s in "\\PC{0,80}") {
            if let Ok(p) = safe_relative(&s) {
                use std::path::Component;
                proptest::prop_assert!(p.components().all(|c| matches!(c, Component::Normal(_))));
                proptest::prop_assert!(!s.contains("..".to_string().as_str()) || s.split('/').all(|c| c != ".."));
            }
        }
    }

    #[test]
    fn device_folders_are_safe_names() {
        assert_eq!(device_folder("Kirti's PC"), "Kirti's PC");
        assert_eq!(device_folder("a/b\\c:d"), "a_b_c_d");
        assert_eq!(device_folder(".."), "Other devices");
        assert_eq!(device_folder("..."), "Other devices");
        assert_eq!(device_folder("CON"), "Other devices");
        assert_eq!(device_folder("  "), "Other devices");
        assert_eq!(device_folder(".hidden"), "Other devices");
        assert_eq!(device_folder("Mac. "), "Mac");
        assert!(device_folder(&"é".repeat(300)).len() <= MAX_COMPONENT);
    }
}
