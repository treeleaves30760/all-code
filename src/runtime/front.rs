//! One process per command on Windows: the front is the active generation.
//!
//! The stable front `alc.exe` used to read `.alc/active.json` and *spawn*
//! `generations/<digest>/alc.exe`, waiting for it: two process creations per
//! command, which on a machine with slow process creation is most of what a
//! command costs. Unix `exec`s instead and is untouched by this module.
//!
//! Now the front is kept a byte-for-byte copy of the active generation's
//! executable, and `front.json` says so (its digest is the active one). A
//! front that recognises itself as the active generation - `front.json`
//! names the active digest and the front file verifies as that digest
//! through the stamp record of `verified.rs` - runs the command itself, *as
//! that generation*: every identity derived from the executable's location
//! (`generation_scope`, the executable recorded for hubs, bridges and
//! credential helpers) is the immutable `generations/<digest>/alc.exe`, never
//! the front path, which is another file after the next update. In every
//! other case the front spawns the active generation exactly as before.
//!
//! It is a copy, not a hard link. A link would save one copy per update, but
//! it makes the front and the immutable generation one file: anything that
//! writes over `alc.exe` in place (`Copy-Item -Force`, an older installer, a
//! package manager) would rewrite the generation too, and every command would
//! then fail its checksum. A copy confines such a write to the front.
//!
//! Who relinks: the active generation itself, never an older one. A
//! generation reached any way other than through a front that is already its
//! copy (a spawn from an older front, a hub, a credential helper) checks, and
//! if the front is not its copy it takes `publish.lock` without waiting,
//! re-reads `active.json` under it, and replaces the front. Code that
//! predates this module never relinks, so a front is only ever replaced by
//! code that knows how to run as one. A command something else is waiting on
//! (`waited_on`: the `apiKeyHelper`, an MCP server, a daemon coming up) does
//! not relink while a front exists; the next ordinary command does. `update` and `--rollback` do the same
//! at once when the generation they activate is the one running (the
//! installer's payload); otherwise the first command after them does it.
//!
//! Replacing a running executable: Windows refuses to replace or delete an
//! image some process is running, but allows renaming it. The new front is
//! staged inside `.alc` (the front's sibling, so the same volume), renamed
//! over the front when nothing runs it, and otherwise the running front is
//! first renamed into `.alc/trash/` and the staged copy renamed into its
//! place. Trash is deleted on later runs, once nothing runs it any more.
//!
//! Failure modes, and the test that covers each (tests/update_runtime.rs
//! unless named otherwise):
//!
//! | Situation | What happens | Covered by |
//! |---|---|---|
//! | Update while commands and hubs run | Update writes only `active.json`; running fronts, hubs and bridges keep their images. The next command (front spawns the new generation) relinks: the running front is renamed into trash, keeps running, and is deleted by a later run after it exits. Hubs and helpers recorded `generations/<digest>/alc.exe`, which never moves. | `an_update_relinks_the_front_on_the_first_command` (an `alc mcp agy` session runs from the front throughout), `in_process_front_records_the_generation_for_long_lived_children` (runtime_hosts.rs) |
//! | Rollback to a generation that predates this change | That generation never relinks; the front stays the newer copy, whose `front.json` no longer names the active digest, so it spawns the old generation: two processes, as before. | `rollback_to_a_generation_without_relinking_keeps_spawning` |
//! | Two updates racing | `publish.lock` serialises them, as before. A relink only takes the lock without waiting, re-reads `active.json` under it and relinks only to the generation that is active then; a loser simply tries on a later run. | `concurrent_first_commands_after_an_update_relink_once`, `concurrent_offline_apply_serializes_and_cannot_downgrade_newer_activation` |
//! | Antivirus (or anything) holding the front open without delete sharing | Both renames fail; the staged copy is removed, the front is untouched, a failure is recorded in `relink-failed` and no relink is tried again for a minute, doubling with each failure after that up to a day. Commands keep working through the spawn; `alc doctor` says so. | `a_front_that_cannot_be_moved_keeps_spawning_and_backs_off` |
//! | A relink that put the copy in place and then could not write `front.json` | The front is the active generation's content under a stale record. The back-off does not apply to it: the next run of the active generation finds the content already recorded (`verified.rs`) and only writes `front.json`; `update` and `--rollback`, which hash the front in full, repair the record instead of refusing. | `a_relink_that_could_not_record_the_front_is_repaired_at_once` |
//! | A relink that moved the front aside and could neither place the copy nor move the old front back | No `alc.exe`. The back-off never applies without a front: the next run of the active generation by any other path relinks at once, waited on or not; `alc doctor` says the front is missing and what to run. | `a_relink_that_left_no_front_is_repaired_by_the_next_run` |
//! | Front on a different volume from `.alc` | Cannot arise from the layout: `.alc` is the front's sibling and a reparse point there is refused. If a rename still fails (`ERROR_NOT_SAME_DEVICE`), that is the failure row above. | `a_front_that_cannot_be_moved_keeps_spawning_and_backs_off` (same path) |
//! | Interrupted while staging the copy | A stray `.alc/front-stage-*` file; the front is untouched. The next relink deletes it. | `interrupted_relinks_finish_on_the_next_run` |
//! | Interrupted between moving the running front aside and renaming the copy in | No `alc.exe` until the next run of the active generation by any other path (a hub, a credential helper, or `.alc\generations\<digest>\alc.exe` run by hand), which puts the copy there. The window is two consecutive renames with everything prepared. | `interrupted_relinks_finish_on_the_next_run` |
//! | Interrupted after the copy is in place, before `front.json` | The front is the new copy but `front.json` names the old digest, so it is not recognised and spawns; that run of the active generation finds its own content at the front and only rewrites `front.json`. (Code older than this would refuse an update until then: its `front.json` check fails.) | `interrupted_relinks_finish_on_the_next_run` |
//! | A credential helper (or another command something waits on) is the first run of the active generation after an update | It runs the command and leaves the relink - an 80 MB copy and a full hash - to the next ordinary command, which spawns the active generation from the stale front and relinks there. Without any front it relinks, as below. | `a_helper_call_after_an_update_leaves_the_relink_to_the_next_command` |
//! | `--runtime` pinned | Dispatch never reads it: it selects whose daemons a command manages, after dispatch, against `generation_scope()`, which is the generation either way. | `a_pinned_runtime_behaves_the_same_in_process` |
//! | A development build run from `target/` | No `.alc` beside it: no dispatch, no relink, nothing written; its identity is its own hash, as before. | `a_development_build_runs_directly` |
//! | A front that is an older dispatcher (frozen at 2.2.0 here) | It spawns the active generation as it always did; that generation relinks the front, so old installs converge on the first command after updating, with no migration. | `an_old_dispatcher_front_converges_on_the_first_command` |
//! | Active generation changed without a relink (older code updated) | `front.json` names another digest: spawn, then the new generation relinks if it has this code. | `an_update_relinks_the_front_on_the_first_command` |
//! | `front.json` missing (an unfinished first install) | Never in-process and never relinked: finishing the bootstrap is `update`'s job, unchanged. | `locked_legacy_windows_front_reports_pending_preserves_payload_and_retries_synchronously` |
//!
//! # The Unix front
//!
//! This module is Windows only; the Unix front is described here so the two
//! are read together. On macOS and Linux the front `exec`s the active
//! generation, one process either way, and an ordinary command reads
//! `active.json` and the generation's stamp record exactly as before: it
//! never reads `front.json` or hashes the front. What the front runs itself
//! (refusing commands for a damaged install, running `update` and `doctor`
//! for it) is its own code, so it is refreshed where Windows relinks: after
//! each activation, under `publish.lock`, by the update or install that made
//! it (`update::refresh_front`) - online `update`, `update --from`, the
//! installer's `__install`, and finishing a pending activation. Any alc that
//! can be activated is a dispatcher, so the code doing it need not be the
//! generation it copies (unlike the Windows relink, which also runs commands
//! in-process). Only a front that hashes to what `front.json` records, is not
//! a symbolic link, and is not newer than the generation (by version) is
//! replaced: a staged copy in the front's own directory, one rename over the
//! front, the directory flushed, then `front.json`. The front is the resolved
//! path, as for a first install (`install_front`, and `publish_and_activate`
//! canonicalises `--install-to`): a link on `PATH` to it stays a link to the
//! refreshed file, and the link check only refuses a link swapped in since.
//!
//! | Situation | What happens | Covered by |
//! |---|---|---|
//! | An install whose front is older code | The next activation replaces it, by update or installer; a process running the old front keeps its inode. | `an_update_refreshes_an_older_unix_front`, `the_installer_refreshes_an_older_unix_front` |
//! | Killed after staging | A stray `.alc-front-*` directory beside the front, the front untouched; the next refresh removes it. | `an_interrupted_unix_front_refresh_finishes_on_the_next_run` |
//! | Killed after the rename, before `front.json` | The front is the active generation's copy under the old record: `runtime::read_front`'s rule for the same Windows state writes the record. | same |
//! | The front cannot be replaced (a read-only directory or store) | The activation stands; one line says the front could not be refreshed and why; the next activation tries again. Commands keep working: the old front still `exec`s the active generation. | `an_unwritable_front_directory_leaves_the_update_standing` |
//! | A front that does not hash to `front.json` | Refused before anything is activated (`stable front checksum mismatch`), as before. | `a_unix_front_that_does_not_verify_is_left_alone` |
//! | Rollback | Like Windows, the front stays the newest copy it has been: rolling back changes `active.json` only, and `front.json` naming another generation is healthy (the front execs whichever is active). The next activation refreshes it again, unless the front is newer than what it activates. | `a_rollback_leaves_the_unix_front_and_the_next_update_refreshes_it` |

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};

