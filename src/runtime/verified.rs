//! Verify an executable's SHA-256 once, then trust it until the file changes,
//! and for a day at most.
//!
//! Every command used to hash the 90 MB executable up to five times before it
//! did anything (the front, the generation it dispatches to, and each of
//! them again while reading manifests). Now a digest is computed once and
//! remembered against the file's *stamp*: its size, last-write time, change
//! time and identity (volume serial and file index on Windows, plus its
//! creation time; device and inode on Unix). A later lookup that finds the
//! same path with the same stamp uses the remembered digest; any difference
//! in the stamp re-hashes the file and replaces the record.
//!
//! A record is trusted for [`TRUSTED_FOR`] after the hash that made it. The
//! first start after that hashes in full (about 55 ms for 80 MB, once a day)
//! and renews it, so damage that no stamp shows is found within a day by any
//! command, not only by `alc doctor`. A record dated after now - the clock
//! was moved back - is not trusted either.
//!
//! Where it is kept: `verified.json` inside the install's own `.alc`
//! directory, beside `active.json` and the generations it vouches for,
//! written atomically through the same create-new temporary file as the
//! other runtime metadata. Whoever can write that directory can already
//! rewrite `active.json` and publish a generation of their choosing, so the
//! record adds no trust that was not already there. An install whose `.alc`
//! cannot be written simply keeps hashing, as before. Within one process the
//! same file is never hashed twice for the same stamp, record or not.
//!
//! What this detects, compared with hashing on every run:
//! - Detected at once, as before: a file replaced by rename or
//!   delete-and-recreate (new identity), truncated or extended (size), or
//!   rewritten in place by any write (last-write time, and the change time:
//!   NTFS's `ChangeTime` on Windows, `st_ctime` on Unix). A tool that writes
//!   the file and then puts its last-write time back still moves the change
//!   time, which no ordinary tool sets: on Unix no unprivileged call can, and
//!   on Windows only a program calling `SetFileInformationByHandle` with an
//!   explicit change time does. Corruption, a partial copy, an installer or a
//!   package manager writing over the file are all of these.
//! - Detected within a day (the record's age) or by the next `alc doctor`,
//!   `alc update` or `--rollback`, which always hash in full and refresh the
//!   record: content that changes with no stamp change at all - media
//!   errors, or a program that sets every time back explicitly. Someone able
//!   to do that on purpose could equally rewrite the manifests beside the
//!   file, which no hash check stops.
//!
//! Where the stamp cannot stand for the content, nothing is remembered and
//! every lookup hashes in full, as every command did before this record
//! existed ([`backed`]). That is a stamp with no change time (FAT and exFAT
//! keep none, and a same-size rewrite within one tick of their write time
//! would go unseen), and on Windows any volume but local NTFS on a fixed
//! disk, the volumes `front::runs_as` trusts, for the same reason: elsewhere
//! (FAT and exFAT, whose file ids are directory-entry positions; ReFS, whose
//! 128-bit file ids the 64-bit index here may not tell apart; a network
//! share, whose ids and times are the server's) nothing shows the identity
//! and change time mean what they mean on NTFS. The volume is asked only when
//! a file has just been hashed, so a lookup that the record answers costs no
//! extra system call. On Unix the stamp is trusted wherever it has a change
//! time: the kernel moves `st_ctime` on every write through any file system
//! and no unprivileged call sets it, and `st_ino` is the identity the kernel
//! itself uses for the file while it is mounted.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{BINARY_LIMIT, METADATA_LIMIT, hex_digest, open_regular, read_optional};

const RECORD_FILE: &str = "verified.json";
/// 2: the stamp gained the change time on Windows, and each record the time
/// of its hash. 3: records are written only for stamps that can stand for
/// the content ([`backed`]); a schema-2 record may vouch for one that
/// cannot. A record of any other schema is no record: one full hash, then
/// it is written again in this one.
const RECORD_SCHEMA: u32 = 3;
/// A handful of executables per install: the front and recent generations.
const RECORD_LIMIT: usize = 16;
/// How long after its full hash a digest is trusted on its stamp alone.
pub(crate) const TRUSTED_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether a lookup may use a remembered digest.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// The per-command paths: trust a record whose stamp still matches.
    Cached,
    /// Publish, update, rollback and doctor: never trust the record; hash
    /// (at most once per process for one state of the file) and refresh it.
    Full,
}

