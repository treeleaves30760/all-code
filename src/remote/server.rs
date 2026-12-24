//! The session server: static page, JSON routes, and the WebSocket that
//! carries a session's terminal.
//!
//! Thread per connection, blocking sockets, no runtime. The concurrency here
//! is a handful of viewers on one machine, and an async runtime would add
//! seventy crates to buy scheduling this does not need - on Windows a ConPTY
//! needs a thread per pipe regardless, so the hard half would stay
//! thread-shaped anyway.
//!
//! Routing is deliberately dull: a fixed table of static assets, three JSON
//! routes, and one upgrade path. There is no filesystem behind any of it, so
//! path traversal has nothing to reach. Every request - including the ones
//! that need no token - goes through `Guard::check`, so a route added later
//! cannot accidentally be added past the `Host` and `Origin` checks.

use std::collections::BTreeMap;
use std::io::{BufReader, Cursor, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tungstenite::Message;

use crate::remote::assets;
use crate::remote::caps::{CAPS, SafetyRung};
use crate::remote::fanout::Frame;
use crate::remote::files;
use crate::remote::listing::{ListFeed, ListSignal};
use crate::remote::permission::{self, EscalationGate};
use crate::remote::request::{Denied, Grade, HostPattern, Method, Request, read_request};
use crate::remote::session::Session;
use crate::remote::settings::{Bind, RemoteSettings, Secrets};
use crate::remote::web::{self, ModFile, WebDir};
use crate::remote::web_install;
use crate::remote::web_watch::WebWatch;
use crate::remote::wire::{ClientFrame, Hello, NoticeLevel, ServerFrame};

/// How long a peer may take to send a complete request head before the
/// connection is dropped. Bounds a trickle that would otherwise hold a
/// thread open indefinitely.
const HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// The largest request head accepted, matching `request.rs`'s own bound.
const MAX_HEAD: usize = 16 * 1024;

/// How long a kept-alive connection waits for its next request. Longer than
/// the page's four- and five-second polls, so they reuse one connection.
const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(10);

/// How many wake-ups may queue for a WebSocket's owning thread before the
/// threads feeding it wait: the socket reader then stops reading (TCP pushes
/// back on the page) and the output forwarder stops draining the viewer's
/// queue (the fanout marks it lagging), exactly as when one thread did both.
const WAKE_DEPTH: usize = 64;

/// How many queued wake-ups are handled before the socket is flushed.
const WAKE_BATCH: usize = 64;

/// How often a viewer is pinged, and how long it may go without answering.
///
/// A phone that walks into a tunnel does not close its socket - the
/// connection just stops, and without this the server would hold the slot
/// until the operating system's own keepalive gave up, which can be minutes.
const PING_EVERY: Duration = Duration::from_secs(20);
const PONG_DEADLINE: Duration = Duration::from_secs(60);

/// How long one write to a peer may make no progress before the peer is
/// treated as gone.
///
/// A page that stops reading - a tab frozen by the operating system, a phone
/// whose radio dropped without a reset - fills the socket's send buffer, and
/// a blocking write then waits for ever: the connection's thread, its slot
/// under `max_connections`, and a size a page was holding for a plain session
/// all stayed with it. Writes are made in pieces of at most `WRITE_CHUNK`, so
/// this bounds a stall rather than a slow transfer: a link that moves a piece
/// at all within the time keeps going.
const WRITE_STALL: Duration = Duration::from_secs(30);

/// The most handed to the socket in one write. See `WRITE_STALL`.
const WRITE_CHUNK: usize = 64 * 1024;

/// Every session this server can show. One entry today, a map because the
/// hub that outlives a terminal is the next milestone and this is the shape
/// it needs.
#[derive(Default)]
pub(crate) struct Registry {
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    /// Moved by every change a page's session list shows (`listing`).
    list: Arc<ListSignal>,
}

impl Registry {
    pub(crate) fn insert(&self, session: Arc<Session>) {
        session.list_on(Arc::clone(&self.list));
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.insert(session.id().to_owned(), session);
        }
        self.list.bump();
    }

    pub(crate) fn list_signal(&self) -> &ListSignal {
        &self.list
    }

    /// The list's signal, for what wakes list sockets from elsewhere (the
    /// page's folder, `web_watch`).
    pub(crate) fn list_signal_shared(&self) -> Arc<ListSignal> {
        Arc::clone(&self.list)
    }

    pub(crate) fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(id).cloned())
    }

    pub(crate) fn remove(&self, id: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(id);
        }
        self.list.bump();
    }

    pub(crate) fn cards(&self) -> Vec<crate::remote::wire::SessionCard> {
        self.sessions
            .lock()
            .map(|sessions| sessions.values().map(|session| session.card()).collect())
            .unwrap_or_default()
    }

    /// How many sessions there are, without building a card for each: a
    /// card reads the screen to work out the permission mode, which is
    /// waste when all that is wanted is a number.
    pub(crate) fn count(&self) -> usize {
        self.sessions.lock().map_or(0, |sessions| sessions.len())
    }

    /// Every session, for callers that act on the sessions themselves.
    pub(crate) fn sessions(&self) -> Vec<Arc<Session>> {
        self.sessions
            .lock()
            .map(|sessions| sessions.values().cloned().collect())
            .unwrap_or_default()
    }

    /// The ids of the sessions whose agent has exited - all the reaper
    /// needs, read once a second without building every card.
    pub(crate) fn exited_ids(&self) -> Vec<String> {
        self.sessions
            .lock()
            .map(|sessions| {
                sessions
                    .values()
                    .filter(|session| session.has_exited())
                    .map(|session| session.id().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The usage report the page polls, rebuilt at most this often.
///
/// The page polls sessions every five seconds and would happily poll this on
/// the same clock; a vendor call per poll would be rude to the vendor and slow
/// for the viewer. One minute is what the Codex CLI itself uses for the same
/// numbers. Nothing older is ever served: past it the caller waits for a
/// rebuild, and is given that rebuild's error if it fails.
const USAGE_TTL: Duration = Duration::from_secs(60);

/// How old a kept usage report may be before a caller that is given it also
/// starts one rebuild behind it, so that a page polling more often than once a
/// minute - several pages, or one reopening the tab - finds a newer report
/// before the old one expires. It never makes anything older than
/// `USAGE_TTL` servable.
const USAGE_REFRESH_AHEAD: Duration = Duration::from_secs(45);

/// A usage report shared by every connection thread.
///
/// Kept for `USAGE_TTL`, as it always was; never served older. Several
/// callers that find it expired wait for one build rather than each starting
/// their own, and all of them get its error if it fails. It never runs
/// inside `Registry::cards()`, which holds a different lock that the whole
/// page depends on.
struct UsageCache {
    config_dir: std::path::PathBuf,
    cache: StaleWhileRefresh<crate::usage::UsageReport>,
}

impl UsageCache {
    fn new(config_dir: &std::path::Path) -> Self {
        Self {
            config_dir: config_dir.to_path_buf(),
            cache: StaleWhileRefresh::new(USAGE_REFRESH_AHEAD, USAGE_TTL),
        }
    }

    /// The report and how old it is: never older than `USAGE_TTL`.
    fn report(&self) -> Result<(crate::usage::UsageReport, Duration)> {
        self.cache.get_aged(Self::builder(self.config_dir.clone()))
    }

    /// Whatever report is kept, however old, at once (`StaleWhileRefresh::peek`).
    fn peek(&self) -> Result<Peeked<crate::usage::UsageReport>> {
        self.cache.peek(Self::builder(self.config_dir.clone()))
    }

    fn builder(
        config_dir: std::path::PathBuf,
    ) -> impl FnOnce() -> Result<crate::usage::UsageReport> + Send + 'static {
        move || {
            let store = crate::config::Store::load(Some(config_dir))?;
            // The hub's own environment belongs to whichever shell started
            // it, so discovery here reads configuration and the home
            // directory only. A profile that pins its account directory is
            // the way to be certain, and the page says so. The Keychain is
            // off limits from a daemon: a background read would raise a
            // dialog on a desktop nobody is at.
            Ok(crate::usage::build_report(
                &store,
                None,
                crate::usage::ResolvedBy::Hub,
                &crate::usage::accounts::Env::hub_safe(),
                crate::usage::accounts::ClaudeStores::FileOnly,
            ))
        }
    }
}

/// What `StaleWhileRefresh::peek` gives a caller that will not wait.
struct Peeked<T> {
    /// The kept value however old it is, and its age; `None` before the
    /// first build has finished.
    kept: Option<(T, Duration)>,
    /// Whether a build is running behind this answer - one this call
    /// started, or one already under way - so a newer value is coming.
    refreshing: bool,
}

/// A value that is slow to build, kept for a while, with one build at a time.
///
/// Younger than `refresh_after`, the kept value is simply returned. Younger
/// than `expires_after`, it is still returned at once, and the first caller
/// to find it that old starts one background rebuild. At `expires_after` or
/// older it is never returned: the caller waits for a build - one already
/// running, or its own - and is given that build's value, or its error.
/// Callers that arrive while a build is running wait for it rather than
/// starting another, and share its outcome. A failed build leaves no value
/// behind it that could outlive `expires_after`.
struct StaleWhileRefresh<T> {
    shared: Arc<Refresh<T>>,
    refresh_after: Duration,
    expires_after: Duration,
}

/// The clock a cache reads; a test's can be moved by hand.
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

struct Refresh<T> {
    state: Mutex<RefreshState<T>>,
    built: std::sync::Condvar,
    clock: Clock,
}

struct RefreshState<T> {
    kept: Option<(Instant, T)>,
    building: bool,
    /// Builds started so far; the running one, when `building`, is this one.
    builds: u64,
    /// The last build that failed, and how: given to the callers that waited
    /// for it.
    failed: Option<(u64, Arc<String>)>,
}

/// Ends a build: clears `building` and wakes every waiter, also when the
/// build panicked, so nobody waits for a build that will never finish.
struct BuildGuard<T> {
    shared: Arc<Refresh<T>>,
    number: u64,
    finished: bool,
}

impl<T> BuildGuard<T> {
    fn finish(mut self, outcome: std::result::Result<T, String>) {
        self.finished = true;
        let now = (self.shared.clock)();
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.building = false;
        match outcome {
            Ok(value) => {
                state.kept = Some((now, value));
                state.failed = None;
            }
            Err(error) => state.failed = Some((self.number, Arc::new(error))),
        }
        drop(state);
        self.shared.built.notify_all();
    }
}

impl<T> Drop for BuildGuard<T> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.building = false;
        drop(state);
        self.shared.built.notify_all();
    }
}

impl<T: Clone + Send + 'static> StaleWhileRefresh<T> {
    fn new(refresh_after: Duration, expires_after: Duration) -> Self {
        Self::with_clock(refresh_after, expires_after, Arc::new(Instant::now))
    }

    fn with_clock(refresh_after: Duration, expires_after: Duration, clock: Clock) -> Self {
        Self {
            shared: Arc::new(Refresh {
                state: Mutex::new(RefreshState {
                    kept: None,
                    building: false,
                    builds: 0,
                    failed: None,
                }),
                built: std::sync::Condvar::new(),
                clock,
            }),
            refresh_after,
            expires_after,
        }
    }

    #[cfg(test)]
    fn get(&self, build: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
        self.get_aged(build).map(|(value, _)| value)
    }

    /// The value at once, however old, for a caller that says it will mark
    /// it as old itself - the page coming back to a tab that was hidden.
    ///
    /// Never waits for a build. When the kept value is past `refresh_after`
    /// (or there is none) and nobody is building, it starts one build behind
    /// the answer, exactly as `get` does in its refresh-ahead window; a
    /// caller that then asks `get` waits for that build rather than starting
    /// another. Nothing is built unless somebody asks: this is no timer.
    fn peek(&self, build: impl FnOnce() -> Result<T> + Send + 'static) -> Result<Peeked<T>> {
        let poisoned = || anyhow::anyhow!("the usage cache lock was poisoned");
        let mut state = self.shared.state.lock().map_err(|_| poisoned())?;
        let now = (self.shared.clock)();
        let kept = state
            .kept
            .as_ref()
            .map(|(built, value)| (value.clone(), now.saturating_duration_since(*built)));
        let young = kept
            .as_ref()
            .is_some_and(|(_, age)| *age < self.refresh_after);
        if !young && !state.building {
            state.building = true;
            state.builds += 1;
            let number = state.builds;
            drop(state);
            self.rebuild_behind(number, build);
            return Ok(Peeked {
                kept,
                refreshing: true,
            });
        }
        Ok(Peeked {
            kept,
            refreshing: state.building,
        })
    }

    /// The value and its age (zero when this caller built it).
    fn get_aged(
        &self,
        build: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<(T, Duration)> {
        let poisoned = || anyhow::anyhow!("the usage cache lock was poisoned");
        let mut state = self.shared.state.lock().map_err(|_| poisoned())?;
        // The build this caller waited for, if it waited.
        let mut waited_for = None;
        loop {
            if let Some((built, value)) = state.kept.as_ref() {
                let age = (self.shared.clock)().saturating_duration_since(*built);
                if age < self.refresh_after {
                    return Ok((value.clone(), age));
                }
                if age < self.expires_after {
                    let value = value.clone();
                    if !state.building {
                        state.building = true;
                        state.builds += 1;
                        let number = state.builds;
                        drop(state);
                        self.rebuild_behind(number, build);
                    }
                    return Ok((value, age));
                }
            }
            if let Some(number) = waited_for
                && let Some((failed, error)) = state.failed.as_ref()
                && *failed == number
            {
                return Err(anyhow::anyhow!("{error}"));
            }
            if !state.building {
                break;
            }
            waited_for = Some(state.builds);
            state = self.shared.built.wait(state).map_err(|_| poisoned())?;
        }

        // Nothing young enough and nobody building: this caller builds, and
        // anyone arriving meanwhile waits for it above.
        state.building = true;
        state.builds += 1;
        let number = state.builds;
        drop(state);
        let guard = BuildGuard {
            shared: Arc::clone(&self.shared),
            number,
            finished: false,
        };
        let built = build();
        guard.finish(match &built {
            Ok(value) => Ok(value.clone()),
            Err(error) => Err(format!("{error:#}")),
        });
        built.map(|value| (value, Duration::ZERO))
    }

    fn rebuild_behind(&self, number: u64, build: impl FnOnce() -> Result<T> + Send + 'static) {
        let guard = BuildGuard {
            shared: Arc::clone(&self.shared),
            number,
            finished: false,
        };
        // A thread that cannot be started drops `guard`, which clears
        // `building`; the next caller tries again.
        let _ = thread::Builder::new()
            .name("alc-usage-refresh".to_owned())
            .spawn(move || {
                let built = build().map_err(|error| format!("{error:#}"));
                guard.finish(built);
            });
    }
}

/// The page's usage history, one entry per range and zone it has asked for.
///
/// Reading native Claude and Codex histories is the slow part of `alc usage`,
/// and the page asks again every time the usage tab is opened, so answers
/// are kept on the same terms as the account report (`StaleWhileRefresh`):
/// for a minute and never longer, rebuilt behind the callers in the last
/// quarter of it. Each range and zone has its own entry and its own build, so
/// a 90-day history being read does not hold up a 7-day one - they once
/// shared a lock held for the whole build.
struct HistoryCache {
    config_dir: std::path::PathBuf,
    entries: Mutex<HistoryEntries>,
    clock: Clock,
}

type HistoryEntries =
    BTreeMap<(u32, String), Arc<StaleWhileRefresh<crate::usage::history::History>>>;

impl HistoryCache {
    fn new(config_dir: &std::path::Path) -> Self {
        Self::with_clock(config_dir, Arc::new(Instant::now))
    }

    fn with_clock(config_dir: &std::path::Path, clock: Clock) -> Self {
        Self {
            config_dir: config_dir.to_path_buf(),
            entries: Mutex::new(BTreeMap::new()),
            clock,
        }
    }

    /// The history and how old it is: never older than `USAGE_TTL`.
    fn history(&self, days: u32, zone: &str) -> Result<(crate::usage::history::History, Duration)> {
        let entry = self.entry(days, zone)?;
        let (days, zone) = Self::key(days, zone);
        entry.get_aged(self.builder(days, zone))
    }

    /// Whatever history is kept, however old, at once (`StaleWhileRefresh::peek`).
    fn peek(&self, days: u32, zone: &str) -> Result<Peeked<crate::usage::history::History>> {
        let entry = self.entry(days, zone)?;
        let (days, zone) = Self::key(days, zone);
        entry.peek(self.builder(days, zone))
    }

    fn builder(
        &self,
        days: u32,
        zone: String,
    ) -> impl FnOnce() -> Result<crate::usage::history::History> + Send + 'static {
        let config_dir = self.config_dir.clone();
        move || {
            let store = crate::config::Store::load(Some(config_dir))?;
            crate::usage::history::build(&store, days, &zone)
        }
    }

    #[cfg(test)]
    fn history_with(
        &self,
        days: u32,
        zone: &str,
        build: impl FnOnce(u32, String) -> Result<crate::usage::history::History> + Send + 'static,
    ) -> Result<crate::usage::history::History> {
        let entry = self.entry(days, zone)?;
        let (days, zone) = Self::key(days, zone);
        entry.get(move || build(days, zone))
    }

    fn key(days: u32, zone: &str) -> (u32, String) {
        (
            days.clamp(1, crate::usage::history::MAX_DAYS),
            crate::usage::history::timezone(Some(zone)),
        )
    }

    /// The entry for one range and zone, made on first use.
    fn entry(
        &self,
        days: u32,
        zone: &str,
    ) -> Result<Arc<StaleWhileRefresh<crate::usage::history::History>>> {
        let key = Self::key(days, zone);
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| anyhow::anyhow!("the history cache lock was poisoned"))?;
        // Bounded: a page cycling ranges and zones cannot grow this
        // for ever. A build already running keeps its own entry alive
        // and finishes into it.
        if !entries.contains_key(&key) && entries.len() >= 8 {
            entries.clear();
        }
        // Built outside the map's lock (the caller has only the entry):
        // only this entry's callers wait.
        Ok(Arc::clone(entries.entry(key).or_insert_with(|| {
            Arc::new(StaleWhileRefresh::with_clock(
                USAGE_REFRESH_AHEAD,
                USAGE_TTL,
                Arc::clone(&self.clock),
            ))
        })))
    }
}

/// Everything a connection thread needs that outlives the connection.
/// Named for what it does rather than `Context`, which `anyhow` already
/// owns in this file.
struct Serving {
    guard: crate::remote::request::Guard,
    registry: Arc<Registry>,
    gate: EscalationGate,
    /// The loosest rung a browser may reach without a confirmation typed at
    /// a terminal on this machine.
    ceiling: SafetyRung,
    usage: UsageCache,
    history: HistoryCache,
    /// The page's settings, themes and mods.
    web: WebDir,
    /// The folder's revision, kept while a page is connected, and pushed to
    /// every list socket when it moves.
    web_watch: Arc<WebWatch>,
    /// The index's policy and the folder revision it was built at. `/` needs
    /// no token, so hashing every mod on each request would let anyone who
    /// can reach the port make the hub read them over and over.
    policy: Mutex<Option<(String, String)>>,
    /// How many connections are open, and how many list sockets.
    budget: Budget,
}

/// The connection limit (`max_connections`), with list sockets kept apart.
///
/// Every page holds a list socket (`/ws?list=1`) for its whole life on top of
/// its session socket and its requests. Counted with the rest, it would take
/// a slot the page's own requests need, and halve how many pages fit. So a
/// list socket arrives as an ordinary connection - nothing is known about a
/// connection before its head is read - and, once it is known to be one,
/// moves into a budget of its own of the same size. A list socket refused for
/// that budget leaves the page on its five-second poll.
struct Budget {
    /// Open connections other than list sockets, those still being read
    /// included.
    connections: AtomicUsize,
    /// Open list sockets.
    lists: AtomicUsize,
    /// Connections that gave their place back early and are still writing
    /// their last piece or closing (`Place::give_back`).
    closing: AtomicUsize,
    max: usize,
    /// For tests: how long a connection's thread waits before it gives its
    /// place back (`Place::give_back`). Stands in for a thread that is slow
    /// to get there (a loaded machine), so a test can find out whether a
    /// client can see its connection end while the place is still held.
    #[cfg(test)]
    linger: Mutex<Duration>,
    /// For tests: how long the last piece of a closing answer takes to
    /// write (`send`). Stands in for a client that stops reading just
    /// before the end, so a test can count the threads left writing.
    #[cfg(test)]
    last_write: Mutex<Duration>,
    /// For tests: connection threads alive now, the most at once, and how
    /// many have started.
    #[cfg(test)]
    threads: (AtomicUsize, AtomicUsize, AtomicUsize),
}

impl Budget {
    fn new(max: usize) -> Self {
        Self {
            connections: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            closing: AtomicUsize::new(0),
            max,
            #[cfg(test)]
            linger: Mutex::new(Duration::ZERO),
            #[cfg(test)]
            last_write: Mutex::new(Duration::ZERO),
            #[cfg(test)]
            threads: (
                AtomicUsize::new(0),
                AtomicUsize::new(0),
                AtomicUsize::new(0),
            ),
        }
    }

    #[cfg(test)]
    fn thread_started(&self) {
        let now = self.threads.0.fetch_add(1, Ordering::AcqRel) + 1;
        self.threads.1.fetch_max(now, Ordering::AcqRel);
        self.threads.2.fetch_add(1, Ordering::AcqRel);
    }

    #[cfg(test)]
    fn thread_ended(&self) {
        self.threads.0.fetch_sub(1, Ordering::AcqRel);
    }

    #[cfg(test)]
    fn linger(&self) {
        let pause = self.linger.lock().map_or(Duration::ZERO, |pause| *pause);
        if !pause.is_zero() {
            thread::sleep(pause);
        }
    }

