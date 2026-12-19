//! Running a shared session's agent inside pairmux, so the browser and the
//! terminal can each watch it as a client of its own.
//!
//! # The problem this exists for
//!
//! Without it, a shared session is one pty with two viewers, and a pty has
//! exactly one size. That size is the local terminal's - it is sitting there
//! drawing at it - so the browser cannot have one of its own: it draws the
//! agent's real grid scaled to fit its window instead. Which is the honest
//! answer for a viewer, and the wrong one for somebody whose browser *is*
//! the terminal they are working in, on a screen shaped nothing like the one
//! they launched from.
//!
//! pairmux is a terminal multiplexer, which is the tool built for exactly
//! this: one program, many attached clients. alc starts the agent in a
//! pairmux terminal, the hub attaches to it as one client, and the user's
//! terminal attaches to it as a second, independent one. (Until 3.2 this was
//! tmux, and the flag was `--tmux`; that spelling still works.)
//!
//! The two clients are not equals, and `mirror_command`/`terminal_argv` are
//! where that is decided: the mirror is a *stream* client (`pairmux attach
//! --stream`), which sizes the terminal, and the user's terminal is an
//! ordinary client that does not (`--ignore-size`). Whose size the mirror
//! then carries is alc's decision, not pairmux's, and it is the same one a
//! plain session makes: the last side to act on the size holds it
//! (`Session::resize_from_viewer`/`resize_from_terminal`). A page acts by
//! taking it, which a `--mux` page does as it opens - the browser is what
//! somebody asking for `--mux` is about to go and use - and the user's
//! terminal acts by being resized or by `alc attach`, which the hub hears
//! over its control socket. Either way the hub resizes the mirror's own pty,
//! the attach client in it tells the server, and with the mirror the only
//! sizing client, the terminal is exactly that size.
//!
//! # What the mirror is sent
//!
//! The mirror sees the agent's output the way a plain session's pty does:
//! the bytes the agent wrote, in order, from the first one, and never a
//! rendering of the screen in their place. That is what `--stream` (pairmux
//! 1.10.0) and `new --hold-output` give together, and it is what the secret
//! scrubber needs - it matches contiguous bytes, so a credential that has
//! been re-rendered across a row boundary is one it cannot see.
//!
//! * **Never redrawn.** An ordinary attach client is sent pairmux's own
//!   rendering of the screen, row by row with a cursor move before each row,
//!   when it attaches, on every resize, when 4 MiB is queued for it, and
//!   when the agent switches the alternate screen or resets the terminal. A
//!   stream client is sent none of these. On a resize the agent is told
//!   (`SIGWINCH`) and repaints if it wants to, exactly as under a plain
//!   session's pty; the hub's emulator is resized alongside
//!   (`Session::set_size_noting`) and follows whatever the agent draws.
//! * **From the first byte.** The terminal is created with `--hold-output`:
//!   the agent runs from the start, but nothing it prints is processed until
//!   the first *sizing* client attaches, and that client is registered
//!   before any of it is. The mirror is that client, so it gets no
//!   synchronisation frame (the one rendering a stream client attaching to
//!   a terminal that has already printed gets) and loses nothing the agent
//!   printed before it attached. The user's terminal cannot release the
//!   hold: an `--ignore-size` attach does not count, so even a terminal
//!   attached first sees nothing until the mirror is there. pairmux reports
//!   `held` on the terminal until the hold is released, which is how alc
//!   knows the mirror is in place: `create` refuses a terminal that is not
//!   held to begin with, and `Session::start` returns only once it no
//!   longer is (`Session::confirm_mirror`).
//! * **Alternate screen and resets as written.** `?1049h`/`?1049l`, `?47`,
//!   `?1047` and `ESC c` reach the mirror as the agent wrote them, and the
//!   attach client puts nothing of its own around them. So the hub's
//!   emulator, and the page, follow the agent on and off the alternate
//!   screen - and an agent drawing on the normal screen leaves scrollback on
//!   the page, as in a plain session. (An ordinary attach keeps its terminal
//!   on the alternate screen for the whole attach, which is what the page
//!   showed before.)
//! * **Lossless.** When 4 MiB is queued for the mirror, pairmux stops reading
//!   the agent's output until it drains, so the agent is backpressured the
//!   way a slow terminal backpressures it. `Session::pump` never blocks, so
//!   in practice this is the hub keeping up.
//!
//! What it is still not: every byte the agent wrote. pairmux answers
//! terminal queries itself and removes them, and removes a few modes that
//! would break an attached terminal (the kitty keyboard protocol, Win32
//! input mode, `DECCOLM`). None of that is text a credential could be part
//! of.
//!
//! The user's terminal is the other kind on purpose. pairmux serves an
//! `--ignore-size` client by rendering the screen into it at its own size,
//! from its own emulator - not the program's bytes - and that is the one
//! client alc neither scrubs nor probes. It shows the agent's real output,
//! unmasked, as the docs say. While a page holds the size it shows whatever
//! of the screen fits, anchored top-left: clipped when it is smaller, padded
//! when it is larger, and `alc share` and `alc attach` both say so; once it
//! takes the size back the screen is its size and it fits exactly.
//!
//! The permission probe depends on the mirror sizing the terminal: it reads
//! the last rows of the hub's emulator, which is the mirror's pty size, and
//! those are the agent's bottom rows only while the agent's terminal is that
//! size too.
//!
//! Known limits:
//!
//! * A clipped terminal cannot pan. tmux could move the visible corner
//!   (`refresh-client -L/-R/-U/-D`); pairmux has no command prompt and no
//!   panning, so the way to see the rest is to take the size back.
//! * A third client attached by hand without `--ignore-size` *is* a sizing
//!   client, and the latest sizing client to attach or resize takes the
//!   size from the mirror. That no longer reaches the scrubber - the mirror
//!   is not redrawn, so what it is sent is still the agent's own bytes - but
//!   the agent then draws for a size the hub's emulator is not, so the page
//!   shows it mis-laid-out and the permission probe may read the wrong rows
//!   until the mirror next resizes or that client leaves. Reaching the
//!   socket needs a shell on this machine as this user.
//! * `pairmux kill` records no exit, so a session alc had to stop by force
//!   shows no status. alc signals the agent first (`hangup`), which does.
//! * The scrubber masks a credential only where the agent wrote it in one
//!   piece. One the agent itself lays out across rows - a TUI wrapping text
//!   with cursor movement or newlines of its own - was never contiguous, and
//!   is not under a plain session either. On Windows the agent's output is
//!   ConPTY's rendering of its console before pairmux sees it (and the
//!   mirror's own pty is a ConPTY that renders it again), so a long line can
//!   arrive split by cursor movement. And a value alc did not hand the agent
//!   is not in the scrubber's list at all (`scrub`).
//! * An agent that exits before the mirror has attached releases its own
//!   hold, and the mirror then finds a dead terminal it cannot attach to: the
//!   card shows the exit status, but what the agent printed on its way out
//!   reaches no viewer.
//!
//! # Why a private server per session
//!
//! alc never touches the user's own pairmux server, and never lets it touch
//! alc's. Every session gets its own server - its own `--socket`, named after
//! the alc session id - inside directories alc owns, for reasons that are
//! each sufficient on their own:
//!
//! * **Identity.** A socket keyed by anything reusable - the directory, say -
//!   means a second `alc --mux --share claude` in the same repository could
//!   quietly attach to the first agent, while alc reports the provider,
//!   model and permission rung the user asked for this time.
//! * **Isolation.** The user has their own pairmux terminals, possibly with
//!   an approval policy, a hierarchy of agents, or a server started by an
//!   older pairmux. None of that may decide whether alc's agent starts, and
//!   none of alc's sessions may show up in the user's `pairmux ls`. So every
//!   invocation pins `PAIRMUX_BACKEND=builtin`, a runtime directory
//!   (`PAIRMUX_TMPDIR`) and a state directory (`PAIRMUX_STATE_DIR`) of
//!   alc's own, and an empty configuration directory (`XDG_CONFIG_HOME`,
//!   which is where pairmux looks for an approval policy).
//! * **Teardown.** Ending a session is one `pairmux kill --all --server` on
//!   a server nothing else is using: it ends the agent's process tree and
//!   returns once the server is gone, with no process, socket, lock or log
//!   left behind, and the session's state directory is removed after it.
//!
//! # Where the credentials go
//!
//! Every pairmux invocation runs in an environment alc builds from nothing
//! (`environment`): the few variables a process needs to run on this
//! platform, the pairmux directories above, and nothing else - no
//! `PAIRMUX_SCOPE`/`PAIRMUX_SOCKET`/owner variables that would confine it as
//! if it ran inside a pairmux terminal, no `TMUX`, and no provider key. That
//! matters most for the first invocation, `new`, because the built-in server
//! is started by it and keeps its environment for life.
//!
//! The agent's environment travels separately: `new --env-stdin --bare`
//! reads it as NUL-separated records on stdin and gives the program exactly
//! that. It is the environment a plain shared session gives the agent
//! (`PtyCommand::environment`, the same builder), so it is never in an argv
//! where `ps` - and on Linux, other accounts' `ps` - would read it, never in
//! a file, and never in the server's own environment. `--bare` keeps
//! pairmux's own variables out of it, so the agent is not told it runs in a
//! pairmux terminal and a `pairmux` it runs behaves as if launched from the
//! user's shell. `--no-log` keeps pairmux from writing anything the agent
//! prints to disk; the hub's ring buffer is the session's only history.
//!
//! pairmux runs the argv after `--` with no shell in between, and `--cwd`
//! sets its directory. That holds on Windows too (ConPTY), which is why
//! there is no longer a Windows pane launcher. With `--bare --agent-hooks`
//! pairmux can add flags for a CLI it knows, leaving every argument alc
//! passed intact. For Claude Code it adds `--plugin-dir` under the terminal's
//! state directory. That directory goes away with the terminal, which Claude
//! Code tolerates. Its supervisor can still read the same `--settings` file
//! alc gave it when it restarts a background session. With `--no-log` only
//! the turn's state is recorded for the card, never what the agent said.
//!
//! # What pairmux is not
//!
//! It is not a security boundary between alc and the agent. The agent runs
//! as the user, and an agent that can already run shell commands can find
//! the socket in alc's run directory and type into itself. alc does not hand
//! it the address (`--bare`), but an agent running arbitrary commands was
//! never something the permission gate could contain, and `--mux` does not
//! change that either way. The docs say so.
//!
//! It *is* a boundary between the browser and the agent, and `send` is where
//! that lives. A viewer's keystrokes are delivered with `pairmux send --hex`,
//! never written to the mirror's own terminal. A stream client has no prefix
//! key, so a viewer's Ctrl-b `d` could no longer detach the mirror the way it
//! would have detached an ordinary attach client; `send` stays because it
//! hands the program exactly the bytes given, with nothing in between - not
//! the line discipline of the mirror's pty (raw only once the attach client
//! has set it so), not ConPTY's input translation on Windows, and not an
//! attach client that may be on its way out. It is still one process per
//! call, so the session queues a viewer's input and a worker of its own
//! delivers it, joining everything typed while one `send` runs into the next
//! (`input`) - the bytes and their order are exactly what was typed.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::remote::pty::PtyCommand;
use crate::remote::wire::{AgentActivity, ExitInfo};

/// The oldest pairmux alc will use.
///
/// 1.10.0 is the release that has every piece this module depends on: a
/// program argv after `--`, `new --size`, `--env-stdin`, `--bare`,
/// `--no-log`, `pid`/`cols`/`rows`/`exit` in `peek`, `attach --ignore-size`
/// and `--quiet`, and `send --hex` (all 1.9.0), and `new --hold-output`,
/// `held` in `new` and `peek`, and `attach --stream` (1.10.0), which are
/// what keep the mirror's stream the
/// agent's own bytes (see the module note). An older one would fail on the
/// first of them it has never heard of, mid-launch, with its own message.
pub(crate) const MIN_VERSION: (u32, u32, u32) = (1, 10, 0);

/// The first pairmux with `new --agent-hooks` and `agent.state` in `peek`.
///
/// 1.12.0 also lets a local `attach --quiet` client list its keys with
/// `Ctrl-b` then `?`. Both are optional. An older pairmux still hosts the
/// session just as well, but would refuse `new` if given the unknown flag.
pub(crate) const AGENT_STATE_VERSION: (u32, u32, u32) = (1, 12, 0);

/// Names the pairmux binary to use instead of the one on PATH - for tests,
/// CI, and anybody with more than one installed.
pub(crate) const OVERRIDE_ENV: &str = "ALC_PAIRMUX";

/// How long a terminal that `new` reported alive but no longer held has to
/// show itself dead before alc decides pairmux never held it.
///
/// An agent that exits at once releases its own hold, and pairmux lists the
/// terminal dead only after it has reaped the process and written the exit
/// record - a `waitpid` and one small file, milliseconds on any machine. Two
/// seconds is that with room for a badly loaded CI runner, and it is only
/// ever spent on the error path: a pairmux that really ignored
/// `--hold-output`. An exiting agent ends the wait as soon as it is dead.
const EXIT_RECORD: std::time::Duration = std::time::Duration::from_secs(2);

/// Between the first two looks during `EXIT_RECORD`; later ones are further
/// apart (`backoff`), up to `EXIT_RECORD_POLL_MAX`.
const EXIT_RECORD_POLL: std::time::Duration = std::time::Duration::from_millis(20);
const EXIT_RECORD_POLL_MAX: std::time::Duration = std::time::Duration::from_millis(320);

/// How long to wait before look number `look` (from 0) at something pairmux
/// is about to report: `first`, then twice as long each time, never more
/// than `most`.
///
/// Every look is a process start. Where that is quick, the first looks come
/// as soon as they always did; where it is slow, the answer is usually there
/// by the second or third, and looking back to back would only queue more
/// process starts behind the one that will see it.
pub(crate) fn backoff(
    look: u32,
    first: std::time::Duration,
    most: std::time::Duration,
) -> std::time::Duration {
    first.saturating_mul(1_u32 << look.min(16)).min(most)
}

/// Whether a just-created terminal held the agent's output, given `new`'s
/// reply and then what pairmux says when asked again (`None` for a look that
/// got no answer).
///
/// Held, or already dead, settles it at once. Alive and not held is the
/// ambiguous reply - never held, or an agent whose exit has released the
/// hold and is not recorded yet - and only a later look that finds the
/// terminal dead (or, which cannot happen, held) clears it. Running out of
/// looks with the terminal still alive and not held means it was never
/// held. Kept apart from `create` so the decision can be shown without
/// having to win the race it exists for.
fn hold_was_kept(created: &Snapshot, later: impl IntoIterator<Item = Option<Snapshot>>) -> bool {
    if created.held || created.dead {
        return true;
    }
    later
        .into_iter()
        .flatten()
        .any(|snapshot| snapshot.dead || snapshot.held)
}

/// One pairmux invocation alc waits on.
///
/// Every one of them is a short-lived client talking to a server over a
/// local socket, and every one used to be waited on without a bound: a
/// pairmux that never answered - a server that will not come up, a lock it
/// waits on, a helper it is still unpacking - held the hub's create, and the
/// person who ran `--share --mux` heard nothing. Each now has a ceiling,
/// generous next to what the step takes on a slow machine, after which the
/// client is stopped and the step fails saying which it was; and a step
/// still running after `wait::NOTE_AFTER` leaves a line in the hub's log
/// (`journal`) as it goes. The ceilings of one create add up to less than
/// the five minutes `alc --share` waits for the hub's answer (`ctl`), so the
/// person waiting is told the hub's reason rather than only their own
/// timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Version,
    New,
    Peek,
    Send,
    Stop,
}

impl Step {
    /// The command, as the person reading an error would type it.
    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::Version => "pairmux version",
            Self::New => "pairmux new",
            Self::Peek => "pairmux peek",
            Self::Send => "pairmux send",
            Self::Stop => "pairmux kill --all --server",
        }
    }

    fn ceiling(self) -> std::time::Duration {
        #[cfg(test)]
        if let Some(ceiling) = tests::ceiling() {
            return ceiling;
        }
        std::time::Duration::from_secs(match self {
            // Starts a server, which may unpack its helper first, and then
            // the agent.
            Self::New => 90,
            // Waits out the agent's hangup grace before the hard kill.
            Self::Stop => 60,
            Self::Version | Self::Peek | Self::Send => 30,
        })
    }
}

/// How often a bounded step looks at whether its client is still running,
/// when its output has not already said it is done.
const STEP_LOOK: std::time::Duration = std::time::Duration::from_millis(250);

