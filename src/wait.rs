//! Waiting on work another process is doing, for as long as there is
//! evidence it is still doing it.
//!
//! A fixed timeout is a guess at how long the work takes, and on a machine
//! where starting one process takes seconds the guess runs out while the work
//! is still going: a hub start, a bridge start, a drain. So a wait here looks,
//! once a second, at whether the process doing the work is still alive:
//!
//! - done: returns at once, whenever that is, so a fast machine waits no
//!   longer than it did;
//! - alive: keeps waiting, up to a ceiling of minutes for a process that is
//!   alive but stuck, and says once what it is waiting for;
//! - gone: stops at once, after one last look at whether the work got done;
//! - no evidence either way (an older alc that does not say who it is): waits
//!   for as long as the fixed timeout always did, and no longer.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;

/// What a look at the process doing the work found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Worker {
    Alive,
    Gone,
    /// Nothing says either way.
    Unknown,
}

impl Worker {
    /// The look for a child this process started: exact, and immune to the
    /// pid being reused once it has exited.
    pub(crate) fn child(child: &mut std::process::Child) -> Self {
        match child.try_wait() {
            Ok(None) => Self::Alive,
            Ok(Some(_)) => Self::Gone,
            Err(_) => Self::Unknown,
        }
    }
}

/// How a wait ended without the work being done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GaveUp {
    /// The process doing the work exited.
    Gone,
    /// Alive throughout, but not done by the ceiling.
    Stuck,
    /// No sign of life for as long as a fixed timeout would have waited.
    Silent,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Patience {
    /// The most to wait without seeing the worker alive: what the fixed
    /// timeout was before.
    pub(crate) unproven: Duration,
    /// The most to wait however alive the worker is.
    pub(crate) ceiling: Duration,
    /// When to say, once, what is being waited for.
    pub(crate) note_after: Duration,
    /// How often to look at the worker.
    pub(crate) look: Duration,
    /// How long to pause between tries; zero when the try itself blocks.
    pub(crate) poll: Duration,
}

/// The most any of these waits goes on for a process that is alive but never
/// finishes.
pub(crate) const CEILING: Duration = Duration::from_secs(5 * 60);

/// When a wait still going is explained to the person waiting.
pub(crate) const NOTE_AFTER: Duration = Duration::from_secs(5);

/// How often a wait looks at whether its worker is still alive.
pub(crate) const LOOK: Duration = Duration::from_secs(1);

impl Patience {
    /// The usual shape: `unproven` is the old fixed timeout.
    pub(crate) fn new(unproven: Duration, poll: Duration) -> Self {
        Self {
            unproven,
            ceiling: CEILING,
            note_after: NOTE_AFTER,
            look: LOOK,
            poll,
        }
    }

    /// Tries `attempt` until it gives an answer, for as long as `worker`
    /// shows the work is still being done. `note` is called at most once.
    /// An error from `attempt` ends the wait with that error.
    pub(crate) fn wait<T>(
        &self,
        attempt: impl FnMut() -> Result<Option<T>>,
        worker: impl FnMut() -> Worker,
        note: impl FnMut(),
    ) -> Result<Result<T, GaveUp>> {
        self.wait_on(&SystemClock, attempt, worker, note)
    }

    /// [`Patience::wait`] on a given clock, which tests replace.
    pub(crate) fn wait_on<T>(
        &self,
        clock: &impl Clock,
        mut attempt: impl FnMut() -> Result<Option<T>>,
        mut worker: impl FnMut() -> Worker,
        mut note: impl FnMut(),
    ) -> Result<Result<T, GaveUp>> {
        let started = clock.now();
        let mut last_alive = started;
        let mut next_look = started;
        let mut noted = false;
        loop {
            if let Some(done) = attempt()? {
                return Ok(Ok(done));
            }
            let now = clock.now();
            if now >= next_look {
                next_look = now + self.look;
                match worker() {
                    Worker::Alive => last_alive = now,
                    // The work may have been finished just as it exited;
                    // anything else the last try finds is the exit's doing.
                    Worker::Gone => {
                        return Ok(match attempt() {
                            Ok(Some(done)) => Ok(done),
                            _ => Err(GaveUp::Gone),
                        });
                    }
                    Worker::Unknown => {}
                }
            }
            let waited = now.duration_since(started);
            if waited >= self.ceiling {
                return Ok(Err(GaveUp::Stuck));
            }
            if now.duration_since(last_alive) >= self.unproven {
                return Ok(Err(GaveUp::Silent));
            }
            if !noted && waited >= self.note_after {
                noted = true;
                note();
            }
            if !self.poll.is_zero() {
                clock.sleep(self.poll);
            }
        }
    }
}

