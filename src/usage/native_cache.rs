//! A metadata-only parse cache for the native history readers.
//!
//! Reading every Claude transcript and Codex rollout on each `alc usage` run
//! costs minutes once the histories reach tens of gigabytes, although almost
//! all of those files are append-only and unchanged since the last run. This
//! module remembers, per file, what the reader extracted from it: the usage
//! metadata the report is built from (timestamps, IDs, model names, token
//! counters) and the reader's coverage counters. It never stores prompt,
//! response, tool or message content, never the raw rows, and never the
//! SHA-256 row hashes the Codex reader uses for copy detection: those stay in
//! memory, and a session seen in more than one file is re-read to recompute
//! them.
//!
//! A file is reused when its identity, size and modification time match what
//! was recorded, as discovery finds them without opening the file. A file
//! that only grew is read from the last complete line after checking, on the
//! open file, that it is the same file system object that was read before
//! ([`FileId`]: a file deleted and written again under the same name is not,
//! even where it keeps the old one's creation time or inode number) and that
//! every byte before that offset is what was parsed: a SipHash-1-3 of them,
//! worked out while they were parsed and checked again on resume (128 bits
//! under a random key kept in the cache, so the stored value is not a
//! content fingerprint usable outside this cache). Anything else is read
//! again in full. The one change this cannot see is a file rewritten in place
//! with its size and modification time put back as they were: such a file is
//! never opened, as an unchanged one is not.
//!
//! The readers themselves stay read-only: this module is handed an in-memory
//! cache by the caller, and only the caller persists it, atomically and under
//! a lock, in alc's own cache location (`cache_path`: the platform's local
//! cache directory for the default configuration directory, inside any other
//! one). Nothing is migrated from anywhere else: no released alc had this
//! cache, and one written by another build would not be read anyway.
//!
//! Each build of alc ([`BUILD`]) has a cache file of its own, named for it
//! (`file_name`), and never reads, overwrites or removes another build's
//! while that one may still be in use: a hub outlives `alc update` by days,
//! and the old hub and the new command line would otherwise destroy each
//! other's cache on every run. Another build's file goes only once it has not
//! been written for [`OTHER_BUILD_UNUSED`], or when more than
//! [`OTHER_BUILDS_KEPT`] other builds' files are there (the oldest first).
//!
//! An entry for a file no run has looked at for [`ENTRY_UNUSED_DAYS`] days -
//! a one-off `--claude-dir`, a root since deleted, a file named on its own -
//! is dropped the next time the cache is saved. A run marks the entries it
//! used with the day; that alone makes a run save at most once a day.
//!
//! A cache file that is missing, truncated, corrupt or not this build's own
//! is ignored and rebuilt.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::hash::Hasher as _;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use siphasher::sip128::{Hasher128, SipHasher13};

use super::records::{Fragment, Seen, Source, SourceDiagnostics, read_lines_from, read_lines_seen};

const MAGIC: &[u8; 8] = b"ALCUSAGE";
/// Bump whenever what a reader extracts, or how it is encoded, changes.
pub(crate) const FORMAT_VERSION: u32 = 3;
/// This build of alc: its version and a hash of every source file, the lock
/// file and the build script (`build.rs`). Every cache of usage data names
/// the build that wrote it and is used by that build only, so a change to a
/// reader, the merge, pricing or a dependency between two builds of one
/// version is never answered from what the other one worked out.
pub(crate) const BUILD: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("ALC_BUILD_ID"));
/// A temp file older than this was left by a run that was killed while it
/// wrote; a write in progress is far younger.
const LEFTOVER_AGE: Duration = Duration::from_secs(3600);
/// Another build's parse cache not written for this long is taken to be one
/// no running alc uses any more. A build in use rewrites its cache on the
/// first run of each day that reads it (the entries' last-used day), and
/// whenever a history file changed, so a live hub of an older build keeps its
/// file; one that has read nothing for two weeks reads its histories once
/// more in full if its file is gone.
const OTHER_BUILD_UNUSED: Duration = Duration::from_secs(14 * 24 * 3600);
/// At most this many other builds' parse caches per source are kept, however
/// recently written: the newest.
const OTHER_BUILDS_KEPT: usize = 3;
/// An entry not used by any run for more than this many days is dropped when
/// the cache is next saved.
const ENTRY_UNUSED_DAYS: u64 = 30;
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const READ_BUFFER: usize = 256 * 1024;

pub(crate) const DISAPPEARED: &str = "a native history file disappeared or became a symlink";
pub(crate) const INCOMPLETE: &str = "a native history file could not be completely read";
pub(crate) const OVERSIZED: &str = "oversized native JSONL rows were skipped";

/// Where one source's cache lives.
///
/// For alc's default configuration directory, the platform's local cache
/// directory (`config::local_cache_dir_with`): tens of megabytes of derived
/// data have no business in a Windows profile that roams with the user, and
/// a cache directory is where such data is expected to be found and cleared.
/// For any other configuration directory - `--config-dir` or `ALC_CONFIG_DIR`
/// naming one, as tests and throwaway hubs do - inside it as before, so a
/// separate configuration keeps a separate cache. A hub is started with
/// `--config-dir` spelling out the default directory, and is treated as the
/// default: what decides is which directory, not how it was named.
#[cfg(test)]
pub(crate) fn cache_path(config_dir: &Path, source: Source) -> PathBuf {
    cache_path_with(config_dir, source, &|name| std::env::var_os(name))
}

