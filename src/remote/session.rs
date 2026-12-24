//! One mirrored coding-agent session.
//!
//! A session owns the agent process, the terminal emulator that tracks what
//! its screen currently looks like, the replay buffer that lets a viewer
//! reconnect without losing its place, and the fan-out to everyone watching.
//!
//! The shape is one pump thread reading the pty and pushing to everything
//! else. That thread is never allowed to block: it is what the agent's own
//! output backpressures against, so every downstream is either lock-free,
//! bounded-and-lossy (`fanout`), or held for a few microseconds at a time.
//!
//! LOCK ORDER, top to bottom: `card` -> `probe` -> `vt` -> `ring` -> `modes`
//! -> `scrub`. `name`, `details` and `perm` are leaves: each is held only to
//! read or write its own value, and nothing else is taken while one is.
//! `fanout` takes its own lock internally and must never be held while any
//! of the above is. Nothing here may take two of these in the other order.
//! `submitter` is held while input is written (the pty's writer, the
//! `--mux` input queue) and never while any lock above is; the submit thread
//! takes `output_watch` and `vt` one at a time, never together.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::config::Agent;
use crate::launch::{LaunchSpec, SessionGuards};
use crate::remote::caps::caps;
use crate::remote::fanout::{Fanout, Frame, Subscription};
use crate::remote::input::{self, Ack, InputQueue};
use crate::remote::listing::ListSignal;
use crate::remote::model_probe;
use crate::remote::mux::Mux;
use crate::remote::permission::{PermState, after_reading, probe};
use crate::remote::pty::{PtyCommand, PtyHost};
use crate::remote::ring::SeqRing;
use crate::remote::screen::{ModeScanner, semicolon_colours};
use crate::remote::scrub::SecretScrubber;
use crate::remote::submit;
use crate::remote::utf8::Utf8Chunker;
use crate::remote::wire::{
    AgentActivity, ExitInfo, NoticeLevel, OP_OUTPUT, OP_SNAPSHOT, ServerFrame, SessionCard,
    SessionState, encode_binary,
};

/// How much scrollback the emulator keeps for a snapshot. Enough that a
/// phone joining mid-task sees context, small enough that a session that has
/// been running for hours is not carrying a transcript around.
const SCROLLBACK_LINES: usize = 1_000;

/// A pty read is at most this big. Matches the usual pty buffer, so a busy
/// agent is drained in one syscall rather than several.
const READ_CHUNK: usize = 8 * 1024;

/// How often a `--mux` session is asked whether its agent is still alive
/// while there is a reason to ask soon (`next_look`): its pid is not known
/// yet, or the last look got no answer.
///
/// Each look is a short-lived `pairmux peek`, which is a few milliseconds on
/// an idle machine and can be whole seconds on a loaded one.
const MUX_POLL: Duration = Duration::from_millis(500);

/// The shortest interval between looks prompted by output. A second
/// is soon enough to see a prompt without starting a `pairmux peek`
/// for every key the terminal echoes.
const MUX_ACTIVE_POLL: Duration = Duration::from_secs(1);

/// While the same turn keeps printing, double the interval up to four
/// seconds. Each look starts a process, so a long answer or a spinner
/// should cost less than one per second, but a change of turn should
/// still be picked up well before the ordinary ten-second check.
const MUX_ACTIVE_POLL_MAX: Duration = Duration::from_secs(4);

/// How often a quiet `--mux` session is asked, and the steady pace for a
/// terminal whose agent has no hooks, however much it prints.
///
/// Rarely, because it is not how an exit is noticed: the mirror's stream
/// ends when the agent does, and the pump reads the exit then
/// (`settle_mux_exit`), and `kill` wakes the watcher itself. This look only
/// covers what would otherwise go unseen - a terminal gone with its state
/// while its mirror stayed open - and refreshes the pid and activity on
/// the card.
const MUX_IDLE_POLL: Duration = Duration::from_secs(10);

/// How often the watcher looks while a `kill`'s hangup has its grace.
const KILL_POLL: Duration = Duration::from_millis(250);

/// Between the pump's first looks for the exit record once the mirror has
/// ended, growing (`mux::backoff`) to `EXIT_SETTLE_POLL_MAX`.
const EXIT_SETTLE_POLL: Duration = Duration::from_millis(25);
const EXIT_SETTLE_POLL_MAX: Duration = Duration::from_millis(200);

/// What the watcher goes on to decide when it next looks at the terminal.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Watching {
    /// Whether the card has the agent's pid yet.
    pid_known: bool,
    /// Looks in a row that got no answer.
    unanswered: u32,
    /// How long ago `kill` asked the agent to stop, if it has.
    killing_for: Option<Duration>,
    /// Only a CLI with active hooks can tell us more when it prints.
    hooks_active: bool,
    /// Consecutive looks with output in the same activity. Zero after
    /// a quiet look, one on the first output or a change of activity.
    active_looks: u32,
    /// Output arriving during this wait can shorten a quiet wait. It
    /// must not undo the backoff the last look earned.
    output_pending: bool,
}

impl Watching {
    /// Even the last burst earns another look. A CLI may report idle or
    /// blocked just after it drew its last line, with no more bytes to
    /// wake us for that report. The first quiet look ends the faster pace.
    fn after_look(&mut self, output: bool, activity_changed: bool) {
        self.active_looks = if !self.hooks_active || !output {
            0
        } else if activity_changed {
            1
        } else {
            self.active_looks.saturating_add(1)
        };
    }
}

/// How long after the last look the next one is due. `kill` and the
/// session ending can interrupt any wait.
///
/// A hangup in its grace is looked at often, and once just after the
/// grace ends, when the terminal is stopped if the agent ignored it.
/// A missing pid or an unanswered look also needs a quick check. Output
/// must neither delay those checks nor hurry the count of consecutive
/// misses that makes us believe the terminal is gone.
fn next_look(watching: Watching) -> Duration {
    if let Some(since) = watching.killing_for {
        return match HANGUP_GRACE.checked_sub(since) {
            Some(left) if !left.is_zero() => KILL_POLL.min(left + Duration::from_millis(10)),
            _ => KILL_POLL,
        };
    }
    if watching.unanswered > 0 || !watching.pid_known {
        return MUX_POLL;
    }
    if watching.hooks_active && (watching.output_pending || watching.active_looks > 0) {
        return crate::remote::mux::backoff(
            watching.active_looks.saturating_sub(1),
            MUX_ACTIVE_POLL,
            MUX_ACTIVE_POLL_MAX,
        );
    }
    MUX_IDLE_POLL
}

/// How long an agent `kill` sent a hangup has to end before its terminal is
/// stopped by force.
const HANGUP_GRACE: Duration = Duration::from_secs(2);

/// How many unanswered probes in a row mean the session's terminal is really
/// gone.
const UNANSWERED_PROBES: u32 = 3;

/// How long `Session::start` waits for a `--mux` session's mirror to attach
/// before giving up on it. Generous: an attach is a process start and one
/// exchange on a local socket, and the wait ends the moment pairmux says the
/// hold is released, so this only bounds a machine that is badly stuck.
const MIRROR_ATTACH: Duration = Duration::from_secs(10);

/// Between the first two looks at whether the mirror has attached; later
/// ones are further apart (`mux::backoff`), up to `MIRROR_POLL_MAX`. Each
/// look is one short-lived `pairmux peek`, and so is the attach it waits
/// for, so where process starts are slow, looking back to back only adds
/// more of them.
const MIRROR_POLL: Duration = Duration::from_millis(20);
const MIRROR_POLL_MAX: Duration = Duration::from_millis(320);

/// What a viewer is told when its keystrokes could not be delivered.
const INPUT_FAILED: &str = "the agent is no longer accepting input";

/// How long the pump waits, once the mirror has ended, for pairmux to list
/// the agent as dead. The mirror's attach client ends when the program
/// does, and can get there a moment before the server has said so.
const EXIT_SETTLE: Duration = Duration::from_secs(2);

/// The screen watcher's pace while output keeps flowing: on average at most
/// one read of the screen per `SCREEN_POLL`, which is what the watcher cost
/// when it looked on a clock. A read is only of the visible rows
/// (`Session::refresh_screen`).
///
/// The watcher no longer looks on a clock: the pump wakes it when output
/// arrives (`ScreenSignal`), so an idle session costs no wake-ups at all and
/// a change on a quiet screen - an agent printing a model confirmation and
/// then waiting - is read `SCREEN_SETTLE` after it lands rather than up to
/// this long after.
const SCREEN_POLL: Duration = Duration::from_millis(150);

/// How long output must pause before the watcher reads a screen it was woken
/// for out of quiet. A terminal repaint reaches the pty as several reads in
/// quick succession; reading after the first would see half a frame (a
/// status line erased but not yet redrawn, which the permission probe would
/// take for a mode that ended). Capped at `SCREEN_SETTLE_MAX` in total: an
/// agent that starts streaming is read on time, and a stream does not keep
/// the watcher napping every few ms.
const SCREEN_SETTLE: Duration = Duration::from_millis(4);
const SCREEN_SETTLE_MAX: Duration = Duration::from_millis(20);

/// How many screen reads may follow one another sooner than `SCREEN_POLL`
/// apart: a keystroke's echo and the agent's answer a moment later are both
/// read at once. Past these, reads are paced at one per `SCREEN_POLL`
/// (`ScreenPacer`), so the long-run rate never exceeds the old clock's.
const SCREEN_BURST: u32 = 4;

/// The pairmux terminal an agent runs in, and the binary to talk to it with.
///
/// Once this is present, four things stop coming from the pty and start
/// coming from pairmux, because the pty's child is now a `pairmux attach`
/// client rather than the agent: how the agent exited (a client exits 0
/// whatever the agent did), how to stop it (signalling the client only ends
/// the mirror and leaves the agent running unwatched), which pid to show on
/// the card, and how a viewer's keystrokes are delivered (`pairmux send`,
/// straight to the program rather than through the mirror's pty - see
/// `Session::input`).
pub(crate) struct MuxHost {
    pub mux: Mux,
    pub binary: PathBuf,
    /// The agent's pid as `pairmux new` reported it, so the card - and
    /// `kill`'s hangup - have it from the first moment, before the watcher
    /// has polled once.
    pub pid: Option<u32>,
}

/// Everything about a session that is decided before it starts.
pub(crate) struct SessionSpec {
    pub id: String,
    pub name: String,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_bytes: usize,
    /// What alc believes the agent started in. `Launched` confidence only
    /// when alc passed the flag itself; see `caps.rs`.
    pub permission: PermState,
}

/// Who holds a session's size (`Session::fit`).
///
/// One model for both kinds of session: the last side to act on the size
/// wins. A page acts by asking to `take` it, a terminal by being resized or
/// by `alc attach` putting it on the session. What differs between the two
/// kinds is only which side acts first by default - the page decides that
/// (`wantsFit` in `app.js`): a `--mux` page takes the size as it opens, a
/// plain one waits to be asked - so nothing here branches on the kind except
/// what a page going away means (`Session::viewer_left`).
struct Fit {
    /// The page viewer holding it, or `None` while the terminal does.
    ///
    /// Under `--mux` this can name a page that has since disconnected: its
    /// leaving does not move the terminal (see `viewer_left`), so the size is
    /// still the one that page set, and saying so is the honest answer until
    /// somebody else acts.
    holder: Option<u64>,
    /// The size a terminal last stated - the launching one, a resize, or an
    /// `alc attach` - to hand back when a page lets go.
    terminal: (u16, u16),
}

/// The parts of a card that can change while the agent runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Details {
    model: Option<String>,
    effort: Option<String>,
}

/// The pump can record an exit while the watcher still has a `peek` in
/// flight. Keep both readings under one lock so that a late answer can
/// never put "working" back on an exited session's card.
#[derive(Clone, Default)]
struct AgentStatus {
    activity: Option<AgentActivity>,
    exit: Option<ExitInfo>,
}

/// How the pump tells the screen watcher that the screen changed.
///
/// A flag plus a condition variable rather than a channel: however many
/// chunks arrive while the watcher is busy, they are one change to read,
/// and a pump that finds the flag already set pays one atomic swap and
/// nothing else. Shared through an `Arc` because the watcher holds the
/// session only weakly.
#[derive(Debug, Default)]
struct ScreenSignal {
    changed: AtomicBool,
    /// Set when the session is gone, so a watcher waiting on a session that
    /// was dropped without ending (it always ends first today) still returns.
    closed: Mutex<bool>,
    cond: std::sync::Condvar,
    /// Every time the watcher thread resumed to do something: from a wait
    /// that ended on a change or on close, or from a nap. What an idle
    /// session must keep at zero. A condition variable may return from a
    /// wait with neither (a spurious wake-up, which the operating system is
    /// free to produce); the thread goes straight back to waiting, does no
    /// work, and is not counted.
    wakes: AtomicU64,
    /// For tests: how many times the waiting watcher has looked at its
    /// condition, spurious wake-ups included.
    #[cfg(test)]
    looks: AtomicU64,
    #[cfg(test)]
    log: Mutex<Vec<(Instant, &'static str)>>,
    /// For tests: true while the watcher sleeps in `wait` with nothing to
    /// read - what "idle" means for the watcher.
    #[cfg(test)]
    asleep: AtomicBool,
    /// For tests: added to every pacing nap (`pace`), the one between a read
    /// and the next, standing in for a watcher thread a loaded machine wakes
    /// late from it.
    #[cfg(test)]
    late: Mutex<Duration>,
}

impl ScreenSignal {
    /// The screen changed. Cheap enough for every chunk the pump reads.
    fn mark(&self) {
        if !self.changed.swap(true, Ordering::AcqRel) {
            // Under the lock, so a watcher between its look at the flag and
            // its wait cannot miss this.
            let _held = self.closed.lock();
            self.cond.notify_one();
        }
    }

    fn close(&self) {
        if let Ok(mut closed) = self.closed.lock() {
            *closed = true;
        }
        self.cond.notify_one();
    }

    /// Waits, with no timeout, until the screen changed. `Some(true)` when it
    /// had to wait (the screen was quiet), `Some(false)` when a change was
    /// already pending (output still flowing), `None` once closed.
    fn wait(&self) -> Option<bool> {
        let closed = self.closed.lock().ok()?;
        if self.changed.swap(false, Ordering::AcqRel) {
            return Some(false);
        }
        if *closed {
            return None;
        }
        #[cfg(test)]
        self.asleep.store(true, Ordering::Release);
        // Looked at under the lock `mark` and `close` notify under, so a
        // change or a close between a look and the wait is never missed.
        // A return with neither goes back to waiting right here.
        let closed = self
            .cond
            .wait_while(closed, |closed| {
                #[cfg(test)]
                self.looks.fetch_add(1, Ordering::Relaxed);
                !*closed && !self.changed.load(Ordering::Acquire)
            })
            .ok()?;
        #[cfg(test)]
        self.asleep.store(false, Ordering::Release);
        self.wakes.fetch_add(1, Ordering::Relaxed);
        // A change first, as before: the last screen is read even when the
        // session closed right behind it.
        if self.changed.swap(false, Ordering::AcqRel) {
            #[cfg(test)]
            self.note("wait: changed");
            return Some(true);
        }
        #[cfg(test)]
        self.note("wait: closed");
        debug_assert!(*closed);
        None
    }

    #[cfg(test)]
    fn note(&self, what: &'static str) {
        if let Ok(mut log) = self.log.lock() {
            log.push((Instant::now(), what));
        }
    }