/// Where a wait reads the time and pauses.
pub(crate) trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

/// The real one.
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

/// A clock that moves only when something sleeps on it or advances it, so a
/// test of minutes of waiting takes no time and reads the same under any
/// load.
#[cfg(test)]
pub(crate) struct TestClock {
    start: Instant,
    elapsed: std::cell::Cell<Duration>,
}

#[cfg(test)]
impl TestClock {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
            elapsed: std::cell::Cell::new(Duration::ZERO),
        }
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.elapsed.get()
    }

    pub(crate) fn advance(&self, by: Duration) {
        self.elapsed.set(self.elapsed.get() + by);
    }
}

#[cfg(test)]
impl Clock for TestClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed.get()
    }

    fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }
}

/// A process as another process can name it on disk: its pid, and when it
/// started. A pid alone is not a process: Windows hands a dead process's pid
/// to a new one within minutes, and a waiter that trusted the pid would wait
/// its full ceiling on a stranger. With the start time, "alive" means this
/// pid is running *and* started at that moment.
///
/// Written into a lock's holder record and a bridge starter's mark. A record
/// without a start time - an older alc's, or one caught half written - says
/// nothing either way: [`ProcessId::look`] is then [`Worker::Unknown`], which
/// every caller treats as it did before holder records existed (the short,
/// fixed or age-based rules), never as alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcessId {
    pub(crate) pid: u32,
    /// In the platform's own unit and epoch: Windows `FILETIME` ticks, Linux
    /// clock ticks since boot, macOS microseconds since 1970. Only ever
    /// compared with a reading of the same machine.
    pub(crate) started: Option<u64>,
}

impl ProcessId {
    /// This process.
    pub(crate) fn current() -> Self {
        static OWN: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let pid = std::process::id();
        Self {
            pid,
            started: *OWN.get_or_init(|| match start_of(pid) {
                Start::At(started) => Some(started),
                Start::Gone | Start::Unknown => None,
            }),
        }
    }

    /// A pid with no start time: what an older record says.
    #[cfg(test)]
    pub(crate) fn unproven(pid: u32) -> Self {
        Self { pid, started: None }
    }

    /// Whether the process this names is running now.
    pub(crate) fn look(&self) -> Worker {
        let Some(recorded) = self.started else {
            return Worker::Unknown;
        };
        match start_of(self.pid) {
            Start::At(started) if started == recorded => Worker::Alive,
            // Exited, or the pid now belongs to a process that started at
            // another moment.
            Start::At(_) | Start::Gone => Worker::Gone,
            Start::Unknown => Worker::Unknown,
        }
    }

    /// `look` is `Alive`.
    pub(crate) fn alive(&self) -> bool {
        self.look() == Worker::Alive
    }
}

/// What the system says about when a pid's process started.
enum Start {
    At(u64),
    /// No process has this pid, or the one that had it has exited.
    Gone,
    /// The question could not be answered (no permission, no support).
    Unknown,
}

