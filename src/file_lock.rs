//! Small, process-safe advisory locks. The lock file is deliberately never
//! removed: unlinking it would let a new caller lock a different inode while
//! another caller still owns the old one.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const RETRY_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug)]
pub struct FileLock {
    file: File,
    /// Whether this process wrote itself into the file as its holder.
    recorded: bool,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_timeout(path, DEFAULT_TIMEOUT)
    }

    pub fn acquire_timeout(path: &Path, timeout: Duration) -> Result<Self> {
        let (file, path) = open(path)?;
        let started = Instant::now();
        loop {
            match try_lock(&file) {
                Ok(true) => {
                    return Ok(Self {
                        file,
                        recorded: false,
                    });
                }
                Ok(false) if started.elapsed() < timeout => {
                    thread::sleep(RETRY_INTERVAL.min(timeout.saturating_sub(started.elapsed())));
                }
                Ok(false) => return Err(LockTimeout { path, holder: None }.into()),
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not lock {}", path.display()));
                }
            }
        }
    }

    /// Takes the lock, waiting for as long as whoever holds it is alive
    /// (`crate::wait`), and records this process as its holder for the next
    /// one to wait on.
    ///
    /// The holder's pid and start time (`crate::wait::ProcessId`) are
    /// written after the first byte, which is the byte that is locked:
    /// Windows locks are mandatory, and a reader could not read through it.
    /// Older alc ignores what a lock file holds. A holder that recorded
    /// nothing, or only a pid - an older alc, one in the instant between
    /// taking the lock and writing, or a crashed holder's record still there
    /// under a holder that writes none - is waited on for `unproven`, as long
    /// as this always waited: a pid alone is never taken for a live holder,
    /// since the system may have given it to another process. `note` hears
    /// the holder's pid, once, when the wait has gone on long enough to
    /// explain.
    pub fn acquire_while_holder_lives(
        path: &Path,
        unproven: Duration,
        note: impl FnMut(Option<u32>),
    ) -> Result<Self> {
        Self::acquire_with(
            path,
            crate::wait::Patience::new(unproven, RETRY_INTERVAL),
            note,
        )
    }

    fn acquire_with(
        path: &Path,
        patience: crate::wait::Patience,
        mut note: impl FnMut(Option<u32>),
    ) -> Result<Self> {
        let (file, path) = open(path)?;
        let holder = std::cell::Cell::new(None);
        let taken = patience.wait(
            || {
                try_lock(&file)
                    .with_context(|| format!("could not lock {}", path.display()))
                    .map(|locked| locked.then_some(()))
            },
            || {
                holder.set(read_holder(&file));
                match holder.get().map(|holder| holder.look()) {
                    Some(crate::wait::Worker::Alive) => crate::wait::Worker::Alive,
                    // A dead holder cannot be holding an OS lock: the record
                    // is a past holder's, and the present one has not said
                    // yet. Nor can a pid alone say who holds it.
                    _ => crate::wait::Worker::Unknown,
                }
            },
            || note(holder.get().map(|holder| holder.pid)),
        )?;
        match taken {
            Ok(()) => {
                let recorded = write_holder(&file).is_ok();
                Ok(Self { file, recorded })
            }
            Err(_) => Err(LockTimeout {
                path,
                holder: holder.get(),
            }
            .into()),
        }
    }

    /// Records this process as the holder of a lock taken without one, at
    /// the moment the holder wants to be known: the background bridge, once
    /// it is serving. Best effort, like every holder record.
    pub fn record_holder(&mut self) {
        if write_holder(&self.file).is_ok() {
            self.recorded = true;
        }
    }
}

/// The holder a lock file names, read without taking the lock or creating
/// the file. `None` when there is no file or no whole record.
pub fn holder_of(path: &Path) -> Option<crate::wait::ProcessId> {
    read_holder(&File::open(path).ok()?)
}

