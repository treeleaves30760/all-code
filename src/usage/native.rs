//! Read-only, metadata-only readers for explicitly selected native JSONL roots.
//!
//! Supported upstream schemas and synthetic examples live in
//! `tests/fixtures/usage-native/README.md`. Neither reader resolves login/config
//! directories or retains prompt/tool/message content, and neither writes
//! anything. A caller may hand them a [`SourceCache`]: the per-file usage
//! metadata of an earlier read, which they reuse only where a file provably has
//! not changed and update in memory; persisting it is the caller's business
//! (see `native_cache`). Row hashes never enter that cache.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::Agent;

use super::native_cache::{
    Change, Decoder, Encoder, FileDiagnostics, FileRead, LineState, SourceCache, Stamp,
    decode_diagnostics, encode_diagnostics, parallel_map, read_fresh,
};
use super::records::{
    Billing, CorrelationId, Granularity, InputBasis, Outcome, ReadResult, Source,
    SourceDiagnostics, TokenCounts, UsageRecord,
};

/// `roots` are transcript directories (normally Claude's `projects`), or explicit
/// JSONL files. Descendant and root symlinks are deliberately not followed.
#[cfg(test)]
pub(crate) fn read_claude(roots: &[PathBuf]) -> ReadResult {
    read_claude_with(roots, &mut SourceCache::disabled())
}

/// [`read_claude`], reusing and updating `cache` for unchanged files.
pub(crate) fn read_claude_with(roots: &[PathBuf], cache: &mut SourceCache) -> ReadResult {
    let mut diagnostics = SourceDiagnostics::new(Source::Claude);
    let (files, scanned) = history_files(roots, &mut diagnostics);
    let reads: Vec<(FileRead<ClaudeLines>, Change)> =
        parallel_map(&files, |(path, stamp)| cache.read(path, *stamp));
    let mut kept = Vec::with_capacity(files.len());
    let mut changes = Vec::with_capacity(files.len());
    for ((path, _), (read, change)) in files.into_iter().zip(reads) {
        kept.push(read);
        changes.push((path, change));
    }
    cache.apply(changes, &scanned);
    merge_claude(kept, diagnostics).result
}

/// The part of [`read_claude_with`] after the files are read: `reads` in
/// path order, `diagnostics` holding whatever discovery reported. Also what a
/// set of files that shares nothing with any other file is read with alone
/// (`query::kept`).
pub(crate) fn merge_claude(
    reads: Vec<FileRead<ClaudeLines>>,
    mut diagnostics: SourceDiagnostics,
) -> Merged {
    let mut candidates = Vec::new();
    let mut file_warnings = Vec::with_capacity(reads.len());
    for mut read in reads {
        diagnostics.files += 1;
        file_warnings.push(read.warning_sequence());
        read.merge_into(&mut diagnostics);
        candidates.append(&mut read.state.candidates);
    }

    // uuid identifies a transcript content block, NOT an API request. Messages
    // IDs survive forks/copies and are therefore deliberately not session-scoped.
    // Only looked up, never iterated: a hash map gives the same answers.
    let mut request_messages: HashMap<String, BTreeSet<String>> = HashMap::new();
    for candidate in &candidates {
        if let (Some(request), Some(message)) = (&candidate.request_id, &candidate.message_id) {
            request_messages
                .entry(request.clone())
                .or_default()
                .insert(message.clone());
        }
    }
    let mut identified: BTreeMap<(String, String), ClaudeCandidate> = BTreeMap::new();
    let mut unidentified = Vec::new();
    for mut candidate in candidates {
        if candidate.record.granularity == Granularity::Checkpoint {
            unidentified.push(candidate.record);
            continue;
        }
        let messages = candidate
            .request_id
            .as_ref()
            .and_then(|id| request_messages.get(id));
        let message_id = candidate.message_id.clone().or_else(|| {
            messages
                .filter(|ids| ids.len() == 1)
                .and_then(|ids| ids.first().cloned())
        });
        if let Some(id) = message_id {
            candidate.record.ids.push(correlation("messages", &id));
            if let Some(request) = &candidate.request_id {
                if messages.is_none_or(|ids| ids.len() <= 1) {
                    candidate
                        .record
                        .ids
                        .push(correlation("claude-request", request));
                } else {
                    record_warn(
                        &mut candidate.record,
                        "a request ID names multiple messages; only message IDs are used",
                    );
                }
            }
            insert_claude(&mut identified, ("messages".into(), id), candidate);
        } else if let Some(request) = candidate.request_id.clone() {
            if messages.is_some_and(|ids| ids.len() > 1) {
                checkpoint(
                    &mut candidate.record,
                    "Claude usage without a message ID has an ambiguous request ID",
                );
                unidentified.push(candidate.record);
            } else {
                candidate
                    .record
                    .ids
                    .push(correlation("claude-request", &request));
                insert_claude(
                    &mut identified,
                    ("claude-request".into(), request),
                    candidate,
                );
            }
        } else {
            checkpoint(
                &mut candidate.record,
                "Claude usage has no stable request or message ID",
            );
            unidentified.push(candidate.record);
        }
    }
    let mut records: Vec<_> = identified
        .into_values()
        .map(|candidate| candidate.record)
        .collect();
    records.extend(unidentified);
    Merged {
        result: finish(records, diagnostics),
        file_warnings,
        overlapping: Vec::new(),
    }
}

/// `roots` normally contain Codex's `sessions` and `archived_sessions` directories.
/// Cumulative histories are folded in full, before a caller applies date filters.
#[cfg(test)]
pub(crate) fn read_codex(roots: &[PathBuf]) -> ReadResult {
    read_codex_with(roots, &mut SourceCache::disabled())
}

/// [`read_codex`], reusing and updating `cache` for unchanged files.
pub(crate) fn read_codex_with(roots: &[PathBuf], cache: &mut SourceCache) -> ReadResult {
    let mut diagnostics = SourceDiagnostics::new(Source::Codex);
    let (files, scanned) = history_files(roots, &mut diagnostics);
    let (reads, changes): (Vec<FileRead<CodexLines>>, Vec<Change>) =
        parallel_map(&files, |(path, stamp)| cache.read(path, *stamp))
            .into_iter()
            .unzip();
    let paths: Vec<PathBuf> = files.into_iter().map(|(path, _)| path).collect();
    cache.apply(paths.iter().cloned().zip(changes).collect(), &scanned);
    merge_codex(&paths, reads, diagnostics).result
}

/// A merge's result, and where each of its source-level warnings was first
/// raised, so that warnings of separately merged sets of files can be put in
/// the order one merge of all of them gives (`query::kept`).
pub(crate) struct Merged {
    pub result: ReadResult,
    /// Each file's own warnings, in the order the merge added them, one list
    /// per file in input order.
    pub file_warnings: Vec<Vec<String>>,
    /// Codex sessions whose files could not be reconciled, in the order their
    /// warning was raised.
    pub overlapping: Vec<String>,
}

/// The part of [`read_codex_with`] after the files are read: `reads` of
/// `paths`, in path order, and `diagnostics` holding whatever discovery
/// reported. Also what a set of files that shares nothing with any other
/// file is read with alone (`query::kept`).
pub(crate) fn merge_codex(
    paths: &[PathBuf],
    mut reads: Vec<FileRead<CodexLines>>,
    mut diagnostics: SourceDiagnostics,
) -> Merged {
    // Copy detection compares SHA-256 hashes of every row, which are never
    // cached. A session found in more than one file is read again in full,
    // with hashing, so that comparison sees exactly what an uncached read does.
    loop {
        let mut by_session: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, read) in reads.iter().enumerate() {
            if let Some(id) = read.state.session_id() {
                by_session.entry(id).or_default().push(index);
            }
        }
        let unhashed: Vec<usize> = by_session
            .into_values()
            .filter(|indices| indices.len() > 1)
            .flatten()
            .filter(|index| reads[*index].state.hashes.is_none())
            .collect();
        if unhashed.is_empty() {
            break;
        }
        let again = parallel_map(&unhashed, |index| {
            read_fresh(
                &paths[*index],
                CodexLines {
                    hashes: Some(Vec::new()),
                    ..CodexLines::default()
                },
            )
        });
        for (index, read) in unhashed.into_iter().zip(again) {
            reads[index] = read;
        }
    }

    let mut sessions: BTreeMap<String, Vec<CodexFile>> = BTreeMap::new();
    let mut unidentified = Vec::new();
    let mut overlapping = Vec::new();
    let mut file_warnings = Vec::with_capacity(reads.len());
    for mut read in reads {
        diagnostics.files += 1;
        file_warnings.push(read.warning_sequence());
        read.merge_into(&mut diagnostics);
        let complete = read.complete();
        let file = read.state.finish(complete);
        if let Some(id) = file
            .meta
            .as_ref()
            .and_then(|meta| metadata(meta.id.clone()))
        {
            sessions.entry(id).or_default().push(file);
        } else {
            unidentified.push(file);
        }
    }

    let mut requests: BTreeMap<String, UsageRecord> = BTreeMap::new();
    let mut records = Vec::new();
    for (session, files) in sessions {
        // An archive/truncated copy is reconciled only by a complete identical
        // prefix of actual source events, not by timestamps and token values.
        let longest = files
            .iter()
            .enumerate()
            .max_by_key(|(index, file)| (file.lines, std::cmp::Reverse(*index)))
            .map(|(index, _)| index)
            .unwrap_or(0);
        // One file is trivially its own prefix; several were hashed above.
        let compatible = files.len() == 1
            || files
                .iter()
                .all(|file| match (&files[longest].hashes, &file.hashes) {
                    (Some(longest), Some(hashes)) => longest.starts_with(hashes),
                    _ => false,
                });
        if compatible {
            if let Some(file) = files.into_iter().nth(longest) {
                fold_codex(file, false, &mut requests, &mut records);
            }
        } else {
            warn(&mut diagnostics, UNRECONCILED_SESSION);
            overlapping.push(session);
            for file in files {
                fold_codex(file, true, &mut requests, &mut records);
            }
        }
    }
    for file in unidentified {
        fold_codex(file, true, &mut requests, &mut records);
    }
    records.extend(requests.into_values());
    Merged {
        result: finish(records, diagnostics),
        file_warnings,
        overlapping,
    }
}