    #[cfg(test)]
    fn last_write(&self) {
        let pause = self
            .last_write
            .lock()
            .map_or(Duration::ZERO, |pause| *pause);
        if !pause.is_zero() {
            thread::sleep(pause);
        }
    }

    /// Takes an ordinary slot, unless they are all in use.
    fn admit(&self) -> bool {
        take_slot(&self.connections, self.max)
    }

    fn release(&self) {
        self.connections.fetch_sub(1, Ordering::AcqRel);
    }

    /// Whether a kept-alive connection may stay open: only while half the
    /// ordinary slots are free.
    fn room(&self) -> bool {
        self.connections.load(Ordering::Acquire) <= self.max / 2
    }

    /// How many connections may be closing at once after giving their place
    /// back: as many as the ordinary slots, and never fewer than two, so a
    /// client asking again the moment its last answer ended never finds the
    /// one before still counted.
    fn closing_max(&self) -> usize {
        self.max.max(2)
    }
}

/// What one admitted connection holds in the `Budget`: an ordinary slot, or,
/// once it is known to be a list socket, a place in the list budget instead.
///
/// Given back before the client can see its connection end: just before the
/// last piece of an answer that closes the connection (`send`), before a
/// WebSocket's closing frame or shutdown (`drive`), and otherwise when it is
/// dropped, which the connection's thread does before it closes the socket.
/// A client that has its whole answer, or its close, and connects again at
/// once is then not refused for the place it left.
///
/// Giving it back early leaves the thread alive without a place while it
/// writes that last piece (at most `WRITE_CHUNK`, each write bounded by
/// `WRITE_STALL`) and closes, so those threads count against a bound of
/// their own: at most `Budget::closing_max` connections are ever past their
/// place, and one that finds that bound full keeps its place until its
/// thread ends. So connection threads never number more than
/// `max_connections` ordinary, as many list sockets, and `closing_max` past
/// their place, however a client reads or stops reading.
struct Place<'a> {
    budget: &'a Budget,
    held: std::cell::Cell<Held>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    Slot,
    List,
    /// Given back early; counted in `Budget::closing` until the thread ends.
    Closing,
    Nothing,
}

impl<'a> Place<'a> {
    /// Takes over the ordinary slot `Budget::admit` took for this connection.
    fn admitted(budget: &'a Budget) -> Self {
        Self {
            budget,
            held: std::cell::Cell::new(Held::Slot),
        }
    }

    /// Moves a connection that turned out to be a list socket out of the
    /// ordinary slots and into the list budget. False when every list place
    /// is taken; the connection then keeps its ordinary slot until it ends.
    fn to_list(&self) -> bool {
        if self.held.get() != Held::Slot || !take_slot(&self.budget.lists, self.budget.max) {
            return false;
        }
        self.budget.release();
        self.held.set(Held::List);
        true
    }

    /// Gives the place back ahead of the end the client will see, if fewer
    /// than `Budget::closing_max` connections are already past theirs;
    /// otherwise keeps it until the thread ends. Called again, it does
    /// nothing more.
    fn give_back(&self) {
        let held = self.held.get();
        if !matches!(held, Held::Slot | Held::List) {
            return;
        }
        #[cfg(test)]
        self.budget.linger();
        if !take_slot(&self.budget.closing, self.budget.closing_max()) {
            return;
        }
        self.free(held);
        self.held.set(Held::Closing);
    }

    fn free(&self, held: Held) {
        match held {
            Held::Slot => self.budget.release(),
            Held::List => {
                self.budget.lists.fetch_sub(1, Ordering::AcqRel);
            }
            Held::Closing => {
                self.budget.closing.fetch_sub(1, Ordering::AcqRel);
            }
            Held::Nothing => {}
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let held = self.held.replace(Held::Nothing);
        #[cfg(test)]
        if matches!(held, Held::Slot | Held::List) {
            self.budget.linger();
        }
        self.free(held);
    }
}

/// Counts one more slot in `open` if fewer than `max` are taken, and says
/// whether it did. A plain compare-and-swap loop: `fetch_update` is deprecated
/// on newer Rust and its replacement, `try_update`, is newer than the MSRV.
fn take_slot(open: &AtomicUsize, max: usize) -> bool {
    let mut current = open.load(Ordering::Acquire);
    while current < max {
        match open.compare_exchange_weak(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
    false
}

impl Serving {
    fn policy(&self) -> String {
        let revision = self.web.revision();
        if let Ok(cached) = self.policy.lock()
            && let Some((at, policy)) = cached.as_ref()
            && *at == revision
        {
            return policy.clone();
        }
        let policy = web::content_security_policy(&self.web.script_hashes());
        if let Ok(mut cached) = self.policy.lock() {
            *cached = Some((revision, policy.clone()));
        }
        policy
    }
}

pub(crate) struct Server {
    listener: TcpListener,
    context: Arc<Serving>,
    address: SocketAddr,
}

impl Server {
    /// Binds the session server.
    ///
    /// Loopback unless either --bind-lan or bind = "lan" requests the network.
    pub(crate) fn bind(
        config_dir: &std::path::Path,
        settings: &RemoteSettings,
        secrets: &Secrets,
        lan_requested: bool,
    ) -> Result<Self> {
        let lan = lan_requested || settings.bind == Bind::Lan;
        let host = if lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };

        let listener = TcpListener::bind(SocketAddr::new(host, settings.port))
            .or_else(|_| TcpListener::bind(SocketAddr::new(host, 0)))
            .context("failed to bind the remote-control server")?;
        let address = listener
            .local_addr()
            .context("failed to read the remote-control server's address")?;

        let guard = crate::remote::request::Guard::new(
            allowed_hosts(address, settings, lan),
            secrets.clone(),
        );
        let ceiling = settings.ceiling();

        // The folder and its reference are made here, so the first person to
        // open the page - or the agent they ask - finds AGENTS.md waiting. A
        // read-only config directory only costs the scaffold, not the hub.
        let web = WebDir::new(config_dir);
        let _ = web.scaffold();
        let registry = Arc::new(Registry::default());
        let web_watch = WebWatch::new(web.clone(), registry.list_signal_shared());

        Ok(Self {
            listener,
            context: Arc::new(Serving {
                guard,
                registry,
                gate: EscalationGate::new(config_dir)?,
                ceiling,
                usage: UsageCache::new(config_dir),
                history: HistoryCache::new(config_dir),
                web,
                web_watch,
                policy: Mutex::new(None),
                budget: Budget::new(settings.max_connections),
            }),
            address,
        })
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) fn registry(&self) -> Arc<Registry> {
        Arc::clone(&self.context.registry)
    }

    /// For tests: see `Budget::linger`.
    #[cfg(test)]
    fn linger_before_release(&self, pause: Duration) {
        if let Ok(mut linger) = self.context.budget.linger.lock() {
            *linger = pause;
        }
    }

    #[cfg(test)]
    fn web_watch(&self) -> Arc<WebWatch> {
        Arc::clone(&self.context.web_watch)
    }

    #[cfg(test)]
    fn serving(&self) -> Arc<Serving> {
        Arc::clone(&self.context)
    }

    /// For tests: see `Budget::last_write`.
    #[cfg(test)]
    fn last_write_takes(&self, pause: Duration) {
        if let Ok(mut last_write) = self.context.budget.last_write.lock() {
            *last_write = pause;
        }
    }

    /// The hub controls both authentication and the names the server answers to.
    pub(crate) fn control(&self, config_dir: &std::path::Path) -> ServerControl {
        ServerControl {
            context: Arc::clone(&self.context),
            address: self.address,
            config_dir: config_dir.to_owned(),
        }
    }

    /// Accepts connections until the process ends. Runs on its own thread;
    /// a session's lifetime, not this loop, is what ends the program.
    pub(crate) fn serve(self) {
        thread::Builder::new()
            .name("alc-remote-accept".to_owned())
            .spawn(move || {
                for stream in self.listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    if !self.context.budget.admit() {
                        // Refusing is better than queueing: a client that
                        // waits behind a full server looks like a hang.
                        let _ = respond(
                            &stream,
                            503,
                            "text/plain; charset=utf-8",
                            None,
                            b"too many connections",
                        );
                        continue;
                    }

                    let context = Arc::clone(&self.context);
                    let spawned = thread::Builder::new()
                        .name("alc-remote-conn".to_owned())
                        .spawn(move || {
                            // Keep-alive only while the server has room to
                            // spare: an idle kept connection holds a slot, and
                            // a page's WebSocket must never be refused for one.
                            #[cfg(test)]
                            context.budget.thread_started();
                            let room = || context.budget.room();
                            let place = Place::admitted(&context.budget);
                            handle(&stream, &context, &place, &room);
                            // The place first, the socket after: a client
                            // sees its connection end only once its place is
                            // free (see `Place`). Usually given back already.
                            drop(place);
                            drop(stream);
                            #[cfg(test)]
                            context.budget.thread_ended();
                        });
                    if spawned.is_err() {
                        self.context.budget.release();
                    }
                }
            })
            .ok();
    }
}

/// Re-reads which names a running server answers to.
///
/// Reloading the configured names leaves temporary tunnel holds alone.
/// The listener's original bind decides whether to include LAN addresses.
pub(crate) struct ServerControl {
    context: Arc<Serving>,
    address: SocketAddr,
    config_dir: std::path::PathBuf,
}

impl ServerControl {
    pub(crate) fn guard(&self) -> &crate::remote::request::Guard {
        &self.context.guard
    }

    pub(crate) fn apply_hosts(&self) -> Result<()> {
        let settings = RemoteSettings::load(&self.config_dir)?;
        let lan = self.address.ip().is_unspecified();
        self.context
            .guard
            .replace_hosts(allowed_hosts(self.address, &settings, lan));
        Ok(())
    }
}

/// The configured names, independent of temporary tunnel holds.
///
/// The loopback entries carry the port, which is what makes the check a
/// DNS-rebinding defence rather than a formality: an attacker's page at
/// evil.com can be pointed at 127.0.0.1, and the port is the part it cannot
/// borrow. An exact tunnel hostname terminating on 443 normally has no port.
fn allowed_hosts(address: SocketAddr, settings: &RemoteSettings, lan: bool) -> Vec<HostPattern> {
    let port = address.port();
    let mut hosts = vec![
        HostPattern::Exact(format!("127.0.0.1:{port}")),
        HostPattern::Exact(format!("localhost:{port}")),
        HostPattern::Exact(format!("[::1]:{port}")),
    ];
    if lan {
        for address in lan_addresses() {
            hosts.push(HostPattern::Exact(format!("{address}:{port}")));
        }
    }
    hosts.extend(
        settings
            .allowed_hosts
            .iter()
            .map(|entry| HostPattern::parse(entry)),
    );
    hosts
}

/// The link a viewer opens.
///
/// The initial HTTP request omits the fragment. Subsequent API requests
/// and the WebSocket still carry the credential.
pub(crate) fn page_url(port: u16, token: &str, lan: bool) -> String {
    let host = if lan {
        local_lan_address().unwrap_or_else(|| "127.0.0.1".to_owned())
    } else {
        "127.0.0.1".to_owned()
    };
    format!("http://{host}:{port}/#k={token}")
}

/// This machine's first non-loopback IPv4 address, for printing a link a
/// phone on the same network can open. Discovered by asking the routing
/// table where a packet to a public address would leave from - a UDP
/// "connect" sends nothing, it only resolves the source address.
fn local_lan_address() -> Option<String> {
    lan_addresses().into_iter().next()
}

/// This machine's non-loopback addresses, for answering to the name a phone
/// on the same network will use.
///
/// Discovered by asking the routing table where a packet to a public address
/// would leave from - a UDP `connect` sends nothing, it only resolves the
/// source address - so no interface enumeration is needed and it works the
/// same on every platform.
fn lan_addresses() -> Vec<String> {
    let mut found = Vec::new();
    for probe in ["192.0.2.1:9", "[2001:db8::1]:9"] {
        let Ok(socket) = std::net::UdpSocket::bind(if probe.starts_with('[') {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        }) else {
            continue;
        };
        if socket.connect(probe).is_err() {
            continue;
        }
        let Ok(local) = socket.local_addr() else {
            continue;
        };
        let address = local.ip();
        if address.is_loopback() || address.is_unspecified() {
            continue;
        }
        // An IPv6 literal is bracketed inside a Host header.
        let rendered = if address.is_ipv6() {
            format!("[{address}]")
        } else {
            address.to_string()
        };
        if !found.contains(&rendered) {
            found.push(rendered);
        }
    }
    found
}

/// Serves one connection: one request, or several in turn when the client
/// asked to keep the connection open and `room` says there is room for it.
///
/// Only a request that was answered in full, asked for keep-alive, and left
/// nothing behind it in the read buffer is followed by another. Anything
/// else - an error, a refusal, a pipelined request - closes, because past
/// that point where the next request starts is no longer known for certain.
fn handle(stream: &TcpStream, context: &Serving, place: &Place<'_>, room: &dyn Fn() -> bool) {
    let _ = stream.set_nodelay(true);
    // Every answer and every WebSocket frame on this connection, the
    // handshake included. See `WRITE_STALL`.
    let _ = stream.set_write_timeout(Some(WRITE_STALL));
    let mut first = true;
    loop {
        if !first && !await_next_request(stream) {
            return;
        }
        first = false;
        if !handle_one(stream, context, place, room) {
            return;
        }
    }
}

/// Waits, at most `KEEP_ALIVE_IDLE`, for the next request on a kept
/// connection. False when the peer closed it or stayed quiet.
fn await_next_request(stream: &TcpStream) -> bool {
    if stream.set_read_timeout(Some(KEEP_ALIVE_IDLE)).is_err() {
        return false;
    }
    matches!(stream.peek(&mut [0_u8; 1]), Ok(read) if read > 0)
}

/// Whether the request asked for the connection to stay open. Opt-in rather
/// than HTTP/1.1's default: every browser sends `Connection: keep-alive`, and
/// a hand-made client that reads to the end of the stream keeps working.
fn wants_keep_alive(request: &Request) -> bool {
    request.header("connection").is_some_and(|value| {
        let tokens = || value.split(',').map(str::trim);
        tokens().any(|token| token.eq_ignore_ascii_case("keep-alive"))
            && !tokens().any(|token| token.eq_ignore_ascii_case("close"))
    })
}

/// Serves one request. True when the connection may carry another.
fn handle_one(
    stream: &TcpStream,
    context: &Serving,
    place: &Place<'_>,
    room: &dyn Fn() -> bool,
) -> bool {
    let _ = stream.set_read_timeout(Some(HEAD_TIMEOUT));
    // For the refusals made here, each of which closes the connection.
    let closing = Exchange {
        stream,
        keep_alive: false,
        place,
    };

    // The head is PEEKED rather than read, so a WebSocket upgrade can be
    // handed to tungstenite with the handshake still sitting in the socket
    // where it expects to find it.
    let Some(head) = peek_head(stream) else {
        let _ = respond(
            &closing,
            400,
            "text/plain; charset=utf-8",
            None,
            b"bad request",
        );
        return false;
    };
    // A cheap look, only to choose a branch. Both branches then parse the
    // request properly and run the same guard, so this decides nothing on
    // its own - which is why it is allowed to be approximate.
    if looks_like_upgrade(&head) {
        // An upgrade carries no body, so the peeked head IS the whole
        // request and can be parsed and guarded as it stands.
        let Ok(peeked) = read_request(&mut BufReader::new(Cursor::new(&head))) else {
            let _ = respond(
                &closing,
                400,
                "text/plain; charset=utf-8",
                None,
                b"bad request",
            );
            return false;
        };
        if let Err(denied) = context.guard.check(&peeked, true) {
            refuse(&closing, denied);
            return false;
        }
        // The socket ends with the WebSocket either way.
        if let Ok(owned) = stream.try_clone() {
            serve_websocket(owned, &peeked, context, place);
        }
        return false;
    }

    // Everything else is read properly off the socket, body included. The
    // peek above only decided which of these two paths to take: a POST's
    // body is not in the head, and parsing the head alone would answer a
    // perfectly good request with "bad request".
    let mut reader = BufReader::new(stream);
    let request = match read_request(&mut reader) {
        Ok(request) => request,
        Err(_) => {
            let _ = respond(
                &closing,
                400,
                "text/plain; charset=utf-8",
                None,
                b"bad request",
            );
            return false;
        }
    };

    let grade = match context.guard.check(&request, is_public(&request.path)) {
        Ok(grade) => grade,
        Err(denied) => {
            refuse(&closing, denied);
            return false;
        }
    };

    // Bytes already buffered past this request are a pipelined one, which
    // this server does not serve: say `close` and mean it.
    let keep_alive = wants_keep_alive(&request) && reader.buffer().is_empty() && room();
    let exchange = Exchange {
        stream,
        keep_alive,
        place,
    };
    serve_http(&exchange, &request, grade, context).is_ok() && keep_alive
}

/// Whether the peeked head is a WebSocket handshake.
///
/// Deliberately not a parse: a request with a body would fail the real
/// parser here, because the body is not in the peeked head - which is how
/// every POST used to be answered with "bad request".
fn looks_like_upgrade(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    text.contains("upgrade: websocket")
        || text
            .lines()
            .any(|line| line.starts_with("upgrade:") && line.contains("websocket"))
}

fn refuse(stream: &impl Reply, denied: Denied) {
    let (status, message) = match denied {
        Denied::Host => (403, "host not allowed"),
        Denied::Origin => (403, "origin not allowed"),
        Denied::Token => (401, "unauthorized"),
    };
    let _ = respond(
        stream,
        status,
        "text/plain; charset=utf-8",
        None,
        message.as_bytes(),
    );
}

fn is_public(path: &str) -> bool {
    path == "/" || path == "/healthz" || path.starts_with("/assets/")
}

/// Reads the request head without consuming it, so an upgrade can be handed
/// to tungstenite with the handshake still in the socket where it expects
/// it - while the same parser and the same guard decide every route.
///
/// Bounded twice over: by `MAX_HEAD`, matching what `read_request` itself
/// enforces, and by a deadline, so a peer that sends one byte at a time
/// cannot hold the thread open. The buffer grows only when a peek filled
/// it, because growing on a short read would exhaust the bound in a few
/// milliseconds and cut off a merely slow client.
fn peek_head(stream: &TcpStream) -> Option<Vec<u8>> {
    let deadline = Instant::now() + HEAD_TIMEOUT;
    let mut buffer = vec![0_u8; 2048];
    loop {
        let read = stream.peek(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        if let Some(end) = find_head_end(&buffer[..read]) {
            return Some(buffer[..end].to_vec());
        }
        if read == buffer.len() {
            if buffer.len() >= MAX_HEAD {
                return None;
            }
            buffer.resize((buffer.len() * 2).min(MAX_HEAD), 0);
            continue;
        }
        if Instant::now() >= deadline {
            return None;
        }
        // The peer has sent everything it has so far and it is not yet a
        // complete head; give it a moment rather than spinning on peek.
        thread::sleep(Duration::from_millis(5));
    }
}

fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|start| start + 4)
}

