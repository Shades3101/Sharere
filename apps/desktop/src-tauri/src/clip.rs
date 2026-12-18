//! What's on the clipboard, ready to send: files or folders copied in
//! Finder or Explorer (sent as they are), an image such as a screenshot
//! (saved as a PNG file first, then sent like any file), or text (sent as
//! a message, as before).

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde::Serialize;

/// Saved clipboard images are kept this long, so an interrupted send can
/// still resume; older ones are removed when a new one is saved.
const KEEP_IMAGES: Duration = Duration::from_secs(2 * 24 * 3600);

#[derive(Debug, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Contents {
    /// Files or folders copied in the file manager.
    Files { paths: Vec<String> },
    /// An image, saved as a PNG file at `paths[0]`.
    Image { paths: Vec<String> },
    /// Text, sent as a message.
    Text,
}

pub const EMPTY: &str = "The clipboard is empty. Copy files, an image or some text first.";

/// Reads the clipboard. Copied files come first: copying a file also puts
/// its icon (an image) and its name (text) on the clipboard. Then an image,
/// then text. Images are saved in `dir`.
pub fn read(dir: &Path) -> Result<Contents, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Couldn't read the clipboard: {e}"))?;
    if let Ok(files) = cb.get().file_list() {
        let paths: Vec<String> =
            files.into_iter().filter(|p| p.exists()).map(|p| p.to_string_lossy().into_owned()).collect();
        if !paths.is_empty() {
            return Ok(Contents::Files { paths });
        }
    }
    if let Ok(img) = cb.get_image() {
        if img.width > 0 && img.height > 0 {
            let path = save_png(dir, img.width, img.height, &img.bytes, &image_name())?;
            return Ok(Contents::Image { paths: vec![path.to_string_lossy().into_owned()] });
        }
    }
    match cb.get_text() {
        Ok(t) if !t.trim().is_empty() => Ok(Contents::Text),
        _ => Err(EMPTY.into()),
    }
}

/// "Clipboard image 2026-12-18 at 10.32.05.png" (no ":", which Windows
/// doesn't allow in names).
fn image_name() -> String {
    format!("Clipboard image {}.png", chrono::Local::now().format("%Y-%m-%d at %H.%M.%S"))
}

/// Writes RGBA pixels as a PNG named `name` in `dir` (a free variant of the
/// name if it's taken). Removes saved images older than [`KEEP_IMAGES`].
pub fn save_png(dir: &Path, width: usize, height: usize, rgba: &[u8], name: &str) -> Result<PathBuf, String> {
    let fail = |e: &dyn std::fmt::Display| format!("Couldn't save the clipboard image: {e}");
    if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len()) {
        return Err(fail(&"unexpected image size"));
    }
    std::fs::create_dir_all(dir).map_err(|e| fail(&e))?;
    remove_old(dir);
    let path = free_name(dir, name);
    let file = std::fs::File::create(&path).map_err(|e| fail(&e))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width as u32, height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let written = enc.write_header().and_then(|mut w| {
        w.write_image_data(rgba)?;
        w.finish()
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(fail(&e));
    }
    Ok(path)
}

fn free_name(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut path = dir.join(name);
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    path
}

fn remove_old(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > KEEP_IMAGES);
        if old && e.path().extension().is_some_and(|x| x == "png") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_saved_as_png_with_a_free_name() {
        let dir = tempfile::tempdir().unwrap();
        // 2x1: a red and a see-through green pixel.
        let px = [255, 0, 0, 255, 0, 255, 0, 128];
        let a = save_png(dir.path(), 2, 1, &px, "Clipboard image x.png").unwrap();
        let b = save_png(dir.path(), 2, 1, &px, "Clipboard image x.png").unwrap();
        assert_eq!(a.file_name().unwrap(), "Clipboard image x.png");
        assert_eq!(b.file_name().unwrap(), "Clipboard image x (1).png");
        let mut dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&a).unwrap())).read_info().unwrap();
        let mut buf = vec![0; dec.output_buffer_size().unwrap()];
        let info = dec.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(&buf[..info.buffer_size()], &px);
    }

    #[test]
    fn wrong_sized_pixels_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(save_png(dir.path(), 2, 2, &[0; 4], "x.png").is_err());
        assert!(save_png(dir.path(), usize::MAX, 2, &[], "x.png").is_err());
    }

    #[test]
    fn image_names_work_on_windows() {
        let n = image_name();
        assert!(n.starts_with("Clipboard image ") && n.ends_with(".png"), "{n}");
        assert!(!n.contains(':'), "{n}");
    }
}
