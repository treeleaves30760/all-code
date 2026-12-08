//! The page's folder, watched: how every open page learns that settings, a
//! theme, a mod or a layout changed without asking every four seconds.
//!
//! A page used to fetch `GET /api/web` every four seconds while it was seen,
//! and compare the `revision` in the answer with the one it held. Each of
//! those requests made the hub walk the folder, read every manifest, theme and
//! layout and serialise the whole snapshot, only to answer `304` almost every
//! time. Now the hub keeps the folder's revision itself and moves one number,
//! the folder's generation, when it changes. Every page's list socket wakes on
//! it and sends one small frame, `{"t":"web","rev":"…"}`; the page fetches
//! `/api/web` only when that revision is not the one it holds.
//!
//! The frame carries the revision and nothing else. The revision is a hash of
//! file names, sizes and modification times, the same for both grades and
//! already in both grades' answers, so pushing it shows a viewer nothing it
//! did not have; what the folder holds is still read through `/api/web`,
//! which shapes it by grade as before.
//!
//! What moves the revision:
//!
//! - A change made through the hub (a settings save, a mod enabled, a layout
//!   applied, an install): the route calls `check` before it answers, so the
//!   other pages hear of it within milliseconds.
//! - A change made on disk by anything else (a person or an agent editing a
//!   file, `alc remote web …` from another process): on Windows the folder is
//!   watched with `ReadDirectoryChangesW` and checked a moment after the
//!   operating system reports a change; elsewhere, and on Windows when the
//!   folder cannot be watched (it is missing, or a network share refuses), the
//!   revision is recomputed every `STAT_EVERY`.
//! - A page's slow check over its list socket (`{"t":"list"}`, every thirty
//!   seconds) checks too, when no watch thread could be started.
//!
//! Nothing here runs while no page is connected. The watch starts with the
//! first list socket and stops with the last; with none, `check` does
//! nothing, and the revision is read afresh when the next page connects.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::remote::listing::ListSignal;
use crate::remote::web::WebDir;

/// How often the folder's revision is recomputed where it cannot be watched.
/// Half a second keeps a change made by hand well inside the four seconds
/// the page's poll took, for a walk of the folder's few dozen entries.
const STAT_EVERY: Duration = Duration::from_millis(500);

/// How long after the operating system reports a change the folder is
/// checked. An editor's save is often several changes within a few
/// milliseconds (a temporary file, a rename, a time stamp), and checking once
/// after the burst is both cheaper and more likely to see the finished file.
#[cfg_attr(not(windows), allow(dead_code))]
const SETTLE: Duration = Duration::from_millis(20);

/// How the folder is noticed changing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The operating system's change notification where there is one
    /// (Windows), the periodic check elsewhere or when it cannot be had.
    Native,
    /// The periodic check only. What non-Windows builds do; tests use it to
    /// exercise that path on Windows too.
    #[cfg_attr(not(test), allow(dead_code))]
    Stat,
}

/// The folder's revision, kept while pages are connected, and the number
/// that moves when it changes.
pub(crate) struct WebWatch {
    web: WebDir,
    list: Arc<ListSignal>,
    #[cfg_attr(not(windows), allow(dead_code))]
    mode: Mode,
    state: Mutex<State>,
    /// Held while a revision is computed and stored, so two checks racing
    /// each other cannot store an older revision over a newer one.
    checking: Mutex<()>,
    /// Watch threads running: what tests read to see that nothing runs
    /// without a page.
    running: Arc<AtomicUsize>,
    /// Revisions computed, for tests and the benchmark's reading of how much
    /// work the watch does.
    checks: AtomicU64,
    /// Notifications the operating system delivered, for tests: proof the
    /// native watch, not the periodic check, saw a change.
    #[cfg_attr(not(windows), allow(dead_code))]
    notified: AtomicU64,
    /// Rounds of the periodic check, for tests: the watch fell back to it.
    #[cfg_attr(not(test), allow(dead_code))]
    stat_rounds: AtomicU64,
    /// Requests for notification issued, for tests: the native watch is
    /// armed once this is past zero.
    #[cfg_attr(not(windows), allow(dead_code))]
    armed: AtomicU64,
}

struct State {
    /// Moves whenever `revision` changes. 0 until the revision is first
    /// read (a revision is never empty, so the first read always moves it).
    generation: u64,
    revision: String,
    subscribers: usize,
    /// The running watch thread's stop switch.
    stop: Option<Arc<Stop>>,
}