/// Opens (creating) the lock file, refusing one that is not a plain file.
fn open(path: &Path) -> Result<(File, PathBuf)> {
    {
        let parent = path.parent().context("lock path has no parent directory")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create lock directory {}", parent.display()))?;
        // Resolve the directory, not the leaf: a planted lock-file symlink is
        // rejected rather than followed to an unrelated lock.
        let parent = fs::canonicalize(parent)?;
        let name = path.file_name().context("lock path has no file name")?;
        let path = parent.join(name);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options
            .open(&path)
            .with_context(|| format!("could not open lock {}", path.display()))?;
        ensure!(
            file.metadata()?.is_file(),
            "lock is not a regular file: {}",
            path.display()
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            ensure!(
                file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "lock is a reparse point: {}",
                path.display()
            );
        }
        Ok((file, path))
    }
}

/// Where a holder's pid starts in the lock file: past the locked byte.
const HOLDER_AT: u64 = 1;

/// Records this process as the lock's holder: `pid <n> started <t>` and a
/// newline, so a reader can tell a whole record from one caught half
/// written. Where the start time cannot be read, `pid <n>` alone, which
/// readers treat as no evidence.
fn write_holder(file: &File) -> io::Result<()> {
    let own = crate::wait::ProcessId::current();
    let record = match own.started {
        Some(started) => format!("pid {} started {started}\n", own.pid),
        None => format!("pid {}\n", own.pid),
    };
    file.set_len(HOLDER_AT)?;
    write_at(file, record.as_bytes(), HOLDER_AT)
}

/// The holder the lock file names, if it names one whole: an older alc's
/// `pid <n>` gives a pid with no start time, and a record caught half
/// written (no newline yet) gives nothing.
fn read_holder(file: &File) -> Option<crate::wait::ProcessId> {
    let mut buffer = [0_u8; 64];
    let read = read_at(file, &mut buffer, HOLDER_AT).ok()?;
    parse_holder(std::str::from_utf8(&buffer[..read]).ok()?)
}

/// Also the format of other marks that name a process the same way.
pub(crate) fn parse_holder(text: &str) -> Option<crate::wait::ProcessId> {
    let line = text.strip_suffix('\n')?;
    let rest = line.strip_prefix("pid ")?;
    let (pid, started) = match rest.split_once(" started ") {
        Some((pid, started)) => (pid, Some(started.parse().ok()?)),
        None => (rest, None),
    };
    Some(crate::wait::ProcessId {
        pid: pid.parse().ok()?,
        started,
    })
}

#[cfg(unix)]
fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

#[cfg(windows)]
fn write_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = std::os::windows::fs::FileExt::seek_write(file, bytes, offset)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, offset)
}

#[cfg(windows)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, offset)
}

/// The one `acquire_timeout` failure that means another holder still has
/// the lock. Callers that report "busy, try again" tell it from every other
/// failure (a directory that cannot be created, a planted link) with
/// `error.is::<LockTimeout>()`.
#[derive(Debug)]
pub struct LockTimeout {
    path: PathBuf,
    /// The holder the lock file named when the wait ended, if it named one.
    holder: Option<crate::wait::ProcessId>,
}

impl std::fmt::Display for LockTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "timed out waiting for lock {}",
            self.path.display()
        )?;
        match self.holder {
            Some(holder) if holder.alive() => write!(
                formatter,
                " (held by pid {}, which is still running)",
                holder.pid
            ),
            _ => Ok(()),
        }
    }
}

impl std::error::Error for LockTimeout {}

impl Drop for FileLock {
    fn drop(&mut self) {
        // The record goes first, while the lock is still held, so the next
        // waiter does not take this process for the holder after it.
        if self.recorded {
            let _ = self.file.set_len(0);
        }
        // Closing the file also releases the OS lock, even after a crash.
        let _ = unlock(&self.file);
    }
}

/// Resolve aliases before choosing a sidecar lock. Works without creating a
/// missing leaf or parent, so it is also safe in read-only planning paths.
pub fn canonical_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    canonical_missing(&absolute)
}

fn canonical_missing(path: &Path) -> Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Do not silently treat a dangling symlink as a missing file.
            if fs::symlink_metadata(path).is_ok() {
                bail!("cannot resolve {}", path.display());
            }
            let parent = path.parent().context("path has no existing ancestor")?;
            let parent = canonical_missing(parent)?;
            match path.components().next_back() {
                Some(Component::Normal(name)) => Ok(parent.join(name)),
                Some(Component::ParentDir) => Ok(parent.parent().unwrap_or(&parent).to_path_buf()),
                Some(Component::CurDir) => Ok(parent),
                _ => bail!("invalid path {}", path.display()),
            }
        }
        Err(error) => Err(error).with_context(|| format!("could not resolve {}", path.display())),
    }
}