    /// Whether the screen changed since the last look, without waiting.
    fn take_change(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    fn nap(&self, time: Duration) {
        thread::sleep(time);
        self.wakes.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        self.note("nap");
    }

    /// A nap that keeps reads to their ration (`ScreenPacer`); the same as
    /// `nap` but for what tests may add to it (`late`).
    fn pace(&self, time: Duration) {
        #[cfg(test)]
        thread::sleep(self.late.lock().map_or(Duration::ZERO, |late| *late));
        self.nap(time);
    }
}

/// When the agent last printed, for a submit waiting to press Enter
/// (`Session::submit`). The pump pays one atomic load per chunk while nobody
/// waits; while somebody does, a lock and a wake-up.
#[derive(Debug, Default)]
struct OutputWatch {
    waiting: AtomicUsize,
    /// The last output while somebody waited, and how many chunks so far.
    last: Mutex<(Option<Instant>, u64)>,
    cond: std::sync::Condvar,
}

impl OutputWatch {
    fn mark(&self) {
        if self.waiting.load(Ordering::Acquire) == 0 {
            return;
        }
        if let Ok(mut last) = self.last.lock() {
            last.0 = Some(Instant::now());
            last.1 += 1;
        }
        self.cond.notify_all();
    }
}

/// Input that arrived while a submit was between its text and its Enter,
/// delivered in order right after that Enter.
#[derive(Debug)]
enum Held {
    Bytes(Vec<u8>),
    Submit(String),
}

/// Whether a submit is in flight, and what waits behind it.
#[derive(Debug, Default)]
struct Submitter {
    busy: bool,
    held: std::collections::VecDeque<Held>,
}

/// Paces the screen watcher's reads: up to `SCREEN_BURST` at once, then one
/// per `SCREEN_POLL` (a token bucket). However the output is shaped - one
/// long stream, or a spinner repainting every 80 ms - reads average no more
/// than one per `SCREEN_POLL`, the rate of the clock this replaced.
#[derive(Debug)]
struct ScreenPacer {
    tokens: u32,
    /// Where the next token's `SCREEN_POLL` is counted from.
    since: Instant,
}

impl ScreenPacer {
    fn new(now: Instant) -> Self {
        Self {
            tokens: SCREEN_BURST,
            since: now,
        }
    }

    /// How long until a read is allowed, without taking it.
    fn due(&self, now: Instant) -> Duration {
        if self.tokens > 0 {
            return Duration::ZERO;
        }
        SCREEN_POLL.saturating_sub(now.saturating_duration_since(self.since))
    }

    /// Takes a read if one is due: `Duration::ZERO` when it was taken, or
    /// how long until the next one is.
    fn take(&mut self, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.since);
        let earned = elapsed.as_nanos() / SCREEN_POLL.as_nanos();
        if earned > 0 {
            let earned = u32::try_from(earned).unwrap_or(SCREEN_BURST);
            self.tokens = self.tokens.saturating_add(earned).min(SCREEN_BURST);
            self.since = match self.tokens == SCREEN_BURST {
                true => now,
                false => self.since + SCREEN_POLL * earned,
            };
        }
        if self.tokens > 0 {
            self.tokens -= 1;
            return Duration::ZERO;
        }
        SCREEN_POLL.saturating_sub(now.saturating_duration_since(self.since))
    }
}

/// The screen watcher's memory between two looks.
#[derive(Debug, Default)]
struct ScreenProbe {
    /// The output sequence the screen was last read at.
    seq: Option<u64>,
    /// How many times the screen was actually read: the watcher's real cost.
    reads: u64,
    /// The line the last model reading came from. A confirmation stays on
    /// screen until something pushes it off, and is one change, not one per
    /// look; only a different line is read as news.
    model_line: Option<String>,
    /// Whether that screen named a permission mode. One that did and one
    /// that no longer does is how a mode alc reported can end unseen
    /// (`permission::after_reading`).
    mode_shown: bool,
}

pub(crate) struct Session {
    id: String,
    name: Mutex<String>,
    cwd: String,
    started_at: u64,
    agent: Agent,
    provider: String,
    provider_kind: String,
    /// The model and effort the card shows: the launch's, until the agent
    /// says it is running on something else (`observe_model`).
    details: Mutex<Details>,
    /// What the screen watcher read last, so a screen is read once per
    /// change and a line still on it is not taken for a new one.
    probe: Mutex<ScreenProbe>,
    /// Wakes the screen watcher when output arrives (`watch_screen`).
    screen: Arc<ScreenSignal>,

    pty: PtyHost,
    vt: Mutex<avt::Vt>,
    ring: Mutex<SeqRing>,
    modes: Mutex<ModeScanner>,
    scrubber: Mutex<SecretScrubber>,
    /// The values the scrubber masks, kept so a file the page opens is
    /// masked by the same rule as the screen (`files::read`).
    secrets: Vec<String>,
    fanout: Fanout,
    /// The start of a character whose rest the agent has not written yet:
    /// counted by `seq` and not in `vt`. Written under `vt`'s lock.
    split: Mutex<Vec<u8>>,

    perm: Mutex<PermState>,
    size: Mutex<(u16, u16)>,
    /// Who holds the session's size, and what to hand back. One lock, held
    /// across the resize it decides, so a page taking the size and the
    /// terminal taking it back cannot interleave into a pty at the page's
    /// size with nobody holding it.
    fit: Mutex<Fit>,
    /// The pairmux terminal hosting the agent, when the launch asked for one.
    mux: Option<MuxHost>,
    /// The agent pid pairmux last reported, refreshed by the watcher.
    ///
    /// Cached rather than asked for on demand because it is read on every
    /// card - which is every session list, every notice and every viewer
    /// joining - and `Registry::cards` builds those while holding the
    /// registry's own lock. Running a pairmux client per session in there
    /// would put a process spawn per session behind that lock on every page
    /// refresh.
    mux_pid: Mutex<Option<u32>>,
    /// Whether output is worth waking the watcher for. Learned from the
    /// same `peek` that confirms the mirror, before the watcher starts.
    mux_hooks_active: AtomicBool,
    /// Set once per burst by the pump and taken just before each look,
    /// so even output during a slow `peek` counts towards the next one.
    mux_output: AtomicBool,
    /// When `kill` asked the agent to stop, so the watcher escalates from
    /// asking to stopping the terminal it runs in once the agent has had
    /// `HANGUP_GRACE` to go.
    killing: Mutex<Option<std::time::Instant>>,
    /// Set, with `nudged` signalled, to wake the pairmux watcher before its
    /// next look is due: `kill` asked, or the session ended.
    nudge: Mutex<bool>,
    nudged: std::sync::Condvar,
    /// A `--mux` session's keystrokes on their way to `pairmux send`,
    /// delivered by a worker of the session's own (`input`).
    input: Option<Arc<InputQueue>>,
    /// A submit between its text and its Enter holds every other input
    /// back until the Enter is written (`submit`), so nothing typed
    /// meanwhile lands inside the prompt. `submitted` wakes a caller of
    /// `input_confirmed` waiting for that.
    submitter: Mutex<Submitter>,
    submitted: std::sync::Condvar,
    /// Output times for a waiting submit.
    output_watch: OutputWatch,
    /// This session, for the thread a submit runs on.
    me: std::sync::OnceLock<Weak<Session>>,
    seq: AtomicU64,
    warned_clipboard: AtomicBool,
    /// Set by the pump when its pty closes, so `Session::start` can tell a
    /// `--mux` mirror that was refused from one still attaching
    /// (`confirm_mirror`).
    mirror_closed: AtomicBool,

    /// The agent's latest report until the pump or watcher records its exit.
    /// Only the pump calls `PtyHost::wait`, which is safe once the reader
    /// has reached EOF (see the note on that method).
    status: Mutex<AgentStatus>,

    /// Held for its `Drop`: Claude Code's own default model, the Codex
    /// bridge, and any temporary config written for this launch.
    ///
    /// Released by the pump the moment the pty reaches EOF, not when the
    /// session is finally dropped. An exited session's card lingers on the
    /// page for fifteen minutes so a launch that failed can still be read,
    /// and holding these that long would mean a bridge listening on a
    /// loopback port with nothing to serve and - worse - the Kimi builder's
    /// plaintext key file sitting in the temp directory for a quarter of an
    /// hour after the agent that needed it exited. The unshared path
    /// (`launch::execute`) drops them the instant the child is reaped, and
    /// this is the same promise.
    guards: Mutex<Option<SessionGuards>>,

    /// The session list this card is in, told whenever the card may have
    /// changed so every open page hears of it at once (`listing`). Set once,
    /// when the session joins a registry.
    list: std::sync::OnceLock<Arc<ListSignal>>,
}

impl Session {
    /// Spawns the agent and starts the pump thread that mirrors it.
    ///
    /// There is no unscrubbed view. Every viewer, including the terminal the
    /// session was launched from, reads the same masked stream - the
    /// terminal is attached through the hub like any browser is, and one
    /// rule for every viewer is both simpler to reason about and the safer
    /// default. What it costs is seeing your own provider key echoed back,
    /// which is not something anyone wants.
    ///
    /// The exception is `--mux`, whose terminal is a pairmux client of its
    /// own and so never passes through here (see `mux`). There, `command` is
    /// the mirror, and this returns only once the mirror has attached to the
    /// agent's terminal, or fails having stopped it (`confirm_mirror`).
    pub(crate) fn start(
        session: SessionSpec,
        command: PtyCommand,
        spec: LaunchSpec,
        cwd: &Path,
        guards: SessionGuards,
        mux: Option<MuxHost>,
    ) -> Result<Arc<Self>> {
        let SessionSpec {
            id,
            name,
            cols,
            rows,
            scrollback_bytes,
            permission: _,
        } = session;
        let (pty, reader) = PtyHost::spawn(&command, cwd, cols, rows)?;

        let session = Arc::new(Self {
            id,
            name: Mutex::new(name),
            cwd: cwd.display().to_string(),
            started_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|since| since.as_secs())
                .unwrap_or_default(),
            agent: spec.agent,
            provider: spec.provider_name.clone(),
            provider_kind: spec.provider_kind.to_string(),
            details: Mutex::new(Details {
                model: spec.model.clone(),
                effort: spec.effort.map(|effort| effort.to_string()),
            }),
            probe: Mutex::new(ScreenProbe::default()),
            screen: Arc::new(ScreenSignal::default()),
            pty,
            vt: Mutex::new(
                avt::Vt::builder()
                    .size(usize::from(cols), usize::from(rows))
                    .scrollback_limit(SCROLLBACK_LINES)
                    .build(),
            ),
            ring: Mutex::new(SeqRing::new(scrollback_bytes)),
            modes: Mutex::new(ModeScanner::new()),
            scrubber: Mutex::new(SecretScrubber::new(&spec.secret_values)),
            secrets: spec.secret_values.clone(),
            fanout: Fanout::new(),
            split: Mutex::new(Vec::new()),
            perm: Mutex::new(session.permission),
            size: Mutex::new((cols, rows)),
            fit: Mutex::new(Fit {
                holder: None,
                terminal: (cols, rows),
            }),
            // Seeded from creation rather than left for the watcher's first
            // poll: a card built in the half second before that would
            // otherwise report a session with no pid at all.
            mux_pid: Mutex::new(mux.as_ref().and_then(|host| {
                host.pid.or_else(|| {
                    host.mux
                        .probe(&host.binary)
                        .and_then(|snapshot| snapshot.pid)
                })
            })),
            mux_hooks_active: AtomicBool::new(false),
            mux_output: AtomicBool::new(false),
            input: mux.as_ref().map(|_| {
                Arc::new(InputQueue::new(
                    input::CAPACITY,
                    crate::remote::mux::SEND_BATCH,
                ))
            }),
            mux,
            submitter: Mutex::new(Submitter::default()),
            submitted: std::sync::Condvar::new(),
            output_watch: OutputWatch::default(),
            me: std::sync::OnceLock::new(),
            killing: Mutex::new(None),
            nudge: Mutex::new(false),
            nudged: std::sync::Condvar::new(),
            seq: AtomicU64::new(0),
            warned_clipboard: AtomicBool::new(false),
            mirror_closed: AtomicBool::new(false),
            status: Mutex::new(AgentStatus::default()),
            guards: Mutex::new(Some(guards)),
            list: std::sync::OnceLock::new(),
        });
        let _ = session.me.set(Arc::downgrade(&session));

        let pump = Arc::clone(&session);
        thread::Builder::new()
            .name(format!("alc-session-{}", session.id))
            .spawn(move || pump.pump(reader))
            .context("failed to start the session's output thread")?;

        // Only for an agent with something on screen to read. Weak, so the
        // watcher never keeps a session alive on its own.
        if !caps(session.agent).probe.is_empty() || model_probe::reads(session.agent) {
            let watched = Arc::downgrade(&session);
            let signal = Arc::clone(&session.screen);
            thread::Builder::new()
                .name(format!("alc-screen-{}", session.id))
                .spawn(move || Self::watch_screen(watched, signal))
                .context("failed to start the session's screen watcher")?;
        }

        if let Some(host) = session.mux.as_ref() {
            session.confirm_mirror(host)?;
            let watcher = Arc::clone(&session);
            thread::Builder::new()
                .name(format!("alc-mux-{}", session.id))
                .spawn(move || watcher.watch_mux())
                .context("failed to start the session's pairmux watcher")?;
            if let Some(queue) = session.input.as_ref() {
                // Holds the queue and what `send` needs, never the session:
                // it ends when `pump` closes the queue, and the session can
                // still be dropped while it waits.
                let queue = Arc::clone(queue);
                let (mux, binary) = (host.mux.clone(), host.binary.clone());
                let viewers = Arc::downgrade(&session);
                thread::Builder::new()
                    .name(format!("alc-input-{}", session.id))
                    .spawn(move || {
                        input::deliver(
                            &queue,
                            |bytes| {
                                mux.send(&binary, bytes)
                                    .map_err(|error| format!("{error:#}"))
                            },
                            || {
                                if let Some(session) = viewers.upgrade() {
                                    session.notify(NoticeLevel::Error, INPUT_FAILED);
                                }
                            },
                        )
                    })
                    .context("failed to start the session's input thread")?;
            }
        }

        Ok(session)
    }

    /// Makes sure a `--mux` session's mirror has attached, before anybody is
    /// told the session exists.
    ///
    /// The agent's output is held until the mirror attaches
    /// (`Mux::create`'s `--hold-output`), so a mirror pairmux refuses - an
    /// older server, a terminal that is not there - would leave the agent
    /// running, held, with nothing reading it, while the hub reported a
    /// session that never showed a byte. That is refused here instead: the
    /// server is stopped, and the create fails with what the mirror printed,
    /// which is pairmux's own reason.
    ///
    /// pairmux says when the mirror is attached: a terminal created with
    /// `--hold-output` reports `held` until the first sizing client is
    /// registered, and releases the hold only after that, so the first reply
    /// without it means the mirror is in place and gets the agent's output
    /// from its first byte. So this polls `probe` until one of:
    ///
    /// * not held, and alive: attached - or an agent that is exiting this
    ///   moment, whose exit released the hold before pairmux listed it dead
    ///   (the same window `Mux::create` allows for). Both are Ok, and the
    ///   second ends the same way as the dead case below: the mirror ends,
    ///   or finds a dead terminal and is refused, and the pump's
    ///   `settle_mux_exit` reads the exit once it is recorded. Telling them
    ///   apart here would only delay a create to report the same session.
    /// * dead: the agent has already ended - one that exits at once releases
    ///   its own hold, and the mirror then finds a dead terminal. Not a
    ///   failure: the pump reads the exit from pairmux and the card shows it.
    /// * the mirror has ended while the terminal is still alive and held:
    ///   refused. The server is stopped and the create fails with what the
    ///   mirror printed, which is pairmux's own reason.
    /// * `MIRROR_ATTACH` has passed: the server is stopped and the create
    ///   fails saying so.
    ///
    /// A probe that fails is asked again, as `watch_mux` does: a client can
    /// fail for a moment under load, and only an answer decides anything.
    fn confirm_mirror(&self, host: &MuxHost) -> Result<()> {
        let deadline = std::time::Instant::now() + MIRROR_ATTACH;
        let mut looks = 0;
        loop {
            // Read before the probe, so a mirror that ended is only taken
            // for refused when the terminal was still held after it ended.
            let mirror_ended = self.mirror_closed.load(Ordering::Acquire);
            match host.mux.probe(&host.binary) {
                Some(snapshot) if snapshot.dead || !snapshot.held => {
                    // Hooks can be active before the first turn, or the
                    // CLI may already have reported it. Use both readings
                    // now, while the first card is still being built.
                    self.mux_hooks_active
                        .store(snapshot.hooks_active, Ordering::Release);
                    self.observe_activity(snapshot.activity);
                    return Ok(());
                }
                Some(_) if mirror_ended => {
                    let _ = host.mux.stop(&host.binary);
                    anyhow::bail!(
                        "pairmux would not attach the hub to the agent's terminal, so the agent \
                         was stopped before it could run unwatched: {}",
                        self.mirror_said()
                    );
                }
                _ => {}
            }
            if std::time::Instant::now() >= deadline {
                let _ = host.mux.stop(&host.binary);
                anyhow::bail!(
                    "the hub's pairmux client did not attach to the agent's terminal within {} \
                     seconds, so the agent was stopped before it could run unwatched",
                    MIRROR_ATTACH.as_secs()
                );
            }
            thread::sleep(crate::remote::mux::backoff(
                looks,
                MIRROR_POLL,
                MIRROR_POLL_MAX,
            ));
            looks += 1;
        }
    }