/// Runs one pairmux client to completion, or for as long as `step` allows.
///
/// Waits on the client's output pipes closing, which is the client exiting,
/// so a quick answer is read the moment it is complete - no poll in the way.
/// `input`, when given, is written on a thread of its own, so a client that
/// refuses before reading its stdin cannot leave this waiting to write into
/// a full pipe. A client still running at the ceiling is stopped and the
/// step fails; one that has exited while something it started still holds
/// its pipes is not waited for beyond a moment.
pub(crate) fn run_step(
    command: &mut Command,
    input: Option<Vec<u8>>,
    step: Step,
    binary: &Path,
) -> Result<std::process::Output> {
    use std::sync::{Arc, Mutex, mpsc};
    command
        .stdin(match input {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to run {}", binary.display()))?;
    let pid = child.id();
    let writer = match (input, child.stdin.take()) {
        (Some(bytes), Some(mut stdin)) => Some(std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        })),
        _ => None,
    };
    let (closed, pipes_closed) = mpsc::channel::<()>();
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let mut open = 0;
    let pipes: [(Option<Box<dyn std::io::Read + Send>>, _); 2] = [
        (
            child
                .stdout
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
            Arc::clone(&stdout),
        ),
        (
            child
                .stderr
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
            Arc::clone(&stderr),
        ),
    ];
    for (pipe, sink) in pipes {
        let Some(mut pipe) = pipe else { continue };
        open += 1;
        let closed = closed.clone();
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if let Ok(mut sink) = sink.lock() {
                            sink.extend_from_slice(&buffer[..read]);
                        }
                    }
                }
            }
            let _ = closed.send(());
        });
    }
    drop(closed);

    let ceiling = step.ceiling();
    let mut remaining = open;
    let mut wait_for_pipes = |slice: std::time::Duration| -> Option<()> {
        while remaining > 0 {
            match pipes_closed.recv_timeout(slice) {
                Ok(()) => remaining -= 1,
                Err(mpsc::RecvTimeoutError::Disconnected) => remaining = 0,
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
            }
        }
        Some(())
    };
    let waited = crate::wait::Patience {
        // Our own child: always known alive or gone, so only the ceiling
        // bounds a client that is alive and never finishes.
        unproven: ceiling,
        ceiling,
        note_after: crate::wait::NOTE_AFTER.min(ceiling),
        look: std::time::Duration::ZERO,
        poll: std::time::Duration::ZERO,
    }
    .wait(
        || Ok(wait_for_pipes(STEP_LOOK)),
        || crate::wait::Worker::child(&mut child),
        || {
            crate::remote::journal::line(format!(
                "`{}` (pid {pid}) has not finished after {}s; waiting up to {}s",
                step.words(),
                crate::wait::NOTE_AFTER.min(ceiling).as_secs(),
                ceiling.as_secs()
            ));
        },
    )?;
    match waited {
        Ok(()) => {}
        // Exited, with something it started still holding a pipe: what it
        // wrote before exiting is in already, or arrives in a moment.
        Err(crate::wait::GaveUp::Gone) => {
            let _ = wait_for_pipes(std::time::Duration::from_millis(500));
        }
        Err(crate::wait::GaveUp::Stuck | crate::wait::GaveUp::Silent) => {
            let _ = child.kill();
            let _ = child.wait();
            let message = format!(
                "`{}` did not finish within {}s, so alc stopped it (pid {pid}); pairmux at {} \
                 is not answering",
                step.words(),
                ceiling.as_secs(),
                binary.display()
            );
            crate::remote::journal::line(&message);
            bail!("{message}");
        }
    }
    let status = child
        .wait()
        .with_context(|| format!("failed to run {}", binary.display()))?;
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let take = |sink: &Arc<Mutex<Vec<u8>>>| {
        sink.lock()
            .map(|mut sink| std::mem::take(&mut *sink))
            .unwrap_or_default()
    };
    Ok(std::process::Output {
        status,
        stdout: take(&stdout),
        stderr: take(&stderr),
    })
}

/// The one terminal on a session's server.
const TERMINAL: &str = "agent";

/// How many bytes of input go into one `send`.
///
/// Each byte is two characters of one argument, and a pasted prompt sent in
/// one call could outgrow the platform's limit on a command line - about
/// 32k characters on Windows. 4 KiB is 8k characters, well inside every
/// limit, and an ordinary keystroke is one call.
const SEND_CHUNK: usize = 4096;

/// How many bytes one `send` process carries, as `SEND_CHUNK`-sized
/// arguments: 24k characters of hex, inside Windows' 32k with room for the
/// binary's path and the rest of the command line.
pub(crate) const SEND_BATCH: usize = 3 * SEND_CHUNK;

/// The longest socket path pairmux accepts (`internal/rundir`), counted the
/// way it counts. A runtime directory that cannot fit a socket under this
/// makes every command fail, so `runtime_dir` checks before choosing one.
const SOCKET_PATH_LIMIT: usize = 100;

/// The longest socket file name pairmux will use: it falls back to
/// `s-<16 hex>.sock` for a name that does not fit.
const SOCKET_FILE: usize = "/s-0123456789abcdef.sock".len();

/// A pairmux server alc owns, and the single terminal on it.
///
/// Travels on the session card, which is what lets `alc attach` - from any
/// shell, days later - put a terminal on the same pairmux terminal rather
/// than on the hub's byte relay. Everything needed to address it is here and
/// nothing is re-derived: the hub inherited its environment from whichever
/// shell shared first, so a terminal attaching from a different shell would
/// otherwise look somewhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mux {
    /// The `--socket` name: `alc-[<runtime>-]<session id>`. `for_session` is
    /// the only constructor and validates it.
    pub socket: String,
    /// The terminal's name on that server.
    pub terminal: String,
    /// `PAIRMUX_TMPDIR`: where the server's socket directory is. Shared by
    /// every session in one runtime.
    pub runtime_dir: String,
    /// `PAIRMUX_STATE_DIR`: this session's alone, removed by `stop`.
    pub state_dir: String,
}

/// One reading of a session's terminal.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Snapshot {
    /// Whether the program has ended.
    pub dead: bool,
    /// Whether the CLI has hooks to report turns. This is known before
    /// the first report, when output is already worth another look.
    pub hooks_active: bool,
    /// Only a report from the CLI itself counts. A quiet terminal could
    /// just as well be waiting for the provider as waiting for the user.
    pub activity: Option<AgentActivity>,
    /// How it ended, when pairmux recorded it. The server writes the record
    /// before it lists the terminal dead, so a dead terminal without one was
    /// ended by `pairmux kill` - by alc's own `stop`, or by hand.
    pub exit: Option<ExitInfo>,
    /// The terminal's size, which with the mirror the only sizing client is
    /// the mirror's pty size, and so whichever page or terminal holds it.
    ///
    /// Read anyway, and not only because the same call carries the exit and
    /// the pid: the two agree except while pairmux catches up with a resize
    /// alc has just made.
    pub window: Option<(u16, u16)>,
    /// The program's own pid - the agent, not a shell holding it, because
    /// the argv is run with no shell in between.
    pub pid: Option<u32>,
    /// Whether the agent's output is still held (`create`'s
    /// `--hold-output`). pairmux releases the hold only once the first
    /// sizing client is registered, so a live terminal that stops reporting
    /// it has the mirror attached, from the agent's first byte. A dead or
    /// killed terminal is not held either.
    pub held: bool,
}

impl Snapshot {
    /// Whether a `kill --all --server` envelope says the server is gone:
    /// stopped by it, or not running in the first place.
    fn stopped(stdout: &[u8]) -> bool {
        serde_json::from_slice::<serde_json::Value>(stdout).is_ok_and(|value| {
            value.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
                && matches!(
                    value.get("server").and_then(serde_json::Value::as_str),
                    Some("stopped" | "not_running")
                )
        })
    }

    /// Reads a `pairmux --json peek` envelope. `None` for anything that is
    /// not a successful answer about a terminal - no terminal, no state, a
    /// server that is not answering - which the watcher counts as unanswered
    /// rather than reading as "alive".
    fn parse(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
        if value.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
            return None;
        }
        let status = value.get("status")?.as_str()?;
        let dead = status == "dead";
        let exit = value.get("exit").and_then(|exit| {
            // A signal first: a signalled death and a plain `exit 1` are the
            // same byte in a process exit code, and a card that could not
            // tell them apart would call an agent the user stopped a failing
            // one.
            if let Some(signal) = exit.get("signal").and_then(serde_json::Value::as_str) {
                return Some(ExitInfo {
                    code: None,
                    signal: Some(signal_name(signal)),
                });
            }
            let code = exit.get("code")?.as_i64()?;
            Some(ExitInfo {
                code: i32::try_from(code).ok(),
                signal: None,
            })
        });
        let size = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|size| u16::try_from(size).ok())
                .filter(|size| *size > 0)
        };
        Some(Self {
            dead,
            hooks_active: value
                .pointer("/agent/hooks")
                .and_then(serde_json::Value::as_str)
                == Some("active"),
            activity: value
                .pointer("/agent/state")
                .filter(|state| !dead && state.is_string())
                .and_then(|state| AgentActivity::deserialize(state).ok()),
            exit,
            window: size("cols").zip(size("rows")),
            pid: value
                .get("pid")
                .and_then(serde_json::Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok()),
            held: value.get("held").and_then(serde_json::Value::as_bool) == Some(true),
        })
    }
}

/// A signal as a session card shows it: lowercase, and named.
///
/// pairmux reports a name without `SIG` where it has one and the number as a
/// string where it does not. A card is read by a person, so the numbers of
/// the signals a coding agent actually dies of are turned back into names,
/// and anything else is passed through rather than guessed at.
fn signal_name(signal: &str) -> String {
    let named = match signal.trim() {
        "1" => "hup",
        "2" => "int",
        "3" => "quit",
        "6" => "abrt",
        "9" => "kill",
        "13" => "pipe",
        "15" => "term",
        other => return other.trim_start_matches("SIG").to_ascii_lowercase(),
    };
    named.to_owned()
}

/// Where pairmux is and what version it is, resolved once at launch.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    pub binary: PathBuf,
    pub version: (u32, u32, u32),
}

impl Found {
    pub(crate) fn label(&self) -> String {
        let (major, minor, patch) = self.version;
        format!("pairmux {major}.{minor}.{patch}")
    }
}

/// What every refusal ends with: how to get pairmux, and what dropping the
/// flag costs - the session still shares either way; only the two sizes stop
/// being independent.
const INSTALL: &str = "Install it with `uv tool install pairmux` (on macOS also `brew install \
     --cask treeleaves30760/pairmux/pairmux`, or the installer at \
     https://pairmux.treeleaves30760.com), or set ALC_PAIRMUX to the binary. Or drop the flag - \
     sharing works without it, but the size is then this terminal's and the page scales the \
     agent's screen to fit.";

/// Resolves pairmux, or explains what is missing.
///
/// `ALC_PAIRMUX` first, then `pairmux` on PATH. Every refusal names the
/// thing, where alc looked, and how to get it.
///
/// The version check is remembered for the life of the process, keyed by the
/// binary's path, size, modification time and file identity (`Stamp`): a hub creates many sessions,
/// and on a loaded machine one `pairmux version` per create is a process
/// start it can wait seconds for. An upgrade in place, or `ALC_PAIRMUX`
/// pointing somewhere else, changes the key and is checked afresh. Only an
/// answer that passed is remembered; a refusal is asked again next time.
pub(crate) fn find() -> Result<Found> {
    remembered(checked(), locate()?, check)
}

/// `check(binary)`, unless `memory` holds a passing answer for this very
/// file (`Stamp`).
fn remembered(
    memory: &std::sync::Mutex<Option<(Stamp, Found)>>,
    binary: PathBuf,
    check: impl FnOnce(PathBuf) -> Result<Found>,
) -> Result<Found> {
    let stamp = Stamp::of(&binary);
    if let Some(stamp) = &stamp
        && let Some(found) = memory.lock().ok().and_then(|memory| {
            memory
                .as_ref()
                .filter(|(seen, _)| seen == stamp)
                .map(|(_, found)| found.clone())
        })
    {
        return Ok(found);
    }
    let found = check(binary)?;
    if let Some(stamp) = stamp
        && let Ok(mut memory) = memory.lock()
    {
        *memory = Some((stamp, found.clone()));
    }
    Ok(found)
}

/// What identifies one pairmux binary for `find`'s memory of its version:
/// its path, size and modification time, and the identity the executable
/// record uses (`runtime::verified`): the file's id and change time, so a
/// replacement given the same size and a copied modification time is still
/// another file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    binary: PathBuf,
    len: u64,
    modified: std::time::SystemTime,
    identity: FileIdentity,
}

/// The part of a stamp that `std::fs::Metadata` does not give on every
/// platform: volume and file id, change time, and (Windows) creation time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileIdentity {
    volume: u64,
    index: u64,
    changed: u64,
    created: u64,
}

impl Stamp {
    /// `None` when the file cannot be read, or its identity cannot, which
    /// `find` then never trusts a remembered answer for. Follows a link, as
    /// running the binary does.
    fn of(binary: &Path) -> Option<Self> {
        let file = std::fs::File::open(binary).ok()?;
        let metadata = file.metadata().ok()?;
        let stamp = crate::runtime::verified::stamp_of_open(&file).ok()?;
        Some(Self {
            binary: binary.to_owned(),
            len: metadata.len(),
            modified: metadata.modified().ok()?,
            identity: FileIdentity {
                volume: stamp.volume,
                index: stamp.index,
                changed: stamp.changed,
                created: stamp.created,
            },
        })
    }
}

/// The last binary `find` checked and passed.
fn checked() -> &'static std::sync::Mutex<Option<(Stamp, Found)>> {
    static CHECKED: std::sync::Mutex<Option<(Stamp, Found)>> = std::sync::Mutex::new(None);
    &CHECKED
}

/// What one alc learned from `pairmux version` about one file, handed to
/// another so it need not start the same process again: a `--mux` client
/// sends it with its create (`ctl::CreateRequest::mux_vouch`), and the hub,
/// which checks the pairmux it finds itself, takes it instead of running
/// `pairmux version` when it names that very file as it is now - the same
/// stamp (path, size, modification time and file identity) `find`'s own
/// memory is keyed by.
///
/// It crosses a socket between builds that may differ. The identity is
/// optional on the wire: a hub of this build takes no vouch without it (an
/// older client's, which names the file by path, size and time alone) and
/// checks the binary itself, and an older hub ignores the field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Vouch {
    binary: PathBuf,
    len: u64,
    /// The modification time, as seconds and nanoseconds since 1970.
    modified: (u64, u32),
    version: (u32, u32, u32),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<FileIdentity>,
}

impl Vouch {
    fn new(stamp: &Stamp, version: (u32, u32, u32)) -> Option<Self> {
        let since = stamp.modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Self {
            binary: stamp.binary.clone(),
            len: stamp.len,
            modified: (since.as_secs(), since.subsec_nanos()),
            version,
            identity: Some(stamp.identity),
        })
    }

    /// The stamp this vouches for; `None` for a vouch without an identity.
    fn stamp(&self) -> Option<Stamp> {
        Some(Stamp {
            binary: self.binary.clone(),
            len: self.len,
            modified: std::time::UNIX_EPOCH
                + std::time::Duration::new(self.modified.0, self.modified.1),
            identity: self.identity?,
        })
    }
}

/// This process's vouch for `found`: the file as it was when this process
/// ran `pairmux version` on it and it passed. `None` when this process did
/// not check that binary itself.
pub(crate) fn vouch(found: &Found) -> Option<Vouch> {
    vouch_from(checked(), found)
}

fn vouch_from(memory: &std::sync::Mutex<Option<(Stamp, Found)>>, found: &Found) -> Option<Vouch> {
    let memory = memory.lock().ok()?;
    let (stamp, passed) = memory.as_ref()?;
    if passed.binary != found.binary {
        return None;
    }
    Vouch::new(stamp, passed.version)
}

/// `find`, for a hub creating a session a client has vouched for: when the
/// pairmux this process locates is the very file the client checked,
/// unchanged since, the client's answer is this one's too and no `pairmux
/// version` is started. It is held to the same floor, with the same refusal.
/// Any other binary, or a file changed since, is checked as `find` checks it.
pub(crate) fn find_vouched(vouch: Option<&Vouch>) -> Result<Found> {
    remembered(checked(), locate()?, |binary| {
        accept_vouch(vouch, binary, check)
    })
}

fn accept_vouch(
    vouch: Option<&Vouch>,
    binary: PathBuf,
    check: impl FnOnce(PathBuf) -> Result<Found>,
) -> Result<Found> {
    match vouch {
        Some(vouch)
            if vouch
                .stamp()
                .is_some_and(|vouched| Stamp::of(&binary).is_some_and(|now| now == vouched)) =>
        {
            require_floor(vouch.version, &binary)?;
            Ok(Found {
                binary,
                version: vouch.version,
            })
        }
        _ => check(binary),
    }
}

/// Runs `pairmux version` and holds it to the floor.
fn check(binary: PathBuf) -> Result<Found> {
    let text = read_version(&binary)?;
    let version = parse_version(&text).with_context(|| {
        format!(
            "could not read a version out of `{} version` (it printed {:?})",
            binary.display(),
            text.trim()
        )
    })?;
    require_floor(version, &binary)?;
    Ok(Found { binary, version })
}