/// `cache_path`, reading the environment from `env`.
fn cache_path_with(
    config_dir: &Path,
    source: Source,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> PathBuf {
    cache_dir_with(config_dir, env).join(file_name(source))
}

/// The directory `cache_path` puts its files in, for other caches of usage
/// data that follow the same rule (`query::kept`).
pub(crate) fn cache_dir(config_dir: &Path) -> PathBuf {
    cache_dir_with(config_dir, &|name| std::env::var_os(name))
}

fn cache_dir_with(config_dir: &Path, env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    let dir = crate::config::default_config_dir_with(env)
        .ok()
        .filter(|default| same_dir(default, config_dir))
        .and_then(|_| crate::config::local_cache_dir_with(env))
        .unwrap_or_else(|| config_dir.to_owned());
    dir.join("cache")
}

/// This build's parse cache for `source`: the format version and a short
/// hash of [`BUILD`] are in the name, so builds never share a file.
fn file_name(source: Source) -> String {
    format!(
        "usage-{}.v{FORMAT_VERSION}.{}.bin",
        source.as_str(),
        build_tag()
    )
}

/// The first 64 bits of a SHA-256 of [`BUILD`], in hex: a name for this
/// build that is safe in a file name on every platform.
fn build_tag() -> String {
    Sha256::digest(BUILD.as_bytes())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether `name` is a parse cache of `source` - this build's or another's.
fn is_parse_cache(name: &str, source: Source) -> bool {
    name.starts_with(&format!("usage-{}.v", source.as_str())) && name.ends_with(".bin")
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (fs::canonicalize(a), fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

pub(crate) fn lock_path(cache: &Path) -> PathBuf {
    let mut name = cache.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    cache.with_file_name(name)
}

/// Where `source`'s parse cache for `config_dir` is (`cache_path`).
pub(crate) fn path_of(config_dir: &Path, source: Source) -> PathBuf {
    cache_path_with(config_dir, source, &|name| std::env::var_os(name))
}

/// The repair count of `source`'s cache under `config_dir`: raised by every
/// `--no-cache` run that rewrites it, 0 where there is none (or one of
/// another build). What was worked out from the cache before a repair is
/// never saved after it: not the parse cache (`SourceCache::save`), not a
/// kept result (`query::kept`, which reads this only when it saves).
pub(crate) fn epoch(config_dir: &Path, source: Source) -> u64 {
    header_epoch(&path_of(config_dir, source)).unwrap_or(0)
}

/// The repair count a cache file's header names, if it is a cache of this
/// format and build. Reads the header only.
fn header_epoch(path: &Path) -> Option<u64> {
    let mut head = Vec::with_capacity(256);
    File::open(path)
        .ok()?
        .take(256)
        .read_to_end(&mut head)
        .ok()?;
    let mut cursor = Cursor {
        bytes: &head,
        at: 0,
    };
    (cursor.take(MAGIC.len())? == MAGIC
        && cursor.u64()? == u64::from(FORMAT_VERSION)
        && cursor.bytes()? == BUILD.as_bytes())
    .then_some(())?;
    cursor.u64()
}

/// Removes, from the usage cache directory `dir`, what runs killed while
/// they wrote left behind - temp files (`.usage-…tmp`, up to the size of a
/// whole cache) older than an hour - and other builds' parse caches no alc
/// uses any more: not written for [`OTHER_BUILD_UNUSED`], or past the newest
/// [`OTHER_BUILDS_KEPT`] of a source. Another build's cache that is still
/// written to - an older hub's, after `alc update` - stays, byte for byte.
/// Best effort; called by whoever saves a cache there, under that cache's
/// lock.
pub(crate) fn remove_leftovers(dir: &Path) {
    remove_leftovers_at(dir, std::time::SystemTime::now());
}

fn remove_leftovers_at(dir: &Path, now: std::time::SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let age = |entry: &fs::DirEntry| {
        entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .map(|modified| now.duration_since(modified).unwrap_or(Duration::ZERO))
    };
    let current = [file_name(Source::Claude), file_name(Source::Codex)];
    // Other builds' parse caches, per source: (age, path).
    let mut others: [Vec<(Duration, PathBuf)>; 2] = [Vec::new(), Vec::new()];
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(".usage-") && name.ends_with(".tmp") {
            if age(&entry).is_some_and(|age| age > LEFTOVER_AGE) {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        if current.iter().any(|current| current == name) {
            continue;
        }
        for (at, source) in [Source::Claude, Source::Codex].into_iter().enumerate() {
            if is_parse_cache(name, source) {
                // Unknown age: as good as new, never removed for its age.
                others[at].push((age(&entry).unwrap_or(Duration::ZERO), entry.path()));
            }
        }
    }
    for mut caches in others {
        caches.sort_by_key(|(age, _)| *age);
        for (index, (age, path)) in caches.into_iter().enumerate() {
            if index >= OTHER_BUILDS_KEPT || age > OTHER_BUILD_UNUSED {
                let _ = fs::remove_file(&path);
                let _ = fs::remove_file(lock_path(&path));
            }
        }
    }
}

/// Today, as days since the Unix epoch: the unit of an entry's last use.
fn today() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / 86_400)
}

/// Coverage counters one file contributed, merged in file order so the
/// source's diagnostics match a single sequential read exactly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileDiagnostics {
    pub skipped_lines: u64,
    pub unsupported_records: u64,
    pub oversized: u64,
    /// Row-level warnings in first-seen order, without duplicates.
    pub warnings: Vec<String>,
}

impl FileDiagnostics {
    pub(crate) fn warn(&mut self, message: &str) {
        if !self.warnings.iter().any(|warning| warning == message) {
            self.warnings.push(message.to_owned());
        }
    }
}

/// What a reader keeps while it walks one file's rows.
pub(crate) trait LineState: Default + Send {
    fn line(&mut self, line: &[u8]);
    fn diagnostics(&mut self) -> &mut FileDiagnostics;
    /// `None` when this state cannot be cached; the file is then read again
    /// next time.
    fn encode(&self) -> Option<Vec<u8>>;
    fn decode(bytes: &[u8]) -> Option<Self>;
}

/// One file's result: the state and the warning a sequential read would
/// have raised after its rows.
pub(crate) struct FileRead<S> {
    pub state: S,
    pub end_warning: Option<&'static str>,
}

impl<S: LineState> FileRead<S> {
    /// True when every row reached the reader, as the original reader's
    /// `read_file` reported.
    pub(crate) fn complete(&mut self) -> bool {
        self.end_warning.is_none() && self.state.diagnostics().oversized == 0
    }

    /// The warnings [`merge_into`](Self::merge_into) adds for this file, in
    /// the order it adds them (before it drops the ones already there).
    pub(crate) fn warning_sequence(&mut self) -> Vec<String> {
        let end_warning = self.end_warning;
        let file = self.state.diagnostics();
        let mut sequence = file.warnings.clone();
        if end_warning.is_none() && file.oversized > 0 {
            sequence.push(OVERSIZED.to_owned());
        }
        if let Some(warning) = end_warning {
            sequence.push(warning.to_owned());
        }
        sequence
    }

    pub(crate) fn merge_into(&mut self, diagnostics: &mut SourceDiagnostics) {
        let end_warning = self.end_warning;
        let file = self.state.diagnostics();
        diagnostics.skipped_lines += file.skipped_lines;
        diagnostics.unsupported_records += file.unsupported_records;
        for warning in &file.warnings {
            source_warn(diagnostics, warning);
        }
        // read_lines' bounded-row count is added after the file's rows; a
        // failed read reports the failure instead (its count is unknown).
        if end_warning.is_none() {
            diagnostics.skipped_lines += file.oversized;
            if file.oversized > 0 {
                source_warn(diagnostics, OVERSIZED);
            }
        }
        if let Some(warning) = end_warning {
            source_warn(diagnostics, warning);
        }
    }
}

fn source_warn(diagnostics: &mut SourceDiagnostics, message: &str) {
    if !diagnostics
        .warnings
        .iter()
        .any(|warning| warning == message)
    {
        diagnostics.warnings.push(message.into());
    }
}

/// The parts of a file's metadata that say whether it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// Inode and device on Unix; the creation time on Windows.
    pub identity: (u64, u64),
    pub size: u64,
    pub modified: (u64, u32),
}

impl Stamp {
    pub(crate) fn of(meta: &fs::Metadata) -> Option<Self> {
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            identity: identity(meta),
            size: meta.len(),
            modified: (modified.as_secs(), modified.subsec_nanos()),
        })
    }
}

#[cfg(unix)]
fn identity(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(windows)]
fn identity(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::windows::fs::MetadataExt;
    (meta.creation_time(), 0)
}

#[cfg(not(any(unix, windows)))]
fn identity(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

/// Which file system object a file is, asked of the open file: what tells a
/// file deleted and written again under the same name from one that grew,
/// where [`Stamp::identity`] cannot.
///
/// On Windows the volume serial number and the 128-bit file ID (NTFS changes
/// the sequence part of a file record's number whenever the record is used
/// for a new file; ReFS never reuses one); the creation time alone is not
/// enough, as NTFS gives a file created within about 15 seconds of the
/// deletion of one with the same name in the same folder that file's creation
/// time (file-system tunnelling). On Unix the device, the inode number and,
/// where the platform and file system record one, the birth time: a deleted
/// file's inode number can be given to the next file created. Only asked
/// when a file is read, never by discovery, which must not open every file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileId([u64; 4]);

#[cfg(windows)]
fn file_id(file: &File) -> Option<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let handle = file.as_raw_handle();
    // SAFETY: `handle` is open for as long as `file` is borrowed; a zeroed
    // FILE_ID_INFO is a valid value, and the call writes at most its size.
    let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        let id = info.FileId.Identifier;
        let low = u64::from_le_bytes(id[..8].try_into().ok()?);
        let high = u64::from_le_bytes(id[8..].try_into().ok()?);
        return Some(FileId([1, info.VolumeSerialNumber, low, high]));
    }
    // File systems without 128-bit IDs (FAT, some network shares).
    // SAFETY: as above, for BY_HANDLE_FILE_INFORMATION.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let created = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime);
    Some(FileId([
        2,
        u64::from(info.dwVolumeSerialNumber),
        index,
        created,
    ]))
}

#[cfg(unix)]
fn file_id(file: &File) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    // `created` is the birth time where the kernel and file system give one
    // (statx on Linux, st_birthtime on macOS and the BSDs), an error where
    // they do not; a missing one is recorded as such, not guessed.
    let born = meta
        .created()
        .ok()
        .and_then(|born| born.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |born| {
            born.as_secs()
                .wrapping_mul(1_000_000_000)
                .wrapping_add(u64::from(born.subsec_nanos()))
                | (1 << 63)
        });
    Some(FileId([3, meta.dev(), meta.ino(), born]))
}

#[cfg(not(any(unix, windows)))]
fn file_id(_file: &File) -> Option<FileId> {
    None
}

#[derive(Clone, Debug)]
enum Blob {
    Loaded(Range<usize>),
    Owned(Vec<u8>),
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    stamp: Stamp,
    /// The file that was read; `None` where it could not be told, and then
    /// the entry is never resumed from.
    id: Option<FileId>,
    /// Just past the last complete row that `blob` includes.
    offset: u64,
    /// SipHash-1-3 (128 bits, under the cache's random key) of every byte
    /// before `offset`.
    prefix: [u8; 16],
    blob: Blob,
    /// The last day (`today`) a run found this file and used or replaced the
    /// entry.
    used: u64,
}

/// What a read decided about a file's cache entry.
pub(crate) enum Change {
    /// The recorded entry is still right.
    Keep,
    Store(Entry),
    /// Nothing worth keeping (unreadable, unstampable or uncacheable).
    Forget,
}