impl WebWatch {
    pub(crate) fn new(web: WebDir, list: Arc<ListSignal>) -> Arc<Self> {
        Self::with_mode(web, list, Mode::Native)
    }

    pub(crate) fn with_mode(web: WebDir, list: Arc<ListSignal>, mode: Mode) -> Arc<Self> {
        Arc::new(Self {
            web,
            list,
            mode,
            state: Mutex::new(State {
                generation: 0,
                revision: String::new(),
                subscribers: 0,
                stop: None,
            }),
            checking: Mutex::new(()),
            running: Arc::new(AtomicUsize::new(0)),
            checks: AtomicU64::new(0),
            notified: AtomicU64::new(0),
            stat_rounds: AtomicU64::new(0),
            armed: AtomicU64::new(0),
        })
    }

    /// One more page wants to hear of changes. The first starts the watch,
    /// after reading the revision afresh: nothing was watched before it, so
    /// whatever changed meanwhile moves the generation now.
    pub(crate) fn subscribe(self: &Arc<Self>) -> Subscription {
        let first = self
            .state
            .lock()
            .map(|mut state| {
                state.subscribers += 1;
                state.subscribers == 1
            })
            .unwrap_or(false);
        if first {
            self.recompute();
            let stop = Arc::new(Stop::new());
            let started = self.state.lock().is_ok_and(|mut state| {
                // The last page may have gone while the revision was read.
                if state.subscribers == 0 || state.stop.is_some() {
                    return false;
                }
                state.stop = Some(Arc::clone(&stop));
                true
            });
            if started {
                self.spawn(stop);
            }
        }
        Subscription {
            watch: Arc::clone(self),
        }
    }

    fn unsubscribe(&self) {
        let stop = self.state.lock().ok().and_then(|mut state| {
            state.subscribers = state.subscribers.saturating_sub(1);
            if state.subscribers == 0 {
                state.stop.take()
            } else {
                None
            }
        });
        if let Some(stop) = stop {
            stop.signal();
        }
    }

    /// Looks at the folder now, if any page is connected, and says whether
    /// its revision moved. A move wakes every list socket.
    pub(crate) fn check(&self) -> bool {
        let watched = self.state.lock().is_ok_and(|state| state.subscribers > 0);
        watched && self.recompute()
    }

    /// The page's slow check (`{"t":"list"}`, every thirty seconds): looks
    /// at the folder only when no watch thread is running (one could not be
    /// started). A running watch already looks on every notification, or
    /// every `STAT_EVERY`, so walking the folder here too would only add a
    /// walk per page per half minute, in hidden tabs as well.
    pub(crate) fn safety_check(&self) {
        if self.running.load(Ordering::Acquire) == 0 {
            self.check();
        }
    }

    fn recompute(&self) -> bool {
        let Ok(_checking) = self.checking.lock() else {
            return false;
        };
        self.checks.fetch_add(1, Ordering::Relaxed);
        let revision = self.web.revision();
        let moved = self.state.lock().is_ok_and(|mut state| {
            if state.revision == revision {
                return false;
            }
            state.revision = revision;
            state.generation += 1;
            true
        });
        if moved {
            // After the state changed, as `ListSignal::wake_all` asks: a
            // socket woken by it must find the new generation.
            self.list.wake_all();
        }
        moved
    }

    /// The generation and the revision it stands for, read together.
    pub(crate) fn current(&self) -> (u64, String) {
        self.state
            .lock()
            .map(|state| (state.generation, state.revision.clone()))
            .unwrap_or_default()
    }

    pub(crate) fn generation(&self) -> u64 {
        self.state.lock().map_or(0, |state| state.generation)
    }

    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        self.running.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn checks(&self) -> u64 {
        self.checks.load(Ordering::Relaxed)
    }