/// Lock the canonical file's sidecar, not the data file itself. Atomic data
/// replacement therefore does not replace the inode on which callers lock.
pub fn lock_for(path: &Path) -> Result<FileLock> {
    let canonical = canonical_path(path)?;
    let name = canonical
        .file_name()
        .context("data path has no file name")?;
    let mut lock_name = name.to_os_string();
    lock_name.push(".lock");
    FileLock::acquire(&canonical.with_file_name(lock_name))
}

#[cfg(unix)]
fn try_lock(file: &File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor belongs to `file` and remains open for the call.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    ) {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(unix)]
fn unlock(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor belongs to `file` and remains open for the call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn try_lock(file: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::LockFile;
    // LockFile is nonblocking and needs no OVERLAPPED/extra Windows features.
    // SAFETY: the handle belongs to `file`; locking a single byte is valid even
    // for an empty file and does not change its contents.
    if unsafe { LockFile(file.as_raw_handle(), 0, 0, 1, 0) } != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(windows)]
fn unlock(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::UnlockFile;
    // SAFETY: this is the same live handle/range used by try_lock.
    if unsafe { UnlockFile(file.as_raw_handle(), 0, 0, 1, 0) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_contention_is_bounded_and_drop_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transaction.lock");
        let first = FileLock::acquire(&path).unwrap();
        let error = FileLock::acquire_timeout(&path, Duration::from_millis(30)).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(error.is::<LockTimeout>());
        drop(first);
        FileLock::acquire_timeout(&path, Duration::ZERO).unwrap();
        assert!(path.is_file());
    }

    fn quick(unproven_ms: u64, ceiling_ms: u64) -> crate::wait::Patience {
        crate::wait::Patience {
            unproven: Duration::from_millis(unproven_ms),
            ceiling: Duration::from_millis(ceiling_ms),
            note_after: Duration::from_millis(20),
            look: Duration::from_millis(5),
            poll: Duration::from_millis(2),
        }
    }

    /// Four `alc hub start` at once on a machine where one process start
    /// takes seconds: the starter holding the lock was still copying alc
    /// and starting the hub when the others' ten seconds ran out.
    #[test]
    fn a_lock_whose_holder_is_alive_is_waited_for_past_the_old_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.start.lock");
        let first = FileLock::acquire_while_holder_lives(&path, Duration::ZERO, |_| {}).unwrap();
        let file = File::open(&path).unwrap();
        assert_eq!(read_holder(&file), Some(crate::wait::ProcessId::current()));
        assert_eq!(holder_of(&path), Some(crate::wait::ProcessId::current()));
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(900));
            drop(first);
        });
        let noted = std::cell::Cell::new(None);
        let started = Instant::now();
        // `unproven` is 300 ms and the lock is held for 900: a fixed timeout
        // that short would have failed. It is not shorter because a release
        // clears the holder's record and then unlocks, and a waiter looking
        // between the two sees a held lock that nobody claims. `unproven` is
        // how long that may last; with 50 ms this test failed on a busy
        // machine, where the release was held up for longer than that.
        let second =
            FileLock::acquire_with(&path, quick(300, 10_000), |holder| noted.set(holder)).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(800));
        assert_eq!(noted.get(), Some(std::process::id()));
        releaser.join().unwrap();
        drop(second);
        // Given up with the lock: the next waiter is not told of a holder.
        assert_eq!(read_holder(&file), None);
    }

    #[test]
    fn a_holder_that_recorded_nothing_is_waited_on_for_the_old_timeout() {
        // An older alc, which takes the lock without saying who it is.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.start.lock");
        let _older = FileLock::acquire_timeout(&path, Duration::ZERO).unwrap();
        let started = Instant::now();
        let error = FileLock::acquire_with(&path, quick(80, 10_000), |_| {}).unwrap_err();
        assert!(error.is::<LockTimeout>(), "{error:#}");
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(80) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
    }

    /// A holder that crashed left its record; the lock is now held by one
    /// that writes none (an older alc, or a plain `acquire`), and the dead
    /// holder's pid has been given to a live process - here this one, with
    /// a start time that is not its own. Waited on for the old timeout, not
    /// the ceiling.
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_dead_holders_record_naming_a_reused_pid_is_not_waited_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.start.lock");
        let own = crate::wait::ProcessId::current();
        {
            let (file, _) = open(&path).unwrap();
            let record = format!("pid {} started {}\n", own.pid, own.started.unwrap() + 1);
            write_at(&file, record.as_bytes(), HOLDER_AT).unwrap();
        }
        let reused = holder_of(&path).unwrap();
        assert_eq!(reused.pid, std::process::id());
        assert_eq!(reused.look(), crate::wait::Worker::Gone);
        let _holder = FileLock::acquire_timeout(&path, Duration::ZERO).unwrap();
        let started = Instant::now();
        let error = FileLock::acquire_with(&path, quick(80, 60_000), |_| {}).unwrap_err();
        assert!(error.is::<LockTimeout>(), "{error:#}");
        assert!(!error.to_string().contains("still running"), "{error}");
        // Far short of the minute a live holder would be waited on.
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn holder_records_old_whole_and_half_written() {
        let pid = |text: &str| parse_holder(text).map(|holder| (holder.pid, holder.started));
        assert_eq!(pid("pid 42\n"), Some((42, None)), "an older alc's");
        assert_eq!(pid("pid 42 started 7\n"), Some((42, Some(7))));
        // Caught half written: no newline yet, or a start time cut off.
        for text in [
            "pid 42",
            "pid 42 started 7",
            "pid 42 started \n",
            "pid 42 sta\n",
            "",
            "pid ",
        ] {
            assert_eq!(pid(text), None, "{text:?}");
        }
        // A whole record with no start time is no evidence either way.
        assert_eq!(
            crate::wait::ProcessId::unproven(std::process::id()).look(),
            crate::wait::Worker::Unknown
        );
    }

    #[test]
    fn a_live_holder_that_never_lets_go_is_given_up_on_at_the_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.start.lock");
        let _stuck = FileLock::acquire_while_holder_lives(&path, Duration::ZERO, |_| {}).unwrap();
        let error = FileLock::acquire_with(&path, quick(20, 150), |_| {}).unwrap_err();
        assert!(error.is::<LockTimeout>());
        assert!(
            error.to_string().contains(&format!(
                "held by pid {}, which is still running",
                std::process::id()
            )),
            "{error}"
        );
    }

    #[test]
    fn a_free_lock_is_taken_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let lock = FileLock::acquire_while_holder_lives(
            &dir.path().join("x.lock"),
            Duration::from_secs(10),
            |_| panic!("nothing to explain"),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(lock);
    }

    #[test]
    fn only_contention_is_a_lock_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-file");
        fs::write(&file, b"").unwrap();
        // The lock's directory would have to be created under a regular file.
        let error = FileLock::acquire_timeout(&file.join("x.lock"), Duration::ZERO).unwrap_err();
        assert!(!error.is::<LockTimeout>(), "{error:#}");
    }

    #[test]
    fn canonical_planning_does_not_create_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-created/credentials.json");
        let resolved = canonical_path(&path).unwrap();
        assert!(resolved.is_absolute());
        assert!(!path.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn data_aliases_share_one_sidecar_lock() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("auth.json");
        let alias = dir.path().join("alias.json");
        fs::write(&data, b"{}").unwrap();
        symlink(&data, &alias).unwrap();
        assert_eq!(
            canonical_path(&data).unwrap(),
            canonical_path(&alias).unwrap()
        );
        let first = lock_for(&alias).unwrap();
        assert!(
            FileLock::acquire_timeout(&data.with_file_name("auth.json.lock"), Duration::ZERO)
                .is_err()
        );
        drop(first);
    }

    #[cfg(unix)]
    #[test]
    fn planted_lock_symlinks_are_rejected() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        fs::write(&victim, b"unchanged").unwrap();
        let lock = dir.path().join("lock");
        symlink(&victim, &lock).unwrap();
        assert!(FileLock::acquire(&lock).is_err());
        assert_eq!(fs::read(victim).unwrap(), b"unchanged");
    }
}