use super::verified::{self, Check};
use super::{
    ActiveManifest, FORMAT_VERSION, FrontManifest, binary_name, copy_new, generation_exe,
    platform_key, read_active_at_with, read_front_record, require_directory, shown, trace,
    write_front,
};
use crate::file_lock::FileLock;

const TRASH: &str = "trash";
const STAGE_PREFIX: &str = "front-stage-";
/// Present after a relink failed: `{"failures": <n>}`, written at the time
/// of the last failure (its modification time). An older alc's empty marker
/// counts as one failure.
const FAILED: &str = "relink-failed";
/// How long the first failure defers the next relink; each failure after it
/// doubles that, up to [`RETRY_CAP`].
const RETRY_FIRST: Duration = Duration::from_secs(60);
const RETRY_CAP: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether `front` is a verified copy of the generation `digest`, as
/// `front.json` records. Cheap when it is: two small reads and a stamp.
pub(super) fn is_generation(root: &Path, front: &Path, digest: &str) -> bool {
    matches!(read_front_record(root), Ok(Some(record)) if record.digest == digest)
        && verified::digest(Some(root), front, Check::Cached).is_ok_and(|actual| actual == digest)
}

/// Whether this process may run a command in-process as the generation
/// `digest`: `front`, the path it was started as, is a verified copy of that
/// generation (`is_generation`), *and the image this process is executing is
/// that very file*.
///
/// The second half is not implied by the first. A process started from the
/// previous front can reach this point after a relink has renamed its image
/// into trash and put the new generation's copy at its path - the window is
/// image mapping to `main`, seconds on a slow machine, and it is exactly the
/// first command after an update. Its path (`GetModuleFileNameW`, and so
/// `current_exe`, keep reporting the name the image was started under), the
/// front record and the file at the path all name the new generation, while
/// the code running is the old one. So the image is identified by file, not
/// by name: `QueryFullProcessImageNameW` reports the image's *current* name
/// (it follows a rename, where `GetModuleFileNameW` and even its own
/// `PROCESS_NAME_NATIVE` form do not), and the file found there must be the
/// one just verified - same volume serial and file index, same size and
/// write time. Asking for the name again after opening it rules out the
/// image moving between the question and the open. Anything short of that
/// proof - no name, a name that no longer opens (its directory renamed
/// since), a different file - means spawning the generation, which is always
/// correct.
///
/// The proof rests on the image name following a rename, and that was shown
/// only on local NTFS: the experiment kept in the fix session's scratch
/// folder `alc-fix-b\renameexp` (an exe renames its own running image into
/// `trash\`, writes another file at its old path, and asks again) found the
/// Win32 image name following the rename, on a fixed NTFS disk. Where it does
/// not follow, the old path comes back, opens the *new* file and the proof
/// would pass wrongly - and nothing shows it does follow on FAT or exFAT,
/// whose file ids are directory-entry positions, on ReFS (none was available
/// to test, and the documentation of `QueryFullProcessImageNameW` says
/// nothing about renames on any file system), or on a network share, where
/// the name is the redirector's. So the proof is trusted only on a local NTFS
/// volume on a fixed disk ([`proof_holds_on`]); every other volume spawns.
pub(super) fn runs_as(root: &Path, front: &Path, digest: &str) -> bool {
    if !matches!(read_front_record(root), Ok(Some(record)) if record.digest == digest) {
        return false;
    }
    let Ok((actual, stamp)) = verified::digest_and_stamp(Some(root), front, Check::Cached) else {
        return false;
    };
    actual == digest && running_image_is(&stamp)
}