pub(crate) const UNRECONCILED_SESSION: &str =
    "Codex files for one session have unreconciled overlap; cumulative usage is checkpoint-only";

fn finish(mut records: Vec<UsageRecord>, mut diagnostics: SourceDiagnostics) -> ReadResult {
    records.sort_by(|a, b| {
        a.timestamp_ms
            .cmp(&b.timestamp_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a.ids.cmp(&b.ids))
            .then_with(|| a.model.cmp(&b.model))
    });
    diagnostics.records = records.len() as u64;
    diagnostics.ambiguous_records = records
        .iter()
        .filter(|record| {
            record.granularity == Granularity::Checkpoint || !record.warnings.is_empty()
        })
        .count() as u64;
    for record in &records {
        for warning in &record.warnings {
            warn(&mut diagnostics, warning);
        }
    }
    ReadResult {
        records,
        diagnostics: vec![diagnostics],
    }
}

fn timestamp_ms(value: &str) -> Option<u64> {
    u64::try_from(DateTime::parse_from_rfc3339(value).ok()?.timestamp_millis()).ok()
}

fn metadata(value: Option<String>) -> Option<String> {
    value.filter(|value| {
        !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
    })
}

fn correlation(protocol: &str, id: &str) -> CorrelationId {
    CorrelationId {
        protocol: protocol.into(),
        id: id.into(),
    }
}

fn warn(diagnostics: &mut SourceDiagnostics, message: &str) {
    if !diagnostics
        .warnings
        .iter()
        .any(|warning| warning == message)
    {
        diagnostics.warnings.push(message.into());
    }
}

fn record_warn(record: &mut UsageRecord, message: &str) {
    if !record.warnings.iter().any(|warning| warning == message) {
        record.warnings.push(message.into());
    }
}

fn checkpoint(record: &mut UsageRecord, message: &str) {
    record.granularity = Granularity::Checkpoint;
    record.billing = Billing::Unknown;
    record_warn(record, message);
}

fn validate_tokens(record: &mut UsageRecord) {
    let before = record.tokens.clone();
    record.tokens.validate();
    if record.tokens.cache_counters_differ(&before) {
        record_warn(record, "invalid native token subsets were left unknown");
    }
    if record.tokens.reasoning_tokens != before.reasoning_tokens {
        record_warn(record, "invalid native reasoning counter was left unknown");
    }
}

/// Every JSONL file under `roots`, by resolved path, with the stamp it was
/// found with (`None` when it has none to give); and the resolved directory
/// roots that were scanned.
pub(crate) type Discovered = (Vec<(PathBuf, Option<Stamp>)>, Vec<PathBuf>);

const MISSING: &str = "a native history root or entry is missing";
const UNREADABLE: &str = "a native history root or entry could not be read";
const SYMLINK: &str = "native history symlinks were not followed";

/// The walk's findings in the order a sequential scan meets them.
enum Walked {
    Warning(&'static str),
    /// A JSONL file whose metadata is read after the walk.
    File(PathBuf),
}

fn stat_failure(error: &std::io::Error) -> &'static str {
    if error.kind() == std::io::ErrorKind::NotFound {
        MISSING
    } else {
        UNREADABLE
    }
}

fn history_files(roots: &[PathBuf], diagnostics: &mut SourceDiagnostics) -> Discovered {
    let mut walked = Vec::new();
    let mut scanned = Vec::new();
    let mut seen = BTreeSet::new();
    let mut roots = roots.to_vec();
    roots.sort();
    // An entry's type comes from its directory listing, which never follows a
    // link; only the JSONL files need their own metadata, and those are read
    // in parallel once the walk is done.
    let mut pending: Vec<(PathBuf, Option<PathBuf>, Option<fs::FileType>)> = roots
        .into_iter()
        .map(|path| (path, None::<PathBuf>, None))
        .collect();
    while let Some((path, boundary, listed)) = pending.pop() {
        let file_type = match listed {
            Some(file_type) => file_type,
            None => match fs::symlink_metadata(&path) {
                Ok(meta) => meta.file_type(),
                Err(error) => {
                    walked.push(Walked::Warning(stat_failure(&error)));
                    continue;
                }
            },
        };
        if file_type.is_symlink() {
            walked.push(Walked::Warning(SYMLINK));
            continue;
        }
        // A child was listed from its parent's resolved path and is not a
        // symlink (checked above), so it already is its resolved path; only a
        // root needs resolving.
        let canonical = if boundary.is_some() {
            path
        } else {
            match fs::canonicalize(&path) {
                Ok(canonical) => canonical,
                Err(_) => {
                    walked.push(Walked::Warning(
                        "a native history root or entry could not be resolved",
                    ));
                    continue;
                }
            }
        };
        if boundary
            .as_ref()
            .is_some_and(|boundary| !canonical.starts_with(boundary))
        {
            walked.push(Walked::Warning(
                "a native history entry resolved outside its selected root",
            ));
            continue;
        }
        if file_type.is_file() {
            // Deduplicated when its metadata is in, as the scan meets it.
            if canonical
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                walked.push(Walked::File(canonical));
            }
            continue;
        }
        if !seen.insert(canonical.clone()) {
            continue;
        }
        if file_type.is_dir() {
            let boundary = boundary.unwrap_or_else(|| {
                scanned.push(canonical.clone());
                canonical.clone()
            });
            match fs::read_dir(canonical) {
                Ok(entries) => {
                    let mut children = Vec::new();
                    for entry in entries {
                        match entry {
                            Ok(entry) => {
                                let listed = entry.file_type().ok();
                                children.push((entry.path(), listed));
                            }
                            Err(_) => walked.push(Walked::Warning(
                                "a native history directory entry could not be read",
                            )),
                        }
                    }
                    children.sort_by(|a, b| a.0.cmp(&b.0));
                    pending.extend(
                        children
                            .into_iter()
                            .rev()
                            .map(|(path, listed)| (path, Some(boundary.clone()), listed)),
                    );
                }
                Err(_) => walked.push(Walked::Warning(
                    "a native history directory could not be read",
                )),
            }
        }
    }

    let paths: Vec<&PathBuf> = walked
        .iter()
        .filter_map(|walked| match walked {
            Walked::File(path) => Some(path),
            Walked::Warning(_) => None,
        })
        .collect();
    let mut stats = parallel_map(&paths, |path| stat(path)).into_iter();
    let mut files = BTreeMap::new();
    for event in walked {
        match event {
            Walked::Warning(warning) => warn(diagnostics, warning),
            Walked::File(path) => match stats.next().expect("one stat per file") {
                Err(error) => warn(diagnostics, stat_failure(&error)),
                Ok(found) if found.symlink => warn(diagnostics, SYMLINK),
                Ok(found) => {
                    if seen.insert(path.clone()) && found.file {
                        files.insert(path, found.stamp);
                    }
                }
            },
        }
    }
    (files.into_iter().collect(), scanned)
}

/// [`history_files`], public: every JSONL file under `roots` with its stamp,
/// the scanned roots, and the warnings a scan raises, in `diagnostics`.
pub(crate) fn discover(roots: &[PathBuf], diagnostics: &mut SourceDiagnostics) -> Discovered {
    history_files(roots, diagnostics)
}

/// What discovery needs to know about one listed file, as
/// `fs::symlink_metadata` would tell it.
struct Found {
    symlink: bool,
    file: bool,
    stamp: Option<Stamp>,
}

fn found(meta: &fs::Metadata) -> Found {
    Found {
        symlink: meta.file_type().is_symlink(),
        file: meta.is_file(),
        stamp: Stamp::of(meta),
    }
}

/// `fs::symlink_metadata`, reduced to [`Found`].
///
/// On Windows an ordinary file is asked with one `GetFileAttributesExW`
/// rather than opened, queried and closed, which costs a quarter less per
/// file here (6,000 files: 110 ms against 150 ms, one after the other) and is
/// what bounds an unchanged report. It reports the file's current size and
/// times even while a writer holds it open, where a directory listing does
/// not (measured 2026-12-04: a listing said 6 bytes for a file holding 5,007
/// through an open handle; this call said 5,007), so a growing transcript is
/// never mistaken for an unchanged one. Anything with a reparse point, and
/// any failure, is asked the standard way, so links and errors are judged
/// exactly as before.
fn stat(path: &Path) -> std::io::Result<Found> {
    #[cfg(windows)]
    if let Some(found) = stat_attributes(path) {
        return Ok(found);
    }
    fs::symlink_metadata(path).map(|meta| found(&meta))
}

#[cfg(windows)]
fn stat_attributes(path: &Path) -> Option<Found> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesExW,
        GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a zeroed WIN32_FILE_ATTRIBUTE_DATA is a valid value, `wide` is
    // NUL-terminated, and the call writes at most one such structure.
    let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileAttributesExW(wide.as_ptr(), GetFileExInfoStandard, (&raw mut data).cast())
    };
    if ok == 0 || data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let time = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    let created = time(
        data.ftCreationTime.dwHighDateTime,
        data.ftCreationTime.dwLowDateTime,
    );
    let written = time(
        data.ftLastWriteTime.dwHighDateTime,
        data.ftLastWriteTime.dwLowDateTime,
    );
    // FILETIME counts 100 ns intervals from 1601; `SystemTime` before 1970
    // has no duration since the epoch, as `Stamp::of` finds.
    const UNIX_EPOCH_INTERVALS: u64 = 116_444_736_000_000_000;
    let stamp = written
        .checked_sub(UNIX_EPOCH_INTERVALS)
        .map(|since| Stamp {
            identity: (created, 0),
            size: time(data.nFileSizeHigh, data.nFileSizeLow),
            modified: (since / 10_000_000, ((since % 10_000_000) * 100) as u32),
        });
    Some(Found {
        symlink: false,
        file: data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0,
        stamp,
    })
}

// Files are read by `native_cache`: it rechecks after discovery that each one
// is still a regular file, so no symlink is traversed, including a file
// renamed to a symlink between the directory scan and its read.

/// One Claude transcript's rows, as the reader extracts them.
#[derive(Default)]
pub(crate) struct ClaudeLines {
    candidates: Vec<ClaudeCandidate>,
    diagnostics: FileDiagnostics,
}