fn locate() -> Result<PathBuf> {
    if let Some(named) = std::env::var_os(OVERRIDE_ENV).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(&named);
        let resolved = if path.is_absolute() || path.components().count() > 1 {
            path.is_file().then(|| path.clone())
        } else {
            which::which(&path).ok()
        };
        return resolved.ok_or_else(|| {
            anyhow!(
                "{OVERRIDE_ENV} names {}, which is not a program alc can find. Point it at the \
                 pairmux binary, or unset it to use the one on PATH.",
                path.display()
            )
        });
    }
    which::which("pairmux").map_err(|_| {
        anyhow!(
            "`--mux` needs pairmux {} or newer and there is none on PATH. {INSTALL}",
            floor()
        )
    })
}

fn floor() -> String {
    let (major, minor, patch) = MIN_VERSION;
    format!("{major}.{minor}.{patch}")
}

fn require_floor(version: (u32, u32, u32), binary: &Path) -> Result<()> {
    if version < MIN_VERSION {
        bail!(
            "{}",
            too_old(version, binary, &fix_for(binary, overridden(), &env_var))
        );
    }
    Ok(())
}

/// The refusal for a pairmux older than [`MIN_VERSION`]: the version found
/// and where, the version needed, and the one thing that fixes it.
fn too_old(version: (u32, u32, u32), binary: &Path, fix: &Fix) -> String {
    let (major, minor, patch) = version;
    let named = match fix {
        Fix::Override => format!(" (named by {OVERRIDE_ENV})"),
        Fix::Run(_) => String::new(),
    };
    format!(
        "`--mux` needs pairmux {} or newer, and the pairmux alc found is {major}.{minor}.{patch}, \
         at {}{named}. {} Or drop the flag - sharing works without it, but the size is then this \
         terminal's and the page scales the agent's screen to fit.",
        floor(),
        binary.display(),
        fix.sentence()
    )
}

/// What puts a new enough pairmux where alc will find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fix {
    /// One command, chosen by how the pairmux found was installed.
    Run(&'static str),
    /// `ALC_PAIRMUX` chose the binary, so changing it is the fix: upgrading
    /// whatever is on PATH would change nothing.
    Override,
}

impl Fix {
    fn sentence(&self) -> String {
        match self {
            Self::Run(command) => format!("Run `{command}`, then retry."),
            Self::Override => format!(
                "Point {OVERRIDE_ENV} at pairmux {} or newer, or unset it to use the pairmux on \
                 PATH.",
                floor()
            ),
        }
    }

    /// The same, the length of one `alc doctor` row.
    pub(crate) fn short(&self) -> String {
        match self {
            Self::Run(command) => format!("run `{command}`"),
            Self::Override => format!("point {OVERRIDE_ENV} at a newer pairmux"),
        }
    }
}

/// Whether `ALC_PAIRMUX` is what chose the binary, as [`locate`] decides it.
fn overridden() -> bool {
    std::env::var_os(OVERRIDE_ENV).is_some_and(|value| !value.is_empty())
}

fn env_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

/// The fix for a too-old pairmux at `binary`. A uv tool is upgraded with uv
/// (`pairmux update` exists too, but only in some versions), a Homebrew cask
/// with brew, and anything else is replaced by the install the docs lead
/// with. `env` is the environment, a parameter so tests can stage uv's
/// directories.
fn fix_for(
    binary: &Path,
    overridden: bool,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Fix {
    if overridden {
        return Fix::Override;
    }
    let text = binary
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('\\', "/");
    if ["/caskroom/", "/homebrew/", "/linuxbrew/"]
        .iter()
        .any(|part| text.contains(part))
    {
        return Fix::Run("brew upgrade --cask pairmux");
    }
    if uv_installed(binary, env) {
        return Fix::Run("uv tool upgrade pairmux");
    }
    Fix::Run("uv tool install --force pairmux")
}

/// Whether `binary` is uv's install of the `pairmux` tool: uv has a receipt
/// for it, and the binary is the one uv put in its executable directory (or
/// the tool's own environment). A pairmux elsewhere, beside a uv install it
/// is not, would not be changed by upgrading that.
fn uv_installed(binary: &Path, env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let tools = env("UV_TOOL_DIR").map(PathBuf::from).or_else(|| {
        if cfg!(windows) {
            env("APPDATA").map(|base| PathBuf::from(base).join("uv").join("tools"))
        } else {
            env("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(".local").join("share")))
                .map(|data| data.join("uv").join("tools"))
        }
    });
    let Some(tool) = tools.map(|tools| tools.join("pairmux")) else {
        return false;
    };
    if !tool.join("uv-receipt.toml").is_file() {
        return false;
    }
    let bin = env("UV_TOOL_BIN_DIR")
        .or_else(|| env("XDG_BIN_HOME"))
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".local").join("bin")));
    let same = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let canonical = std::fs::canonicalize(binary).ok();
    let in_tool = canonical.as_ref().is_some_and(|binary| {
        std::fs::canonicalize(&tool).is_ok_and(|tool| binary.starts_with(tool))
    });
    let in_bin = binary
        .parent()
        .zip(bin.as_deref())
        .is_some_and(|(parent, bin)| same(parent, bin));
    in_tool || in_bin
}

/// Runs `pairmux version` and returns what it printed.
///
/// In alc's own environment like every other invocation: a `pairmux` run
/// with a parent terminal's hierarchy variables could otherwise answer about
/// something else, or refuse.
fn read_version(binary: &Path) -> Result<String> {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .envs(base_environment())
        .env("PAIRMUX_BACKEND", "builtin")
        .arg("version");
    let output = run_step(&mut command, None, Step::Version, binary)?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Parses `pairmux version`, which prints `1.10.0`.
///
/// Read as semver: a leading `v` or `pairmux ` is tolerated, and a
/// pre-release (`1.10.0-rc.1`) counts as older than its release, as semver
/// orders it - a release candidate may not have everything the release
/// does. An unparseable line is an error rather than an optimistic pass,
/// because the alternative is failing later with pairmux's own message about
/// an option it has never heard of.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let word = text
        .split_whitespace()
        .find(|word| {
            word.trim_start_matches('v')
                .starts_with(|c: char| c.is_ascii_digit())
        })?
        .trim_start_matches('v');
    let (core, prerelease) = match word.split_once(['-', '+']) {
        Some((core, rest)) => (
            core,
            word[core.len()..].starts_with('-') && !rest.is_empty(),
        ),
        None => (word, false),
    };
    let mut parts = core.split('.').map(|part| part.parse::<u32>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    if prerelease {
        // Below its release and above everything before it.
        return Some(match version {
            (major, minor, patch) if patch > 0 => (major, minor, patch - 1),
            (major, minor, _) if minor > 0 => (major, minor - 1, u32::MAX),
            (major, _, _) => (major.saturating_sub(1), u32::MAX, u32::MAX),
        });
    }
    Some(version)
}

/// The variables a pairmux process is given from alc's own environment, and
/// nothing else.
///
/// An allow-list, so what reaches a multiplexer client - and the server the
/// first one starts - is decided here rather than by whichever shell
/// started the hub: no provider keys, no `PAIRMUX_*` hierarchy variables,
/// no `TMUX`. What is on it is what a process needs to run and draw on this
/// platform.
fn base_environment() -> Vec<(OsString, OsString)> {
    #[cfg(unix)]
    const KEEP: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "COLORTERM",
    ];
    #[cfg(windows)]
    const KEEP: &[&str] = &[
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "SYSTEMDRIVE",
        "WINDIR",
        "COMSPEC",
        "USERPROFILE",
        "USERNAME",
        "USERDOMAIN",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "TEMP",
        "TMP",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
        "TERM",
        "COLORTERM",
    ];
    KEEP.iter()
        .filter_map(|name| Some((OsString::from(name), std::env::var_os(name)?)))
        .collect()
}

/// The agent's launch, as `pairmux new` is handed it.
pub(crate) struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// The agent's whole environment, in the order it is written.
    pub env: Vec<(String, String)>,
}

impl Launch {
    /// The launch a plain shared session would run under its pty, with the
    /// environment that pty would give it (`PtyCommand::environment`).
    pub(crate) fn agent(program: &Path, spec: &crate::launch::LaunchSpec) -> Result<Self> {
        let command = PtyCommand::agent(program, spec);
        // `pairmux new` resolves a relative program against `--cwd`, where
        // alc resolved it against its own directory. Absolute, it is the
        // same file either way.
        let program = std::path::absolute(program)
            .with_context(|| format!("failed to resolve {}", program.display()))?;
        Ok(Self {
            program,
            args: command.args.clone(),
            env: command.environment(),
        })
    }

    /// `--env-stdin`'s records: `KEY=VALUE`, each followed by a NUL.
    ///
    /// Only a variable pairmux would refuse is left out (`record_name`), so
    /// the agent gets the environment a plain session's pty would give it -
    /// Windows' per-drive `=C:` directory variables included.
    fn records(&self) -> Vec<u8> {
        let mut records = Vec::new();
        for (name, value) in &self.env {
            if !record_name(name) || value.contains('\0') {
                continue;
            }
            records.extend_from_slice(name.as_bytes());
            records.push(b'=');
            records.extend_from_slice(value.as_bytes());
            records.push(0);
        }
        records
    }
}

/// Whether `name` survives as an `--env-stdin` record name.
///
/// pairmux reads a record's name up to its first `=`, after one leading `=`
/// that is part of the name - Windows keeps a hidden variable per drive,
/// `=C:`, holding that drive's current directory. So a name is valid when it
/// is non-empty, has no NUL, and has no `=` past its first character, and
/// that first `=` is not all there is. `=`, `=v=…` read as `=v` plus a value
/// for `=v=`, so a second `=` anywhere is refused here rather than split.
fn record_name(name: &str) -> bool {
    let rest = name.strip_prefix('=').unwrap_or(name);
    !rest.is_empty() && !rest.contains('=') && !name.contains('\0')
}

impl Mux {
    /// Names the server and terminal for one alc session, under `run_dir`.
    ///
    /// The id is already unguessable and unique per launch (`id::generate`),
    /// so nothing else needs to go into the socket name - and nothing else
    /// may, because a name derived from anything reusable is what makes a
    /// second launch attach to the first one's agent.
    pub(crate) fn for_session(id: &str, run_dir: &Path) -> Result<Self> {
        Self::for_session_in(id, crate::runtime::scope(), run_dir)
    }

