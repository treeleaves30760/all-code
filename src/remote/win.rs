//! The places where Windows' process and console model differs enough from
//! unix that the shared remote-control code cannot paper over it.
//!
//! Each item here exists because of something measured on a real Windows
//! machine rather than read in documentation, and says so.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
    CTRL_SHUTDOWN_EVENT, DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, ReadConsoleW,
    STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
    SetConsoleMode,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
};

/// Starts a process that has to outlive this one and the console it runs in.
///
/// Two things differ from a plain spawn, and both were found by measuring:
///
/// * `Command::spawn` hands the child every inheritable handle this process
///   holds, whatever its `Stdio` says - Windows has no per-spawn list without
///   an API std does not use. This process's own stdout and stderr are
///   inheritable whenever something captured them, so the hub went on
///   holding its caller's output pipe for as long as it ran: a test harness,
///   a CI step or a script reading `alc hub start` waited for an end of file
///   that never came. That was the whole of the "hang" that kept remote
///   control off Windows - the hub itself came up and went away normally.
///   The std handles are made non-inheritable for the length of the spawn,
///   so the hub gets the NUL handles std opened for it and nothing else.
/// * `DETACHED_PROCESS` leaves the hub with no console at all, and then every
///   console program it runs - a pairmux probe, twice a second - opens a new
///   visible console window of its own. `CREATE_NO_WINDOW` gives the hub a
///   console nobody can see, which those children share instead.
///
/// It also asks to leave the caller's job object, so a terminal or an SSH
/// session that kills its job when it closes does not take the hub with it.
/// A job that does not allow that refuses with access denied, and the spawn
/// is retried inside it rather than failed.
pub(crate) fn spawn_detached(command: &mut Command) -> io::Result<Child> {
    let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    without_inheritable_std_handles(|| {
        command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
        match command.spawn() {
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                command.creation_flags(flags);
                command.spawn()
            }
            other => other,
        }
    })
}

/// Runs `spawn` with this process's std handles marked non-inheritable, and
/// puts back whichever it changed.
///
/// Only the flag is touched, never the handles: this process keeps writing
/// to them as before. A child given `Stdio::inherit` elsewhere is unaffected
/// too, because std duplicates a handle into an inheritable copy for that
/// case rather than relying on the original's flag.
fn without_inheritable_std_handles<T>(spawn: impl FnOnce() -> T) -> T {
    let mut changed: Vec<HANDLE> = Vec::new();
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain Win32 calls on this process's own standard handles,
        // which it neither closes nor replaces here. A missing handle comes
        // back null or invalid and is skipped.
        unsafe {
            let handle = GetStdHandle(id);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut flags = 0;
            if GetHandleInformation(handle, &mut flags) == 0 || flags & HANDLE_FLAG_INHERIT == 0 {
                continue;
            }
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) != 0 {
                changed.push(handle);
            }
        }
    }
    let result = spawn();
    for handle in changed {
        // SAFETY: the same handles, still open, having their flag put back.
        unsafe {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
    }
    result
}

/// The console's input and output modes as they were before a shared session
/// took the terminal over, put back when this is dropped.
///
/// The relay writes the agent's escape sequences to the console verbatim and
/// reads keystrokes as the bytes a terminal would send, which is what a unix
/// terminal does in raw mode and what a Windows console only does when asked:
/// without virtual-terminal processing the output shows up as literal
/// `←[31m` text, and without virtual-terminal input the arrow keys produce
/// nothing at all, so the agent could not be driven from the keyboard that
/// launched it. `DISABLE_NEWLINE_AUTO_RETURN` makes a line feed only a line
/// feed, as raw mode makes it on unix, because the agent already sends the
/// carriage return it wants.
pub(crate) struct VtConsole {
    input: Option<CONSOLE_MODE>,
    output: Option<CONSOLE_MODE>,
}

impl VtConsole {
    /// Switches both modes on, saving what they were.
    ///
    /// Called before crossterm's raw mode, so the saved input mode is the
    /// user's own rather than raw mode's; restoring it undoes both.
    pub(crate) fn enable() -> Self {
        let console = Self {
            input: add_mode(STD_INPUT_HANDLE, ENABLE_VIRTUAL_TERMINAL_INPUT),
            output: add_mode(
                STD_OUTPUT_HANDLE,
                ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN,
            ),
        };
        SAVED_INPUT.store(console.input.unwrap_or(NOTHING_SAVED), Ordering::Release);
        SAVED_OUTPUT.store(console.output.unwrap_or(NOTHING_SAVED), Ordering::Release);
        RESTORE_ON_EXIT.call_once(|| {
            // SAFETY: registers a handler with the signature the API
            // requires; it only swaps two atomics and sets console modes.
            unsafe {
                SetConsoleCtrlHandler(Some(restore_on_exit), 1);
            }
        });
        console
    }