    /// For tests: the first page's `subscribe` stopped between counting
    /// itself and reading the revision, as a concurrent connection can see
    /// it. `finish_first_read` is the read it then makes.
    #[cfg(test)]
    pub(crate) fn count_without_reading(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.subscribers += 1;
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_first_read(&self) {
        self.recompute();
    }

    #[cfg(test)]
    fn notified(&self) -> u64 {
        self.notified.load(Ordering::Relaxed)
    }

    fn spawn(self: &Arc<Self>, stop: Arc<Stop>) {
        let watch = Arc::clone(self);
        let running = Arc::clone(&self.running);
        running.fetch_add(1, Ordering::AcqRel);
        let spawned = thread::Builder::new()
            .name("alc-web-watch".to_owned())
            .spawn(move || {
                watch.run(&stop);
                watch.running.fetch_sub(1, Ordering::AcqRel);
            });
        if spawned.is_err() {
            // No thread: the pages' own slow check is all that is left.
            running.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// The watch thread: the operating system's notification if it can be
    /// had, the periodic check if not, until `stop`.
    fn run(&self, stop: &Stop) {
        #[cfg(windows)]
        if self.mode == Mode::Native && native::watch(self, stop) {
            return;
        }
        while !stop.wait(STAT_EVERY) {
            self.stat_rounds.fetch_add(1, Ordering::Relaxed);
            self.check();
        }
    }
}

/// A page's interest in the folder. Dropping it is the page going; the last
/// one stops the watch.
pub(crate) struct Subscription {
    watch: Arc<WebWatch>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.watch.unsubscribe();
    }
}

/// A watch thread's stop switch: a flag and a condition variable for the
/// periodic check, and on Windows an event the notification wait includes.
struct Stop {
    stopped: Mutex<bool>,
    moved: Condvar,
    #[cfg(windows)]
    event: native::Event,
}

impl Stop {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            moved: Condvar::new(),
            #[cfg(windows)]
            event: native::Event::new(),
        }
    }

    fn signal(&self) {
        if let Ok(mut stopped) = self.stopped.lock() {
            *stopped = true;
            self.moved.notify_all();
        }
        #[cfg(windows)]
        self.event.set();
    }

    /// Waits up to `timeout` and says whether the thread was told to stop.
    fn wait(&self, timeout: Duration) -> bool {
        let Ok(stopped) = self.stopped.lock() else {
            return true;
        };
        match self
            .moved
            .wait_timeout_while(stopped, timeout, |stopped| !*stopped)
        {
            Ok((stopped, _)) => *stopped,
            Err(_) => true,
        }
    }
}