/// What identifies one state of a file without reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stamp {
    pub(crate) size: u64,
    pub(crate) modified: u64,
    /// The change time: NTFS's `ChangeTime` on Windows (zero where the file
    /// system has none), `st_ctime` on Unix. Any write, and any change to the
    /// file's metadata, moves it.
    pub(crate) changed: u64,
    /// The creation time on Windows; zero on Unix, where the change time
    /// already covers what it adds.
    pub(crate) created: u64,
    pub(crate) volume: u64,
    pub(crate) index: u64,
}

impl Stamp {
    /// The same file (volume and index), not written since (size and write
    /// time). The name-derived creation time and the change time, which a
    /// rename moves, may differ.
    #[cfg(windows)]
    pub(crate) fn same_file_unchanged(&self, other: &Self) -> bool {
        self.volume == other.volume
            && self.index == other.index
            && self.size == other.size
            && self.modified == other.modified
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    path: PathBuf,
    stamp: Stamp,
    digest: String,
    /// When the digest was computed by hashing, in Unix seconds.
    hashed: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Records {
    schema: u32,
    records: Vec<Record>,
}

/// This process's own answers, so nothing is hashed twice in one run, and
/// whether each came from hashing here rather than from the record. A
/// process that lives for days (a hub) holds them to the same day as the
/// record.
static MEMO: Mutex<Vec<Remembered>> = Mutex::new(Vec::new());

struct Remembered {
    path: PathBuf,
    stamp: Stamp,
    digest: String,
    hashed_here: bool,
    /// When the digest was last computed by hashing, in Unix seconds.
    hashed_at: u64,
}

/// Every path this process hashed, so tests can count their own.
#[cfg(test)]
static HASHED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Now, in Unix seconds. A clock before 1970 reads as 0, which no record
/// written at a sane time is fresh against.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Whether a digest hashed at `hashed` may still be trusted at `now`: not
/// yet [`TRUSTED_FOR`] old, and not from the future.
fn fresh(hashed: u64, now: u64) -> bool {
    now.checked_sub(hashed)
        .is_some_and(|age| age < TRUSTED_FOR.as_secs())
}

/// The SHA-256 of `path`. `root`, the `.alc` directory the file belongs to,
/// is where its record is kept; `None` (a development build, a downloaded
/// payload) keeps only this process's memory of it.
pub(crate) fn digest(root: Option<&Path>, path: &Path, check: Check) -> Result<String> {
    Ok(lookup(root, path, check, now())?.0)
}

/// [`digest`], and the stamp of the very file that digest belongs to, read
/// from the same open handle.
#[cfg(windows)]
pub(crate) fn digest_and_stamp(
    root: Option<&Path>,
    path: &Path,
    check: Check,
) -> Result<(String, Stamp)> {
    lookup(root, path, check, now())
}

/// [`digest`] as of `now`, which tests move.
fn lookup(root: Option<&Path>, path: &Path, check: Check, now: u64) -> Result<(String, Stamp)> {
    let mut file = open_regular(path)?;
    let before = stamp(&file)?;
    ensure!(
        before.size <= BINARY_LIMIT,
        "executable {} is too large",
        path.display()
    );
    if let Some(digest) = remembered(path, &before, check == Check::Full, now) {
        return Ok((digest, before));
    }
    if check == Check::Cached
        && let Some((digest, hashed)) = root.and_then(|root| recorded(root, path, &before, now))
    {
        remember(path, &before, &digest, false, hashed);
        return Ok((digest, before));
    }
    let digest = hash(&mut file, path)?;
    // A file that changed while it was read has no single digest to keep,
    // and one whose stamp cannot stand for its content has none to trust.
    if stamp(&file)? == before && backed(&file, &before) {
        remember(path, &before, &digest, true, now);
        if let Some(root) = root {
            store(root, path, &before, &digest, now);
        }
    }
    Ok((digest, before))
}

/// The digest this process or the install's record already knows for the
/// file at `path` as it is now, without hashing it: `None` when only a hash
/// could say. For a caller that would rather not pay for a hash to find out.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn known_digest(root: &Path, path: &Path) -> Option<String> {
    let file = open_regular(path).ok()?;
    let stamp = stamp(&file).ok()?;
    let now = now();
    remembered(path, &stamp, false, now)
        .or_else(|| recorded(root, path, &stamp, now).map(|(digest, _)| digest))
}

/// Whether `stamp`, read from `file`, can stand for the file's content
/// between hashes: it has a change time, and the volume is one where the
/// identity and the change time are what they say (see the module notes).
/// Asked only after a hash, never on a lookup the record answers.
fn backed(file: &File, stamp: &Stamp) -> bool {
    stamp.changed != 0 && volume_backs(file)
}

/// Local NTFS on a fixed disk: the volumes `front::runs_as` trusts, asked
/// the same way.
#[cfg(windows)]
fn volume_backs(file: &File) -> bool {
    super::front::proof_holds_on(file)
}

#[cfg(unix)]
fn volume_backs(_file: &File) -> bool {
    true
}

/// The stamp of `path` as it is now, for a caller that already knows the
/// digest of exactly this file (it just hashed it under another name).
#[cfg(windows)]
pub(crate) fn stamp_of(path: &Path) -> Result<Stamp> {
    Ok(stamp(&open_regular(path)?)?)
}

/// The stamp of a file the caller already has open.
pub(crate) fn stamp_of_open(file: &File) -> Result<Stamp> {
    Ok(stamp(file)?)
}

/// Records a digest the caller established by hashing this same file, where
/// its stamp can stand for it ([`backed`]).
#[cfg(windows)]
pub(crate) fn adopt(root: &Path, path: &Path, stamp: &Stamp, digest: &str) {
    let Ok(file) = open_regular(path) else {
        return;
    };
    if !backed(&file, stamp) {
        return;
    }
    let now = now();
    remember(path, stamp, digest, true, now);
    store(root, path, stamp, digest, now);
}

fn hash(file: &mut File, path: &Path) -> Result<String> {
    #[cfg(test)]
    HASHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(path.to_owned());
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    let mut total = 0_u64;
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        total += size as u64;
        ensure!(
            total <= BINARY_LIMIT,
            "executable {} is too large",
            path.display()
        );
        digest.update(&buffer[..size]);
    }
    Ok(hex_digest(&digest.finalize()))
}