    pub(crate) fn restore(&mut self) {
        SAVED_INPUT.store(NOTHING_SAVED, Ordering::Release);
        SAVED_OUTPUT.store(NOTHING_SAVED, Ordering::Release);
        if let Some(mode) = self.input.take() {
            set_mode(STD_INPUT_HANDLE, mode);
        }
        if let Some(mode) = self.output.take() {
            set_mode(STD_OUTPUT_HANDLE, mode);
        }
    }
}

/// The modes `VtConsole` saved, for a console control handler to put back.
///
/// Ctrl+Break, closing the window, logging off and shutting down each end the
/// process through the console's default handler, which runs no destructor -
/// so a terminal left in raw mode with virtual-terminal input would stay that
/// way for whatever the shell started next. This is the Windows half of what
/// `local::unix_signals` does for SIGTERM and SIGHUP. Atomics because the
/// handler runs on a thread of its own with no way to reach the guard.
static SAVED_INPUT: AtomicU32 = AtomicU32::new(NOTHING_SAVED);
static SAVED_OUTPUT: AtomicU32 = AtomicU32::new(NOTHING_SAVED);
static RESTORE_ON_EXIT: Once = Once::new();

/// Not a mode any console reports: every flag at once.
const NOTHING_SAVED: CONSOLE_MODE = u32::MAX;

unsafe extern "system" fn restore_on_exit(event: u32) -> windows_sys::core::BOOL {
    if matches!(
        event,
        CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
    ) {
        let input = SAVED_INPUT.swap(NOTHING_SAVED, Ordering::AcqRel);
        if input != NOTHING_SAVED {
            set_mode(STD_INPUT_HANDLE, input);
        }
        let output = SAVED_OUTPUT.swap(NOTHING_SAVED, Ordering::AcqRel);
        if output != NOTHING_SAVED {
            set_mode(STD_OUTPUT_HANDLE, output);
        }
    }
    // Not handled: the process still ends the way it was asked to.
    0
}

/// This console's keyboard, read without std's end-of-file convention.
///
/// `io::stdin` on a console drops a Ctrl+Z at the end of a read - DOS's end
/// of file - so a lone Ctrl+Z came back as a zero-length read, which is end
/// of input everywhere else: the shared session stopped taking keys, the
/// detach keys included, the first time anybody pressed it. Measured. An
/// agent has its own use for Ctrl+Z and a console has no end of input, so
/// this reads the console directly and hands on every character as UTF-8.
pub(crate) struct ConsoleInput {
    /// Encoded but not yet read.
    pending: Vec<u8>,
    /// The first half of a character whose second half is still to come.
    high_surrogate: Option<u16>,
}

impl ConsoleInput {
    /// `None` when stdin is not a console, which std then reads as usual.
    pub(crate) fn open() -> Option<Self> {
        let mut mode = 0;
        // SAFETY: a plain query on this process's own standard handle.
        let console = unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            !handle.is_null() && GetConsoleMode(handle, &mut mode) != 0
        };
        console.then(|| Self {
            pending: Vec::new(),
            high_surrogate: None,
        })
    }

    fn decode(&mut self, units: &[u16]) {
        let mut units: Vec<u16> = self
            .high_surrogate
            .take()
            .into_iter()
            .chain(units.iter().copied())
            .collect();
        if units
            .last()
            .is_some_and(|last| (0xD800..0xDC00).contains(last))
        {
            self.high_surrogate = units.pop();
        }
        let mut encoded = [0_u8; 4];
        for character in char::decode_utf16(units) {
            let character = character.unwrap_or(char::REPLACEMENT_CHARACTER);
            self.pending
                .extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
        }
    }
}