/// A stable 64-bit name for an identifier a record carries (FNV-1a), for
/// telling which history files can affect each other's records
/// (`query::kept`). Two different identifiers that happen to share a name
/// only make two files be read together that need not be; nothing is ever
/// counted differently because of it.
pub(crate) fn identifier(kind: u8, namespace: &str, id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    };
    eat(kind);
    for byte in namespace.bytes() {
        eat(byte);
    }
    eat(0xff);
    for byte in id.bytes() {
        eat(byte);
    }
    hash
}

/// [`identifier`] kinds: a correlation ID (`protocol`, `id`), which joins
/// records across files and sources; and a session ID, which the report
/// counts once however many files name it.
pub(crate) const CORRELATION: u8 = 1;
pub(crate) const SESSION: u8 = 2;

impl ClaudeLines {
    /// Every identifier through which this file's rows can meet another
    /// file's: the message and request IDs the merge and `reconcile` join
    /// on, and the session ID.
    pub(crate) fn identifiers(&self, out: &mut Vec<u64>) {
        for candidate in &self.candidates {
            if let Some(id) = &candidate.message_id {
                out.push(identifier(CORRELATION, "messages", id));
            }
            if let Some(id) = &candidate.request_id {
                out.push(identifier(CORRELATION, "claude-request", id));
            }
            if let Some(id) = &candidate.record.session_id {
                out.push(identifier(SESSION, "", id));
            }
            for id in &candidate.record.ids {
                out.push(identifier(CORRELATION, &id.protocol, &id.id));
            }
        }
    }
}

impl CodexLines {
    /// Every identifier through which this rollout's rows can meet another
    /// file's: its session ID (files of one session are reconciled with each
    /// other), each response ID (responses are deduplicated across files and
    /// joined by `reconcile`), and each thread a request names.
    pub(crate) fn identifiers(&self, out: &mut Vec<u64>) {
        if let Some(id) = self.meta.as_ref().and_then(|meta| meta.id.as_deref()) {
            out.push(identifier(SESSION, "", id));
        }
        for stamped in &self.events {
            if let CodexEvent::Request(request) = &stamped.event {
                if let Some(id) = &request.response_id {
                    out.push(identifier(CORRELATION, "responses", id));
                }
                if let Some(id) = &request.thread_id {
                    out.push(identifier(SESSION, "", id));
                }
            }
        }
    }
}

impl LineState for ClaudeLines {
    fn diagnostics(&mut self) -> &mut FileDiagnostics {
        &mut self.diagnostics
    }

    fn line(&mut self, line: &[u8]) {
        let diagnostics = &mut self.diagnostics;
        let header = match serde_json::from_slice::<NativeHeader>(line) {
            Ok(header) => header,
            Err(_) => {
                diagnostics.skipped_lines += 1;
                diagnostics.warn("malformed native JSONL rows were skipped");
                return;
            }
        };
        if header.kind != "assistant" {
            if !matches!(
                header.kind.as_str(),
                "user"
                    | "system"
                    | "progress"
                    | "summary"
                    | "file-history-snapshot"
                    | "queue-operation"
                    | "attachment"
            ) {
                diagnostics.unsupported_records += 1;
            }
            return;
        }
        let row = match serde_json::from_slice::<ClaudeRow>(line) {
            Ok(row) => row,
            Err(_) => {
                diagnostics.skipped_lines += 1;
                diagnostics.warn("malformed native JSONL rows were skipped");
                return;
            }
        };
        let ClaudeRow {
            timestamp,
            session_id,
            request_id,
            is_api_error_message,
            message,
        } = row;

        let Some(timestamp_ms) = timestamp.as_deref().and_then(timestamp_ms) else {
            diagnostics.skipped_lines += 1;
            diagnostics.warn("native usage has a missing or invalid RFC3339 timestamp");
            return;
        };
        let Some(message) = message else {
            diagnostics.unsupported_records += 1;
            return;
        };
        let Some(usage) = message.usage else {
            diagnostics.unsupported_records += 1;
            return;
        };
        let mut record = UsageRecord::new(Source::Claude, Agent::Claude, timestamp_ms);
        record.session_id = metadata(session_id);
        record.model = metadata(message.model);
        record.billing = Billing::ApiEquivalent;
        record.tokens = TokenCounts {
            input_tokens: usage.input_tokens,
            input_basis: InputBasis::Separate,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_input_tokens,
            cache_write_tokens: usage.cache_creation_input_tokens,
            cache_write_5m_tokens: usage
                .cache_creation
                .as_ref()
                .and_then(|c| c.ephemeral_5m_input_tokens),
            cache_write_1h_tokens: usage
                .cache_creation
                .as_ref()
                .and_then(|c| c.ephemeral_1h_input_tokens),
            ..TokenCounts::default()
        };
        record.service_tier = metadata(usage.service_tier);
        validate_tokens(&mut record);
        record.outcome = if is_api_error_message {
            Outcome::Failed
        } else {
            match message.stop_reason.as_deref() {
                Some("end_turn" | "tool_use" | "stop_sequence" | "pause_turn" | "refusal") => {
                    Outcome::Completed
                }
                Some("max_tokens") => Outcome::Truncated,
                Some("model_context_window_exceeded") => Outcome::Incomplete,
                _ => Outcome::Unknown,
            }
        };
        if is_api_error_message {
            // Claude creates these transcript placeholders locally, with a
            // fabricated message ID and zero usage. Neither is API evidence.
            record.tokens = TokenCounts {
                input_basis: InputBasis::Separate,
                ..TokenCounts::default()
            };
            record.model = None;
            record.service_tier = None;
            checkpoint(
                &mut record,
                "Claude API-error transcript placeholder has no measured usage",
            );
        }
        self.candidates.push(ClaudeCandidate {
            message_id: if is_api_error_message {
                None
            } else {
                metadata(message.id)
            },
            request_id: if is_api_error_message {
                None
            } else {
                metadata(request_id)
            },
            authoritative: message.stop_reason.is_some(),
            record,
        });
    }

    fn encode(&self) -> Option<Vec<u8>> {
        let mut encoder = Encoder::default();
        encode_diagnostics(&mut encoder, &self.diagnostics);
        encoder.u64(self.candidates.len() as u64);
        for candidate in &self.candidates {
            let record = &candidate.record;
            // Only what a Claude row can set is stored; anything else means
            // the reader changed without the cache format, so do not cache.
            if record.source != Source::Claude
                || record.agent != Agent::Claude
                || record.profile.is_some()
                || record.provider.is_some()
                || record.endpoint.is_some()
                || record.account_id.is_some()
                || !record.ids.is_empty()
                || record.timing.is_some()
                || record.failover_from.is_some()
            {
                return None;
            }
            encoder.opt_str(candidate.message_id.as_deref());
            encoder.opt_str(candidate.request_id.as_deref());
            encoder.bool(candidate.authoritative);
            encoder.u64(record.timestamp_ms);
            encoder.opt_str(record.session_id.as_deref());
            encoder.opt_str(record.model.as_deref());
            encoder.opt_str(record.service_tier.as_deref());
            encode_tokens(&mut encoder, &record.tokens);
            encoder.u64(match record.outcome {
                Outcome::Completed => 0,
                Outcome::Incomplete => 1,
                Outcome::Failed => 2,
                Outcome::Cancelled => 3,
                Outcome::TimedOut => 4,
                Outcome::Truncated => 5,
                Outcome::Unknown => 6,
            });
            encoder.u64(match record.granularity {
                Granularity::Request => 0,
                Granularity::CumulativeDelta => 1,
                Granularity::Checkpoint => 2,
            });
            encoder.u64(match record.billing {
                Billing::Api => 0,
                Billing::ApiEquivalent => 1,
                Billing::Unknown => 2,
            });
            encoder.strs(&record.warnings);
        }
        Some(encoder.finish())
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut decoder = Decoder::new(bytes)?;
        let diagnostics = decode_diagnostics(&mut decoder)?;
        let count = decoder.count()?;
        let mut candidates = Vec::with_capacity(count);
        for _ in 0..count {
            let message_id = decoder.opt_string()?;
            let request_id = decoder.opt_string()?;
            let authoritative = decoder.bool()?;
            let mut record = UsageRecord::new(Source::Claude, Agent::Claude, decoder.u64()?);
            record.session_id = decoder.opt_string()?;
            record.model = decoder.opt_string()?;
            record.service_tier = decoder.opt_string()?;
            record.tokens = decode_tokens(&mut decoder)?;
            record.outcome = match decoder.u64()? {
                0 => Outcome::Completed,
                1 => Outcome::Incomplete,
                2 => Outcome::Failed,
                3 => Outcome::Cancelled,
                4 => Outcome::TimedOut,
                5 => Outcome::Truncated,
                6 => Outcome::Unknown,
                _ => return None,
            };
            record.granularity = match decoder.u64()? {
                0 => Granularity::Request,
                1 => Granularity::CumulativeDelta,
                2 => Granularity::Checkpoint,
                _ => return None,
            };
            record.billing = match decoder.u64()? {
                0 => Billing::Api,
                1 => Billing::ApiEquivalent,
                2 => Billing::Unknown,
                _ => return None,
            };
            record.warnings = decoder.strings()?;
            candidates.push(ClaudeCandidate {
                message_id,
                request_id,
                authoritative,
                record,
            });
        }
        decoder.finished().then_some(Self {
            candidates,
            diagnostics,
        })
    }
}

fn encode_tokens(encoder: &mut Encoder, tokens: &TokenCounts) {
    encoder.bool(tokens.input_basis == InputBasis::Separate);
    for value in [
        tokens.input_tokens,
        tokens.output_tokens,
        tokens.cache_read_tokens,
        tokens.cache_write_tokens,
        tokens.cache_write_5m_tokens,
        tokens.cache_write_1h_tokens,
        tokens.reasoning_tokens,
        tokens.total_tokens,
    ] {
        encoder.opt_u64(value);
    }
}

fn decode_tokens(decoder: &mut Decoder<'_>) -> Option<TokenCounts> {
    Some(TokenCounts {
        input_basis: if decoder.bool()? {
            InputBasis::Separate
        } else {
            InputBasis::Inclusive
        },
        input_tokens: decoder.opt_u64()?,
        output_tokens: decoder.opt_u64()?,
        cache_read_tokens: decoder.opt_u64()?,
        cache_write_tokens: decoder.opt_u64()?,
        cache_write_5m_tokens: decoder.opt_u64()?,
        cache_write_1h_tokens: decoder.opt_u64()?,
        reasoning_tokens: decoder.opt_u64()?,
        total_tokens: decoder.opt_u64()?,
    })
}