/// `hashed_here`: only an answer this process hashed itself will do.
fn remembered(path: &Path, stamp: &Stamp, hashed_here: bool, now: u64) -> Option<String> {
    let memo = MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    memo.iter()
        .find(|known| {
            known.path == path
                && known.stamp == *stamp
                && (known.hashed_here || !hashed_here)
                && fresh(known.hashed_at, now)
        })
        .map(|known| known.digest.clone())
}

fn remember(path: &Path, stamp: &Stamp, digest: &str, hashed_here: bool, hashed_at: u64) {
    let mut memo = MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    memo.retain(|known| known.path != path);
    memo.push(Remembered {
        path: path.to_owned(),
        stamp: stamp.clone(),
        digest: digest.to_owned(),
        hashed_here,
        hashed_at,
    });
}

fn load(root: &Path) -> Vec<Record> {
    // Unreadable, oversized or foreign content - an older alc's records
    // included - is no record at all: the answer is then to hash, which is
    // always safe.
    read_optional(&root.join(RECORD_FILE), METADATA_LIMIT)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Records>(&bytes).ok())
        .filter(|records| records.schema == RECORD_SCHEMA)
        .map(|records| records.records)
        .unwrap_or_default()
}

/// The recorded digest of this state of the file, and when it was hashed,
/// if that is recent enough to trust.
fn recorded(root: &Path, path: &Path, stamp: &Stamp, now: u64) -> Option<(String, u64)> {
    load(root)
        .into_iter()
        .find(|record| record.path == path && record.stamp == *stamp)
        .filter(|record| {
            record.stamp.changed != 0
                && super::valid_digest(&record.digest)
                && fresh(record.hashed, now)
        })
        .map(|record| (record.digest, record.hashed))
}