/// One source's cache, in memory. `path` is `None` for a reader used without
/// a cache at all (tests and direct callers): nothing is loaded or written.
pub(crate) struct SourceCache {
    path: Option<PathBuf>,
    /// Random, made with the cache: the key of every prefix hash in it, so
    /// that a stored hash is no fingerprint of content outside this cache.
    key_bytes: [u8; 32],
    buffer: Vec<u8>,
    entries: BTreeMap<PathBuf, Entry>,
    existed: bool,
    dirty: bool,
    /// The repair count ([`epoch`]) the cache file had when this was opened,
    /// and the one this writes: one more after a `--no-cache` rebuild.
    seen: u64,
    epoch: u64,
    /// Files read in full, and files read from a resume offset, by this cache.
    whole_reads: AtomicUsize,
    resumed_reads: AtomicUsize,
    /// The day this run marks the entries it uses with (`today`).
    today: u64,
}

impl SourceCache {
    /// Reads nothing and writes nothing: every file is parsed in full.
    #[cfg(test)]
    pub(crate) fn disabled() -> Self {
        Self::empty(None, false)
    }

    /// The cache for `source` under `config_dir`. With `reuse` false the
    /// recorded entries are ignored, every file is read again, and the result
    /// replaces the cache when saved. A cache that cannot be read or checked
    /// is treated as empty, never as an error.
    pub(crate) fn open(config_dir: &Path, source: Source, reuse: bool) -> Self {
        // A cache is kept only inside a configuration directory that exists;
        // a report never creates one.
        Self::open_with(config_dir, source, reuse, &|name| std::env::var_os(name))
    }

    /// `open`, with the environment that decides where the cache lives
    /// (`cache_path`) read from `env`.
    fn open_with(
        config_dir: &Path,
        source: Source,
        reuse: bool,
        env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Self {
        if !config_dir.is_dir() {
            return Self::empty(None, false);
        }
        Self::open_at(cache_path_with(config_dir, source, env), reuse)
    }

    fn open_at(path: PathBuf, reuse: bool) -> Self {
        let existed = fs::symlink_metadata(&path).is_ok();
        if reuse
            && let Ok(bytes) = fs::read(&path)
            && let Some(cache) = Self::parse(path.clone(), bytes)
        {
            return cache;
        }
        // The header's count even when the rest cannot be used: a cache this
        // build wrote whose body is damaged is still the one a later repair
        // is counted from.
        let seen = header_epoch(&path).unwrap_or(0);
        let mut cache = Self::empty(Some(path), existed);
        // A rebuild, or a cache that was unreadable, must be rewritten.
        cache.dirty = existed;
        cache.seen = seen;
        cache.epoch = if reuse { seen } else { seen + 1 };
        cache
    }

    fn empty(path: Option<PathBuf>, existed: bool) -> Self {
        let mut key_bytes = [0_u8; 32];
        if path.is_some() && getrandom::fill(&mut key_bytes).is_err() {
            // No randomness: this cache is used in memory only and never saved.
            return Self::empty(None, existed);
        }
        Self {
            path,
            key_bytes,
            buffer: Vec::new(),
            entries: BTreeMap::new(),
            existed,
            dirty: false,
            seen: 0,
            epoch: 0,
            whole_reads: AtomicUsize::new(0),
            resumed_reads: AtomicUsize::new(0),
            today: today(),
        }
    }

    /// The day this cache takes to be today, in place of the clock's.
    #[cfg(test)]
    pub(crate) fn set_today(&mut self, day: u64) {
        self.today = day;
    }

    /// (files read in full, files read from a resume offset) so far.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> (usize, usize) {
        (
            self.whole_reads.load(Ordering::Relaxed),
            self.resumed_reads.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The repair count ([`epoch`]) the cache file had when this was opened.
    pub(crate) fn seen(&self) -> u64 {
        self.seen
    }

    pub(crate) fn enabled(&self) -> bool {
        self.path.is_some()
    }

    fn parse(path: PathBuf, buffer: Vec<u8>) -> Option<Self> {
        let body_len = buffer.len().checked_sub(32)?;
        let (body, checksum) = buffer.split_at(body_len);
        if Sha256::digest(body).as_slice() != checksum {
            return None;
        }
        let mut cursor = Cursor { bytes: body, at: 0 };
        if cursor.take(MAGIC.len())? != MAGIC {
            return None;
        }
        if cursor.u64()? != u64::from(FORMAT_VERSION) {
            return None;
        }
        if cursor.bytes()? != BUILD.as_bytes() {
            return None;
        }
        let epoch = cursor.u64()?;
        let key_bytes: [u8; 32] = cursor.take(32)?.try_into().ok()?;
        let count = cursor.u64()?;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            let path = PathBuf::from(std::str::from_utf8(cursor.bytes()?).ok()?);
            let stamp = Stamp {
                identity: (cursor.u64()?, cursor.u64()?),
                size: cursor.u64()?,
                modified: (cursor.u64()?, u32::try_from(cursor.u64()?).ok()?),
            };
            let id = match cursor.take(1)?[0] {
                0 => None,
                1 => Some(FileId([
                    cursor.u64()?,
                    cursor.u64()?,
                    cursor.u64()?,
                    cursor.u64()?,
                ])),
                _ => return None,
            };
            let offset = cursor.u64()?;
            let prefix: [u8; 16] = cursor.take(16)?.try_into().ok()?;
            let used = cursor.u64()?;
            let len = usize::try_from(cursor.u64()?).ok()?;
            let start = cursor.at;
            cursor.take(len)?;
            entries.insert(
                path,
                Entry {
                    stamp,
                    id,
                    offset,
                    prefix,
                    blob: Blob::Loaded(start..start + len),
                    used,
                },
            );
        }
        if cursor.at != body.len() {
            return None;
        }
        Some(Self {
            path: Some(path),
            key_bytes,
            buffer,
            entries,
            existed: true,
            dirty: false,
            seen: epoch,
            epoch,
            whole_reads: AtomicUsize::new(0),
            resumed_reads: AtomicUsize::new(0),
            today: today(),
        })
    }

    fn blob<'a>(&'a self, entry: &'a Entry) -> &'a [u8] {
        match &entry.blob {
            Blob::Loaded(range) => &self.buffer[range.clone()],
            Blob::Owned(bytes) => bytes,
        }
    }

    /// Records what this run learned. Entries for files under a scanned root
    /// that were not found again are dropped; entries outside every scanned
    /// root (another `--claude-dir`, say) are left alone, until they have not
    /// been used for [`ENTRY_UNUSED_DAYS`] (`serialize`). Every entry found
    /// is marked as used today; that changes the cache at most once a day.
    pub(crate) fn apply(&mut self, changes: Vec<(PathBuf, Change)>, scanned_roots: &[PathBuf]) {
        if !self.enabled() {
            return;
        }
        let seen: BTreeSet<&PathBuf> = changes.iter().map(|(path, _)| path).collect();
        let stale: Vec<PathBuf> = self
            .entries
            .keys()
            .filter(|path| {
                !seen.contains(path) && scanned_roots.iter().any(|root| path.starts_with(root))
            })
            .cloned()
            .collect();
        for path in stale {
            self.entries.remove(&path);
            self.dirty = true;
        }
        for (path, change) in changes {
            match change {
                Change::Keep => {
                    if let Some(entry) = self.entries.get_mut(&path)
                        && entry.used != self.today
                    {
                        entry.used = self.today;
                        self.dirty = true;
                    }
                }
                Change::Store(mut entry) => {
                    entry.used = self.today;
                    self.entries.insert(path, entry);
                    self.dirty = true;
                }
                Change::Forget => {
                    if self.entries.remove(&path).is_some() {
                        self.dirty = true;
                    }
                }
            }
        }
    }

    /// Writes the cache if it changed. Best effort: a cache that cannot be
    /// written only means the next run reads more.
    pub(crate) fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if !self.dirty || (self.entries.is_empty() && !self.existed) {
            return;
        }
        let Some(bytes) = self.serialize() else {
            return;
        };
        // The local cache directory may not exist yet; the configuration
        // directory's `cache` folder never needed this, as `atomic_write`
        // made it.
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let Ok(_lock) = crate::file_lock::FileLock::acquire_timeout(&lock_path(path), LOCK_TIMEOUT)
        else {
            return;
        };
        // A `--no-cache` run rewrote the cache after this one read it: what
        // this one holds may be the very entries that run replaced (a
        // hub's report, say, that started before it). Nothing is saved; the
        // next run starts from the repaired cache.
        if header_epoch(path).is_some_and(|now| now > self.seen) {
            return;
        }
        if let Some(dir) = path.parent() {
            remove_leftovers(dir);
        }
        // Usage metadata is private: an unpredictable temp name, and owner-only
        // permissions on Unix (Windows inherits the config directory's ACL).
        // Not flushed to disk first: a torn file fails its checksum and is
        // read again from the transcripts.
        let _ = crate::config::atomic_write_cache(path, &bytes);
    }