    /// What the mirror printed - for a refused one, pairmux's reason.
    fn mirror_said(&self) -> String {
        let printed = self.vt.lock().map(|vt| vt.text()).unwrap_or_default();
        let reason = printed
            .iter()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        match reason.is_empty() {
            true => "it ended without saying why".to_owned(),
            false => reason.chars().take(400).collect(),
        }
    }

    /// Watches the pairmux terminal, because the pty can no longer be the
    /// thing that says how the agent ended.
    ///
    /// The mirror's attach client exits 0 when the agent does, whatever the
    /// agent did, so the pty's own exit says nothing. This is what reads the
    /// agent's real exit status from pairmux, records it, and then stops the
    /// session - which ends every client still attached (the user's
    /// terminal returns to its shell here) and lets `pump` finish the
    /// session the same way it always has.
    ///
    /// The same look carries the agent's pid and any activity it reports.
    ///
    /// A reporting agent's output wakes it from a quiet wait (`next_look`).
    /// `kill` wakes it at once to start the hangup's grace, and `pump`
    /// once the session has ended. The mirror's stream ends with the
    /// agent, and `pump` reads the exit then (`settle_mux_exit`), so from
    /// the moment the mirror closes this only waits for `pump` to finish.
    fn watch_mux(self: Arc<Self>) {
        let Some(host) = self.mux.as_ref() else {
            return;
        };
        // One unanswered probe is not proof of anything: a client can fail
        // under fd pressure, and a watcher that gave up on the first one
        // would leave the session reported as Running for ever, with nothing
        // left to notice the agent had gone.
        let mut watching = Watching {
            hooks_active: self.mux_hooks_active.load(Ordering::Acquire),
            ..Watching::default()
        };
        loop {
            watching.pid_known = self.mux_pid.lock().is_ok_and(|pid| pid.is_some());
            watching.killing_for = self
                .killing
                .lock()
                .ok()
                .and_then(|killing| *killing)
                .map(|since| since.elapsed());
            self.doze(watching);
            if self.has_exited() {
                return;
            }
            if self.mirror_closed.load(Ordering::Acquire) {
                // `pump` is reading the exit; it wakes this when it has.
                continue;
            }
            let output = self.mux_output.swap(false, Ordering::AcqRel);
            match host.mux.probe(&host.binary) {
                Some(snapshot) => {
                    watching.unanswered = 0;
                    let moved = self.mux_pid.lock().is_ok_and(|mut pid| {
                        let before = *pid;
                        *pid = snapshot.pid.or(*pid);
                        *pid != before
                    });
                    if snapshot.dead {
                        // No exit record means `pairmux kill` ended it - by
                        // hand, or by `stop` below - which leaves nothing to
                        // say about how.
                        self.record_exit(snapshot.exit.unwrap_or(ExitInfo {
                            code: None,
                            signal: None,
                        }));
                        let _ = host.mux.stop(&host.binary);
                        return;
                    }
                    watching.hooks_active = snapshot.hooks_active;
                    self.mux_hooks_active
                        .store(snapshot.hooks_active, Ordering::Release);
                    let changed = self.observe_activity(snapshot.activity);
                    watching.after_look(output, changed);
                    // A card push already tells the list about both changes.
                    if moved && !changed {
                        self.list_changed();
                    }
                    // `kill` asked the agent to stop and it is still here
                    // after its grace. Waiting longer would mean `alc kill`,
                    // `alc hub stop --drain` and the page's stop button each
                    // reporting they stopped something that carried on
                    // running. Not before the grace: escalating the moment
                    // the hangup was sent would race it, and `pairmux kill`
                    // getting there first records no exit at all.
                    if self.kill_requested_for(HANGUP_GRACE) {
                        let _ = host.mux.stop(&host.binary);
                        return;
                    }
                }
                None => {
                    // A stop that was asked for and cannot be confirmed is
                    // still a stop: the terminal may be gone with its state,
                    // or pairmux may simply not be answering, and either way
                    // leaving the agent running is the one outcome `kill`
                    // must not produce. Not on the first miss, though: a
                    // probe can fail for a moment under load, and stopping
                    // the terminal then would beat the hangup to it.
                    watching.unanswered += 1;
                    if self.kill_requested_for(HANGUP_GRACE)
                        || (watching.unanswered >= UNANSWERED_PROBES
                            && self.kill_requested_for(Duration::ZERO))
                    {
                        let _ = host.mux.stop(&host.binary);
                        return;
                    }
                    if watching.unanswered >= UNANSWERED_PROBES {
                        // The terminal and its state are gone - `alc kill`,
                        // or someone reaching for pairmux directly. `pump`
                        // has its EOF already; there is nothing left to
                        // watch.
                        return;
                    }
                }
            }
        }
    }

    /// The first output after quiet can bring the next look forward. Count
    /// from the start of the wait each time, so a burst just after a look
    /// still waits out the second and one after a long silence is seen at
    /// once. Only `wake` sets the flag that cuts any wait short.
    fn doze(&self, mut watching: Watching) {
        let since = Instant::now();
        let Ok(mut nudge) = self.nudge.lock() else {
            thread::sleep(next_look(watching));
            return;
        };
        while !*nudge {
            watching.output_pending = self.mux_output.load(Ordering::Acquire);
            let left = next_look(watching).saturating_sub(since.elapsed());
            if left.is_zero() {
                return;
            }
            let Ok((held, _)) = self.nudged.wait_timeout(nudge, left) else {
                return;
            };
            nudge = held;
        }
        *nudge = false;
    }

    /// Wakes the pairmux watcher for a look now.
    fn wake(&self) {
        if let Ok(mut nudge) = self.nudge.lock() {
            *nudge = true;
        }
        self.nudged.notify_all();
    }

    /// A successful look replaces the previous hint, even when the CLI
    /// no longer names a state we know. A failed look never gets here.
    fn observe_activity(&self, activity: Option<AgentActivity>) -> bool {
        let changed = self.status.lock().is_ok_and(|mut status| {
            if status.exit.is_some() || status.activity == activity {
                return false;
            }
            status.activity = activity;
            true
        });
        if changed {
            self.push_card();
        }
        changed
    }

    /// Records how the agent ended, unless something already has.
    ///
    /// Two threads can reach this: the pairmux watcher and `pump`, each with
    /// the status pairmux recorded - `pump` reads it too once the mirror has
    /// ended, and the pty's own status is only the attach client's. First
    /// write wins, and both write the same answer.
    fn record_exit(&self, exit: ExitInfo) {
        let cleared = self.status.lock().is_ok_and(|mut status| {
            status.exit.get_or_insert(exit);
            status.activity.take().is_some()
        });
        if cleared {
            self.push_card();
        } else {
            self.list_changed();
        }
        // The screen watcher reads the last screen once more and returns.
        self.screen.mark();
    }

    /// Reads the pty until the agent closes it, feeding every byte to the
    /// emulator, the replay buffer and every viewer.
    fn pump(self: Arc<Self>, mut reader: Box<dyn Read + Send>) {
        let mut chunker = Utf8Chunker::new();
        let mut buffer = vec![0_u8; READ_CHUNK];

        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                // A closed pty surfaces as an error on some platforms and as
                // a zero-length read on others; both mean the agent is gone.
                Err(_) => break,
            };
            let raw = &buffer[..read];

            // Count even a chunk the scrubber holds back. The pump is the
            // only writer of true, so a stream costs one load per chunk
            // after its first. Remember bytes that beat mirror confirmation
            // too, for the watcher's very first wait.
            if self.mux.is_some() && !self.mux_output.load(Ordering::Acquire) {
                self.mux_output.store(true, Ordering::Release);
                if self.mux_hooks_active.load(Ordering::Acquire) {
                    // As in ScreenSignal::mark, take the waiter's lock so
                    // a change between its check and wait cannot be lost.
                    let _held = self.nudge.lock();
                    self.nudged.notify_one();
                }
            }

            let masked = {
                let mut scrubber = match self.scrubber.lock() {
                    Ok(scrubber) => scrubber,
                    Err(_) => break,
                };
                if scrubber.is_empty() {
                    raw.to_vec()
                } else {
                    scrubber.push(raw)
                }
            };
            if masked.is_empty() {
                continue;
            }