#[cfg(windows)]
mod native {
    //! `ReadDirectoryChangesW` on the folder, subtree included, overlapped so
    //! the wait can also include the stop event. The notifications themselves
    //! are not read: any change is a reason to recompute the revision, which
    //! decides whether it was one the page cares about. An overflowed buffer
    //! (zero bytes returned) is the same reason.

    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING, ReadDirectoryChangesW,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
    };

    use super::{SETTLE, Stop, WebWatch};

    /// A manual-reset event, closed when dropped.
    pub(super) struct Event(HANDLE);

    // SAFETY: an event handle is a kernel object reference, usable from any
    // thread; the wrapper only sets, resets, waits on and closes it.
    unsafe impl Send for Event {}
    // SAFETY: as above; every operation on it is a thread-safe kernel call.
    unsafe impl Sync for Event {}

    impl Event {
        pub(super) fn new() -> Self {
            // SAFETY: no attributes, no name; a null handle on failure is
            // checked by every use.
            Self(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })
        }

        pub(super) fn set(&self) {
            if !self.0.is_null() {
                // SAFETY: a live event handle this wrapper owns.
                unsafe { SetEvent(self.0) };
            }
        }

        fn reset(&self) {
            if !self.0.is_null() {
                // SAFETY: a live event handle this wrapper owns.
                unsafe { ResetEvent(self.0) };
            }
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: closed once, here, by its only owner.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// The folder's handle, closed when dropped.
    struct Folder(HANDLE);

    impl Drop for Folder {
        fn drop(&mut self) {
            // SAFETY: a valid handle from `CreateFileW`, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Watches until `stop`, and returns true; or returns false at once, or
    /// as soon as the watch fails, so the caller falls back to the periodic
    /// check.
    pub(super) fn watch(watch: &WebWatch, stop: &Stop) -> bool {
        if stop.event.0.is_null() {
            return false;
        }
        let path: Vec<u16> = watch
            .web
            .root()
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: a nul-terminated path; FILE_FLAG_BACKUP_SEMANTICS is what
        // opening a directory requires. Every sharing mode is granted, so
        // nothing anyone does to the folder's files is refused because the
        // hub is watching.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return false;
        }
        let folder = Folder(handle);
        let done = Event::new();
        if done.0.is_null() {
            return false;
        }
        // DWORD-aligned, as the call requires. The contents are never read.
        let mut buffer = vec![0_u32; 4096];
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let mut first = true;
        loop {
            done.reset();
            // SAFETY: OVERLAPPED is plain data; zeroed is its documented
            // initial state, with only the event filled in.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = done.0;
            // SAFETY: the buffer and the OVERLAPPED live until the request
            // has completed or been cancelled and waited for below; the
            // handle was opened for overlapped I/O.
            let issued = unsafe {
                ReadDirectoryChangesW(
                    folder.0,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * 4) as u32,
                    1,
                    filter,
                    ptr::null_mut(),
                    &mut overlapped,
                    None,
                )
            };
            if issued == 0 {
                return false;
            }
            // The system records changes against the handle only from the
            // first request on, so one made between the revision `subscribe`
            // read and this moment would go unreported: look once now.
            if first {
                first = false;
                watch.check();
                watch
                    .armed
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            let handles = [done.0, stop.event.0];
            // SAFETY: two live event handles.
            let woke = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
            let mut moved = 0_u32;
            if woke != WAIT_OBJECT_0 {
                // Stopped, or the wait failed: the request is cancelled and
                // waited for before its buffer and OVERLAPPED go away.
                // SAFETY: the same handle and OVERLAPPED the request used.
                unsafe {
                    CancelIoEx(folder.0, &overlapped);
                    GetOverlappedResult(folder.0, &overlapped, &mut moved, 1);
                }
                return woke == WAIT_OBJECT_0 + 1;
            }
            // SAFETY: the request has completed (its event is set).
            let ok = unsafe { GetOverlappedResult(folder.0, &overlapped, &mut moved, 0) };
            if ok == 0 {
                // The folder was removed or became unreadable.
                return false;
            }
            watch
                .notified
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Changes made from here on are kept by the system against the
            // handle and complete the next request at once.
            if stop.wait(SETTLE) {
                return true;
            }
            watch.check();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    fn folder() -> (tempfile::TempDir, WebDir) {
        let temp = tempfile::tempdir().unwrap();
        let web = WebDir::new(temp.path());
        web.scaffold().unwrap();
        (temp, web)
    }

    fn wait_for(what: &str, test: impl Fn() -> bool) {
        // Generous: process and thread starts are slow on some machines.
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if test() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {what}");
    }

    fn modes() -> Vec<Mode> {
        if cfg!(windows) {
            vec![Mode::Native, Mode::Stat]
        } else {
            vec![Mode::Stat]
        }
    }

    #[test]
    fn nothing_runs_and_nothing_is_read_while_no_page_is_subscribed() {
        for mode in modes() {
            let (_temp, web) = folder();
            let watch = WebWatch::with_mode(web.clone(), Arc::default(), mode);
            assert_eq!(watch.running(), 0, "{mode:?}");
            // A change through the hub with no page connected reads nothing.
            fs::write(web.root().join("settings.json"), "{}").unwrap();
            assert!(!watch.check());
            assert_eq!(watch.checks(), 0, "{mode:?}");

            let first = watch.subscribe();
            let second = watch.subscribe();
            wait_for("the watch to start", || watch.running() == 1);
            drop(first);
            thread::sleep(Duration::from_millis(50));
            assert_eq!(watch.running(), 1, "one page is still there");
            drop(second);
            wait_for("the watch to stop", || watch.running() == 0);
            let checks = watch.checks();
            thread::sleep(STAT_EVERY * 3);
            assert_eq!(
                watch.checks(),
                checks,
                "{mode:?}: work after the last page went"
            );
        }
    }

    #[test]
    fn a_change_on_disk_moves_the_generation_and_wakes_the_list() {
        for mode in modes() {
            let (_temp, web) = folder();
            let list = Arc::new(ListSignal::default());
            let watch = WebWatch::with_mode(web.clone(), Arc::clone(&list), mode);
            let _page = watch.subscribe();
            wait_for("the watch to start", || watch.running() == 1);
            if mode == Mode::Native {
                wait_for("the notification to be armed", || {
                    watch.armed.load(Ordering::Acquire) > 0
                });
            }
            let (generation, revision) = watch.current();
            assert_eq!(revision, web.revision());

            let started = Instant::now();
            fs::create_dir_all(web.root().join("mods/hand")).unwrap();
            fs::write(web.root().join("mods/hand/mod.css"), "body{}").unwrap();
            // Two changes: the folder's creation can be noticed, and the
            // generation moved, before the file lands; the file is noticed
            // in its turn. Done when the watch has the folder as it now is.
            let revision_now = web.revision();
            wait_for("the change to be noticed", || {
                watch.generation() > generation && watch.current().1 == revision_now
            });
            let noticed = started.elapsed();
            assert_eq!(watch.current().1, web.revision());
            // The periodic check is bounded by its period; the notification by
            // much less, but a loaded test machine is given room.
            assert!(noticed < Duration::from_secs(4), "{mode:?}: {noticed:?}");
            match mode {
                Mode::Native => assert!(watch.notified() > 0, "the notification saw it"),
                Mode::Stat => assert_eq!(watch.notified(), 0),
            }

            // A file removed by hand is a change too.
            let generation = watch.generation();
            fs::remove_file(web.root().join("mods/hand/mod.css")).unwrap();
            wait_for("the removal to be noticed", || {
                watch.generation() > generation
            });
        }
    }

    #[test]
    fn a_check_moves_the_generation_only_when_the_revision_does() {
        let (_temp, web) = folder();
        let watch = WebWatch::with_mode(web.clone(), Arc::default(), Mode::Stat);
        // A page counted and the folder read, but no watch thread: one
        // would look at the folder on its own and could notice the change
        // below before this test's `check` does.
        watch.count_without_reading();
        watch.finish_first_read();
        let generation = watch.generation();
        assert!(!watch.check(), "nothing changed");
        assert_eq!(watch.generation(), generation);
        fs::write(web.root().join("settings.json"), r#"{"theme":"paper"}"#).unwrap();
        assert!(watch.check());
        assert_eq!(watch.generation(), generation + 1);
        assert!(!watch.check());
    }

    /// What one round of the periodic check costs: a walk of a folder with
    /// the shipped examples and ten mods. Run by hand for the numbers behind
    /// `STAT_EVERY`: `cargo test --release --bin alc -- --ignored
    /// web_watch::tests::one_walk_of_the_folder --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn one_walk_of_the_folder() {
        let (_temp, web) = folder();
        for id in 0..10 {
            let dir = web.root().join(format!("mods/m{id}"));
            fs::create_dir_all(&dir).unwrap();
            for file in ["mod.json", "mod.js", "mod.css"] {
                fs::write(dir.join(file), "{}").unwrap();
            }
        }
        web.revision();
        let rounds = 2000;
        let started = Instant::now();
        for _ in 0..rounds {
            web.revision();
        }
        let each = started.elapsed() / rounds;
        println!(
            "one walk: {each:?}; at STAT_EVERY {STAT_EVERY:?}, {:?} of wall time per minute",
            each * (60_000 / STAT_EVERY.as_millis() as u32)
        );
    }

    #[test]
    fn the_pages_slow_check_walks_the_folder_only_when_nothing_watches_it() {
        let (_temp, web) = folder();
        let watch = WebWatch::with_mode(web.clone(), Arc::default(), Mode::Stat);
        let page = watch.subscribe();
        wait_for("the watch to start", || watch.running() == 1);
        let checks = watch.checks();
        watch.safety_check();
        // Only the stat loop's own rounds may have run meanwhile.
        let rounds = watch.stat_rounds.load(Ordering::Relaxed);
        assert!(
            watch.checks() <= checks + rounds,
            "a walk for the slow check"
        );
        drop(page);
        wait_for("the watch to stop", || watch.running() == 0);
        // A subscriber whose watch is not running (here: none left) gets
        // nothing from it either: `check` needs a page.
        let checks = watch.checks();
        watch.safety_check();
        assert_eq!(watch.checks(), checks);
    }

    #[test]
    fn a_change_made_while_no_page_watched_is_found_by_the_next_page() {
        let (_temp, web) = folder();
        let watch = WebWatch::with_mode(web.clone(), Arc::default(), Mode::Stat);
        drop(watch.subscribe());
        let (generation, _) = watch.current();
        fs::write(web.root().join("settings.json"), r#"{"theme":"paper"}"#).unwrap();
        let _page = watch.subscribe();
        let (now, revision) = watch.current();
        assert!(now > generation);
        assert_eq!(revision, web.revision());
    }

    #[test]
    fn a_missing_folder_falls_back_to_the_periodic_check() {
        let temp = tempfile::tempdir().unwrap();
        let web = WebDir::new(temp.path());
        let watch = WebWatch::with_mode(web.clone(), Arc::default(), Mode::Native);
        let _page = watch.subscribe();
        wait_for("the periodic check", || {
            watch.stat_rounds.load(Ordering::Relaxed) > 0
        });
        let generation = watch.generation();
        web.scaffold().unwrap();
        fs::write(web.root().join("settings.json"), r#"{"theme":"paper"}"#).unwrap();
        wait_for("the folder to be noticed", || {
            watch.generation() > generation
        });
        assert_eq!(watch.notified(), 0, "found by the periodic check");
    }
}