/// Whether the file this process's image is, now, is the file `expected` was
/// read from.
fn running_image_is(expected: &verified::Stamp) -> bool {
    let Some(name) = image_name() else {
        return false;
    };
    // One open: the stamp and the volume both come from this handle.
    let Ok(image) = super::open_regular(&name) else {
        return false;
    };
    verified::stamp_of_open(&image).is_ok_and(|found| found.same_file_unchanged(expected))
        && proof_holds_on(&image)
        && image_name().is_some_and(|again| again == name)
}

/// `GetDriveTypeW`'s answer for a fixed disk.
const DRIVE_FIXED: u32 = 3;

/// Whether `image` is on a volume where the image name was shown to follow
/// a rename (see `runs_as`): the file system says NTFS, the file's final
/// path is on a drive letter rather than a UNC or volume-GUID path, and that
/// drive is a fixed disk - not a mapped network drive, not removable media.
/// The stamp record of `verified.rs` asks the same question of a file it
/// has just hashed.
pub(super) fn proof_holds_on(image: &std::fs::File) -> bool {
    let (Some(file_system), Some(path)) = (file_system_of(image), final_path_of(image)) else {
        return false;
    };
    proof_holds_for(&file_system, &path, drive_type)
}

/// The decision itself, apart from the queries, so tests can give it any
/// answers.
fn proof_holds_for(
    file_system: &str,
    final_path: &str,
    drive_type: impl FnOnce(&str) -> u32,
) -> bool {
    if file_system != "NTFS" {
        return false;
    }
    // `\\?\C:\...`; a network file's is `\\?\UNC\...`.
    let Some(path) = final_path.strip_prefix(r"\\?\") else {
        return false;
    };
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    drive_type(&path[..3]) == DRIVE_FIXED
}