            // The emulator's lock is held until the modes, the held-back
            // bytes and the sequence all count these bytes, so a snapshot
            // (`screen_after`) is one moment of the stream. A viewer drops
            // every frame at or below a snapshot's sequence: anything counted
            // but not in the snapshot would be lost, and the reverse drawn
            // twice.
            let mut clipboard_read = false;
            let seq = {
                let Ok(mut vt) = self.vt.lock() else {
                    break;
                };
                if let Ok(mut modes) = self.modes.lock() {
                    modes.feed(&masked);
                    clipboard_read = modes.saw_clipboard_read();
                }
                let text = chunker.push(&masked);
                if !text.is_empty() {
                    vt.feed_str(text);
                }
                self.note_split(&chunker);
                let Ok(mut ring) = self.ring.lock() else {
                    break;
                };
                ring.push(&masked);
                let seq = ring.seq();
                self.seq.store(seq, Ordering::Release);
                seq
            };
            // OSC 52's read form asks the terminal to type the viewer's
            // clipboard back into the agent's stdin. alc never answers one -
            // a hostile file the agent prints would otherwise exfiltrate
            // whatever the viewer last copied into the model's context - but
            // the attempt itself is worth saying out loud once.
            if clipboard_read && !self.warned_clipboard.swap(true, Ordering::AcqRel) {
                self.notify(
                    NoticeLevel::Warn,
                    "this session asked to read the clipboard; alc refused",
                );
            }
            self.screen.mark();
            self.output_watch.mark();
            self.fanout
                .broadcast(Frame::Binary(encode_binary(OP_OUTPUT, seq, &masked)));
        }

        self.mirror_closed.store(true, Ordering::Release);

        // Both stream buffers hold bytes back by design - the scrubber a
        // partial credential match, the chunker an incomplete character -
        // so both are drained here or a session's last output is lost.
        let tail = self
            .scrubber
            .lock()
            .map(|mut scrubber| scrubber.flush())
            .unwrap_or_default();
        if !tail.is_empty() {
            // Under the emulator's lock, as in the loop above: the watcher
            // reads the screen for any sequence it sees, and a snapshot's
            // sequence must count exactly what its screen holds.
            let mut vt = self.vt.lock();
            if let Ok(vt) = vt.as_mut() {
                if let Ok(mut modes) = self.modes.lock() {
                    modes.feed(&tail);
                }
                let text = chunker.push(&tail);
                if !text.is_empty() {
                    vt.feed_str(text);
                }
                self.note_split(&chunker);
            }
            let seq = match self.ring.lock() {
                Ok(mut ring) => {
                    ring.push(&tail);
                    ring.seq()
                }
                Err(_) => self.seq(),
            };
            self.seq.store(seq, Ordering::Release);
            drop(vt);
            self.fanout
                .broadcast(Frame::Binary(encode_binary(OP_OUTPUT, seq, &tail)));
        }
        if let Ok(mut vt) = self.vt.lock() {
            let rest = chunker.flush();
            if !rest.is_empty() {
                vt.feed_str(rest);
            }
            self.note_split(&chunker);
        }

        // A `--mux` session's pty child is a `pairmux attach` client, and a
        // client's exit status says nothing about the agent: it is 0 whether
        // the agent finished, failed, or was stopped from the page. pairmux
        // has the real one - and if EOF arrived for any other reason, this
        // is where alc finds out the agent is still running with nobody
        // left watching it.
        if let Some(host) = self.mux.as_ref() {
            self.settle_mux_exit(host);
            self.record_exit(ExitInfo {
                code: None,
                signal: None,
            });
            // Nothing typed from here on reaches the agent: what is still
            // queued fails, the input worker returns, and the watcher is
            // woken to see the session has ended.
            if let Some(queue) = self.input.as_ref() {
                queue.close();
            }
            self.wake();
        } else {
            let exit = self.pty.wait().unwrap_or(ExitInfo {
                code: None,
                signal: None,
            });
            self.record_exit(exit);
        }
        let exit = self
            .status
            .lock()
            .ok()
            .and_then(|status| status.exit.clone())
            .unwrap_or(ExitInfo {
                code: None,
                signal: None,
            });
        let frame = ServerFrame::Exit {
            code: exit.code,
            signal: exit.signal.clone(),
        };
        if let Ok(rendered) = serde_json::to_string(&frame) {
            self.fanout.broadcast(Frame::Text(rendered));
        }
        self.fanout.broadcast(Frame::Close);

        // Torn down only after every viewer has been told the session ended.
        // `Bridge::drop` waits up to two seconds for its runtime thread, and
        // doing that first would make each viewer sit through it before
        // learning what they were waiting for. Taken under the lock and
        // dropped outside it, so that wait is not held over a lock a viewer
        // may want.
        let guards = self.guards.lock().ok().and_then(|mut held| held.take());
        drop(guards);
    }

    /// Whether `kill` asked the agent to stop at least `grace` ago.
    fn kill_requested_for(&self, grace: Duration) -> bool {
        self.killing
            .lock()
            .ok()
            .and_then(|killing| *killing)
            .is_some_and(|since| since.elapsed() >= grace)
    }

    /// Reads how a `--mux` session's agent ended, once the mirror is gone.
    ///
    /// The mirror's attach client ends when the program does, and may get
    /// there a moment before pairmux lists the program dead, so a terminal
    /// still reported alive is asked again for a short while before it is
    /// believed. One that stays alive had its mirror detached some other way
    /// (a stray kill of that one process, say) and is stopped: the guards
    /// `pump` drops next tear down the Codex adapter and delete the
    /// temporary config the agent is still using, and the card is about to
    /// say the session ended. Stopping it is the only answer that keeps
    /// those two stories the same.
    fn settle_mux_exit(&self, host: &MuxHost) {
        let deadline = std::time::Instant::now() + EXIT_SETTLE;
        let mut looks = 0;
        loop {
            match host.mux.probe(&host.binary) {
                Some(snapshot) if snapshot.dead => {
                    self.record_exit(snapshot.exit.unwrap_or(ExitInfo {
                        code: None,
                        signal: None,
                    }));
                    let _ = host.mux.stop(&host.binary);
                    return;
                }
                // Gone along with its state: the watcher, or `kill`, has
                // already finished with it.
                None => return,
                Some(_) if std::time::Instant::now() >= deadline => {
                    let _ = host.mux.stop(&host.binary);
                    return;
                }
                Some(_) => {
                    thread::sleep(crate::remote::mux::backoff(
                        looks,
                        EXIT_SETTLE_POLL,
                        EXIT_SETTLE_POLL_MAX,
                    ));
                    looks += 1;
                }
            }
        }
    }

    /// The folder the agent was started in, which is the root of what the
    /// page's file panel can open.
    pub(crate) fn cwd(&self) -> &Path {
        Path::new(&self.cwd)
    }

    pub(crate) fn secrets(&self) -> &[String] {
        &self.secrets
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn agent(&self) -> Agent {
        self.agent
    }

    /// The mode alc believes this session is in, brought up to date with the
    /// screen first.
    ///
    /// Up to date rather than cached because `permission::settled_on` asks
    /// this in a loop right after sending a mode change, to see whether it
    /// landed; between two changes of the screen it costs nothing
    /// (`refresh_screen`). The card does not refresh - see `card`.
    pub(crate) fn permission(&self) -> PermState {
        self.refresh_screen();
        self.current_permission()
    }

    fn current_permission(&self) -> PermState {
        self.perm
            .lock()
            .map(|current| current.clone())
            .unwrap_or_else(|_| PermState::unknown())
    }

    /// Reads the screen if it changed since the last look, and brings the
    /// permission mode and the model up to date with what it says - telling
    /// every viewer if either moved.
    ///
    /// Only the visible rows, never the scrollback: both probes read what an
    /// agent has on screen now (its status line, its latest confirmation),
    /// and `avt::Vt::text()` - what the permission probe used to be handed,
    /// on every card built - copies out the whole thousand-line scrollback to
    /// get at them. Keyed by the output sequence, so a screen is read once
    /// per change however many callers ask.
    ///
    /// `probe` reads the last rows, where an agent renders its mode line,
    /// and the emulator's last rows are the bottom of the agent's screen in
    /// both modes. Under `--mux` that holds because the mirror is the client
    /// that sizes the terminal and is sent the agent's own output (`attach
    /// --stream`), so the grid alc is feeding is the agent's screen at the
    /// agent's size, updated exactly as a plain session's is.
    fn refresh_screen(&self) {
        let caps = caps(self.agent);
        let reads_model = model_probe::reads(self.agent);
        if caps.probe.is_empty() && !reads_model {
            return;
        }
        let (moved, reading) = {
            let Ok(mut seen) = self.probe.lock() else {
                return;
            };
            // Read before the screen: the pump feeds the emulator before it
            // publishes the sequence, so the screen read below holds at least
            // everything up to this one, and anything newer moves it again.
            let seq = self.seq();
            if seen.seq == Some(seq) {
                return;
            }
            seen.seq = Some(seq);
            seen.reads += 1;
            let Some(rows) = self.visible_rows() else {
                return;
            };
            // After the emulator's lock is let go: `perm` is a leaf.
            let Ok(mut current) = self.perm.lock() else {
                return;
            };
            self.read_rows(&rows, &mut seen, &mut current)
        };
        // One frame for both: the card `observe_model` sends already carries
        // the mode set above.
        let told = reading.is_some_and(|reading| {
            self.observe_model(reading.model.as_deref(), reading.effort.as_deref())
        });
        if moved && !told {
            self.push_card();
        }
    }

    /// The screen's visible rows, as text.
    fn visible_rows(&self) -> Option<Vec<String>> {
        self.vt
            .lock()
            .map(|vt| vt.view().map(|line| line.text()).collect::<Vec<_>>())
            .ok()
    }

    /// Updates `perm` and `seen` with what `rows` say: whether the mode
    /// moved, and a model reading that is news.
    fn read_rows(
        &self,
        rows: &[String],
        seen: &mut ScreenProbe,
        perm: &mut PermState,
    ) -> (bool, Option<model_probe::ModelReading>) {
        let caps = caps(self.agent);
        let mut moved = false;
        let mode = probe(caps, rows);
        if let Some(next) = after_reading(caps, perm, mode, seen.mode_shown) {
            *perm = next;
            moved = true;
        }
        seen.mode_shown = mode.is_some();
        let reading = match model_probe::read(self.agent, rows) {
            Some((reading, line)) if seen.model_line.as_deref() != Some(line.as_str()) => {
                seen.model_line = Some(line);
                Some(reading)
            }
            _ => None,
        };
        (moved, reading)
    }

    /// Looks at the screen until the session ends.
    ///
    /// A thread of its own rather than a step in `pump`: the pump is what the
    /// agent's output backpressures against, and a confirmation is usually
    /// the last thing an agent prints before going quiet, so a pump that
    /// probed every so many chunks would miss exactly the line that matters.
    /// It sleeps until the pump says the screen changed (`ScreenSignal`), so
    /// an idle session costs nothing. Woken out of quiet, it lets the burst
    /// finish (`SCREEN_SETTLE`) and reads at once; while output keeps
    /// flowing, `ScreenPacer` holds it to an average of one read per
    /// `SCREEN_POLL`, what the clock it replaced cost, however busy the
    /// agent is. The last change of a stream is always read: a change that
    /// arrives while the watcher is busy stays pending until it is.
    fn watch_screen(session: Weak<Self>, signal: Arc<ScreenSignal>) {
        let mut pacer = ScreenPacer::new(Instant::now());
        loop {
            let Some(mut quiet) = signal.wait() else {
                return;
            };
            loop {
                // Out of quiet with a read in hand: let the burst finish.
                // Not when the read is rationed anyway - the wait for it
                // below does the same job.
                if quiet && pacer.due(Instant::now()).is_zero() {
                    let started = Instant::now();
                    let mut seq = match session.upgrade() {
                        Some(session) => session.seq(),
                        None => return,
                    };
                    loop {
                        signal.nap(SCREEN_SETTLE);
                        let now = match session.upgrade() {
                            Some(session) => session.seq(),
                            None => return,
                        };
                        if now == seq || started.elapsed() >= SCREEN_SETTLE_MAX {
                            break;
                        }
                        seq = now;
                    }
                }
                loop {
                    let wait = pacer.take(Instant::now());
                    if wait.is_zero() {
                        break;
                    }
                    signal.pace(wait);
                }
                // Taken now, so that only output after this read wakes the
                // watcher again.
                signal.take_change();
                {
                    let Some(session) = session.upgrade() else {
                        return;
                    };
                    // Once more after the exit (`record_exit` marks the
                    // screen changed), so the last screen is read too.
                    session.refresh_screen();
                    if session.has_exited() {
                        return;
                    }
                }
                // Reads are rationed now, so output is flowing: look again
                // when the next read is due instead of being woken for every
                // frame in between, and go back to sleeping only once
                // nothing arrived meanwhile. One wake-up per read, as the
                // clock was.
                let due = pacer.due(Instant::now());
                if due.is_zero() {
                    break;
                }
                signal.pace(due);
                if !signal.take_change() {
                    break;
                }
                quiet = false;
            }
        }
    }

    /// How many times the screen watcher read the screen, and how many times
    /// its thread woke: what watching costs.
    #[cfg(test)]
    fn screen_cost(&self) -> (u64, u64) {
        let reads = self.probe.lock().map(|seen| seen.reads).unwrap_or(0);
        (reads, self.screen.wakes.load(Ordering::Relaxed))
    }

    /// For tests: the watcher has read everything the agent has printed and
    /// is asleep waiting for more - from here on, a quiet agent must cost it
    /// nothing.
    #[cfg(test)]
    fn watcher_caught_up(&self) -> bool {
        let read = self.probe.lock().map_or(None, |seen| seen.seq);
        read == Some(self.seq())
            && self.screen.asleep.load(Ordering::Acquire)
            && !self.screen.changed.load(Ordering::Acquire)
    }

    /// For tests: see `ScreenSignal::late`.
    #[cfg(test)]
    fn watcher_scheduled_late(&self, late: Duration) {
        if let Ok(mut slot) = self.screen.late.lock() {
            *slot = late;
        }
    }

    /// For tests: the watcher's wake-ups, as milliseconds after `since`.
    #[cfg(test)]
    fn watcher_log(&self, since: Instant) -> Vec<String> {
        self.screen.log.lock().map_or_else(
            |_| Vec::new(),
            |log| {
                log.iter()
                    .map(|(at, what)| {
                        let ms = at.saturating_duration_since(since).as_millis();
                        format!("{ms} ms {what}")
                    })
                    .collect()
            },
        )
    }

    /// The agent is now running on `model` with `effort` - `None` for either
    /// meaning the source did not say, not that it is gone. Tells every
    /// viewer when that changes the card, and nobody when it does not.
    ///
    /// The screen probe (`model_probe`) is the one source today. The bridge
    /// is not one: the tier and failover choices are made in the background
    /// bridge-host, a separate process whose routes are shared by every
    /// session on the same profile and so cannot say which session a request
    /// belongs to; and the per-session bridges and forwarders in the hub see
    /// an agent's background requests (Claude Code's small-model calls,
    /// OpenCode's `small_model`) alongside its real ones, which would make
    /// the card flicker between the two.
    pub(crate) fn observe_model(&self, model: Option<&str>, effort: Option<&str>) -> bool {
        let changed = match self.details.lock() {
            Ok(mut details) => {
                let next = Details {
                    model: model.map(str::to_owned).or_else(|| details.model.clone()),
                    effort: effort.map(str::to_owned).or_else(|| details.effort.clone()),
                };
                let changed = *details != next;
                *details = next;
                changed
            }
            Err(_) => false,
        };
        if changed {
            self.push_card();
        }
        changed
    }

    /// Tells every viewer the card as it is now, and the session list.
    fn push_card(&self) {
        // Moved before the card is built: a list frame that read a
        // generation at least this one was built after the change.
        let generation = self.list_changed();
        let frame = ServerFrame::Card {
            session: Box::new(self.card()),
            generation,
        };
        if let Ok(rendered) = serde_json::to_string(&frame) {
            self.fanout.broadcast(Frame::Text(rendered));
        }
    }

    /// Renames the card. The id never changes - a link already open stays
    /// pointed at the same session.
    pub(crate) fn rename(&self, name: String) {
        let changed = match self.name.lock() {
            Ok(mut current) if *current != name => {
                *current = name;
                true
            }
            _ => false,
        };
        if changed {
            self.push_card();
        }
    }

    pub(crate) fn set_permission(&self, state: PermState) {
        let changed = match self.perm.lock() {
            Ok(mut current) if *current != state => {
                *current = state;
                true
            }
            _ => false,
        };
        if changed {
            self.push_card();
        }
    }

    pub(crate) fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub(crate) fn card(&self) -> SessionCard {
        let (cols, rows) = self.size.lock().map(|size| *size).unwrap_or((80, 24));
        let status = self
            .status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_default();
        let details = self
            .details
            .lock()
            .map(|details| details.clone())
            .unwrap_or_default();
        SessionCard {
            id: self.id.clone(),
            name: self
                .name
                .lock()
                .map(|name| name.clone())
                .unwrap_or_default(),
            agent: self.agent.to_string(),
            provider: self.provider.clone(),
            provider_kind: self.provider_kind.clone(),
            model: details.model,
            effort: details.effort,
            cwd: self.cwd.clone(),
            // The agent's pid, which under `--mux` is the program pairmux
            // started rather than the pty child - that is only the mirror.
            pid: self.agent_pid(),
            state: if status.exit.is_some() {
                SessionState::Exited
            } else {
                SessionState::Running
            },
            activity: status.activity,
            exit: status.exit,
            cols,
            rows,
            viewers: self.fanout.len(),
            started_at: self.started_at,
            unsandboxed: !caps(self.agent).sandboxed,
            // As last read, not read now: a card is built for every list
            // poll, every viewer joining and every push, and the screen
            // watcher keeps this current, a few ms behind a quiet screen and
            // within `SCREEN_POLL` of a busy one.
            permission: self.current_permission(),
            mux: self.mux.as_ref().map(|host| host.mux.clone()),
            fitted: self.page_fitted(),
        }
    }

    /// Whether a page holds this session's size, rather than a terminal.
    pub(crate) fn page_fitted(&self) -> bool {
        self.fit.lock().is_ok_and(|fit| fit.holder.is_some())
    }

    /// The agent's own process id.
    ///
    /// Read from what the watcher last saw rather than asked for here: this
    /// runs inside `Registry::cards`, which holds the registry's lock while
    /// it builds every card, and a pairmux client run per session in there
    /// would put a process spawn per session behind that lock on every page
    /// refresh.
    fn agent_pid(&self) -> Option<u32> {
        match self.mux.is_some() {
            true => self.mux_pid.lock().ok().and_then(|pid| *pid),
            false => self.pty.process_id(),
        }
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> String {
        String::from_utf8_lossy(&self.screen_at().1).into_owned()
    }

    /// Records what `chunker` holds back; called with the emulator's lock.
    fn note_split(&self, chunker: &Utf8Chunker) {
        if let Ok(mut split) = self.split.lock()
            && split.as_slice() != chunker.held_back()
        {
            split.clear();
            split.extend_from_slice(chunker.held_back());
        }
    }

    /// The snapshot and the sequence it is exactly up to date with.
    ///
    /// Both are read under the emulator's lock, which the pty reader holds
    /// until the sequence counts what it fed (`pump`), so the screen holds
    /// every byte up to the sequence and none after it. A page that drops
    /// every output frame at or below that sequence then draws nothing
    /// twice, whichever of them were still queued for it.
    fn screen_at(&self) -> (u64, Vec<u8>) {
        self.screen_after(ModeScanner::prelude)
    }

    /// The same for a terminal somebody types at, which is told more
    /// (`ModeScanner::terminal_prelude`).
    pub(crate) fn terminal_screen(&self) -> (u64, Vec<u8>) {
        self.screen_after(ModeScanner::terminal_prelude)
    }

    /// What a viewer joining now should draw: the private modes the agent
    /// turned on, then the screen contents.
    ///
    /// The modes come first and separately because `avt::Vt::dump` emits
    /// cells only. Without the prelude a late joiner loses bracketed paste -
    /// and would then paste a multi-line prompt into Claude Code line by
    /// line, submitting the first line on its own.
    ///
    /// Last comes the start of a character the agent is in the middle of
    /// writing, whose rest is the first thing the next frame holds. The dump
    /// ends with an unfinished escape sequence for the same reason.
    fn screen_after(&self, prelude: fn(&ModeScanner) -> String) -> (u64, Vec<u8>) {
        // Held across all of it: the pump changes each of these under it.
        let vt = self.vt.lock();
        let mut screen = match self.modes.lock() {
            Ok(modes) => prelude(&modes),
            Err(_) => String::new(),
        };
        if let Ok(vt) = &vt {
            screen.push_str(&semicolon_colours(&vt.dump()));
        }
        let mut screen = screen.into_bytes();
        if let Ok(split) = self.split.lock() {
            screen.extend_from_slice(&split);
        }
        (self.seq(), screen)
    }

    /// Everything the agent has written, and the sequence that is; `None`
    /// once the oldest of it is no longer kept.
    pub(crate) fn output_from_start(&self) -> Option<(u64, Vec<u8>)> {
        let ring = self.ring.lock().ok()?;
        ring.since(0).map(|output| (ring.seq(), output))
    }

    /// The binary frame that brings a viewer up to date: an exact delta when
    /// its cursor is still buffered, a full snapshot when it is not.
    pub(crate) fn catch_up(&self, since: Option<u64>) -> Vec<u8> {
        if let Some(since) = since
            && let Ok(ring) = self.ring.lock()
            && let Some(delta) = ring.since(since)
        {
            return encode_binary(OP_OUTPUT, ring.seq(), &delta);
        }
        let (seq, screen) = self.screen_at();
        encode_binary(OP_SNAPSHOT, seq, &screen)
    }

    /// Delivers a viewer's keystrokes to the agent.
    ///
    /// A `--mux` session's pty belongs to the mirror's `pairmux attach
    /// --stream` *client*, not the agent. A stream client has no prefix key,
    /// but bytes written to its pty still pass that pty's line discipline
    /// (and, on Windows, ConPTY's input translation) before the client
    /// forwards them. `Mux::send` hands them to the program exactly.
    ///
    /// Every write that carries a viewer's bytes goes through here or
    /// `input_confirmed`, `permission::apply`'s mode changes included.
    ///
    /// Under `--mux` this queues them and returns: a worker of the session's
    /// own delivers them in order, joining whatever was typed while one
    /// `send` ran into the next (`input`), so the caller (a page's
    /// connection, which is also what writes the agent's output to that
    /// page) never waits for a pairmux process. A delivery that fails is told to
    /// every viewer, as a failed `send` always was; an error here means the
    /// session has ended. Past `input::CAPACITY` bytes waiting, this waits
    /// for room rather than drop anything.
    ///
    /// While a submit waits for its Enter (`submit`), the bytes are held and
    /// delivered, in order, right after that Enter.
    pub(crate) fn input(&self, data: &[u8]) -> Result<()> {
        let Ok(mut submitter) = self.submitter.lock() else {
            anyhow::bail!("the session has ended");
        };
        if submitter.busy {
            submitter.held.push_back(Held::Bytes(data.to_vec()));
            return Ok(());
        }
        // Under the lock, so a submit's flush cannot overtake it.
        self.deliver(data)
    }

    /// `input` without the hold: what the submit thread itself writes.
    fn deliver(&self, data: &[u8]) -> Result<()> {
        match self.input.as_ref() {
            Some(queue) => queue
                .push(data.to_vec(), Ack::Notify)
                .map_err(|_| anyhow::anyhow!("the session has ended")),
            None => self.pty.write(data),
        }
    }

    /// `input`, returning once the bytes have reached the agent - or failed
    /// to, with why - for a caller that acts on the answer. Behind a submit
    /// in flight, it waits for that submit's Enter first.
    pub(crate) fn input_confirmed(&self, data: &[u8]) -> Result<()> {
        let Ok(mut submitter) = self.submitter.lock() else {
            anyhow::bail!("the session has ended");
        };
        while submitter.busy {
            submitter = match self.submitted.wait(submitter) {
                Ok(submitter) => submitter,
                Err(_) => anyhow::bail!("the session has ended"),
            };
        }
        let Some(queue) = self.input.as_ref() else {
            return self.pty.write(data);
        };
        let (reply, outcome) = std::sync::mpsc::sync_channel(1);
        queue
            .push(data.to_vec(), Ack::Wait(reply))
            .map_err(|_| anyhow::anyhow!("the session has ended"))?;
        // Queued in order; the wait for pairmux need not hold anybody up.
        drop(submitter);
        Self::outcome(&outcome)
    }

    /// `deliver`, returning once the bytes have reached the agent.
    fn deliver_confirmed(&self, data: &[u8]) -> Result<()> {
        let Some(queue) = self.input.as_ref() else {
            return self.pty.write(data);
        };
        let (reply, outcome) = std::sync::mpsc::sync_channel(1);
        queue
            .push(data.to_vec(), Ack::Wait(reply))
            .map_err(|_| anyhow::anyhow!("the session has ended"))?;
        Self::outcome(&outcome)
    }

    fn outcome(outcome: &std::sync::mpsc::Receiver<Result<(), String>>) -> Result<()> {
        match outcome.recv() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(anyhow::anyhow!(error)),
            Err(_) => anyhow::bail!("the session has ended"),
        }
    }

    /// Sends composed text as one unit. When the agent has bracketed paste
    /// on, the markers tell it this is pasted rather than typed, so a
    /// multi-line prompt arrives whole instead of submitting each line.
    ///
    /// Markers and text are one write, so nothing another viewer types can
    /// land between them.
    pub(crate) fn paste(&self, data: &str) -> Result<()> {
        self.input(&self.pasted(data))
    }

    /// `data` as a paste is written: in bracketed-paste markers when the
    /// agent has that mode on.
    fn pasted(&self, data: &str) -> Vec<u8> {
        let bracketed = self
            .modes
            .lock()
            .map(|modes| modes.modes().bracketed_paste)
            .unwrap_or(false);
        if bracketed {
            let mut pasted = Vec::with_capacity(data.len() + 12);
            pasted.extend_from_slice(b"\x1b[200~");
            pasted.extend_from_slice(data.as_bytes());
            pasted.extend_from_slice(b"\x1b[201~");
            pasted
        } else {
            data.as_bytes().to_vec()
        }
    }

    /// Sends composed text and submits it: the page's send button. The text
    /// goes as `paste` does; the Enter follows once the agent has taken the
    /// text (`submit::enter_due`), which is what Codex needs - an Enter
    /// right behind a paste is a line break in it to Codex. Line breaks at
    /// the end of the text are dropped, so the Enter is the only one.
    ///
    /// Returns at once; a thread of the session's own does the waiting, so
    /// the page's connection keeps writing output meanwhile. Whatever is
    /// typed or sent before the Enter is written waits for it and follows
    /// in order (`input`), another submit included.
    pub(crate) fn submit(&self, data: &str) -> Result<()> {
        let text = submit::trimmed(data).to_owned();
        let Ok(mut submitter) = self.submitter.lock() else {
            anyhow::bail!("the session has ended");
        };
        if submitter.busy {
            submitter.held.push_back(Held::Submit(text));
            return Ok(());
        }
        let Some(me) = self.me.get().and_then(Weak::upgrade) else {
            anyhow::bail!("the session has ended");
        };
        submitter.busy = true;
        drop(submitter);
        let started = thread::Builder::new()
            .name(format!("alc-submit-{}", self.id))
            .spawn(move || me.run_submits(text));
        if let Err(error) = started {
            self.end_submits();
            return Err(error).context("failed to start the session's send thread");
        }
        Ok(())
    }

    /// Submits `text`, then delivers what was held meanwhile, submitting
    /// each held prompt in its turn, until nothing is left.
    fn run_submits(self: Arc<Self>, mut text: String) {
        'next: loop {
            if self.submit_one(&text).is_err() {
                self.notify(NoticeLevel::Error, "the agent is no longer accepting input");
            }
            let Ok(mut submitter) = self.submitter.lock() else {
                return;
            };
            while let Some(held) = submitter.held.pop_front() {
                match held {
                    Held::Bytes(bytes) => {
                        if self.deliver(&bytes).is_err() {
                            self.notify(
                                NoticeLevel::Error,
                                "the agent is no longer accepting input",
                            );
                        }
                    }
                    Held::Submit(next) => {
                        text = next;
                        continue 'next;
                    }
                }
            }
            submitter.busy = false;
            drop(submitter);
            self.submitted.notify_all();
            return;
        }
    }

    /// Marks no submit in flight, delivering what was held.
    fn end_submits(&self) {
        if let Ok(mut submitter) = self.submitter.lock() {
            submitter.busy = false;
            for held in std::mem::take(&mut submitter.held) {
                let _ = match held {
                    Held::Bytes(bytes) => self.deliver(&bytes),
                    Held::Submit(text) => self.deliver(&self.pasted(&text)),
                };
            }
        }
        self.submitted.notify_all();
    }

    /// One prompt: its text, the wait `submit::enter_due` decides, Enter.
    fn submit_one(&self, text: &str) -> Result<()> {
        let needle = submit::needle(text);
        let echoes = |rows: Option<Vec<String>>| match (&needle, rows) {
            (Some(needle), Some(rows)) => submit::count(&rows, needle),
            _ => 0,
        };
        let before = echoes(needle.as_ref().and_then(|_| self.visible_rows()));

        let watch = &self.output_watch;
        watch.waiting.fetch_add(1, Ordering::AcqRel);
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _waiting = Waiting(&watch.waiting);
        let start = watch.last.lock().map(|last| last.1).unwrap_or(0);

        if !text.is_empty() {
            self.deliver_confirmed(&self.pasted(text))?;
        }
        let written = Instant::now();
        loop {
            let Ok((last, chunks)) = watch.last.lock().map(|last| *last) else {
                break;
            };
            // Only output since the text went in can be its echo.
            let output = (chunks > start).then_some(last).flatten();
            let echoed =
                output.is_some() && needle.is_some() && echoes(self.visible_rows()) > before;
            let seen = submit::Seen {
                written,
                last_output: output,
                echoed,
            };
            let Some(due) = submit::enter_due(seen, Instant::now()) else {
                break;
            };
            let Ok(guard) = watch.last.lock() else {
                break;
            };
            if guard.1 != chunks {
                continue;
            }
            let wait = due.saturating_duration_since(Instant::now());
            if watch.cond.wait_timeout(guard, wait).is_err() {
                break;
            }
        }
        self.deliver(b"\r")
    }

    /// Puts the session at a browser viewer's size, if that viewer holds it
    /// or asks to `take` it.
    ///
    /// The same rule for both kinds of session, and the reason a page's
    /// plain resize frame is not simply honoured: whoever acted on the size
    /// last holds it, and a page that is not holding it - because a terminal
    /// took it back, or another page took it - draws the session's real grid
    /// framed instead of moving it. A frame without `take` from such a page
    /// is ignored; only the holder's own resizes, or a deliberate take ("Fit
    /// to this page", which `--mux` pages do as they open), move the grid.
    ///
    /// Under `--mux` resizing this pty is the whole mechanism. The pty's
    /// child is the mirror's `pairmux attach --stream` client, so it sees the
    /// new size, reports it, and as the only sizing client makes the
    /// terminal exactly this - which keeps the hub's emulator the agent's
    /// size, the property the permission probe relies on (see `mux`).
    /// Nothing is redrawn into the mirror for it: the agent is sent
    /// `SIGWINCH` and repaints if it wants to, as under a plain session's
    /// pty, so the scrubber still sees only the agent's own bytes.
    ///
    /// Several operator pages on one session take turns the same way: the
    /// page that took the size last holds it, and the one it took it from is
    /// told (`Size::holder`) and draws framed until it takes it back.
    ///
    /// The clamps match `Mux::create`'s `--size`, so a phone cannot ask for
    /// a terminal narrower than the agent can draw in.
    pub(crate) fn resize_from_viewer(
        &self,
        viewer: Option<u64>,
        cols: u16,
        rows: u16,
        take: bool,
    ) -> Result<()> {
        let Some(viewer) = viewer else {
            return Ok(());
        };
        let Ok(mut fit) = self.fit.lock() else {
            return Ok(());
        };
        let held = fit.holder == Some(viewer);
        if !take && !held {
            return Ok(());
        }
        fit.holder = Some(viewer);
        self.set_size_noting(cols, rows, !held, fit.holder)
    }

    /// Hands the session's size back to the terminal, if `viewer` (or, with
    /// `None`, any page) was holding it: "Give the size back".
    ///
    /// The size handed back is the one a terminal last stated. Under
    /// `--mux` that terminal may have detached since; the terminal then sits
    /// at the size it last had, which is still the most useful answer
    /// available, and the next terminal to attach or resize states its own.
    pub(crate) fn release_viewer(&self, viewer: Option<u64>) -> Result<()> {
        let Ok(mut fit) = self.fit.lock() else {
            return Ok(());
        };
        let mine = fit.holder.is_some() && (viewer.is_none() || fit.holder == viewer);
        if !mine {
            return Ok(());
        }
        fit.holder = None;
        let (cols, rows) = fit.terminal;
        self.set_size_noting(cols, rows, true, None)
    }

    /// A page's connection ended - a closed tab, a laptop that went to
    /// sleep, a network that dropped.
    ///
    /// For a plain session that hands the size back, as `release_viewer`
    /// does: the launching terminal is sitting right there drawing the one
    /// pty, and leaving it at the size of a page nobody is looking at would
    /// leave it wrapped for nothing.
    ///
    /// Under `--mux` it moves nothing. The page is what somebody asking for
    /// `--mux` is using, and a connection that blinked is not a decision:
    /// resizing the agent because a phone locked its screen would make it
    /// redraw twice for a reconnect that takes it straight back. The holder
    /// is left naming the page too, since the terminal is still the size it
    /// set. Only an explicit "Give the size back" or a terminal acting moves
    /// it.
    pub(crate) fn viewer_left(&self, viewer: u64) -> Result<()> {
        if self.mux.is_some() {
            return Ok(());
        }
        self.release_viewer(Some(viewer))
    }

    /// Puts the session at a local terminal's size, taking it from a page
    /// that held it.
    ///
    /// The mirror image of `resize_from_viewer`, and the reason there are
    /// two methods rather than one: which side is asking decides how the
    /// answer is honoured, and a single `resize` could not tell them apart.
    /// The transports already can - a `ClientFrame` is a browser and a
    /// `CtlRequest` is the local `alc` process - so the distinction is made
    /// at the call sites and named here. A terminal does not ask to take the
    /// size; stating one is acting on it, so it always takes.
    ///
    /// For a plain session this is the relay's terminal. Under `--mux` it is
    /// a terminal attached as its own pairmux client (`attach_mux`), which
    /// keeps `--ignore-size` and so never sizes anything itself: the hub
    /// resizes the *mirror* to it instead, which keeps the mirror the only
    /// sizing client and exactly the terminal's size, and the user's
    /// terminal then simply fits.
    pub(crate) fn resize_from_terminal(&self, cols: u16, rows: u16) -> Result<()> {
        let Ok(mut fit) = self.fit.lock() else {
            return Ok(());
        };
        fit.terminal = (cols, rows);
        let was_held = fit.holder.take().is_some();
        self.set_size_noting(cols, rows, was_held, None)
    }

    /// The height a terminal last stated, whoever holds the size now.
    pub(crate) fn terminal_rows(&self) -> u16 {
        self.fit.lock().map_or(0, |fit| fit.terminal.1)
    }

    /// Resizes the pty and tells every viewer, ahead of anything drawn for
    /// the new size. `holder` is who holds the session's size after this; a change of holder is told even when the grid did not move,
    /// since a page needs to know it lost (or got) the size. Called with
    /// `fit` held by every path that changes the holder.
    fn set_size_noting(
        &self,
        cols: u16,
        rows: u16,
        holder_changed: bool,
        holder: Option<u64>,
    ) -> Result<()> {
        let cols = cols.max(20);
        let rows = rows.max(4);
        let unchanged = self.size.lock().is_ok_and(|size| *size == (cols, rows));
        // Told to every viewer before the pty moves, so it is queued ahead of
        // anything the agent draws for the new size. A page that learned the
        // size from its five-second poll instead spent up to five seconds
        // writing a redraw for the new width into a grid of the old one, and
        // the wrapped lines that left behind never went away.
        if (!unchanged || holder_changed)
            && let Ok(rendered) = serde_json::to_string(&ServerFrame::Size {
                cols,
                rows,
                fitted: holder.is_some(),
                holder,
            })
        {
            self.fanout.broadcast(Frame::Text(rendered));
        }
        self.pty.resize(cols, rows)?;
        if let Ok(mut vt) = self.vt.lock() {
            vt.resize(usize::from(cols), usize::from(rows));
        }
        if let Ok(mut size) = self.size.lock() {
            *size = (cols, rows);
        }
        if !unchanged || holder_changed {
            self.list_changed();
        }
        Ok(())
    }

    /// Stops the agent.
    ///
    /// For a `--mux` session this must go through pairmux. `PtyHost::kill`
    /// signals the pty's direct child, which under `--mux` is the mirror's
    /// own `pairmux attach` client: signalling it ends the mirror, reports
    /// success, and leaves the agent running unattended - which would turn
    /// `alc kill`, `alc hub stop --drain` and the page's stop button into
    /// three controls that say they stopped something and did not.
    ///
    /// Two steps, and the order is the point. A hangup to the agent's own
    /// process lets it die on its own terms, and pairmux records that it was
    /// signalled, so the card can say the session was stopped rather than
    /// shrugging at it. `pairmux kill` outright would record nothing. The
    /// watcher takes it from here: it reads the status and stops the session,
    /// either because the agent is now dead, or because `killing` says an
    /// agent that ignored the first request has had its turn. Windows has no
    /// hangup to send, so it goes straight to the second step.
    pub(crate) fn kill(&self) -> Result<()> {
        let Some(host) = self.mux.as_ref() else {
            return self.pty.kill();
        };
        if let Ok(mut killing) = self.killing.lock() {
            killing.get_or_insert_with(std::time::Instant::now);
        }
        // Looking often from now on, until the agent has gone or its grace
        // has (`next_look`).
        self.wake();
        // Asked for when it is not known yet: `pairmux kill` in its place
        // would stop the agent just as well and leave the card no answer.
        #[cfg(unix)]
        if let Some(pid) = self
            .mux_pid
            .lock()
            .ok()
            .and_then(|pid| *pid)
            .or_else(|| host.mux.probe(&host.binary).and_then(|snap| snap.pid))
            && host.mux.hangup(pid).is_ok()
        {
            return Ok(());
        }
        host.mux.stop(&host.binary)
    }

    /// Stops a `--mux` session's terminal now, without waiting for the
    /// watcher to get to it.
    ///
    /// Only for a hub that is shutting down: the watcher is the one that
    /// normally does this, after reading how the agent died, and it will not
    /// outlive the process. Stopping a terminal that has already gone is an
    /// error nobody needs to hear about.
    pub(crate) fn end_mux(&self) {
        if let Some(host) = self.mux.as_ref() {
            let _ = host.mux.stop(&host.binary);
        }
    }

    pub(crate) fn has_exited(&self) -> bool {
        self.status.lock().is_ok_and(|status| status.exit.is_some())
    }

    pub(crate) fn subscribe(&self) -> Subscription {
        let subscription = self.fanout.subscribe();
        // The card counts its viewers.
        self.list_changed();
        subscription
    }

    pub(crate) fn unsubscribe(&self, id: u64) {
        self.fanout.unsubscribe(id);
        self.list_changed();
    }

    /// Puts this card in a session list (`Registry::insert`).
    pub(crate) fn list_on(&self, signal: Arc<ListSignal>) {
        let _ = self.list.set(signal);
    }

    /// Tells the session list this card may have changed; called after the
    /// change. Returns the list's new generation, 0 when in no list.
    fn list_changed(&self) -> u64 {
        self.list.get().map_or(0, |signal| signal.bump())
    }

    pub(crate) fn notify(&self, level: NoticeLevel, message: impl Into<String>) {
        let frame = ServerFrame::Notice {
            level,
            message: message.into(),
        };
        if let Ok(rendered) = serde_json::to_string(&frame) {
            self.fanout.broadcast(Frame::Text(rendered));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The watcher returns on its own once the agent has exited; this is
        // for a session dropped before that ever happened.
        self.screen.close();
    }
}

