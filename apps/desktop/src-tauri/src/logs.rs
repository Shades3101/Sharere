//! Log file: `<data folder>/logs/sharere.log.<date>`, one file per day, the
//! last 7 kept. Also printed to the console when there is one.

use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use tracing_appender::{non_blocking::WorkerGuard, rolling};
use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};

const FILE_PREFIX: &str = "sharere.log";
const DAYS_KEPT: usize = 7;
/// How much of the newest log a diagnostics report includes.
const TAIL_BYTES: u64 = 64 * 1024;

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

fn filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,sharere_desktop=info,sharere_core=info".into())
}

/// Starts logging. Keep the returned guard alive: dropping it stops the
/// file writer. Without a usable log folder, logs go to the console only.
pub fn init(data_dir: &Path) -> Option<WorkerGuard> {
    let console = fmt::layer().with_writer(std::io::stderr).with_filter(filter());
    let file = rolling::Builder::new()
        .rotation(rolling::Rotation::DAILY)
        .filename_prefix(FILE_PREFIX)
        .max_log_files(DAYS_KEPT)
        .build(dir(data_dir));
    match file {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let file = fmt::layer().with_ansi(false).with_writer(writer).with_filter(filter());
            tracing_subscriber::registry().with(console).with(file).init();
            Some(guard)
        }
        Err(e) => {
            tracing_subscriber::registry().with(console).init();
            tracing::warn!("no log file: {e}");
            None
        }
    }
}

/// Records a crash in `crash.log` next to the logs, written directly (the
/// normal log writer runs on its own thread and may not get to it), then
/// lets the default handler run.
pub fn record_crashes(data_dir: &Path) {
    let path = dir(data_dir).join("crash.log");
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let line = format!(
            "{:?} Sharere {} crashed: {info}\n{}\n",
            std::time::SystemTime::now(),
            env!("CARGO_PKG_VERSION"),
            std::backtrace::Backtrace::force_capture()
        );
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = std::io::Write::write_all(&mut f, line.as_bytes());
        }
        tracing::error!("crashed: {info}");
        default(info);
    }));
}

/// The end of `crash.log`, if Sharere ever crashed.
pub fn crashes(data_dir: &Path) -> Option<String> {
    tail(&dir(data_dir).join("crash.log"), 16 * 1024).ok().filter(|s| !s.is_empty())
}

/// The end of the newest log file (whole lines only).
pub fn recent(data_dir: &Path) -> String {
    let newest = std::fs::read_dir(dir(data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(FILE_PREFIX))
        .max_by_key(|e| e.file_name());
    let Some(entry) = newest else { return "(no log file yet)".into() };
    match tail(&entry.path(), TAIL_BYTES) {
        Ok(text) => text,
        Err(e) => format!("(couldn't read {}: {e})", entry.path().display()),
    }
}

fn tail(path: &Path, max: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    // Started mid-file: drop the partial first line.
    Ok(match (start > 0, text.find('\n')) {
        (true, Some(i)) => text[i + 1..].to_string(),
        _ => text.into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_whole_lines_from_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log");
        std::fs::write(&p, "first line\nsecond line\nthird line\n").unwrap();
        assert_eq!(tail(&p, 1000).unwrap(), "first line\nsecond line\nthird line\n");
        assert_eq!(tail(&p, 15).unwrap(), "third line\n");
    }

    /// The only test that installs the global logger.
    #[test]
    fn init_writes_a_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let guard = init(dir.path()).expect("a log file");
        tracing::info!(target: "sharere_desktop", "written to the log file");
        drop(guard); // flushes
        assert!(recent(dir.path()).contains("written to the log file"), "{}", recent(dir.path()));
    }

    #[test]
    fn crashes_are_written_down() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(super::dir(dir.path())).unwrap();
        record_crashes(dir.path());
        let _ = std::thread::spawn(|| panic!("deliberate test crash")).join();
        let _ = std::panic::take_hook(); // back to the default for other tests
        let report = crashes(dir.path()).expect("a crash record");
        assert!(report.contains("deliberate test crash"), "{report}");
    }

    #[test]
    fn recent_reads_the_newest_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(recent(dir.path()), "(no log file yet)");
        let logs = super::dir(dir.path());
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("sharere.log.2026-12-06"), "old\n").unwrap();
        std::fs::write(logs.join("sharere.log.2026-12-07"), "new\n").unwrap();
        std::fs::write(logs.join("other.txt"), "not a log\n").unwrap();
        assert_eq!(recent(dir.path()), "new\n");
    }
}
