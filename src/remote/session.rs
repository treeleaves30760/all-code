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
//! LOCK ORDER, top to bottom: `card` -> `vt` -> `ring` -> `modes` -> `scrub`.
//! `fanout` takes its own lock internally and must never be held while any
//! of the above is. Nothing here may take two of these in the other order.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::config::Agent;
use crate::launch::{LaunchSpec, SessionGuards};
use crate::remote::caps::{Confidence, caps};
use crate::remote::fanout::{Fanout, Frame, Subscription};
use crate::remote::mux::Mux;
use crate::remote::permission::{PermState, probe};
use crate::remote::pty::{PtyCommand, PtyHost};
use crate::remote::ring::SeqRing;
use crate::remote::screen::{ModeScanner, semicolon_colours};
use crate::remote::scrub::SecretScrubber;
use crate::remote::utf8::Utf8Chunker;
use crate::remote::wire::{
    ExitInfo, NoticeLevel, OP_OUTPUT, OP_SNAPSHOT, ServerFrame, SessionCard, SessionState,
    encode_binary,
};

/// How much scrollback the emulator keeps for a snapshot. Enough that a
/// phone joining mid-task sees context, small enough that a session that has
/// been running for hours is not carrying a transcript around.
const SCROLLBACK_LINES: usize = 1_000;

/// A pty read is at most this big. Matches the usual pty buffer, so a busy
/// agent is drained in one syscall rather than several.
const READ_CHUNK: usize = 8 * 1024;

/// How often a `--mux` session is asked whether its agent is still alive.
/// A poll rather than a hook: it is one short-lived `pairmux peek` - a few
/// milliseconds - twice a second against a socket on the same machine.
const MUX_POLL: Duration = Duration::from_millis(500);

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

/// Between two looks at whether the mirror has attached. Each look is one
/// short-lived `pairmux peek`.
const MIRROR_POLL: Duration = Duration::from_millis(20);

/// How long the pump waits, once the mirror has ended, for pairmux to list
/// the agent as dead. The mirror's attach client ends when the program
/// does, and can get there a moment before the server has said so.
const EXIT_SETTLE: Duration = Duration::from_secs(2);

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

pub(crate) struct Session {
    id: String,
    name: Mutex<String>,
    cwd: String,
    started_at: u64,
    agent: Agent,
    provider: String,
    provider_kind: String,
    model: Option<String>,
    effort: Option<String>,

    pty: PtyHost,
    vt: Mutex<avt::Vt>,
    ring: Mutex<SeqRing>,
    modes: Mutex<ModeScanner>,
    scrubber: Mutex<SecretScrubber>,
    /// The values the scrubber masks, kept so a file the page opens is
    /// masked by the same rule as the screen (`files::read`).
    secrets: Vec<String>,
    fanout: Fanout,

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
    /// When `kill` asked the agent to stop, so the watcher escalates from
    /// asking to stopping the terminal it runs in once the agent has had
    /// `HANGUP_GRACE` to go.
    killing: Mutex<Option<std::time::Instant>>,
    seq: AtomicU64,
    warned_clipboard: AtomicBool,
    /// Set by the pump when its pty closes, so `Session::start` can tell a
    /// `--mux` mirror that was refused from one still attaching
    /// (`confirm_mirror`).
    mirror_closed: AtomicBool,