/// The card a viewer is pushed when the agent's model or activity, the
/// session's name or its permission mode changes. A plain pty session
/// running the platform shell, so it runs on every CI target.
#[cfg(test)]
mod card_push {
    use super::*;
    use crate::remote::caps::{Confidence, SafetyRung};
    use std::ffi::OsString;

    /// Ends the stand-in agent however the test ends.
    struct Running(Arc<Session>);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    /// A session whose agent prints `line` once and then waits, as `agent`.
    /// Four rows tall, the least a session can be, so that the line is
    /// within the bottom rows the permission probe reads.
    fn running(agent: Agent, line: Option<&str>, permission: PermState) -> Running {
        let printed = line.unwrap_or("ready");
        running_script(
            agent,
            &format!("echo {printed}& ping -n 60 127.0.0.1 >nul"),
            &format!("printf '%s\n' '{printed}'; sleep 60"),
            permission,
        )
    }

    /// A session whose agent runs `windows` under `cmd /c`, or `unix` under
    /// `sh -c`.
    fn running_script(agent: Agent, windows: &str, unix: &str, permission: PermState) -> Running {
        let mut spec = LaunchSpec::for_test();
        spec.agent = agent;
        spec.model = Some("launch-model".to_owned());
        #[cfg(windows)]
        let program = {
            let _ = unix;
            spec.args = ["/d", "/c", windows].iter().map(OsString::from).collect();
            PathBuf::from(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()))
        };
        #[cfg(not(windows))]
        let program = {
            let _ = windows;
            spec.args = ["-c", unix].iter().map(OsString::from).collect();
            PathBuf::from("/bin/sh")
        };
        let command = PtyCommand::agent(&program, &spec);
        let cwd = std::env::temp_dir();
        let session = Session::start(
            SessionSpec {
                id: "claude-CARDPUSH01".to_owned(),
                name: "claude@test".to_owned(),
                cols: 100,
                rows: 4,
                scrollback_bytes: 64 * 1024,
                permission,
            },
            command,
            spec,
            &cwd,
            SessionGuards::none(),
            None,
        )
        .unwrap();
        Running(session)
    }

    /// The card frames told to `viewer` so far, as parsed JSON.
    fn cards(viewer: &Subscription) -> Vec<serde_json::Value> {
        viewer
            .rx
            .try_iter()
            .filter_map(|frame| match frame.as_ref() {
                Frame::Text(text) => serde_json::from_str::<serde_json::Value>(text).ok(),
                _ => None,
            })
            .filter(|value| value["t"] == "card")
            .collect()
    }

    /// Waits for at least one card frame, generous because spawning a
    /// process can take seconds on a loaded Windows machine.
    fn wait_for_cards(viewer: &Subscription) -> Vec<serde_json::Value> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut seen = Vec::new();
        while std::time::Instant::now() < deadline {
            seen.extend(cards(viewer));
            if !seen.is_empty() {
                // Anything else told in the same breath.
                thread::sleep(SCREEN_POLL * 3);
                seen.extend(cards(viewer));
                return seen;
            }
            thread::sleep(Duration::from_millis(20));
        }
        seen
    }

    #[test]
    fn activity_changes_reach_both_sockets_and_end_with_the_agent() {
        let session = running(Agent::Goose, None, PermState::unknown());
        let session = &session.0;
        let viewer = session.subscribe();
        let list = Arc::new(ListSignal::default());
        session.list_on(Arc::clone(&list));

        assert!(!session.observe_activity(None));
        assert!(session.observe_activity(Some(AgentActivity::Working)));
        assert!(!session.observe_activity(Some(AgentActivity::Working)));
        assert!(session.observe_activity(Some(AgentActivity::Blocked)));
        assert!(session.observe_activity(None));
        assert!(session.observe_activity(Some(AgentActivity::Idle)));
        session.record_exit(ExitInfo {
            code: Some(0),
            signal: None,
        });
        // A peek that started before the exit, but only now came back.
        assert!(!session.observe_activity(Some(AgentActivity::Working)));

        let told = cards(&viewer);
        assert_eq!(told.len(), 5, "{told:?}");
        assert_eq!(list.current(), 5);
        assert_eq!(told[0]["session"]["activity"], "working");
        assert_eq!(told[1]["session"]["activity"], "blocked");
        assert!(told[2]["session"].get("activity").is_none());
        assert_eq!(told[3]["session"]["activity"], "idle");
        assert_eq!(told[4]["gen"], 5);
        assert_eq!(told[4]["session"]["state"], "exited");
        assert!(told[4]["session"].get("activity").is_none());
        assert_eq!(session.card().activity, None);
    }

    #[test]
    fn a_new_model_is_pushed_once_and_a_repeat_is_not() {
        let session = running(Agent::Goose, None, PermState::unknown());
        let session = &session.0;
        let viewer = session.subscribe();
        assert_eq!(session.card().model.as_deref(), Some("launch-model"));

        assert!(session.observe_model(Some("gpt-5.5"), Some("high")));
        let told = cards(&viewer);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0]["session"]["model"], "gpt-5.5");
        assert_eq!(told[0]["session"]["effort"], "high");
        assert_eq!(session.card().model.as_deref(), Some("gpt-5.5"));
        assert_eq!(session.card().effort.as_deref(), Some("high"));

        // The same again: nothing changed, nothing told.
        assert!(!session.observe_model(Some("gpt-5.5"), Some("high")));
        // A source that names only an effort keeps the model.
        assert!(!session.observe_model(None, Some("high")));
        assert!(cards(&viewer).is_empty());
        assert!(session.observe_model(None, Some("low")));
        let told = cards(&viewer);
        assert_eq!(told.len(), 1);
        assert_eq!(told[0]["session"]["model"], "gpt-5.5");
        assert_eq!(told[0]["session"]["effort"], "low");
    }

    #[test]
    fn a_rename_and_a_permission_change_are_pushed_and_a_no_op_is_not() {
        let session = running(Agent::Goose, None, PermState::unknown());
        let session = &session.0;
        let viewer = session.subscribe();

        session.rename("reviewer".to_owned());
        session.rename("reviewer".to_owned());
        let told = cards(&viewer);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0]["session"]["name"], "reviewer");

        let state = PermState::launched(caps(Agent::Goose), SafetyRung::Ask);
        session.set_permission(state.clone());
        session.set_permission(state);
        let told = cards(&viewer);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0]["session"]["permission"]["rung"], "ask");
    }

    #[test]
    fn a_model_change_on_screen_reaches_the_card_and_every_viewer() {
        let session = running(
            Agent::Claude,
            Some("Set model to Sonnet 4.5 for this session only"),
            PermState::unknown(),
        );
        let session = &session.0;
        let viewer = session.subscribe();
        let told = wait_for_cards(&viewer);
        assert_eq!(told.len(), 1, "one line is one change: {told:?}");
        assert_eq!(told[0]["session"]["model"], "Sonnet 4.5");
        assert_eq!(session.card().model.as_deref(), Some("Sonnet 4.5"));
    }

    #[test]
    fn a_launched_mode_follows_the_status_line_when_it_names_another() {
        let session = running(
            Agent::Claude,
            Some("  accept edits on (shift+tab to cycle)"),
            PermState::launched(caps(Agent::Claude), SafetyRung::Ask),
        );
        let session = &session.0;
        let viewer = session.subscribe();
        let told = wait_for_cards(&viewer);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0]["session"]["permission"]["rung"], "auto-edit");
        assert_eq!(told[0]["session"]["permission"]["confidence"], "reported");
        let card = session.card();
        assert_eq!(card.permission.rung, Some(SafetyRung::AutoEdit));
        assert_eq!(card.permission.confidence, Confidence::Reported);
    }

    /// Claude Code names plan mode on its status line and its default mode
    /// not at all: the name going away is the agent possibly back in `ask`,
    /// and every viewer is told the chip no longer knows - the mode it saw,
    /// marked as unconfirmed - instead of being left with "plan".
    #[test]
    fn a_mode_name_that_leaves_the_screen_is_pushed_as_no_longer_known() {
        let session = running_script(
            Agent::Claude,
            "echo   plan mode on (shift+tab to cycle)& ping -n 3 127.0.0.1 >nul& cls& ping -n 60 127.0.0.1 >nul",
            "printf '  plan mode on (shift+tab to cycle)\n'; sleep 2; printf '\\033[2J\\033[H'; sleep 60",
            PermState::launched(caps(Agent::Claude), SafetyRung::Ask),
        );
        let session = &session.0;
        let viewer = session.subscribe();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let mut told: Vec<serde_json::Value> = Vec::new();
        while std::time::Instant::now() < deadline
            && !told
                .iter()
                .any(|card| card["session"]["permission"]["confidence"] == "assumed")
        {
            told.extend(cards(&viewer));
            thread::sleep(Duration::from_millis(20));
        }
        let modes: Vec<String> = told
            .iter()
            .map(|card| {
                let permission = &card["session"]["permission"];
                format!(
                    "{} {}",
                    permission["rung"].as_str().unwrap_or_default(),
                    permission["confidence"].as_str().unwrap_or_default()
                )
            })
            .collect();
        assert_eq!(modes, ["plan reported", "plan assumed"], "{told:?}");
        assert_eq!(session.card().permission.confidence, Confidence::Assumed);
    }

    /// Waits until the watcher has read the screen at least once.
    fn first_read(session: &Session) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while session.screen_cost().0 == 0 && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(session.screen_cost().0 > 0, "the screen was never read");
    }

    /// An agent that has printed and gone quiet costs the watcher nothing:
    /// no read and no wake-up, however long it waits.
    #[test]
    fn an_idle_session_costs_the_screen_watcher_nothing() {
        let started = Instant::now();
        let session = running(Agent::Claude, None, PermState::unknown());
        let session = &session.0;
        // Woken late from every pacing nap, as a loaded machine can wake it.
        session.watcher_scheduled_late(Duration::from_millis(400));
        // Idle starts once the stand-in has printed all it will print (its
        // last line, `ready`, is on the screen: the console's title comes in
        // a burst of its own before it, and a loaded machine can hold the
        // line back for longer than any fixed wait) and the watcher has read
        // it and is asleep waiting for more. Not a time after the first
        // read: until then the watcher is catching up, which is not idle.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !(session.snapshot().contains("ready") && session.watcher_caught_up()) {
            assert!(
                Instant::now() < deadline,
                "the stand-in's line was never read: {:?}",
                session.watcher_log(started)
            );
            thread::sleep(Duration::from_millis(20));
        }
        let (seq_before, before) = (session.seq(), session.screen_cost());
        thread::sleep(Duration::from_millis(1500));
        let (seq_after, after) = (session.seq(), session.screen_cost());
        assert_eq!(seq_before, seq_after, "the stand-in printed again");
        assert_eq!(
            before,
            after,
            "(reads, wakes) while idle; watcher: {:?}",
            session.watcher_log(started)
        );
    }

    /// An agent printing without pause is read no more often than the old
    /// 150 ms clock read it, and still read: at most one read per
    /// `SCREEN_POLL` plus the burst, and about one wake-up per read.
    ///
    /// Counted, not timed: the bound is the number of ticks a 150 ms clock
    /// could have made in the time that really passed between the two counts,
    /// so a loaded machine that stretches the window raises the bound with
    /// it, and can only lower the watcher's count. (This compared the CPU
    /// cycles of the watcher with a stand-in clock's, which load moves: a
    /// read is the same `read_rows` either way, so the count of reads is the
    /// count of work.)
    #[test]
    fn a_streaming_session_is_read_no_more_often_than_the_old_clock() {
        let session = running_script(
            Agent::Claude,
            "for /L %i in (1,1,10000000) do @echo streaming line %i",
            "i=0; while :; do echo streaming line $i; i=$((i+1)); done",
            PermState::unknown(),
        );
        let session = &session.0;
        first_read(session);
        // Past the burst a stream starts with (`SCREEN_BURST`): what is
        // compared is the steady state, which is what a busy agent costs.
        thread::sleep(SCREEN_POLL * (SCREEN_BURST + 2));
        let started = std::time::Instant::now();
        let (reads, wakes) = session.screen_cost();
        let seq = session.seq();
        thread::sleep(Duration::from_millis(3000));
        let (reads_after, wakes_after) = session.screen_cost();
        let elapsed = started.elapsed();
        assert!(session.seq() > seq, "the stand-in stopped streaming");
        let (reads, wakes) = (reads_after - reads, wakes_after - wakes);
        // The ticks the old clock made in that time, counting one at each
        // end: a read at every one of them was what it cost.
        let clock = u64::try_from(elapsed.as_millis() / SCREEN_POLL.as_millis()).unwrap() + 1;
        eprintln!(
            "screen watcher over {elapsed:?} of streaming: {reads} reads, {wakes} wake-ups; \
             the old clock: {clock} ticks"
        );
        assert!(reads >= 2, "a streaming screen is still read: {reads}");
        assert!(
            reads <= clock + u64::from(SCREEN_BURST),
            "{reads} reads in {elapsed:?}, the clock read at most {clock}"
        );
        assert!(
            wakes <= 2 * (clock + u64::from(SCREEN_BURST)),
            "{wakes} wake-ups for {reads} reads in {elapsed:?}"
        );
    }
}