    fn for_session_in(
        id: &str,
        scope: &crate::runtime::RuntimeScope,
        run_dir: &Path,
    ) -> Result<Self> {
        let socket = match scope {
            crate::runtime::RuntimeScope::Legacy => format!("alc-{}", id.to_ascii_lowercase()),
            scope => format!("alc-{}-{}", scope.identity(), id.to_ascii_lowercase()),
        };
        // pairmux's own rule is `^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$`. Stricter
        // here - no dots, so nothing in it can read as a path - and checked
        // here, so a bad id is alc's bug, said as one, rather than pairmux's
        // usage error.
        if socket.len() > 64
            || !socket
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            bail!("'{id}' cannot name a pairmux socket; this is an alc bug - please report it");
        }
        let state_dir = run_dir.join("mux-state").join(id.to_ascii_lowercase());
        Ok(Self {
            socket,
            terminal: TERMINAL.to_owned(),
            runtime_dir: path_text(&runtime_dir(run_dir))?,
            state_dir: path_text(&state_dir)?,
        })
    }

    /// The environment every pairmux invocation for this session runs in.
    ///
    /// Built, not inherited (see the module note): the allow-list from
    /// alc's own environment, the built-in backend, and this session's
    /// directories. `XDG_CONFIG_HOME` points at a directory that does not
    /// exist, which is how pairmux is told there is no approval policy: the
    /// user's own `~/.config/pairmux/policy` would otherwise be matched
    /// against the agent's launch, and could refuse it.
    pub(crate) fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut env = base_environment();
        env.extend([
            (OsString::from("PAIRMUX_BACKEND"), OsString::from("builtin")),
            (
                OsString::from("PAIRMUX_TMPDIR"),
                OsString::from(&self.runtime_dir),
            ),
            (
                OsString::from("PAIRMUX_STATE_DIR"),
                OsString::from(&self.state_dir),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                Path::new(&self.state_dir).join("config").into_os_string(),
            ),
        ]);
        env
    }

    /// A pairmux command addressed at this session's server.
    fn command(&self, binary: &Path) -> Command {
        let mut command = Command::new(binary);
        command
            .env_clear()
            .envs(self.environment())
            .args(["--json", "--socket", &self.socket]);
        command
    }

    fn run(&self, binary: &Path, step: Step, args: &[&str]) -> Result<std::process::Output> {
        run_step(self.command(binary).args(args), None, step, binary)
    }

    /// The command for `new`. pairmux decides which programs it knows how
    /// to hook, so even for an overridden agent binary the only decision
    /// here is whether this pairmux understands the flag.
    fn create_command(
        &self,
        found: &Found,
        launch: &Launch,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Command {
        let size = format!("{}x{}", cols.clamp(20, 1000), rows.clamp(4, 1000));
        let mut command = self.command(&found.binary);
        command
            .args(["new", "--name", &self.terminal, "--cwd"])
            .arg(cwd)
            .args([
                "--size",
                &size,
                "--no-log",
                "--bare",
                "--env-stdin",
                "--hold-output",
            ]);
        if found.version >= AGENT_STATE_VERSION {
            command.arg("--agent-hooks");
        }
        command.arg("--").arg(&launch.program).args(&launch.args);
        command
    }

    /// Starts the server and the terminal the agent runs in.
    ///
    /// One command, and the server is started by it, which is why its
    /// environment is alc's own (`environment`) rather than the launch's.
    /// The launch's environment goes on stdin. The terminal starts at
    /// `cols`x`rows` and returns to that size whenever no sizing client is
    /// attached, so the agent's first look at its terminal is the size the
    /// mirror is about to attach at.
    ///
    /// `--hold-output`: the agent starts now, but nothing it prints is
    /// processed until the mirror attaches (`mirror_command`), so the mirror
    /// gets it from the first byte and with no rendering of the screen ahead
    /// of it. Until then the agent is running with nobody reading it, which
    /// is why every caller must either attach the mirror or `stop` the
    /// server - `Session::start` confirms the attach and stops the server
    /// when it is refused, and `Hub::create` stops it on any failure.
    ///
    /// A program pairmux cannot find or run fails here and leaves no
    /// terminal behind. Any other failure may have left a server; the
    /// caller stops it either way.
    pub(crate) fn create(
        &self,
        found: &Found,
        launch: &Launch,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<Snapshot> {
        prepare_runtime_dir(Path::new(&self.runtime_dir))?;
        crate::remote::settings::restricted_dir(Path::new(&self.state_dir))?;
        let binary = &found.binary;
        let mut command = self.create_command(found, launch, cwd, cols, rows);
        // The records go in on a thread of `run_step`'s, so a pairmux that
        // refuses before reading its stdin cannot leave this waiting to
        // write into a full pipe.
        let output = run_step(&mut command, Some(launch.records()), Step::New, binary)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(snapshot) = Snapshot::parse(&stdout) {
            // Checked from `new`'s own reply: it comes before any client
            // can have attached (nothing but alc knows the socket, and the
            // mirror is spawned after this returns), so a terminal that is
            // alive and not held here was either never held - a pairmux that
            // accepted the flag and did not hold, and with it the mirror's
            // first-byte guarantee gone - or is an agent exiting this very
            // moment, whose exit released the hold before pairmux recorded
            // it. Only the second is listed dead moments later, so that case
            // alone is asked again (`hold_was_kept`); a held reply, the
            // normal one, is taken as it is.
            let deadline = std::time::Instant::now() + EXIT_RECORD;
            let mut looks = 0;
            let later = std::iter::from_fn(|| {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(backoff(looks, EXIT_RECORD_POLL, EXIT_RECORD_POLL_MAX));
                looks += 1;
                Some(self.probe(binary))
            });
            if !hold_was_kept(&snapshot, later) {
                bail!(
                    "pairmux at {} started the agent without holding its output, so the browser \
                     could miss what it prints first; alc needs a pairmux that supports `new \
                     --hold-output`",
                    binary.display()
                );
            }
            return Ok(snapshot);
        }
        // pairmux's own message never quotes the environment it was given.
        bail!(
            "pairmux could not start the session: {}",
            failure(&stdout, &output.stderr)
        );
    }

    /// Everything alc asks about a session, read in one call.
    ///
    /// The watcher polls even a quiet session. Each look costs a process
    /// start, so the pid, exit and activity all come from the same `peek`.
    /// It answers from the state directory once the server has gone, so a
    /// recorded exit can still be read after the server exits. A terminal is
    /// listed dead only once its exit record is written (pairmux 1.9.0), so
    /// a dead terminal without one really was ended by `pairmux kill`.
    pub(crate) fn probe(&self, binary: &Path) -> Option<Snapshot> {
        let output = self
            .run(binary, Step::Peek, &["peek", &self.terminal])
            .ok()?;
        Snapshot::parse(&String::from_utf8_lossy(&output.stdout))
    }

    /// Delivers a viewer's keystrokes to the agent.
    ///
    /// `send --hex` and not a write to the mirror's terminal. The mirror, a
    /// stream client, has no prefix key to swallow a viewer's Ctrl-b, but a
    /// write there still passes the mirror pty's line discipline (raw only
    /// once the attach client has made it so) and, on Windows, ConPTY's
    /// input translation. `send` goes to the program directly - exact bytes,
    /// no key names, no newline translation.
    ///
    /// Bytes go in chunks, each one argument, and at most `SEND_BATCH` of
    /// them to one `send` - which concatenates its `--hex` arguments - so a
    /// pasted prompt cannot become a command line longer than the platform
    /// takes, and anything up to `SEND_BATCH` is one process.
    ///
    /// Callers deliver through the session's input queue (`input`), which
    /// gathers what is typed while one `send` runs into the next.
    pub(crate) fn send(&self, binary: &Path, bytes: &[u8]) -> Result<()> {
        for batch in bytes.chunks(SEND_BATCH) {
            let hex: Vec<String> = batch
                .chunks(SEND_CHUNK)
                .map(|chunk| chunk.iter().map(|byte| format!("{byte:02x}")).collect())
                .collect();
            let mut args = vec!["send", self.terminal.as_str(), "--hex"];
            args.extend(hex.iter().map(String::as_str));
            let sent = self.run(binary, Step::Send, &args)?;
            if !sent.status.success() {
                bail!(
                    "pairmux would not deliver input to the agent: {}",
                    failure(&String::from_utf8_lossy(&sent.stdout), &sent.stderr)
                );
            }
        }
        Ok(())
    }

    /// The command the hub runs under its pty to hold this session's mirror
    /// open.
    ///
    /// `attach --stream`: a client that is sent the agent's output and never
    /// a rendering of the screen in its place - not as it attaches (it is
    /// the client that releases `create`'s `--hold-output`, so it gets the
    /// output from the first byte), not on a resize, not when it falls
    /// behind, not around an alternate-screen switch. That is the stream the
    /// secret scrubber needs: it matches contiguous bytes, and a rendered
    /// screen splits a wrapped credential across rows. See the module note.
    ///
    /// A stream client sizes the terminal, so every change of size reaches
    /// pairmux through this pty, whoever asked for it - a page holding the
    /// size (`Session::resize_from_viewer`) or the user's terminal taking it
    /// back (`Session::resize_from_terminal`). That is what lets the size
    /// change hands without the mirror ever being anything but the
    /// terminal's size. It prints nothing of pairmux's own into the stream
    /// (`--stream` implies `--quiet`, and writes no alternate screen or reset
    /// of its own), and ends when the agent does.
    ///
    /// Named for the role rather than taking a flag, so a call site cannot
    /// say the wrong one.
    pub(crate) fn mirror_command(&self, binary: &Path) -> PtyCommand {
        let mut env: std::collections::BTreeMap<OsString, OsString> =
            self.environment().into_iter().collect();
        // What the mirror draws into is alc's own emulator, not the shell
        // that started the hub.
        env.insert(OsString::from("TERM"), OsString::from("xterm-256color"));
        env.insert(OsString::from("COLORTERM"), OsString::from("truecolor"));
        PtyCommand {
            program: binary.to_owned(),
            args: self.attach_argv(true),
            env,
            env_remove: Vec::new(),
            clear_env: true,
        }
    }

    /// The argv the user's own terminal runs to become a client of this
    /// session, after the binary.
    ///
    /// `--ignore-size` is only for this client. A second sizing client would
    /// take the size whenever it attached or was resized, and the agent
    /// would then draw for a size the hub's emulator is not:
    /// `permission::probe` would read the last rows of a grid that is no
    /// longer the agent's, and the page would show the agent laid out for
    /// another width.
    ///
    /// So this client never sizes. It is an ordinary client, which pairmux
    /// serves a rendering of its own screen - the one client alc neither
    /// scrubs nor probes, and the one the docs say is unmasked. It is not
    /// left without a say: `attach_mux` reports its size to the hub, which
    /// resizes the mirror to it, so the terminal becomes this client's size
    /// by way of the one client that sizes. Until it does - while a page
    /// holds the size - it shows whatever of the screen fits, anchored
    /// top-left, and `alc share` and `alc attach` both say so.
    ///
    /// It also cannot release `create`'s `--hold-output`: pairmux releases
    /// the hold for the first *sizing* client only, and an `--ignore-size`
    /// attach does not count. In alc's own order it cannot come first
    /// anyway: `alc share` and `alc attach` learn the socket from the
    /// session card, which exists only once `Session::start` has confirmed
    /// the mirror's attach. But a terminal that did attach first, by hand,
    /// would see nothing until the mirror was there, and the mirror would
    /// still get the agent's output from its first byte.
    pub(crate) fn terminal_argv(&self) -> Vec<OsString> {
        self.attach_argv(false)
    }

    /// `stream` for the mirror, an ordinary `--ignore-size` client for the
    /// user's terminal. pairmux refuses the two flags together.
    fn attach_argv(&self, stream: bool) -> Vec<OsString> {
        let mut argv: Vec<OsString> = ["--socket", &self.socket, "attach"]
            .iter()
            .map(OsString::from)
            .collect();
        match stream {
            true => argv.push(OsString::from("--stream")),
            false => argv.extend([OsString::from("--ignore-size"), OsString::from("--quiet")]),
        }
        argv.push(OsString::from(&self.terminal));
        argv
    }

    /// Asks the agent to stop, the way a hangup on its terminal would.
    ///
    /// A signal to the agent's own process, not a pairmux command: `pairmux
    /// kill` records no exit, so the card would shrug at a session the user
    /// deliberately stopped, where a hangup leaves `exit: {"signal":"HUP"}`
    /// behind for the watcher to read.
    ///
    /// `Session::kill` escalates to `stop` for an agent that ignores it.
    #[cfg(unix)]
    pub(crate) fn hangup(&self, pid: u32) -> Result<()> {
        let pid = i32::try_from(pid).context("the agent's process id does not fit a pid")?;
        // SAFETY: a plain `kill(2)`. The pid is one pairmux reported as this
        // session's own program, and SIGHUP is what a terminal closing sends
        // - the same signal `PtyHost::kill` delivers to an unwrapped agent.
        if unsafe { libc::kill(pid, libc::SIGHUP) } != 0 {
            return Err(std::io::Error::last_os_error()).context("failed to stop the agent");
        }
        Ok(())
    }

    /// Stops everything alc started to host this session.
    ///
    /// `kill --all --server` ends the terminal's whole process tree (a
    /// hang-up, then a hard kill after a grace period), every attached client
    /// with it, and then the server itself, returning only once the server is
    /// gone - no process, socket, lock or log left. A terminal whose program
    /// had already ended keeps its exit record. No server running is
    /// success, so this is safe to call more than once and on a session that
    /// has already ended.
    ///
    /// The session's state goes afterwards whatever pairmux answered: a
    /// failed or timed-out stop is reported, but leaving the state behind
    /// would only add a second leftover to the first.
    pub(crate) fn stop(&self, binary: &Path) -> Result<()> {
        let killed = self
            .run(binary, Step::Stop, &["kill", "--all", "--server"])
            .and_then(|output| match Snapshot::stopped(&output.stdout) {
                true => Ok(()),
                false => bail!(
                    "pairmux could not stop the session's server: {}",
                    failure(&String::from_utf8_lossy(&output.stdout), &output.stderr)
                ),
            });
        let removed = match std::fs::remove_dir_all(&self.state_dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("failed to remove {}", self.state_dir))
            }
            _ => Ok(()),
        };
        killed.and(removed)
    }
}

/// What `reap_orphans` did with one session's leftovers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reaped {
    /// The agent had ended: its server (if still up) was stopped and its
    /// state removed.
    Ended,
    /// pairmux knows no terminal there - a create that failed, or state a
    /// server never wrote to: only the directory was removed.
    StateOnly,
    /// The agent is still running with no hub to watch it, and was left
    /// alone, as a tmux session's server was before: the user may still be
    /// working in it from a terminal attached to it directly.
    LeftRunning,
}

/// Cleans up after `--mux` sessions a previous hub in this runtime died
/// without finishing - called once by a starting hub, which owns the
/// runtime alone, so every session directory found here is an orphan.
///
/// The same line the tmux-era cleanup drew: a still-running agent is not
/// killed (its server is left, as a tmux server was). What is new is that
/// the session's pairmux state no longer outlives an agent that has
/// ended. Without a usable pairmux nothing here can be told apart, so
/// nothing is touched.
pub(crate) fn reap_orphans(run_dir: &Path) -> Vec<(String, Reaped)> {
    let Ok(entries) = std::fs::read_dir(run_dir.join("mux-state")) else {
        return Vec::new();
    };
    let entries: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let Ok(found) = find() else {
        return Vec::new();
    };
    let mut reaped = Vec::new();
    for entry in entries {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        // Only a directory alc itself would have named for this session.
        let Ok(mux) = Mux::for_session(&id, run_dir) else {
            continue;
        };
        if Path::new(&mux.state_dir) != entry.path() {
            continue;
        }
        // A probe can fail for a moment; three misses mean pairmux has
        // nothing there.
        let snapshot = (0..3).find_map(|attempt| {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            mux.probe(&found.binary)
        });
        let outcome = match snapshot {
            Some(snapshot) if !snapshot.dead => Reaped::LeftRunning,
            Some(_) => {
                let _ = mux.stop(&found.binary);
                Reaped::Ended
            }
            // No terminal to stop, so no server is touched either.
            None => {
                let _ = std::fs::remove_dir_all(&mux.state_dir);
                Reaped::StateOnly
            }
        };
        reaped.push((id, outcome));
    }
    reaped
}

