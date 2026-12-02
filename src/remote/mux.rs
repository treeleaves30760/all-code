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
//! The argv after `--` reaches the program exactly, with no shell in
//! between, and `--cwd` sets its directory. That holds on Windows too
//! (ConPTY), which is why there is no longer a Windows pane launcher.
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
//! attach client that may be on its way out.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::remote::pty::PtyCommand;
use crate::remote::wire::ExitInfo;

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

/// Between two looks during `EXIT_RECORD`.
const EXIT_RECORD_POLL: std::time::Duration = std::time::Duration::from_millis(20);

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

/// The one terminal on a session's server.
const TERMINAL: &str = "agent";

/// How many bytes of input go into one `send`.
///
/// Each byte is two characters of one argument, and a pasted prompt sent in
/// one call could outgrow the platform's limit on a command line - about
/// 32k characters on Windows. 4 KiB is 8k characters, well inside every
/// limit, and an ordinary keystroke is one call.
const SEND_CHUNK: usize = 4096;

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
pub(crate) fn find() -> Result<Found> {
    let binary = locate()?;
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
        let (major, minor, patch) = version;
        bail!(
            "pairmux {major}.{minor}.{patch} is at {} but `--mux` needs {} or newer, for the \
             attach and launch options that let this terminal and the browser hold different \
             sizes and keep the browser's copy of the agent's output masked. Upgrade it the way it was installed (`uv tool upgrade pairmux`, `brew \
             upgrade --cask pairmux`), or drop the flag - the size is then this terminal's and \
             the page scales to fit.",
            binary.display(),
            floor()
        );
    }
    Ok(())
}

/// Runs `pairmux version` and returns what it printed.
///
/// In alc's own environment like every other invocation: a `pairmux` run
/// with a parent terminal's hierarchy variables could otherwise answer about
/// something else, or refuse.
fn read_version(binary: &Path) -> Result<String> {
    let output = Command::new(binary)
        .env_clear()
        .envs(base_environment())
        .env("PAIRMUX_BACKEND", "builtin")
        .arg("version")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to run {} version", binary.display()))?;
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

    fn run(&self, binary: &Path, args: &[&str]) -> Result<std::process::Output> {
        self.command(binary)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("failed to run {}", binary.display()))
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
        binary: &Path,
        launch: &Launch,
        cwd: &Path,
        cols: u16,
        rows: u16,
    ) -> Result<Snapshot> {
        prepare_runtime_dir(Path::new(&self.runtime_dir))?;
        crate::remote::settings::restricted_dir(Path::new(&self.state_dir))?;
        let size = format!("{}x{}", cols.clamp(20, 1000), rows.clamp(4, 1000));
        let mut command = self.command(binary);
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
                "--",
            ])
            .arg(&launch.program)
            .args(&launch.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .with_context(|| format!("failed to run {}", binary.display()))?;
        let records = launch.records();
        let mut stdin = child
            .stdin
            .take()
            .context("pairmux's stdin was not piped")?;
        // On a thread of its own, so a pairmux that refuses before reading
        // its stdin cannot leave this waiting to write into a full pipe.
        let writer = std::thread::spawn(move || {
            let written = stdin.write_all(&records);
            drop(stdin);
            written
        });
        let output = child
            .wait_with_output()
            .with_context(|| format!("failed to run {}", binary.display()))?;
        let _ = writer.join();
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
            let binary_again = binary.to_owned();
            let deadline = std::time::Instant::now() + EXIT_RECORD;
            let later = std::iter::from_fn(|| {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(EXIT_RECORD_POLL);
                Some(self.probe(&binary_again))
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
    /// One `peek` rather than one call per field because this is polled: a
    /// few milliseconds twice a second, for a session that is doing nothing.
    /// It answers from the state directory once the server has gone, so a
    /// recorded exit can still be read after the server exits. A terminal is
    /// listed dead only once its exit record is written (pairmux 1.9.0), so
    /// a dead terminal without one really was ended by `pairmux kill`.
    pub(crate) fn probe(&self, binary: &Path) -> Option<Snapshot> {
        let output = self.run(binary, &["peek", &self.terminal]).ok()?;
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
    /// Bytes go in chunks, each one argument, so a pasted prompt cannot
    /// become a command line longer than the platform takes.
    pub(crate) fn send(&self, binary: &Path, bytes: &[u8]) -> Result<()> {
        for chunk in bytes.chunks(SEND_CHUNK) {
            let hex: String = chunk.iter().map(|byte| format!("{byte:02x}")).collect();
            let sent = self.run(binary, &["send", &self.terminal, "--hex", &hex])?;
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
            .run(binary, &["kill", "--all", "--server"])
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

/// Whether `pairmux version`'s floor is met by whatever is installed, for
/// `alc doctor`: the version when one was found, whether or not it is new
/// enough.
pub(crate) fn installed_version() -> Option<(u32, u32, u32)> {
    let binary = locate().ok()?;
    parse_version(&read_version(&binary).ok()?)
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
    fn the_floor_is_the_release_with_everything_alc_uses() {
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
        assert!(!snapshot.held, "an absent field means not held");
    }

    fn reading(dead: bool, held: bool) -> Snapshot {
        Snapshot {
            dead,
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
        let snapshot = mux.create(&found.binary, launch, cwd, cols, rows).unwrap();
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
            &found.binary,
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
            .create(&found.binary, &shell, Path::new("/"), 80, 24)
            .unwrap();
        let running = Mux::for_session("claude-ORPHANRUN1", run.path()).unwrap();
        let alive = running
            .create(
                &found.binary,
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
            .create(&found.binary, &launch, Path::new("/"), 80, 24)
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
        let snapshot = mux.create(&found.binary, launch, cwd, 96, 28).unwrap();
        Live {
            mux,
            binary: found.binary.clone(),
            pid: snapshot.pid,
            _run: run,
        }
    }

    fn wait_for_end(live: &Live) -> Option<Snapshot> {
        let deadline = Instant::now() + Duration::from_secs(20);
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
        let exit = wait_for_end(&live).and_then(|snapshot| snapshot.exit);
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
