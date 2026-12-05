//! The hub's log: a few lines about what a hub did that nobody was watching.
//!
//! A detached hub has no terminal - its standard streams go nowhere - so a
//! step that hangs or fails inside it used to leave no trace at all: a
//! `--share --mux` whose session never appeared said nothing, to anyone,
//! about why. Each line here is one event, with the time and the hub's pid:
//! a `--mux` create's steps and how long each took, and every create that
//! failed and why.
//!
//! What goes in is alc's own words and pairmux's error messages, which never
//! quote the environment they were given; never a launch's environment,
//! argv or key. The file lives in the runtime's private run directory.
//!
//! Off until `open` is called, which only `Hub::run` does: in any other
//! process every call is a no-op. Bounded: past `KEEP` the file is moved
//! aside to `hub.log.1` (replacing the one before), so it never grows
//! without limit and the last stretch of history is always there.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The most one log file holds before it is moved aside.
const KEEP: u64 = 512 * 1024;

/// The file name inside the run directory.
pub(crate) const FILE: &str = "hub.log";

fn target() -> &'static Mutex<Option<PathBuf>> {
    static TARGET: Mutex<Option<PathBuf>> = Mutex::new(None);
    &TARGET
}

/// Where a runtime's hub writes its log.
pub(crate) fn path(run_dir: &Path) -> PathBuf {
    run_dir.join(FILE)
}

/// Starts logging to `run_dir`'s `hub.log`, for the rest of this process.
pub(crate) fn open(run_dir: &Path) {
    if let Ok(mut target) = target().lock() {
        *target = Some(path(run_dir));
    }
}

/// Appends one line, if this process keeps a log. Never fails: a log that
/// cannot be written must not take a create down with it.
pub(crate) fn line(text: impl AsRef<str>) {
    let Ok(target) = target().lock() else {
        return;
    };
    let Some(file) = target.as_ref() else {
        return;
    };
    write_line(file, text.as_ref());
}

fn write_line(file: &Path, text: &str) {
    if std::fs::metadata(file).is_ok_and(|metadata| metadata.len() >= KEEP) {
        let _ = std::fs::rename(file, file.with_extension("log.1"));
    }
    let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    else {
        return;
    };
    // One line per event, whatever the text holds.
    let text = text.replace(['\r', '\n'], " ");
    let _ = writeln!(
        out,
        "{} pid={} {text}",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"),
        std::process::id()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_one_line_with_the_time_and_pid_and_the_file_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        write_line(&file, "create x: pairmux new\nstill running");
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains(&format!("pid={}", std::process::id())));
        assert!(text.contains("create x: pairmux new still running"));

        let filler = "x".repeat(1024);
        for _ in 0..(KEEP / 1024 + 2) {
            write_line(&file, &filler);
        }
        assert!(std::fs::metadata(&file).unwrap().len() < KEEP);
        assert!(file.with_extension("log.1").is_file());
    }
}