/// Best effort: a record that cannot be written costs a hash next time.
fn store(root: &Path, path: &Path, stamp: &Stamp, digest: &str, hashed: u64) {
    if super::require_directory(root).is_err() {
        return;
    }
    let mut records = load(root);
    if records.iter().any(|record| {
        record.path == path
            && record.stamp == *stamp
            && record.digest == digest
            && record.hashed == hashed
    }) {
        return;
    }
    records.retain(|record| record.path != path);
    records.push(Record {
        path: path.to_owned(),
        stamp: stamp.clone(),
        digest: digest.to_owned(),
        hashed,
    });
    let excess = records.len().saturating_sub(RECORD_LIMIT);
    records.drain(..excess);
    let Ok(bytes) = serde_json::to_vec_pretty(&Records {
        schema: RECORD_SCHEMA,
        records,
    }) else {
        return;
    };
    let _ = crate::config::atomic_write(&root.join(RECORD_FILE), &bytes, true);
}

/// Files (volume and index) whose stamp tests read as a file system without
/// a change time (FAT, exFAT) would give it.
#[cfg(test)]
static NO_CHANGE_TIME: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

fn stamp(file: &File) -> io::Result<Stamp> {
    #[allow(unused_mut)]
    let mut stamp = read_stamp(file)?;
    #[cfg(test)]
    if NO_CHANGE_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&(stamp.volume, stamp.index))
    {
        stamp.changed = 0;
    }
    Ok(stamp)
}

/// Two queries on the handle the caller already has open; no second open.
#[cfg(windows)]
fn read_stamp(file: &File) -> io::Result<Stamp> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    // SAFETY: all-zero BY_HANDLE_FILE_INFORMATION and FILE_BASIC_INFO are
    // valid values, the size passed is the buffer's own, and the handle
    // belongs to `file`, which outlives both calls.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let wide = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    Ok(Stamp {
        size: wide(info.nFileSizeHigh, info.nFileSizeLow),
        modified: wide(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
        changed: basic.ChangeTime as u64,
        created: wide(
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ),
        volume: u64::from(info.dwVolumeSerialNumber),
        index: wide(info.nFileIndexHigh, info.nFileIndexLow),
    })
}