#[cfg(test)]
mod screen_pace {
    use super::*;

    #[test]
    fn a_burst_is_read_at_once_and_then_paced_at_the_old_clock() {
        let start = Instant::now();
        let mut pacer = ScreenPacer::new(start);
        for _ in 0..SCREEN_BURST {
            assert_eq!(pacer.take(start), Duration::ZERO);
        }
        assert_eq!(pacer.take(start), SCREEN_POLL);
        let later = start + Duration::from_millis(100);
        assert_eq!(pacer.take(later), SCREEN_POLL - Duration::from_millis(100));
        assert_eq!(pacer.take(start + SCREEN_POLL), Duration::ZERO);
        assert!(pacer.take(start + SCREEN_POLL) > Duration::ZERO);
    }

    #[test]
    fn reads_never_average_more_than_one_per_poll() {
        // A watcher that reads whenever it is allowed to, for ten seconds of
        // simulated time, stepping a millisecond at a time.
        let start = Instant::now();
        let mut pacer = ScreenPacer::new(start);
        let mut reads = 0_u64;
        let span = Duration::from_secs(10);
        let mut now = start;
        while now < start + span {
            if pacer.take(now).is_zero() {
                reads += 1;
            }
            now += Duration::from_millis(1);
        }
        let clock = u64::try_from(span.as_millis() / SCREEN_POLL.as_millis()).unwrap();
        assert!(
            reads <= clock + u64::from(SCREEN_BURST),
            "{reads} reads in {span:?}, the clock read {clock}"
        );
        assert!(reads >= clock, "{reads} reads in {span:?}");
    }

    #[test]
    fn a_quiet_spell_refills_the_burst() {
        let start = Instant::now();
        let mut pacer = ScreenPacer::new(start);
        for _ in 0..SCREEN_BURST {
            pacer.take(start);
        }
        let rested = start + SCREEN_POLL * (SCREEN_BURST + 3);
        for _ in 0..SCREEN_BURST {
            assert_eq!(pacer.take(rested), Duration::ZERO);
        }
        assert!(pacer.take(rested) > Duration::ZERO);
    }

    #[test]
    fn the_signal_waits_until_marked_and_lets_go_when_closed() {
        let signal = Arc::new(ScreenSignal::default());
        signal.mark();
        signal.mark();
        // Two marks before a look are one change, and nothing was waited for.
        assert_eq!(signal.wait(), Some(false));
        let waiter = {
            let signal = Arc::clone(&signal);
            thread::spawn(move || signal.wait())
        };
        thread::sleep(Duration::from_millis(50));
        assert!(!waiter.is_finished(), "a wait with no change returned");
        signal.mark();
        assert_eq!(waiter.join().unwrap(), Some(true));
        let waiter = {
            let signal = Arc::clone(&signal);
            thread::spawn(move || signal.wait())
        };
        signal.close();
        assert_eq!(waiter.join().unwrap(), None);
    }