#[cfg(windows)]
fn start_of(pid: u32) -> Start {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: handles opened for querying only and closed before return;
    // the FILETIME out-parameters are plain values owned here.
    unsafe {
        let mut handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        let mut can_wait = true;
        if handle.is_null() {
            match GetLastError() {
                ERROR_INVALID_PARAMETER => return Start::Gone,
                // A process of another integrity level may refuse waiting
                // and still answer the query.
                ERROR_ACCESS_DENIED => {
                    handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                    can_wait = false;
                    if handle.is_null() {
                        return match GetLastError() {
                            ERROR_INVALID_PARAMETER => Start::Gone,
                            _ => Start::Unknown,
                        };
                    }
                }
                _ => return Start::Unknown,
            }
        }
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let timed = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        // The exit code says nothing on its own: a process can exit *with*
        // 259, `STILL_ACTIVE`. A process handle is signalled exactly when
        // the process has ended.
        let running = if can_wait {
            match WaitForSingleObject(handle, 0) {
                WAIT_TIMEOUT => Some(true),
                WAIT_OBJECT_0 => Some(false),
                _ => None,
            }
        } else {
            let mut code = 0;
            match GetExitCodeProcess(handle, &mut code) != 0 {
                // Ended, certainly.
                true if code != STILL_ACTIVE => Some(false),
                // Running, or ended with 259: cannot tell.
                _ => None,
            }
        };
        CloseHandle(handle);
        let started = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        match (timed, running) {
            (_, Some(false)) => Start::Gone,
            (true, Some(true)) => Start::At(started),
            _ => Start::Unknown,
        }
    }
}

/// Field 22 of `/proc/<pid>/stat`, the start time in clock ticks since boot.
#[cfg(target_os = "linux")]
fn start_of(pid: u32) -> Start {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => match parse_stat(&stat) {
            // A zombie or a dead task has exited; only its parent's wait
            // keeps the entry.
            Some(('Z' | 'X' | 'x', _)) => Start::Gone,
            Some((_, started)) => Start::At(started),
            None => Start::Unknown,
        },
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            Start::Gone
        }
        Err(_) => Start::Unknown,
    }
}

/// The state (field 3) and start time (field 22) of a `stat` line. The
/// command name in field 2 is in parentheses and may itself contain spaces
/// and parentheses, so the fields are counted from the *last* `)`.
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &str) -> Option<(char, u64)> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    // Fields 4 to 21 are 18 fields; the next is 22.
    let started = fields.nth(18)?.parse().ok()?;
    Some((state, started))
}

/// `proc_pidinfo(PROC_PIDTBSDINFO)`: the start time in microseconds since
/// 1970, and the process's status.
#[cfg(target_os = "macos")]
fn start_of(pid: u32) -> Start {
    /// `SZOMB` in `<sys/proc.h>`.
    const ZOMBIE: u32 = 5;
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return Start::Gone;
    };
    // SAFETY: an all-zero proc_bsdinfo is a valid value; the size passed is
    // the buffer's own, and the call writes at most that many bytes.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if read != size {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Start::Gone,
            _ => Start::Unknown,
        };
    }
    if info.pbi_status == ZOMBIE {
        return Start::Gone;
    }
    Start::At(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// Elsewhere nothing says when a process started: every record is unproven.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn start_of(_pid: u32) -> Start {
    Start::Unknown
}

/// Whether a process with this pid is running. A pid alone: for callers
/// that have nothing more (`ProcessId` is the identity to record).
#[cfg(unix)]
pub(crate) fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 sends nothing; it only asks whether `pid` exists.
    // EPERM means it does, and belongs to someone else.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// Whether a process with this pid is running. A pid alone: for callers