#[cfg(unix)]
fn read_stamp(file: &File) -> io::Result<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    let nanos = |seconds: i64, nanos: i64| {
        (seconds as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(nanos as u64)
    };
    Ok(Stamp {
        size: metadata.size(),
        modified: nanos(metadata.mtime(), metadata.mtime_nsec()),
        changed: nanos(metadata.ctime(), metadata.ctime_nsec()),
        created: 0,
        volume: metadata.dev(),
        index: metadata.ino(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    /// The memo is process-wide and tests run in parallel, so each test uses
    /// its own paths and counts only the hashes of its own file.
    fn counted<T>(path: &Path, run: impl FnOnce() -> T) -> (T, usize) {
        let hashes = || {
            HASHED
                .lock()
                .unwrap()
                .iter()
                .filter(|hashed| *hashed == path)
                .count()
        };
        let before = hashes();
        let value = run();
        (value, hashes() - before)
    }

    fn forget(path: &Path) {
        MEMO.lock().unwrap().retain(|known| known.path != path);
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".alc");
        fs::create_dir(&root).unwrap();
        let file = fs::canonicalize(temp.path())
            .unwrap()
            .join("alc-test-binary");
        fs::write(&file, b"first content").unwrap();
        (temp, root, file)
    }

    #[test]
    fn hashes_once_per_process_and_once_per_install_until_the_file_changes() {
        let (_temp, root, file) = setup();
        let expected = crate::runtime::bytes_digest(b"first content");

        let (first, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!((first.as_str(), hashes), (expected.as_str(), 1));
        // The same process: remembered.
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(hashes, 0);
        // A new process (no memo): the install's record.
        forget(&file);
        let (again, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!((again.as_str(), hashes), (expected.as_str(), 0));
        assert!(root.join(RECORD_FILE).is_file());

        // Rewritten in place, same size: the write time moves, so it re-hashes.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&file, b"other content").unwrap();
        forget(&file);
        let (changed, hashes) =
            counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(changed, crate::runtime::bytes_digest(b"other content"));
        assert_eq!(hashes, 1);

        // Replaced by a rename: a new identity, even with the old times.
        let replacement = file.with_file_name("replacement");
        fs::write(&replacement, b"first content").unwrap();
        fs::rename(&replacement, &file).unwrap();
        forget(&file);
        let (replaced, hashes) =
            counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!((replaced.as_str(), hashes), (expected.as_str(), 1));

        // Full ignores the record, but not its own hash of the same state.
        forget(&file);
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(hashes, 0);
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Full).unwrap());
        assert_eq!(hashes, 1);
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Full).unwrap());
        assert_eq!(hashes, 0);
    }

    /// A tool that rewrites a file in place, same size, and then puts its
    /// write time back: the change time still moved (NTFS `ChangeTime`,
    /// Unix `st_ctime`), so the next start hashes it.
    #[test]
    fn a_rewrite_that_restores_size_and_write_time_is_caught_by_the_change_time() {
        let (_temp, root, file) = setup();
        digest(Some(&root), &file, Check::Cached).unwrap();
        let modified: SystemTime = fs::metadata(&file).unwrap().modified().unwrap();
        let before = stamp(&open_regular(&file).unwrap()).unwrap();
        // Change-time resolution is coarse on some file systems.
        std::thread::sleep(Duration::from_millis(50));
        fs::write(&file, b"faked content").unwrap();
        let handle = fs::OpenOptions::new().write(true).open(&file).unwrap();
        handle.set_modified(modified).unwrap();
        drop(handle);
        let after = stamp(&open_regular(&file).unwrap()).unwrap();
        assert_eq!((after.size, after.modified), (before.size, before.modified));
        assert_ne!(after.changed, before.changed);
        forget(&file);
        let (value, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(value, crate::runtime::bytes_digest(b"faked content"));
        assert_eq!(hashes, 1);
    }

    /// The limit that is left: content that changed with no stamp change at
    /// all (a media error, a program that sets every time back) - shown here
    /// by a record that vouches for the new stamp with the old digest - is
    /// trusted until the next full hash, which `alc doctor`, update and
    /// rollback perform and which corrects the record for every later
    /// cached lookup; and for a day at most (below).
    #[test]
    fn damage_no_stamp_shows_waits_for_the_next_full_hash() {
        let (_temp, root, file) = setup();
        let original = digest(Some(&root), &file, Check::Cached).unwrap();
        fs::write(&file, b"faked content").unwrap();
        let current = stamp(&open_regular(&file).unwrap()).unwrap();
        write_records(&root, vec![record(&file, current, &original, now())]);
        forget(&file);
        assert_eq!(digest(Some(&root), &file, Check::Cached).unwrap(), original);
        let actual = crate::runtime::bytes_digest(b"faked content");
        assert_eq!(digest(Some(&root), &file, Check::Full).unwrap(), actual);
        forget(&file);
        assert_eq!(digest(Some(&root), &file, Check::Cached).unwrap(), actual);
    }

    /// A file system that keeps no change time (FAT, exFAT) cannot show a
    /// same-size rewrite within one tick of its write time, so its stamp
    /// stands for nothing: no memory, no record, a full hash on every
    /// lookup - as every command did before the record existed.
    #[test]
    fn a_stamp_without_a_change_time_is_never_trusted() {
        let (_temp, root, file) = setup();
        let expected = crate::runtime::bytes_digest(b"first content");
        let real = stamp(&open_regular(&file).unwrap()).unwrap();
        let id = (real.volume, real.index);
        NO_CHANGE_TIME.lock().unwrap().push(id);
        let current = stamp(&open_regular(&file).unwrap()).unwrap();
        assert_eq!(current.changed, 0);
        for _ in 0..3 {
            let (value, hashes) =
                counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
            assert_eq!((value.as_str(), hashes), (expected.as_str(), 1));
        }
        assert!(!root.join(RECORD_FILE).exists(), "nothing was recorded");
        assert!(known_digest(&root, &file).is_none());
        // A record that vouches for such a stamp anyway (an older alc wrote
        // it) is not taken either.
        let wrong = crate::runtime::bytes_digest(b"other content");
        write_records(&root, vec![record(&file, current, &wrong, now())]);
        let (value, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!((value.as_str(), hashes), (expected.as_str(), 1));

        // The same file with its change time: hashed once, then trusted.
        NO_CHANGE_TIME.lock().unwrap().retain(|other| *other != id);
        forget(&file);
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(hashes, 1);
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(hashes, 0);
    }

    fn record(path: &Path, stamp: Stamp, digest: &str, hashed: u64) -> Record {
        Record {
            path: path.to_owned(),
            stamp,
            digest: digest.to_owned(),
            hashed,
        }
    }

    fn write_records(root: &Path, records: Vec<Record>) {
        let records = Records {
            schema: RECORD_SCHEMA,
            records,
        };
        fs::write(
            root.join(RECORD_FILE),
            serde_json::to_vec(&records).unwrap(),
        )
        .unwrap();
    }

    fn hashed_at(root: &Path, path: &Path) -> Option<u64> {
        load(root)
            .into_iter()
            .find(|record| record.path == path)
            .map(|record| record.hashed)
    }

    const DAY: u64 = 24 * 60 * 60;

    /// A record trusted on its stamp for a day after its hash, then hashed
    /// once in full and renewed - with the clock moved, not waited for.
    #[test]
    fn a_record_expires_a_day_after_its_hash_and_is_renewed() {
        let (_temp, root, file) = setup();
        let start = now();
        let ((digest, _), hashes) = counted(&file, || {
            lookup(Some(&root), &file, Check::Cached, start).unwrap()
        });
        assert_eq!(hashes, 1);
        assert_eq!(hashed_at(&root, &file), Some(start));

        // A new process an hour before the day is up: the record.
        forget(&file);
        let almost = start + DAY - 1;
        let (_, hashes) = counted(&file, || {
            lookup(Some(&root), &file, Check::Cached, almost).unwrap()
        });
        assert_eq!(hashes, 0);
        // The same process at the day: its own memory has expired too.
        let expired = start + DAY;
        let ((again, _), hashes) = counted(&file, || {
            lookup(Some(&root), &file, Check::Cached, expired).unwrap()
        });
        assert_eq!((again.as_str(), hashes), (digest.as_str(), 1));
        assert_eq!(hashed_at(&root, &file), Some(expired), "renewed");

        // A new process after the renewal: trusted for another day.
        forget(&file);
        let (_, hashes) = counted(&file, || {
            lookup(Some(&root), &file, Check::Cached, expired + DAY - 1).unwrap()
        });
        assert_eq!(hashes, 0);
    }

    /// A record dated after now - the clock was moved back since - says
    /// nothing about how long ago the file was hashed.
    #[test]
    fn a_record_from_the_future_is_not_trusted() {
        let (_temp, root, file) = setup();
        let start = now();
        let (digest, _) = lookup(Some(&root), &file, Check::Cached, start).unwrap();
        let current = stamp(&open_regular(&file).unwrap()).unwrap();
        write_records(&root, vec![record(&file, current, &digest, start + 3600)]);
        forget(&file);
        let (_, hashes) = counted(&file, || {
            lookup(Some(&root), &file, Check::Cached, start).unwrap()
        });
        assert_eq!(hashes, 1);
        assert_eq!(hashed_at(&root, &file), Some(start), "rewritten as of now");
    }

    #[test]
    fn a_damaged_foreign_or_older_record_is_no_record() {
        let (_temp, root, file) = setup();
        let current = stamp(&open_regular(&file).unwrap()).unwrap();
        let expected = crate::runtime::bytes_digest(b"first content");
        // The format before this one: no hash time, and no change time.
        let older = serde_json::json!({
            "schema": 1,
            "records": [{
                "path": file,
                "stamp": {
                    "size": current.size, "modified": current.modified,
                    "changed": current.created, "volume": current.volume,
                    "index": current.index,
                },
                "digest": expected,
            }],
        });
        for content in [
            b"not json".to_vec(),
            br#"{"schema":4,"records":[]}"#.to_vec(),
            serde_json::to_vec(&older).unwrap(),
        ] {
            fs::write(root.join(RECORD_FILE), content).unwrap();
            forget(&file);
            let (value, hashes) =
                counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
            assert_eq!(value, expected);
            assert_eq!(hashes, 1);
            // And it is written again in the current format.
            assert!(hashed_at(&root, &file).is_some());
        }
        // A record that names a digest which is not one is ignored too.
        write_records(&root, vec![record(&file, current, "not-a-digest", now())]);
        forget(&file);
        let (_, hashes) = counted(&file, || digest(Some(&root), &file, Check::Cached).unwrap());
        assert_eq!(hashes, 1);
    }
}