    fn serialize(&self) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(self.buffer.len().max(1024));
        out.extend_from_slice(MAGIC);
        put_u64(&mut out, u64::from(FORMAT_VERSION));
        put_bytes(&mut out, BUILD.as_bytes());
        put_u64(&mut out, self.epoch);
        out.extend_from_slice(&self.key_bytes);
        // An entry no run has used for long enough goes with this save.
        let entries: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| self.today.saturating_sub(entry.used) <= ENTRY_UNUSED_DAYS)
            .filter_map(|(path, entry)| Some((path.to_str()?, entry)))
            .collect();
        put_u64(&mut out, entries.len() as u64);
        for (path, entry) in entries {
            put_bytes(&mut out, path.as_bytes());
            put_u64(&mut out, entry.stamp.identity.0);
            put_u64(&mut out, entry.stamp.identity.1);
            put_u64(&mut out, entry.stamp.size);
            put_u64(&mut out, entry.stamp.modified.0);
            put_u64(&mut out, u64::from(entry.stamp.modified.1));
            match entry.id {
                None => out.push(0),
                Some(FileId(parts)) => {
                    out.push(1);
                    for part in parts {
                        put_u64(&mut out, part);
                    }
                }
            }
            put_u64(&mut out, entry.offset);
            out.extend_from_slice(&entry.prefix);
            put_u64(&mut out, entry.used);
            put_bytes(&mut out, self.blob(entry));
        }
        let checksum = Sha256::digest(&out);
        out.extend_from_slice(&checksum);
        Some(out)
    }

    /// A hash of nothing yet, under this cache's key.
    fn hasher(&self) -> SipHasher13 {
        let half = |at: usize| {
            u64::from_le_bytes(self.key_bytes[at..at + 8].try_into().unwrap_or_default())
        };
        SipHasher13::new_with_keys(half(0), half(8))
    }

    /// The hash of `file`'s first `offset` bytes, and the hasher that made it
    /// (to go on with the bytes after them); `None` if they cannot all be read.
    fn hash_prefix(&self, file: &File, offset: u64) -> Option<([u8; 16], SipHasher13)> {
        let mut hasher = self.hasher();
        let mut reader = file;
        reader.seek(SeekFrom::Start(0)).ok()?;
        let mut left = offset;
        let mut buffer = vec![
            0_u8;
            READ_BUFFER
                .min(usize::try_from(offset).unwrap_or(READ_BUFFER))
                .max(1)
        ];
        while left > 0 {
            let want = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            let read = match reader.read(&mut buffer[..want]) {
                Ok(0) => return None,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            };
            hasher.write(&buffer[..read]);
            left -= read as u64;
        }
        Some((hasher.finish128().as_bytes(), hasher))
    }

    /// Reads one discovered file, reusing or extending its cache entry when
    /// that gives the same rows a full read would.
    pub(crate) fn read<S: LineState>(
        &self,
        path: &Path,
        stamp: Option<Stamp>,
    ) -> (FileRead<S>, Change) {
        if !self.enabled() {
            return (read_fresh(path, S::default()), Change::Forget);
        }
        let Some(entry) = self.entries.get(path) else {
            return self.read_whole(path);
        };
        let Some(now) = stamp else {
            return self.read_whole(path);
        };
        if now.identity != entry.stamp.identity {
            return self.read_whole(path);
        }
        let unchanged = now.size == entry.stamp.size && now.modified == entry.stamp.modified;
        if unchanged && entry.offset == now.size {
            if let Some(state) = S::decode(self.blob(entry)) {
                return (
                    FileRead {
                        state,
                        end_warning: None,
                    },
                    Change::Keep,
                );
            }
            return self.read_whole(path);
        }
        // Grown, or unchanged with an unterminated last row to read again.
        if entry.offset <= now.size && (unchanged || now.size > entry.stamp.size) {
            return self.resume(path, entry);
        }
        self.read_whole(path)
    }

    fn read_whole<S: LineState>(&self, path: &Path) -> (FileRead<S>, Change) {
        self.whole_reads.fetch_add(1, Ordering::Relaxed);
        let Some(file) = open_regular(path) else {
            return (
                FileRead {
                    state: S::default(),
                    end_warning: Some(DISAPPEARED),
                },
                Change::Forget,
            );
        };
        let Ok(file) = file else {
            return (
                FileRead {
                    state: S::default(),
                    end_warning: Some(INCOMPLETE),
                },
                Change::Forget,
            );
        };
        self.continue_read(path, &file, 0, S::default(), self.hasher())
    }

    fn resume<S: LineState>(&self, path: &Path, entry: &Entry) -> (FileRead<S>, Change) {
        let Some(Ok(file)) = open_regular(path) else {
            return self.read_whole(path);
        };
        // Another file under the same name - deleted and written again, or
        // replaced by a rename - shares nothing with what was read, whatever
        // its creation time, size and checked windows say.
        if entry.id.is_none() || file_id(&file) != entry.id {
            return self.read_whole(path);
        }
        // Every byte before the resume offset must be what was parsed: a
        // file rewritten in place (same file, any size) is read in full.
        let Some((prefix, hasher)) = self.hash_prefix(&file, entry.offset) else {
            return self.read_whole(path);
        };
        if prefix != entry.prefix {
            return self.read_whole(path);
        }
        let Some(state) = S::decode(self.blob(entry)) else {
            return self.read_whole(path);
        };
        if (&file).seek(SeekFrom::Start(entry.offset)).is_err() {
            return self.read_whole(path);
        }
        self.resumed_reads.fetch_add(1, Ordering::Relaxed);
        self.continue_read(path, &file, entry.offset, state, hasher)
    }

    fn continue_read<S: LineState>(
        &self,
        path: &Path,
        file: &File,
        start: u64,
        mut state: S,
        hasher: SipHasher13,
    ) -> (FileRead<S>, Change) {
        let mut prefix = PrefixHash {
            committed: hasher,
            pending: None,
        };
        let read = read_lines_seen(
            BufReader::with_capacity(READ_BUFFER, file),
            start,
            &mut prefix,
            |line| state.line(line),
        );
        let lines = match read {
            Ok(lines) => lines,
            Err(_) if start > 0 => {
                // A failure discards the whole file's bounded-row count in a
                // sequential read; only a fresh read reproduces that exactly.
                return (read_fresh(path, S::default()), Change::Forget);
            }
            Err(_) => {
                return (
                    FileRead {
                        state,
                        end_warning: Some(INCOMPLETE),
                    },
                    Change::Forget,
                );
            }
        };
        state.diagnostics().oversized += lines.oversized;
        let digest = prefix.committed.finish128().as_bytes();
        let change = self.commit(file, lines.committed, digest, &state);
        apply_fragment(&mut state, lines.fragment);
        (
            FileRead {
                state,
                end_warning: None,
            },
            change,
        )
    }

    fn commit<S: LineState>(
        &self,
        file: &File,
        offset: u64,
        prefix: [u8; 16],
        state: &S,
    ) -> Change {
        let Some(stamp) = file.metadata().ok().as_ref().and_then(Stamp::of) else {
            return Change::Forget;
        };
        let Some(blob) = state.encode() else {
            return Change::Forget;
        };
        Change::Store(Entry {
            stamp,
            id: file_id(file),
            offset,
            prefix,
            blob: Blob::Owned(blob),
            used: self.today,
        })
    }
}

/// The hash of every byte read, up to the end of the last complete row:
/// what a later resume checks the file's prefix against.
struct PrefixHash {
    committed: SipHasher13,
    /// With the start of a row whose end is not read yet.
    pending: Option<SipHasher13>,
}

impl Seen for PrefixHash {
    fn row(&mut self, bytes: &[u8]) {
        self.committed.write(bytes);
    }

    fn part(&mut self, bytes: &[u8]) {
        self.pending.get_or_insert(self.committed).write(bytes);
    }

    fn commit(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.committed = pending;
        }
    }
}

/// `None` if the path is no longer a regular file (a symlink is never
/// followed, including a file replaced by one after discovery).
fn open_regular(path: &Path) -> Option<io::Result<File>> {
    if !fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
    {
        return None;
    }
    Some(File::open(path))
}

/// A whole-file read with no cache, exactly as the readers always did.
pub(crate) fn read_fresh<S: LineState>(path: &Path, mut state: S) -> FileRead<S> {
    let Some(file) = open_regular(path) else {
        return FileRead {
            state,
            end_warning: Some(DISAPPEARED),
        };
    };
    let Ok(file) = file else {
        return FileRead {
            state,
            end_warning: Some(INCOMPLETE),
        };
    };
    let read = read_lines_from(BufReader::with_capacity(READ_BUFFER, file), 0, |line| {
        state.line(line)
    });
    match read {
        Ok(lines) => {
            state.diagnostics().oversized += lines.oversized;
            apply_fragment(&mut state, lines.fragment);
            FileRead {
                state,
                end_warning: None,
            }
        }
        Err(_) => FileRead {
            state,
            end_warning: Some(INCOMPLETE),
        },
    }
}