// Two-pass typed parsing first chooses a schema from a tiny header, then reads
// only its metadata fields. No serde internally tagged/flattened value buffer is
// used: ignored prompt/tool/message payloads are skipped rather than retained.
#[derive(Deserialize)]
struct NativeHeader {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct ClaudeRow {
    timestamp: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(default, rename = "isApiErrorMessage")]
    is_api_error_message: bool,
    message: Option<ClaudeMessage>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_creation: Option<ClaudeCacheCreation>,
    service_tier: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeCacheCreation {
    ephemeral_5m_input_tokens: Option<u64>,
    ephemeral_1h_input_tokens: Option<u64>,
}

struct ClaudeCandidate {
    message_id: Option<String>,
    request_id: Option<String>,
    authoritative: bool,
    record: UsageRecord,
}

fn insert_claude(
    records: &mut BTreeMap<(String, String), ClaudeCandidate>,
    key: (String, String),
    mut candidate: ClaudeCandidate,
) {
    if let Some(previous) = records.get_mut(&key) {
        let conflicting_model = previous.record.model.is_some()
            && candidate.record.model.is_some()
            && previous.record.model != candidate.record.model;
        let replace = (candidate.authoritative, candidate.record.timestamp_ms)
            >= (previous.authoritative, previous.record.timestamp_ms);
        let stable_ids: BTreeSet<_> = previous
            .record
            .ids
            .iter()
            .chain(candidate.record.ids.iter())
            .cloned()
            .collect();
        if replace {
            candidate.record.ids = stable_ids.into_iter().collect();
            if conflicting_model {
                candidate.record.model = None;
                record_warn(
                    &mut candidate.record,
                    "copies of one Claude message disagree on model metadata",
                );
            }
            // Preserve an already-discovered conflict when an additional copy
            // arrives; a copied session must not repair ambiguous metadata.
            if previous
                .record
                .warnings
                .iter()
                .any(|warning| warning == "copies of one Claude message disagree on model metadata")
            {
                candidate.record.model = None;
                record_warn(
                    &mut candidate.record,
                    "copies of one Claude message disagree on model metadata",
                );
            }
            *previous = candidate;
        } else {
            previous.record.ids = stable_ids.into_iter().collect();
            if conflicting_model {
                previous.record.model = None;
                record_warn(
                    &mut previous.record,
                    "copies of one Claude message disagree on model metadata",
                );
            }
        }
    } else {
        records.insert(key, candidate);
    }
}

#[derive(Deserialize)]
struct CodexEnvelope<T> {
    timestamp: Option<String>,
    ordinal: Option<u64>,
    payload: T,
}

#[derive(Deserialize)]
struct CodexEventHeader {
    payload: NativeHeader,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
struct CodexMeta {
    id: Option<String>,
    model_provider: Option<String>,
    forked_from_id: Option<String>,
    parent_thread_id: Option<String>,
    subagent_history_start_ordinal: Option<u64>,
    history_base: Option<CodexHistoryBase>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
struct CodexHistoryBase {
    end_ordinal_exclusive: Option<u64>,
}

#[derive(Deserialize)]
struct CodexTurnContext {
    turn_id: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize)]
struct CodexRequest {
    thread_id: Option<String>,
    turn_id: Option<String>,
    response_id: Option<String>,
    usage: Option<CodexUsage>,
    thread_token_usage: Option<CodexUsage>,
}

#[derive(Deserialize)]
struct CodexTokenCount {
    info: Option<CodexUsageInfo>,
}

#[derive(Deserialize)]
struct CodexUsageInfo {
    total_token_usage: Option<CodexUsage>,
    last_token_usage: Option<CodexUsage>,
    model_context_window: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
struct CodexUsage {
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

impl CodexUsage {
    fn tokens(&self) -> TokenCounts {
        TokenCounts {
            input_tokens: self.input_tokens,
            input_basis: InputBasis::Inclusive,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cached_input_tokens,
            // Even though upstream serde defaults historical cache writes to
            // zero, an unversioned transcript does not prove it measured zero.
            cache_write_tokens: self.cache_write_input_tokens,
            reasoning_tokens: self.reasoning_output_tokens,
            total_tokens: self.total_tokens,
            ..TokenCounts::default()
        }
    }

    fn is_zero(&self) -> bool {
        self.input_tokens == Some(0)
            && self.output_tokens == Some(0)
            && self.total_tokens.is_none_or(|total| total == 0)
            && [
                self.cached_input_tokens,
                self.cache_write_input_tokens,
                self.reasoning_output_tokens,
            ]
            .into_iter()
            .flatten()
            .all(|value| value == 0)
    }

    fn has_billable_components(&self) -> bool {
        [
            self.input_tokens,
            self.output_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
        ]
        .into_iter()
        .flatten()
        .any(|value| value > 0)
    }

    fn artificial_total(&self, context_window: Option<u64>) -> bool {
        self.total_tokens.is_some_and(|total| total > 0)
            && self.input_tokens == Some(0)
            && self.output_tokens == Some(0)
            && (context_window == self.total_tokens || !self.has_billable_components())
    }

    fn delta(&self, previous: &Self) -> Option<Self> {
        fn subtract(current: Option<u64>, previous: Option<u64>) -> Option<Option<u64>> {
            match (current, previous) {
                (Some(current), Some(previous)) => Some(Some(current.checked_sub(previous)?)),
                _ => Some(None),
            }
        }
        Some(Self {
            input_tokens: subtract(self.input_tokens, previous.input_tokens)?,
            cached_input_tokens: subtract(self.cached_input_tokens, previous.cached_input_tokens)?,
            cache_write_input_tokens: subtract(
                self.cache_write_input_tokens,
                previous.cache_write_input_tokens,
            )?,
            output_tokens: subtract(self.output_tokens, previous.output_tokens)?,
            reasoning_output_tokens: subtract(
                self.reasoning_output_tokens,
                previous.reasoning_output_tokens,
            )?,
            total_tokens: subtract(self.total_tokens, previous.total_tokens)?,
        })
    }

    fn sum(values: &[Self]) -> Option<Self> {
        fn add(values: &[CodexUsage], field: impl Fn(&CodexUsage) -> Option<u64>) -> Option<u64> {
            values
                .iter()
                .try_fold(0_u64, |sum, value| sum.checked_add(field(value)?))
        }
        (!values.is_empty()).then(|| Self {
            input_tokens: add(values, |usage| usage.input_tokens),
            cached_input_tokens: add(values, |usage| usage.cached_input_tokens),
            cache_write_input_tokens: add(values, |usage| usage.cache_write_input_tokens),
            output_tokens: add(values, |usage| usage.output_tokens),
            reasoning_output_tokens: add(values, |usage| usage.reasoning_output_tokens),
            total_tokens: add(values, |usage| usage.total_tokens),
        })
    }
}

enum CodexEvent {
    Context(CodexTurnContext),
    Request(CodexRequest),
    Total(CodexUsageInfo),
    Gap,
}

struct StampedCodexEvent {
    timestamp_ms: u64,
    ordinal: Option<u64>,
    index: usize,
    event: CodexEvent,
}

struct CodexFile {
    meta: Option<CodexMeta>,
    meta_conflict: bool,
    /// Rows read; each event's index counts them.
    lines: usize,
    /// SHA-256 of every row, kept only when a session spans several files.
    hashes: Option<Vec<[u8; 32]>>,
    events: Vec<StampedCodexEvent>,
    incomplete_read: bool,
}

/// One Codex rollout's rows, as the reader extracts them, in file order.
#[derive(Default)]
pub(crate) struct CodexLines {
    meta: Option<CodexMeta>,
    meta_conflict: bool,
    lines: usize,
    last_timestamp: u64,
    /// Requested by setting `Some`; in memory only and never cached.
    hashes: Option<Vec<[u8; 32]>>,
    events: Vec<StampedCodexEvent>,
    diagnostics: FileDiagnostics,
}

impl CodexLines {
    fn session_id(&self) -> Option<String> {
        self.meta
            .as_ref()
            .and_then(|meta| metadata(meta.id.clone()))
    }

    fn finish(self, complete: bool) -> CodexFile {
        let mut events = self.events;
        events.sort_by_key(|event| (event.timestamp_ms, event.index));
        CodexFile {
            meta: self.meta,
            meta_conflict: self.meta_conflict,
            lines: self.lines,
            hashes: self.hashes,
            events,
            // Oversized or unreadable rows have no position in the bounded
            // callback. Treat that file conservatively rather than allocate
            // their usage to a date.
            incomplete_read: !complete,
        }
    }
}

impl LineState for CodexLines {
    fn diagnostics(&mut self) -> &mut FileDiagnostics {
        &mut self.diagnostics
    }