/// that have nothing more (`ProcessId` is the identity to record).
#[cfg(windows)]
pub(crate) fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: a handle opened for waiting only, closed before return.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if handle.is_null() {
            // Refused is a process that exists (one running elevated, say);
            // only a pid nothing holds is gone.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        // Not the exit code: a process can exit with 259, `STILL_ACTIVE`.
        let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        running
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn quick() -> Patience {
        Patience {
            unproven: Duration::from_millis(60),
            ceiling: Duration::from_millis(400),
            note_after: Duration::from_millis(30),
            look: Duration::from_millis(5),
            poll: Duration::from_millis(2),
        }
    }

    // Every wait below runs on a `TestClock`: time moves only by the wait's
    // own pauses, so the results and the moments they are reached are exact,
    // whatever else the machine is doing.

    #[test]
    fn work_already_done_returns_at_once_without_a_look_or_a_note() {
        let clock = TestClock::new();
        let looked = Cell::new(false);
        let noted = Cell::new(false);
        let done = quick()
            .wait_on(
                &clock,
                || Ok(Some(7)),
                || {
                    looked.set(true);
                    Worker::Alive
                },
                || noted.set(true),
            )
            .unwrap();
        assert_eq!(done, Ok(7));
        assert!(!looked.get() && !noted.get());
        assert_eq!(clock.elapsed(), Duration::ZERO);
    }

    #[test]
    fn a_live_worker_is_waited_for_past_the_old_timeout_and_noted_once() {
        // Done after 150 ms: well past `unproven` (60 ms), which is all a
        // fixed timeout would have allowed.
        let clock = TestClock::new();
        let notes = Cell::new(Vec::new());
        let done = quick()
            .wait_on(
                &clock,
                || Ok((clock.elapsed() >= Duration::from_millis(150)).then_some("up")),
                || Worker::Alive,
                || {
                    let mut at = notes.take();
                    at.push(clock.elapsed());
                    notes.set(at);
                },
            )
            .unwrap();
        assert_eq!(done, Ok("up"));
        assert_eq!(clock.elapsed(), Duration::from_millis(150));
        // Once, as soon as `note_after` had passed.
        assert_eq!(notes.take(), [Duration::from_millis(30)]);
    }

    #[test]
    fn a_worker_that_exits_ends_the_wait_at_once() {
        let clock = TestClock::new();
        let alive_until = Duration::from_millis(20);
        let seen_gone = Cell::new(None);
        let result = quick()
            .wait_on(
                &clock,
                || Ok(None::<()>),
                || {
                    if clock.elapsed() < alive_until {
                        Worker::Alive
                    } else {
                        seen_gone.set(Some(clock.elapsed()));
                        Worker::Gone
                    }
                },
                || {},
            )
            .unwrap();
        assert_eq!(result, Err(GaveUp::Gone));
        // At the first look after it exited - within one look of it - and
        // well before `unproven` would have run out, let alone the ceiling.
        let gone = seen_gone.get().unwrap();
        assert_eq!(clock.elapsed(), gone);
        assert!(gone >= alive_until && gone < alive_until + quick().look + quick().poll);
    }

    #[test]
    fn work_finished_as_the_worker_exited_still_counts() {
        let clock = TestClock::new();
        let tries = Cell::new(0);
        let result = quick()
            .wait_on(
                &clock,
                || {
                    tries.set(tries.get() + 1);
                    Ok((tries.get() > 1).then_some(()))
                },
                || Worker::Gone,
                || {},
            )
            .unwrap();
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn a_live_but_stuck_worker_is_given_up_on_at_the_ceiling() {
        let clock = TestClock::new();
        let result = quick()
            .wait_on(&clock, || Ok(None::<()>), || Worker::Alive, || {})
            .unwrap();
        assert_eq!(result, Err(GaveUp::Stuck));
        assert_eq!(clock.elapsed(), Duration::from_millis(400));
    }

    /// The real ceiling, five minutes, with no real waiting.
    #[test]
    fn the_real_ceiling_is_five_minutes() {
        let clock = TestClock::new();
        let result = Patience::new(Duration::from_secs(10), Duration::from_millis(100))
            .wait_on(&clock, || Ok(None::<()>), || Worker::Alive, || {})
            .unwrap();
        assert_eq!(result, Err(GaveUp::Stuck));
        assert_eq!(clock.elapsed(), CEILING);
    }

    #[test]
    fn without_evidence_the_wait_is_the_old_fixed_timeout() {
        let clock = TestClock::new();
        let result = quick()
            .wait_on(&clock, || Ok(None::<()>), || Worker::Unknown, || {})
            .unwrap();
        assert_eq!(result, Err(GaveUp::Silent));
        assert_eq!(clock.elapsed(), Duration::from_millis(60));
    }

    #[test]
    fn evidence_that_stops_is_waited_on_only_the_old_timeout_more() {
        let clock = TestClock::new();
        let last_alive = Cell::new(Duration::ZERO);
        let result = quick()
            .wait_on(
                &clock,
                || Ok(None::<()>),
                || {
                    if clock.elapsed() < Duration::from_millis(100) {
                        last_alive.set(clock.elapsed());
                        Worker::Alive
                    } else {
                        Worker::Unknown
                    }
                },
                || {},
            )
            .unwrap();
        // `unproven` after the last look that saw it alive, and not the
        // ceiling.
        assert_eq!(result, Err(GaveUp::Silent));
        assert_eq!(
            clock.elapsed(),
            last_alive.get() + Duration::from_millis(60)
        );
    }

    #[test]
    fn an_error_from_the_try_ends_the_wait_with_it() {
        let error = quick()
            .wait_on(
                &TestClock::new(),
                || anyhow::bail!("closed"),
                || -> Worker { unreachable!() },
                || {},
            )
            .map(|_: Result<(), GaveUp>| ())
            .unwrap_err();
        assert_eq!(error.to_string(), "closed");
    }

    #[test]
    fn this_process_is_alive() {
        assert!(process_alive(std::process::id()));
        // Past any pid either platform hands out.
        assert!(!process_alive(0x7fff_fff0));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_process_is_its_pid_and_its_start_time() {
        let own = ProcessId::current();
        assert!(own.started.is_some());
        assert_eq!(own.look(), Worker::Alive);
        assert!(own.alive());
        // This pid, but a process that started at another moment: the pid
        // was reused, and the process recorded is gone.
        for other in [own.started.unwrap() + 1, own.started.unwrap() - 1, 0] {
            let reused = ProcessId {
                started: Some(other),
                ..own
            };
            assert_eq!(reused.look(), Worker::Gone, "{other}");
        }
        // A pid nothing holds.
        let gone = ProcessId {
            pid: 0x7fff_fff0,
            started: own.started,
        };
        assert_eq!(gone.look(), Worker::Gone);
    }

    /// An older record, or one caught half written, says nothing: never
    /// alive, even naming a live pid.
    #[test]
    fn a_pid_without_a_start_time_is_unknown() {
        assert_eq!(
            ProcessId::unproven(std::process::id()).look(),
            Worker::Unknown
        );
        assert_eq!(ProcessId::unproven(0x7fff_fff0).look(), Worker::Unknown);
    }

    /// A process that exits *with* 259 used to look alive: 259 is
    /// `STILL_ACTIVE`, which `GetExitCodeProcess` also answers for a process
    /// that is running. The handle held here keeps the pid from being reused.
    #[cfg(windows)]
    #[test]
    fn a_process_that_exited_with_259_is_not_alive() {
        let mut child = std::process::Command::new("cmd")
            .args(["/d", "/c", "exit 259"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let started = match start_of(pid) {
            Start::At(started) => Some(started),
            // Already exited by the time it was asked.
            Start::Gone | Start::Unknown => None,
        };
        assert_eq!(child.wait().unwrap().code(), Some(259));
        assert!(!process_alive(pid));
        let recorded = ProcessId {
            pid,
            started: started.or(Some(1)),
        };
        assert_eq!(recorded.look(), Worker::Gone);
        drop(child);
    }

    #[test]
    fn the_start_time_is_counted_from_the_last_parenthesis() {
        let fields = (4..=21)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        for name in ["alc", "a b", "x) (y", ") )", "(("] {
            let stat = format!("1234 ({name}) S {fields} 987654 23 24\n");
            assert_eq!(parse_stat(&stat), Some(('S', 987_654)), "{name}");
        }
        let zombie = format!("1 (alc) Z {fields} 5 23");
        assert_eq!(parse_stat(&zombie), Some(('Z', 5)));
        // Cut short: no answer rather than a wrong one.
        assert_eq!(parse_stat("1234 (alc) S 4 5"), None);
        assert_eq!(parse_stat("1234 (alc"), None);
    }
}