/// Where a runtime's pairmux servers keep their sockets: `<run_dir>/mux`,
/// unless that is too deep for a socket path.
///
/// pairmux puts the socket at `<dir>/pairmux-<uid>/<name>.sock` (unix) or
/// `<dir>\run\<name>.sock` (Windows) and refuses a directory too deep for
/// one. alc's run directory sits under the user's configuration directory,
/// which a long home directory or `ALC_CONFIG_DIR` can push past that, so
/// the fallback is a short directory of alc's own under the system's
/// temporary directory - private to this user, as tmux's own is.
fn runtime_dir(run_dir: &Path) -> PathBuf {
    let preferred = run_dir.join("mux");
    if fits(&preferred) {
        return preferred;
    }
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` cannot fail and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        PathBuf::from(format!("/tmp/alc-{uid}-mux"))
    }
    #[cfg(windows)]
    {
        std::env::temp_dir().join("alc-mux")
    }
}

fn fits(dir: &Path) -> bool {
    #[cfg(unix)]
    let inner = {
        // SAFETY: as above.
        let uid = unsafe { libc::geteuid() };
        format!("/pairmux-{uid}").len()
    };
    #[cfg(windows)]
    let inner = "\\run".len();
    dir.as_os_str().len() + inner + SOCKET_FILE <= SOCKET_PATH_LIMIT
}

/// Makes sure a runtime directory is alc's own before pairmux puts a socket
/// in it.
///
/// The fallback lives in a world-writable directory, where somebody else
/// could have created it first: a socket in a directory another account
/// controls is a socket that account can replace. Refused rather than used.
fn prepare_runtime_dir(dir: &Path) -> Result<()> {
    crate::remote::settings::restricted_dir(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(dir)
            .with_context(|| format!("failed to inspect {}", dir.display()))?;
        // SAFETY: `geteuid` cannot fail and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            bail!(
                "{} is not a private directory of this user's, so alc will not run pairmux \
                 there; remove it and retry",
                dir.display()
            );
        }
    }
    Ok(())
}

/// [`find`] for `alc doctor`, which also wants a pairmux too old to use, and
/// what fixes it: `Err(Some(..))` for that one, `Err(None)` when there is
/// none or it printed no version. `pairmux version` runs once; asking it a
/// second time for the same answer cost doctor a process spawn.
pub(crate) fn find_or_installed() -> std::result::Result<Found, Option<(Found, Fix)>> {
    let binary = locate().map_err(|_| None)?;
    let text = read_version(&binary).map_err(|_| None)?;
    let version = parse_version(&text).ok_or(None)?;
    if version < MIN_VERSION {
        let fix = fix_for(&binary, overridden(), &env_var);
        return Err(Some((Found { binary, version }, fix)));
    }
    Ok(Found { binary, version })
}

/// The `alc doctor` row for a pairmux too old for `--mux`.
pub(crate) fn too_old_row(found: &Found, fix: &Fix) -> String {
    let (major, minor, patch) = found.version;
    format!(
        "{major}.{minor}.{patch} at {} · `--mux` needs {} or newer · {}",
        found.binary.display(),
        floor(),
        fix.short()
    )
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str().map(str::to_owned).with_context(|| {
        format!(
            "{} is not valid Unicode, which pairmux cannot be pointed at",
            path.display()
        )
    })
}

/// pairmux's own explanation of a failure: the envelope's message when it
/// printed one, its stderr otherwise.
fn failure(stdout: &str, stderr: &[u8]) -> String {
    serde_json::from_str::<serde_json::Value>(stdout.trim())
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(stderr).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every step's ceiling for one test, by the thread running it: tests
    /// run side by side, and only these few want short ceilings.
    static CEILINGS: std::sync::Mutex<Vec<(std::thread::ThreadId, std::time::Duration)>> =
        std::sync::Mutex::new(Vec::new());

    pub(super) fn ceiling() -> Option<std::time::Duration> {
        let me = std::thread::current().id();
        CEILINGS
            .lock()
            .ok()?
            .iter()
            .find(|(thread, _)| *thread == me)
            .map(|(_, ceiling)| *ceiling)
    }

    /// A pairmux that never answers, whatever it is asked: it lives about a
    /// minute, far longer than any of these tests allows a step, so a step
    /// that ends inside `PROMPT` was ended by its ceiling and not by the stub.
    ///
    /// Stopping it must leave nothing behind. On unix the step's own child is
    /// the sleeper (`exec`). On Windows a `.cmd` runs in `cmd.exe`, which the
    /// step stops, and what it was running is a loop of one-second waits: the
    /// loop dies with `cmd.exe`, and the one wait in flight ends by itself
    /// within a second. Each turn of the loop leaves a line in `ticks`, which
    /// is how `assert_stopped` sees the loop has gone.
    fn hanging_pairmux(dir: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let stub = dir.join("pairmux.cmd");
            std::fs::write(
                &stub,
                "@echo off\r\nfor /l %%i in (1,1,60) do (\r\n  echo.>>\"%~dp0ticks\"\r\n  \
                 ping -n 2 127.0.0.1 >nul 2>nul\r\n)\r\n",
            )
            .unwrap();
            stub
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let stub = dir.join("pairmux");
            std::fs::write(&stub, "#!/bin/sh\nexec sleep 60\n").unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            stub
        }
    }

    /// Proves every hanging stub started in `dir` was stopped, rather than
    /// left to run out its minute. On unix the step waited on the very
    /// process it killed, which is proof already. On Windows the loop must
    /// stop adding to `ticks`: watched for longer than one turn of it.
    fn assert_stopped(dir: &Path) {
        #[cfg(windows)]
        {
            let ticks = || std::fs::read(dir.join("ticks")).map_or(0, |bytes| bytes.len());
            let before = ticks();
            std::thread::sleep(std::time::Duration::from_secs(4));
            assert_eq!(ticks(), before, "a hanging stub was left running");
        }
        #[cfg(unix)]
        let _ = dir;
    }

    /// Runs `f` with every step's ceiling at `ceiling`, and how long it took.
    fn bounded<T>(ceiling: std::time::Duration, f: impl FnOnce() -> T) -> (T, std::time::Duration) {
        let me = std::thread::current().id();
        CEILINGS.lock().unwrap().push((me, ceiling));
        let started = std::time::Instant::now();
        let out = f();
        let took = started.elapsed();
        CEILINGS.lock().unwrap().retain(|(thread, _)| *thread != me);
        (out, took)
    }

    const QUICK: std::time::Duration = std::time::Duration::from_millis(400);
    /// Half the stub's own minute: a step that ends inside it was ended by
    /// its ceiling. It also holds the spawn, which has taken seconds on a
    /// loaded machine, and that is all the margin is for.
    const PROMPT: std::time::Duration = std::time::Duration::from_secs(30);

    fn stub_mux(run_dir: &Path) -> Mux {
        Mux::for_session_in(
            "claude-HANGSTUB01",
            &crate::runtime::RuntimeScope::Legacy,
            run_dir,
        )
        .unwrap()
    }

    #[test]
    fn a_pairmux_that_hangs_on_version_is_given_up_on_and_named() {
        let dir = tempfile::tempdir().unwrap();
        let stub = hanging_pairmux(dir.path());
        let (checked, took) = bounded(QUICK, || check(stub.clone()));
        let error = format!("{:#}", checked.unwrap_err());
        assert!(
            error.contains("`pairmux version` did not finish"),
            "{error}"
        );
        assert!(took < PROMPT, "took {took:?}");
        assert_stopped(dir.path());
    }

    #[test]
    fn a_pairmux_that_hangs_on_new_fails_the_create_saying_so() {
        let dir = tempfile::tempdir().unwrap();
        let stub = Found {
            binary: hanging_pairmux(dir.path()),
            version: MIN_VERSION,
        };
        let mux = stub_mux(dir.path());
        let launch = Launch {
            program: PathBuf::from("agent"),
            args: Vec::new(),
            env: vec![("KEY".to_owned(), "value".to_owned())],
        };
        let (created, took) = bounded(QUICK, || mux.create(&stub, &launch, dir.path(), 80, 24));
        let error = format!("{:#}", created.unwrap_err());
        assert!(error.contains("`pairmux new` did not finish"), "{error}");
        assert!(
            !error.contains("value"),
            "the launch's environment leaked: {error}"
        );
        assert!(took < PROMPT, "took {took:?}");
        assert_stopped(dir.path());
    }

    #[test]
    fn a_pairmux_that_hangs_on_peek_send_or_stop_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let stub = hanging_pairmux(dir.path());
        let mux = stub_mux(dir.path());
        // A probe that gets no answer is a probe that failed, as before.
        let (probed, took) = bounded(QUICK, || mux.probe(&stub));
        assert!(probed.is_none());
        assert!(took < PROMPT, "peek took {took:?}");

        let (sent, took) = bounded(QUICK, || mux.send(&stub, b"x"));
        let error = format!("{:#}", sent.unwrap_err());
        assert!(error.contains("`pairmux send` did not finish"), "{error}");
        assert!(took < PROMPT, "send took {took:?}");

        let (stopped, took) = bounded(QUICK, || mux.stop(&stub));
        let error = format!("{:#}", stopped.unwrap_err());
        assert!(error.contains("`pairmux kill --all --server`"), "{error}");
        assert!(took < PROMPT, "stop took {took:?}");
        assert_stopped(dir.path());
    }

    /// The bound costs a quick answer nothing: it is read when the client's
    /// output closes, not on a poll.
    #[test]
    fn a_quick_answer_is_read_whole_and_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let stub = {
            #[cfg(windows)]
            {
                let stub = dir.path().join("pairmux.cmd");
                std::fs::write(&stub, "@echo 1.10.0\r\n@echo complaint 1>&2\r\n").unwrap();
                stub
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let stub = dir.path().join("pairmux");
                std::fs::write(&stub, "#!/bin/sh\necho 1.10.0\necho complaint >&2\n").unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
                stub
            }
        };
        let output = run_step(&mut Command::new(&stub), None, Step::Version, &stub).unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "1.10.0");
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "complaint");
        assert_eq!(check(stub).unwrap().version, (1, 10, 0));
    }

    #[test]
    fn a_version_parses_as_semver() {
        assert_eq!(parse_version("1.10.0\n"), Some((1, 10, 0)));
        assert_eq!(parse_version("pairmux 1.10.2"), Some((1, 10, 2)));
        assert_eq!(parse_version("v2.0.0\r\n"), Some((2, 0, 0)));
        // Build metadata changes nothing; a pre-release sorts below its
        // release, so a 1.10.0 release candidate does not pass a 1.10.0
        // floor, and still sorts above every 1.9 release.
        assert_eq!(parse_version("1.10.0+abc"), Some((1, 10, 0)));
        assert!(parse_version("1.10.0-rc.1").unwrap() < MIN_VERSION);
        assert!(parse_version("1.10.0-rc.1").unwrap() > (1, 9, 9));
        assert!(parse_version("1.10.1-rc.1").unwrap() >= MIN_VERSION);
        assert!(parse_version("2.0.0-rc.1").unwrap() > (1, 99, 99));
    }

    /// A hub asks for pairmux on every create; the version is a process
    /// start, so it is asked once per binary - and again when that binary
    /// is replaced, or another one is named.
    #[test]
    fn a_version_check_is_remembered_until_the_binary_changes() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("pairmux");
        std::fs::write(&binary, "1.10.0").unwrap();
        let memory = std::sync::Mutex::new(None);
        let checks = std::cell::Cell::new(0);
        let passes = |binary: PathBuf| {
            checks.set(checks.get() + 1);
            Ok(Found {
                binary,
                version: (1, 10, 0),
            })
        };
        for _ in 0..3 {
            let found = remembered(&memory, binary.clone(), passes).unwrap();
            assert_eq!(found.binary, binary);
        }
        assert_eq!(checks.get(), 1);
        // Upgraded in place: a different file at the same path.
        std::fs::write(&binary, "1.10.1 build").unwrap();
        remembered(&memory, binary.clone(), passes).unwrap();
        remembered(&memory, binary.clone(), passes).unwrap();
        assert_eq!(checks.get(), 2);
        // Another binary named.
        let other = temp.path().join("other-pairmux");
        std::fs::write(&other, "1.10.0").unwrap();
        assert_eq!(
            remembered(&memory, other.clone(), passes).unwrap().binary,
            other
        );
        assert_eq!(checks.get(), 3);
        // A refusal is not remembered, and does not forget the last pass.
        let old = temp.path().join("old-pairmux");
        std::fs::write(&old, "1.9.0").unwrap();
        let refusals = std::cell::Cell::new(0);
        let refuses = |_: PathBuf| -> Result<Found> {
            refusals.set(refusals.get() + 1);
            bail!("too old")
        };
        assert!(remembered(&memory, old.clone(), refuses).is_err());
        assert!(remembered(&memory, old.clone(), refuses).is_err());
        assert_eq!(refusals.get(), 2);
        remembered(&memory, other, passes).unwrap();
        assert_eq!(checks.get(), 3);
        // A binary that cannot be read is never answered from memory.
        let gone = temp.path().join("gone");
        remembered(&memory, gone.clone(), passes).unwrap();
        remembered(&memory, gone, passes).unwrap();
        assert_eq!(checks.get(), 5);
    }

    /// The client checks pairmux before asking the hub for a `--mux`
    /// session; the hub, checking the pairmux it finds, takes the client's
    /// answer for that very file instead of starting `pairmux version` a
    /// second time - and only for that file, unchanged.
    #[test]
    fn a_hub_takes_a_clients_check_of_the_same_unchanged_file() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("pairmux");
        std::fs::write(&binary, "1.10.0").unwrap();
        // The client's check, as `find` remembers it.
        let client = std::sync::Mutex::new(None);
        let passes = |binary: PathBuf| {
            Ok(Found {
                binary,
                version: (1, 10, 2),
            })
        };
        let found = remembered(&client, binary.clone(), passes).unwrap();
        let vouch = vouch_from(&client, &found).expect("the client checked this file");
        // Across the socket and back.
        let vouch: Vouch = serde_json::from_str(&serde_json::to_string(&vouch).unwrap()).unwrap();

        let hub = std::sync::Mutex::new(None);
        let checks = std::cell::Cell::new(0);
        let hub_check = |binary: PathBuf| {
            checks.set(checks.get() + 1);
            Ok(Found {
                binary,
                version: (1, 10, 2),
            })
        };
        let taken = remembered(&hub, binary.clone(), |binary| {
            accept_vouch(Some(&vouch), binary, hub_check)
        })
        .unwrap();
        assert_eq!(checks.get(), 0, "the hub started no `pairmux version`");
        assert_eq!(taken.version, (1, 10, 2));
        // And remembers it for its next creates, with no vouch at all.
        remembered(&hub, binary.clone(), hub_check).unwrap();
        assert_eq!(checks.get(), 0);

        // Another file: the hub checks it itself.
        let other = temp.path().join("other-pairmux");
        std::fs::write(&other, "1.10.0").unwrap();
        accept_vouch(Some(&vouch), other, hub_check).unwrap();
        assert_eq!(checks.get(), 1);
        // The same path, replaced since the client looked: checked again.
        std::fs::write(&binary, "1.10.3 build").unwrap();
        accept_vouch(Some(&vouch), binary.clone(), hub_check).unwrap();
        assert_eq!(checks.get(), 2);
        // No vouch, as from an older client: checked.
        accept_vouch(None, binary, hub_check).unwrap();
        assert_eq!(checks.get(), 3);
        // A binary this process did not check itself is not vouched for.
        let unchecked = Found {
            binary: temp.path().join("elsewhere"),
            version: (1, 10, 2),
        };
        assert!(vouch_from(&client, &unchecked).is_none());
    }

    /// A binary replaced by another of the same size, with the modification
    /// time copied over, is another file: neither the hub's memory nor a
    /// client's vouch for the old one answers for it. A vouch from an older
    /// client names no identity and is not taken at all.
    #[test]
    fn a_replacement_with_the_same_size_and_time_is_checked_again() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("pairmux");
        std::fs::write(&binary, "1.10.0").unwrap();
        let modified = std::fs::metadata(&binary).unwrap().modified().unwrap();
        let checks = std::cell::Cell::new(0);
        let passes = |binary: PathBuf| {
            checks.set(checks.get() + 1);
            Ok(Found {
                binary,
                version: (1, 10, 2),
            })
        };
        let memory = std::sync::Mutex::new(None);
        let found = remembered(&memory, binary.clone(), passes).unwrap();
        let vouch = vouch_from(&memory, &found).unwrap();
        let vouch: Vouch = serde_json::from_str(&serde_json::to_string(&vouch).unwrap()).unwrap();
        assert_eq!(checks.get(), 1);

        // Another file put in its place: same size, same modification time.
        let replacement = temp.path().join("replacement");
        std::fs::write(&replacement, "9.99.9").unwrap();
        let handle = std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap();
        handle.set_modified(modified).unwrap();
        drop(handle);
        std::fs::rename(&replacement, &binary).unwrap();
        let after = std::fs::metadata(&binary).unwrap();
        assert_eq!(
            (after.len(), after.modified().unwrap()),
            (6, modified),
            "the stand-in matches on size and time"
        );

        remembered(&memory, binary.clone(), passes).unwrap();
        assert_eq!(checks.get(), 2, "the hub's memory did not answer for it");
        accept_vouch(Some(&vouch), binary.clone(), passes).unwrap();
        assert_eq!(checks.get(), 3, "the vouch did not answer for it");

        // An older client's vouch: path, size and time only. Even for the
        // file as it is now, it is not taken.
        let current = Stamp::of(&binary).unwrap();
        let since = current
            .modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let older: Vouch = serde_json::from_value(serde_json::json!({
            "binary": binary,
            "len": current.len,
            "modified": [since.as_secs(), since.subsec_nanos()],
            "version": [1, 10, 2],
        }))
        .unwrap();
        accept_vouch(Some(&older), binary.clone(), passes).unwrap();
        assert_eq!(checks.get(), 4, "an older vouch is checked");
        // And this build's vouch carries the identity on the wire.
        let fresh = Vouch::new(&current, (1, 10, 2)).unwrap();
        let wire = serde_json::to_value(&fresh).unwrap();
        assert!(wire.get("identity").is_some(), "{wire}");
        accept_vouch(Some(&fresh), binary, |_| {
            unreachable!("the vouch names this very file")
        })
        .unwrap();
    }

    /// A vouch is held to the floor as a `pairmux version` would be: a
    /// too-old pairmux is refused with the same message either way.
    #[test]
    fn a_vouched_pairmux_too_old_is_refused_the_same_way() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("pairmux");
        std::fs::write(&binary, "1.9.0").unwrap();
        let stamp = Stamp::of(&binary).unwrap();
        let vouch = Vouch::new(&stamp, (1, 9, 0)).unwrap();
        let error = accept_vouch(Some(&vouch), binary.clone(), |_| {
            unreachable!("the vouch names this very file")
        })
        .unwrap_err()
        .to_string();
        let direct = require_floor((1, 9, 0), &binary).unwrap_err().to_string();
        assert_eq!(error, direct);
        assert!(error.contains("needs pairmux 1.10.0 or newer"), "{error}");
    }

    #[test]
    fn looks_back_off_from_quick_to_a_ceiling() {
        let ms = std::time::Duration::from_millis;
        let waits: Vec<_> = (0..8).map(|look| backoff(look, ms(20), ms(320))).collect();
        assert_eq!(
            waits,
            [
                ms(20),
                ms(40),
                ms(80),
                ms(160),
                ms(320),
                ms(320),
                ms(320),
                ms(320)
            ]
        );
        assert_eq!(backoff(u32::MAX, ms(20), ms(320)), ms(320));
    }

    #[test]
    fn a_line_with_no_version_is_refused_rather_than_assumed_new_enough() {
        // Guessing here would trade a clear message at launch for pairmux's
        // own complaint about an option it has never heard of, mid-session.
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("pairmux"), None);
        assert_eq!(parse_version("1.9"), None);
        assert_eq!(parse_version("1.9.0.1"), None);
    }

    #[test]
    fn the_floor_is_the_release_with_everything_alc_requires() {
        assert_eq!(MIN_VERSION, (1, 10, 0));
        // 1.9 has everything but `--hold-output` and `attach --stream`.
        for below in ["1.9.0", "1.9.9", "1.10.0-rc.1", "0.99.99"] {
            let version = parse_version(below).unwrap();
            assert!(
                require_floor(version, Path::new("pairmux")).is_err(),
                "{below}"
            );
        }
        for above in ["1.10.0", "1.10.1", "1.11.0", "2.0.0"] {
            let version = parse_version(above).unwrap();
            assert!(
                require_floor(version, Path::new("pairmux")).is_ok(),
                "{above}"
            );
        }
    }

    /// A machine with pairmux 1.7.0 is told what it has, where, what `--mux`
    /// needs, and the one command that fixes it.
    #[test]
    fn a_pairmux_too_old_is_named_with_where_it_is_and_the_fix() {
        let binary = Path::new("/home/someone/.local/bin/pairmux");
        let text = too_old((1, 7, 0), binary, &Fix::Run("uv tool upgrade pairmux"));
        assert!(text.contains("needs pairmux 1.10.0 or newer"), "{text}");
        assert!(
            text.contains(&format!("is 1.7.0, at {}.", binary.display())),
            "{text}"
        );
        assert!(
            text.contains("Run `uv tool upgrade pairmux`, then retry."),
            "{text}"
        );
        assert!(text.contains("drop the flag"), "{text}");
        let text = too_old((1, 9, 0), binary, &Fix::Override);
        assert!(text.contains("(named by ALC_PAIRMUX)"), "{text}");
        assert!(
            text.contains("Point ALC_PAIRMUX at pairmux 1.10.0 or newer"),
            "{text}"
        );
    }

    /// The fix follows how the pairmux found was installed.
    #[test]
    fn the_fix_follows_how_pairmux_was_installed() {
        let temp = tempfile::tempdir().unwrap();
        let tools = temp.path().join("tools");
        let bin = temp.path().join("bin");
        std::fs::create_dir_all(tools.join("pairmux")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let binary = bin.join("pairmux.exe");
        std::fs::write(&binary, "").unwrap();
        let elsewhere = temp.path().join("elsewhere.exe");
        std::fs::write(&elsewhere, "").unwrap();
        let env = |name: &str| match name {
            "UV_TOOL_DIR" => Some(tools.clone().into_os_string()),
            "UV_TOOL_BIN_DIR" => Some(bin.clone().into_os_string()),
            _ => None,
        };
        // No receipt: not uv's, so the documented install replaces it.
        assert_eq!(
            fix_for(&binary, false, &env),
            Fix::Run("uv tool install --force pairmux")
        );
        std::fs::write(tools.join("pairmux").join("uv-receipt.toml"), "").unwrap();
        assert_eq!(
            fix_for(&binary, false, &env),
            Fix::Run("uv tool upgrade pairmux")
        );
        // uv's install exists, but the pairmux found is not it.
        assert_eq!(
            fix_for(&elsewhere, false, &env),
            Fix::Run("uv tool install --force pairmux")
        );
        assert_eq!(
            fix_for(
                Path::new("/opt/homebrew/Caskroom/pairmux/1.7.0/pairmux"),
                false,
                &env
            ),
            Fix::Run("brew upgrade --cask pairmux")
        );
        // Named by ALC_PAIRMUX: upgrading anything else would change nothing.
        assert_eq!(fix_for(&binary, true, &env), Fix::Override);
    }

    #[test]
    fn generations_get_distinct_sockets_and_legacy_keeps_its_name() {
        let run = Path::new("/r");
        let first = crate::runtime::RuntimeScope::parse("0123456789ab").unwrap();
        let second = crate::runtime::RuntimeScope::parse("fedcba987654").unwrap();
        let one = Mux::for_session_in("claude-ABCDEFGHJK", &first, run).unwrap();
        let two = Mux::for_session_in("claude-ABCDEFGHJK", &second, run).unwrap();
        let old = Mux::for_session_in(
            "claude-ABCDEFGHJK",
            &crate::runtime::RuntimeScope::Legacy,
            run,
        )
        .unwrap();
        assert_eq!(one.socket, "alc-0123456789ab-claude-abcdefghjk");
        assert_ne!(one.socket, two.socket);
        assert_eq!(old.socket, "alc-claude-abcdefghjk");
        assert_eq!(old.terminal, "agent");
    }

    #[test]
    fn a_socket_name_can_never_carry_a_path() {
        let run = Path::new("/r");
        let legacy = &crate::runtime::RuntimeScope::Legacy;
        assert!(Mux::for_session_in("../../escaped", legacy, run).is_err());
        assert!(Mux::for_session_in("a b", legacy, run).is_err());
        assert!(Mux::for_session_in("a.b", legacy, run).is_err());
        assert!(Mux::for_session_in(&"x".repeat(80), legacy, run).is_err());
    }

    #[test]
    fn each_session_has_its_own_state_and_shares_the_runtimes_socket_directory() {
        let run = Path::new("/r");
        let legacy = &crate::runtime::RuntimeScope::Legacy;
        let one = Mux::for_session_in("claude-ABCDEFGHJK", legacy, run).unwrap();
        let two = Mux::for_session_in("codex-0123456789", legacy, run).unwrap();
        assert_eq!(one.runtime_dir, two.runtime_dir);
        assert_ne!(one.state_dir, two.state_dir);
        assert!(Path::new(&one.state_dir).starts_with(run.join("mux-state")));
    }

    #[cfg(unix)]
    #[test]
    fn a_run_directory_too_deep_for_a_socket_falls_back_to_a_short_one() {
        let shallow = Path::new("/home/u/.config/alc/run");
        assert_eq!(runtime_dir(shallow), shallow.join("mux"));
        let deep = PathBuf::from(format!("/home/{}/.config/alc/run", "u".repeat(80)));
        let fallback = runtime_dir(&deep);
        assert!(fallback.starts_with("/tmp"), "{}", fallback.display());
        assert!(fits(&fallback));
    }

    #[test]
    fn every_invocation_runs_in_alcs_own_environment() {
        let mux = Mux::for_session("claude-ABCDEFGHJK", Path::new("/r")).unwrap();
        let env = mux.environment();
        let names: Vec<String> = env
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        for required in [
            "PAIRMUX_BACKEND",
            "PAIRMUX_TMPDIR",
            "PAIRMUX_STATE_DIR",
            "XDG_CONFIG_HOME",
        ] {
            assert!(names.iter().any(|name| name == required), "{names:?}");
        }
        // Nothing that would confine it as if inside a pairmux terminal,
        // point it at another multiplexer, or hand it a credential.
        for name in &names {
            assert!(
                !name.starts_with("PAIRMUX_")
                    || ["PAIRMUX_BACKEND", "PAIRMUX_TMPDIR", "PAIRMUX_STATE_DIR"]
                        .contains(&name.as_str()),
                "{name}"
            );
            assert!(!name.starts_with("TMUX"), "{name}");
            assert!(!name.contains("KEY") && !name.contains("TOKEN"), "{name}");
        }
        let backend = env
            .iter()
            .find(|(name, _)| name == "PAIRMUX_BACKEND")
            .map(|(_, value)| value.clone());
        assert_eq!(backend, Some(OsString::from("builtin")));
    }

    fn strings(argv: Vec<OsString>) -> Vec<String> {
        argv.iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn new_asks_only_a_pairmux_that_knows_agent_hooks_to_add_them() {
        let mux = Mux::for_session("claude-ABCDEFGHJK", Path::new("/r")).unwrap();
        let launch = Launch {
            program: PathBuf::from("/opt/claude"),
            args: vec!["--settings".into(), "my settings.json".into()],
            env: Vec::new(),
        };
        let argv = |version| {
            let found = Found {
                binary: PathBuf::from("/bin/pairmux"),
                version,
            };
            let command = mux.create_command(&found, &launch, Path::new("/work"), 80, 24);
            strings(command.get_args().map(OsString::from).collect())
        };
        let mut expected = vec![
            "--json",
            "--socket",
            "alc-claude-abcdefghjk",
            "new",
            "--name",
            "agent",
            "--cwd",
            "/work",
            "--size",
            "80x24",
            "--no-log",
            "--bare",
            "--env-stdin",
            "--hold-output",
            "--",
            "/opt/claude",
            "--settings",
            "my settings.json",
        ];
        assert_eq!(argv((1, 10, 0)), expected);
        assert_eq!(argv((1, 11, 9)), expected);
        let separator = expected.iter().position(|arg| *arg == "--").unwrap();
        expected.insert(separator, "--agent-hooks");
        assert_eq!(argv((1, 12, 0)), expected);
        assert_eq!(argv((2, 0, 0)), expected);
    }

    #[test]
    fn only_the_local_terminal_stays_out_of_sizing() {
        // The flags the whole feature turns on, asserted through the two
        // role-named constructors, which are the only place the decision is
        // made: the mirror is a stream client - it sizes, so the terminal is
        // the size the page asked for, and it is never sent a rendering of
        // the screen, which matters because the mirror is the stream the
        // secret scrubber reads, and it matches contiguous bytes. The local
        // terminal neither sizes nor streams.
        let mux = Mux::for_session("claude-ABCDEFGHJK", Path::new("/r")).unwrap();
        let mirror = mux.mirror_command(Path::new("/bin/pairmux"));
        assert_eq!(
            strings(mirror.args),
            [
                "--socket",
                "alc-claude-abcdefghjk",
                "attach",
                "--stream",
                "agent"
            ]
        );
        assert!(mirror.clear_env);
        assert_eq!(
            strings(mux.terminal_argv()),
            [
                "--socket",
                "alc-claude-abcdefghjk",
                "attach",
                "--ignore-size",
                "--quiet",
                "agent"
            ]
        );
    }

    #[test]
    fn the_launch_goes_on_stdin_as_records() {
        let launch = Launch {
            program: PathBuf::from("/opt/claude"),
            args: vec![],
            env: vec![
                ("PROVIDER_KEY".to_owned(), "sk = value".to_owned()),
                ("EMPTY".to_owned(), String::new()),
                // Windows' per-drive directory variable travels like any.
                ("=C:".to_owned(), "C:\\work".to_owned()),
                // What pairmux would refuse does not.
                (String::new(), "x".to_owned()),
                ("=".to_owned(), "x".to_owned()),
                ("A=B".to_owned(), "x".to_owned()),
            ],
        };
        assert_eq!(
            launch.records(),
            b"PROVIDER_KEY=sk = value\0EMPTY=\0=C:=C:\\work\0"
        );
    }

    /// pairmux's rule for a record name, from its side: `=C:` is accepted;
    /// `=`, `=v=`-style and empty names are not, nor is a record with no
    /// `=` at all - which a name alc writes can never produce.
    #[test]
    fn a_record_name_follows_pairmuxs_rule() {
        for valid in ["PATH", "=C:", "=ExitCode", "a b", "x_1"] {
            assert!(record_name(valid), "{valid}");
        }
        // As records these would be `=`, `==v`, `=v=` read back wrong, or
        // an empty name.
        for invalid in ["", "=", "==", "=v=", "A=B", "a\0b"] {
            assert!(!record_name(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn a_stop_is_done_when_the_server_is_gone_or_was_never_there() {
        assert!(Snapshot::stopped(
            br#"{"ok":true,"status":"killed","server":"stopped"}"#
        ));
        assert!(Snapshot::stopped(
            br#"{"ok":true,"status":"killed","server":"not_running"}"#
        ));
        assert!(!Snapshot::stopped(br#"{"ok":true,"status":"killed"}"#));
        assert!(!Snapshot::stopped(
            br#"{"ok":false,"error":{"message":"x"}}"#
        ));
        assert!(!Snapshot::stopped(b""));
    }

    #[test]
    fn a_running_terminal_reports_its_size_and_pid_and_no_exit() {
        let snapshot = Snapshot::parse(
            r#"{"schema":"pairmux.v1","ok":true,"status":"running","terminal":"agent","pid":4242,"cols":80,"rows":24}"#,
        )
        .unwrap();
        assert!(!snapshot.dead);
        assert!(snapshot.exit.is_none());
        assert_eq!(snapshot.window, Some((80, 24)));
        assert_eq!(snapshot.pid, Some(4242));
        assert!(!snapshot.hooks_active);
        assert_eq!(snapshot.activity, None);
        assert!(!snapshot.held, "an absent field means not held");
    }

    #[test]
    fn only_a_known_state_reported_by_a_live_agent_is_activity() {
        for (state, expected) in [
            ("working", Some(AgentActivity::Working)),
            ("idle", Some(AgentActivity::Idle)),
            ("blocked", Some(AgentActivity::Blocked)),
            ("something-new", None),
        ] {
            let reply = serde_json::json!({
                "ok": true, "status": "running",
                "agent": {"tool": "claude", "hooks": "active", "state": state}
            });
            let snapshot = Snapshot::parse(&reply.to_string()).unwrap();
            assert!(snapshot.hooks_active);
            assert_eq!(snapshot.activity, expected, "{state}");
        }
        let dead = Snapshot::parse(
            r#"{"ok":true,"status":"dead","agent":{"hooks":"active","state":"working"}}"#,
        )
        .unwrap();
        assert_eq!(dead.activity, None);
    }

    #[test]
    fn active_hooks_are_known_even_before_the_first_turn() {
        for (agent, active) in [
            (serde_json::json!({"tool":"agy","hooks":"active"}), true),
            (serde_json::json!({"tool":"codex","hooks":"none"}), false),
            (serde_json::json!({"tool":"claude"}), false),
        ] {
            let reply = serde_json::json!({"ok":true, "status":"running", "agent":agent});
            let snapshot = Snapshot::parse(&reply.to_string()).unwrap();
            assert_eq!(snapshot.hooks_active, active, "{reply}");
            assert_eq!(snapshot.activity, None, "{reply}");
        }
    }

    fn reading(dead: bool, held: bool) -> Snapshot {
        Snapshot {
            dead,
            hooks_active: false,
            activity: None,
            exit: None,
            window: None,
            pid: Some(1),
            held,
        }
    }

    /// The decision `create` makes on `new`'s reply, fed what pairmux could
    /// answer rather than raced for: a held or dead reply needs no second
    /// look (and takes none); alive-and-not-held is an exiting agent if a
    /// later look finds it dead - after unanswered looks, too - and a
    /// pairmux that did not hold if every look still finds it alive.
    #[test]
    fn an_unheld_reply_is_a_missing_hold_only_if_the_terminal_stays_alive() {
        let untouched = || -> std::iter::Empty<Option<Snapshot>> { std::iter::empty() };
        assert!(hold_was_kept(&reading(false, true), untouched()));
        assert!(hold_was_kept(&reading(true, false), untouched()));
        let mut looked = false;
        assert!(hold_was_kept(
            &reading(false, true),
            std::iter::from_fn(|| {
                looked = true;
                None
            })
        ));
        assert!(!looked, "a held reply was asked again");

        // The race: released by the exit, recorded a moment later.
        assert!(hold_was_kept(
            &reading(false, false),
            [
                Some(reading(false, false)),
                None,
                Some(reading(false, false)),
                Some(reading(true, false)),
            ]
        ));
        // Never held: alive and unheld for every look, or no answer at all.
        assert!(!hold_was_kept(
            &reading(false, false),
            vec![Some(reading(false, false)); 5]
        ));
        assert!(!hold_was_kept(&reading(false, false), [None, None]));
        assert!(!hold_was_kept(&reading(false, false), untouched()));
    }

    #[test]
    fn a_held_terminal_says_so_until_a_sizing_client_attaches() {
        let held = Snapshot::parse(
            r#"{"ok":true,"status":"running","terminal":"agent","pid":1,"cols":80,"rows":24,"held":true}"#,
        )
        .unwrap();
        assert!(held.held && !held.dead);
        let released =
            Snapshot::parse(r#"{"ok":true,"status":"running","terminal":"agent","held":false}"#)
                .unwrap();
        assert!(!released.held);
    }

    #[test]
    fn a_failing_agent_keeps_its_own_exit_code() {
        // The attach clients exit 0 whatever the agent did, so without this
        // the card would call a failed launch a clean finish.
        let snapshot = Snapshot::parse(
            r#"{"schema":"pairmux.v1","ok":true,"status":"dead","terminal":"agent","exit":{"code":42}}"#,
        )
        .unwrap();
        assert!(snapshot.dead);
        assert_eq!(snapshot.exit.unwrap().code, Some(42));
    }

    #[test]
    fn a_signalled_agent_is_reported_as_signalled_not_as_a_status() {
        let snapshot =
            Snapshot::parse(r#"{"ok":true,"status":"dead","exit":{"signal":"HUP"}}"#).unwrap();
        let exit = snapshot.exit.unwrap();
        assert_eq!(exit.code, None);
        assert_eq!(exit.signal.as_deref(), Some("hup"));
    }

    #[test]
    fn a_killed_terminal_is_dead_without_an_exit() {
        let snapshot =
            Snapshot::parse(r#"{"ok":true,"status":"dead","notes":["killed"]}"#).unwrap();
        assert!(snapshot.dead);
        assert!(snapshot.exit.is_none());
    }

    #[test]
    fn a_numbered_signal_reads_the_same_as_a_named_one() {
        assert_eq!(signal_name("1"), "hup");
        assert_eq!(signal_name("HUP"), "hup");
        assert_eq!(signal_name("SIGTERM"), "term");
        assert_eq!(signal_name("15"), "term");
        assert_eq!(signal_name("31"), "31");
    }

    #[test]
    fn a_reply_that_is_not_an_answer_is_refused() {
        // A missing terminal, a server that refused, or nothing at all: none
        // of them may read as "alive", which would keep the watcher polling
        // something that has gone.
        assert!(Snapshot::parse("").is_none());
        assert!(Snapshot::parse(
            r#"{"ok":false,"status":"error","error":{"code":"E_NO_TERMINAL","message":"no terminal"}}"#
        )
        .is_none());
        assert!(Snapshot::parse(r#"{"ok":true}"#).is_none());
    }

    #[test]
    fn a_failure_is_explained_in_pairmuxs_own_words() {
        assert_eq!(
            failure(
                r#"{"ok":false,"error":{"code":"E_BAD_ARGS","message":"program \"x\" not found"}}"#,
                b""
            ),
            "program \"x\" not found"
        );
        assert_eq!(failure("", b"boom\n"), "boom");
    }
}

/// The pairmux the live tests run against, or `None` when they should skip.
///
/// Skipping is for contributors without pairmux. CI sets
/// `ALC_REQUIRE_PAIRMUX`, and there a missing or too-old pairmux fails the
/// test with the reason instead: a skip prints only to captured output, so
/// a green run could not otherwise say whether these tests ran at all.
#[cfg(test)]
fn live_pairmux() -> Option<Found> {
    match find() {
        Ok(found) => Some(found),
        Err(error)
            if std::env::var_os("ALC_REQUIRE_PAIRMUX").is_some_and(|value| !value.is_empty()) =>
        {
            panic!("ALC_REQUIRE_PAIRMUX is set, so this live test may not skip: {error:#}")
        }
        Err(error) => {
            eprintln!("skipped: {error:#}");
            None
        }
    }
}

/// Against a real pairmux, when there is one.
///
/// Skipped rather than failed where pairmux is missing or older than the
/// floor: a suite that goes red on a machine without an optional dependency
/// teaches people to ignore it. CI installs it. Each test is a claim about
/// pairmux's behaviour that alc depends on and that the parsing tests above
/// assume. Every one runs against a private server under a temporary
/// directory - never the user's own.
#[cfg(all(test, unix))]
pub(crate) mod live {
    use super::*;
    use crate::launch::LaunchSpec;
    use crate::remote::pty::PtyHost;
    use std::io::Read;
    use std::thread::{self, sleep};
    use std::time::{Duration, Instant};

    /// A pairmux new enough for what alc asks of it, or `None`.
    /// A pairmux new enough for what alc asks of it, or `None` to skip.
    pub(crate) fn pairmux() -> Option<Found> {
        super::live_pairmux()
    }

    /// A run directory short enough for a socket path, under `/tmp` rather
    /// than the platform's deeper temporary directory.
    pub(crate) fn run_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("alc-mux-")
            .tempdir_in("/tmp")
            .unwrap()
    }

    /// A `Mux` whose server is running, plus a guard that stops it.
    pub(crate) struct Live {
        pub mux: Mux,
        pub binary: PathBuf,
        pub pid: Option<u32>,
        _run: tempfile::TempDir,
    }

    impl Drop for Live {
        fn drop(&mut self) {
            let _ = self.mux.stop(&self.binary);
        }
    }

    pub(crate) fn launch_shell(script: &str, extra: &[&str]) -> Launch {
        let mut spec = LaunchSpec::for_test();
        spec.args = ["-c", script]
            .iter()
            .chain(extra)
            .map(OsString::from)
            .collect();
        Launch::agent(Path::new("/bin/sh"), &spec).unwrap()
    }

    pub(crate) fn start_launch(
        found: &Found,
        id: &str,
        launch: &Launch,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Live {
        let run = run_dir();
        let mux = Mux::for_session(id, run.path()).unwrap();
        let snapshot = mux.create(found, launch, cwd, cols, rows).unwrap();
        Live {
            mux,
            binary: found.binary.clone(),
            pid: snapshot.pid,
            _run: run,
        }
    }

    pub(crate) fn start(found: &Found, id: &str, script: &str, cols: u16, rows: u16) -> Live {
        start_launch(
            found,
            id,
            &launch_shell(script, &[]),
            Path::new("/"),
            cols,
            rows,
        )
    }

    /// Polls until the agent is reported dead, or gives up.
    fn wait_for_end(live: &Live) -> Option<Snapshot> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(snapshot) = live.mux.probe(&live.binary).filter(|snap| snap.dead) {
                return Some(snapshot);
            }
            sleep(Duration::from_millis(50));
        }
        None
    }

    fn wait_for_exit(live: &Live) -> Option<ExitInfo> {
        wait_for_end(live).and_then(|snapshot| snapshot.exit)
    }

    /// Waits for a file the agent writes, and returns its contents.
    fn wait_for_file(path: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(path)
                && !text.is_empty()
            {
                sleep(Duration::from_millis(50));
                return std::fs::read_to_string(path).unwrap();
            }
            sleep(Duration::from_millis(50));
        }
        panic!("{} never appeared", path.display());
    }

    /// The terminal's size, once pairmux has had a chance to settle on
    /// `expected`; whatever it last saw otherwise, so a wrong answer is
    /// asserted against rather than timing out.
    pub(crate) fn window(live: &Live, expected: (u16, u16)) -> Option<(u16, u16)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        while Instant::now() < deadline {
            last = live.mux.probe(&live.binary).and_then(|snap| snap.window);
            if last == Some(expected) {
                return last;
            }
            sleep(Duration::from_millis(50));
        }
        last
    }

    /// The mirror, as the hub holds it: a sizing attach client under a pty,
    /// read continuously, with what it draws kept in an emulator.
    fn mirror(live: &Live, cols: u16, rows: u16) -> (PtyHost, Screen) {
        spawn(live.mux.mirror_command(&live.binary), cols, rows)
    }

    /// The user's terminal: an `--ignore-size` attach client under a pty.
    pub(crate) fn terminal(live: &Live, cols: u16, rows: u16) -> (PtyHost, Screen) {
        let mut command = live.mux.mirror_command(&live.binary);
        command.args = live.mux.terminal_argv();
        spawn(command, cols, rows)
    }

    pub(crate) type Screen = std::sync::Arc<std::sync::Mutex<avt::Vt>>;

    fn spawn(command: PtyCommand, cols: u16, rows: u16) -> (PtyHost, Screen) {
        let (pty, reader) = PtyHost::spawn(&command, Path::new("/"), cols, rows).unwrap();
        let vt = std::sync::Arc::new(std::sync::Mutex::new(
            avt::Vt::builder()
                .size(usize::from(cols), usize::from(rows))
                .build(),
        ));
        let fed = std::sync::Arc::clone(&vt);
        // A client that is never read fills its pty buffer and stops
        // drawing.
        thread::spawn(move || {
            let mut reader = reader;
            let mut chunk = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                if let Ok(mut vt) = fed.lock() {
                    vt.feed_str(&String::from_utf8_lossy(&chunk[..read]));
                }
            }
        });
        (pty, vt)
    }

    /// Whether `screen`'s visible rows come to satisfy `test` within a few
    /// seconds.
    fn settled(screen: &Screen, test: impl Fn(&[String]) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let rows: Vec<String> = screen
                .lock()
                .map(|vt| {
                    vt.view()
                        .map(|line| line.text().trim_end().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            if test(&rows) {
                return true;
            }
            sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn a_session_starts_at_the_size_it_was_asked_for() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVESIZE01", "sleep 30", 96, 28);
        let snapshot = live.mux.probe(&found.binary).unwrap();
        assert_eq!(snapshot.window, Some((96, 28)));
        assert!(!snapshot.dead);
        assert!(snapshot.exit.is_none());
        assert!(snapshot.pid.is_some());
        assert_eq!(snapshot.pid, live.pid);
    }

    /// The claim `--mux` rests on, and the only place it can be asserted:
    /// the mirror's size is the terminal's, and the local terminal's is not,
    /// in either direction.
    #[test]
    fn the_mirror_sizes_the_terminal_and_the_local_terminal_does_not() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVEVOTE01", "sleep 30", 96, 28);

        let (mirror, _) = mirror(&live, 100, 30);
        assert_eq!(
            window(&live, (100, 30)),
            Some((100, 30)),
            "the mirror sizes the terminal"
        );
        let (terminal, _) = terminal(&live, 70, 20);
        assert_eq!(
            window(&live, (100, 30)),
            Some((100, 30)),
            "attaching the local terminal does not resize it"
        );
        terminal.resize(60, 16).unwrap();
        assert_eq!(
            window(&live, (100, 30)),
            Some((100, 30)),
            "a smaller local terminal cannot shrink it"
        );
        terminal.resize(200, 60).unwrap();
        assert_eq!(
            window(&live, (100, 30)),
            Some((100, 30)),
            "a larger local terminal cannot grow it either"
        );
        // What a browser resize does: `Session::resize_from_viewer` resizes
        // this pty, and the terminal follows.
        mirror.resize(88, 24).unwrap();
        assert_eq!(
            window(&live, (88, 24)),
            Some((88, 24)),
            "the page's size reaches pairmux through the mirror's pty"
        );
        drop(terminal);
        assert_eq!(window(&live, (88, 24)), Some((88, 24)));
    }

    /// What the local terminal taking the size back rests on: once the
    /// mirror is resized to the terminal's size, the terminal - still not
    /// sizing - shows every row of the agent's screen, and until then it
    /// shows the top-left corner.
    #[test]
    fn a_terminal_the_mirror_is_sized_to_shows_the_whole_screen() {
        let Some(found) = pairmux() else { return };
        // Numbered lines, more than any size below holds, then a marker on
        // the last row, so the bottom of the screen can be told apart.
        let live = start(
            &found,
            "claude-LIVEFITS01",
            "i=1; while [ $i -le 60 ]; do echo line$i; i=$((i+1)); done; printf BOTTOM; sleep 30",
            100,
            30,
        );
        let (mirror, mirror_screen) = mirror(&live, 100, 30);
        let (terminal, screen) = terminal(&live, 70, 20);
        assert_eq!(window(&live, (100, 30)), Some((100, 30)));
        assert!(settled(&mirror_screen, |rows| rows
            .last()
            .is_some_and(|row| row.contains("BOTTOM"))));

        // The page holds the size, so the smaller terminal shows the top of
        // the screen and not its bottom row.
        assert!(settled(&screen, |rows| rows
            .first()
            .is_some_and(|row| row.contains("line32"))));
        assert!(
            !settled(&screen, |rows| rows
                .iter()
                .any(|row| row.contains("BOTTOM"))),
            "a 20-row terminal cannot show a 30-row screen's last row"
        );

        // The terminal takes the size: the hub resizes the mirror to it.
        mirror.resize(70, 20).unwrap();
        assert_eq!(window(&live, (70, 20)), Some((70, 20)));
        terminal.resize(70, 20).unwrap();
        assert!(
            settled(&screen, |rows| rows
                .last()
                .is_some_and(|row| row.contains("BOTTOM"))),
            "the terminal shows the whole screen once it is the terminal's size"
        );
    }

    /// Everything a client under a pty is sent, byte for byte.
    type Bytes = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;

    fn record(command: PtyCommand, cols: u16, rows: u16) -> (PtyHost, Bytes) {
        let (pty, reader) = PtyHost::spawn(&command, Path::new("/"), cols, rows).unwrap();
        let bytes: Bytes = Default::default();
        let fed = std::sync::Arc::clone(&bytes);
        thread::spawn(move || {
            let mut reader = reader;
            let mut chunk = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                fed.lock().unwrap().extend_from_slice(&chunk[..read]);
            }
        });
        (pty, bytes)
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// Whether `bytes` comes to satisfy `test` within a few seconds.
    fn received(bytes: &Bytes, test: impl Fn(&[u8]) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if test(&bytes.lock().unwrap()) {
                return true;
            }
            sleep(Duration::from_millis(50));
        }
        false
    }

    /// What `--hold-output` and `--stream` buy together: the agent's first
    /// bytes wait for the mirror, the mirror's stream starts with them, and
    /// the user's terminal attaching first - as `alc attach` racing a
    /// create could - does not release them early.
    #[test]
    fn the_agents_output_waits_for_the_mirror_and_starts_its_stream() {
        let Some(found) = pairmux() else { return };
        let live = start(
            &found,
            "claude-LIVEHOLD01",
            "printf 'FIRST-BYTES\\n'; sleep 30",
            80,
            24,
        );
        let held = || live.mux.probe(&live.binary).unwrap().held;
        assert!(held(), "a new terminal is held");
        let (_terminal, screen) = terminal(&live, 80, 24);
        assert!(
            !settled(&screen, |rows| rows
                .iter()
                .any(|row| row.contains("FIRST-BYTES"))),
            "an --ignore-size client released the hold"
        );
        assert!(held(), "still held with only the local terminal attached");
        let (_mirror, stream) = record(live.mux.mirror_command(&live.binary), 80, 24);
        assert!(received(&stream, |bytes| contains(bytes, b"FIRST-BYTES")));
        assert!(
            stream.lock().unwrap().starts_with(b"FIRST-BYTES\r\n"),
            "the mirror was sent something ahead of the agent's first byte: {:?}",
            String::from_utf8_lossy(&stream.lock().unwrap())
        );
        // Released, for every client, and pairmux says so.
        assert!(!held());
        assert!(settled(&screen, |rows| rows
            .iter()
            .any(|row| row.contains("FIRST-BYTES"))));
    }

    /// The mirror's stream is the agent's bytes and nothing else, whatever
    /// happens to the size: a resize through the mirror, the user's terminal
    /// being resized, and a third sizing client attached by hand taking the
    /// size and being resized. An ordinary attach is sent a rendering of the
    /// screen on every one of those; the agent here prints once and never
    /// repaints, so anything more on the stream would be pairmux's.
    #[test]
    fn the_mirror_is_never_sent_a_rendering_of_the_screen() {
        let Some(found) = pairmux() else { return };
        let live = start(
            &found,
            "claude-LIVESTRM01",
            "printf 'ONLY-THIS\\n'; sleep 30",
            80,
            24,
        );
        let (mirror, stream) = record(live.mux.mirror_command(&live.binary), 80, 24);
        assert!(received(&stream, |bytes| contains(bytes, b"ONLY-THIS")));

        mirror.resize(100, 30).unwrap();
        assert_eq!(window(&live, (100, 30)), Some((100, 30)));
        let (terminal, _) = terminal(&live, 70, 20);
        terminal.resize(60, 18).unwrap();
        let mut by_hand = live.mux.mirror_command(&live.binary);
        by_hand.args = ["--socket", &live.mux.socket, "attach", "--quiet", "agent"]
            .iter()
            .map(OsString::from)
            .collect();
        let (third, _) = spawn(by_hand, 90, 26);
        assert_eq!(window(&live, (90, 26)), Some((90, 26)), "it takes the size");
        third.resize(110, 32).unwrap();
        assert_eq!(window(&live, (110, 32)), Some((110, 32)));
        // The latest sizing client to resize wins, so the mirror takes it
        // back. (`third` stays attached to the end: dropping a pty writes an
        // end-of-file to it, which that client would type into the agent,
        // and the agent's echo of it would be output of its own.)
        mirror.resize(80, 24).unwrap();
        assert_eq!(window(&live, (80, 24)), Some((80, 24)));
        sleep(Duration::from_millis(500));
        let seen = String::from_utf8_lossy(&stream.lock().unwrap()).into_owned();
        assert_eq!(seen, "ONLY-THIS\r\n");
        drop(third);
    }

    /// The reason the exit comes from pairmux: both attach clients exit 0
    /// whatever the agent did, so without this a failing launch would be
    /// reported on the session card as a clean finish.
    #[test]
    fn a_failing_agent_is_reported_with_its_own_status() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVEEXIT01", "sleep 0.3; exit 42", 80, 24);
        assert_eq!(wait_for_exit(&live).and_then(|exit| exit.code), Some(42));
    }

    /// An agent that fails the moment it starts - the shape of a bad flag or
    /// a missing login. Its exit releases the hold, and `new` can answer in
    /// the moment between that and the exit being recorded, when the
    /// terminal reads alive and not held; that must not be mistaken for a
    /// pairmux that ignored `--hold-output`.
    #[test]
    fn an_agent_that_exits_at_once_is_created_and_reported() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVEQUICK1", "exit 42", 80, 24);
        assert_eq!(wait_for_exit(&live).and_then(|exit| exit.code), Some(42));
    }

    #[test]
    fn a_signalled_agent_is_not_reported_as_a_failing_one() {
        let Some(found) = pairmux() else { return };
        let live = start(
            &found,
            "claude-LIVESIGNAL",
            "sleep 0.3; kill -TERM $$",
            80,
            24,
        );
        let exit = wait_for_exit(&live).unwrap();
        assert_eq!(exit.code, None);
        assert_eq!(exit.signal.as_deref(), Some("term"), "{exit:?}");
    }

    /// `alc kill` has to leave an answer behind, which `pairmux kill` would
    /// not - so it signals the agent first.
    #[test]
    fn asking_the_agent_to_stop_leaves_the_reason_it_stopped() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVEHANGUP", "sleep 60", 80, 24);
        live.mux.hangup(live.pid.unwrap()).unwrap();
        let exit = wait_for_exit(&live).expect("the agent never stopped");
        assert_eq!(exit.code, None);
        assert_eq!(exit.signal.as_deref(), Some("hup"), "{exit:?}");
    }

    /// Signalling the pty's child only ends the mirror, so `alc kill`, `alc
    /// hub stop --drain` and the page's stop button all have to reach the
    /// agent through pairmux instead. This is that path, and it leaves no
    /// state behind.
    #[test]
    fn stopping_the_session_stops_the_agent_rather_than_a_client() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVEKILL01", "trap '' HUP; sleep 60", 80, 24);
        let pid = live.pid.unwrap();
        // SAFETY: signal 0 tests for the process's existence and delivers
        // nothing. The pid is one pairmux just reported for the program.
        let alive = || unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        assert!(alive(), "the agent never started");

        live.mux.stop(&found.binary).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while alive() && Instant::now() < deadline {
            sleep(Duration::from_millis(50));
        }
        assert!(!alive(), "the agent outlived the session that hosted it");
        assert!(!Path::new(&live.mux.state_dir).exists());
    }

    /// The agent's launch reaches it intact: the exact argv with no shell in
    /// between, the working directory, and exactly the environment a plain
    /// shared session would give it - credentials included, nothing of
    /// pairmux's or tmux's added.
    #[test]
    fn the_launch_reaches_the_agent_intact() {
        let Some(found) = pairmux() else { return };
        let temp = run_dir();
        let cwd = temp.path().join("dir \u{e9}\u{4e2d}");
        std::fs::create_dir(&cwd).unwrap();
        let out = temp.path().join("seen");
        let secret = "sk-test-only-Xq7Lm2Rt9Bv4Nz1Cw8Ky5Hf3Jd6Ps0Ga";

        let mut spec = LaunchSpec::for_test();
        spec.args = [
            "-c",
            &format!(
                "{{ pwd; printf '<%s>\\n' \"$@\"; env; }} > '{}.tmp'; mv '{0}.tmp' '{0}'",
                out.display()
            ),
            "sh",
            "arg with space",
            "",
            "uni\u{e9}\u{4e2d}",
            ";",
            "in\"side",
            "$HOME",
            "--json",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        spec.set_secret_env("ALC_TEST_KEY", secret);
        spec.env
            .insert(OsString::from("TMUX"), OsString::from("/tmp/elsewhere,1,0"));
        let launch = Launch::agent(Path::new("/bin/sh"), &spec).unwrap();
        let expected = launch.env.clone();
        let live = start_launch(&found, "claude-LIVELAUNCH", &launch, &cwd, 80, 24);
        let seen = wait_for_file(&out);
        wait_for_end(&live);

        let mut lines = seen.lines();
        assert_eq!(
            Path::new(lines.next().unwrap()).canonicalize().unwrap(),
            cwd.canonicalize().unwrap()
        );
        let args: Vec<&str> = lines.by_ref().take(7).collect();
        assert_eq!(
            args,
            [
                "<arg with space>",
                "<>",
                "<uni\u{e9}\u{4e2d}>",
                "<;>",
                "<in\"side>",
                "<$HOME>",
                "<--json>"
            ]
        );
        let env: Vec<&str> = lines.collect();
        assert!(env.contains(&format!("ALC_TEST_KEY={secret}").as_str()));
        assert!(env.contains(&"TERM=xterm-256color"), "{env:?}");
        assert!(
            !env.iter()
                .any(|line| line.starts_with("PAIRMUX") || line.starts_with("TMUX")),
            "{env:?}"
        );
        // Everything alc composed arrived; the shell adds only its own.
        for (name, value) in &expected {
            // The dynamic loader drops its own variables for a protected
            // binary like /bin/sh on macOS, under any parent, and a shell
            // keeps its own `PWD`, `OLDPWD`, `SHLVL` and `_`.
            if value.contains('\n')
                || name.starts_with("DYLD_")
                || ["PWD", "OLDPWD", "SHLVL", "_"].contains(&name.as_str())
            {
                continue;
            }
            assert!(
                env.contains(&format!("{name}={value}").as_str()),
                "{name} did not arrive"
            );
        }
    }

    /// A viewer's bytes reach the agent exactly - the attach prefix among
    /// them, which the user's own terminal would act on - by `send`, which
    /// passes them through no client's pty at all.
    #[test]
    fn a_viewers_bytes_reach_the_agent_exactly() {
        let Some(found) = pairmux() else { return };
        let temp = run_dir();
        let out = temp.path().join("bytes");
        let live = start(
            &found,
            "claude-LIVEBYTES1",
            &format!(
                "stty raw -echo; head -c 6 > '{}.tmp'; mv '{0}.tmp' '{0}'; sleep 30",
                out.display()
            ),
            80,
            24,
        );
        let (_mirror, _) = mirror(&live, 80, 24);
        sleep(Duration::from_millis(300));
        // Ctrl-b d would detach a client that read it as keys; Ctrl-b Ctrl-b
        // would come out as one byte.
        live.mux
            .send(&live.binary, &[0x02, b'd', 0x02, 0x02, 0xff, b'\r'])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !out.exists() && Instant::now() < deadline {
            sleep(Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read(&out).unwrap(),
            [0x02, b'd', 0x02, 0x02, 0xff, b'\r']
        );
        assert!(!live.mux.probe(&live.binary).unwrap().dead);
    }

    /// pairmux reads its configuration (an approval policy, above all,
    /// which is matched against a program terminal's argv and can refuse it)
    /// from where alc points it, which is the session's own state
    /// directory and empty, and so never from the user's home. Shown the
    /// other way round: a policy put exactly there is read, and a malformed
    /// one refuses the launch.
    #[test]
    fn pairmux_reads_configuration_only_from_where_alc_points_it() {
        let Some(found) = pairmux() else { return };
        let run = run_dir();
        let mux = Mux::for_session("claude-LIVECONFIG", run.path()).unwrap();
        let config = Path::new(&mux.state_dir).join("config/pairmux");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("policy"), "this is not a policy\n").unwrap();
        let created = mux.create(
            &found,
            &launch_shell("sleep 5", &[]),
            Path::new("/"),
            80,
            24,
        );
        let _ = mux.stop(&found.binary);
        let error = created.expect_err("the planted policy was not read");
        assert!(format!("{error:#}").contains("policy"), "{error:#}");
    }

    /// What a starting hub does with a dead hub's `--mux` leftovers: an
    /// ended agent's server and state go, a running agent is left as it
    /// is, and state pairmux knows nothing about is removed.
    #[test]
    fn orphans_are_reaped_only_where_the_agent_has_ended() {
        let Some(found) = pairmux() else { return };
        let run = run_dir();
        let shell = launch_shell("sleep 0.2; exit 3", &[]);
        let ended = Mux::for_session("claude-ORPHANEND1", run.path()).unwrap();
        ended
            .create(&found, &shell, Path::new("/"), 80, 24)
            .unwrap();
        let running = Mux::for_session("claude-ORPHANRUN1", run.path()).unwrap();
        let alive = running
            .create(
                &found,
                &launch_shell("sleep 60", &[]),
                Path::new("/"),
                80,
                24,
            )
            .unwrap();
        let stray = Mux::for_session("claude-ORPHANNONE", run.path()).unwrap();
        std::fs::create_dir_all(&stray.state_dir).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ended.probe(&found.binary).is_some_and(|snap| snap.dead) && Instant::now() < deadline
        {
            sleep(Duration::from_millis(50));
        }

        let mut reaped = reap_orphans(run.path());
        reaped.sort();
        assert_eq!(
            reaped,
            [
                ("claude-orphanend1".to_owned(), Reaped::Ended),
                ("claude-orphannone".to_owned(), Reaped::StateOnly),
                ("claude-orphanrun1".to_owned(), Reaped::LeftRunning),
            ]
        );
        assert!(!Path::new(&ended.state_dir).exists());
        assert!(!Path::new(&stray.state_dir).exists());
        assert!(
            !socket_files(&ended)
                .iter()
                .any(|name| name.contains("orphanend1"))
        );
        let still = running.probe(&found.binary).unwrap();
        assert!(!still.dead);
        assert_eq!(still.pid, alive.pid);
        running.stop(&found.binary).unwrap();
    }

    /// The files in a runtime directory's socket directory.
    fn socket_files(mux: &Mux) -> Vec<String> {
        std::fs::read_dir(Path::new(&mux.runtime_dir))
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|dir| {
                std::fs::read_dir(dir.path())
                    .into_iter()
                    .flatten()
                    .flatten()
            })
            .map(|file| file.file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// `stop` leaves nothing of the server behind, at once, and can be
    /// called again on what is left.
    #[test]
    fn stopping_leaves_no_server_and_can_be_repeated() {
        let Some(found) = pairmux() else { return };
        let live = start(&found, "claude-LIVESTOP01", "sleep 60", 80, 24);
        assert!(!socket_files(&live.mux).is_empty());
        live.mux.stop(&found.binary).unwrap();
        assert_eq!(socket_files(&live.mux), Vec::<String>::new());
        live.mux.stop(&found.binary).unwrap();
    }

    #[test]
    fn a_program_that_cannot_start_fails_the_create_and_leaves_nothing() {
        let Some(found) = pairmux() else { return };
        let run = run_dir();
        let mux = Mux::for_session("claude-LIVEMISSNG", run.path()).unwrap();
        let launch = Launch {
            program: run.path().join("no-such-agent"),
            args: vec![],
            env: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
        };
        let error = mux
            .create(&found, &launch, Path::new("/"), 80, 24)
            .unwrap_err();
        assert!(format!("{error:#}").contains("no-such-agent"), "{error:#}");
        assert!(mux.probe(&found.binary).is_none());
        mux.stop(&found.binary).unwrap();
    }
}

/// Against a real pairmux on Windows, when there is one.
///
/// The same claims as `live`, for the platform the old tmux path needed a
/// launcher of its own on: pairmux carries argv, environment and working
/// directory to a ConPTY program intact, and the rest follows.
#[cfg(all(test, windows))]
mod live_windows {
    use super::*;
    use crate::launch::LaunchSpec;
    use crate::remote::pty::PtyHost;
    use std::io::Read;
    use std::thread::{self, sleep};
    use std::time::{Duration, Instant};

    fn pairmux() -> Option<Found> {
        super::live_pairmux()
    }

    struct Live {
        mux: Mux,
        binary: PathBuf,
        pid: Option<u32>,
        _run: tempfile::TempDir,
    }

    impl Drop for Live {
        fn drop(&mut self) {
            let _ = self.mux.stop(&self.binary);
        }
    }

    fn system32(program: &str) -> PathBuf {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
        PathBuf::from(format!("{root}\\System32\\{program}"))
    }

    fn launch(program: PathBuf, args: &[&str], env: &[(&str, &str)]) -> Launch {
        let mut spec = LaunchSpec::for_test();
        spec.args = args.iter().map(OsString::from).collect();
        for (name, value) in env {
            spec.env.insert(OsString::from(name), OsString::from(value));
        }
        Launch::agent(&program, &spec).unwrap()
    }

    /// A program that stays up for `seconds` without needing a console.
    fn sleeper(seconds: u32) -> Launch {
        launch(
            system32("PING.EXE"),
            &["-n", &seconds.to_string(), "127.0.0.1"],
            &[],
        )
    }

    fn start(found: &Found, id: &str, launch: &Launch, cwd: &Path) -> Live {
        let run = tempfile::tempdir().unwrap();
        let mux = Mux::for_session(id, run.path()).unwrap();
        let snapshot = mux.create(found, launch, cwd, 96, 28).unwrap();
        Live {
            mux,
            binary: found.binary.clone(),
            pid: snapshot.pid,
            _run: run,
        }
    }

    /// The limit is for a slow runner, not for the agent: a Windows runner
    /// that took three times as long over the whole suite once needed more
    /// than 20 s to start this test binary in a pane and see it exit.
    fn wait_for_end(live: &Live) -> Option<Snapshot> {
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            if let Some(snapshot) = live.mux.probe(&live.binary).filter(|snap| snap.dead) {
                return Some(snapshot);
            }
            sleep(Duration::from_millis(100));
        }
        None
    }

    fn window(live: &Live, expected: (u16, u16)) -> Option<(u16, u16)> {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last = None;
        while Instant::now() < deadline {
            last = live.mux.probe(&live.binary).and_then(|snap| snap.window);
            if last == Some(expected) {
                return last;
            }
            sleep(Duration::from_millis(100));
        }
        last
    }

    fn attach(command: PtyCommand, cols: u16, rows: u16) -> PtyHost {
        let (pty, reader) = PtyHost::spawn(&command, &std::env::temp_dir(), cols, rows).unwrap();
        thread::spawn(move || {
            let mut reader = reader;
            let mut sink = [0_u8; 4096];
            while reader.read(&mut sink).is_ok_and(|read| read > 0) {}
        });
        pty
    }

    /// The mirror, as the hub holds it, with everything it is sent kept.
    ///
    /// Attached in every test that needs the program to get anywhere: its
    /// output is held until a sizing client attaches (`--hold-output`), and
    /// on Windows a ConPTY query as the console starts can hold the program
    /// itself up until then.
    fn mirror(live: &Live, cols: u16, rows: u16) -> (PtyHost, Bytes) {
        let command = live.mux.mirror_command(&live.binary);
        let (pty, reader) = PtyHost::spawn(&command, &std::env::temp_dir(), cols, rows).unwrap();
        let bytes: Bytes = Default::default();
        let fed = std::sync::Arc::clone(&bytes);
        thread::spawn(move || {
            let mut reader = reader;
            let mut chunk = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                if let Ok(mut bytes) = fed.lock() {
                    bytes.extend_from_slice(&chunk[..read]);
                }
            }
        });
        (pty, bytes)
    }

    type Bytes = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;

    fn alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: a handle opened for querying only, closed before return.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0;
            let answered = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            answered && code == STILL_ACTIVE
        }
    }

    #[test]
    fn a_session_starts_at_the_size_it_was_asked_for() {
        let Some(found) = pairmux() else { return };
        let live = start(
            &found,
            "claude-WINSIZE001",
            &sleeper(30),
            &std::env::temp_dir(),
        );
        let snapshot = live.mux.probe(&found.binary).unwrap();
        assert_eq!(snapshot.window, Some((96, 28)));
        assert!(!snapshot.dead);
        assert!(snapshot.pid.is_some());
    }

    #[test]
    fn the_mirror_sizes_the_terminal_and_the_local_terminal_does_not() {
        let Some(found) = pairmux() else { return };
        let live = start(
            &found,
            "claude-WINVOTE001",
            &sleeper(60),
            &std::env::temp_dir(),
        );
        let mirror = attach(live.mux.mirror_command(&found.binary), 100, 30);
        assert_eq!(window(&live, (100, 30)), Some((100, 30)));
        let mut command = live.mux.mirror_command(&found.binary);
        command.args = live.mux.terminal_argv();
        let terminal = attach(command, 70, 20);
        assert_eq!(window(&live, (100, 30)), Some((100, 30)));
        terminal.resize(200, 60).unwrap();
        assert_eq!(window(&live, (100, 30)), Some((100, 30)));
        mirror.resize(88, 24).unwrap();
        assert_eq!(window(&live, (88, 24)), Some((88, 24)));
    }

    #[test]
    fn a_failing_agent_is_reported_with_its_own_status() {
        let Some(found) = pairmux() else { return };
        let agent = launch(system32("cmd.exe"), &["/d", "/c", "exit 42"], &[]);
        let live = start(&found, "claude-WINEXIT001", &agent, &std::env::temp_dir());
        // It may already have ended, and then this attach is refused; the
        // exit is pairmux's to report either way.
        let _mirror = mirror(&live, 96, 28);
        let exit = wait_for_end(&live).and_then(|snapshot| snapshot.exit);
        assert_eq!(exit.and_then(|exit| exit.code), Some(42));
    }

    /// `alc kill` on Windows is `stop` - there is no hangup to send first.
    #[test]
    fn stopping_the_session_stops_the_agent() {
        let Some(found) = pairmux() else { return };
        let live = start(
            &found,
            "claude-WINKILL001",
            &sleeper(60),
            &std::env::temp_dir(),
        );
        let pid = live.pid.unwrap();
        assert!(alive(pid), "the agent never started");
        // Stopped with the mirror attached, as a session is.
        let (_mirror, _) = mirror(&live, 96, 28);
        assert_eq!(window(&live, (96, 28)), Some((96, 28)));
        live.mux.stop(&found.binary).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while alive(pid) && Instant::now() < deadline {
            sleep(Duration::from_millis(100));
        }
        assert!(!alive(pid), "the agent outlived the session");
        assert!(!Path::new(&live.mux.state_dir).exists());
    }

    /// The agent `the_launch_reaches_the_agent_intact` starts: this test
    /// binary, running only this test, which records what it was given and
    /// exits with a status of its own. Without the variable it does nothing.
    #[test]
    fn probe_agent_records_its_launch() {
        let Some(out) = std::env::var_os("ALC_MUX_PROBE_OUT") else {
            return;
        };
        // The test binary's own path, then the filter naming this test.
        let args: Vec<String> = std::env::args().skip(2).collect();
        let seen = serde_json::json!({
            "args": args,
            "cwd": std::env::current_dir().unwrap(),
            "value": std::env::var("ALC_MUX_PROBE_VALUE").ok(),
            "pairmux": std::env::vars().any(|(name, _)| name.starts_with("PAIRMUX")),
            "tmux": std::env::var_os("TMUX").is_some(),
        });
        std::fs::write(out, seen.to_string()).unwrap();
        std::process::exit(7);
    }

    /// Everything tmux for Windows once mangled - arguments, a non-ASCII
    /// working directory and environment value - arrives intact, with no
    /// launcher in between.
    #[test]
    fn the_launch_reaches_the_agent_intact() {
        let Some(found) = pairmux() else { return };
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join("seen.json");
        let cwd = temp.path().join("dir \u{e9}\u{4e2d}");
        std::fs::create_dir(&cwd).unwrap();
        let arguments = [
            "arg with space",
            "uni\u{e9}\u{4e2d}",
            ";",
            "in\"side",
            "100%PATH%",
            "",
        ];
        let mut args = vec!["probe_agent_records_its_launch"];
        args.extend(arguments);
        let out_text = out.to_str().unwrap().to_owned();
        let agent = launch(
            std::env::current_exe().unwrap(),
            &args,
            &[
                ("ALC_MUX_PROBE_OUT", out_text.as_str()),
                ("ALC_MUX_PROBE_VALUE", "val\u{e9}\u{4e2d}\u{6587}"),
            ],
        );
        let live = start(&found, "claude-WINLAUNCH1", &agent, &cwd);
        let _mirror = mirror(&live, 96, 28);
        // Two assertions, so a failure says which it was: the agent never
        // ended in time, or it ended without the status it exits with.
        let end = wait_for_end(&live);
        assert!(
            end.is_some(),
            "the agent had not ended when the wait gave up"
        );
        let exit = end.and_then(|snapshot| snapshot.exit);
        assert_eq!(exit.and_then(|exit| exit.code), Some(7));

        let seen: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(seen["args"], serde_json::json!(arguments));
        assert_eq!(
            Path::new(seen["cwd"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            cwd.canonicalize().unwrap()
        );
        assert_eq!(
            seen["value"],
            serde_json::json!("val\u{e9}\u{4e2d}\u{6587}")
        );
        assert_eq!(seen["pairmux"], serde_json::json!(false));
        assert_eq!(seen["tmux"], serde_json::json!(false));
    }

    /// A held terminal and a stream mirror on ConPTY: the agent's output
    /// waits for the mirror and then reaches it, and the session stops
    /// cleanly with the mirror attached. Only that the text arrives - ConPTY
    /// renders the console before pairmux sees it, so the bytes are not the
    /// program's own and nothing here asserts they are.
    #[test]
    fn a_held_agents_output_reaches_the_stream_mirror() {
        let Some(found) = pairmux() else { return };
        let agent = launch(
            system32("cmd.exe"),
            &["/d", "/c", "echo HELD-MARKER& ping -n 30 127.0.0.1 >nul"],
            &[],
        );
        let live = start(&found, "claude-WINHOLD001", &agent, &std::env::temp_dir());
        let (_mirror, stream) = mirror(&live, 96, 28);
        let deadline = Instant::now() + Duration::from_secs(20);
        let arrived = || {
            stream
                .lock()
                .map(|bytes| String::from_utf8_lossy(&bytes).contains("HELD-MARKER"))
                .unwrap_or(false)
        };
        while !arrived() && Instant::now() < deadline {
            sleep(Duration::from_millis(100));
        }
        assert!(arrived(), "the agent's output never reached the mirror");
        assert!(!live.mux.probe(&found.binary).unwrap().dead);
        live.mux.stop(&found.binary).unwrap();
        assert!(live.mux.probe(&found.binary).is_none());
        assert!(!Path::new(&live.mux.state_dir).exists());
    }
}