/// The unterminated last row: read_lines hands it over at end of file, but
/// it is never part of a cache entry, because the next write may finish it.
fn apply_fragment<S: LineState>(state: &mut S, fragment: Fragment) {
    match fragment {
        Fragment::None => {}
        Fragment::Oversized => state.diagnostics().oversized += 1,
        Fragment::Line(line) => {
            if !line.iter().all(u8::is_ascii_whitespace) {
                state.line(&line);
            }
        }
    }
}

/// `f` over `items` on up to one thread per core. Results keep input order,
/// whatever order the work finishes in.
pub(crate) fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(16)
        .min(items.len());
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut slots: Vec<Option<R>> = Vec::new();
    slots.resize_with(items.len(), || None);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            break;
                        };
                        done.push((index, f(item)));
                    }
                    done
                })
            })
            .collect();
        for worker in workers {
            match worker.join() {
                Ok(done) => {
                    for (index, result) in done {
                        slots[index] = Some(result);
                    }
                }
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.expect("every item was processed"))
        .collect()
}

// --- A small, versioned binary encoding -------------------------------------

fn put_u64(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn u64(&mut self) -> Option<u64> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            let bits = u64::from(byte & 0x7f);
            if shift == 63 && bits > 1 {
                return None;
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u64()?).ok()?;
        self.take(len)
    }
}

/// Writes one file's state. Strings are interned per file: a transcript names
/// its session and model on every row.
#[derive(Default)]
pub(crate) struct Encoder {
    body: Vec<u8>,
    strings: HashMap<String, u64>,
    order: Vec<String>,
}

impl Encoder {
    pub(crate) fn u64(&mut self, value: u64) {
        put_u64(&mut self.body, value);
    }

    pub(crate) fn bool(&mut self, value: bool) {
        self.body.push(u8::from(value));
    }

    pub(crate) fn opt_u64(&mut self, value: Option<u64>) {
        match value {
            None => self.body.push(0),
            Some(value) => {
                self.body.push(1);
                self.u64(value);
            }
        }
    }

    pub(crate) fn str(&mut self, value: &str) {
        let index = match self.strings.get(value) {
            Some(index) => *index,
            None => {
                let index = self.order.len() as u64;
                self.strings.insert(value.to_owned(), index);
                self.order.push(value.to_owned());
                index
            }
        };
        self.u64(index);
    }

    pub(crate) fn opt_str(&mut self, value: Option<&str>) {
        match value {
            None => self.body.push(0),
            Some(value) => {
                self.body.push(1);
                self.str(value);
            }
        }
    }

    pub(crate) fn strs(&mut self, values: &[String]) {
        self.u64(values.len() as u64);
        for value in values {
            self.str(value);
        }
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.body.len() + self.order.len() * 24 + 8);
        put_u64(&mut out, self.order.len() as u64);
        for value in &self.order {
            put_bytes(&mut out, value.as_bytes());
        }
        out.extend_from_slice(&self.body);
        out
    }
}

pub(crate) struct Decoder<'a> {
    cursor: Cursor<'a>,
    strings: Vec<&'a str>,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Option<Self> {
        let mut cursor = Cursor { bytes, at: 0 };
        let count = usize::try_from(cursor.u64()?).ok()?;
        let mut strings = Vec::with_capacity(count.min(bytes.len()));
        for _ in 0..count {
            strings.push(std::str::from_utf8(cursor.bytes()?).ok()?);
        }
        Some(Self { cursor, strings })
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        self.cursor.u64()
    }

    pub(crate) fn usize(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }

    pub(crate) fn byte(&mut self) -> Option<u8> {
        Some(self.cursor.take(1)?[0])
    }

    pub(crate) fn bool(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub(crate) fn opt_u64(&mut self) -> Option<Option<u64>> {
        Some(if self.bool()? {
            Some(self.u64()?)
        } else {
            None
        })
    }

    pub(crate) fn string(&mut self) -> Option<String> {
        let index = self.usize()?;
        Some((*self.strings.get(index)?).to_owned())
    }

    pub(crate) fn opt_string(&mut self) -> Option<Option<String>> {
        Some(if self.bool()? {
            Some(self.string()?)
        } else {
            None
        })
    }

    pub(crate) fn strings(&mut self) -> Option<Vec<String>> {
        let count = self.usize()?;
        let mut values = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            values.push(self.string()?);
        }
        Some(values)
    }

    /// Bounded preallocation for a decoded count.
    pub(crate) fn count(&mut self) -> Option<usize> {
        let count = self.usize()?;
        (count <= self.cursor.bytes.len()).then_some(count)
    }

    pub(crate) fn finished(&self) -> bool {
        self.cursor.at == self.cursor.bytes.len()
    }
}

pub(crate) fn encode_diagnostics(encoder: &mut Encoder, diagnostics: &FileDiagnostics) {
    encoder.u64(diagnostics.skipped_lines);
    encoder.u64(diagnostics.unsupported_records);
    encoder.u64(diagnostics.oversized);
    encoder.strs(&diagnostics.warnings);
}