fn serve_http(
    stream: &Exchange<'_>,
    request: &Request,
    grade: Option<Grade>,
    context: &Serving,
) -> Result<()> {
    let registry = &*context.registry;
    // Everything that changes the page's folder: settings, layouts, mods,
    // backgrounds. Operator-only, like every other route that changes
    // something: a viewer link sees the operator's page, it does not get to
    // restyle it.
    if request.method != Method::Get && request.path.starts_with("/api/web/") {
        if grade < Some(Grade::Operator) {
            return respond(
                stream,
                403,
                "text/plain; charset=utf-8",
                None,
                b"this link can watch but not change the page",
            );
        }
        let written = web_write(request, &context.web);
        // Every other open page hears of the change now, not at its next
        // look: before this page is answered, so by the time it is, they
        // have been told (`web_watch`). Free when no page is connected.
        context.web_watch.check();
        return match written {
            Ok(Some(body)) => respond(
                stream,
                200,
                "application/json; charset=utf-8",
                None,
                &serde_json::to_vec(&body)?,
            ),
            Ok(None) => respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
            Err(error) => {
                let body = serde_json::to_vec(&serde_json::json!({ "error": error.to_string() }))?;
                respond(stream, 400, "application/json; charset=utf-8", None, &body)
            }
        };
    }

    // Stopping a session is the one destructive thing the page can do, so
    // it is a method of its own rather than a POST that could be reached by
    // a form submission, and it needs operator rights.
    if request.method == Method::Delete {
        let Some(id) = request.path.strip_prefix("/api/sessions/") else {
            return respond(stream, 404, "text/plain; charset=utf-8", None, b"not found");
        };
        if grade < Some(Grade::Operator) {
            return respond(
                stream,
                403,
                "text/plain; charset=utf-8",
                None,
                b"this link can watch but not stop a session",
            );
        }
        return match registry.get(id) {
            Some(session) => {
                session.notify(NoticeLevel::Warn, "a viewer stopped this session");
                let _ = session.kill();
                respond(
                    stream,
                    200,
                    "application/json; charset=utf-8",
                    None,
                    br#"{"stopped":true}"#,
                )
            }
            None => respond(
                stream,
                404,
                "text/plain; charset=utf-8",
                None,
                b"no session",
            ),
        };
    }

    // Changing a session's permission mode. A POST rather than a GET
    // because it acts, and operator-only because tightening is the only
    // half a viewer could be trusted with and splitting the route by
    // direction would be a second place to get the check wrong.
    if request.method == Method::Post
        && let Some(id) = request
            .path
            .strip_prefix("/api/sessions/")
            .and_then(|rest| rest.strip_suffix("/permission"))
    {
        if grade < Some(Grade::Operator) {
            return respond(
                stream,
                403,
                "text/plain; charset=utf-8",
                None,
                b"this link can watch but not change permissions",
            );
        }
        let Some(session) = registry.get(id) else {
            return respond(
                stream,
                404,
                "text/plain; charset=utf-8",
                None,
                b"no session",
            );
        };
        let Ok(body) = serde_json::from_slice::<PermissionRequest>(&request.body) else {
            return respond(
                stream,
                400,
                "text/plain; charset=utf-8",
                None,
                b"expected {\"rung\":\"plan|ask|auto-edit|auto|full\"}",
            );
        };
        let Ok(rung) = body.rung.parse::<SafetyRung>() else {
            return respond(
                stream,
                400,
                "text/plain; charset=utf-8",
                None,
                b"unknown permission rung",
            );
        };

        let applied = match permission::apply(
            &session,
            rung,
            context.ceiling,
            &context.gate,
            body.ticket.as_deref(),
        ) {
            Ok(applied) => applied,
            Err(error) => {
                let body = serde_json::json!({ "error": error.to_string() });
                return respond(
                    stream,
                    500,
                    "application/json; charset=utf-8",
                    None,
                    &serde_json::to_vec(&body)?,
                );
            }
        };
        // Everyone watching is told, including the local terminal's own
        // viewer: a mode change is exactly the kind of thing another person
        // holding the link should not be able to do invisibly.
        session.notify(
            NoticeLevel::Warn,
            format!("a viewer asked for permission mode: {rung}"),
        );
        let status = if matches!(
            applied,
            crate::remote::caps::Applied::NeedsConfirmation { .. }
        ) {
            409
        } else {
            200
        };
        return respond(
            stream,
            status,
            "application/json; charset=utf-8",
            None,
            &serde_json::to_vec(&applied)?,
        );
    }

    if request.method != Method::Get {
        return respond(
            stream,
            405,
            "text/plain; charset=utf-8",
            None,
            b"method not allowed",
        );
    }

    if let Some(asset) = assets::find(&request.path) {
        // The index carries the hash of every enabled mod's script, so the
        // page may run those exact bytes inline and nothing else. Read per
        // request: an edited mod is picked up by a reload, with no restart.
        //
        // Every file is `no-cache` under a tag of its bytes: a reload asks
        // and is told `304`, and a new alc's files have new tags. The index's
        // tag covers its policy too, so a mod switched on or off is a new
        // index even though the file is the same.
        let (policy, tag) = if asset.path == "/" {
            let policy = context.policy();
            let tag = assets::strong_etag(&[assets::etag(asset).as_bytes(), policy.as_bytes()]);
            (policy, tag)
        } else {
            (
                web::content_security_policy(&[]),
                assets::etag(asset).to_owned(),
            )
        };
        let not_modified = matches_tag(request, &tag);
        return send(
            stream,
            &Head {
                status: if not_modified { 304 } else { 200 },
                content_type: asset.content_type,
                encoding: Some("gzip"),
                policy: &policy,
                cache: "no-cache",
                etag: Some(&tag),
                extra: &[],
            },
            if not_modified { b"" } else { asset.gzipped },
        );
    }

    match request.path.as_str() {
        "/healthz" => respond(
            stream,
            200,
            "application/json; charset=utf-8",
            None,
            br#"{"ok":true}"#,
        ),
        // The page renders its permission control as a pure function of
        // this, so an agent alc cannot drive shows a disabled control with
        // the reason on it rather than a button that does nothing.
        "/api/caps" => {
            let body = serde_json::to_vec(&serde_json::json!({
                "agents": CAPS,
                "ceiling": context.ceiling,
            }))?;
            respond_json(stream, request, &body)
        }
        "/api/sessions" => {
            // Reached only with a token: `is_public` does not list it.
            debug_assert!(grade.is_some());
            let body = serde_json::to_vec(&registry.cards())?;
            respond_json(stream, request, &body)
        }
        // Answered for both grades rather than refused for one: the page
        // forgets its token on any 401 or 403, so a refusal here would log a
        // viewer out of the whole page. A viewer sees the numbers with the
        // identity taken off instead.
        "/api/usage" => {
            debug_assert!(grade.is_some());
            let shape = |report: crate::usage::UsageReport| {
                if grade >= Some(Grade::Operator) {
                    serde_json::to_vec(&report)
                } else {
                    serde_json::to_vec(&report.redacted())
                }
            };
            // A fixed sentence, never the error itself. Building the
            // report reads `credentials.toml`, and a TOML parse error
            // quotes the line it failed on - which is the line holding an
            // API key. That must not be able to reach a browser, and a
            // viewer's browser least of all.
            let failed = || {
                let body = serde_json::to_vec(&serde_json::json!({
                    "error": "the usage report could not be built; run `alc usage` on the machine running the hub"
                }))?;
                respond(stream, 500, "application/json; charset=utf-8", None, &body)
            };
            if wants_stale(request) {
                let Ok(peeked) = context.usage.peek() else {
                    return failed();
                };
                return respond_peeked(stream, request, peeked, shape);
            }
            let Ok((report, age)) = context.usage.report() else {
                return failed();
            };
            respond_json_with(
                stream,
                request,
                &shape(report)?,
                &freshness(Some(age), None),
            )
        }
        "/api/usage/history" => {
            debug_assert!(grade.is_some());
            // The page offers three ranges; anything else is rounded to one
            // of them, so a link cannot make the hub rebuild a history per
            // integer it can think of.
            let days = match request
                .query_param("days")
                .and_then(|days| days.parse::<u32>().ok())
                .unwrap_or(30)
            {
                0..=7 => 7,
                8..=30 => 30,
                _ => 90,
            };
            let zone = request.query_param("tz").unwrap_or_default();
            // Fixed text for the same reason as /api/usage: the error
            // can quote a config file.
            let failed = || {
                let body = serde_json::to_vec(&serde_json::json!({
                    "error": "the usage history could not be built; run `alc usage` on the machine running the hub"
                }))?;
                respond(stream, 500, "application/json; charset=utf-8", None, &body)
            };
            if wants_stale(request) {
                return match context.history.peek(days, &zone) {
                    Ok(peeked) => respond_peeked(stream, request, peeked, |history| {
                        serde_json::to_vec(&history)
                    }),
                    Err(_) => failed(),
                };
            }
            match context.history.history(days, &zone) {
                Ok((history, age)) => respond_json_with(
                    stream,
                    request,
                    &serde_json::to_vec(&history)?,
                    &freshness(Some(age), None),
                ),
                Err(_) => failed(),
            }
        }
        // Settings, themes and the list of mods, for both grades: a viewer
        // sees the page the operator made. Only the operator is told where
        // the folder is.
        "/api/web" => {
            debug_assert!(grade.is_some());
            let snapshot = context.web.snapshot(grade >= Some(Grade::Operator));
            let body = serde_json::to_vec(&serde_json::json!({
                "settings": snapshot.settings,
                "settingsError": snapshot.settings_error,
                "mods": snapshot.mods,
                "themes": snapshot.themes,
                "revision": snapshot.revision,
                "dir": snapshot.dir,
                "layouts": snapshot.layouts,
                "backgrounds": snapshot.backgrounds,
                "catalog": snapshot.catalog,
                "slots": web::SLOTS,
                "presets": web::BACKGROUND_PRESETS,
                // The page otherwise learns its grade only from a session's
                // socket, and a settings page drawn before one is opened
                // would offer a viewer controls the server will refuse.
                "grade": if grade >= Some(Grade::Operator) { "operator" } else { "viewer" },
                "hub": {
                    "version": env!("CARGO_PKG_VERSION"),
                    "ceiling": context.ceiling,
                    "sessions": registry.count(),
                },
            }))?;
            respond_json(stream, request, &body)
        }
        // A background image, for both grades: a viewer sees the page the
        // operator made. Served to `fetch` with the token and drawn from a
        // blob, since a CSS url() cannot carry one.
        path if path.starts_with("/api/web/backgrounds/") => {
            debug_assert!(grade.is_some());
            let name = path.trim_start_matches("/api/web/backgrounds/");
            match context.web.read_background(name) {
                Ok((bytes, kind)) => respond(stream, 200, kind, None, &bytes),
                Err(_) => respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
            }
        }
        // One enabled mod's script or stylesheet, as text. The page runs the
        // script inline under the hash the index's policy names, so what is
        // served here and what is hashed there are read from the same file.
        path if path.starts_with("/api/web/mods/") => {
            debug_assert!(grade.is_some());
            let rest = path.trim_start_matches("/api/web/mods/");
            let (id, file) = match rest.split_once('/') {
                Some((id, "mod.js")) => (id, ModFile::Script),
                Some((id, "mod.css")) => (id, ModFile::Style),
                _ => return respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
            };
            // The switch and the bytes must belong to the same install.
            // Release the lock before writing to a potentially slow client.
            let lock = context.web.settings_lock()?;
            let (settings, error) = context.web.load_settings();
            if error.is_some() || settings.disabled_mods.iter().any(|off| off == id) {
                drop(lock);
                return respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    b"mod is off",
                );
            }
            let content = context.web.mod_file(id, file);
            drop(lock);
            match content {
                Ok(text) => respond(
                    stream,
                    200,
                    "text/plain; charset=utf-8",
                    None,
                    text.as_bytes(),
                ),
                Err(error) => respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    error.to_string().as_bytes(),
                ),
            }
        }
        // The file panel. Operator-only: a viewer link is something to hand
        // to a person to watch, and the project's source tree is more than
        // the screen they were handed.
        path if path.starts_with("/api/sessions/")
            && (path.ends_with("/files") || path.ends_with("/file")) =>
        {
            let (id, listing) = match path.trim_start_matches("/api/sessions/").rsplit_once('/') {
                Some((id, "files")) => (id, true),
                Some((id, _)) => (id, false),
                None => {
                    return respond(stream, 404, "text/plain; charset=utf-8", None, b"not found");
                }
            };
            if grade < Some(Grade::Operator) {
                return respond(
                    stream,
                    403,
                    "text/plain; charset=utf-8",
                    None,
                    b"this link can watch but not open files",
                );
            }
            let Some(session) = registry.get(id) else {
                return respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    b"no session",
                );
            };
            let relative = request.query_param("path").unwrap_or_default();
            // An open file is looked at again every four seconds; one that
            // has not changed is answered from its size and time alone, with
            // no body and without reading it (`files::stamp`).
            let tag = if listing {
                None
            } else {
                files::stamp(session.cwd(), &relative, session.secrets()).ok()
            };
            if let Some(tag) = &tag
                && matches_tag(request, tag)
            {
                return respond_tagged(stream, 304, tag, b"");
            }
            let answer = if listing {
                files::list(session.cwd(), &relative)
                    .and_then(|body| Ok(serde_json::to_vec(&body)?))
            } else {
                files::read(session.cwd(), &relative, session.secrets())
                    .and_then(|body| Ok(serde_json::to_vec(&body)?))
            };
            match answer {
                Ok(body) => match &tag {
                    Some(tag) => respond_tagged(stream, 200, tag, &body),
                    None => respond(stream, 200, "application/json; charset=utf-8", None, &body),
                },
                // The messages are alc's own fixed sentences (see `files`),
                // never an OS error quoting a path outside the root.
                Err(error) => {
                    let body =
                        serde_json::to_vec(&serde_json::json!({ "error": error.to_string() }))?;
                    respond(stream, 404, "application/json; charset=utf-8", None, &body)
                }
            }
        }
        path if path.starts_with("/api/sessions/") => {
            let id = path.trim_start_matches("/api/sessions/");
            match registry.get(id) {
                Some(session) => {
                    let body = serde_json::to_vec(&session.card())?;
                    respond_json(stream, request, &body)
                }
                None => respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    b"no session",
                ),
            }
        }
        _ => respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
    }
}

/// Where a response goes, and whether the connection is kept open after it.
/// A bare socket - an early refusal, a 503 - always closes.
trait Reply {
    fn stream(&self) -> &TcpStream;
    fn keep_alive(&self) -> bool {
        false
    }
    /// Called just before the last piece of an answer that closes the
    /// connection: whatever the connection holds is given back here, before
    /// the client has its whole answer (`Place`). A bare socket holds nothing.
    fn ending(&self) {}
    /// For tests: see `Budget::last_write`.
    #[cfg(test)]
    fn slow_last_write(&self) {}
}

impl Reply for TcpStream {
    fn stream(&self) -> &TcpStream {
        self
    }
}

/// One request's answer on a connection that may carry another request.
struct Exchange<'a> {
    stream: &'a TcpStream,
    keep_alive: bool,
    place: &'a Place<'a>,
}

impl Reply for Exchange<'_> {
    fn stream(&self) -> &TcpStream {
        self.stream
    }
    fn keep_alive(&self) -> bool {
        self.keep_alive
    }
    fn ending(&self) {
        self.place.give_back();
    }
    #[cfg(test)]
    fn slow_last_write(&self) {
        self.place.budget.last_write();
    }
}

/// Everything about a response but its body.
struct Head<'a> {
    status: u16,
    content_type: &'a str,
    encoding: Option<&'a str>,
    policy: &'a str,
    /// `no-store` for every answer that needed a token, so none of them is
    /// written to a browser's disk; `no-cache` for the public page files,
    /// which a browser keeps and revalidates against `etag`.
    cache: &'a str,
    etag: Option<&'a str>,
    /// Headers particular to one route (`freshness`).
    extra: &'a [(&'a str, String)],
}

fn respond(
    out: &impl Reply,
    status: u16,
    content_type: &str,
    encoding: Option<&str>,
    body: &[u8],
) -> Result<()> {
    let policy = web::content_security_policy(&[]);
    send(
        out,
        &Head {
            status,
            content_type,
            encoding,
            policy: &policy,
            cache: "no-store",
            etag: None,
            extra: &[],
        },
        body,
    )
}

/// A JSON answer to a GET, tagged with a strong validator over its body.
///
/// The page polls several of these on a timer and the answer is usually the
/// one it already has, so a request naming the current tag in
/// `If-None-Match` is answered `304` with no body. Still `no-store`: the page
/// keeps its own copy, a browser's disk keeps none.
fn respond_json(out: &impl Reply, request: &Request, body: &[u8]) -> Result<()> {
    respond_json_with(out, request, body, &[])
}

/// `respond_json` with headers of its own, sent on a `304` as on a `200`:
/// they describe this answer, and a `304` is this answer too.
fn respond_json_with(
    out: &impl Reply,
    request: &Request,
    body: &[u8],
    extra: &[(&str, String)],
) -> Result<()> {
    let tag = assets::strong_etag(&[body]);
    let policy = web::content_security_policy(&[]);
    let not_modified = matches_tag(request, &tag);
    send(
        out,
        &Head {
            status: if not_modified { 304 } else { 200 },
            content_type: "application/json; charset=utf-8",
            encoding: None,
            policy: &policy,
            cache: "no-store",
            etag: Some(&tag),
            extra,
        },
        if not_modified { b"" } else { body },
    )
}

/// A JSON answer under a validator the route worked out itself, from what
/// decides the body rather than from the body (`files::stamp`); a `304`
/// carries the tag and no body.
fn respond_tagged(out: &impl Reply, status: u16, tag: &str, body: &[u8]) -> Result<()> {
    let policy = web::content_security_policy(&[]);
    send(
        out,
        &Head {
            status,
            content_type: "application/json; charset=utf-8",
            encoding: None,
            policy: &policy,
            cache: "no-store",
            etag: Some(tag),
            extra: &[],
        },
        body,
    )
}

/// How old a usage answer is, for a page that says so on screen.
///
/// Headers rather than fields in the body: an age in the body would change
/// it on every request, so the page's conditional requests would never be
/// answered `304` again, and the body stays exactly what `alc usage --json`
/// prints. By the hub's own clock, so a phone whose clock is wrong still
/// reads the right age.
///
/// - `x-alc-age`: milliseconds since the answer was built. Absent only when
///   there is nothing to answer with yet (a `stale=1` request before the
///   first build).
/// - `x-alc-refreshing`: on a `stale=1` answer only, `1` when a build is
///   running behind it (a newer answer is coming: ask without `stale=1` to
///   wait for it), `0` when what was given is the newest there will be.
fn freshness(age: Option<Duration>, refreshing: Option<bool>) -> Vec<(&'static str, String)> {
    let mut headers = Vec::new();
    if let Some(age) = age {
        headers.push(("x-alc-age", age.as_millis().to_string()));
    }
    if let Some(refreshing) = refreshing {
        headers.push(("x-alc-refreshing", u8::from(refreshing).to_string()));
    }
    headers
}

/// `?stale=1`: the caller will mark an old answer as old, and would rather
/// have it now than wait for a new one (`StaleWhileRefresh::peek`).
fn wants_stale(request: &Request) -> bool {
    request
        .query_param("stale")
        .is_some_and(|value| value == "1")
}

/// A `stale=1` answer: what is kept, however old, or `null` when nothing is
/// yet, with its age and whether a newer one is being built.
fn respond_peeked<T>(
    out: &impl Reply,
    request: &Request,
    peeked: Peeked<T>,
    shape: impl FnOnce(T) -> serde_json::Result<Vec<u8>>,
) -> Result<()> {
    let (body, age) = match peeked.kept {
        Some((value, age)) => (shape(value)?, Some(age)),
        None => (b"null".to_vec(), None),
    };
    respond_json_with(
        out,
        request,
        &body,
        &freshness(age, Some(peeked.refreshing)),
    )
}

/// Whether `If-None-Match` names `tag`. Compared weakly, as RFC 9110 has
/// it for this header, so a `W/` prefix a proxy added still matches.
fn matches_tag(request: &Request, tag: &str) -> bool {
    request.header("if-none-match").is_some_and(|value| {
        value.trim() == "*"
            || value.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate.strip_prefix("W/").unwrap_or(candidate) == tag
            })
    })
}