    /// A return from the wait with no change and no close - a spurious
    /// wake-up, stood in for here by a bare notify - sends the watcher
    /// straight back to waiting: it is not a wake, and the change after it
    /// is still seen. Only the real one is counted.
    #[test]
    fn a_spurious_return_from_the_wait_is_not_a_wake() {
        let signal = Arc::new(ScreenSignal::default());
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !done() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(2));
            }
        };
        let waiter = {
            let signal = Arc::clone(&signal);
            thread::spawn(move || signal.wait())
        };
        until("the watcher to wait", &|| {
            signal.asleep.load(Ordering::Acquire) && signal.looks.load(Ordering::Acquire) > 0
        });
        let looked = signal.looks.load(Ordering::Acquire);
        {
            // Under the lock, as `mark` does: the watcher is in the wait.
            let _held = signal.closed.lock().unwrap();
            signal.cond.notify_all();
        }
        until("the watcher to look again", &|| {
            signal.looks.load(Ordering::Acquire) > looked
        });
        assert!(!waiter.is_finished(), "a wait with no change returned");
        assert_eq!(signal.wakes.load(Ordering::Acquire), 0, "counted as a wake");

        signal.mark();
        assert_eq!(waiter.join().unwrap(), Some(true));
        assert_eq!(signal.wakes.load(Ordering::Acquire), 1);

        // And a close still ends a wait that a spurious return interrupted.
        let waiter = {
            let signal = Arc::clone(&signal);
            thread::spawn(move || signal.wait())
        };
        until("the watcher to wait again", &|| {
            signal.asleep.load(Ordering::Acquire)
        });
        {
            let _held = signal.closed.lock().unwrap();
            signal.cond.notify_all();
        }
        signal.close();
        assert_eq!(waiter.join().unwrap(), None);
        assert_eq!(signal.wakes.load(Ordering::Acquire), 2);
    }
}

#[cfg(test)]
mod cadence {
    use super::*;

    fn running() -> Watching {
        Watching {
            pid_known: true,
            ..Watching::default()
        }
    }

    #[test]
    fn a_session_that_is_simply_running_is_looked_at_rarely() {
        assert_eq!(next_look(running()), MUX_IDLE_POLL);
        assert!(MUX_IDLE_POLL >= Duration::from_secs(5));
    }

    #[test]
    fn output_wakes_a_reporting_session_and_one_quiet_look_ends_the_burst() {
        let mut watching = Watching {
            hooks_active: true,
            ..running()
        };
        let on_output = |watching| {
            next_look(Watching {
                output_pending: true,
                ..watching
            })
        };
        assert_eq!(next_look(watching), MUX_IDLE_POLL);
        // Even a burst of keys just after a quiet look leaves a full
        // second between looks. More output cannot undo the backoff.
        assert_eq!(on_output(watching), Duration::from_secs(1));
        for seconds in [1, 2, 4, 4] {
            watching.after_look(true, false);
            assert_eq!(next_look(watching), Duration::from_secs(seconds));
            assert_eq!(on_output(watching), next_look(watching));
        }
        // A new activity starts over. Then a last look after the output
        // stops picks up the CLI's final report and lets the watcher rest.
        watching.after_look(true, true);
        assert_eq!(next_look(watching), MUX_ACTIVE_POLL);
        watching.after_look(false, true);
        assert_eq!(next_look(watching), MUX_IDLE_POLL);
        watching.after_look(true, false);
        assert_eq!(next_look(watching), MUX_ACTIVE_POLL);
        watching.after_look(false, false);
        assert_eq!(next_look(watching), MUX_IDLE_POLL);
    }

    #[test]
    fn a_terminal_without_hooks_keeps_its_pace_even_while_printing() {
        let mut watching = running();
        for changed in [false, true, false, false] {
            watching.after_look(true, changed);
            assert_eq!(next_look(watching), MUX_IDLE_POLL);
            assert_eq!(
                next_look(Watching {
                    output_pending: true,
                    ..watching
                }),
                MUX_IDLE_POLL
            );
        }
    }

    #[test]
    fn output_never_moves_a_pid_check_a_retry_or_a_kill() {
        let busy = Watching {
            hooks_active: true,
            output_pending: true,
            active_looks: 3,
            ..running()
        };
        assert_eq!(next_look(busy), MUX_ACTIVE_POLL_MAX);
        assert_eq!(
            next_look(Watching {
                pid_known: false,
                ..busy
            }),
            MUX_POLL
        );
        assert_eq!(
            next_look(Watching {
                unanswered: 1,
                ..busy
            }),
            MUX_POLL
        );
        let killing = Watching {
            killing_for: Some(HANGUP_GRACE - Duration::from_millis(50)),
            ..busy
        };
        assert_eq!(next_look(killing), Duration::from_millis(60));
    }

    #[test]
    fn a_missing_pid_or_a_missed_answer_is_looked_at_again_soon() {
        let no_pid = Watching {
            pid_known: false,
            ..running()
        };
        assert_eq!(next_look(no_pid), MUX_POLL);
        for unanswered in 1..UNANSWERED_PROBES {
            let missed = Watching {
                unanswered,
                ..running()
            };
            assert_eq!(next_look(missed), MUX_POLL);
        }
    }

    /// During a hangup's grace the watcher looks often, and its looks land
    /// just after the grace ends rather than up to a whole interval later -
    /// that is when an agent that ignored the hangup is stopped.
    #[test]
    fn a_kill_is_watched_closely_and_escalated_on_time() {
        let killing = |since: u64| Watching {
            killing_for: Some(Duration::from_millis(since)),
            ..running()
        };
        assert_eq!(next_look(killing(0)), KILL_POLL);
        let grace = u64::try_from(HANGUP_GRACE.as_millis()).unwrap();
        let near = next_look(killing(grace - 100));
        assert!(near <= Duration::from_millis(110), "{near:?}");
        assert!(near > Duration::from_millis(100), "{near:?}");
        assert_eq!(next_look(killing(grace)), KILL_POLL);
        assert_eq!(next_look(killing(grace * 3)), KILL_POLL);
        // A kill outranks everything else.
        let both = Watching {
            pid_known: false,
            unanswered: 2,
            ..killing(0)
        };
        assert_eq!(next_look(both), KILL_POLL);
        // Every look from a kill to its escalation is at most KILL_POLL apart.
        let mut at = Duration::ZERO;
        let mut looks = 0;
        while at < HANGUP_GRACE {
            let wait = next_look(Watching {
                killing_for: Some(at),
                ..running()
            });
            assert!(wait <= KILL_POLL && !wait.is_zero());
            at += wait;
            looks += 1;
        }
        assert!(at < HANGUP_GRACE + Duration::from_millis(20), "{at:?}");
        assert!(looks <= 10, "{looks}");
    }
}

/// The size handover on a `--mux` session, against a real pairmux.
///
/// Skipped where pairmux is missing, like the live tests in `mux`. These are
/// the claims the handover makes that only a real server can check: that
/// whichever side holds the size, the mirror - and so the terminal - is
/// exactly that size, and that the holder changes only when somebody acts.
#[cfg(all(test, unix))]
mod mux_handover {
    use super::*;
    use crate::remote::mux::Launch;
    use crate::remote::mux::live::{Live, pairmux, start, start_launch, terminal, window};
    use crate::remote::wire::OP_OUTPUT;