pub(crate) fn decode_diagnostics(decoder: &mut Decoder<'_>) -> Option<FileDiagnostics> {
    Some(FileDiagnostics {
        skipped_lines: decoder.u64()?,
        unsupported_records: decoder.u64()?,
        oversized: decoder.u64()?,
        warnings: decoder.strings()?,
    })
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::time::SystemTime;

    use super::super::native::{read_claude_with, read_codex_with};
    use super::super::records::{MAX_LINE_BYTES, ReadResult};
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/usage-native")
            .join(name)
    }

    fn copy(from: &str, to: &Path) {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(fixture(from), to).unwrap();
    }

    fn append(path: &Path, text: &str) {
        let mut file = OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    fn serialized(result: &ReadResult) -> String {
        format!(
            "{}\n{}",
            serde_json::to_string(&result.records).unwrap(),
            serde_json::to_string(&result.diagnostics).unwrap()
        )
    }

    fn claude_row(id: &str, at: &str, output: u64) -> String {
        serde_json::json!({
            "type": "assistant", "timestamp": at, "sessionId": "appended-session",
            "requestId": format!("req-{id}"),
            "message": {"id": id, "model": "claude-sonnet-4-5", "stop_reason": "end_turn",
                "usage": {"input_tokens": 7, "output_tokens": output,
                    "cache_read_input_tokens": 1, "cache_creation_input_tokens": 2}}
        })
        .to_string()
            + "\n"
    }

    fn codex_total(at: &str, input: u64, output: u64) -> String {
        serde_json::json!({
            "timestamp": at, "type": "event_msg",
            "payload": {"type": "token_count", "info": {"total_token_usage": {
                "input_tokens": input, "cached_input_tokens": 0, "output_tokens": output,
                "reasoning_output_tokens": 0, "total_tokens": input + output}}}
        })
        .to_string()
            + "\n"
    }

    /// Claude and Codex trees with every shape the readers distinguish:
    /// nested transcripts, malformed and truncated rows, an oversized row,
    /// Codex request/cumulative/fork files, and one session in two files.
    struct Tree {
        _temp: tempfile::TempDir,
        config: PathBuf,
        claude: Vec<PathBuf>,
        codex: Vec<PathBuf>,
    }

    impl Tree {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().to_path_buf();
            let claude = root.join("claude/projects");
            copy("claude/primary.jsonl", &claude.join("a/primary.jsonl"));
            copy(
                "claude/session/subagents/agent-fixture.jsonl",
                &claude.join("a/session/subagents/agent-fixture.jsonl"),
            );
            copy("claude-malformed.jsonl", &claude.join("b/malformed.jsonl"));
            copy("claude-api-error.jsonl", &claude.join("b/api-error.jsonl"));
            let mut large = vec![b'x'; MAX_LINE_BYTES + 1];
            large.extend_from_slice(b"\n");
            large.extend_from_slice(
                claude_row("msg-after-large", "2026-01-03T00:00:00Z", 3).as_bytes(),
            );
            fs::write(claude.join("b/large.jsonl"), large).unwrap();
            let sessions = root.join("codex/sessions");
            let archived = root.join("codex/archived_sessions");
            copy("codex-legacy.jsonl", &sessions.join("2026/legacy.jsonl"));
            copy(
                "codex-requests.jsonl",
                &sessions.join("2026/requests.jsonl"),
            );
            copy(
                "codex-checkpoints.jsonl",
                &sessions.join("2026/checkpoints.jsonl"),
            );
            copy("codex-fork.jsonl", &sessions.join("2026/fork.jsonl"));
            // The same session archived as a prefix copy: reconciled by row hashes.
            let legacy = fs::read_to_string(fixture("codex-legacy.jsonl")).unwrap();
            let prefix = legacy.lines().take(4).collect::<Vec<_>>().join("\n") + "\n";
            fs::create_dir_all(&archived).unwrap();
            fs::write(archived.join("legacy-copy.jsonl"), prefix).unwrap();
            // A row still being written.
            let mut partial = fs::read_to_string(fixture("codex-requests.jsonl")).unwrap();
            partial = partial.replace("codex-new", "codex-partial");
            partial.push_str("{\"timestamp\":\"2026-01-03T00:00:00Z\",\"type\":\"event_m");
            fs::write(sessions.join("2026/partial.jsonl"), partial).unwrap();
            fs::create_dir_all(root.join("config")).unwrap();
            Self {
                config: root.join("config"),
                claude: vec![claude],
                codex: vec![sessions, archived],
                _temp: temp,
            }
        }

        fn claude_file(&self, name: &str) -> PathBuf {
            self.claude[0].join(name)
        }

        fn codex_file(&self, name: &str) -> PathBuf {
            self.codex[0].join("2026").join(name)
        }

        /// Asserts a cached read equals an uncached one for both sources, and
        /// returns how each cache read: ((whole, resumed), (whole, resumed)).
        fn check(&self, reuse: bool) -> ((usize, usize), (usize, usize)) {
            let claude = {
                let expected = read_claude_with(&self.claude, &mut SourceCache::disabled());
                let mut cache = SourceCache::open(&self.config, Source::Claude, reuse);
                let actual = read_claude_with(&self.claude, &mut cache);
                assert_eq!(serialized(&actual), serialized(&expected));
                cache.save();
                cache.reads()
            };
            let codex = {
                let expected = read_codex_with(&self.codex, &mut SourceCache::disabled());
                let mut cache = SourceCache::open(&self.config, Source::Codex, reuse);
                let actual = read_codex_with(&self.codex, &mut cache);
                assert_eq!(serialized(&actual), serialized(&expected));
                cache.save();
                cache.reads()
            };
            (claude, codex)
        }
    }

    fn set_modified(path: &Path, when: SystemTime) {
        OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    #[test]
    fn cached_reads_equal_uncached_reads_through_every_change() {
        let tree = Tree::new();
        // First run: nothing cached, every file read whole.
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (5, 0));
        assert_eq!(codex, (6, 0));
        assert!(cache_path(&tree.config, Source::Claude).is_file());
        assert!(cache_path(&tree.config, Source::Codex).is_file());

        // Unchanged: nothing is read again, except the file whose last row is
        // unfinished (re-read from its last complete row) and the session in
        // two files (re-read for its row hashes, outside the cache's count).
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (0, 0));
        assert_eq!(codex, (0, 1), "partial.jsonl ends mid-row");

        // Appended: read from the old end only.
        append(
            &tree.claude_file("a/primary.jsonl"),
            &claude_row("msg-appended", "2026-01-04T00:00:00Z", 5),
        );
        append(
            &tree.codex_file("legacy.jsonl"),
            &codex_total("2026-01-03T00:00:00Z", 300, 30),
        );
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (0, 1));
        assert_eq!(codex, (0, 2));

        // The unfinished Codex row is finished by a later write.
        append(
            &tree.codex_file("partial.jsonl"),
            "sg\",\"payload\":{\"type\":\"agent_message\"}}\n",
        );
        let (_, codex) = tree.check(true);
        assert_eq!(codex, (0, 1));

        // A Claude row written in two parts: the half row is never cached.
        let row = claude_row("msg-split", "2026-01-05T00:00:00Z", 9);
        let (head, tail) = row.split_at(row.len() / 2);
        let path = tree.claude_file("b/api-error.jsonl");
        append(&path, head);
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 1));
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (0, 1), "an unfinished row is read again");
        assert_eq!(codex, (0, 0));
        append(&path, tail);
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 1));
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 0));

        // Rewritten in place with the same size: read whole.
        let path = tree.claude_file("a/primary.jsonl");
        let before = fs::metadata(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let rewritten = text.replacen("\"output_tokens\":5", "\"output_tokens\":6", 1);
        assert_ne!(text, rewritten);
        assert_eq!(text.len(), rewritten.len());
        fs::write(&path, rewritten).unwrap();
        set_modified(&path, before.modified().unwrap() + Duration::from_secs(5));
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (1, 0));

        // Truncated: read whole.
        let path = tree.codex_file("requests.jsonl");
        let text = fs::read_to_string(&path).unwrap();
        let cut = text.lines().take(3).collect::<Vec<_>>().join("\n") + "\n";
        fs::write(&path, cut).unwrap();
        let (_, codex) = tree.check(true);
        assert_eq!(codex, (1, 0));

        // Deleted: dropped from the cache.
        let entries = SourceCache::open(&tree.config, Source::Codex, true).len();
        fs::remove_file(tree.codex_file("fork.jsonl")).unwrap();
        tree.check(true);
        assert_eq!(
            SourceCache::open(&tree.config, Source::Codex, true).len(),
            entries - 1
        );

        // New file: read whole, the rest reused.
        copy("codex-fork.jsonl", &tree.codex_file("new.jsonl"));
        copy("claude-api-error.jsonl", &tree.claude_file("c/new.jsonl"));
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (1, 0));
        assert_eq!(codex, (1, 0));
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (0, 0));
        assert_eq!(codex, (0, 0));

        // --no-cache: every file read whole, and the cache rebuilt.
        let (claude, codex) = tree.check(false);
        assert_eq!(claude, (6, 0));
        assert_eq!(codex, (6, 0));
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (0, 0));
        assert_eq!(codex, (0, 0));
    }

    /// A transcript deleted and written again under the same name, one
    /// counter changed in its middle and a row appended (the review's E17).
    /// Its size grew and its first 4 KiB and the 4 KiB before the old end are
    /// unchanged, so only the file's identity tells it from a file that grew.
    /// On NTFS the creation time - all discovery sees of identity - survives
    /// this (file-system tunnelling); where it does not, or an inode number
    /// is not reused, the stale identity is put in place by hand.
    #[test]
    fn a_file_deleted_and_recreated_under_the_same_name_is_read_in_full() {
        let tree = Tree::new();
        let path = tree.claude_file("a/big.jsonl");
        let rows: String = (0..150)
            .map(|i| claude_row(&format!("msg-big-{i}"), "2026-01-06T00:00:00Z", 100 + i))
            .collect();
        fs::write(&path, &rows).unwrap();
        tree.check(true);
        let before = Stamp::of(&fs::metadata(&path).unwrap()).unwrap();

        let middle = rows.len() / 2;
        let label = "\"output_tokens\":";
        let at = middle + rows[middle..].find(label).unwrap() + label.len();
        assert!(at > 4096 && at < rows.len() - 4096);
        let mut changed = rows.clone().into_bytes();
        changed[at] = if changed[at] == b'1' { b'2' } else { b'1' };
        changed.extend_from_slice(claude_row("msg-big-new", "2026-01-07T00:00:00Z", 1).as_bytes());
        fs::remove_file(&path).unwrap();
        fs::write(&path, &changed).unwrap();
        let after = Stamp::of(&fs::metadata(&path).unwrap()).unwrap();
        if after.identity == before.identity {
            eprintln!(
                "the recreated file kept its identity stamp {:?}",
                after.identity
            );
        } else {
            eprintln!("identity stamp changed; putting the stale one in place by hand");
            let mut cache = SourceCache::open(&tree.config, Source::Claude, true);
            let key = cache
                .entries
                .keys()
                .find(|key| key.ends_with("a/big.jsonl"))
                .unwrap()
                .clone();
            cache.entries.get_mut(&key).unwrap().stamp.identity = after.identity;
            cache.dirty = true;
            cache.save();
        }
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (1, 0), "the recreated file was resumed");
    }

    /// A transcript rewritten in place - the same file, opened for writing,
    /// truncated and written again - longer than before, with one counter
    /// changed in its middle: its identity is unchanged and it grew, so only
    /// the bytes before the old end tell it from a file that was appended to.
    #[test]
    fn a_file_rewritten_in_place_longer_with_its_middle_changed_is_read_in_full() {
        let tree = Tree::new();
        let path = tree.claude_file("a/big.jsonl");
        let rows: String = (0..150)
            .map(|i| claude_row(&format!("msg-big-{i}"), "2026-01-06T00:00:00Z", 100 + i))
            .collect();
        fs::write(&path, &rows).unwrap();
        tree.check(true);
        let id = file_id(&File::open(&path).unwrap());

        let middle = rows.len() / 2;
        let label = "\"output_tokens\":";
        let at = middle + rows[middle..].find(label).unwrap() + label.len();
        assert!(at > 4096 && at < rows.len() - 4096);
        let mut changed = rows.clone().into_bytes();
        changed[at] = if changed[at] == b'1' { b'2' } else { b'1' };
        changed.extend_from_slice(claude_row("msg-big-new", "2026-01-07T00:00:00Z", 1).as_bytes());
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(&changed).unwrap();
        drop(file);
        assert_eq!(
            file_id(&File::open(&path).unwrap()),
            id,
            "not the same file"
        );
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (1, 0), "the rewritten file was resumed");
        // And an ordinary append after it is still resumed.
        append(
            &path,
            &claude_row("msg-big-later", "2026-01-08T00:00:00Z", 2),
        );
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 1));
    }

    #[test]
    fn a_corrupt_truncated_or_foreign_cache_is_rebuilt_without_error() {
        let tree = Tree::new();
        tree.check(true);
        let path = cache_path(&tree.config, Source::Claude);
        let good = fs::read(&path).unwrap();

        let mut corrupt = good.clone();
        let middle = corrupt.len() / 2;
        corrupt[middle] ^= 0x55;
        fs::write(&path, &corrupt).unwrap();
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (5, 0), "a corrupt cache is ignored");
        assert_eq!(fs::read(&path).unwrap().len(), good.len(), "and rewritten");

        fs::write(&path, &good[..good.len() / 3]).unwrap();
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (5, 0), "a truncated cache is ignored");

        fs::write(&path, b"").unwrap();
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (5, 0), "an empty cache is ignored");

        // Another format version, with a valid checksum.
        let mut foreign = fs::read(&path).unwrap();
        assert_eq!(foreign[MAGIC.len()], FORMAT_VERSION as u8);
        foreign[MAGIC.len()] = FORMAT_VERSION as u8 + 1;
        let body = foreign.len() - 32;
        let checksum = Sha256::digest(&foreign[..body]);
        foreign[body..].copy_from_slice(&checksum);
        fs::write(&path, &foreign).unwrap();
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (5, 0), "another format version is ignored");
        assert_eq!(fs::read(&path).unwrap()[MAGIC.len()], FORMAT_VERSION as u8);
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 0), "and the rebuilt cache is used");
    }

    #[test]
    fn concurrent_updates_leave_a_cache_that_reads_correctly() {
        let tree = Tree::new();
        let expected_claude = serialized(&read_claude_with(
            &tree.claude,
            &mut SourceCache::disabled(),
        ));
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let tree = &tree;
                let expected = &expected_claude;
                scope.spawn(move || {
                    for round in 0..5 {
                        let reuse = (worker + round) % 3 != 0;
                        let mut cache = SourceCache::open(&tree.config, Source::Claude, reuse);
                        let actual = read_claude_with(&tree.claude, &mut cache);
                        assert_eq!(&serialized(&actual), expected);
                        cache.save();
                        let mut cache = SourceCache::open(&tree.config, Source::Codex, reuse);
                        read_codex_with(&tree.codex, &mut cache);
                        cache.save();
                    }
                });
            }
        });
        // Whatever the interleaving, the surviving cache is whole and right.
        let (claude, codex) = tree.check(true);
        assert_eq!(claude, (0, 0));
        assert_eq!(codex, (0, 1));
    }

    #[test]
    fn the_cache_holds_no_row_content_or_row_hashes() {
        let tree = Tree::new();
        tree.check(true);
        for source in [Source::Claude, Source::Codex] {
            let bytes = fs::read(cache_path(&tree.config, source)).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains("SYNTHETIC"),
                "{source:?} cache holds content"
            );
            assert!(!text.contains("secret"), "{source:?} cache holds content");
            // No SHA-256 of any source row appears in the cache.
            for root in if source == Source::Claude {
                &tree.claude
            } else {
                &tree.codex
            } {
                for entry in walk(root) {
                    for line in fs::read_to_string(&entry).unwrap_or_default().lines() {
                        let digest = Sha256::digest(line.as_bytes());
                        assert!(
                            !bytes.windows(32).any(|window| window == digest.as_slice()),
                            "a row hash was persisted"
                        );
                    }
                }
            }
        }
    }

    fn walk(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                pending.extend(
                    fs::read_dir(&path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            } else {
                found.push(path);
            }
        }
        found
    }

    /// An environment whose default configuration directory is `base/alc`,
    /// with every other directory alc could reach under `base` too.
    fn environment(base: &Path) -> impl Fn(&str) -> Option<std::ffi::OsString> + Sync {
        let base = base.to_owned();
        move |name| {
            let value = match name {
                "APPDATA" | "XDG_CONFIG_HOME" => base.clone(),
                "LOCALAPPDATA" | "XDG_CACHE_HOME" => base.join("local"),
                "HOME" | "USERPROFILE" => base.join("home"),
                _ => return None,
            };
            Some(value.into_os_string())
        }
    }

    #[test]
    fn the_default_configuration_keeps_its_cache_in_the_local_cache_directory() {
        let temp = tempfile::tempdir().unwrap();
        let env = environment(temp.path());
        let default = temp.path().join("alc");
        fs::create_dir_all(&default).unwrap();
        let local = crate::config::local_cache_dir_with(&env).unwrap();
        assert!(local.starts_with(temp.path()), "{}", local.display());
        assert_eq!(
            cache_path_with(&default, Source::Claude, &env),
            local.join("cache").join(file_name(Source::Claude))
        );
        // Named another way, the same directory is still the default one.
        assert_eq!(
            cache_path_with(&default.join("."), Source::Codex, &env),
            local.join("cache").join(file_name(Source::Codex))
        );
        // Any other configuration directory keeps its own, inside it.
        let other = temp.path().join("throwaway");
        assert_eq!(
            cache_path_with(&other, Source::Claude, &env),
            other.join("cache").join(file_name(Source::Claude))
        );
    }

    /// A cache another build wrote - same version, other sources - is not
    /// used, and is replaced by this build's.
    #[test]
    fn a_cache_of_another_build_is_ignored_and_replaced() {
        let tree = Tree::new();
        tree.check(true);
        let path = cache_path(&tree.config, Source::Claude);
        let mut other = fs::read(&path).unwrap();
        let at = other
            .windows(BUILD.len())
            .position(|window| window == BUILD.as_bytes())
            .unwrap();
        let last = at + BUILD.len() - 1;
        other[last] = if other[last] == b'0' { b'1' } else { b'0' };
        let body = other.len() - 32;
        let checksum = Sha256::digest(&other[..body]);
        other[body..].copy_from_slice(&checksum);
        fs::write(&path, &other).unwrap();
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (5, 0), "another build's cache was used");
        let rewritten = fs::read(&path).unwrap();
        assert_eq!(&rewritten[at..at + BUILD.len()], BUILD.as_bytes());
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 0), "and this build's is used next time");
    }

    /// Another build's cache - an older hub's, still running after `alc
    /// update` - is never read, overwritten or removed while it is in use:
    /// this build keeps its own file beside it, and the other is there byte
    /// for byte after this one has opened, read, changed and saved its own.
    #[test]
    fn a_cache_of_another_build_is_left_exactly_as_it_was() {
        let tree = Tree::new();
        tree.check(true);
        let ours = cache_path(&tree.config, Source::Claude);
        let dir = ours.parent().unwrap().to_owned();
        let name = ours.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(name.contains(&build_tag()), "{name}");
        // Another build's: another tag, and an unreleased tree's name with
        // none; contents that are not this build's at all.
        let theirs = [
            dir.join(format!(
                "usage-claude.v{FORMAT_VERSION}.0123456789abcdef.bin"
            )),
            dir.join("usage-claude.v2.bin"),
            dir.join("usage-codex.v3.fedcba9876543210.bin"),
        ];
        for (at, path) in theirs.iter().enumerate() {
            fs::write(path, format!("another build's cache {at}")).unwrap();
        }
        let before: Vec<Vec<u8>> = theirs.iter().map(|path| fs::read(path).unwrap()).collect();
        append(
            &tree.claude_file("a/primary.jsonl"),
            &claude_row("msg-other-build", "2026-01-04T00:00:00Z", 5),
        );
        append(
            &tree.codex_file("requests.jsonl"),
            &codex_total("2026-01-04T00:00:00Z", 1, 1),
        );
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 1), "this build's own cache was used");
        let (claude, _) = tree.check(false);
        assert_eq!(claude, (5, 0));
        for (path, before) in theirs.iter().zip(&before) {
            assert_eq!(&fs::read(path).unwrap(), before, "{}", path.display());
        }
    }

    /// Another build's cache goes once no alc has written it for
    /// `OTHER_BUILD_UNUSED`, and only the newest `OTHER_BUILDS_KEPT` of a
    /// source are kept however recent.
    #[test]
    fn another_builds_cache_goes_only_when_old_or_one_too_many() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let now = SystemTime::now();
        let made = |name: &str, age_days: u64| {
            let path = dir.join(name);
            fs::write(&path, name).unwrap();
            fs::write(lock_path(&path), b"").unwrap();
            set_modified(&path, now - Duration::from_secs(age_days * 86_400));
            path
        };
        let ours = made(&file_name(Source::Claude), 100);
        let recent = made("usage-claude.v3.1111111111111111.bin", 13);
        let stale = made("usage-claude.v3.2222222222222222.bin", 15);
        let codex = [1, 2, 3, 4].map(|day| made(&format!("usage-codex.v3.{day:016}.bin"), day));
        let unrelated = made("usage-stats-0011223344556677.v1.bin", 100);
        remove_leftovers_at(dir, now);
        assert!(ours.exists(), "this build's own cache is never a leftover");
        assert!(recent.exists() && lock_path(&recent).exists());
        assert!(!stale.exists() && !lock_path(&stale).exists());
        assert!(codex[..3].iter().all(|path| path.exists()));
        assert!(!codex[3].exists(), "the oldest past the bound");
        assert!(
            unrelated.exists(),
            "kept results are bounded by their own rule"
        );
    }

    /// An entry for a file no run has found for `ENTRY_UNUSED_DAYS` - here
    /// an explicitly named file read once - goes at the next save; one still
    /// found stays. Marking entries used dirties a clean run once a day at
    /// most.
    #[test]
    fn entries_unused_for_a_month_go_when_the_cache_is_saved() {
        let tree = Tree::new();
        let one_off = tree.config.parent().unwrap().join("elsewhere/once.jsonl");
        copy("claude/primary.jsonl", &one_off);
        let day = 20_000;
        let run = |day: u64, roots: &[PathBuf]| {
            let mut cache = SourceCache::open(&tree.config, Source::Claude, true);
            cache.set_today(day);
            read_claude_with(roots, &mut cache);
            let dirty = cache.dirty;
            cache.save();
            dirty
        };
        let mut with_one_off = tree.claude.clone();
        with_one_off.push(one_off.clone());
        assert!(run(day, &with_one_off));
        let entries = || {
            let cache = SourceCache::open(&tree.config, Source::Claude, true);
            (
                cache.len(),
                cache
                    .entries
                    .keys()
                    .any(|path| path.ends_with("once.jsonl")),
                cache.entries.values().map(|entry| entry.used).max(),
            )
        };
        assert_eq!(entries(), (6, true, Some(day)));
        // The same day again, nothing changed: nothing to save.
        assert!(!run(day, &tree.claude));
        // A later day: the entries found are marked used, once.
        assert!(run(day + 10, &tree.claude));
        assert!(!run(day + 10, &tree.claude));
        assert_eq!(entries(), (6, true, Some(day + 10)));
        // Thirty days since it was last found: still there.
        assert!(run(day + 30, &tree.claude));
        assert!(entries().1);
        // Past that, it goes with the next save.
        assert!(run(day + 31, &tree.claude));
        assert_eq!(entries(), (5, false, Some(day + 31)));
        let expected = serialized(&read_claude_with(
            &tree.claude,
            &mut SourceCache::disabled(),
        ));
        let mut cache = SourceCache::open(&tree.config, Source::Claude, true);
        assert_eq!(
            serialized(&read_claude_with(&tree.claude, &mut cache)),
            expected
        );
        assert_eq!(cache.reads(), (0, 0));
    }

    /// Temp files of a run killed while it wrote go when a cache is next
    /// saved; a temp file being written now, another build's recent cache,
    /// and anything not alc's, stay.
    #[test]
    fn leftovers_are_removed_when_a_cache_is_saved() {
        let tree = Tree::new();
        tree.check(true);
        let dir = cache_path(&tree.config, Source::Claude)
            .parent()
            .unwrap()
            .to_owned();
        let old = SystemTime::now() - Duration::from_secs(2 * 3600);
        let made = |name: &str, when: Option<SystemTime>| {
            let path = dir.join(name);
            fs::write(&path, b"partial").unwrap();
            if let Some(when) = when {
                set_modified(&path, when);
            }
            path
        };
        let killed = made(".usage-claude.v2.bin.0123456789abcdef01.tmp", Some(old));
        let killed_stats = made(".usage-stats-0011223344556677.v1.bin.ab.tmp", Some(old));
        let writing = made(".usage-codex.v2.bin.fedcba987654321001.tmp", None);
        let older_format = made("usage-claude.v1.bin", None);
        let long_unused = made(
            "usage-claude.v2.bin",
            Some(SystemTime::now() - OTHER_BUILD_UNUSED - Duration::from_secs(60)),
        );
        let foreign = made("notes.tmp", Some(old));
        append(
            &tree.claude_file("a/primary.jsonl"),
            &claude_row("msg-leftover", "2026-01-04T00:00:00Z", 5),
        );
        tree.check(true);
        assert!(!killed.exists() && !killed_stats.exists());
        assert!(
            older_format.exists(),
            "another build's recent cache was removed"
        );
        assert!(!long_unused.exists());
        assert!(writing.exists(), "a temp file in use was removed");
        assert!(foreign.exists(), "a file that is not alc's was removed");
    }

    /// A `--no-cache` run repairs the cache (here, after a same-size
    /// rewrite with its time put back: the one change no stamp sees). A run
    /// that read the cache before the repair and saves after it - a hub's
    /// report that started first - must not put the stale entry back.
    #[test]
    fn a_run_that_read_the_cache_before_a_repair_does_not_undo_it() {
        let tree = Tree::new();
        let path = tree.claude_file("c/stale.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            claude_row("msg-stale-1", "2026-01-04T00:00:00Z", 11)
                + &claude_row("msg-stale-2", "2026-01-04T00:00:00Z", 12),
        )
        .unwrap();
        tree.check(true);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let label = "\"output_tokens\":";
        let at = text.find(label).unwrap() + label.len();
        let mut bytes = text.into_bytes();
        bytes[at] = if bytes[at] == b'1' { b'2' } else { b'1' };
        fs::write(&path, &bytes).unwrap();
        set_modified(&path, before);
        // Something else changed too, so the stale run has something to save.
        append(
            &tree.claude_file("b/api-error.jsonl"),
            &claude_row("msg-other", "2026-01-04T00:00:00Z", 5),
        );
        let expected = serialized(&read_claude_with(
            &tree.claude,
            &mut SourceCache::disabled(),
        ));

        let mut stale = SourceCache::open(&tree.config, Source::Claude, true);
        let read = read_claude_with(&tree.claude, &mut stale);
        assert_ne!(serialized(&read), expected, "the change was seen after all");
        assert_eq!(epoch(&tree.config, Source::Claude), 0);
        let mut repair = SourceCache::open(&tree.config, Source::Claude, false);
        assert_eq!(
            serialized(&read_claude_with(&tree.claude, &mut repair)),
            expected
        );
        repair.save();
        assert_eq!(epoch(&tree.config, Source::Claude), 1);
        stale.save();

        let mut cache = SourceCache::open(&tree.config, Source::Claude, true);
        let read = read_claude_with(&tree.claude, &mut cache);
        assert_eq!(serialized(&read), expected, "the repair was undone");
        assert_eq!(cache.reads(), (0, 0));
        // Runs after the repair save as before.
        append(
            &tree.claude_file("b/api-error.jsonl"),
            &claude_row("msg-later", "2026-01-05T00:00:00Z", 6),
        );
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 1));
        let (claude, _) = tree.check(true);
        assert_eq!(claude, (0, 0));
        assert_eq!(epoch(&tree.config, Source::Claude), 1);
    }

    #[test]
    fn a_missing_config_directory_is_never_created() {
        let tree = Tree::new();
        let missing = tree.config.join("absent");
        let expected = serialized(&read_claude_with(
            &tree.claude,
            &mut SourceCache::disabled(),
        ));
        let mut cache = SourceCache::open(&missing, Source::Claude, true);
        assert_eq!(
            serialized(&read_claude_with(&tree.claude, &mut cache)),
            expected
        );
        cache.save();
        assert!(!missing.exists());
    }

    #[test]
    fn parallel_map_keeps_input_order() {
        let items: Vec<u64> = (0..1000).collect();
        let doubled = parallel_map(&items, |value| {
            if value % 7 == 0 {
                std::thread::sleep(Duration::from_micros(50));
            }
            value * 2
        });
        assert_eq!(
            doubled,
            items.iter().map(|value| value * 2).collect::<Vec<_>>()
        );
    }
}