impl io::Read for ConsoleInput {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.pending.is_empty() {
            let mut wide = [0_u16; 512];
            let mut read = 0;
            // SAFETY: `wide` is as long as the count passed, the count
            // written goes to a local, and no read-control block is given -
            // which is the point: that block is what makes Ctrl+Z special.
            let ok = unsafe {
                ReadConsoleW(
                    GetStdHandle(STD_INPUT_HANDLE),
                    wide.as_mut_ptr().cast(),
                    wide.len() as u32,
                    &mut read,
                    std::ptr::null(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            self.decode(&wide[..read as usize]);
        }
        let count = buffer.len().min(self.pending.len());
        buffer[..count].copy_from_slice(&self.pending[..count]);
        self.pending.drain(..count);
        Ok(count)
    }
}

impl Drop for VtConsole {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Adds `extra` to a console handle's mode and returns what it was, or `None`
/// when the handle is not a console.
///
/// A console too old for the flag refuses the whole call; the new mode is
/// then retried without `DISABLE_NEWLINE_AUTO_RETURN`, which is the one of
/// the three a legacy console is most likely not to know.
fn add_mode(id: STD_HANDLE, extra: CONSOLE_MODE) -> Option<CONSOLE_MODE> {
    // SAFETY: plain Win32 calls on this process's own standard handle.
    unsafe {
        let handle = GetStdHandle(id);
        let mut mode = 0;
        if handle.is_null() || GetConsoleMode(handle, &mut mode) == 0 {
            return None;
        }
        if SetConsoleMode(handle, mode | extra) == 0 {
            SetConsoleMode(handle, mode | (extra & !DISABLE_NEWLINE_AUTO_RETURN));
        }
        Some(mode)
    }
}

fn set_mode(id: STD_HANDLE, mode: CONSOLE_MODE) {
    // SAFETY: plain Win32 calls on this process's own standard handle.
    unsafe {
        let handle = GetStdHandle(id);
        if !handle.is_null() {
            SetConsoleMode(handle, mode);
        }
    }
}

/// Keeps Ctrl+C and Ctrl+Break from ending this process, and records that
/// one arrived.
///
/// Every process attached to a console receives its control events - this
/// one and every child sharing its console alike. A child decides what
/// Ctrl+C means for itself, and this process dying of it instead would leave
/// that child running with nothing watching it (see `tunnel`).
///
/// A handler routine rather than `SetConsoleCtrlHandler(NULL, TRUE)`, because
/// the NULL form is inherited by child processes and would switch Ctrl+C off
/// for them too; a routine is this process's alone.
pub(crate) fn ignore_console_interrupts() {
    unsafe extern "system" fn handler(event: u32) -> windows_sys::core::BOOL {
        if event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT {
            crate::remote::tunnel::record_interrupt();
            return 1;
        }
        0
    }
    // SAFETY: registers a handler with the signature the API requires; the
    // function is a plain `extern "system" fn` that only stores to a
    // process-wide AtomicBool.
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

/// A Windows job object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
///
/// Keeping this handle open for the life of a child process ensures that if
/// alc is ended abruptly (for example by `TerminateProcess`, `taskkill /F`,
/// or Task Manager), the kernel closes the handle and terminates every
/// process in the job.
///
/// The process is assigned after it has started, so anything it started
/// before that is outside the job. The tunnel programs start nothing of
/// their own that early.
pub(crate) struct KillOnCloseJob(HANDLE);

// SAFETY: A Win32 job object handle has no thread affinity and can be closed
// from any thread.
unsafe impl Send for KillOnCloseJob {}

impl KillOnCloseJob {
    pub(crate) fn assign(child: &Child) -> io::Result<Self> {
        // SAFETY: creates an unnamed job object with default security.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain C struct
        // where zero-initialisation is valid; we only set the kill-on-close
        // limit flag and pass its exact size.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `child.as_raw_handle()` is a valid process handle owned by
        // `child` for the duration of this call.
        let ok = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid job handle owned solely by this struct.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(reads: &[&[u16]]) -> String {
        let mut input = ConsoleInput {
            pending: Vec::new(),
            high_surrogate: None,
        };
        for units in reads {
            input.decode(units);
        }
        String::from_utf8(input.pending).unwrap()
    }

    /// Ctrl+Z is a key like any other here, which is the reason this reader
    /// exists: std drops it, and a lone one read as the end of input.
    #[test]
    fn ctrl_z_is_passed_on_as_a_byte() {
        assert_eq!(decoded(&[&[0x1a]]), "\u{1a}");
        assert_eq!(decoded(&[&[0x61, 0x1a]]), "a\u{1a}");
    }

    /// A character outside the basic plane arrives as two UTF-16 units, and
    /// a console read can end between them.
    #[test]
    fn a_character_split_across_two_reads_is_put_back_together() {
        // U+1F600 is d83d de00.
        assert_eq!(decoded(&[&[0x61, 0xd83d], &[0xde00, 0x62]]), "a\u{1f600}b");
        // A lone low surrogate can never be completed.
        assert_eq!(decoded(&[&[0xde00]]), "\u{fffd}");
    }

    #[test]
    fn kill_on_close_job_terminates_child_when_handle_drops() {
        // One process and no shell around it: a child `cmd` started before
        // the job was assigned would not be in the job, and would outlive
        // the test holding its output.
        let mut child = Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let job = KillOnCloseJob::assign(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        drop(job);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child did not exit after job handle was dropped"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