    /// Filled once, by the pump thread, when the agent is gone.
    ///
    /// The pump is the only caller of `PtyHost::wait`, which is only safe
    /// once the reader has reached EOF - see the note on that method.
    exit: Mutex<Option<ExitInfo>>,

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
            model: spec.model.clone(),
            effort: spec.effort.map(|effort| effort.to_string()),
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
            mux,
            killing: Mutex::new(None),
            seq: AtomicU64::new(0),
            warned_clipboard: AtomicBool::new(false),
            mirror_closed: AtomicBool::new(false),
            exit: Mutex::new(None),
            guards: Mutex::new(Some(guards)),
        });

        let pump = Arc::clone(&session);
        thread::Builder::new()
            .name(format!("alc-session-{}", session.id))
            .spawn(move || pump.pump(reader))
            .context("failed to start the session's output thread")?;

        if let Some(host) = session.mux.as_ref() {
            session.confirm_mirror(host)?;
            let watcher = Arc::clone(&session);
            thread::Builder::new()
                .name(format!("alc-mux-{}", session.id))
                .spawn(move || watcher.watch_mux())
                .context("failed to start the session's pairmux watcher")?;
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
        loop {
            // Read before the probe, so a mirror that ended is only taken
            // for refused when the terminal was still held after it ended.
            let mirror_ended = self.mirror_closed.load(Ordering::Acquire);
            match host.mux.probe(&host.binary) {
                Some(snapshot) if snapshot.dead || !snapshot.held => return Ok(()),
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
            thread::sleep(MIRROR_POLL);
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
    /// It also records the agent's pid, which the card shows.
    fn watch_mux(self: Arc<Self>) {
        let Some(host) = self.mux.as_ref() else {
            return;
        };
        // One unanswered probe is not proof of anything: a client can fail
        // under fd pressure, and a watcher that gave up on the first one
        // would leave the session reported as Running for ever, with nothing
        // left to notice the agent had gone.
        let mut unanswered = 0;
        loop {
            match host.mux.probe(&host.binary) {
                Some(snapshot) => {
                    unanswered = 0;
                    if let Ok(mut pid) = self.mux_pid.lock() {
                        *pid = snapshot.pid.or(*pid);
                    }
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
                    unanswered += 1;
                    if self.kill_requested_for(HANGUP_GRACE)
                        || (unanswered >= UNANSWERED_PROBES
                            && self.kill_requested_for(Duration::ZERO))
                    {
                        let _ = host.mux.stop(&host.binary);
                        return;
                    }
                    if unanswered >= UNANSWERED_PROBES {
                        // The terminal and its state are gone - `alc kill`,
                        // or someone reaching for pairmux directly. `pump`
                        // has its EOF already; there is nothing left to
                        // watch.
                        return;
                    }
                }
            }
            if self.has_exited() {
                return;
            }
            thread::sleep(MUX_POLL);
        }
    }

    /// Records how the agent ended, unless something already has.
    ///
    /// Two threads can reach this: the pairmux watcher and `pump`, each with
    /// the status pairmux recorded - `pump` reads it too once the mirror has
    /// ended, and the pty's own status is only the attach client's. First
    /// write wins, and both write the same answer.
    fn record_exit(&self, exit: ExitInfo) {
        if let Ok(mut slot) = self.exit.lock()
            && slot.is_none()
        {
            *slot = Some(exit);
        }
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

            let clipboard_read = if let Ok(mut modes) = self.modes.lock() {
                modes.feed(&masked);
                modes.saw_clipboard_read()
            } else {
                false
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
            if let Ok(mut vt) = self.vt.lock() {
                let text = chunker.push(&masked);
                if !text.is_empty() {
                    vt.feed_str(text);
                }
            }
            let seq = {
                let Ok(mut ring) = self.ring.lock() else {
                    break;
                };
                ring.push(&masked);
                ring.seq()
            };
            self.seq.store(seq, Ordering::Release);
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
            let seq = {
                match self.ring.lock() {
                    Ok(mut ring) => {
                        ring.push(&tail);
                        ring.seq()
                    }
                    Err(_) => self.seq(),
                }
            };
            self.seq.store(seq, Ordering::Release);
            if let Ok(mut vt) = self.vt.lock() {
                let text = chunker.push(&tail);
                if !text.is_empty() {
                    vt.feed_str(text);
                }
            }
            self.fanout
                .broadcast(Frame::Binary(encode_binary(OP_OUTPUT, seq, &tail)));
        }
        if let Ok(mut vt) = self.vt.lock() {
            let rest = chunker.flush();
            if !rest.is_empty() {
                vt.feed_str(rest);
            }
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
        } else {
            let exit = self.pty.wait().unwrap_or(ExitInfo {
                code: None,
                signal: None,
            });
            self.record_exit(exit);
        }
        let exit = self
            .exit
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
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
                Some(_) => thread::sleep(Duration::from_millis(50)),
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

    /// The mode alc believes this session is in, refreshed from the screen
    /// when the agent renders one and alc did not set it itself.
    ///
    /// A `Launched` state is never overwritten by the probe: alc passed that
    /// flag and nothing has been sent since, which is a stronger claim than
    /// matching a phrase against a status line that any release can restyle.
    pub(crate) fn permission(&self) -> PermState {
        let Ok(mut current) = self.perm.lock() else {
            return PermState::unknown();
        };
        if current.confidence == Confidence::Launched {
            return current.clone();
        }
        let caps = caps(self.agent);
        // `probe` reads the last lines, where an agent renders its mode
        // line, and the emulator's last lines are the bottom of the screen
        // in both modes now. Under `--mux` that holds because the mirror is
        // the client that sizes the terminal and is sent the agent's own
        // output (`attach --stream`), so the grid alc is feeding is the
        // agent's screen at the agent's size, updated exactly as a plain
        // session's is: after a resize, by whatever the agent repaints, with
        // no redraw from pairmux in between.
        //
        // This used to be trimmed to the window's row count, and that trim
        // was wrong: `avt::Vt::text()` returns the scrollback as well as the
        // screen, oldest line first, so keeping the first N lines of it read
        // the top of the scrollback rather than the bottom of the screen.
        // Any multiplexed session with more than a screenful of output behind it
        // probed a mode line that had scrolled away minutes ago. Nothing
        // needs it now, so it is gone rather than fixed.
        let screen = self.vt.lock().map(|vt| vt.text()).unwrap_or_default();
        if let Some(rung) = probe(caps, &screen) {
            *current = PermState {
                rung: Some(rung),
                native: caps.mode(rung).map(|mode| mode.label.to_owned()),
                confidence: Confidence::Reported,
            };
        }
        current.clone()
    }

    /// Renames the card. The id never changes - a link already open stays
    /// pointed at the same session.
    pub(crate) fn rename(&self, name: String) {
        if let Ok(mut current) = self.name.lock() {
            *current = name;
        }
    }

    pub(crate) fn set_permission(&self, state: PermState) {
        if let Ok(mut current) = self.perm.lock() {
            *current = state;
        }
    }

    pub(crate) fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub(crate) fn card(&self) -> SessionCard {
        let (cols, rows) = self.size.lock().map(|size| *size).unwrap_or((80, 24));
        let exit = self.exit.lock().ok().and_then(|slot| slot.clone());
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
            model: self.model.clone(),
            effort: self.effort.clone(),
            cwd: self.cwd.clone(),
            // The agent's pid, which under `--mux` is the program pairmux
            // started rather than the pty child - that is only the mirror.
            pid: self.agent_pid(),
            state: if exit.is_some() {
                SessionState::Exited
            } else {
                SessionState::Running
            },
            exit,
            cols,
            rows,
            viewers: self.fanout.len(),
            started_at: self.started_at,
            unsandboxed: !caps(self.agent).sandboxed,
            permission: self.permission(),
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

    /// What a viewer joining now should draw: the private modes the agent
    /// turned on, then the screen contents.
    ///
    /// The modes come first and separately because `avt::Vt::dump` emits
    /// cells only. Without the prelude a late joiner loses bracketed paste -
    /// and would then paste a multi-line prompt into Claude Code line by
    /// line, submitting the first line on its own.
    pub(crate) fn snapshot(&self) -> String {
        let prelude = self
            .modes
            .lock()
            .map(|modes| modes.prelude())
            .unwrap_or_default();
        let screen = self.vt.lock().map(|vt| vt.dump()).unwrap_or_default();
        format!("{prelude}{}", semicolon_colours(&screen))
    }

    /// The binary frame that brings a viewer up to date: an exact delta when
    /// its cursor is still buffered, a full snapshot when it is not.
    pub(crate) fn catch_up(&self, since: Option<u64>) -> Vec<u8> {
        let seq = self.seq();
        if let Some(since) = since
            && let Ok(ring) = self.ring.lock()
            && let Some(delta) = ring.since(since)
        {
            return encode_binary(OP_OUTPUT, seq, &delta);
        }
        encode_binary(OP_SNAPSHOT, seq, self.snapshot().as_bytes())
    }

    /// Delivers a viewer's keystrokes to the agent.
    ///
    /// A `--mux` session's pty belongs to the mirror's `pairmux attach
    /// --stream` *client*, not the agent. A stream client has no prefix key,
    /// but bytes written to its pty still pass that pty's line discipline
    /// (and, on Windows, ConPTY's input translation) before the client
    /// forwards them. `Mux::send` hands them to the program exactly.
    ///
    /// Every write that carries a viewer's bytes goes through here,
    /// `permission::apply`'s mode changes included.
    pub(crate) fn input(&self, data: &[u8]) -> Result<()> {
        match self.mux.as_ref() {
            Some(host) => host.mux.send(&host.binary, data),
            None => self.pty.write(data),
        }
    }

    /// Sends composed text as one unit. When the agent has bracketed paste
    /// on, the markers tell it this is pasted rather than typed, so a
    /// multi-line prompt arrives whole instead of submitting each line.
    pub(crate) fn paste(&self, data: &str) -> Result<()> {
        let bracketed = self
            .modes
            .lock()
            .map(|modes| modes.modes().bracketed_paste)
            .unwrap_or(false);
        if bracketed {
            self.input(b"\x1b[200~")?;
            self.input(data.as_bytes())?;
            self.input(b"\x1b[201~")
        } else {
            self.input(data.as_bytes())
        }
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
        self.exit.lock().map(|slot| slot.is_some()).unwrap_or(false)
    }

    pub(crate) fn subscribe(&self) -> Subscription {
        self.fanout.subscribe()
    }

    pub(crate) fn unsubscribe(&self, id: u64) {
        self.fanout.unsubscribe(id);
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
        const LINES: usize = 90_000;
        let secret = long_secret();
        let filler = "x".repeat(100);
        let Some(running) = agent(
            "claude-SCRUBFLOD1",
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
            return;
        };
        let session = &running.session;
        let viewer = session.subscribe();
        let handle = Arc::clone(&viewer.handle);
        let reader = thread::spawn(move || {
            let mut seen = Vec::new();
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
        assert!(
            !handle.take_lagging(),
            "the viewer fell behind and missed frames"
        );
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