/// Writes a response. A `304` carries the headers a `200` would, but no
/// body and no length.
fn send(out: &impl Reply, head: &Head<'_>, body: &[u8]) -> Result<()> {
    let status = head.status;
    let reason = match status {
        200 => "OK",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut text = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         content-type: {}\r\n",
        head.content_type
    );
    if status != 304 {
        text.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    text.push_str(&format!(
        "cache-control: {}\r\n\
         referrer-policy: no-referrer\r\n\
         x-content-type-options: nosniff\r\n\
         x-frame-options: DENY\r\n\
         content-security-policy: {}\r\n",
        head.cache, head.policy
    ));
    if let Some(tag) = head.etag {
        text.push_str(&format!("etag: {tag}\r\n"));
    }
    for (name, value) in head.extra {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    if out.keep_alive() {
        text.push_str(&format!(
            "connection: keep-alive\r\nkeep-alive: timeout={}\r\n",
            KEEP_ALIVE_IDLE.as_secs()
        ));
    } else {
        text.push_str("connection: close\r\n");
    }
    if let Some(encoding) = head.encoding {
        text.push_str(&format!("content-encoding: {encoding}\r\n"));
    }
    text.push_str("\r\n");

    let mut stream = out.stream();
    // In pieces, so the write timeout bounds a stalled peer and not a large
    // answer on a slow link.
    let body = if status == 304 { &[][..] } else { body };
    let mut pieces = std::iter::once(text.as_bytes())
        .chain(body.chunks(WRITE_CHUNK))
        .peekable();
    while let Some(piece) = pieces.next() {
        // A client reading by length has the whole answer with the last
        // piece, before the connection closes: an answer that closes it
        // gives the connection's place back first (`Place`).
        if pieces.peek().is_none() && !out.keep_alive() {
            out.ending();
            #[cfg(test)]
            out.slow_last_write();
        }
        stream.write_all(piece)?;
    }
    stream.flush()?;
    Ok(())
}

/// Runs one viewer's WebSocket for the life of the connection.
///
/// A single thread owns the socket in both directions. Splitting it would be
/// natural and is wrong here: tungstenite answers pings and close frames
/// from inside `read`, so a second writer on the same descriptor interleaves
/// with those replies and corrupts the stream at teardown.
fn serve_websocket(stream: TcpStream, request: &Request, context: &Serving, place: &Place<'_>) {
    let registry = &*context.registry;
    let guard = &context.guard;
    if request.query_param("list").is_some() {
        return serve_list(stream, context, place);
    }
    let Some(id) = request.query_param("session") else {
        return;
    };
    // Deliberately NOT looked up yet. Refusing a bad id before the handshake
    // would answer "does this session exist" to an unauthenticated peer,
    // because a real id completes the upgrade and a made-up one drops the
    // connection outright.
    let Ok(mut socket) = tungstenite::accept(WsStream::direct(stream)) else {
        return;
    };
    let _ = socket
        .get_ref()
        .tcp
        .set_read_timeout(Some(Duration::from_secs(20)));

    // The token is the first frame or the connection ends. Nothing about
    // the session is revealed before it arrives - not even that the id
    // names a real session.
    let authenticated = match socket.read() {
        Ok(Message::Text(text)) => match serde_json::from_str::<ClientFrame>(&text) {
            Ok(ClientFrame::Auth {
                token,
                cols,
                rows,
                since,
                take,
            }) => guard
                .authenticate_page(&token, &socket.get_ref().tcp)
                .map(|(grade, page)| (grade, page, since, cols, rows, take)),
            _ => None,
        },
        _ => None,
    };
    let Some((grade, page, since, cols, rows, take)) = authenticated else {
        place.give_back();
        let _ = socket.close(None);
        let _ = socket.flush();
        return;
    };

    // Only now, once the peer has proved it holds a token, does an unknown
    // id look any different from a known one.
    let Some(session) = registry.get(&id) else {
        place.give_back();
        let _ = socket.close(None);
        let _ = socket.flush();
        return;
    };

    // A page states a size only when it means to hold it - a `--mux`
    // session as it opens, a plain one once "Fit to this page" is on - and
    // says so with `take`; a page that is not holding the size frames the
    // grid instead. Honoured here as well as on a `resize` frame because the
    // browser's first geometry arrives on the auth frame, before this reply.
    let subscription = session.subscribe();
    let viewer = subscription.handle.id();
    if page.active() && grade >= Grade::Operator && cols > 0 && rows > 0 {
        let _ = session.resize_from_viewer(Some(viewer), cols, rows, take);
    }

    let hello = ServerFrame::Hello(Box::new(Hello {
        session: session.card(),
        grade: if grade >= Grade::Operator {
            "operator"
        } else {
            "viewer"
        },
        seq: session.seq(),
        viewer,
    }));
    if let Ok(rendered) = serde_json::to_string(&hello) {
        let _ = socket.send(Message::Text(rendered.into()));
    }
    let _ = socket.send(Message::Binary(session.catch_up(since).into()));
    if session.has_exited() {
        let card = session.card();
        if let Some(exit) = card.exit
            && let Ok(rendered) = serde_json::to_string(&ServerFrame::Exit {
                code: exit.code,
                signal: exit.signal,
            })
        {
            let _ = socket.send(Message::Text(rendered.into()));
        }
    }
    let _ = socket.flush();

    let crate::remote::fanout::Subscription { rx, handle } = subscription;
    let attached = SessionViewer {
        session: &session,
        page,
        viewer,
        grade,
        handle,
    };
    drive(socket, rx, &attached, PACE, &|| place.give_back());

    // A page that fitted a plain session to itself and then went away would
    // otherwise leave the launching terminal drawing for the page's size. A
    // `--mux` session stays at its size; see `Session::viewer_left`.
    let _ = session.viewer_left(viewer);
    session.unsubscribe(viewer);
    // Dropping the handle drops the last sender of this viewer's queue, which
    // is what ends the thread forwarding it.
    drop(attached);
}

/// The session list's socket (`/ws?list=1`): every page holds one, on every
/// pane, and is sent the whole list on connecting and again whenever it
/// changes (`listing`). Authenticated exactly as a session's socket is, and
/// open to either grade, as `/api/sessions` is. It carries no session, so it
/// is not a viewer of any and never shows in a card's viewer count.
fn serve_list(stream: TcpStream, context: &Serving, place: &Place<'_>) {
    // Its own budget, so it never takes a slot from a session's socket or a
    // request (see `Budget`). Refused before the handshake, as a full server
    // refuses any connection; the page falls back to polling the list.
    if !place.to_list() {
        let _ = respond(
            &Exchange {
                stream: &stream,
                keep_alive: false,
                place,
            },
            503,
            "text/plain; charset=utf-8",
            None,
            b"too many connections",
        );
        return;
    }
    let Ok(mut socket) = tungstenite::accept(WsStream::direct(stream)) else {
        return;
    };
    let _ = socket
        .get_ref()
        .tcp
        .set_read_timeout(Some(Duration::from_secs(20)));
    let authenticated = match socket.read() {
        Ok(Message::Text(text)) => match serde_json::from_str::<ClientFrame>(&text) {
            Ok(ClientFrame::Auth { token, .. }) => context
                .guard
                .authenticate_page(&token, &socket.get_ref().tcp),
            _ => None,
        },
        _ => None,
    };
    let Some((_, _page)) = authenticated else {
        place.give_back();
        let _ = socket.close(None);
        let _ = socket.flush();
        return;
    };
    let feed = ListFeed::with_web(Arc::clone(&context.registry), &context.web_watch);
    let listener = ListListener(Arc::clone(&feed));
    drive(socket, Arc::clone(&feed), &listener, PACE, &|| {
        place.give_back()
    });
    feed.close();
}

/// The page's side of a list socket: it can only ask for the list again.
struct ListListener(Arc<ListFeed>);

impl Attached for ListListener {
    fn apply(&self, frame: ClientFrame) -> bool {
        if matches!(frame, ClientFrame::List) {
            self.0.ask();
        }
        true
    }

    fn take_lagging(&self) -> bool {
        false
    }

    fn screen(&self) -> Vec<u8> {
        Vec::new()
    }
}

/// How a WebSocket's owning thread is paced. Only the keepalive runs on a
/// clock; output and input wake the thread as they arrive.
#[derive(Clone, Copy, Debug)]
struct Pace {
    ping_every: Duration,
    pong_deadline: Duration,
    /// How long a write may make no progress; see `WRITE_STALL`.
    write_stall: Duration,
}

const PACE: Pace = Pace {
    ping_every: PING_EVERY,
    pong_deadline: PONG_DEADLINE,
    write_stall: WRITE_STALL,
};

/// What wakes a WebSocket's owning thread.
enum Wake {
    /// Bytes the page sent, as read off the socket.
    Inbound(Vec<u8>),
    /// The page's side of the socket closed or failed.
    InboundEnded,
    /// A frame for this viewer from the session.
    Output(Arc<Frame>),
}

/// The socket as tungstenite sees it.
///
/// It reads the socket directly through the handshake and the auth frame.
/// Once `drive` takes over it reads only bytes a reader thread has already
/// taken off the socket and handed over, and says `WouldBlock` when there
/// are none - tungstenite's non-blocking mode, which keeps a partly received
/// frame across calls. Writes always go straight to the socket.
struct WsStream {
    tcp: TcpStream,
    inbound: Option<std::collections::VecDeque<u8>>,
}

impl WsStream {
    fn direct(tcp: TcpStream) -> Self {
        Self { tcp, inbound: None }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.inbound
            .get_or_insert_with(std::collections::VecDeque::new)
            .extend(bytes);
    }
}

impl std::io::Read for WsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match &mut self.inbound {
            None => (&self.tcp).read(buf),
            // Empty is "nothing yet", never end of stream: the reader
            // thread reports the end separately.
            Some(queue) if queue.is_empty() => Err(std::io::ErrorKind::WouldBlock.into()),
            Some(queue) => queue.read(buf),
        }
    }
}

impl Write for WsStream {
    /// At most `WRITE_CHUNK` at a time, so the socket's write timeout bounds
    /// a peer that stopped reading rather than a large frame on a slow link.
    /// tungstenite keeps whatever a short write leaves for the next one.
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&self.tcp).write(&buf[..buf.len().min(WRITE_CHUNK)])
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&self.tcp).flush()
    }
}

/// The session side of one viewer's socket, as `pump` needs it.
trait Attached {
    /// Applies one client frame. False when the frame needed operator rights
    /// the connection does not have.
    fn apply(&self, frame: ClientFrame) -> bool;
    /// Takes the flag saying this viewer's queue overflowed.
    fn take_lagging(&self) -> bool;
    /// The frame that redraws this viewer's whole screen.
    fn screen(&self) -> Vec<u8>;
}

struct SessionViewer<'a> {
    session: &'a Session,
    page: Arc<crate::remote::request::PageSocket>,
    viewer: u64,
    grade: Grade,
    handle: Arc<crate::remote::fanout::Subscriber>,
}

impl Attached for SessionViewer<'_> {
    fn apply(&self, frame: ClientFrame) -> bool {
        // Closing the socket stops new reads. Reject input already queued too.
        self.page.active() && apply(self.session, self.viewer, frame, self.grade)
    }

    fn take_lagging(&self) -> bool {
        self.handle.take_lagging()
    }

    fn screen(&self) -> Vec<u8> {
        self.session.catch_up(None)
    }
}

/// What `pump` reports when it ends.
#[derive(Default)]
struct Pumped {
    /// How many times the owning thread woke, timeouts included.
    wakes: u64,
}

/// Runs one viewer's socket until either side ends it.
///
/// One thread still owns the WebSocket in both directions. Splitting the
/// WebSocket itself would be wrong: tungstenite answers pings and close
/// frames from inside `read`, so a second writer on it interleaves with
/// those replies and corrupts the stream at teardown. What moves to other
/// threads is only the waiting: one blocks on the socket and hands the raw
/// bytes over, one blocks on this viewer's output queue and hands each frame
/// over, and the owner sleeps on the single channel both feed. Output is
/// therefore written as soon as it is produced, and an idle connection
/// wakes for nothing but the keepalive.
fn drive(
    mut socket: tungstenite::WebSocket<WsStream>,
    output: impl crate::remote::fanout::Frames,
    attached: &impl Attached,
    pace: Pace,
    ending: &dyn Fn(),
) -> Pumped {
    let Ok(reading) = socket.get_ref().tcp.try_clone() else {
        return Pumped::default();
    };
    let (wake, wakes) = std::sync::mpsc::sync_channel::<Wake>(WAKE_DEPTH);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // What ends the reader thread: normally the page closing its side after
    // the close handshake, which ends the read at once. The read timeout is
    // the backstop for a page that vanished: the thread looks at `stop` at
    // least once per keepalive period. (The shutdown below sends the FIN,
    // but on Windows it does not wake a read blocked on a cloned handle, so
    // nothing here relies on it doing so.)
    let _ = reading.set_read_timeout(Some(pace.ping_every));
    // A page that stops reading ends here rather than holding this thread,
    // its connection slot and any size it held for ever. The socket's own
    // option, so the clone above shares it. A write that times out is an
    // error like any other, and the viewer is let go the usual way.
    let _ = socket
        .get_ref()
        .tcp
        .set_write_timeout(Some(pace.write_stall));
    // From here on tungstenite reads only what the reader thread hands over.
    socket.get_mut().push(&[]);

    let reader_wake = wake.clone();
    let reader_stop = Arc::clone(&stop);
    let reader = thread::Builder::new()
        .name("alc-ws-read".to_owned())
        .spawn(move || read_socket(&reading, &reader_wake, &reader_stop));
    let forwarder = thread::Builder::new()
        .name("alc-ws-out".to_owned())
        .spawn(move || {
            while let Some(frame) = output.next_frame() {
                if wake.send(Wake::Output(frame)).is_err() {
                    break;
                }
            }
        });

    let pumped = if reader.is_ok() && forwarder.is_ok() {
        pump(&mut socket, &wakes, attached, pace, ending)
    } else {
        Pumped::default()
    };

    stop.store(true, Ordering::Release);
    // The connection's place before anything the page can see end it: the
    // closing frames in `pump` and `read_inbound` are written after it too.
    ending();
    let _ = socket.get_ref().tcp.shutdown(std::net::Shutdown::Both);
    pumped
}

/// The reader thread: hands every chunk read off the socket to the owner.
fn read_socket(
    tcp: &TcpStream,
    wake: &std::sync::mpsc::SyncSender<Wake>,
    stop: &std::sync::atomic::AtomicBool,
) {
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut tcp = tcp;
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        match std::io::Read::read(&mut tcp, &mut buffer) {
            Ok(0) => {
                let _ = wake.send(Wake::InboundEnded);
                return;
            }
            Ok(read) => {
                if wake.send(Wake::Inbound(buffer[..read].to_vec())).is_err() {
                    return;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => {
                let _ = wake.send(Wake::InboundEnded);
                return;
            }
        }
    }
}

/// The owning thread's loop: sleeps until something arrives or the
/// keepalive is due, handles everything already queued, then flushes once.
fn pump(
    socket: &mut tungstenite::WebSocket<WsStream>,
    wakes: &std::sync::mpsc::Receiver<Wake>,
    attached: &impl Attached,
    pace: Pace,
    ending: &dyn Fn(),
) -> Pumped {
    use std::sync::mpsc::RecvTimeoutError;

    let mut pumped = Pumped::default();
    let mut last_ping = Instant::now();
    let mut last_seen = Instant::now();
    // The page asked for its whole screen (`ClientFrame::Screen`).
    let mut wants_screen = false;

    // Frames that arrived with the auth frame are already in tungstenite's
    // buffer, ahead of anything the reader thread will hand over.
    if !read_inbound(socket, attached, &mut last_seen, &mut wants_screen, ending) {
        return pumped;
    }

    loop {
        if last_seen.elapsed() > pace.pong_deadline {
            break;
        }
        if last_ping.elapsed() >= pace.ping_every {
            last_ping = Instant::now();
            if write_json(socket, &ServerFrame::Ping).is_err() {
                break;
            }
        }
        if socket.flush().is_err() {
            break;
        }

        let wait = pace
            .ping_every
            .saturating_sub(last_ping.elapsed())
            .min(pace.pong_deadline.saturating_sub(last_seen.elapsed()))
            .max(Duration::from_millis(1));
        let first = wakes.recv_timeout(wait);
        pumped.wakes += 1;
        let mut next = match first {
            Ok(wake) => Some(wake),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        let mut handled = 0;
        let mut over = false;
        while let Some(wake) = next.take() {
            match wake {
                Wake::Output(frame) => {
                    let written = match &*frame {
                        Frame::Binary(bytes) => socket.write(Message::Binary(bytes.clone().into())),
                        Frame::Text(text) => socket.write(Message::Text(text.clone().into())),
                        Frame::Nudge => Ok(()),
                        Frame::Close => {
                            ending();
                            let _ = socket.close(None);
                            let _ = socket.flush();
                            over = true;
                            Ok(())
                        }
                    };
                    over |= written.is_err();
                }
                Wake::Inbound(bytes) => {
                    socket.get_mut().push(&bytes);
                    over =
                        !read_inbound(socket, attached, &mut last_seen, &mut wants_screen, ending);
                }
                Wake::InboundEnded => over = true,
            }
            if over {
                break;
            }
            handled += 1;
            if handled < WAKE_BATCH {
                next = wakes.try_recv().ok();
            }
        }
        if over || socket.flush().is_err() {
            break;
        }

        // Dropped output is repaired with the current screen rather than a
        // replay: the screen is both smaller and more use than a backlog.
        // A queue overflows only while it is full, so frames still in it
        // wake this thread after the flag is set and it is never missed.
        // A page that asked for its screen is answered the same way, after
        // everything already written: the snapshot carries the sequence it
        // is up to date with, and the page drops any frame at or below it
        // that was still queued here.
        let lagging = attached.take_lagging();
        if lagging || std::mem::take(&mut wants_screen) {
            let screen = attached.screen();
            if !screen.is_empty() && socket.send(Message::Binary(screen.into())).is_err() {
                break;
            }
            // Only the hub's own overflow is told: a page that asked knows.
            if lagging {
                let notice = ServerFrame::Notice {
                    level: NoticeLevel::Info,
                    message: "this view fell behind and was refreshed".to_owned(),
                };
                let _ = write_json(socket, &notice);
            }
        }
    }
    pumped
}

/// Handles every client frame tungstenite can decode from what has arrived.
/// False when the connection is over.
fn read_inbound(
    socket: &mut tungstenite::WebSocket<WsStream>,
    attached: &impl Attached,
    last_seen: &mut Instant,
    wants_screen: &mut bool,
    ending: &dyn Fn(),
) -> bool {
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => {
                *last_seen = Instant::now();
                let frame = serde_json::from_str::<ClientFrame>(&text);
                if matches!(frame, Ok(ClientFrame::Screen)) {
                    // Answered by `pump` once what is already queued has
                    // been written, so the screen follows it on the socket.
                    *wants_screen = true;
                } else if let Ok(frame) = frame
                    && !attached.apply(frame)
                {
                    let notice = ServerFrame::Notice {
                        level: NoticeLevel::Warn,
                        message: "this link can watch but not type".to_owned(),
                    };
                    let _ = write_json(socket, &notice);
                }
            }
            Ok(Message::Close(_)) => {
                // Sends the close reply tungstenite queued, which ends the
                // socket for the page: the connection's place goes first.
                ending();
                let _ = socket.flush();
                return false;
            }
            Ok(_) => *last_seen = Instant::now(),
            Err(tungstenite::Error::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return true;
            }
            Err(_) => return false,
        }
    }
}

fn write_json(
    socket: &mut tungstenite::WebSocket<WsStream>,
    frame: &ServerFrame,
) -> tungstenite::Result<()> {
    match serde_json::to_string(frame) {
        Ok(rendered) => socket.write(Message::Text(rendered.into())),
        Err(_) => Ok(()),
    }
}

/// The page folder's write routes. `Ok(None)` is a 404; an error is a 400
/// carrying its message, which is alc's own sentence about the folder.
fn web_write(request: &Request, web: &WebDir) -> Result<Option<serde_json::Value>> {
    use serde_json::json;
    let rest = request.path.trim_start_matches("/api/web/");
    let parts: Vec<&str> = rest.split('/').collect();
    let body_json = || -> Result<serde_json::Value> {
        serde_json::from_slice(&request.body).context("the body is not JSON")
    };
    let text = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(|field| field.as_str())
            .map(str::to_owned)
    };
    Ok(Some(match (request.method, parts.as_slice()) {
        (Method::Post, ["settings"]) => json!(web.save_settings(&request.body)?),
        // `packages/` is what a 2.8 page or script calls a layout.
        (Method::Post, ["layouts" | "packages", id]) => json!(web.save_layout(id, &request.body)?),
        (Method::Post, ["layouts" | "packages", id, "apply"]) => {
            // An operator link only, like every write here: the one place a
            // mod nobody has switched on can be, in a single request.
            let enable_mods = serde_json::from_slice::<serde_json::Value>(&request.body)
                .ok()
                .and_then(|body| body.get("enableMods").and_then(|value| value.as_bool()))
                == Some(true);
            json!(web.apply_layout(id, enable_mods)?)
        }
        (Method::Delete, ["layouts" | "packages", id]) => {
            web.remove_layout(id)?;
            json!({ "removed": id })
        }
        (Method::Post, ["layout", "reset"]) => json!(web.reset_layout()?),
        (Method::Post, ["catalog"]) => {
            let body = body_json()?;
            let kind: web::CatalogKind = serde_json::from_value(
                body.get("kind").cloned().unwrap_or(serde_json::Value::Null),
            )
            .context("kind is mod, layout or theme")?;
            let id = text(&body, "id").context("an id is needed")?;
            let force = body.get("force").and_then(|value| value.as_bool()) == Some(true);
            web.install_official(kind, &id, force)?;
            json!({ "installed": id })
        }
        (Method::Post, ["mods", id, "create"]) => {
            let body = body_json()?;
            let template = text(&body, "template").unwrap_or_else(|| "widget".to_owned());
            web.create_mod(id, &template, text(&body, "name").as_deref())?;
            json!({ "created": id, "dir": web.root().join("mods").join(id).display().to_string() })
        }
        // Switching a mod is a route of its own, never a field of a
        // settings save (see `save_settings`). An id that is not installed
        // is a 404, not a quiet success.
        (Method::Post, ["mods", id, verb @ ("enable" | "disable")]) => {
            if !web.has_mod(id) {
                return Ok(None);
            }
            let on = *verb == "enable";
            web.set_enabled(id, on)?;
            json!({ "id": id, "enabled": on })
        }
        (Method::Delete, ["mods", id]) => {
            web.remove_mod(id)?;
            json!({ "removed": id })
        }
        (Method::Post, ["install"]) => {
            let body = body_json()?;
            let source = text(&body, "source").context("a source is needed")?;
            let source = web_install::Source::parse(&source)?;
            // A folder on the hub's disk is the CLI's business; the page
            // installs from GitHub only.
            if matches!(source, web_install::Source::Folder(_)) {
                anyhow::bail!(
                    "the page installs from GitHub; use `alc remote web install` for a folder"
                );
            }
            let bundle = web_install::fetch(&source, text(&body, "name").as_deref())?;
            let force = body.get("force").and_then(|value| value.as_bool()) == Some(true);
            let installed = web_install::install(web, &bundle, &source.label(), false, force)?;
            json!({ "mods": installed.mods, "themes": installed.themes, "layouts": installed.layouts })
        }
        (Method::Post, ["backgrounds", name]) => {
            web.save_background(name, &request.body)?;
            json!({ "saved": name })
        }
        (Method::Delete, ["backgrounds", name]) => {
            web.remove_background(name)?;
            json!({ "removed": name })
        }
        _ => return Ok(None),
    }))
}

/// The body of a permission change.
#[derive(serde::Deserialize)]
struct PermissionRequest {
    rung: String,
    /// A ticket from `alc confirm`, when the change needs one.
    #[serde(default)]
    ticket: Option<String>,
}