/// The name of the file system `file` is on, from its handle. Debug builds
/// let a test say another (`ALC_DISPATCH_FILE_SYSTEM`).
fn file_system_of(file: &std::fs::File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    #[cfg(debug_assertions)]
    if let Ok(name) = std::env::var("ALC_DISPATCH_FILE_SYSTEM") {
        return Some(name);
    }
    let mut name = [0_u16; 64];
    // SAFETY: only the file system name is asked for, into a buffer of the
    // size given; the handle belongs to `file`, which outlives the call.
    let answered = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    let length = name.iter().position(|&unit| unit == 0)?;
    (answered != 0).then(|| String::from_utf16_lossy(&name[..length]))
}

/// The final path of `file`, from its handle, with its drive letter
/// (`VOLUME_NAME_DOS`).
fn final_path_of(file: &std::fs::File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };
    let mut path = vec![0_u16; 32 * 1024];
    // SAFETY: the buffer's size in characters is passed; the handle belongs
    // to `file`, which outlives the call.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    } as usize;
    (length > 0 && length < path.len()).then(|| String::from_utf16_lossy(&path[..length]))
}

/// `GetDriveTypeW` of a root such as `C:\`.
fn drive_type(root: &str) -> u32 {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let root: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated root path.
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

/// The current Win32 name of this process's image.
fn image_name() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_NAME_WIN32, QueryFullProcessImageNameW,
    };
    // The longest path Windows has.
    let mut buffer = vec![0_u16; 32 * 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: the pseudo handle needs no closing; `length` is the buffer's
    // size in characters on the way in and the name's on the way out.
    let answered = unsafe {
        QueryFullProcessImageNameW(
            GetCurrentProcess(),
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    (answered != 0).then(|| std::ffi::OsString::from_wide(&buffer[..length as usize]).into())
}

/// Whether this command line is one something else starts and waits on: the
/// `apiKeyHelper` Claude Code runs before a request (`claude-credential`), an
/// MCP server an agent waits to initialise (`mcp …`), and the daemons a
/// starter waits to come up (`bridge serve`, `hub start --foreground`). A
/// relink is an 80 MB copy and a full hash; such a command leaves it to the
/// next ordinary one (`heal`).
///
/// Read from the raw arguments, before clap: dispatch runs first. The global
/// options that take a value are skipped with their value. A command line
/// this misreads only moves the relink to another command - either way the
/// front converges and the command itself runs the same code.
pub(super) fn waited_on(args: impl IntoIterator<Item = std::ffi::OsString>) -> bool {
    let words = super::arguments(args);
    match super::command_words(&words).as_slice() {
        ["claude-credential", ..] | ["mcp", ..] | ["bridge", "serve"] => true,
        ["hub", "start"] => words.iter().any(|word| word == "--foreground"),
        _ => false,
    }
}

/// Called by a generation executable at start-up: if it is the active one and
/// the front is not its copy, make it so. Silent, never blocks, and never
/// fails the command that triggered it.
///
/// A command something waits on (`waited_on`) does not relink while there is
/// a front: it leaves that to the next ordinary command, which goes through
/// the front and so reaches the active generation either way. Without any
/// front - a relink interrupted between its two renames - it relinks, since
/// no ordinary command can run until something does.
pub(super) fn heal(root: &Path, digest: &str, waited_on: bool) {
    match try_heal(root, digest, waited_on) {
        Outcome::Relinked => trace("relinked"),
        Outcome::Unchanged => {}
        Outcome::Left => trace("relink-left"),
        Outcome::Deferred => trace("relink-deferred"),
        Outcome::Failed => {
            trace("relink-failed");
            // Backing off is best effort as well.
            record_failure(root);
        }
    }
}

/// After `update`/`--rollback` activated the generation that is running,
/// while the caller still holds `publish.lock`.
pub(crate) fn relink_locked(root: &Path, active: &ActiveManifest) {
    let front = match root.parent() {
        Some(parent) => parent.join(binary_name()),
        None => return,
    };
    if is_generation(root, &front, &active.current.digest) {
        return;
    }
    if relink(root, &front, active).is_err() {
        record_failure(root);
    } else {
        clear_failure(root);
    }
}

enum Outcome {
    /// Nothing to do, or nothing this generation should do: it is not the
    /// active one, an update is unfinished, or the install cannot be read.
    Unchanged,
    Relinked,
    /// Due, and left to the next ordinary command: this one is waited on.
    Left,
    /// Another process holds the lock, or a recent attempt failed.
    Deferred,
    /// The relink was tried and did not complete.
    Failed,
}

fn try_heal(root: &Path, digest: &str, waited_on: bool) -> Outcome {
    let Some(front) = root.parent().map(|parent| parent.join(binary_name())) else {
        return Outcome::Unchanged;
    };
    // The active manifest, if it selects this generation and no update is
    // half done. Anything unreadable is not this code's to repair.
    let active_is_this = || {
        read_active_at_with(root, &root.join("active.json"), Check::Cached)
            .ok()
            .flatten()
            .filter(|active| active.current.digest == digest && !unfinished_update(root))
    };
    let has_front_record = || matches!(read_front_record(root), Ok(Some(_)));
    // Cheap answers first: most generation starts are not the active one's,
    // or find the front already in place.
    if active_is_this().is_none() {
        return Outcome::Unchanged;
    }
    let front_exists = front.is_file();
    if waited_on && front_exists {
        // No hash, no copy, no lock: the front's content is not read. A
        // front the record names as this generation is taken at its word
        // here (the next ordinary command verifies it, as it always does),
        // and without a record there is nothing to relink.
        return match read_front_record(root) {
            Ok(Some(record)) if record.digest != digest => Outcome::Left,
            _ => Outcome::Unchanged,
        };
    }
    if is_generation(root, &front, digest) {
        sweep(root);
        return Outcome::Unchanged;
    }
    if !has_front_record() {
        return Outcome::Unchanged;
    }
    // The back-off spares every command a copy and a full hash that keep
    // failing. It never stands in the way of the two repairs that need
    // neither from a command's point of view: no front at all (nothing
    // else can run until one is there), and a front that already holds
    // this generation's content - known from the stamp record, not hashed
    // here - and only needs `front.json` written.
    if front_exists
        && failed_recently(root)
        && verified::known_digest(root, &front).is_none_or(|known| known != digest)
    {
        return Outcome::Deferred;
    }
    let Ok(_lock) = FileLock::acquire_timeout(&root.join("publish.lock"), Duration::ZERO) else {
        return Outcome::Deferred;
    };
    // Everything again under the lock: an update may have finished meanwhile.
    let Some(active) = active_is_this() else {
        return Outcome::Unchanged;
    };
    if !has_front_record() || is_generation(root, &front, digest) {
        return Outcome::Unchanged;
    }
    if relink(root, &front, &active).is_err() {
        return Outcome::Failed;
    }
    clear_failure(root);
    Outcome::Relinked
}

/// An interrupted update's markers: finishing it is `update`'s job.
fn unfinished_update(root: &Path) -> bool {
    root.join("activation.json").exists() || root.join("pending.json").exists()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Failures {
    failures: u32,
}

/// How many relinks in a row have failed, and when the last one did; `None`
/// when the last relink succeeded (no marker).
fn failures(root: &Path) -> Option<(u32, SystemTime)> {
    let path = root.join(FAILED);
    let at = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()?;
    let count = super::read_optional(&path, super::METADATA_LIMIT)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Failures>(&bytes).ok())
        .map_or(1, |recorded| recorded.failures.max(1));
    Some((count, at))
}

/// How long after the `failures`-th failure in a row the next relink waits:
/// a minute after the first, doubling, a day at most.
fn retry_after(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(20);
    RETRY_FIRST.saturating_mul(1 << doublings).min(RETRY_CAP)
}

fn failed_recently(root: &Path) -> bool {
    failed_recently_at(root, SystemTime::now())
}

fn failed_recently_at(root: &Path, now: SystemTime) -> bool {
    failures(root).is_some_and(|(count, at)| {
        // A failure dated after now - the clock moved back - says nothing.
        now.duration_since(at)
            .is_ok_and(|age| age < retry_after(count))
    })
}

/// One more failure in a row. Best effort.
fn record_failure(root: &Path) {
    let count = failures(root)
        .map_or(0, |(count, _)| count)
        .saturating_add(1);
    if let Ok(bytes) = serde_json::to_vec(&Failures { failures: count }) {
        let _ = crate::config::atomic_write(&root.join(FAILED), &bytes, true);
    }
}

/// The front is in place and recorded: whatever failed before is over.
pub(crate) fn clear_failure(root: &Path) {
    let _ = fs::remove_file(root.join(FAILED));
}

/// Debug builds only: `ALC_RELINK_FAIL` names steps of a relink to fail, so
/// tests can leave an install exactly as a failure there would:
/// `record` (writing `front.json` after the copy is in place) and `place`
/// (both renames that would put a file at the front's path, after the old
/// front was moved aside). Release builds ignore the variable.
fn injected(step: &str) -> bool {
    #[cfg(debug_assertions)]
    {
        std::env::var("ALC_RELINK_FAIL").is_ok_and(|steps| steps.split(',').any(|s| s == step))
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = step;
        false
    }
}

/// What `alc doctor` adds about the front of an install whose active
/// generation is `active`: missing, not yet the active generation's copy,
/// or a relink that keeps failing - each with what to run.
pub(super) fn notes(root: &Path, active: &ActiveManifest) -> Vec<super::FrontNote> {
    let mut notes = Vec::new();
    let Some(front) = root.parent().map(|parent| parent.join(binary_name())) else {
        return notes;
    };
    let digest = active.current.digest.as_str();
    let version = &active.current.version;
    let generation = generation_exe(root, digest);
    let has_record = matches!(read_front_record(root), Ok(Some(_)));
    if !front.exists() {
        if has_record {
            notes.push(super::FrontNote {
                bad: true,
                problem: format!(
                    "{} is missing: replacing it with alc {version} did not finish",
                    shown(&front)
                ),
                fix: format!(
                    "run `\"{}\" --version`: the installed alc puts its copy back",
                    shown(&generation)
                ),
            });
        }
    } else if has_record && !is_generation(root, &front, digest) {
        notes.push(super::FrontNote {
            bad: false,
            problem: format!(
                "{} is not a copy of alc {version} yet, so each command starts a second process",
                shown(&front)
            ),
            fix: "the next alc command replaces it".to_owned(),
        });
    }
    if let Some((count, at)) = failures(root) {
        let ago = SystemTime::now().duration_since(at).unwrap_or_default();
        let wait = retry_after(count).saturating_sub(ago);
        let times = if count == 1 {
            "once".to_owned()
        } else {
            format!("{count} times in a row")
        };
        notes.push(super::FrontNote {
            bad: false,
            problem: format!(
                "replacing {} failed {times}, last {} ago; alc tries again {}",
                shown(&front),
                span(ago),
                if wait.is_zero() {
                    "on the next command".to_owned()
                } else {
                    format!("in {}", span(wait))
                }
            ),
            fix: format!(
                "close whatever keeps it open (a virus scan, an editor, a running alc); to try \
                 again now, delete {} and run any alc command",
                shown(&root.join(FAILED))
            ),
        });
    }
    notes
}

/// A duration as a person reads it: seconds, minutes or hours.
fn span(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..120 => format!("{seconds}s"),
        120..7200 => format!("{} min", seconds / 60),
        _ => format!("{} h", seconds / 3600),
    }
}

/// Caller holds `publish.lock` and has checked that `active` is current.
fn relink(root: &Path, front: &Path, active: &ActiveManifest) -> Result<()> {
    let digest = active.current.digest.as_str();
    remove_stale_stages(root);
    if !(front.is_file() && verified::digest(Some(root), front, Check::Cached)? == digest) {
        replace_front(root, front, digest)?;
    }
    ensure!(
        !injected("record"),
        "front.json could not be written (injected)"
    );
    write_front(
        root,
        &FrontManifest {
            schema: FORMAT_VERSION,
            dispatcher: 1,
            digest: digest.to_owned(),
            version: active.current.version.clone(),
            platform: platform_key()?,
        },
    )?;
    sweep(root);
    Ok(())
}

fn replace_front(root: &Path, front: &Path, digest: &str) -> Result<()> {
    let generation = generation_exe(root, digest);
    let stage = root.join(format!("{STAGE_PREFIX}{}", unique()?));
    copy_new(&generation, &stage)?;
    let staged = (|| -> Result<verified::Stamp> {
        // The copy is checked in full once; its record then names the front.
        ensure!(
            verified::digest(None, &stage, Check::Full)? == digest,
            "the staged front does not match its generation"
        );
        verified::stamp_of(&stage)
    })();
    let stamp = match staged {
        Ok(stamp) => stamp,
        Err(error) => {
            let _ = fs::remove_file(&stage);
            return Err(error);
        }
    };
    if let Err(error) = publish(root, &stage, front) {
        let _ = fs::remove_file(&stage);
        return Err(error);
    }
    // A rename keeps the file, so what was hashed above is the front. Its
    // stamp is read again: NTFS "tunnelling" hands a name re-created within
    // seconds the creation time of the file that had it before.
    if let Ok(now) = verified::stamp_of(front)
        && now.same_file_unchanged(&stamp)
    {
        verified::adopt(root, front, &now, digest);
    }
    Ok(())
}

/// Puts the staged file at `front`: one atomic rename when nothing runs the
/// front, otherwise the running front moves into trash first.
fn publish(root: &Path, stage: &Path, front: &Path) -> Result<()> {
    // `place`: a rename that would put a file at the front's path.
    let place = |from: &Path| {
        if injected("place") {
            Err(io::Error::other("injected"))
        } else {
            fs::rename(from, front)
        }
    };
    let replace = place(stage);
    if replace.is_ok() || !front.exists() {
        return replace.context("could not place the new front");
    }
    let trash = root.join(TRASH);
    fs::create_dir_all(&trash)?;
    require_directory(&trash)?;
    let aside = trash.join(format!("alc-{}.exe", unique()?));
    fs::rename(front, &aside).context("could not move the running front aside")?;
    if let Err(error) = place(stage) {
        // Put the old front back rather than leave none.
        let _ = place(&aside);
        return Err(error).context("could not place the new front");
    }
    Ok(())
}

/// Deletes fronts nothing runs any more. One directory listing when there is
/// a trash folder, nothing when there is not.
pub(super) fn sweep(root: &Path) {
    let trash = root.join(TRASH);
    let Ok(entries) = fs::read_dir(&trash) else {
        return;
    };
    for entry in entries.flatten() {
        // Still running: Windows refuses, and a later run tries again.
        let _ = fs::remove_file(entry.path());
    }
    let _ = fs::remove_dir(&trash);
}

fn remove_stale_stages(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGE_PREFIX))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn unique() -> io::Result<String> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a local NTFS volume on a fixed disk is where the image name was
    /// shown to follow a rename; everything else spawns.
    #[test]
    fn the_image_proof_is_trusted_only_on_local_ntfs() {
        let fixed = |_: &str| DRIVE_FIXED;
        assert!(proof_holds_for("NTFS", r"\\?\C:\alc\alc.exe", fixed));
        for file_system in ["FAT", "FAT32", "exFAT", "ReFS", "ntfs", ""] {
            assert!(
                !proof_holds_for(file_system, r"\\?\C:\alc\alc.exe", fixed),
                "{file_system}"
            );
        }
        // A share reports the server's file system, NTFS included.
        for path in [
            r"\\?\UNC\server\share\alc\alc.exe",
            r"\\?\Volume{0123}\alc\alc.exe",
            r"C:\alc\alc.exe",
            r"\\?\C:",
        ] {
            assert!(!proof_holds_for("NTFS", path, fixed), "{path}");
        }
        // A mapped network drive, removable media, a RAM disk, or a root
        // the system does not know.
        for drive in [0, 1, 2, 4, 5, 6] {
            assert!(
                !proof_holds_for("NTFS", r"\\?\Z:\alc\alc.exe", |_| drive),
                "{drive}"
            );
        }
        // The root asked about is the drive's.
        proof_holds_for("NTFS", r"\\?\D:\x\alc.exe", |root| {
            assert_eq!(root, r"D:\");
            DRIVE_FIXED
        });
    }

    /// The commands something waits on, as alc itself writes or starts them,
    /// and the ordinary commands that must still relink.
    #[test]
    fn commands_something_waits_on_are_told_apart_from_ordinary_ones() {
        let line = |words: &[&str]| {
            waited_on(
                std::iter::once("alc.exe")
                    .chain(words.iter().copied())
                    .map(std::ffi::OsString::from),
            )
        };
        // The apiKeyHelper line, with and without a pinned runtime.
        assert!(line(&[
            "--config-dir",
            r"C:\Users\Ada Lovelace\.config\alc",
            "--runtime",
            "0123456789ab",
            "claude-credential",
            "codex-0123456789ab",
        ]));
        assert!(line(&["claude-credential", "profile:openrouter"]));
        assert!(line(&["--config-dir=C:\\cfg", "claude-credential", "x"]));
        assert!(line(&["mcp", "agy"]));
        assert!(line(&["--config-dir", "c", "bridge", "serve"]));
        assert!(line(&["hub", "start", "--foreground"]));
        assert!(line(&["--bind-lan", "hub", "start", "--foreground"]));
        // A value that happens to spell a command is a value.
        assert!(!line(&["--name", "mcp", "claude"]));
        assert!(!line(&["-p", "claude-credential", "doctor"]));
        let ordinary_lines: [&[&str]; 11] = [
            &["--version"],
            &[],
            &["doctor"],
            &["claude", "mcp"],
            &["claude", "--", "claude-credential"],
            &["bridge", "status"],
            &["bridge"],
            &["hub", "start"],
            &["hub", "status"],
            &["update", "--rollback", "previous"],
            &["codex", "claude-credential"],
        ];
        for ordinary in ordinary_lines {
            assert!(!line(ordinary), "{ordinary:?}");
        }
    }

    /// One failed relink - an antivirus scan that held the front for a
    /// moment - costs a minute of two-process commands, not a day; a front
    /// that keeps failing is tried less and less often, a day apart at most.
    #[test]
    fn the_back_off_starts_at_a_minute_and_doubles_to_a_day() {
        let minutes = |count| retry_after(count).as_secs() / 60;
        assert_eq!(
            (1..=6).map(minutes).collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 32]
        );
        assert_eq!(minutes(11), 1024);
        assert_eq!(retry_after(12), RETRY_CAP);
        assert_eq!(retry_after(u32::MAX), RETRY_CAP);
        // A marker from no failure at all is still one.
        assert_eq!(retry_after(0), RETRY_FIRST);

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(failures(root).is_none());
        record_failure(root);
        record_failure(root);
        record_failure(root);
        let (count, at) = failures(root).unwrap();
        assert_eq!(count, 3);
        // Four minutes after the third failure in a row.
        assert!(failed_recently_at(root, at + Duration::from_secs(3 * 60)));
        assert!(!failed_recently_at(root, at + Duration::from_secs(4 * 60)));
        // The clock moved back past the failure: retried.
        assert!(!failed_recently_at(root, at - Duration::from_secs(1)));
        // An older alc's marker is empty: one failure.
        fs::write(root.join(FAILED), b"").unwrap();
        assert_eq!(failures(root).unwrap().0, 1);
        record_failure(root);
        assert_eq!(failures(root).unwrap().0, 2);
        clear_failure(root);
        assert!(failures(root).is_none());
        assert!(!failed_recently(root));
    }

    #[test]
    fn spans_read_as_seconds_minutes_or_hours() {
        assert_eq!(span(Duration::from_secs(59)), "59s");
        assert_eq!(span(Duration::from_secs(600)), "10 min");
        assert_eq!(span(Duration::from_secs(5 * 3600)), "5 h");
    }

    /// What this machine's own test binary is on: the suite runs from local
    /// NTFS, so the queries answer and the proof holds.
    #[test]
    fn this_volume_answers_the_queries() {
        if std::env::var_os("ALC_DISPATCH_FILE_SYSTEM").is_some() {
            return;
        }
        let image = super::super::open_regular(&std::env::current_exe().unwrap()).unwrap();
        let file_system = file_system_of(&image).unwrap();
        let path = final_path_of(&image).unwrap();
        assert!(path.starts_with(r"\\?\"), "{path}");
        if file_system == "NTFS" && drive_type(&path[4..7]) == DRIVE_FIXED {
            assert!(proof_holds_on(&image));
        }
    }
}