    fn line(&mut self, line: &[u8]) {
        // Only opaque hashes of complete source events are kept for exact copy
        // detection. The raw row and any content fields die with this callback.
        if let Some(hashes) = &mut self.hashes {
            let row_bytes = line.strip_suffix(b"\n").unwrap_or(line);
            let row_bytes = row_bytes.strip_suffix(b"\r").unwrap_or(row_bytes);
            hashes.push(Sha256::digest(row_bytes).into());
        }
        let index = self.lines;
        self.lines += 1;
        let parsed = (|| -> Result<_, serde_json::Error> {
            let header: NativeHeader = serde_json::from_slice(line)?;
            let envelope = match header.kind.as_str() {
                "session_meta" => {
                    let envelope: CodexEnvelope<CodexMeta> = serde_json::from_slice(line)?;
                    if let Some(previous) = &self.meta {
                        if previous != &envelope.payload {
                            self.meta_conflict = true;
                        }
                    } else {
                        self.meta = Some(envelope.payload);
                    }
                    return Ok(None);
                }
                "turn_context" => {
                    let envelope: CodexEnvelope<CodexTurnContext> = serde_json::from_slice(line)?;
                    CodexEnvelope {
                        timestamp: envelope.timestamp,
                        ordinal: envelope.ordinal,
                        payload: CodexEvent::Context(envelope.payload),
                    }
                }
                "token_usage_record" => {
                    let envelope: CodexEnvelope<CodexRequest> = serde_json::from_slice(line)?;
                    if envelope.payload.usage.is_none() {
                        self.diagnostics.unsupported_records += 1;
                    }
                    CodexEnvelope {
                        timestamp: envelope.timestamp,
                        ordinal: envelope.ordinal,
                        payload: CodexEvent::Request(envelope.payload),
                    }
                }
                "event_msg" => {
                    let header: CodexEventHeader = serde_json::from_slice(line)?;
                    if header.payload.kind != "token_count" {
                        return Ok(None);
                    }
                    let envelope: CodexEnvelope<CodexTokenCount> = serde_json::from_slice(line)?;
                    let Some(info) = envelope.payload.info else {
                        return Ok(None);
                    };
                    if info.total_token_usage.is_none() {
                        self.diagnostics.unsupported_records += 1;
                    }
                    CodexEnvelope {
                        timestamp: envelope.timestamp,
                        ordinal: envelope.ordinal,
                        payload: CodexEvent::Total(info),
                    }
                }
                "response_item"
                | "compacted"
                | "world_state"
                | "retained_context"
                | "security_risk_score"
                | "inter_agent_communication"
                | "inter_agent_communication_metadata"
                | "realtime_item" => return Ok(None),
                _ => {
                    self.diagnostics.unsupported_records += 1;
                    return Ok(None);
                }
            };
            Ok(Some(envelope))
        })();
        let envelope = match parsed {
            Ok(Some(envelope)) => envelope,
            Ok(None) => return,
            Err(_) => {
                self.diagnostics.skipped_lines += 1;
                self.diagnostics
                    .warn("malformed native JSONL rows were skipped");
                self.events.push(StampedCodexEvent {
                    timestamp_ms: self.last_timestamp,
                    ordinal: None,
                    index,
                    event: CodexEvent::Gap,
                });
                return;
            }
        };
        let Some(timestamp) = envelope.timestamp.as_deref().and_then(timestamp_ms) else {
            self.diagnostics.skipped_lines += 1;
            self.diagnostics
                .warn("native usage has a missing or invalid RFC3339 timestamp");
            self.events.push(StampedCodexEvent {
                timestamp_ms: self.last_timestamp,
                ordinal: envelope.ordinal,
                index,
                event: CodexEvent::Gap,
            });
            return;
        };
        self.last_timestamp = timestamp;
        self.events.push(StampedCodexEvent {
            timestamp_ms: timestamp,
            ordinal: envelope.ordinal,
            index,
            event: envelope.payload,
        });
    }

