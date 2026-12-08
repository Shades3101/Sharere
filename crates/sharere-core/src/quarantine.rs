//! Marks received files as coming from another computer, the way browsers
//! and AirDrop mark downloads, so the operating system checks them before
//! they are opened.
//!
//! - macOS: the `com.apple.quarantine` extended attribute. Gatekeeper then
//!   checks a received app or script the first time it is opened.
//! - Windows: the Mark of the Web, a `Zone.Identifier` stream with
//!   `ZoneId=3` (Internet). SmartScreen, Defender and Office Protected View
//!   then treat the file as downloaded. No `HostUrl` is written: it would
//!   only hold a private device address.
//! - Elsewhere (Linux): the system has no such check, so nothing is done.
//!
//! Marking is best effort. Some drives (FAT32, exFAT, network shares) can't
//! hold the mark; that never fails a transfer.

use std::path::Path;

/// Name written as the downloading app.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const AGENT: &str = "Sharere";

/// Quarantine flags: 0x0001 means "downloaded" and 0x0080 asks for the
/// Gatekeeper check on first open; Chrome and other downloaders write 0081.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const QUARANTINE_FLAGS: u16 = 0x0081;

/// The `com.apple.quarantine` value: `flags;hex seconds;agent;UUID`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn quarantine_value(unix_secs: u64, uuid: [u8; 16]) -> String {
    let h: String = uuid.iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{QUARANTINE_FLAGS:04x};{unix_secs:08x};{AGENT};{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// A random (version 4) UUID.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn random_uuid() -> [u8; 16] {
    let mut u: [u8; 16] = rand::random();
    u[6] = (u[6] & 0x0f) | 0x40;
    u[8] = (u[8] & 0x3f) | 0x80;
    u
}

/// The Mark of the Web stream content.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ZONE_IDENTIFIER: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// Marks one finished, regular file. Never call it on a `.part` file.
#[cfg(target_os = "macos")]
pub(crate) fn mark(path: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let value = quarantine_value(secs, random_uuid());
    let p = CString::new(path.as_os_str().as_bytes())?;
    let name = c"com.apple.quarantine";
    // XATTR_NOFOLLOW: never mark what a link points to.
    // SAFETY: both strings are NUL-terminated and live across the call; the
    // value pointer and length describe a valid buffer.
    let r = unsafe {
        libc::setxattr(p.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, libc::XATTR_NOFOLLOW)
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Marks one finished, regular file. Never call it on a `.part` file.
#[cfg(windows)]
pub(crate) fn mark(path: &Path) -> std::io::Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, ZONE_IDENTIFIER)
}

/// No system check to hook into here.
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn mark(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarantine_value_format() {
        let uuid = [0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0x0a, 0xbc, 0xde, 0xf0, 0x12, 0x34, 0x56, 0x78];
        assert_eq!(quarantine_value(0x6756_1234, uuid), "0081;67561234;Sharere;ABCDEF01-2345-6789-0ABC-DEF012345678");
        // Small times keep 8 hex digits.
        assert!(quarantine_value(0x10, uuid).starts_with("0081;00000010;"));
    }

    #[test]
    fn uuid_is_version_4() {
        let u = random_uuid();
        assert_eq!(u[6] >> 4, 4);
        assert_eq!(u[8] >> 6, 0b10);
    }

    #[test]
    fn zone_identifier_is_internet_zone() {
        assert_eq!(ZONE_IDENTIFIER, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }

    #[test]
    fn marks_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, b"hi").unwrap();
        mark(&f).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"hi");
    }
}