/// Applies one client frame. Returns false when the frame needed operator
/// rights the connection does not have, so the caller can say so once
/// rather than dropping input silently.
fn apply(session: &Session, viewer: u64, frame: ClientFrame, grade: Grade) -> bool {
    let operator = grade >= Grade::Operator;
    match frame {
        ClientFrame::Input { data } => {
            if !operator {
                return false;
            }
            if session.input(data.as_bytes()).is_err() {
                session.notify(NoticeLevel::Error, "the agent is no longer accepting input");
            }
        }
        ClientFrame::Paste { data, submit } => {
            if !operator {
                return false;
            }
            let sent = match submit {
                true => session.submit(&data),
                false => session.paste(&data),
            };
            if sent.is_err() {
                session.notify(NoticeLevel::Error, "the agent is no longer accepting input");
            }
        }
        ClientFrame::Resize { cols, rows, take } => {
            if !operator {
                return false;
            }
            let _ = session.resize_from_viewer(Some(viewer), cols, rows, take);
        }
        ClientFrame::Release => {
            if !operator {
                return false;
            }
            let _ = session.release_viewer(Some(viewer));
        }
        // `Screen` is answered by the connection itself (`read_inbound`).
        ClientFrame::Auth { .. } | ClientFrame::Pong | ClientFrame::List | ClientFrame::Screen => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn bound(bind: Bind, lan_requested: bool) -> (tempfile::TempDir, Server) {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: "operator-token-for-tests-0000".to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            bind,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, lan_requested).unwrap();
        (config, server)
    }

    #[test]
    fn a_slot_is_taken_below_the_limit_and_refused_at_it() {
        let open = AtomicUsize::new(0);
        assert!(take_slot(&open, 2));
        assert!(take_slot(&open, 2));
        assert_eq!(open.load(Ordering::Acquire), 2);
        assert!(!take_slot(&open, 2), "a third slot was taken");
        assert_eq!(
            open.load(Ordering::Acquire),
            2,
            "a refusal changed the count"
        );
        assert!(!take_slot(&AtomicUsize::new(0), 0));

        let budget = Budget::new(1);
        // (ordinary, list, closing)
        let counts = || {
            (
                budget.connections.load(Ordering::Acquire),
                budget.lists.load(Ordering::Acquire),
                budget.closing.load(Ordering::Acquire),
            )
        };
        assert!(budget.admit());
        assert!(!budget.admit(), "admitted past the limit");
        let list = Place::admitted(&budget);
        assert!(list.to_list(), "the list budget is empty");
        assert_eq!(counts(), (0, 1, 0));
        assert!(budget.admit(), "the ordinary slot was not handed over");
        let refused = Place::admitted(&budget);
        assert!(!refused.to_list(), "a second list slot was taken");
        assert_eq!(counts(), (1, 1, 0), "a refusal changed the counts");
        // Given back early, once: the slot is free, the thread counted as
        // closing until it ends.
        refused.give_back();
        refused.give_back();
        assert_eq!(counts(), (0, 1, 1));
        drop(refused);
        assert_eq!(counts(), (0, 1, 0));
        list.give_back();
        assert_eq!(counts(), (0, 0, 1));
        drop(list);
        assert_eq!(counts(), (0, 0, 0));

        // No more than `closing_max` past their place at once: the next one
        // keeps its slot until it ends.
        let budget = Budget::new(1);
        assert_eq!(budget.closing_max(), 2);
        let mut past = Vec::new();
        for _ in 0..2 {
            assert!(budget.admit());
            let place = Place::admitted(&budget);
            place.give_back();
            past.push(place);
        }
        assert!(budget.admit());
        let kept = Place::admitted(&budget);
        kept.give_back();
        assert_eq!(
            budget.connections.load(Ordering::Acquire),
            1,
            "given back past the bound"
        );
        assert_eq!(budget.closing.load(Ordering::Acquire), 2);
        assert!(!budget.admit(), "the kept slot was free");
        drop(past);
        drop(kept);
        assert_eq!(budget.connections.load(Ordering::Acquire), 0);
        assert_eq!(budget.closing.load(Ordering::Acquire), 0);
    }

    #[test]
    fn the_default_bind_stays_on_loopback() {
        let (_temp, server) = bound(Bind::Loopback, false);
        assert!(
            server.address().ip().is_loopback(),
            "bound to {}",
            server.address()
        );
    }

    /// Either switch is enough. Reaching a session from a phone on the same
    /// Wi-Fi is the shape of the request, and the token is what guards the
    /// socket either way - requiring a config edit as well was friction
    /// with no security to show for it.
    #[test]
    fn either_the_flag_or_the_setting_binds_to_the_network() {
        for (bind, flag) in [
            (Bind::Loopback, true),
            (Bind::Lan, false),
            (Bind::Lan, true),
        ] {
            let (_temp, server) = bound(bind, flag);
            assert!(
                server.address().ip().is_unspecified(),
                "bind={bind} flag={flag} stayed on {}",
                server.address()
            );
        }
    }

    #[test]
    fn the_url_carries_the_token_in_the_fragment() {
        // A fragment is never sent to a server and never lands in a proxy or
        // an access log.
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: "operator-token-for-tests-0000".to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let url = page_url(server.address().port(), &secrets.operator, false);
        assert!(url.contains("/#k="), "{url}");
        let (before, _) = url.split_once('#').unwrap();
        assert!(!before.contains(&secrets.operator), "{url}");
    }

    const OPERATOR: &str = "operator-token-for-tests-0000";

    fn parse(head: &str) -> Request {
        read_request(&mut BufReader::new(Cursor::new(head.as_bytes()))).unwrap()
    }

    /// A served hub with no sessions: enough for every route that does not
    /// need a running agent, on every platform.
    fn serving() -> (tempfile::TempDir, SocketAddr) {
        let (temp, server) = bound(Bind::Loopback, false);
        let address = server.address();
        server.serve();
        (temp, address)
    }

    struct Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Answer {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }
    }

    /// Sends one request on `stream` and reads exactly one response, by its
    /// length, so the connection can carry another.
    fn ask(stream: &mut TcpStream, head: &str) -> Answer {
        stream.write_all(head.as_bytes()).unwrap();
        let mut raw = Vec::new();
        let mut byte = [0_u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            assert_eq!(stream.read(&mut byte).unwrap(), 1, "closed mid-head");
            raw.push(byte[0]);
        }
        let text = String::from_utf8(raw).unwrap();
        let mut lines = text.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .map_or(0, |(_, value)| value.parse().unwrap());
        let mut body = vec![0_u8; length];
        stream.read_exact(&mut body).unwrap();
        Answer {
            status,
            headers,
            body,
        }
    }

    fn connect(address: SocketAddr) -> TcpStream {
        let stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        stream
    }

    fn get(address: SocketAddr, path: &str, extra: &str) -> String {
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{extra}\r\n",
            address.port()
        )
    }

    #[test]
    fn an_if_none_match_is_compared_weakly_and_accepts_a_list() {
        let tag = "\"abc\"";
        let with =
            |value: &str| parse(&format!("GET / HTTP/1.1\r\nIf-None-Match: {value}\r\n\r\n"));
        assert!(matches_tag(&with("\"abc\""), tag));
        assert!(matches_tag(&with("W/\"abc\""), tag));
        assert!(matches_tag(&with("\"x\", \"abc\""), tag));
        assert!(matches_tag(&with("*"), tag));
        assert!(!matches_tag(&with("\"abd\""), tag));
        assert!(!matches_tag(&parse("GET / HTTP/1.1\r\n\r\n"), tag));
    }

    #[test]
    fn keep_alive_is_opt_in() {
        let with = |value: &str| parse(&format!("GET / HTTP/1.1\r\nConnection: {value}\r\n\r\n"));
        assert!(wants_keep_alive(&with("keep-alive")));
        assert!(wants_keep_alive(&with("Keep-Alive")));
        assert!(!wants_keep_alive(&with("close")));
        assert!(!wants_keep_alive(&with("keep-alive, close")));
        assert!(!wants_keep_alive(&parse("GET / HTTP/1.1\r\n\r\n")));
    }

    #[test]
    fn a_polled_json_route_answers_304_when_the_page_holds_the_current_answer() {
        let (_temp, address) = serving();
        let auth = format!("Authorization: Bearer {OPERATOR}\r\nConnection: close\r\n");
        for path in ["/api/sessions", "/api/web", "/api/caps"] {
            let full = ask(&mut connect(address), &get(address, path, &auth));
            assert_eq!(full.status, 200, "{path}");
            assert!(!full.body.is_empty(), "{path}");
            let tag = full.header("etag").expect("tagged").to_owned();
            // Still kept off a browser's disk: the page keeps its own copy.
            assert_eq!(full.header("cache-control"), Some("no-store"), "{path}");

            let again = ask(
                &mut connect(address),
                &get(address, path, &format!("{auth}If-None-Match: {tag}\r\n")),
            );
            assert_eq!(again.status, 304, "{path}");
            assert!(again.body.is_empty(), "{path}");
            assert_eq!(again.header("etag"), Some(tag.as_str()), "{path}");
            assert_eq!(again.header("content-length"), None, "{path}");
            for header in [
                "x-content-type-options",
                "x-frame-options",
                "referrer-policy",
                "content-security-policy",
            ] {
                assert!(again.header(header).is_some(), "{path} lost {header}");
            }

            let stale = ask(
                &mut connect(address),
                &get(address, path, &format!("{auth}If-None-Match: \"0000\"\r\n")),
            );
            assert_eq!(stale.status, 200, "{path}");
            assert_eq!(stale.body, full.body, "{path}");
        }
        // A tag is no way around the token.
        let refused = ask(
            &mut connect(address),
            &get(
                address,
                "/api/sessions",
                "If-None-Match: *\r\nConnection: close\r\n",
            ),
        );
        assert_eq!(refused.status, 401);
    }

    /// What the page reads to say how fresh its numbers are: `x-alc-age` on
    /// every usage answer (a `304` too), and `stale=1` answering at once with
    /// whatever is kept - `null` before the first build - and whether a newer
    /// one is being built. The body of an ordinary answer is the report and
    /// nothing else, as `alc usage --json` prints it.
    ///
    /// Only the account report: the history route reads the native agent
    /// histories under the real home, which no test may read. It answers
    /// through the same `peek`, `freshness` and `respond_peeked`.
    #[test]
    fn the_usage_route_says_how_old_it_is_and_answers_stale_at_once() {
        let (temp, address) = serving();
        // Every login the report would read is an empty directory of the
        // test's own, so it reads no login of this machine and asks no
        // vendor (as `live_tests::isolate_usage`).
        let accounts = tempfile::tempdir().unwrap();
        let mut store = crate::config::Store::load(Some(temp.path().to_path_buf())).unwrap();
        for provider in store.config.providers.values_mut() {
            match provider.kind {
                crate::config::ProviderKind::Codex => {
                    let dir = accounts.path().join("codex");
                    std::fs::create_dir_all(&dir).unwrap();
                    provider.codex_home = Some(dir.to_string_lossy().into_owned());
                }
                crate::config::ProviderKind::Anthropic => {
                    let dir = accounts.path().join("claude");
                    std::fs::create_dir_all(&dir).unwrap();
                    provider.claude_config_dir = Some(dir.to_string_lossy().into_owned());
                    provider.api_key_env = None;
                }
                _ => provider.enabled = false,
            }
        }
        store.save().unwrap();

        let ask_as = |token: &str, path: &str, extra: &str| {
            ask(
                &mut connect(address),
                &get(
                    address,
                    path,
                    &format!("Authorization: Bearer {token}\r\n{extra}Connection: close\r\n"),
                ),
            )
        };
        let ask_for = |path: &str, extra: &str| ask_as(OPERATOR, path, extra);

        // Nothing built yet: nothing to give, and a build under way.
        let first = ask_for("/api/usage?stale=1", "");
        assert_eq!(first.status, 200);
        assert_eq!(first.body, b"null");
        assert_eq!(first.header("x-alc-refreshing"), Some("1"));
        assert_eq!(first.header("x-alc-age"), None);

        // The ordinary request waits for that build and says its age.
        let fresh = ask_for("/api/usage", "");
        assert_eq!(fresh.status, 200);
        let age: u64 = fresh.header("x-alc-age").unwrap().parse().unwrap();
        assert!(age < 60_000, "{age}");
        assert_eq!(fresh.header("x-alc-refreshing"), None);
        let report: serde_json::Value = serde_json::from_slice(&fresh.body).unwrap();
        let mut keys: Vec<&str> = report
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "accounts",
                "generated_at",
                "ledger",
                "resolved_by",
                "schema_version"
            ],
            "the body is the report and nothing else"
        );

        // A 304 still says how old the answer it stands for is.
        let tag = fresh.header("etag").unwrap().to_owned();
        let again = ask_for("/api/usage", &format!("If-None-Match: {tag}\r\n"));
        assert_eq!(again.status, 304);
        assert!(again.header("x-alc-age").is_some());

        // Kept and young: given at once, nothing behind it, the same body.
        let kept = ask_for("/api/usage?stale=1", "");
        assert_eq!(kept.status, 200);
        assert_eq!(kept.header("x-alc-refreshing"), Some("0"));
        assert!(kept.header("x-alc-age").is_some());
        assert_eq!(kept.body, fresh.body);

        // A viewer's stale answer is redacted like its ordinary one.
        let viewer = ask_as("viewer-token-for-tests-000000", "/api/usage?stale=1", "");
        let ordinary = ask_as("viewer-token-for-tests-000000", "/api/usage", "");
        assert_eq!(viewer.status, 200);
        assert_eq!(viewer.body, ordinary.body);

        // Without a token, refused as before.
        let anonymous = ask(
            &mut connect(address),
            &get(address, "/api/usage?stale=1", "Connection: close\r\n"),
        );
        assert_eq!(anonymous.status, 401);
    }

    /// A card the hub pushes (the agent switched model, the session was
    /// renamed) and the list the page polls must agree: the change is a new
    /// body, so a page still holding the old one is sent the new one rather
    /// than told `304` to keep it - which would put the stale model back over
    /// the pushed card until something else changed.
    #[test]
    fn a_pushed_card_change_is_a_new_list_tag_and_the_poll_carries_it() {
        use crate::launch::{LaunchSpec, SessionGuards};
        use crate::remote::pty::PtyCommand;
        use crate::remote::session::SessionSpec;
        use std::ffi::OsString;
        use std::path::PathBuf;

        /// Ends the stand-in agent however the test ends.
        struct Running(Arc<Session>);
        impl Drop for Running {
            fn drop(&mut self) {
                let _ = self.0.kill();
            }
        }

        let mut spec = LaunchSpec::for_test();
        spec.model = Some("launch-model".to_owned());
        #[cfg(windows)]
        let program = {
            spec.args = ["/d", "/c", "ping -n 60 127.0.0.1 >nul"]
                .iter()
                .map(OsString::from)
                .collect();
            PathBuf::from(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()))
        };
        #[cfg(not(windows))]
        let program = {
            spec.args = ["-c", "sleep 60"].iter().map(OsString::from).collect();
            PathBuf::from("/bin/sh")
        };
        let command = PtyCommand::agent(&program, &spec);
        let session = Running(
            Session::start(
                SessionSpec {
                    id: "codex-ETAGCARD01".to_owned(),
                    name: "codex@test".to_owned(),
                    cols: 80,
                    rows: 24,
                    scrollback_bytes: 64 * 1024,
                    permission: crate::remote::permission::PermState::unknown(),
                },
                command,
                spec,
                &std::env::temp_dir(),
                SessionGuards::none(),
                None,
            )
            .unwrap(),
        );
        let (_temp, server) = bound(Bind::Loopback, false);
        let address = server.address();
        server.registry().insert(Arc::clone(&session.0));
        server.serve();

        let auth = format!("Authorization: Bearer {OPERATOR}\r\nConnection: close\r\n");
        let list = |extra: &str| {
            ask(
                &mut connect(address),
                &get(address, "/api/sessions", &format!("{auth}{extra}")),
            )
        };
        let model_in = |answer: &Answer| -> serde_json::Value {
            let cards: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
            cards[0]["model"].clone()
        };

        let before = list("");
        assert_eq!(before.status, 200);
        assert_eq!(model_in(&before), "launch-model");
        let old_tag = before.header("etag").unwrap().to_owned();
        assert_eq!(list(&format!("If-None-Match: {old_tag}\r\n")).status, 304);

        // The change, as the screen watcher reports it: pushed to a viewer.
        let viewer = session.0.subscribe();
        assert!(session.0.observe_model(Some("pushed-model"), None));
        let pushed: Vec<serde_json::Value> = viewer
            .rx
            .try_iter()
            .filter_map(|frame| match frame.as_ref() {
                Frame::Text(text) => serde_json::from_str(text).ok(),
                _ => None,
            })
            .filter(|value: &serde_json::Value| value["t"] == "card")
            .collect();
        assert_eq!(pushed.len(), 1, "{pushed:?}");
        assert_eq!(pushed[0]["session"]["model"], "pushed-model");

        // The page's next poll still names the old tag: it must be sent the
        // new body, under a new tag, carrying what was pushed.
        let after = list(&format!("If-None-Match: {old_tag}\r\n"));
        assert_eq!(after.status, 200, "a changed card must not be a 304");
        let new_tag = after.header("etag").unwrap().to_owned();
        assert_ne!(new_tag, old_tag);
        assert_eq!(model_in(&after), "pushed-model");
        // A rename is a card change too.
        session.0.rename("renamed".to_owned());
        let renamed = list(&format!("If-None-Match: {new_tag}\r\n"));
        assert_eq!(renamed.status, 200);
        let cards: serde_json::Value = serde_json::from_slice(&renamed.body).unwrap();
        assert_eq!(cards[0]["name"], "renamed");
        assert_eq!(cards[0]["model"], "pushed-model");
        // And once nothing changes again, the new tag is a 304.
        let settled = renamed.header("etag").unwrap().to_owned();
        assert_eq!(list(&format!("If-None-Match: {settled}\r\n")).status, 304);
    }

    /// A stand-in agent that sits for a minute, as a session the tests can
    /// rename, watch and stop. Killed when dropped.
    struct TestSession(Arc<Session>);

    impl Drop for TestSession {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    fn test_session(id: &str) -> TestSession {
        use crate::launch::{LaunchSpec, SessionGuards};
        use crate::remote::pty::PtyCommand;
        use crate::remote::session::SessionSpec;
        use std::ffi::OsString;
        use std::path::PathBuf;

        let mut spec = LaunchSpec::for_test();
        spec.model = Some("launch-model".to_owned());
        #[cfg(windows)]
        let program = {
            spec.args = ["/d", "/c", "ping -n 60 127.0.0.1 >nul"]
                .iter()
                .map(OsString::from)
                .collect();
            PathBuf::from(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()))
        };
        #[cfg(not(windows))]
        let program = {
            spec.args = ["-c", "sleep 60"].iter().map(OsString::from).collect();
            PathBuf::from("/bin/sh")
        };
        let command = PtyCommand::agent(&program, &spec);
        TestSession(
            Session::start(
                SessionSpec {
                    id: id.to_owned(),
                    name: "codex@test".to_owned(),
                    cols: 80,
                    rows: 24,
                    scrollback_bytes: 64 * 1024,
                    permission: crate::remote::permission::PermState::unknown(),
                },
                command,
                spec,
                &std::env::temp_dir(),
                SessionGuards::none(),
                None,
            )
            .unwrap(),
        )
    }

    type ListClient = tungstenite::WebSocket<TcpStream>;

    fn list_socket(address: SocketAddr, token: &str) -> ListClient {
        let tcp = connect(address);
        let request = tungstenite::client::IntoClientRequest::into_client_request(format!(
            "ws://{address}/ws?list=1"
        ))
        .unwrap();
        let mut request = request;
        request.headers_mut().insert(
            "Origin",
            format!("http://{address}").parse().expect("origin header"),
        );
        let (mut client, _) = tungstenite::client(request, tcp).unwrap();
        client
            .send(Message::Text(
                format!(r#"{{"t":"auth","token":"{token}"}}"#).into(),
            ))
            .unwrap();
        client
    }

    /// The next list frame on a list socket, answering pings on the way.
    fn next_list(client: &mut ListClient) -> serde_json::Value {
        loop {
            match client.read().expect("the list socket ended") {
                Message::Text(text) => {
                    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                    if value["t"] == "sessions" {
                        return value;
                    }
                }
                Message::Close(_) => panic!("the list socket closed"),
                _ => {}
            }
        }
    }

    /// The pushed session list: a page holding the list socket is sent the
    /// whole list on connecting, and again - within a few milliseconds, with
    /// no poll - when a session is added, renamed, switched model, gains a
    /// viewer, ends or is removed. A list frame never claims a generation its
    /// cards do not show, which is what lets the page order it against a
    /// session's own `card` frame.
    #[test]
    fn the_session_list_is_pushed_on_connect_and_on_every_change() {
        let (_temp, server) = bound(Bind::Loopback, false);
        let address = server.address();
        let registry = server.registry();
        server.serve();

        let mut page = list_socket(address, OPERATOR);
        let first = next_list(&mut page);
        assert_eq!(first["sessions"], serde_json::json!([]));
        let fast = Duration::from_secs(5);
        let timed = |page: &mut ListClient| {
            let started = Instant::now();
            let frame = next_list(page);
            assert!(started.elapsed() < fast, "took {:?}", started.elapsed());
            frame
        };

        // Created.
        let session = test_session("codex-LISTPUSH01");
        registry.insert(Arc::clone(&session.0));
        let created = timed(&mut page);
        assert_eq!(created["sessions"][0]["id"], "codex-LISTPUSH01");
        assert_eq!(created["sessions"][0]["state"], "running");

        // Renamed, and a model switch: the session's own viewer gets a card
        // frame whose generation the next list frame has reached.
        let viewer = session.0.subscribe();
        let joined = timed(&mut page);
        assert_eq!(joined["sessions"][0]["viewers"], 1);
        session.0.rename("renamed".to_owned());
        let renamed = timed(&mut page);
        assert_eq!(renamed["sessions"][0]["name"], "renamed");
        assert!(session.0.observe_model(Some("pushed-model"), None));
        let switched = timed(&mut page);
        assert_eq!(switched["sessions"][0]["model"], "pushed-model");
        let cards: Vec<serde_json::Value> = viewer
            .rx
            .try_iter()
            .filter_map(|frame| match frame.as_ref() {
                Frame::Text(text) => serde_json::from_str(text).ok(),
                _ => None,
            })
            .filter(|value: &serde_json::Value| value["t"] == "card")
            .collect();
        let pushed = cards.last().expect("a card frame");
        assert_eq!(pushed["session"]["model"], "pushed-model");
        assert!(pushed["gen"].as_u64().unwrap() > 0);
        assert!(switched["gen"].as_u64() >= pushed["gen"].as_u64());
        assert!(renamed["gen"].as_u64() < pushed["gen"].as_u64());
        session.0.unsubscribe(viewer.handle.id());
        assert_eq!(timed(&mut page)["sessions"][0]["viewers"], 0);

        // Asked again with nothing changed: nothing is sent (the next frame
        // is the one the stop below causes).
        page.send(Message::Text(r#"{"t":"list"}"#.into())).unwrap();

        // A page that reconnects is sent the whole list at once.
        let mut again = list_socket(address, OPERATOR);
        let current = next_list(&mut again);
        assert_eq!(current["sessions"][0]["name"], "renamed");
        assert_eq!(current["sessions"][0]["model"], "pushed-model");

        // Ended.
        let _ = session.0.kill();
        let ended = loop {
            let frame = timed(&mut page);
            if frame["sessions"][0]["state"] == "exited" {
                break frame;
            }
        };
        assert_eq!(ended["sessions"][0]["id"], "codex-LISTPUSH01");
        // Removed (the hub reaps an ended session after it lingers).
        registry.remove("codex-LISTPUSH01");
        assert_eq!(timed(&mut page)["sessions"], serde_json::json!([]));

        // A viewer link may hold the list, as it may read /api/sessions; a
        // wrong token is closed without a word.
        let mut viewer_page = list_socket(address, "viewer-token-for-tests-000000");
        assert_eq!(
            next_list(&mut viewer_page)["sessions"],
            serde_json::json!([])
        );
        let mut stranger = list_socket(address, "not-a-token");
        loop {
            match stranger.read() {
                Ok(Message::Text(text)) => panic!("a stranger was sent {text}"),
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }

    const VIEWER: &str = "viewer-token-for-tests-000000";

    /// The next folder frame on a list socket, answering pings on the way.
    fn next_web(client: &mut ListClient) -> serde_json::Value {
        loop {
            match client.read().expect("the list socket ended") {
                Message::Text(text) => {
                    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                    if value["t"] == "web" {
                        return value;
                    }
                }
                Message::Close(_) => panic!("the list socket closed"),
                _ => {}
            }
        }
    }

    /// `GET /api/web`'s revision, as `token` is answered it.
    fn web_revision(address: SocketAddr, token: &str) -> String {
        let mut stream = connect(address);
        let answer = ask(
            &mut stream,
            &get(
                address,
                "/api/web",
                &format!("Authorization: Bearer {token}\r\nConnection: close\r\n"),
            ),
        );
        assert_eq!(answer.status, 200);
        let body: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
        body["revision"].as_str().unwrap().to_owned()
    }

    fn post_web(address: SocketAddr, token: &str, path: &str, body: &str) -> Answer {
        let mut stream = connect(address);
        ask(
            &mut stream,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://{address}\r\n\
                 Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                address.port(),
                body.len()
            ),
        )
    }

    /// The page's folder, pushed: every list socket is told the folder's
    /// revision after the first list, and again the moment a change through
    /// the hub (a settings save) or on disk (a file written by hand) moves it.
    /// Both grades get the same frame - the revision and nothing else, the
    /// revision either grade's `/api/web` answers with - so a viewer is not
    /// told anything its own snapshot does not hold.
    #[test]
    fn the_page_folder_is_pushed_to_both_grades_as_a_revision_only() {
        let (temp, server) = bound(Bind::Loopback, false);
        let address = server.address();
        server.serve();

        let mut operator = list_socket(address, OPERATOR);
        let mut viewer = list_socket(address, VIEWER);
        // Connected at once, under load the second can subscribe while the
        // first is still reading the revision; it must still be told the
        // revision itself, never an unread (empty) one first.
        let first = next_web(&mut viewer);
        assert_eq!(first, next_web(&mut operator));
        assert_eq!(
            first
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["rev", "t"]
        );
        let revision = web_revision(address, VIEWER);
        assert_eq!(first["rev"], revision);
        assert_eq!(revision, web_revision(address, OPERATOR));

        // A change through the hub: the other pages have been told before
        // the page that made it is answered.
        let started = Instant::now();
        let saved = post_web(
            address,
            OPERATOR,
            "/api/web/settings",
            r#"{"theme":"fjord"}"#,
        );
        assert_eq!(saved.status, 200);
        let saved = web_revision(address, VIEWER);
        assert_ne!(saved, first["rev"]);
        // The folder's own watch may also report the write; whichever frame
        // comes, the page ends up told the revision it would fetch.
        let until = |page: &mut ListClient, revision: &str| loop {
            let frame = next_web(page);
            if frame["rev"] == revision {
                break frame;
            }
        };
        let pushed = until(&mut viewer, &saved);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(5), "took {took:?}");
        assert_eq!(pushed, until(&mut operator, &saved));

        // A viewer's refused save changes nothing and pushes nothing new;
        // the next frame is the disk change below.
        let refused = post_web(address, VIEWER, "/api/web/settings", r#"{"theme":"paper"}"#);
        assert_eq!(refused.status, 403);

        // A change on disk, made by hand.
        let mods = temp.path().join("web/mods/by-hand");
        std::fs::create_dir_all(&mods).unwrap();
        let started = Instant::now();
        std::fs::write(mods.join("mod.css"), "body{}").unwrap();
        let written = web_revision(address, VIEWER);
        assert_ne!(written, saved);
        until(&mut viewer, &written);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(5), "took {took:?}");
    }

    /// Nothing watches the folder while no page holds a list socket: the
    /// watch starts with the first and stops with the last.
    #[test]
    fn the_folder_is_watched_only_while_a_list_socket_is_open() {
        let (_temp, server) = bound(Bind::Loopback, false);
        let address = server.address();
        let watch = server.web_watch();
        server.serve();
        assert_eq!(watch.running(), 0);
        let wait_for = |what: &str, test: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !test() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        // A plain request starts nothing.
        web_revision(address, OPERATOR);
        assert_eq!(watch.running(), 0);

        let mut page = list_socket(address, OPERATOR);
        next_web(&mut page);
        wait_for("the watch to start", &|| watch.running() == 1);
        page.close(None).unwrap();
        while page.read().is_ok() {}
        drop(page);
        wait_for("the watch to stop", &|| watch.running() == 0);
    }

    /// The open file's four-second look: an unchanged file is answered `304`
    /// with no body, a changed one in full under a new tag.
    #[test]
    fn an_open_file_unchanged_since_the_last_look_is_answered_without_a_body() {
        let (_temp, server) = bound(Bind::Loopback, false);
        let address = server.address();
        let registry = server.registry();
        server.serve();
        let session = test_session("codex-FILETAG001");
        registry.insert(Arc::clone(&session.0));
        // The test session runs in the temp folder; a file of this test's own.
        let name = format!("alc-file-tag-{}.txt", std::process::id());
        let file = std::env::temp_dir().join(&name);
        std::fs::write(&file, "one\n").unwrap();
        let look = |tag: Option<&str>| {
            let mut stream = connect(address);
            let condition = tag
                .map(|tag| format!("If-None-Match: {tag}\r\n"))
                .unwrap_or_default();
            ask(
                &mut stream,
                &get(
                    address,
                    &format!("/api/sessions/codex-FILETAG001/file?path={name}"),
                    &format!(
                        "Authorization: Bearer {OPERATOR}\r\n{condition}Connection: close\r\n"
                    ),
                ),
            )
        };
        let first = look(None);
        assert_eq!(first.status, 200);
        assert!(String::from_utf8_lossy(&first.body).contains("one"));
        let tag = first.header("etag").expect("tagged").to_owned();
        let again = look(Some(&tag));
        assert_eq!(again.status, 304);
        assert!(again.body.is_empty());
        assert_eq!(again.header("etag"), Some(tag.as_str()));

        std::fs::write(&file, "two, longer\n").unwrap();
        let changed = look(Some(&tag));
        assert_eq!(changed.status, 200);
        assert!(String::from_utf8_lossy(&changed.body).contains("two"));
        assert_ne!(changed.header("etag"), Some(tag.as_str()));
        let _ = std::fs::remove_file(&file);
    }

    /// A page holds a list socket for its whole life on top of its session
    /// socket. That socket has a budget of its own, so whatever fitted under
    /// `max_connections` before the list was pushed still fits: with room for
    /// two connections, a page with its list and one session open can still
    /// make a request. A list socket past its own budget is refused, and the
    /// page polls instead.
    #[test]
    fn a_list_socket_does_not_take_a_slot_from_requests() {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: OPERATOR.to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            max_connections: 2,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let address = server.address();
        let registry = server.registry();
        server.serve();
        let session = test_session("codex-BUDGETLIST");
        registry.insert(Arc::clone(&session.0));

        let mut page = list_socket(address, OPERATOR);
        next_list(&mut page);

        let request = tungstenite::client::IntoClientRequest::into_client_request(format!(
            "ws://{address}/ws?session=codex-BUDGETLIST"
        ));
        let mut request = request.unwrap();
        request.headers_mut().insert(
            "Origin",
            format!("http://{address}").parse().expect("origin header"),
        );
        let (mut viewer, _) = tungstenite::client(request, connect(address)).unwrap();
        viewer
            .send(Message::Text(
                format!(r#"{{"t":"auth","token":"{OPERATOR}"}}"#).into(),
            ))
            .unwrap();
        // Authenticated and attached once the session says anything.
        loop {
            match viewer.read().expect("the session socket ended") {
                Message::Text(_) | Message::Binary(_) => break,
                Message::Close(_) => panic!("the session socket closed"),
                _ => {}
            }
        }

        let answer = ask(
            &mut connect(address),
            &get(
                address,
                "/api/sessions",
                &format!("Authorization: Bearer {OPERATOR}\r\nConnection: close\r\n"),
            ),
        );
        assert_eq!(answer.status, 200);

        // A second list socket fills the list budget of two; a third is
        // refused before its handshake.
        let mut second = list_socket(address, OPERATOR);
        next_list(&mut second);
        let refused = request_raw_upgrade(address);
        assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
        // And still a request goes through.
        let answer = ask(
            &mut connect(address),
            &get(
                address,
                "/api/sessions",
                &format!("Authorization: Bearer {OPERATOR}\r\nConnection: close\r\n"),
            ),
        );
        assert_eq!(answer.status, 200);
        let _ = session.0.kill();
    }

    /// A connection's slot is free by the time its client sees it end: a
    /// client that was refused, or was answered and closed, and asks again
    /// at once is not refused for the slot it just left. The thread serving
    /// a connection is made slow to give the slot back (`Budget::linger`),
    /// as a loaded machine makes it; the peer must not see the end before.
    #[test]
    fn a_connection_that_has_ended_no_longer_holds_its_slot() {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: OPERATOR.to_owned(),
            viewer: VIEWER.to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            max_connections: 1,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let address = server.address();
        server.linger_before_release(Duration::from_millis(400));
        server.serve();
        // A request read to the end of its connection, so the client has
        // seen the server close it; the answer's first line.
        let sessions = || {
            let mut stream = connect(address);
            stream
                .write_all(
                    get(
                        address,
                        "/api/sessions",
                        &format!("Authorization: Bearer {OPERATOR}\r\nConnection: close\r\n"),
                    )
                    .as_bytes(),
                )
                .unwrap();
            let mut answer = Vec::new();
            let read = stream.read_to_end(&mut answer);
            let text = String::from_utf8_lossy(&answer);
            format!("{} {read:?}", text.lines().next().unwrap_or("(nothing)"))
        };
        let ok = |answer: String| answer.starts_with("HTTP/1.1 200 ");

        // Answered and closed, then asked again at once.
        assert!(ok(sessions()));
        let again = sessions();
        assert!(
            ok(again.clone()),
            "refused for the slot the last request left: {again}"
        );

        // The one list slot taken; a second list socket is refused, and a
        // request made the moment that refusal ends goes through.
        let mut page = list_socket(address, OPERATOR);
        next_list(&mut page);
        let refused = request_raw_upgrade(address);
        assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
        let after = sessions();
        assert!(
            ok(after.clone()),
            "refused for the refused socket's slot: {after}"
        );
    }

    /// A server with room for `max_connections` whose threads are slow to
    /// give a connection's place back (`Budget::linger`), as a loaded machine
    /// makes them: a client must not see its connection end before.
    fn lingering(max_connections: usize) -> (tempfile::TempDir, SocketAddr, Arc<Registry>) {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: OPERATOR.to_owned(),
            viewer: VIEWER.to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            max_connections,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let address = server.address();
        let registry = server.registry();
        server.linger_before_release(Duration::from_millis(400));
        server.serve();
        (config, address, registry)
    }

    /// Sends `head` on a new connection and reads the answer by its length,
    /// as a browser does, not to the end of the connection. The status line,
    /// or what went wrong instead.
    fn by_length(address: SocketAddr, head: &str) -> String {
        let mut stream = connect(address);
        if let Err(error) = stream.write_all(head.as_bytes()) {
            return format!("(write failed: {error})");
        }
        let mut raw = Vec::new();
        let mut byte = [0_u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => raw.push(byte[0]),
                other => {
                    return format!("(read {other:?} after {:?})", String::from_utf8_lossy(&raw));
                }
            }
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        let length = text
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, value)| value.trim().parse().unwrap_or(0));
        let mut body = vec![0_u8; length];
        if let Err(error) = stream.read_exact(&mut body) {
            return format!("(body: {error})");
        }
        text.lines().next().unwrap_or_default().to_owned()
    }

    /// `/api/sessions` with `token`, read by its length.
    fn asked(address: SocketAddr, token: &str) -> String {
        by_length(
            address,
            &get(
                address,
                "/api/sessions",
                &format!("Authorization: Bearer {token}\r\nConnection: close\r\n"),
            ),
        )
    }

    /// A WebSocket handshake for `path` from `origin`, sent by hand; what
    /// came back, read by its length.
    fn upgrade_by_length(address: SocketAddr, path: &str, origin: &str) -> String {
        by_length(
            address,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\n\
                 Upgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
            ),
        )
    }

    /// A session's socket, its auth frame sent with `token`.
    fn session_socket(address: SocketAddr, id: &str, token: &str) -> ListClient {
        let mut request = tungstenite::client::IntoClientRequest::into_client_request(format!(
            "ws://{address}/ws?session={id}"
        ))
        .unwrap();
        request.headers_mut().insert(
            "Origin",
            format!("http://{address}").parse().expect("origin header"),
        );
        let (mut client, _) = tungstenite::client(request, connect(address)).unwrap();
        client
            .send(Message::Text(
                format!(r#"{{"t":"auth","token":"{token}"}}"#).into(),
            ))
            .unwrap();
        client
    }

    #[test]
    fn rotating_revokes_open_session_and_list_sockets() {
        let (config, server) = bound(Bind::Loopback, false);
        let address = server.address();
        let context = server.serving();
        let session = test_session("codex-ROTATION");
        server.registry().insert(Arc::clone(&session.0));
        server.serve();
        let mut list = list_socket(address, VIEWER);
        next_list(&mut list);
        let mut page = session_socket(address, "codex-ROTATION", OPERATOR);
        assert!(matches!(page.read(), Ok(Message::Text(_))));
        let _lock = crate::remote::settings::tests::lock();
        context.guard.rotate(config.path()).unwrap();
        for mut client in [list, page] {
            loop {
                match client.read() {
                    Err(tungstenite::Error::Io(error))
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        panic!("socket remained open")
                    }
                    Err(_) | Ok(Message::Close(_)) => break,
                    Ok(_) => {}
                }
            }
        }
    }

    /// Reads until the server's closing frame, or the end of the connection:
    /// the moment the client knows the socket is over.
    fn until_closed(client: &mut ListClient) {
        loop {
            match client.read() {
                Ok(Message::Close(_)) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }

    const ANSWERED: &str = "HTTP/1.1 200 OK";

    /// A request's slot is free by the time its client has the whole answer:
    /// one read by its length, as a browser reads it, without waiting for the
    /// connection to close. Answered, or refused for its token.
    #[test]
    fn an_answer_read_by_its_length_leaves_its_slot_free() {
        let (_config, address, _) = lingering(1);
        assert_eq!(asked(address, OPERATOR), ANSWERED);
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot the last answer left"
        );
        assert!(
            asked(address, "not-a-token").starts_with("HTTP/1.1 401 "),
            "the token was not refused"
        );
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a refused request left"
        );
    }

    /// A session's socket gives its slot back before its page sees it end:
    /// closed by the page, closed by the hub when the session ends, refused
    /// for its token or for a session that does not exist, and refused at
    /// the upgrade.
    #[test]
    fn a_session_socket_that_ended_leaves_its_slot_free() {
        let (_config, address, registry) = lingering(1);
        let session = test_session("codex-PLACEBACK");
        registry.insert(Arc::clone(&session.0));
        let attached = |client: &mut ListClient| loop {
            match client.read().expect("the session socket ended") {
                Message::Text(_) | Message::Binary(_) => break,
                Message::Close(_) => panic!("the session socket closed"),
                _ => {}
            }
        };

        let mut viewer = session_socket(address, "codex-PLACEBACK", OPERATOR);
        attached(&mut viewer);
        viewer.close(None).unwrap();
        until_closed(&mut viewer);
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a socket the page closed left"
        );

        let mut stranger = session_socket(address, "codex-PLACEBACK", "not-a-token");
        until_closed(&mut stranger);
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a socket refused for its token left"
        );

        let mut unknown = session_socket(address, "codex-NOSUCHSESSION", OPERATOR);
        until_closed(&mut unknown);
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a socket for no such session left"
        );

        let refused = upgrade_by_length(
            address,
            "/ws?session=codex-PLACEBACK",
            "http://elsewhere.invalid",
        );
        assert!(refused.starts_with("HTTP/1.1 403 "), "{refused}");
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a refused upgrade left"
        );

        let mut viewer = session_socket(address, "codex-PLACEBACK", OPERATOR);
        attached(&mut viewer);
        let _ = session.0.kill();
        until_closed(&mut viewer);
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a socket the hub closed left"
        );
    }

    /// A list socket gives its place in the list budget back before its page
    /// sees it end, so the next page's list socket takes it: closed by the
    /// page, or refused for its token. One refused for the list budget gives
    /// back the ordinary slot it held while it was read.
    #[test]
    fn a_list_socket_that_ended_leaves_its_place_free() {
        let (_config, address, _) = lingering(1);

        let mut page = list_socket(address, OPERATOR);
        next_list(&mut page);
        page.close(None).unwrap();
        until_closed(&mut page);
        let mut page = list_socket(address, OPERATOR);
        next_list(&mut page);

        let refused = upgrade_by_length(address, "/ws?list=1", &format!("http://{address}"));
        assert!(refused.starts_with("HTTP/1.1 503 "), "{refused}");
        assert_eq!(
            asked(address, OPERATOR),
            ANSWERED,
            "refused for the slot a list socket refused for the list budget left"
        );

        page.close(None).unwrap();
        until_closed(&mut page);
        let mut stranger = list_socket(address, "not-a-token");
        until_closed(&mut stranger);
        let mut page = list_socket(address, OPERATOR);
        next_list(&mut page);
    }

    /// Giving a place back early leaves the thread alive while it writes the
    /// last piece, which a client that stops reading just before the end
    /// can make take up to `WRITE_STALL`. Those threads have a bound of
    /// their own: with room for one connection, clients that all stall on
    /// their last piece hold at most one thread per ordinary slot plus
    /// `closing_max`, however many of them ask (the stalled write stands in
    /// as `Budget::last_write`).
    #[test]
    fn clients_that_stall_on_the_last_piece_hold_a_bounded_number_of_threads() {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: OPERATOR.to_owned(),
            viewer: VIEWER.to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            max_connections: 1,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let address = server.address();
        let serving = server.serving();
        server.last_write_takes(Duration::from_secs(2));
        server.serve();

        let budget = &serving.budget;
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !done() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        // Each client asks once the ordinary slot is free again, so every
        // one is admitted: whether it then leaves a thread behind is the
        // bound's to decide, not the accept loop's.
        let mut clients = Vec::new();
        for _ in 0..8 {
            until("a free slot", &|| {
                budget.connections.load(Ordering::Acquire) == 0
            });
            let started = budget.threads.2.load(Ordering::Acquire);
            let client = thread::spawn(move || asked(address, OPERATOR));
            until("the client to be admitted", &|| {
                client.is_finished() || budget.threads.2.load(Ordering::Acquire) > started
            });
            clients.push(client);
        }
        let answers: Vec<String> = clients.into_iter().map(|c| c.join().unwrap()).collect();
        let answered = answers.iter().filter(|a| a.as_str() == ANSWERED).count();
        // One ordinary slot, and two past their place (`closing_max` is
        // never fewer than two).
        let bound = 3;
        let peak = serving.budget.threads.1.load(Ordering::Acquire);
        assert!(
            peak <= bound,
            "{peak} connection threads at once, past {bound}: {answers:?}"
        );
        assert!(answered >= 1, "{answers:?}");
        // Once they have ended, nothing is still counted.
        let deadline = Instant::now() + Duration::from_secs(30);
        while serving.budget.threads.0.load(Ordering::Acquire) > 0 {
            assert!(Instant::now() < deadline, "a connection thread never ended");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(serving.budget.connections.load(Ordering::Acquire), 0);
        assert_eq!(serving.budget.closing.load(Ordering::Acquire), 0);
    }

    /// A list socket's handshake, sent by hand, and what came back.
    fn request_raw_upgrade(address: SocketAddr) -> String {
        let mut stream = connect(address);
        stream
            .write_all(
                format!(
                    "GET /ws?list=1 HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\n\
                     Upgrade: websocket\r\nConnection: Upgrade\r\n\
                     Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        String::from_utf8_lossy(&answer).into_owned()
    }

    #[test]
    fn the_page_files_are_revalidated_rather_than_downloaded_again() {
        let (temp, address) = serving();
        for asset in &assets::ASSETS {
            let first = ask(
                &mut connect(address),
                &get(address, asset.path, "Connection: close\r\n"),
            );
            assert_eq!(first.status, 200, "{}", asset.path);
            assert_eq!(first.body, asset.gzipped, "{}", asset.path);
            assert_eq!(
                first.header("cache-control"),
                Some("no-cache"),
                "{}",
                asset.path
            );
            assert_eq!(first.header("content-encoding"), Some("gzip"));
            let tag = first.header("etag").unwrap().to_owned();
            let again = ask(
                &mut connect(address),
                &get(
                    address,
                    asset.path,
                    &format!("If-None-Match: {tag}\r\nConnection: close\r\n"),
                ),
            );
            assert_eq!(again.status, 304, "{}", asset.path);
            assert!(again.body.is_empty());
            assert!(again.header("content-security-policy").is_some());
        }

        // The index's tag covers its policy: a mod switched on is a new index.
        let index = |extra: &str| ask(&mut connect(address), &get(address, "/", extra));
        let before = index("Connection: close\r\n");
        let web = temp.path().join("web");
        std::fs::create_dir_all(web.join("mods/hello")).unwrap();
        std::fs::write(web.join("mods/hello/mod.js"), "alc.toast('hi');").unwrap();
        let tag = before.header("etag").unwrap();
        let after = index(&format!("If-None-Match: {tag}\r\nConnection: close\r\n"));
        assert_eq!(after.status, 200);
        assert_ne!(after.header("etag"), before.header("etag"));
        assert!(
            after
                .header("content-security-policy")
                .unwrap()
                .contains(&web::csp_hash("alc.toast('hi');"))
        );
    }

    #[test]
    fn a_connection_that_asks_is_kept_for_the_next_request() {
        let (_temp, address) = serving();
        let mut stream = connect(address);
        let keep = format!("Authorization: Bearer {OPERATOR}\r\nConnection: keep-alive\r\n");
        let first = ask(&mut stream, &get(address, "/api/sessions", &keep));
        assert_eq!(first.status, 200);
        assert_eq!(first.header("connection"), Some("keep-alive"));
        let tag = first.header("etag").unwrap().to_owned();
        let second = ask(
            &mut stream,
            &get(
                address,
                "/api/sessions",
                &format!("{keep}If-None-Match: {tag}\r\n"),
            ),
        );
        assert_eq!(second.status, 304);
        let asset = ask(
            &mut stream,
            &get(address, "/assets/app.js", "Connection: keep-alive\r\n"),
        );
        assert_eq!(asset.status, 200);
        // Asking to close is honoured, and the server then closes.
        let last = ask(
            &mut stream,
            &get(address, "/healthz", "Connection: close\r\n"),
        );
        assert_eq!(last.header("connection"), Some("close"));
        let mut byte = [0_u8; 1];
        assert_eq!(stream.read(&mut byte).unwrap_or(0), 0);
    }

    #[test]
    fn a_refusal_or_a_pipelined_request_ends_the_connection() {
        let (_temp, address) = serving();
        let mut stream = connect(address);
        let refused = ask(
            &mut stream,
            &get(address, "/api/sessions", "Connection: keep-alive\r\n"),
        );
        assert_eq!(refused.status, 401);
        assert_eq!(refused.header("connection"), Some("close"));
        let mut byte = [0_u8; 1];
        assert_eq!(stream.read(&mut byte).unwrap_or(0), 0);

        // Two requests in one write: the first is answered and the
        // connection closes rather than reading the second.
        let mut stream = connect(address);
        let one = get(address, "/healthz", "Connection: keep-alive\r\n");
        let first = ask(&mut stream, &format!("{one}{one}"));
        assert_eq!(first.status, 200);
        assert_eq!(first.header("connection"), Some("close"));
    }

    #[test]
    fn the_hub_counts_sessions_without_building_cards() {
        let registry = Registry::default();
        assert_eq!(registry.count(), 0);
        assert!(registry.sessions().is_empty());
        assert!(registry.exited_ids().is_empty());
    }

    /// A stand-in for the vendor calls: counts builds and can be slowed.
    fn counted(
        builds: &Arc<AtomicUsize>,
        delay: Duration,
        value: u32,
    ) -> impl FnOnce() -> Result<u32> + Send + 'static {
        let builds = Arc::clone(builds);
        move || {
            builds.fetch_add(1, Ordering::SeqCst);
            thread::sleep(delay);
            Ok(value)
        }
    }

    fn wait_for(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_first_report_is_waited_for_and_a_fresh_one_is_reused() {
        let cache = StaleWhileRefresh::new(Duration::from_secs(60), Duration::from_secs(300));
        let builds = Arc::new(AtomicUsize::new(0));
        assert_eq!(cache.get(counted(&builds, Duration::ZERO, 1)).unwrap(), 1);
        assert_eq!(cache.get(counted(&builds, Duration::ZERO, 2)).unwrap(), 1);
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_stale_report_is_returned_at_once_while_one_thread_rebuilds() {
        // Everything is stale at once; nothing is ever too stale to show.
        let cache = Arc::new(StaleWhileRefresh::new(
            Duration::ZERO,
            Duration::from_secs(3600),
        ));
        let builds = Arc::new(AtomicUsize::new(0));
        assert_eq!(cache.get(counted(&builds, Duration::ZERO, 1)).unwrap(), 1);

        // Several callers at once, each offering a slow rebuild: every one
        // gets the kept report without waiting, and only one rebuild runs.
        let started = Instant::now();
        let callers: Vec<_> = (0..4)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let builds = Arc::clone(&builds);
                thread::spawn(move || cache.get(counted(&builds, Duration::from_secs(2), 2)))
            })
            .collect();
        for caller in callers {
            assert_eq!(caller.join().unwrap().unwrap(), 1);
        }
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "a caller waited for the rebuild: {:?}",
            started.elapsed()
        );
        wait_for(|| builds.load(Ordering::SeqCst) == 2);
        // Once it lands, the next caller gets the new report.
        wait_for(|| cache.get(counted(&builds, Duration::ZERO, 3)).unwrap() != 1);
        // ...which, being stale at once here, started exactly one more.
        wait_for(|| builds.load(Ordering::SeqCst) == 3);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(builds.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_report_too_old_to_show_is_rebuilt_before_it_is_returned() {
        let cache = StaleWhileRefresh::new(Duration::ZERO, Duration::ZERO);
        let builds = Arc::new(AtomicUsize::new(0));
        assert_eq!(cache.get(counted(&builds, Duration::ZERO, 1)).unwrap(), 1);
        assert_eq!(cache.get(counted(&builds, Duration::ZERO, 2)).unwrap(), 2);
        assert_eq!(builds.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn callers_waiting_on_a_failed_build_share_its_error_and_the_next_tries_again() {
        let cache = Arc::new(StaleWhileRefresh::<u32>::new(
            Duration::from_secs(45),
            Duration::from_secs(60),
        ));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let slow = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || {
                cache.get(move || {
                    released.recv_timeout(Duration::from_secs(30)).unwrap();
                    anyhow::bail!("vendor down")
                })
            })
        };
        wait_for(|| cache.shared.state.lock().unwrap().building);
        // Arrives while the first build runs and waits for it: one build,
        // and its error, not a second build of its own.
        let waiter = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || cache.get(|| panic!("a second build was started")))
        };
        thread::sleep(Duration::from_millis(100));
        release.send(()).unwrap();
        assert!(slow.join().unwrap().is_err());
        let shared = waiter.join().unwrap().unwrap_err();
        assert!(shared.to_string().contains("vendor down"), "{shared}");
        // Nothing was kept: the next caller builds again.
        assert_eq!(cache.get(|| Ok(7)).unwrap(), 7);
        assert_eq!(cache.get(|| Ok(8)).unwrap(), 7);
    }

    /// A clock a test moves by hand.
    fn hand_clock() -> (Arc<Mutex<Duration>>, Clock) {
        let start = Instant::now();
        let offset = Arc::new(Mutex::new(Duration::ZERO));
        let read = Arc::clone(&offset);
        (offset, Arc::new(move || start + *read.lock().unwrap()))
    }

    /// As on `origin/main`: a report is served for a minute and never after.
    /// At 61 s the caller waits for the rebuild and is given the new report -
    /// or, when the rebuild fails, its error, not the old report.
    #[test]
    fn a_report_past_a_minute_is_never_served_and_a_failed_rebuild_is_an_error() {
        let (offset, clock) = hand_clock();
        let cache = StaleWhileRefresh::with_clock(USAGE_REFRESH_AHEAD, USAGE_TTL, clock);
        assert_eq!(USAGE_TTL, Duration::from_secs(60));
        assert!(USAGE_REFRESH_AHEAD < USAGE_TTL);
        assert_eq!(cache.get(|| Ok(1)).unwrap(), 1);
        *offset.lock().unwrap() = Duration::from_secs(30);
        assert_eq!(cache.get(|| panic!("rebuilt a fresh report")).unwrap(), 1);

        *offset.lock().unwrap() = Duration::from_secs(61);
        assert_eq!(cache.get(|| Ok(2)).unwrap(), 2, "the rebuilt value");

        *offset.lock().unwrap() = Duration::from_secs(122);
        let failed = cache.get(|| anyhow::bail!("vendor down")).unwrap_err();
        assert!(failed.to_string().contains("vendor down"));
        // And still nothing older than a minute is served after it.
        assert_eq!(cache.get(|| Ok(3)).unwrap(), 3);
    }

    /// `peek` (the page's `stale=1`, coming back to a tab that was hidden):
    /// whatever is kept, however old, with its age, at once - and one build
    /// behind it when the value is past the refresh-ahead mark, which a
    /// caller of `get` then waits for instead of starting its own.
    #[test]
    fn a_peek_answers_at_once_however_old_and_starts_one_build_behind_it() {
        let (offset, clock) = hand_clock();
        let cache = Arc::new(StaleWhileRefresh::with_clock(
            USAGE_REFRESH_AHEAD,
            USAGE_TTL,
            clock,
        ));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let gated = |value: u32| {
            let gate = Arc::clone(&gate);
            move || {
                gate.lock().unwrap().recv().unwrap();
                Ok(value)
            }
        };

        // Nothing kept: nothing to give, a build started, and said so.
        let first = cache.peek(gated(1)).unwrap();
        assert!(first.kept.is_none());
        assert!(first.refreshing);
        // A second peek while it runs starts nothing.
        let again = cache.peek(|| panic!("a second build")).unwrap();
        assert!(again.kept.is_none() && again.refreshing);
        // A caller of `get` waits for that build rather than starting one.
        let waiter = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || cache.get_aged(|| panic!("a build of its own")))
        };
        thread::sleep(Duration::from_millis(50));
        release.send(()).unwrap();
        let (value, age) = waiter.join().unwrap().unwrap();
        assert_eq!((value, age), (1, Duration::ZERO));

        // Young: given as it is, nothing built.
        *offset.lock().unwrap() = Duration::from_secs(10);
        let young = cache.peek(|| panic!("rebuilt a young value")).unwrap();
        assert_eq!(young.kept, Some((1, Duration::from_secs(10))));
        assert!(!young.refreshing);

        // Long expired - the tab was hidden for five minutes: still given at
        // once with its true age, never by `get`, and one build behind it.
        *offset.lock().unwrap() = Duration::from_secs(300);
        let old = cache.peek(gated(2)).unwrap();
        assert_eq!(old.kept, Some((1, Duration::from_secs(300))));
        assert!(old.refreshing);
        let waiter = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || cache.get_aged(|| panic!("a build of its own")))
        };
        thread::sleep(Duration::from_millis(50));
        release.send(()).unwrap();
        assert_eq!(waiter.join().unwrap().unwrap(), (2, Duration::ZERO));
        assert_eq!(cache.shared.state.lock().unwrap().builds, 2);
    }

    /// `get` says how old what it gives is.
    #[test]
    fn get_gives_the_age_of_what_it_serves() {
        let (offset, clock) = hand_clock();
        let cache = StaleWhileRefresh::with_clock(USAGE_REFRESH_AHEAD, USAGE_TTL, clock);
        assert_eq!(cache.get_aged(|| Ok(1)).unwrap(), (1, Duration::ZERO));
        *offset.lock().unwrap() = Duration::from_secs(30);
        assert_eq!(
            cache.get_aged(|| panic!("rebuilt")).unwrap(),
            (1, Duration::from_secs(30))
        );
    }

    /// The history's entries are kept on the same terms.
    #[test]
    fn a_history_past_a_minute_is_rebuilt_and_a_failed_rebuild_is_an_error() {
        let (offset, clock) = hand_clock();
        let cache = HistoryCache::with_clock(std::path::Path::new("."), clock);
        let built = |marker: u64| {
            move |days: u32, _zone: String| {
                let mut history = a_history(days);
                history.generated_at = marker;
                Ok::<_, anyhow::Error>(history)
            }
        };
        assert_eq!(
            cache.history_with(7, "UTC", built(1)).unwrap().generated_at,
            1
        );
        *offset.lock().unwrap() = Duration::from_secs(59);
        // In the last quarter: served at once, and one rebuild started behind.
        assert_eq!(
            cache.history_with(7, "UTC", built(2)).unwrap().generated_at,
            1
        );
        wait_for(|| {
            cache
                .history_with(7, "UTC", |_, _| panic!("a second rebuild"))
                .unwrap()
                .generated_at
                == 2
        });
        *offset.lock().unwrap() = Duration::from_secs(59 + 61);
        assert_eq!(
            cache.history_with(7, "UTC", built(3)).unwrap().generated_at,
            3
        );
        *offset.lock().unwrap() = Duration::from_secs(59 + 61 + 61);
        assert!(
            cache
                .history_with(7, "UTC", |_, _| anyhow::bail!("unreadable"))
                .is_err()
        );
    }

    #[test]
    fn a_panicking_build_does_not_leave_callers_waiting() {
        let cache = Arc::new(StaleWhileRefresh::<u32>::new(
            Duration::from_secs(60),
            Duration::from_secs(300),
        ));
        let panicked = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || cache.get(|| panic!("build panicked")))
        };
        assert!(panicked.join().is_err());
        assert_eq!(cache.get(|| Ok(5)).unwrap(), 5);
    }

    fn a_history(days: u32) -> crate::usage::history::History {
        use crate::usage::history::{History, Totals};
        History {
            days,
            timezone: "UTC".to_owned(),
            generated_at: 0,
            daily: Vec::new(),
            hours: Vec::new(),
            providers: Vec::new(),
            agents: Vec::new(),
            models: Vec::new(),
            totals: Totals {
                tokens: 0,
                uncached: 0,
                cache_read: 0,
                cache_write: 0,
                output: 0,
                usd: 0.0,
                usd_exact: true,
                records: 0,
                sessions: 0,
                active_days: 0,
            },
            pricing_snapshot: String::new(),
            warnings: Vec::new(),
        }
    }

    /// One range being read does not hold up another: the 90-day history
    /// is still building when the 7-day one is asked for and answered.
    #[test]
    fn a_slow_history_build_does_not_hold_up_another_range() {
        let cache = Arc::new(HistoryCache::new(std::path::Path::new(".")));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let slow = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || {
                cache.history_with(90, "UTC", move |days, _| {
                    released.recv_timeout(Duration::from_secs(30)).unwrap();
                    Ok(a_history(days))
                })
            })
        };
        thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        let quick = cache
            .history_with(7, "UTC", |days, _| Ok(a_history(days)))
            .unwrap();
        assert_eq!(quick.days, 7);
        assert!(started.elapsed() < Duration::from_secs(5));
        release.send(()).unwrap();
        assert_eq!(slow.join().unwrap().unwrap().days, 90);
        // Kept: asked again, nothing is built.
        let again = cache
            .history_with(90, "UTC", |_, _| panic!("rebuilt a fresh history"))
            .unwrap();
        assert_eq!(again.days, 90);
    }

    /// A session stand-in for `drive`: records what it was asked to apply.
    #[derive(Default)]
    struct Fake {
        applied: Mutex<Vec<String>>,
        lagging: std::sync::atomic::AtomicBool,
        refuse: bool,
    }

    impl Attached for Fake {
        fn apply(&self, frame: ClientFrame) -> bool {
            self.applied.lock().unwrap().push(format!("{frame:?}"));
            !self.refuse
        }
        fn take_lagging(&self) -> bool {
            self.lagging.swap(false, Ordering::AcqRel)
        }
        fn screen(&self) -> Vec<u8> {
            b"SCREEN".to_vec()
        }
    }

    type Client = tungstenite::WebSocket<TcpStream>;

    struct Socket {
        client: Client,
        output: std::sync::mpsc::SyncSender<Arc<Frame>>,
        driven: thread::JoinHandle<Pumped>,
        fake: Arc<Fake>,
    }

    /// A real WebSocket on loopback, its server half run by `drive`.
    /// `early` frames are sent before the server hands over, as the page's
    /// first frames can arrive in the same packet as its auth frame.
    fn socket(pace: Pace, fake: Fake, early: &[&str]) -> Socket {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let fake = Arc::new(fake);
        let (output, rx) = std::sync::mpsc::sync_channel::<Arc<Frame>>(64);
        let (accepted, handed) = std::sync::mpsc::channel::<()>();
        let served = Arc::clone(&fake);
        let driven = thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(WsStream::direct(tcp)).unwrap();
            // The auth frame, read directly as `serve_websocket` does.
            let _ = socket.read().unwrap();
            accepted.send(()).unwrap();
            drive(socket, rx, &*served, pace, &|| {})
        });
        let tcp = TcpStream::connect(address).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let (mut client, _) = tungstenite::client(format!("ws://{address}/ws"), tcp).unwrap();
        client
            .send(Message::Text(r#"{"t":"auth","token":"x"}"#.into()))
            .unwrap();
        for frame in early {
            client.send(Message::Text((*frame).into())).unwrap();
        }
        handed.recv().unwrap();
        Socket {
            client,
            output,
            driven,
            fake,
        }
    }

    const QUIET: Pace = Pace {
        ping_every: Duration::from_secs(60),
        pong_deadline: Duration::from_secs(120),
        write_stall: Duration::from_secs(120),
    };

    #[test]
    fn output_reaches_the_page_as_it_is_produced_and_an_idle_socket_sleeps() {
        let mut socket = socket(QUIET, Fake::default(), &[]);
        // Idle: with a 40 ms tick this second would be 25 wake-ups.
        thread::sleep(Duration::from_secs(1));
        let sent = Instant::now();
        socket
            .output
            .send(Arc::new(Frame::Binary(b"output".to_vec())))
            .unwrap();
        match socket.client.read().unwrap() {
            Message::Binary(bytes) => assert_eq!(&bytes[..], b"output"),
            other => panic!("expected output, got {other:?}"),
        }
        let delay = sent.elapsed();
        socket.client.close(None).unwrap();
        while socket.client.read().is_ok() {}
        let pumped = socket.driven.join().unwrap();
        // One wake for the output, one for the close, perhaps one more for
        // the close's bytes arriving apart from the socket ending.
        assert!(pumped.wakes <= 4, "woke {} times", pumped.wakes);
        assert!(delay < Duration::from_secs(2), "output took {delay:?}");
    }

    #[test]
    fn frames_sent_with_the_auth_frame_are_applied_and_a_viewer_is_told_it_cannot_type() {
        let fake = Fake {
            refuse: true,
            ..Fake::default()
        };
        let mut socket = socket(QUIET, fake, &[r#"{"t":"input","data":"early"}"#]);
        socket
            .client
            .send(Message::Text(r#"{"t":"input","data":"later"}"#.into()))
            .unwrap();
        for _ in 0..2 {
            match socket.client.read().unwrap() {
                Message::Text(text) => assert!(text.contains("can watch but not type"), "{text}"),
                other => panic!("expected a notice, got {other:?}"),
            }
        }
        let applied = socket.fake.applied.lock().unwrap().clone();
        assert_eq!(applied.len(), 2, "{applied:?}");
        assert!(applied[0].contains("early") && applied[1].contains("later"));
        socket.client.close(None).unwrap();
        while socket.client.read().is_ok() {}
        socket.driven.join().unwrap();
    }

    #[test]
    fn the_keepalive_still_pings_and_a_silent_page_is_dropped() {
        let pace = Pace {
            ping_every: Duration::from_millis(100),
            pong_deadline: Duration::from_millis(600),
            write_stall: Duration::from_secs(120),
        };
        let mut socket = socket(pace, Fake::default(), &[]);
        match socket.client.read().unwrap() {
            Message::Text(text) => assert_eq!(text.as_str(), r#"{"t":"ping"}"#),
            other => panic!("expected a ping, got {other:?}"),
        }
        // The page never answers; the server gives up on it.
        let started = Instant::now();
        let pumped = socket.driven.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        // Woken by the keepalive clock, not by a short tick.
        assert!(pumped.wakes < 20, "woke {} times", pumped.wakes);
    }

    /// A page that stops reading cannot hold its viewer's thread, and with
    /// it the connection slot, for ever: the write that cannot proceed gives
    /// up, and `drive` returns so the viewer is let go. The output queue
    /// feeding it never blocks the session (`fanout`), so the session and
    /// every other viewer carry on meanwhile.
    #[test]
    fn a_page_that_stops_reading_is_let_go_once_a_write_stalls() {
        let pace = Pace {
            ping_every: Duration::from_secs(60),
            pong_deadline: Duration::from_secs(120),
            write_stall: Duration::from_millis(500),
        };
        // The client half never reads again.
        let socket = socket(pace, Fake::default(), &[]);
        let output = socket.output.clone();
        let flooding = thread::spawn(move || {
            let big = Arc::new(Frame::Binary(vec![b'x'; 256 * 1024]));
            // Until `drive` stops taking output; bounded so a regression
            // fails the test rather than hanging it.
            for _ in 0..4096 {
                if output.send(Arc::clone(&big)).is_err() {
                    return;
                }
            }
        });
        let started = Instant::now();
        let (done, finished) = std::sync::mpsc::channel();
        let driven = socket.driven;
        thread::spawn(move || {
            let _ = done.send(driven.join());
        });
        let joined = finished.recv_timeout(Duration::from_secs(60));
        assert!(
            joined.is_ok(),
            "drive was still writing to a page that stopped reading after {:?}",
            started.elapsed()
        );
        drop(socket.client);
        drop(socket.output);
        // The forwarder ends with `drive`, so the flood's sends fail.
        let _ = flooding.join();
    }

    #[test]
    fn a_session_that_ends_closes_the_socket_with_a_close_frame() {
        let mut socket = socket(QUIET, Fake::default(), &[]);
        socket
            .output
            .send(Arc::new(Frame::Text("last".to_owned())))
            .unwrap();
        socket.output.send(Arc::new(Frame::Close)).unwrap();
        assert!(
            matches!(socket.client.read().unwrap(), Message::Text(text) if text.as_str() == "last")
        );
        assert!(matches!(socket.client.read().unwrap(), Message::Close(_)));
        socket.driven.join().unwrap();
    }

    #[test]
    fn a_viewer_that_fell_behind_is_sent_its_screen() {
        let mut socket = socket(QUIET, Fake::default(), &[]);
        socket.fake.lagging.store(true, Ordering::Release);
        socket
            .output
            .send(Arc::new(Frame::Binary(b"delta".to_vec())))
            .unwrap();
        assert!(
            matches!(socket.client.read().unwrap(), Message::Binary(bytes) if &bytes[..] == b"delta")
        );
        assert!(
            matches!(socket.client.read().unwrap(), Message::Binary(bytes) if &bytes[..] == b"SCREEN")
        );
        assert!(
            matches!(socket.client.read().unwrap(), Message::Text(text) if text.contains("fell behind"))
        );
        socket.client.close(None).unwrap();
        while socket.client.read().is_ok() {}
        socket.driven.join().unwrap();
    }

    /// A page whose terminal fell behind asks for its screen: it comes after
    /// the output already queued, without the hub's "fell behind" notice,
    /// and the request is not handed to the session as input.
    #[test]
    fn a_page_that_asks_for_its_screen_is_sent_it_after_what_was_queued() {
        let mut socket = socket(QUIET, Fake::default(), &[]);
        socket
            .output
            .send(Arc::new(Frame::Binary(b"delta".to_vec())))
            .unwrap();
        assert!(
            matches!(socket.client.read().unwrap(), Message::Binary(bytes) if &bytes[..] == b"delta")
        );
        socket
            .client
            .send(Message::Text(r#"{"t":"screen"}"#.into()))
            .unwrap();
        assert!(
            matches!(socket.client.read().unwrap(), Message::Binary(bytes) if &bytes[..] == b"SCREEN")
        );
        socket
            .output
            .send(Arc::new(Frame::Text("after".to_owned())))
            .unwrap();
        // The next thing is the next output: no notice came with the screen.
        assert!(
            matches!(socket.client.read().unwrap(), Message::Text(text) if text.as_str() == "after")
        );
        assert!(socket.fake.applied.lock().unwrap().is_empty());
        socket.client.close(None).unwrap();
        while socket.client.read().is_ok() {}
        socket.driven.join().unwrap();
    }

    /// The reader thread ends on both the ways `drive` relies on: at once
    /// when the page closes its side, and within one read timeout once told
    /// to stop when the page has gone silent instead.
    #[test]
    fn the_reader_thread_ends_when_the_page_closes_or_once_told_to_stop() {
        let pair = || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (server, _) = listener.accept().unwrap();
            (client, server)
        };
        let run = |server: TcpStream, stop: Arc<std::sync::atomic::AtomicBool>| {
            let (wake, wakes) = std::sync::mpsc::sync_channel::<Wake>(4);
            let (done, finished) = std::sync::mpsc::channel();
            thread::spawn(move || {
                read_socket(&server, &wake, &stop);
                let _ = done.send(());
            });
            (wakes, finished)
        };

        let (client, server) = pair();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (wakes, finished) = run(server, Arc::clone(&stop));
        (&client).write_all(b"hi").unwrap();
        assert!(matches!(wakes.recv().unwrap(), Wake::Inbound(bytes) if bytes == b"hi"));
        drop(client);
        assert!(matches!(wakes.recv().unwrap(), Wake::InboundEnded));
        finished.recv_timeout(Duration::from_secs(5)).unwrap();

        let (_silent, server) = pair();
        server
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_wakes, finished) = run(server, Arc::clone(&stop));
        thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::Release);
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

/// The tests that put a real agent behind the server.
///
/// Unix only, because the fixture spawns `/bin/sh` under a pty. What they
/// cover beyond that - the `Host` and `Origin` rules, token grades, the
/// static-asset allowlist - is also covered by the pure tests in
/// `request.rs`, which do run everywhere; these add the integration over an
/// actual session on top.
#[cfg(all(test, unix))]
mod live_tests {
    use super::*;
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader};
    use std::path::Path;

    use crate::launch::{LaunchSpec, SessionGuards};
    use crate::remote::pty::PtyCommand;
    use crate::remote::session::SessionSpec;

    struct Harness {
        /// Held so the temp config directory outlives the server.
        _config: tempfile::TempDir,
        address: SocketAddr,
        operator: String,
        viewer: String,
        session: Arc<Session>,
    }

    /// A server in front of a real pty running `sh`, so every test exercises
    /// the same path a session does rather than a stand-in.
    fn harness() -> Harness {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: "operator-token-for-tests-0000".to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let address = server.address();

        let mut spec = LaunchSpec::for_test();
        spec.args = vec![OsString::from("-c"), OsString::from("sleep 30")];
        let session = Session::start(
            SessionSpec {
                id: "codex-TESTTESTTE".to_owned(),
                name: "codex@test".to_owned(),
                cols: 80,
                rows: 24,
                scrollback_bytes: 64 * 1024,
                permission: crate::remote::permission::PermState::unknown(),
            },
            PtyCommand::agent(Path::new("/bin/sh"), &spec),
            spec,
            Path::new("/"),
            SessionGuards::none(),
            None,
        )
        .unwrap();

        server.registry().insert(Arc::clone(&session));
        server.serve();
        Harness {
            _config: config,
            address,
            operator: secrets.operator,
            viewer: secrets.viewer,
            session,
        }
    }

    /// Points every login the usage report would read at an empty
    /// directory of the test's own, so the report never reads the machine's
    /// Codex or Claude login, nor asks a vendor about one. The hub reads
    /// no `CODEX_HOME` (`Env::hub_safe`), so the profiles pin their account
    /// directories instead; agy's profile is off, as alc never reads its login.
    fn isolate_usage(harness: &Harness) -> tempfile::TempDir {
        let accounts = tempfile::tempdir().unwrap();
        let codex_home = accounts.path().join("codex");
        let claude_dir = accounts.path().join("claude");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::create_dir_all(&claude_dir).unwrap();

        let mut store =
            crate::config::Store::load(Some(harness._config.path().to_path_buf())).unwrap();
        for provider in store.config.providers.values_mut() {
            match provider.kind {
                crate::config::ProviderKind::Codex => {
                    provider.codex_home = Some(codex_home.to_string_lossy().into_owned());
                }
                crate::config::ProviderKind::Anthropic => {
                    provider.claude_config_dir = Some(claude_dir.to_string_lossy().into_owned());
                    provider.api_key_env = None;
                }
                // An API key read from the environment would be asked
                // about at the vendor.
                _ => provider.enabled = false,
            }
        }
        store.save().unwrap();
        accounts
    }

    /// Sends a raw request and returns the whole response.
    fn request(address: SocketAddr, head: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        let mut response = String::new();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            response.push_str(&line);
            line.clear();
        }
        response
    }

    fn status(response: &str) -> &str {
        response.lines().next().unwrap_or_default()
    }

    #[test]
    fn the_registry_names_exited_sessions_without_building_cards() {
        let harness = harness();
        let registry = Registry::default();
        registry.insert(Arc::clone(&harness.session));
        assert_eq!(registry.count(), 1);
        assert_eq!(registry.sessions().len(), 1);
        assert!(registry.exited_ids().is_empty());
        let _ = harness.session.kill();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !harness.session.has_exited() {
            assert!(Instant::now() < deadline, "the session did not exit");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(registry.exited_ids(), vec!["codex-TESTTESTTE".to_owned()]);
        assert_eq!(registry.count(), 1, "naming it does not remove it");
    }

    #[test]
    fn a_json_route_without_a_token_is_refused() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                harness.address.port()
            ),
        );
        assert!(status(&response).contains("401"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_foreign_host_header_is_refused_even_with_a_valid_token() {
        // The DNS-rebinding case: evil.com can be made to resolve to
        // 127.0.0.1, so the address the request arrived on proves nothing.
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: evil.com:{}\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.address.port(),
                harness.operator
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_host_header_without_the_port_is_refused() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.operator
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn the_usage_route_needs_a_token_and_answers_both_grades() {
        let harness = harness();
        let _accounts = isolate_usage(&harness);
        let ask = |token: Option<&str>| {
            let authorization = match token {
                Some(token) => format!("Authorization: Bearer {token}\r\n"),
                None => String::new(),
            };
            request(
                harness.address,
                &format!(
                    "GET /api/usage HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                     {authorization}Connection: close\r\n\r\n",
                    harness.address.port()
                ),
            )
        };

        let anonymous = ask(None);
        assert!(status(&anonymous).contains("401"), "{anonymous}");

        // A viewer must get an answer rather than a refusal: the page forgets
        // its token on any 401 or 403, so refusing here would log it out.
        for token in [&harness.operator, &harness.viewer] {
            let response = ask(Some(token));
            assert!(status(&response).contains("200"), "{response}");
            assert!(response.contains("\"accounts\""), "{response}");
            assert!(!response.contains(&harness.operator), "{response}");
            assert!(!response.contains(&harness.viewer), "{response}");
        }

        // A link handed out to watch a terminal must not also hand over the
        // operator's home directory - which is their account name.
        let viewer = ask(Some(&harness.viewer));
        let body = viewer.split("\r\n\r\n").nth(1).unwrap_or_default();
        for home in ["/Users/", "/home/", "/var/folders/"] {
            assert!(
                !body.contains(home),
                "a viewer was told a filesystem path: {body}"
            );
        }
        let _ = harness.session.kill();
    }

    #[test]
    fn the_web_routes_serve_mods_under_their_hashes_and_guard_saves() {
        let harness = harness();
        let web = harness._config.path().join("web");
        std::fs::create_dir_all(web.join("mods/hello")).unwrap();
        std::fs::write(web.join("mods/hello/mod.js"), "alc.toast('hi');").unwrap();
        std::fs::write(web.join("mods/hello/mod.css"), "body{}").unwrap();
        let port = harness.address.port();
        let get = |token: Option<&str>, path: &str| {
            let authorization = token
                .map(|token| format!("Authorization: Bearer {token}\r\n"))
                .unwrap_or_default();
            request(
                harness.address,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     {authorization}Connection: close\r\n\r\n"
                ),
            )
        };
        let post = |token: &str, body: &str| {
            request(
                harness.address,
                &format!(
                    "POST /api/web/settings HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };

        // The index names the enabled script's hash; nothing else does.
        let index = get(None, "/");
        let hash = web::csp_hash("alc.toast('hi');");
        assert!(index.contains(&hash), "{index}");
        let other = get(None, "/assets/app.js");
        assert!(!other.contains(&hash));

        // Bound to a token, both grades; only the operator learns the folder.
        assert!(status(&get(None, "/api/web")).contains("401"));
        let operator = get(Some(&harness.operator), "/api/web");
        assert!(operator.contains("\"hello\""), "{operator}");
        assert!(operator.contains(&*web.to_string_lossy()), "{operator}");
        let viewer = get(Some(&harness.viewer), "/api/web");
        assert!(status(&viewer).contains("200"), "{viewer}");
        assert!(viewer.contains("\"grade\":\"viewer\""), "{viewer}");
        assert!(operator.contains("\"grade\":\"operator\""), "{operator}");
        assert!(!viewer.contains(&*web.to_string_lossy()), "{viewer}");

        let script = get(Some(&harness.viewer), "/api/web/mods/hello/mod.js");
        assert!(script.ends_with("alc.toast('hi');"), "{script}");
        // Refused one way or another - the request parser or the id check.
        let escape = get(Some(&harness.operator), "/api/web/mods/..%2F..%2Fx/mod.js");
        assert!(!status(&escape).contains("200"), "{escape}");
        assert!(
            status(&get(
                Some(&harness.operator),
                "/api/web/mods/hello/mod.json"
            ))
            .contains("404")
        );

        // A viewer cannot save; an operator's save is clamped and kept.
        assert!(status(&post(&harness.viewer, r#"{"theme":"dark"}"#)).contains("403"));
        let saved = post(
            &harness.operator,
            r#"{"theme":"fjord","disabledMods":["hello"]}"#,
        );
        assert!(status(&saved).contains("200"), "{saved}");
        // A save does not switch mods; the mod's own route does.
        assert!(saved.contains("\"disabledMods\":[]"), "{saved}");
        let off = request(
            harness.address,
            &format!(
                "POST /api/web/mods/hello/disable HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                 Authorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                harness.operator
            ),
        );
        assert!(status(&off).contains("200"), "{off}");
        assert!(status(&post(&harness.operator, "not json")).contains("400"));

        // Turned off, the script is neither hashed nor served.
        let index = get(None, "/");
        assert!(!index.contains(&hash), "{index}");
        assert!(
            status(&get(Some(&harness.operator), "/api/web/mods/hello/mod.js")).contains("404")
        );
        let _ = harness.session.kill();
    }

    #[test]
    fn the_file_routes_answer_an_operator_and_refuse_a_viewer() {
        let harness = harness();
        let id = harness.session.id().to_owned();
        let ask = |token: &str, route: &str| {
            request(
                harness.address,
                &format!(
                    "GET /api/sessions/{id}/{route} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                     Authorization: Bearer {token}\r\nConnection: close\r\n\r\n",
                    harness.address.port()
                ),
            )
        };

        let listing = ask(&harness.operator, "files?path=");
        assert!(status(&listing).contains("200"), "{listing}");
        assert!(listing.contains("\"entries\""), "{listing}");

        let escape = ask(&harness.operator, "file?path=..%2F..%2Fetc%2Fpasswd");
        assert!(status(&escape).contains("404"), "{escape}");
        assert!(!escape.contains("root:"), "{escape}");

        for route in ["files?path=", "file?path=x"] {
            let refused = ask(&harness.viewer, route);
            assert!(status(&refused).contains("403"), "{refused}");
        }
        let _ = harness.session.kill();
    }

    #[test]
    fn the_page_and_its_assets_load_without_a_token() {
        // The page has to run before it can read the token out of the URL
        // fragment, so the static files cannot require one.
        let harness = harness();
        for path in ["/", "/assets/app.js", "/assets/xterm.js"] {
            let response = request(
                harness.address,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                    harness.address.port()
                ),
            );
            assert!(status(&response).contains("200"), "{path}: {response}");
            assert!(
                response.contains("content-encoding: gzip"),
                "{path} was not compressed"
            );
        }
        let _ = harness.session.kill();
    }

    #[test]
    fn a_session_listing_names_the_session_and_never_the_token() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.address.port(),
                harness.operator
            ),
        );
        assert!(status(&response).contains("200"), "{response}");
        assert!(response.contains("codex-TESTTESTTE"), "{response}");
        assert!(
            !response.contains(&harness.operator) && !response.contains(&harness.viewer),
            "a response echoed a token"
        );
        let _ = harness.session.kill();
    }

    #[test]
    fn a_page_takes_a_plain_sessions_size_only_when_asked_and_gives_it_back() {
        let harness = harness();
        let session = &harness.session;
        // A plain resize from a page is ignored: the terminal owns the size.
        session.resize_from_viewer(Some(7), 132, 40, false).unwrap();
        assert_eq!((session.card().cols, session.card().rows), (80, 24));
        assert!(!session.card().fitted);
        // Asked to take it, the page holds it.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (132, 40, true));
        // Another viewer letting go does not release this one's hold.
        session.release_viewer(Some(8)).unwrap();
        assert!(session.card().fitted);
        // Letting go hands back the terminal's size.
        session.release_viewer(Some(7)).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (80, 24, false));
        // A terminal resize takes it back from a page that holds it.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        session.resize_from_terminal(100, 30).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (100, 30, false));
        session.release_viewer(Some(7)).unwrap();
        assert_eq!((session.card().cols, session.card().rows), (100, 30));
        // Nor can that page move it again without asking: it lost the size.
        session.resize_from_viewer(Some(7), 132, 40, false).unwrap();
        assert_eq!((session.card().cols, session.card().rows), (100, 30));
        // Retaken, the holder's own resizes move it without asking again,
        // and another page's do not.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        session.resize_from_viewer(Some(7), 120, 36, false).unwrap();
        session.resize_from_viewer(Some(8), 90, 20, false).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (120, 36, true));
        // A plain page going away hands the size back, as letting go does.
        session.viewer_left(8).unwrap();
        assert!(session.card().fitted);
        session.viewer_left(7).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (100, 30, false));
    }

    #[test]
    fn the_studio_routes_write_for_an_operator_only() {
        let harness = harness();
        let port = harness.address.port();
        let send = |method: &str, token: &str, path: &str, body: &str| {
            request(
                harness.address,
                &format!(
                    "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };
        let install = r#"{"kind":"mod","id":"clock"}"#;
        assert!(
            status(&send("POST", &harness.viewer, "/api/web/catalog", install)).contains("403")
        );
        assert!(
            status(&send(
                "POST",
                &harness.operator,
                "/api/web/catalog",
                install
            ))
            .contains("200")
        );
        let web = harness._config.path().join("web");
        assert!(web.join("mods/clock/mod.js").is_file());

        let package = r#"{"name":"P","mods":["clock"]}"#;
        assert!(
            status(&send(
                "POST",
                &harness.operator,
                "/api/web/layouts/p",
                package
            ))
            .contains("200")
        );
        assert!(web.join("layouts/p.json").is_file());
        let applied = send("POST", &harness.operator, "/api/web/layouts/p/apply", "{}");
        assert!(status(&applied).contains("200"), "{applied}");
        assert!(applied.contains("\"activeLayout\":\"p\""), "{applied}");
        // The 2.8 route still answers.
        let again = send("POST", &harness.operator, "/api/web/packages/p/apply", "{}");
        assert!(status(&again).contains("200"), "{again}");
        assert!(
            status(&send("POST", &harness.viewer, "/api/web/layout/reset", "")).contains("403")
        );
        let reset = send("POST", &harness.operator, "/api/web/layout/reset", "");
        assert!(status(&reset).contains("200"), "{reset}");
        assert!(reset.contains("\"activeLayout\":null"), "{reset}");
        let snapshot = send("GET", &harness.viewer, "/api/web", "");
        assert!(
            snapshot.contains("\"legacy\":false,\"mods\":[\"clock\"],\"name\":\"P\""),
            "{snapshot}"
        );
        let bad = send(
            "POST",
            &harness.operator,
            "/api/web/layouts/..%2Fx",
            package,
        );
        assert!(status(&bad).contains("400"), "{bad}");
        assert!(status(&send("DELETE", &harness.viewer, "/api/web/layouts/p", "")).contains("403"));
        assert!(
            status(&send("DELETE", &harness.operator, "/api/web/layouts/p", "")).contains("200")
        );
        assert!(status(&send("POST", &harness.operator, "/api/web/nothing", "{}")).contains("404"));

        let created = send(
            "POST",
            &harness.operator,
            "/api/web/mods/fresh/create",
            r#"{"template":"widget"}"#,
        );
        assert!(status(&created).contains("200"), "{created}");
        assert!(web.join("mods/fresh/mod.js").is_file());
        // A folder on the hub is the CLI's business, not a link's.
        let folder = send(
            "POST",
            &harness.operator,
            "/api/web/install",
            &format!("{{\"source\":{:?}}}", web.display().to_string()),
        );
        assert!(status(&folder).contains("400"), "{folder}");
    }

    #[test]
    fn a_mod_is_switched_by_its_own_route() {
        let harness = harness();
        let port = harness.address.port();
        let send = |method: &str, token: &str, path: &str, body: &str| {
            request(
                harness.address,
                &format!(
                    "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };
        let web = harness._config.path().join("web");
        std::fs::create_dir_all(web.join("mods/hello")).unwrap();
        std::fs::write(web.join("mods/hello/mod.css"), "body{}").unwrap();
        std::fs::write(web.join("settings.json"), r#"{"disabledMods":["hello"]}"#).unwrap();

        let refused = send("POST", &harness.viewer, "/api/web/mods/hello/enable", "{}");
        assert!(status(&refused).contains("403"), "{refused}");
        let unknown = send(
            "POST",
            &harness.operator,
            "/api/web/mods/ghost/enable",
            "{}",
        );
        assert!(status(&unknown).contains("404"), "{unknown}");
        let on = send(
            "POST",
            &harness.operator,
            "/api/web/mods/hello/enable",
            "{}",
        );
        assert!(status(&on).contains("200"), "{on}");
        let settings = std::fs::read_to_string(web.join("settings.json")).unwrap();
        assert!(!settings.contains("\"hello\""), "{settings}");
        let off = send(
            "POST",
            &harness.operator,
            "/api/web/mods/hello/disable",
            "{}",
        );
        assert!(status(&off).contains("200"), "{off}");
        let settings = std::fs::read_to_string(web.join("settings.json")).unwrap();
        assert!(settings.contains("\"hello\""), "{settings}");
        // A whole-settings save cannot switch it back on.
        let save = send(
            "POST",
            &harness.operator,
            "/api/web/settings",
            r#"{"disabledMods":[]}"#,
        );
        assert!(status(&save).contains("200"), "{save}");
        let settings = std::fs::read_to_string(web.join("settings.json")).unwrap();
        assert!(settings.contains("\"hello\""), "{settings}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_viewer_token_cannot_stop_a_session() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "DELETE /api/sessions/codex-TESTTESTTE HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.address.port(),
                harness.viewer
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        assert!(!harness.session.has_exited());
        let _ = harness.session.kill();
    }

    #[test]
    fn a_websocket_upgrade_without_an_origin_is_refused() {
        // Every browser sends an Origin on a handshake, so one without it is
        // not a page - and a page is the only client whose origin the
        // browser would have policed on our behalf.
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /ws?session=codex-TESTTESTTE HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Upgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
                harness.address.port()
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_websocket_upgrade_from_a_foreign_origin_is_refused() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /ws?session=codex-TESTTESTTE HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Origin: https://evil.example\r\n\
                 Upgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
                harness.address.port()
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn an_unknown_path_is_not_reachable_through_traversal() {
        let harness = harness();
        for path in [
            "/assets/../../../etc/passwd",
            "/etc/passwd",
            "/assets/%2e%2e/app.js",
        ] {
            let response = request(
                harness.address,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                    harness.address.port()
                ),
            );
            assert!(
                !status(&response).contains("200"),
                "{path} was served: {response}"
            );
        }
        let _ = harness.session.kill();
    }
}