    fn encode(&self) -> Option<Vec<u8>> {
        // Row hashes are deliberately not part of a cached state.
        let mut encoder = Encoder::default();
        encode_diagnostics(&mut encoder, &self.diagnostics);
        encoder.u64(self.lines as u64);
        encoder.u64(self.last_timestamp);
        encoder.bool(self.meta_conflict);
        match &self.meta {
            None => encoder.bool(false),
            Some(meta) => {
                encoder.bool(true);
                encoder.opt_str(meta.id.as_deref());
                encoder.opt_str(meta.model_provider.as_deref());
                encoder.opt_str(meta.forked_from_id.as_deref());
                encoder.opt_str(meta.parent_thread_id.as_deref());
                encoder.opt_u64(meta.subagent_history_start_ordinal);
                match &meta.history_base {
                    None => encoder.u64(0),
                    Some(base) => match base.end_ordinal_exclusive {
                        None => encoder.u64(1),
                        Some(end) => {
                            encoder.u64(2);
                            encoder.u64(end);
                        }
                    },
                }
            }
        }
        encoder.u64(self.events.len() as u64);
        for stamped in &self.events {
            encoder.u64(stamped.timestamp_ms);
            encoder.opt_u64(stamped.ordinal);
            encoder.u64(stamped.index as u64);
            match &stamped.event {
                CodexEvent::Gap => encoder.u64(0),
                CodexEvent::Context(context) => {
                    encoder.u64(1);
                    encoder.opt_str(context.turn_id.as_deref());
                    encoder.opt_str(context.model.as_deref());
                }
                CodexEvent::Request(request) => {
                    encoder.u64(2);
                    encoder.opt_str(request.thread_id.as_deref());
                    encoder.opt_str(request.turn_id.as_deref());
                    encoder.opt_str(request.response_id.as_deref());
                    encode_usage(&mut encoder, request.usage.as_ref());
                    encode_usage(&mut encoder, request.thread_token_usage.as_ref());
                }
                CodexEvent::Total(info) => {
                    encoder.u64(3);
                    encode_usage(&mut encoder, info.total_token_usage.as_ref());
                    encode_usage(&mut encoder, info.last_token_usage.as_ref());
                    encoder.opt_u64(info.model_context_window);
                }
            }
        }
        Some(encoder.finish())
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut decoder = Decoder::new(bytes)?;
        let diagnostics = decode_diagnostics(&mut decoder)?;
        let lines = decoder.usize()?;
        let last_timestamp = decoder.u64()?;
        let meta_conflict = decoder.bool()?;
        let meta = if decoder.bool()? {
            Some(CodexMeta {
                id: decoder.opt_string()?,
                model_provider: decoder.opt_string()?,
                forked_from_id: decoder.opt_string()?,
                parent_thread_id: decoder.opt_string()?,
                subagent_history_start_ordinal: decoder.opt_u64()?,
                history_base: match decoder.u64()? {
                    0 => None,
                    1 => Some(CodexHistoryBase {
                        end_ordinal_exclusive: None,
                    }),
                    2 => Some(CodexHistoryBase {
                        end_ordinal_exclusive: Some(decoder.u64()?),
                    }),
                    _ => return None,
                },
            })
        } else {
            None
        };
        let count = decoder.count()?;
        let mut events = Vec::with_capacity(count);
        for _ in 0..count {
            let timestamp_ms = decoder.u64()?;
            let ordinal = decoder.opt_u64()?;
            let index = decoder.usize()?;
            let event = match decoder.u64()? {
                0 => CodexEvent::Gap,
                1 => CodexEvent::Context(CodexTurnContext {
                    turn_id: decoder.opt_string()?,
                    model: decoder.opt_string()?,
                }),
                2 => CodexEvent::Request(CodexRequest {
                    thread_id: decoder.opt_string()?,
                    turn_id: decoder.opt_string()?,
                    response_id: decoder.opt_string()?,
                    usage: decode_usage(&mut decoder)?,
                    thread_token_usage: decode_usage(&mut decoder)?,
                }),
                3 => CodexEvent::Total(CodexUsageInfo {
                    total_token_usage: decode_usage(&mut decoder)?,
                    last_token_usage: decode_usage(&mut decoder)?,
                    model_context_window: decoder.opt_u64()?,
                }),
                _ => return None,
            };
            events.push(StampedCodexEvent {
                timestamp_ms,
                ordinal,
                index,
                event,
            });
        }
        decoder.finished().then_some(Self {
            meta,
            meta_conflict,
            lines,
            last_timestamp,
            hashes: None,
            events,
            diagnostics,
        })
    }
}

fn encode_usage(encoder: &mut Encoder, usage: Option<&CodexUsage>) {
    match usage {
        None => encoder.bool(false),
        Some(usage) => {
            encoder.bool(true);
            for value in [
                usage.input_tokens,
                usage.cached_input_tokens,
                usage.cache_write_input_tokens,
                usage.output_tokens,
                usage.reasoning_output_tokens,
                usage.total_tokens,
            ] {
                encoder.opt_u64(value);
            }
        }
    }
}

fn decode_usage(decoder: &mut Decoder<'_>) -> Option<Option<CodexUsage>> {
    if !decoder.bool()? {
        return Some(None);
    }
    Some(Some(CodexUsage {
        input_tokens: decoder.opt_u64()?,
        cached_input_tokens: decoder.opt_u64()?,
        cache_write_input_tokens: decoder.opt_u64()?,
        output_tokens: decoder.opt_u64()?,
        reasoning_output_tokens: decoder.opt_u64()?,
        total_tokens: decoder.opt_u64()?,
    }))
}

fn fold_codex(
    file: CodexFile,
    overlapping: bool,
    requests: &mut BTreeMap<String, UsageRecord>,
    records: &mut Vec<UsageRecord>,
) {
    let session_id = file
        .meta
        .as_ref()
        .and_then(|meta| metadata(meta.id.clone()));
    let provider = file
        .meta
        .as_ref()
        .and_then(|meta| metadata(meta.model_provider.clone()));
    let inherited = file.meta.as_ref().is_some_and(|meta| {
        meta.forked_from_id.is_some()
            || meta.parent_thread_id.is_some()
            || meta.history_base.is_some()
    });
    let local_start = file
        .meta
        .as_ref()
        .and_then(|meta| meta.subagent_history_start_ordinal);
    let mixed = file
        .events
        .iter()
        .any(|event| matches!(event.event, CodexEvent::Request(_)));
    let mut turn_models: BTreeMap<String, Option<String>> = BTreeMap::new();
    for stamped in &file.events {
        if let CodexEvent::Context(context) = &stamped.event
            && let Some(turn) = metadata(context.turn_id.clone())
        {
            let context_model = metadata(context.model.clone());
            match turn_models.entry(turn) {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(context_model);
                }
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    if entry.get() != &context_model {
                        entry.insert(None);
                    }
                }
            }
        }
    }
    let mut model = None;
    let mut previous: Option<CodexUsage> = None;
    let mut baseline_model = None;
    let mut changed_model = false;
    let mut gap = false;
    let mut pending = Vec::new();
    let mut pending_endpoint = None;
    let mut previous_artificial = false;
    for stamped in file.events {
        let owned = !inherited
            || local_start
                .zip(stamped.ordinal)
                .is_some_and(|(start, ordinal)| ordinal >= start);
        match stamped.event {
            CodexEvent::Gap => gap = true,
            CodexEvent::Context(context) => {
                let next_model = metadata(context.model);
                if previous.is_some() && model != next_model {
                    changed_model = true;
                }
                model = next_model;
            }
            CodexEvent::Request(request) => {
                let Some(usage) = request.usage else {
                    gap = true;
                    continue;
                };
                let mut record =
                    UsageRecord::new(Source::Codex, Agent::Codex, stamped.timestamp_ms);
                let request_thread = metadata(request.thread_id);
                let own_thread = request_thread.is_some() && request_thread == session_id;
                record.session_id = request_thread.or_else(|| session_id.clone());
                record.provider = if own_thread && !file.meta_conflict {
                    provider.clone()
                } else {
                    None
                };
                record.model = metadata(request.turn_id)
                    .and_then(|turn| turn_models.get(&turn).cloned().flatten());
                if file.meta_conflict {
                    record.model = None;
                    record_warn(&mut record, "Codex session metadata is inconsistent");
                }
                record.tokens = usage.tokens();
                record.billing = Billing::ApiEquivalent;
                record.outcome = Outcome::Completed;
                validate_tokens(&mut record);
                if let Some(id) = metadata(request.response_id) {
                    record.ids.push(correlation("responses", &id));
                    insert_codex_request(requests, id, record);
                } else {
                    checkpoint(
                        &mut record,
                        "Codex response usage has no stable response ID",
                    );
                    records.push(record);
                }
                pending.push(usage);
                pending_endpoint = request.thread_token_usage;
            }
            CodexEvent::Total(info) => {
                // last_token_usage is not a separately billable request. It can
                // repeat after quota updates and represents multiple schemas.
                let _last = info.last_token_usage;
                let Some(total) = info.total_token_usage else {
                    gap = true;
                    continue;
                };
                if previous.as_ref() == Some(&total) {
                    baseline_model = model.clone();
                    changed_model = false;
                    continue;
                }
                if previous.is_none() && total.is_zero() {
                    // A recorded zero is a baseline, not a billable sample or an
                    // overlap checkpoint, even when later response rows exist.
                    previous = Some(total);
                    baseline_model = model.clone();
                    changed_model = false;
                    gap = false;
                    pending.clear();
                    pending_endpoint = None;
                    continue;
                }
                let mut record =
                    UsageRecord::new(Source::Codex, Agent::Codex, stamped.timestamp_ms);
                record.session_id = session_id.clone();
                record.provider = provider.clone();
                record.model = model.clone();
                record.granularity = Granularity::CumulativeDelta;
                record.billing = Billing::ApiEquivalent;
                record.tokens = total.tokens();
                let delta = previous.as_ref().and_then(|previous| total.delta(previous));
                let artificial = total.artificial_total(info.model_context_window);
                let reconciled = mixed
                    && !artificial
                    && !previous_artificial
                    && !gap
                    && !file.incomplete_read
                    && pending_endpoint.as_ref() == Some(&total)
                    && delta.as_ref().is_some_and(|delta| {
                        delta.input_tokens.is_some()
                            && delta.output_tokens.is_some()
                            && CodexUsage::sum(&pending).as_ref() == Some(delta)
                    });
                if reconciled {
                    previous = Some(total);
                    baseline_model = model.clone();
                    changed_model = false;
                    gap = false;
                    pending.clear();
                    pending_endpoint = None;
                    continue;
                }
                let reason = if file.meta_conflict {
                    Some("Codex session metadata is inconsistent")
                } else if overlapping || session_id.is_none() {
                    Some("Codex cumulative usage lacks a reconciled session history")
                } else if file.incomplete_read || gap {
                    Some("Codex cumulative usage crosses skipped or unreadable history")
                } else if !owned {
                    Some("forked or inherited Codex cumulative usage has no proven local boundary")
                } else if artificial {
                    Some(
                        "Codex context-window fill is an artificial checkpoint, not billable usage",
                    )
                } else if previous_artificial {
                    Some("Codex cumulative usage follows an artificial context-window baseline")
                } else if mixed {
                    Some("Codex response and cumulative usage overlap could not be reconciled")
                } else if previous.is_none() && !total.is_zero() {
                    Some("first nonzero Codex cumulative usage has no zero baseline")
                } else if previous.is_some() && delta.is_none() {
                    Some("Codex cumulative counters reset; the reset is checkpoint-only")
                } else if previous.is_some() && (changed_model || baseline_model != model) {
                    Some(
                        "Codex cumulative usage crosses model metadata changes and cannot be allocated",
                    )
                } else if delta
                    .as_ref()
                    .is_some_and(|delta| !delta.has_billable_components() && !delta.is_zero())
                {
                    Some("Codex cumulative usage has no comparable billable component baseline")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    checkpoint(&mut record, reason);
                    // Cumulative/mixed/foreign usage must never inherit a latest
                    // model and accidentally become priceable as a request.
                    record.model = None;
                    validate_tokens(&mut record);
                    records.push(record);
                } else if let Some(delta) = delta
                    && delta.has_billable_components()
                {
                    record.tokens = delta.tokens();
                    validate_tokens(&mut record);
                    records.push(record);
                }
                previous = Some(total);
                previous_artificial = artificial;
                baseline_model = model.clone();
                changed_model = false;
                gap = false;
                pending.clear();
                pending_endpoint = None;
            }
        }
    }
}

fn insert_codex_request(
    records: &mut BTreeMap<String, UsageRecord>,
    id: String,
    mut record: UsageRecord,
) {
    if let Some(previous) = records.get_mut(&id) {
        let token_conflict = previous.tokens != record.tokens;
        let model_conflict =
            previous.model.is_some() && record.model.is_some() && previous.model != record.model;
        let provider_conflict = previous.provider.is_some()
            && record.provider.is_some()
            && previous.provider != record.provider;
        if record.timestamp_ms < previous.timestamp_ms {
            std::mem::swap(previous, &mut record);
        }
        if previous.model.is_none() && !model_conflict {
            previous.model = record.model.clone();
        }
        if previous.provider.is_none() && !provider_conflict {
            previous.provider = record.provider.clone();
        }
        if model_conflict {
            previous.model = None;
            record_warn(
                previous,
                "copies of one Codex response disagree on model metadata",
            );
        }
        if provider_conflict {
            previous.provider = None;
            record_warn(
                previous,
                "copies of one Codex response disagree on provider metadata",
            );
        }
        if token_conflict {
            checkpoint(
                previous,
                "copies of one Codex response disagree on usage; counted only as a checkpoint",
            );
        }
        for warning in &record.warnings {
            record_warn(previous, warning);
        }
        if previous
            .warnings
            .iter()
            .any(|warning| warning == "copies of one Codex response disagree on model metadata")
        {
            previous.model = None;
        }
        if previous
            .warnings
            .iter()
            .any(|warning| warning == "copies of one Codex response disagree on provider metadata")
        {
            previous.provider = None;
        }
        if previous.warnings.iter().any(|warning| {
            warning
                == "copies of one Codex response disagree on usage; counted only as a checkpoint"
        }) {
            previous.granularity = Granularity::Checkpoint;
            previous.billing = Billing::Unknown;
        }
    } else {
        records.insert(id, record);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::records::MAX_LINE_BYTES;
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/usage-native")
            .join(name)
    }

    fn write_fixture(root: &Path, name: &str, body: &str) -> PathBuf {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }

    fn serialized(result: &ReadResult) -> String {
        format!(
            "{}{}",
            serde_json::to_string(&result.records).unwrap(),
            serde_json::to_string(&result.diagnostics).unwrap()
        )
    }

    fn codex_total(timestamp: &str, input: u64, output: u64, total: u64) -> String {
        serde_json::json!({
            "timestamp": timestamp,
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "input_tokens": input,
                        "output_tokens": output,
                        "total_tokens": total,
                    }
                }
            }
        })
        .to_string()
            + "\n"
    }

    #[test]
    fn codex_invalid_reasoning_preserves_verified_cache_prices() {
        let temp = tempfile::tempdir().unwrap();
        let rows = [
            serde_json::json!({"type":"session_meta", "timestamp":"2026-01-01T00:00:00Z",
                "payload":{"id":"reasoning-session", "model_provider":"openai"}}),
            serde_json::json!({"type":"turn_context", "timestamp":"2026-01-01T00:00:01Z",
                "payload":{"turn_id":"reasoning-turn", "model":"gpt-4.1"}}),
            serde_json::json!({"type":"token_usage_record", "timestamp":"2026-01-01T00:00:02Z",
            "payload":{"thread_id":"reasoning-session", "turn_id":"reasoning-turn",
                "response_id":"reasoning-response", "usage":{
                    "input_tokens":100, "cached_input_tokens":20,
                    "output_tokens":10, "reasoning_output_tokens":11
                }}}),
        ];
        let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
        write_fixture(temp.path(), "reasoning.jsonl", &body);
        let record = read_codex(&[temp.path().into()]).records.remove(0);
        assert_eq!(record.granularity, Granularity::Request);
        assert_eq!(record.tokens.reasoning_tokens, None);
        assert_eq!(
            record.warnings,
            ["invalid native reasoning counter was left unknown"]
        );
        let effective = record.effective_tokens();
        assert!(!effective.invalid_cache);
        assert_eq!(effective.counts.cache_write_tokens, Some(0));
        assert_eq!(effective.counts.uncached_input(), Some(80));
        let cost = crate::usage::pricing::PriceBook::load(temp.path(), None)
            .unwrap()
            .estimate(&record);
        assert_eq!(cost.total_usd.as_deref(), Some("0.00025"));
    }

    #[test]
    fn native_cache_invalidity_still_prevents_verified_absent_write_zeroes() {
        let mut record = UsageRecord::new(Source::Codex, Agent::Codex, 1);
        record.model = Some("gpt-4.1".to_owned());
        record.tokens = TokenCounts {
            input_tokens: Some(100),
            output_tokens: Some(10),
            cache_read_tokens: Some(0),
            cache_write_tokens: Some(110),
            cache_write_5m_tokens: Some(4),
            cache_write_1h_tokens: Some(6),
            ..TokenCounts::default()
        };
        validate_tokens(&mut record);
        assert_eq!(
            record.warnings,
            ["invalid native token subsets were left unknown"]
        );
        assert_eq!(record.tokens.cache_write_5m_tokens, None);
        assert_eq!(record.tokens.cache_write_1h_tokens, None);
        let effective = record.effective_tokens();
        assert!(effective.invalid_cache);
        assert_eq!(effective.counts.cache_write_tokens, None);
        assert_eq!(effective.counts.uncached_input(), None);
    }

    #[test]
    fn claude_recursive_content_blocks_use_one_latest_authoritative_snapshot() {
        let result = read_claude(&[fixture("claude")]);
        assert_eq!(result.records.len(), 3);
        let record = result
            .records
            .iter()
            .find(|record| record.ids.iter().any(|id| id.id == "msg-shared"))
            .unwrap();
        assert_eq!(record.tokens.input_basis, InputBasis::Separate);
        assert_eq!(record.tokens.input_tokens, Some(10));
        assert_eq!(record.tokens.output_tokens, Some(12));
        assert_eq!(record.tokens.gross_input(), Some(130));
        assert_eq!(record.tokens.uncached_input(), Some(10));
        assert_eq!(record.tokens.cache_write_5m_tokens, Some(5));
        assert_eq!(record.tokens.cache_write_1h_tokens, Some(15));
        assert_eq!(record.billing, Billing::ApiEquivalent);
        assert_eq!(record.agent, Agent::Claude);
        assert_eq!(record.granularity, Granularity::Request);
        assert_eq!(record.outcome, Outcome::Completed);
        assert!(
            record
                .ids
                .iter()
                .any(|id| id.protocol == "claude-request" && id.id == "req-shared")
        );
        assert!(record.provider.is_none());
        assert!(record.account_id.is_none());
        assert!(record.endpoint.is_none());
        let missing = result
            .records
            .iter()
            .find(|record| record.ids.iter().any(|id| id.id == "msg-missing"))
            .unwrap();
        assert_eq!(missing.tokens.output_tokens, None);
        assert_eq!(missing.tokens.cache_read_tokens, None);
        assert_eq!(missing.tokens.cache_write_tokens, None);
        assert_eq!(missing.tokens.gross_input(), None);
        assert_eq!(missing.model, None);
        assert_eq!(result.diagnostics[0].files, 2);
        assert_eq!(result.diagnostics[0].unsupported_records, 1);
        assert!(!serialized(&result).contains("SYNTHETIC_"));
    }

    #[test]
    fn claude_malformed_missing_and_invalid_counters_are_bounded_and_private() {
        let result = read_claude(&[fixture("claude-malformed.jsonl")]);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.diagnostics[0].skipped_lines, 6);
        assert_eq!(result.diagnostics[0].unsupported_records, 1);
        let ttl = result
            .records
            .iter()
            .find(|record| record.ids.iter().any(|id| id.id == "msg-invalid-ttl"))
            .unwrap();
        assert_eq!(ttl.tokens.cache_write_tokens, Some(9));
        assert_eq!(ttl.tokens.cache_write_5m_tokens, None);
        assert_eq!(ttl.tokens.cache_write_1h_tokens, None);
        let unknown = result
            .records
            .iter()
            .find(|record| record.ids.is_empty())
            .unwrap();
        assert_eq!(unknown.granularity, Granularity::Checkpoint);
        assert_eq!(unknown.billing, Billing::Unknown);
        assert!(!serialized(&result).contains("SYNTHETIC_"));
        assert!(!serialized(&result).contains("secret-token-counter"));
    }

    #[test]
    fn claude_request_only_rows_reconcile_with_later_message_id() {
        let temp = tempfile::tempdir().unwrap();
        write_fixture(
            temp.path(),
            "request.jsonl",
            concat!(
                "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"requestId\":\"request-only\",\"message\":{\"usage\":{\"output_tokens\":1}}}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"requestId\":\"request-only\",\"message\":{\"id\":\"message-later\",\"usage\":{\"output_tokens\":9}}}\n"
            ),
        );
        let result = read_claude(&[temp.path().into()]);
        assert_eq!(result.records.len(), 1);
        assert_eq!(result.records[0].tokens.output_tokens, Some(9));
        assert!(
            result.records[0]
                .ids
                .iter()
                .any(|id| id.protocol == "messages")
        );
        assert!(
            result.records[0]
                .ids
                .iter()
                .any(|id| id.protocol == "claude-request")
        );
    }

    #[test]
    fn codex_legacy_folds_cumulative_before_any_date_filter_without_requests() {
        let result = read_codex(&[fixture("codex-legacy.jsonl")]);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.diagnostics[0].skipped_lines, 0);
        for record in &result.records {
            assert_eq!(record.granularity, Granularity::CumulativeDelta);
            assert_eq!(record.tokens.input_basis, InputBasis::Inclusive);
            assert_eq!(record.tokens.input_tokens, Some(100));
            assert_eq!(record.tokens.output_tokens, Some(10));
            assert_eq!(record.tokens.cache_read_tokens, Some(30));
            assert_eq!(record.tokens.cache_write_tokens, None);
            assert_eq!(record.tokens.reasoning_tokens, Some(4));
            assert_eq!(record.tokens.total_tokens, Some(110));
            assert_eq!(record.tokens.uncached_input(), None);
            assert_eq!(record.billing, Billing::ApiEquivalent);
            assert!(record.ids.is_empty());
            assert_eq!(record.model.as_deref(), Some("gpt-fixture"));
        }
        let after_midnight: Vec<_> = result
            .records
            .iter()
            .filter(|record| record.timestamp_ms >= timestamp_ms("2026-01-02T00:00:00Z").unwrap())
            .collect();
        assert_eq!(after_midnight.len(), 1);
        assert_eq!(after_midnight[0].tokens.input_tokens, Some(100));
        assert!(!serialized(&result).contains("SYNTHETIC_"));
    }

    #[test]
    fn codex_response_usage_replaces_only_precisely_reconciled_cumulative_rows() {
        let result = read_codex(&[fixture("codex-requests.jsonl")]);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.diagnostics[0].skipped_lines, 0);
        assert_eq!(result.records[0].tokens.input_tokens, Some(100));
        assert_eq!(result.records[1].tokens.input_tokens, Some(50));
        assert_eq!(result.records[1].tokens.cache_write_tokens, Some(5));
        for record in &result.records {
            assert_eq!(record.granularity, Granularity::Request);
            assert_eq!(record.billing, Billing::ApiEquivalent);
            assert_eq!(record.outcome, Outcome::Completed);
            assert_eq!(record.ids[0].protocol, "responses");
            assert_eq!(record.model.as_deref(), Some("gpt-fixture"));
        }
    }

    #[test]
    fn codex_first_nonzero_reset_model_switch_and_artificial_fill_are_checkpoints() {
        let result = read_codex(&[fixture("codex-checkpoints.jsonl")]);
        assert_eq!(result.records.len(), 7);
        let checkpoints: Vec<_> = result
            .records
            .iter()
            .filter(|record| record.granularity == Granularity::Checkpoint)
            .collect();
        assert_eq!(checkpoints.len(), 4);
        for record in checkpoints {
            assert_eq!(record.billing, Billing::Unknown);
            assert!(record.model.is_none());
            assert!(!record.warnings.is_empty());
        }
        let deltas: Vec<_> = result
            .records
            .iter()
            .filter(|record| record.granularity == Granularity::CumulativeDelta)
            .collect();
        assert_eq!(
            deltas
                .iter()
                .map(|record| record.tokens.input_tokens.unwrap())
                .collect::<Vec<_>>(),
            vec![20, 10, 5]
        );
        assert_eq!(deltas[2].model.as_deref(), Some("gpt-fixture-b"));
        assert!(
            result.diagnostics[0]
                .warnings
                .iter()
                .any(|warning| warning.contains("artificial checkpoint"))
        );
    }

    #[test]
    fn codex_fork_history_without_local_boundary_never_bills_copied_totals() {
        let result = read_codex(&[fixture("codex-fork.jsonl")]);
        assert_eq!(result.records.len(), 2);
        assert!(
            result
                .records
                .iter()
                .all(|record| record.granularity == Granularity::Checkpoint
                    && record.billing == Billing::Unknown
                    && record.model.is_none())
        );
    }

    #[test]
    fn codex_archives_and_exact_prefix_copies_are_reconciled_by_source_events() {
        let temp = tempfile::tempdir().unwrap();
        let body = fs::read_to_string(fixture("codex-legacy.jsonl")).unwrap();
        write_fixture(temp.path(), "sessions/active.jsonl", &body);
        write_fixture(temp.path(), "archived_sessions/copied.jsonl", &body);
        let prefix = body.lines().take(4).collect::<Vec<_>>().join("\n") + "\n";
        write_fixture(temp.path(), "archived_sessions/partial-copy.jsonl", &prefix);
        let result = read_codex(&[
            temp.path().join("sessions"),
            temp.path().join("archived_sessions"),
            temp.path().join("sessions"),
        ]);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.diagnostics[0].files, 3);
        assert!(
            result
                .records
                .iter()
                .all(|record| record.granularity == Granularity::CumulativeDelta)
        );
    }

    #[test]
    fn codex_unreconciled_file_overlap_is_warned_not_timestamp_token_deduped() {
        let temp = tempfile::tempdir().unwrap();
        let body = fs::read_to_string(fixture("codex-legacy.jsonl")).unwrap();
        write_fixture(temp.path(), "a.jsonl", &body);
        write_fixture(
            temp.path(),
            "b.jsonl",
            &body.replace(
                "SYNTHETIC_INSTRUCTIONS_NEVER_EXPORTED",
                "OTHER_SYNTHETIC_EVENT",
            ),
        );
        let result = read_codex(&[temp.path().into()]);
        assert!(!result.records.is_empty());
        assert!(
            result
                .records
                .iter()
                .all(|record| record.granularity == Granularity::Checkpoint
                    && record.billing == Billing::Unknown)
        );
        assert!(
            result.diagnostics[0]
                .warnings
                .iter()
                .any(|warning| warning.contains("unreconciled overlap"))
        );
    }

    #[test]
    fn codex_response_copies_dedup_globally_and_conflicts_remain_nonbillable() {
        let temp = tempfile::tempdir().unwrap();
        let body = fs::read_to_string(fixture("codex-requests.jsonl")).unwrap();
        write_fixture(temp.path(), "a.jsonl", &body);
        write_fixture(
            temp.path(),
            "b.jsonl",
            &body.replace(
                "\"id\":\"codex-new\"",
                "\"id\":\"codex-fork\",\"forked_from_id\":\"codex-new\"",
            ),
        );
        let result = read_codex(&[temp.path().into()]);
        assert_eq!(
            result
                .records
                .iter()
                .filter(|record| record.granularity == Granularity::Request)
                .count(),
            2
        );
        assert_eq!(
            result
                .records
                .iter()
                .filter(|record| record.ids.iter().any(|id| id.id == "resp-fixture-1"))
                .count(),
            1
        );
        write_fixture(
            temp.path(),
            "c.jsonl",
            &body.replace("\"output_tokens\":10", "\"output_tokens\":11"),
        );
        let conflict = read_codex(&[temp.path().into()]);
        let record = conflict
            .records
            .iter()
            .find(|record| record.ids.iter().any(|id| id.id == "resp-fixture-1"))
            .unwrap();
        assert_eq!(record.granularity, Granularity::Checkpoint);
        assert_eq!(record.billing, Billing::Unknown);
    }

    #[test]
    fn codex_missing_cache_counters_and_malformed_gaps_stay_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let mut body = String::from(
            "{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"gap-fixture\"}}\n",
        );
        body += &codex_total("2026-01-01T00:00:01Z", 0, 0, 0);
        body += &codex_total("2026-01-01T00:00:02Z", 10, 2, 12);
        body += "MALFORMED_SYNTHETIC_SECRET\n";
        body += &codex_total("2026-01-01T00:00:03Z", 30, 5, 35);
        body += &codex_total("2026-01-01T00:00:04Z", 40, 6, 46);
        body += "{\"timestamp\":\"2026-01-01T00:00:05Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":-1}}}}\n";
        body += "{\"type\":\"unknown_rollout_format\",\"payload\":{\"secret\":\"SYNTHETIC_UNKNOWN_SECRET\"}}\n";
        write_fixture(temp.path(), "gap.jsonl", &body);
        let result = read_codex(&[temp.path().into()]);
        assert_eq!(result.diagnostics[0].skipped_lines, 2);
        assert_eq!(result.diagnostics[0].unsupported_records, 1);
        assert_eq!(result.records.len(), 3);
        assert_eq!(result.records[1].granularity, Granularity::Checkpoint);
        for record in &result.records {
            assert_eq!(record.tokens.cache_read_tokens, None);
            assert_eq!(record.tokens.cache_write_tokens, None);
        }
        assert!(!serialized(&result).contains("SYNTHETIC"));
    }

    #[test]
    fn bounded_native_read_continues_after_oversized_prompt_without_writing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("large.jsonl");
        let mut body = vec![b'x'; MAX_LINE_BYTES + 1];
        body.extend_from_slice(b"\n");
        body.extend_from_slice(
            fs::read(fixture("claude/primary.jsonl"))
                .unwrap()
                .as_slice(),
        );
        fs::write(&path, &body).unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        let result = read_claude(std::slice::from_ref(&path));
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.diagnostics[0].skipped_lines, 1);
        assert_eq!(fs::read(&path).unwrap(), body);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn importers_are_read_only_missing_roots_nonfatal_and_order_deterministic() {
        let temp = tempfile::tempdir().unwrap();
        let claude = write_fixture(
            temp.path(),
            "claude.jsonl",
            &fs::read_to_string(fixture("claude/primary.jsonl")).unwrap(),
        );
        let codex = write_fixture(
            temp.path(),
            "codex.jsonl",
            &fs::read_to_string(fixture("codex-legacy.jsonl")).unwrap(),
        );
        let snapshots: Vec<_> = [&claude, &codex]
            .iter()
            .map(|path| {
                (
                    fs::read(path).unwrap(),
                    fs::metadata(path).unwrap().modified().unwrap(),
                )
            })
            .collect();
        let missing = temp.path().join("absent");
        let first = read_claude(&[missing.clone(), claude.clone()]);
        let second = read_claude(&[claude.clone(), missing.clone()]);
        assert_eq!(serialized(&first), serialized(&second));
        let _ = read_codex(&[missing.clone(), codex.clone()]);
        assert_eq!(read_claude(std::slice::from_ref(&missing)).records.len(), 0);
        assert_eq!(read_codex(&[missing]).records.len(), 0);
        for (path, (bytes, modified)) in [&claude, &codex].iter().zip(snapshots) {
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
        }
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn claude_api_error_placeholder_is_failed_unmeasured_and_not_a_request() {
        let result = read_claude(&[fixture("claude-api-error.jsonl")]);
        assert_eq!(result.records.len(), 1);
        let record = &result.records[0];
        assert_eq!(record.outcome, Outcome::Failed);
        assert_eq!(record.granularity, Granularity::Checkpoint);
        assert_eq!(record.billing, Billing::Unknown);
        assert!(record.ids.is_empty());
        assert!(record.model.is_none());
        assert_eq!(record.tokens.input_tokens, None);
        assert_eq!(record.tokens.output_tokens, None);
        assert_eq!(record.tokens.cache_read_tokens, None);
        assert_eq!(record.tokens.cache_write_tokens, None);
        assert!(
            record
                .warnings
                .iter()
                .any(|warning| warning.contains("placeholder"))
        );
        let output = serialized(&result);
        assert!(!output.contains("SYNTHETIC_"));
        assert!(!output.contains("locally-created-not-api-message"));
        assert!(!output.contains("synthetic-error-request"));
    }

    #[test]
    fn claude_partial_final_snapshot_does_not_add_or_fill_missing_counters() {
        let temp = tempfile::tempdir().unwrap();
        write_fixture(
            temp.path(),
            "partial.jsonl",
            concat!(
                "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"requestId\":\"r\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":3,\"cache_read_input_tokens\":10,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n",
                "{\"type\":\"assistant\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"requestId\":\"r\",\"message\":{\"id\":\"m\",\"usage\":{\"output_tokens\":9}}}\n"
            ),
        );
        let result = read_claude(&[temp.path().into()]);
        assert_eq!(result.records.len(), 1);
        assert_eq!(result.records[0].tokens.output_tokens, Some(9));
        assert_eq!(result.records[0].tokens.input_tokens, None);
        assert_eq!(result.records[0].tokens.cache_read_tokens, None);
        assert_eq!(result.records[0].tokens.cache_write_tokens, None);
    }

    #[test]
    fn codex_context_window_fill_cannot_be_used_as_next_billable_baseline() {
        let temp = tempfile::tempdir().unwrap();
        let mut body = String::from(
            "{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"artificial-fixture\"}}\n",
        );
        body += &codex_total("2026-01-01T00:00:01Z", 0, 0, 0);
        body += &codex_total("2026-01-01T00:00:02Z", 0, 0, 1000);
        body += &codex_total("2026-01-01T00:00:03Z", 5, 2, 1007);
        write_fixture(temp.path(), "artificial.jsonl", &body);
        let result = read_codex(&[temp.path().into()]);
        assert_eq!(result.records.len(), 2);
        assert!(
            result
                .records
                .iter()
                .all(|record| record.granularity == Granularity::Checkpoint
                    && record.billing == Billing::Unknown)
        );
        assert!(
            result.records[1]
                .warnings
                .iter()
                .any(|warning| warning.contains("artificial context-window baseline"))
        );
    }

    #[test]
    fn codex_out_of_order_rows_fold_chronologically_and_component_resets_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let mut body = String::from(
            "{\"timestamp\":\"2026-01-01T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"chronology-fixture\"}}\n",
        );
        body += &codex_total("2026-01-01T00:00:01Z", 0, 0, 0);
        body += &codex_total("2026-01-01T00:00:03Z", 30, 5, 35);
        body += &codex_total("2026-01-01T00:00:02Z", 10, 2, 12);
        body += &codex_total("2026-01-01T00:00:04Z", 29, 10, 39);
        write_fixture(temp.path(), "chronology.jsonl", &body);
        let result = read_codex(&[temp.path().into()]);
        assert_eq!(result.records.len(), 3);
        assert_eq!(result.records[0].tokens.input_tokens, Some(10));
        assert_eq!(result.records[1].tokens.input_tokens, Some(20));
        assert_eq!(result.records[2].granularity, Granularity::Checkpoint);
        assert!(
            result.records[2]
                .warnings
                .iter()
                .any(|warning| warning.contains("reset"))
        );
    }

    #[test]
    fn codex_response_model_switch_within_a_turn_is_not_priced_as_latest_model() {
        let temp = tempfile::tempdir().unwrap();
        let mut body = fs::read_to_string(fixture("codex-requests.jsonl")).unwrap();
        body += "{\"timestamp\":\"2026-01-02T00:01:02Z\",\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"turn-new\",\"model\":\"gpt-another-fixture\"}}\n";
        write_fixture(temp.path(), "model-conflict.jsonl", &body);
        let result = read_codex(&[temp.path().into()]);
        assert_eq!(result.records.len(), 2);
        assert!(result.records.iter().all(|record| record.model.is_none()));
    }

    #[test]
    fn codex_oversized_row_prevents_cumulative_allocation_without_losing_records() {
        let temp = tempfile::tempdir().unwrap();
        let mut body = vec![b'x'; MAX_LINE_BYTES + 1];
        body.extend_from_slice(b"\n");
        body.extend_from_slice(fs::read(fixture("codex-legacy.jsonl")).unwrap().as_slice());
        let path = temp.path().join("large-codex.jsonl");
        fs::write(&path, &body).unwrap();
        let result = read_codex(std::slice::from_ref(&path));
        assert_eq!(result.diagnostics[0].skipped_lines, 1);
        assert_eq!(result.records.len(), 2);
        assert!(
            result
                .records
                .iter()
                .all(|record| record.granularity == Granularity::Checkpoint
                    && record.billing == Billing::Unknown)
        );
        assert_eq!(fs::read(path).unwrap(), body);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn neither_root_nor_descendant_symlinks_are_followed() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let outside_file = write_fixture(
            &outside,
            "private.jsonl",
            &fs::read_to_string(fixture("claude/primary.jsonl")).unwrap(),
        );
        write_fixture(
            &outside,
            "codex-private.jsonl",
            &fs::read_to_string(fixture("codex-legacy.jsonl")).unwrap(),
        );
        symlink(&outside, root.join("linked-directory")).unwrap();
        symlink(&outside_file, root.join("linked-file.jsonl")).unwrap();
        symlink(&root, root.join("loop")).unwrap();
        symlink(&outside, temp.path().join("root-link")).unwrap();
        symlink(&outside_file, temp.path().join("file-link.jsonl")).unwrap();
        for result in [
            read_claude(&[
                root.clone(),
                temp.path().join("root-link"),
                temp.path().join("file-link.jsonl"),
            ]),
            read_codex(&[root]),
        ] {
            assert!(result.records.is_empty());
            assert_eq!(result.diagnostics[0].files, 0);
            assert!(
                result.diagnostics[0]
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("symlinks"))
            );
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 2);
    }
}