    struct Running {
        session: Arc<Session>,
        live: Live,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.session.end_mux();
        }
    }

    /// A pairmux-backed session wired the way `Hub::create` wires one.
    fn session(id: &str, cols: u16, rows: u16) -> Option<Running> {
        let found = pairmux()?;
        let live = start(&found, id, "sleep 60", cols, rows);
        Some(wire(live, LaunchSpec::for_test(), id, cols, rows))
    }

    /// `session`, for an agent running `script` with `secret` handed to it
    /// as a credential - in its environment as `ALC_TEST_KEY`, and so in the
    /// list the scrubber masks, as every key alc injects is.
    fn agent(id: &str, script: &str, secret: &str, cols: u16, rows: u16) -> Option<Running> {
        let found = pairmux()?;
        let mut spec = LaunchSpec::for_test();
        spec.args = ["-c", script]
            .iter()
            .map(std::ffi::OsString::from)
            .collect();
        spec.set_secret_env("ALC_TEST_KEY", secret);
        let launch = Launch::agent(Path::new("/bin/sh"), &spec).unwrap();
        let live = start_launch(&found, id, &launch, Path::new("/"), cols, rows);
        Some(wire(live, spec, id, cols, rows))
    }

    fn wire(live: Live, spec: LaunchSpec, id: &str, cols: u16, rows: u16) -> Running {
        let command = live.mux.mirror_command(&live.binary);
        let temp = tempfile::tempdir().unwrap();
        let session = Session::start(
            SessionSpec {
                id: id.to_owned(),
                name: "claude@test".to_owned(),
                cols,
                rows,
                scrollback_bytes: 64 * 1024,
                permission: PermState::unknown(),
            },
            command,
            spec,
            temp.path(),
            SessionGuards::none(),
            Some(MuxHost {
                mux: live.mux.clone(),
                binary: live.binary.clone(),
                pid: live.pid,
            }),
        )
        .unwrap();
        Running { session, live }
    }

    /// Size frames told so far, as `(cols, rows, fitted, holder)`.
    fn sizes(subscription: &Subscription) -> Vec<(u64, u64, bool, Option<u64>)> {
        let mut told = Vec::new();
        while let Ok(frame) = subscription.rx.try_recv() {
            let Frame::Text(text) = frame.as_ref() else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            if value["t"] == "size" {
                told.push((
                    value["cols"].as_u64().unwrap(),
                    value["rows"].as_u64().unwrap(),
                    value["fitted"].as_bool().unwrap(),
                    value["holder"].as_u64(),
                ));
            }
        }
        told
    }

    fn held(running: &Running) -> (u16, u16, bool) {
        let card = running.session.card();
        (card.cols, card.rows, card.fitted)
    }

    #[test]
    fn the_size_changes_hands_and_the_terminal_is_always_the_holders() {
        let Some(running) = session("claude-HANDOVER01", 100, 30) else {
            return;
        };
        let live = &running.live;
        let session = &running.session;
        let watcher = session.subscribe();
        assert_eq!(window(live, (100, 30)), Some((100, 30)));
        assert_eq!(
            held(&running),
            (100, 30, false),
            "created at the terminal's size"
        );
        assert!(session.card().mux.is_some());
        assert_eq!(session.card().pid, live.pid);

        // A page opening takes the size, as a `--mux` page does.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        assert_eq!(window(live, (132, 40)), Some((132, 40)));
        assert_eq!(held(&running), (132, 40, true));
        assert_eq!(sizes(&watcher), vec![(132, 40, true, Some(7))]);
        // Its own later resizes move it without asking again.
        session.resize_from_viewer(Some(7), 120, 36, false).unwrap();
        assert_eq!(window(live, (120, 36)), Some((120, 36)));

        // The page's connection going away moves nothing under `--mux`.
        session.viewer_left(7).unwrap();
        assert_eq!(held(&running), (120, 36, true));
        assert_eq!(window(live, (120, 36)), Some((120, 36)));

        // The terminal is resized: it takes the size, and the mirror carries
        // it - the terminal is the user's size, and the page is told it no
        // longer holds it.
        sizes(&watcher);
        session.resize_from_terminal(90, 25).unwrap();
        assert_eq!(window(live, (90, 25)), Some((90, 25)));
        assert_eq!(held(&running), (90, 25, false));
        assert_eq!(sizes(&watcher), vec![(90, 25, false, None)]);

        // A page that is not holding the size cannot move it by resizing.
        session.resize_from_viewer(Some(8), 150, 50, false).unwrap();
        assert_eq!(held(&running), (90, 25, false));
        assert_eq!(window(live, (90, 25)), Some((90, 25)));

        // It takes it back by asking; a second page then takes it from the
        // first, which is told who has it now.
        session.resize_from_viewer(Some(8), 150, 50, true).unwrap();
        assert_eq!(window(live, (150, 50)), Some((150, 50)));
        sizes(&watcher);
        session.resize_from_viewer(Some(9), 110, 32, true).unwrap();
        assert_eq!(window(live, (110, 32)), Some((110, 32)));
        assert_eq!(sizes(&watcher), vec![(110, 32, true, Some(9))]);
        // The page that lost it resizing does nothing.
        session.resize_from_viewer(Some(8), 160, 48, false).unwrap();
        assert_eq!(held(&running), (110, 32, true));

        // "Give the size back" hands the terminal to the user's size.
        session.release_viewer(Some(8)).unwrap();
        assert_eq!(
            held(&running),
            (110, 32, true),
            "only the holder can let go"
        );
        session.release_viewer(Some(9)).unwrap();
        assert_eq!(window(live, (90, 25)), Some((90, 25)));
        assert_eq!(held(&running), (90, 25, false));
    }

    /// The card's exit is the agent's, read from pairmux, and stopping the
    /// session from the page leaves the reason behind.
    #[test]
    fn stopping_a_session_records_the_hangup_and_leaves_no_state() {
        let Some(running) = session("claude-HANDOVER02", 80, 24) else {
            return;
        };
        let session = &running.session;
        session.kill().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !session.has_exited() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let exit = session.card().exit.expect("the session never ended");
        assert_eq!(exit.signal.as_deref(), Some("hup"), "{exit:?}");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while Path::new(&running.live.mux.state_dir).exists()
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!Path::new(&running.live.mux.state_dir).exists());
    }

    /// A credential long enough to wrap twice on an 80-column terminal, and
    /// made of nothing the stand-in agents print otherwise.
    fn long_secret() -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";
        let tail: String = (0..170)
            .map(|at| char::from(ALPHABET[(at * 7 + at / ALPHABET.len()) % ALPHABET.len()]))
            .collect();
        format!("sk-test-{tail}")
    }

    /// Every OUTPUT payload in `frames`, in order, and whether the session
    /// told this viewer it had closed.
    fn outputs(frames: impl IntoIterator<Item = Arc<Frame>>, into: &mut Vec<u8>) -> bool {
        for frame in frames {
            match frame.as_ref() {
                Frame::Binary(bytes) if bytes.first() == Some(&OP_OUTPUT) => {
                    into.extend_from_slice(&bytes[9..]);
                }
                Frame::Close => return true,
                _ => {}
            }
        }
        false
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// Neither the secret nor any eight bytes of it - the scrubber's own
    /// floor, and short enough that no row of a wrapped copy is missed.
    fn assert_masked(what: &str, seen: &[u8], secret: &str) {
        for piece in secret.as_bytes().windows(8) {
            assert!(
                !contains(seen, piece),
                "{what} carries {:?} of the secret",
                String::from_utf8_lossy(piece)
            );
        }
    }

    /// Everything the ring holds, from the start of the session.
    fn replay(session: &Session) -> Vec<u8> {
        session.ring.lock().unwrap().since(0).unwrap()
    }

    /// Waits until the replay buffer satisfies `test`.
    fn replayed(session: &Session, test: impl Fn(&[u8]) -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if test(&replay(session)) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The gap the stream mirror closes. Under an ordinary attach, pairmux
    /// sent the mirror a row-by-row rendering of the screen on every resize
    /// and around every alternate-screen switch, and a credential that had
    /// soft-wrapped on screen was then split across rows where the scrubber
    /// could not match it. Here the agent prints a long one that wraps, and
    /// the session is resized by a page, by the user's terminal, again after
    /// the agent enters the alternate screen, and once more after it leaves:
    /// every view a viewer can get - the frames it is sent, the replay a
    /// reconnecting one is caught up from, and the snapshot a late one is
    /// drawn from - has the mask, and no piece of the key.
    #[test]
    fn a_wrapped_secret_stays_masked_through_resizes_and_the_alternate_screen() {
        let secret = long_secret();
        let Some(running) = agent(
            "claude-SCRUBWRAP1",
            "printf 'one:%s:end\\n' \"$ALC_TEST_KEY\"; read a; \
             printf '\\033[?1049halt:%s:end\\n' \"$ALC_TEST_KEY\"; read b; \
             printf '\\033[?1049lback:%s:end\\n' \"$ALC_TEST_KEY\"; read c; \
             printf 'DONE\\n'; sleep 30",
            &secret,
            80,
            24,
        ) else {
            return;
        };
        let session = &running.session;
        let live = &running.live;
        let viewer = session.subscribe();
        let mask = "*".repeat(secret.len());
        let printed = |tag: &str| format!("{tag}:{mask}:end").into_bytes();
        assert!(replayed(session, |seen| contains(seen, &printed("one"))));

        // A page takes the size, as a `--mux` page does on opening.
        session.resize_from_viewer(Some(1), 100, 30, true).unwrap();
        assert_eq!(window(live, (100, 30)), Some((100, 30)));
        // The user's terminal, attached as `alc share` attaches it, is
        // resized and takes the size back through the hub.
        let (local, _) = terminal(live, 70, 20);
        local.resize(70, 20).unwrap();
        session.resize_from_terminal(70, 20).unwrap();
        assert_eq!(window(live, (70, 20)), Some((70, 20)));

        session.input(b"a\r").unwrap();
        assert!(replayed(session, |seen| contains(seen, &printed("alt"))));
        session.resize_from_viewer(Some(1), 90, 28, true).unwrap();
        assert_eq!(window(live, (90, 28)), Some((90, 28)));
        session.input(b"b\r").unwrap();
        assert!(replayed(session, |seen| contains(seen, &printed("back"))));
        session.resize_from_viewer(Some(2), 120, 36, true).unwrap();
        assert_eq!(window(live, (120, 36)), Some((120, 36)));
        session.input(b"c\r").unwrap();
        assert!(replayed(session, |seen| contains(seen, b"DONE")));
        thread::sleep(Duration::from_millis(300));

        let mut sent = Vec::new();
        outputs(viewer.rx.try_iter(), &mut sent);
        let ring = replay(session);
        let snapshot = session.snapshot();
        assert_masked("what a viewer was sent", &sent, &secret);
        assert_masked("the replay buffer", &ring, &secret);
        assert_masked("the snapshot", snapshot.as_bytes(), &secret);
        // The masks are there in its place, and the alternate-screen switch
        // reached the viewer as the agent wrote it.
        for tag in ["alt", "back"] {
            assert!(contains(&sent, &printed(tag)), "{tag}");
        }
        assert!(contains(&ring, &printed("one")));
        assert!(contains(&sent, b"\x1b[?1049h") && contains(&sent, b"\x1b[?1049l"));
        // Nothing but what the agent wrote and its terminal echoed: the only
        // escape sequences are its own two. A rendering of the screen would
        // bring cursor addressing and attributes the agent never sent.
        let text = String::from_utf8_lossy(&ring)
            .replace("\x1b[?1049h", "")
            .replace("\x1b[?1049l", "");
        assert!(!text.contains('\x1b'), "{text:?}");
    }

    /// What `--hold-output` buys: the agent prints the credential as the
    /// very first thing it does, before the mirror can have attached, and it
    /// still reaches the session from its first byte - masked, and with
    /// nothing of pairmux's ahead of it.
    #[test]
    fn a_secret_printed_before_the_mirror_attaches_is_masked_and_nothing_is_lost() {
        let secret = long_secret();
        let Some(running) = agent(
            "claude-SCRUBFRST1",
            "printf 'first:%s:end\\n' \"$ALC_TEST_KEY\"; sleep 30",
            &secret,
            80,
            24,
        ) else {
            return;
        };
        let session = &running.session;
        let mask = "*".repeat(secret.len());
        let expected = format!("first:{mask}:end\r\n").into_bytes();
        assert!(replayed(session, |seen| seen.len() >= expected.len()));
        let ring = replay(session);
        assert!(
            ring.starts_with(&expected),
            "{:?}",
            String::from_utf8_lossy(&ring)
        );
        assert_masked("the replay buffer", &ring, &secret);
        assert_masked("the snapshot", session.snapshot().as_bytes(), &secret);
        // A dump compresses runs (`CSI n b`), so the mask is not spelled out.
        let snapshot = session.snapshot();
        assert!(
            snapshot.contains("first:*") && snapshot.contains(":end"),
            "{snapshot:?}"
        );
    }

    /// The session exists as soon as pairmux says the mirror is attached,
    /// without waiting for the agent to say anything: this agent prints
    /// nothing at all until a second after it starts, and by the time
    /// `Session::start` returns the hold is released and nothing has arrived.
    /// What it prints later reaches the session first, whole.
    #[test]
    fn a_silent_agents_session_starts_once_the_mirror_is_attached() {
        let started = std::time::Instant::now();
        let Some(running) = agent(
            "claude-SILENT0001",
            "sleep 1; printf 'LATER:%s:end\\n' \"$ALC_TEST_KEY\"; sleep 30",
            &long_secret(),
            80,
            24,
        ) else {
            return;
        };
        let elapsed = started.elapsed();
        let session = &running.session;
        let live = &running.live;
        let snapshot = live.mux.probe(&live.binary).unwrap();
        assert!(!snapshot.held && !snapshot.dead, "{snapshot:?}");
        assert!(replay(session).is_empty(), "the agent printed nothing yet");
        if std::env::var_os("ALC_MUX_TIMING").is_some() {
            eprintln!("mux-create-ms {}", elapsed.as_millis());
        }
        let mask = "*".repeat(long_secret().len());
        let expected = format!("LATER:{mask}:end\r\n").into_bytes();
        assert!(replayed(session, |seen| seen.len() >= expected.len()));
        assert!(replay(session).starts_with(&expected));
    }

    /// Lossless under load: the agent writes well over the 4 MiB pairmux
    /// will queue for a client, as fast as it can, with the credential every
    /// 64th line. Every line reaches a viewer, in order, once, and every
    /// copy of the credential is masked - where an ordinary attach would
    /// have had its backlog thrown away and been sent a rendering instead.
    #[test]
    fn a_flood_arrives_whole_in_order_and_masked() {
        // The viewer is a thread of this test, fed through the same bounded
        // queue as any viewer. Where more tests run than there are cores it
        // can be kept off the CPU long enough for that queue to fill, and
        // the fan-out then drops frames for it, as it is meant to for a
        // viewer that does not keep up. Such a run says nothing about what
        // the mirror delivered, so it is repeated, not judged. Every run
        // lagging is a failure: then it is not the scheduler.
        const RUNS: usize = 3;
        for run in 1..=RUNS {
            match flood(&format!("claude-SCRUBFLOD{run}")) {
                Flood::Arrived | Flood::NoPairmux => return,
                Flood::ViewerLagged => eprintln!("flood run {run}: the viewer fell behind"),
            }
        }
        panic!("the viewer fell behind and missed frames in all {RUNS} runs");
    }

    enum Flood {
        /// Every line arrived, in order, once, and masked.
        Arrived,
        /// This test's own reader was not scheduled often enough to keep up.
        ViewerLagged,
        NoPairmux,
    }

    fn flood(id: &str) -> Flood {
        const LINES: usize = 90_000;
        let secret = long_secret();
        let filler = "x".repeat(100);
        let Some(running) = agent(
            id,
            &format!(
                "read go; awk -v k=\"$ALC_TEST_KEY\" 'BEGIN {{ \
                 for (i = 0; i < {LINES}; i++) {{ \
                 if (i % 64 == 0) printf \"L%07d %s\\n\", i, k; \
                 else printf \"L%07d {filler}\\n\", i }} \
                 print \"FLOOD-END\" }}'; sleep 30"
            ),
            &secret,
            80,
            24,
        ) else {
            return Flood::NoPairmux;
        };
        let session = &running.session;
        let viewer = session.subscribe();
        let handle = Arc::clone(&viewer.handle);
        let reader = thread::spawn(move || {
            // Sized up front: growing a buffer of this size copies it, and
            // that is time the queue behind this thread fills in.
            let mut seen = Vec::with_capacity(12 * 1024 * 1024);
            let deadline = std::time::Instant::now() + Duration::from_secs(120);
            while std::time::Instant::now() < deadline {
                let Ok(frame) = viewer.rx.recv_timeout(Duration::from_secs(1)) else {
                    continue;
                };
                if outputs([frame], &mut seen) || contains_end(&seen) {
                    break;
                }
            }
            seen
        });
        session.input(b"go\r").unwrap();
        let seen = reader.join().unwrap();
        if handle.take_lagging() {
            return Flood::ViewerLagged;
        }
        assert!(contains_end(&seen), "FLOOD-END never arrived");
        assert!(seen.len() > 8 * 1024 * 1024, "{} bytes", seen.len());
        assert_masked("what a viewer was sent", &seen, &secret);

        let mask = "*".repeat(secret.len());
        let mut next = 0;
        let mut masked = 0;
        for line in seen.split(|&byte| byte == b'\n') {
            // Every trailing carriage return, not one: macOS's tty layer
            // writes the `\r` of `\n` -> `\r\n` twice now and then when the
            // agent's pty output queue is full - which backpressure makes
            // it here - and a plain session's pty does the same. `\r\r\n`
            // draws exactly as `\r\n` does.
            let mut line = line;
            while let Some(shorter) = line.strip_suffix(b"\r") {
                line = shorter;
            }
            let Some(rest) = line.strip_prefix(b"L") else {
                continue;
            };
            let number: usize = std::str::from_utf8(&rest[..7]).unwrap().parse().unwrap();
            assert_eq!(number, next, "a line was lost or reordered");
            let body = &rest[8..];
            match number % 64 {
                0 => {
                    assert_eq!(body, mask.as_bytes(), "line {number}");
                    masked += 1;
                }
                _ => assert_eq!(body, filler.as_bytes(), "line {number}"),
            }
            next += 1;
        }
        assert_eq!(next, LINES);
        assert_eq!(masked, LINES.div_ceil(64));
        Flood::Arrived
    }

    fn contains_end(seen: &[u8]) -> bool {
        seen.len() >= 12 && contains(&seen[seen.len().saturating_sub(64)..], b"FLOOD-END")
    }

    /// A mirror pairmux will not attach must not leave the agent running,
    /// held, with nothing reading it: the session refuses to start, says
    /// why in pairmux's words, and the agent's server is gone.
    #[test]
    fn a_mirror_that_cannot_attach_fails_the_start_and_stops_the_agent() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-MIRRORNO01", "sleep 60", 80, 24);
        let mut command = live.mux.mirror_command(&found.binary);
        // An attach pairmux refuses: a terminal that is not on the server.
        command.args.pop();
        command.args.push(std::ffi::OsString::from("missing"));
        let temp = tempfile::tempdir().unwrap();
        let started = Session::start(
            SessionSpec {
                id: "claude-MIRRORNO01".to_owned(),
                name: "claude@test".to_owned(),
                cols: 80,
                rows: 24,
                scrollback_bytes: 64 * 1024,
                permission: PermState::unknown(),
            },
            command,
            LaunchSpec::for_test(),
            temp.path(),
            SessionGuards::none(),
            Some(MuxHost {
                mux: live.mux.clone(),
                binary: found.binary.clone(),
                pid: live.pid,
            }),
        );
        let Err(error) = started else {
            panic!("a session whose mirror was refused started");
        };
        let error = format!("{error:#}");
        assert!(error.contains("missing"), "{error}");
        let pid = live.pid.unwrap();
        // SAFETY: signal 0 tests for the process's existence and delivers
        // nothing. The pid is one pairmux reported for the program.
        let alive = || unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while alive() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(), "the agent outlived a session that never started");
        assert!(live.mux.probe(&found.binary).is_none());
    }
}

/// The page's send button against a stand-in that takes input the way Codex
/// does: an Enter that comes within `STUB_WINDOW` of the text before it is a
/// line break in that text, not a submit. The stand-in is this test binary
/// itself, run again as the agent (`codex_like_stub`), so it reads real key
/// events through the platform's terminal (ConPTY on Windows) like Codex.
#[cfg(test)]
mod submit_stub {
    use super::*;
    use std::ffi::OsString;
    use std::io::Write;

    const STUB_ENV: &str = "ALC_TEST_CODEX_LIKE_STUB";
    /// Codex holds a burst for about 100 ms before it draws it (measured on
    /// 0.171.0); the stand-in does the same.
    const STUB_WINDOW: Duration = Duration::from_millis(100);

    /// The stand-in agent. Does nothing in an ordinary test run.
    #[test]
    fn codex_like_stub() {
        if std::env::var_os(STUB_ENV).is_none() {
            return;
        }
        use crossterm::event::{self, Event, KeyCode, KeyEventKind};
        let _ = crossterm::terminal::enable_raw_mode();
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b[?2004hstub ready\r\n");
        let _ = out.flush();
        let mut buffer = String::new();
        let mut last: Option<Instant> = None;
        let mut drawn = true;
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            if !event::poll(Duration::from_millis(5)).unwrap_or(false) {
                // The burst is over: draw what was typed, as Codex does.
                if !drawn && last.is_some_and(|at| at.elapsed() >= STUB_WINDOW) {
                    let _ = write!(out, "\r\x1b[2K> {}", buffer.replace('\n', "\\n"));
                    let _ = out.flush();
                    drawn = true;
                }
                continue;
            }
            match event::read() {
                Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Char(c) => {
                        buffer.push(c);
                        last = Some(Instant::now());
                        drawn = false;
                    }
                    KeyCode::Enter if last.is_some_and(|at| at.elapsed() < STUB_WINDOW) => {
                        buffer.push('\n');
                        last = Some(Instant::now());
                        drawn = false;
                    }
                    KeyCode::Enter => {
                        let _ = write!(
                            out,
                            "\r\x1b[2KSUBMITTED[{}]\r\n",
                            buffer.replace('\n', "\\n")
                        );
                        let _ = out.flush();
                        buffer.clear();
                        last = None;
                        drawn = true;
                    }
                    _ => {}
                },
                Ok(Event::Paste(text)) => {
                    buffer.push_str(&text);
                    last = Some(Instant::now());
                    drawn = false;
                }
                _ => {}
            }
        }
    }

    struct Running(Arc<Session>);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    fn screen(session: &Session) -> String {
        session.visible_rows().unwrap_or_default().join("\n")
    }

    fn wait_for(session: &Session, what: &str, within: Duration) -> Option<Duration> {
        let started = Instant::now();
        while started.elapsed() < within {
            if screen(session).contains(what) {
                return Some(started.elapsed());
            }
            thread::sleep(Duration::from_millis(2));
        }
        None
    }

    /// A plain session running the stand-in, ready for input. Generous
    /// waits: a process start can take seconds on a loaded Windows machine.
    fn stub() -> Running {
        let mut spec = LaunchSpec::for_test();
        spec.agent = Agent::Codex;
        spec.args = [
            "--exact",
            "remote::session::submit_stub::codex_like_stub",
            "--nocapture",
            "--test-threads=1",
            "--quiet",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        spec.env.insert(STUB_ENV.into(), "1".into());
        let program = std::env::current_exe().unwrap();
        let command = PtyCommand::agent(&program, &spec);
        let session = Session::start(
            SessionSpec {
                id: "codex-SUBMITST01".to_owned(),
                name: "codex@test".to_owned(),
                cols: 100,
                rows: 12,
                scrollback_bytes: 64 * 1024,
                permission: PermState::unknown(),
            },
            command,
            spec,
            &std::env::temp_dir(),
            SessionGuards::none(),
            None,
        )
        .unwrap();
        let running = Running(session);
        assert!(
            wait_for(&running.0, "stub ready", Duration::from_secs(60)).is_some(),
            "the stand-in did not start: {}",
            screen(&running.0)
        );
        running
    }

    /// The stand-in models the defect: text and Enter back to back (what a
    /// page sending `\r` right after its paste would do) leave the text in
    /// the input line with a line break, and nothing is submitted.
    #[test]
    fn an_enter_right_behind_the_text_is_a_line_break_to_codex() {
        let running = stub();
        let session = &running.0;
        session.paste("hello from the page").unwrap();
        session.input(b"\r").unwrap();
        assert!(
            wait_for(session, "hello from the page\\n", Duration::from_secs(10)).is_some(),
            "{}",
            screen(session)
        );
        thread::sleep(Duration::from_millis(300));
        assert!(
            !screen(session).contains("SUBMITTED"),
            "{}",
            screen(session)
        );
    }

    /// The send button: the text, then one Enter once the agent has it.
    #[test]
    fn submit_sends_the_text_and_then_one_enter() {
        let running = stub();
        let session = &running.0;
        let started = Instant::now();
        session.submit("hello from the page\n").unwrap();
        let took = wait_for(
            session,
            "SUBMITTED[hello from the page]",
            Duration::from_secs(10),
        )
        .map(|_| started.elapsed());
        assert!(took.is_some(), "not submitted: {}", screen(session));
        eprintln!("submitted after {took:?}");
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            screen(session).matches("SUBMITTED").count(),
            1,
            "{}",
            screen(session)
        );
    }

    /// What is typed while a submit waits for its Enter lands after that
    /// Enter, in order, and a second submit gets its own Enter.
    #[test]
    fn input_during_a_submit_waits_for_its_enter() {
        let running = stub();
        let session = &running.0;
        session.submit("first prompt here").unwrap();
        session.input(b"typed ").unwrap();
        session.submit("second prompt here").unwrap();
        assert!(
            wait_for(
                session,
                "SUBMITTED[typed second prompt here]",
                Duration::from_secs(10)
            )
            .is_some(),
            "{}",
            screen(session)
        );
        let shown = screen(session);
        let first = shown.find("SUBMITTED[first prompt here]");
        assert!(first.is_some(), "{shown}");
        assert!(
            first < shown.find("SUBMITTED[typed second prompt here]"),
            "{shown}"
        );
    }
}
