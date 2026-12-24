//! The user's own terminal, while a session is being mirrored.
//!
//! Sharing a session must not take it away from the person who started it.
//! The local terminal stays fully interactive: it goes into raw mode so
//! keystrokes reach the agent unbuffered, its output is the agent's bytes
//! verbatim, and its size drives the pty's.
//!
//! Raw mode is the reason this module carries signal handling that the rest
//! of alc does not need. A terminal left in raw mode outlives the process
//! that set it: the user's shell keeps echoing nothing until they run
//! `reset`. `Drop` covers a normal exit and a panic, but not SIGTERM or
//! SIGHUP, so those are caught and the saved termios restored from the
//! handler - using only `tcsetattr`, which is async-signal-safe - before the
//! signal is re-raised with its default disposition.

use std::io::{self, IsTerminal, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use crossterm::terminal;

use crate::remote::screen::ModeScanner;

/// How often the local terminal is asked whether it changed size. A poll
/// rather than SIGWINCH: it is a handful of syscalls a second, it needs no
/// signal handler, and it behaves the same on Windows.
const RESIZE_POLL: Duration = Duration::from_millis(250);

/// Puts the terminal in raw mode for as long as it is held.
pub(crate) struct TerminalGuard {
    restored: bool,
    /// What the session's output has switched on in this terminal, which has
    /// to be off again before a shell has it back.
    modes: ModeScanner,
    /// What raw mode means on a unix terminal has to be asked for separately
    /// on a Windows console: escape sequences interpreted rather than
    /// printed, and keys delivered as the bytes a terminal would send. See
    /// `win::VtConsole`.
    #[cfg(windows)]
    console: crate::remote::win::VtConsole,
}

impl TerminalGuard {
    /// Fails rather than degrading when there is no terminal: an agent run
    /// with its output piped to a file is a scripted invocation, and turning
    /// it into a mirrored TUI session would replace that file's contents
    /// with escape sequences.
    pub(crate) fn acquire() -> Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            bail!(
                "sharing a session needs an interactive terminal; it cannot be used with redirected input or output"
            );
        }
        #[cfg(unix)]
        unix_signals::save_and_install()?;
        // Saved before raw mode, so restoring it undoes both.
        #[cfg(windows)]
        let console = crate::remote::win::VtConsole::enable();
        terminal::enable_raw_mode().context("failed to put the terminal into raw mode")?;
        Ok(Self {
            restored: false,
            modes: ModeScanner::new(),
            #[cfg(windows)]
            console,
        })
    }

    /// Where the session's output is written.
    pub(crate) fn output(&mut self) -> SessionOutput<'_, io::Stdout> {
        SessionOutput {
            inner: io::stdout(),
            modes: &mut self.modes,
        }
    }

    /// Gives the terminal back. An agent that exited has left it in order; one
    /// the user detached from is still drawing and has not.
    pub(crate) fn release(mut self, detached: bool) {
        self.restore(detached);
    }

    fn restore(&mut self, detached: bool) {
        if self.restored {
            return;
        }
        self.restored = true;
        let _ = terminal::disable_raw_mode();
        let mut stdout = io::stdout();
        // Written while the console still interprets escape sequences, which
        // on Windows it stops doing below.
        let _ = stdout.write_all(goodbye(&self.modes, detached, size().1).as_bytes());
        let _ = stdout.flush();
        #[cfg(unix)]
        if detached {
            unix_signals::discard_input();
        }
        #[cfg(windows)]
        self.console.restore();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore(false);
    }
}

/// What to write to a terminal whose session this process stops showing.
fn goodbye(modes: &ModeScanner, detached: bool, rows: u16) -> String {
    let mut out = modes.undo();
    // On the normal screen the cursor is wherever in its interface the agent
    // keeps it, with more of that interface below. What is printed next goes
    // under all of it.
    if detached && !modes.modes().alt {
        out.push_str(&format!("\x1b[{rows};1H\r\n"));
    }
    out
}

/// This terminal while it shows a session: the agent's bytes as they are, and
/// a note of the modes they change.
pub(crate) struct SessionOutput<'a, W> {
    inner: W,
    modes: &'a mut ModeScanner,
}

impl<W: Write> Write for SessionOutput<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Noted first: bytes a failed write may have delivered count.
        self.modes.feed(bytes);
        #[cfg(unix)]
        unix_signals::note(self.modes);
        self.inner.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The current terminal size, falling back to a conventional default when
/// the platform will not say.
pub(crate) fn size() -> (u16, u16) {
    terminal::size().map_or((80, 24), |(cols, rows)| (cols.max(20), rows.max(4)))
}

/// The detach sequence: Ctrl-\\ then `d`.
///
/// Two keys, not one, because a terminal agent has a use for nearly every
/// single keystroke - and Ctrl-\\ alone is SIGQUIT, which raw mode has
/// already stopped delivering, so borrowing it costs nothing that was
/// working.
const DETACH_LEAD: u8 = 0x1c;
const DETACH_KEY: u8 = b'd';

/// Forwards this terminal's keystrokes into `sink` until stdin ends or the
/// user detaches.
///
/// Reads raw bytes rather than decoding key events: the agent is a terminal
/// program expecting exactly what a terminal sends, and re-encoding
/// crossterm's parsed events would lose bracketed paste, mouse reports and
/// any sequence crossterm does not model.
///
/// Sets `detached`, runs `on_detach` and returns when the detach sequence is
/// typed, so the caller can leave the session running rather than ending it.
///
/// `on_detach` is what actually lets go of the session. Returning from this
/// thread is not enough on its own: the caller is blocked reading the
/// session's output, and the connection it reads from stays open for as long
/// as any handle to it does - so the detach keys used to do nothing visible
/// until the agent happened to exit. The caller shuts the connection down,
/// which ends its read and tells the hub this viewer has gone.
pub(crate) fn pump_stdin<W, F>(
    mut sink: W,
    detached: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    on_detach: F,
) where
    W: Write + Send + 'static,
    F: FnOnce() + Send + 'static,
{
    thread::Builder::new()
        .name("alc-local-stdin".to_owned())
        .spawn(move || {
            // A Windows console is read around std, which turns a Ctrl+Z into
            // end of input; see `win::ConsoleInput`.
            #[cfg(windows)]
            let mut stdin: Box<dyn Read> = match crate::remote::win::ConsoleInput::open() {
                Some(console) => Box::new(console),
                None => Box::new(io::stdin()),
            };
            #[cfg(not(windows))]
            let mut stdin = io::stdin();
            let mut buffer = [0_u8; 1024];
            let mut keys = DetachKeys::default();
            while !finished.load(Ordering::Relaxed) {
                let read = match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };

                let (forward, detach) = keys.split(&buffer[..read]);
                if !forward.is_empty()
                    && (sink.write_all(&forward).is_err() || sink.flush().is_err())
                {
                    break;
                }
                if detach {
                    detached.store(true, Ordering::Release);
                    on_detach();
                    return;
                }
            }
        })
        .ok();
}

/// Watches what is typed for the detach sequence.
///
/// Everything here is kept across reads: two keystrokes, or the bytes of one,
/// can land in different `read` calls, and a state machine that started over
/// between them would make detaching work only by luck.
#[derive(Debug, Default)]
struct DetachKeys {
    /// The last key was the lead.
    armed: bool,
    /// The lead key as the terminal sent it, and its release: held back until
    /// the next key says what the lead was.
    held: Vec<u8>,
    /// A control sequence whose end has not been read yet.
    cut: Vec<u8>,
    /// How many bytes of `cut` the agent has been given. `ESC` and `ESC [` can
    /// be the start of a sequence, and are also all that Escape and Alt+[
    /// send, so they are not held back.
    sent: usize,
    /// Inside a bracketed paste, how much of its end marker has gone by. Text
    /// is pasted as it is, the two bytes that detach included.
    paste: Option<usize>,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// What one keystroke, or one report from the terminal, is to `DetachKeys`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typed {
    Lead,
    Detach,
    /// The lead key let go of.
    LeadUp,
    AnotherKey,
    /// Nothing that ends the sequence: a mouse movement, a change of focus,
    /// the answer to a question the agent asked, another key let go of, or a
    /// modifier on its own.
    Report,
}

impl DetachKeys {
    /// Splits a read into the bytes that belong to the agent and whether the
    /// detach sequence completed.
    fn split(&mut self, chunk: &[u8]) -> (Vec<u8>, bool) {
        let mut forward = Vec::with_capacity(chunk.len());
        let mut sent = std::mem::take(&mut self.sent);
        let whole = [std::mem::take(&mut self.cut).as_slice(), chunk].concat();
        let begun = if sent > 0 { whole.len() } else { 0 };
        let mut rest = whole.as_slice();
        // Gives the agent what it does not have of a token, and says whether
        // it had the start.
        let mut give = |forward: &mut Vec<u8>, token: &[u8]| {
            let had = sent.min(token.len());
            sent -= had;
            forward.extend_from_slice(&token[had..]);
            had > 0
        };
        while !rest.is_empty() {
            if self.paste.is_some() {
                let (byte, after) = rest.split_at(1);
                give(&mut forward, byte);
                self.pasted(byte[0]);
                rest = after;
                continue;
            }
            let length = match control_sequence(rest) {
                Sequence::Whole(length) => length,
                Sequence::Not => 1,
                Sequence::Cut { maybe_a_key } => {
                    self.cut = rest.to_vec();
                    if maybe_a_key {
                        forward.append(&mut self.held);
                    }
                    // `rest` is what the last read began: the agent has the
                    // start of it. Someone who types Escape, `[` and a digit
                    // sees each at once.
                    if maybe_a_key || rest.len() == begun {
                        give(&mut forward, rest);
                        self.sent = rest.len();
                    }
                    break;
                }
            };
            let (token, after) = rest.split_at(length);
            rest = after;
            match typed(token) {
                Typed::Detach if self.armed => {
                    *self = Self::default();
                    return (forward, true);
                }
                // One the agent has the start of is given to it whole: half a
                // key would spoil the next.
                Typed::Lead if !self.armed => {
                    self.armed = true;
                    let mut rest_of_it = Vec::new();
                    if give(&mut rest_of_it, token) {
                        forward.append(&mut rest_of_it);
                    } else {
                        self.held = rest_of_it;
                    }
                }
                Typed::LeadUp if !self.held.is_empty() => self.held.extend_from_slice(token),
                Typed::Report | Typed::LeadUp => {
                    give(&mut forward, token);
                }
                // Whatever was held was a real keystroke after all, and both
                // belong to the agent.
                _ => {
                    self.armed = false;
                    forward.append(&mut self.held);
                    give(&mut forward, token);
                }
            }
            if token == PASTE_START {
                self.paste = Some(0);
            }
        }
        (forward, false)
    }

    fn pasted(&mut self, byte: u8) {
        let seen = self.paste.unwrap_or(0);
        let seen = if byte == PASTE_END[seen] {
            seen + 1
        } else {
            usize::from(byte == PASTE_END[0])
        };
        self.paste = (seen < PASTE_END.len()).then_some(seen);
    }
}

/// Whether some bytes start with a control sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sequence {
    /// All of one, this many bytes.
    Whole(usize),
    /// One that goes on in the next read; or, when there is so little of it,
    /// `maybe_a_key` instead.
    Cut {
        maybe_a_key: bool,
    },
    Not,
}

fn control_sequence(bytes: &[u8]) -> Sequence {
    /// The longest key report is some thirty bytes. A longer run is not one.
    const LONGEST: usize = 64;
    if matches!(bytes, b"\x1b" | b"\x1b[") {
        return Sequence::Cut { maybe_a_key: true };
    }
    let Some(body) = bytes.strip_prefix(b"\x1b[") else {
        return Sequence::Not;
    };
    match body.iter().position(|byte| !(0x20..=0x3f).contains(byte)) {
        Some(last) if (0x40..=0x7e).contains(&body[last]) => Sequence::Whole(last + 3),
        None if body.len() < LONGEST => Sequence::Cut { maybe_a_key: false },
        _ => Sequence::Not,
    }
}

/// Reads one keystroke in each of the ways a terminal may send it.
///
/// Ctrl-\\ is the byte 0x1c only until the agent asks for more than bytes can
/// say, as Claude Code does at once. It is then `CSI 92 ; 5 u` under the kitty
/// keyboard protocol and `CSI 27 ; 5 ; 92 ~` under xterm's modifyOtherKeys,
/// and a terminal that knows neither goes on sending the byte.
fn typed(token: &[u8]) -> Typed {
    const CTRL: u16 = 4;
    /// Caps Lock and Num Lock, which are reported like held modifiers.
    const LOCKS: u16 = 64 | 128;
    /// Shift, Control and the other modifiers as keys of their own, and the
    /// three lock keys.
    const MODIFIERS: [std::ops::RangeInclusive<u16>; 2] = [57358..=57360, 57441..=57454];
    const RELEASED: u16 = 3;

    let Some((&last, params)) = token.strip_prefix(b"\x1b[").and_then(<[u8]>::split_last) else {
        return match token {
            [DETACH_LEAD] => Typed::Lead,
            [DETACH_KEY] => Typed::Detach,
            _ => Typed::AnotherKey,
        };
    };
    let report = matches!(params.first(), Some(b'<' | b'?' | b'>'))
        || (params.is_empty() && matches!(last, b'I' | b'O'))
        || last == b'R';
    if report {
        return Typed::Report;
    }
    // `<code>:<shifted>:<on a US keyboard> ; <modifiers + 1>:<event> ; …`
    let fields: Vec<Vec<Option<u16>>> = params
        .split(|&byte| byte == b';')
        .map(|field| {
            field
                .split(|&byte| byte == b':')
                .map(|number| std::str::from_utf8(number).ok()?.parse().ok())
                .collect()
        })
        .collect();
    let number = |field: usize, part: usize| *fields.get(field)?.get(part)?;
    let (codes, modifiers, event) = match last {
        b'u' => ([number(0, 0), number(0, 2)], number(1, 0), number(1, 1)),
        b'~' if number(0, 0) == Some(27) => ([number(2, 0), None], number(1, 0), None),
        // An arrow or a function key, which reports being let go of too.
        _ => ([None, None], None, number(1, 1)),
    };
    let held = modifiers.unwrap_or(1).saturating_sub(1) & !LOCKS;
    let is = |key: u8| codes.contains(&Some(u16::from(key)));
    if event == Some(RELEASED) && is(b'\\') {
        return Typed::LeadUp;
    }
    if event == Some(RELEASED)
        || codes[0].is_some_and(|code| MODIFIERS.iter().any(|range| range.contains(&code)))
    {
        return Typed::Report;
    }
    match held {
        CTRL if is(b'\\') => Typed::Lead,
        0 if is(DETACH_KEY) => Typed::Detach,
        _ => Typed::AnotherKey,
    }
}

/// Writes the relayed session to a Windows console one whole character at a
/// time.
///
/// std writes to a console as UTF-16 and refuses a write that starts in the
/// middle of a character - on a console whose code page is not UTF-8, which
/// is most of them (950 on a Traditional Chinese install, 437 in the US). The
/// relay's chunks are pty reads, cut wherever the read happened to stop, and
/// one that began with the tail of a box-drawing or CJK character failed the
/// write: the terminal dropped out of a session that was still running,
/// without a word. The characters are reassembled here first instead, and a
/// byte that can never be one is drawn as a replacement character.
#[cfg(any(windows, test))]
pub(crate) struct WholeCharacters<W> {
    inner: W,
    chunker: crate::remote::utf8::Utf8Chunker,
}

#[cfg(any(windows, test))]
impl<W: Write> WholeCharacters<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            chunker: crate::remote::utf8::Utf8Chunker::new(),
        }
    }
}

#[cfg(any(windows, test))]
impl<W: Write> Write for WholeCharacters<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = self.chunker.push(bytes);
        self.inner.write_all(text.as_bytes())?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Reports this terminal's size to `on_change` whenever it changes.
pub(crate) fn watch_resize<F>(finished: Arc<AtomicBool>, on_change: F)
where
    F: Fn(u16, u16) + Send + 'static,
{
    thread::Builder::new()
        .name("alc-local-resize".to_owned())
        .spawn(move || {
            let mut last = size();
            while !finished.load(Ordering::Relaxed) {
                thread::sleep(RESIZE_POLL);
                let current = size();
                if current != last {
                    last = current;
                    on_change(current.0, current.1);
                }
            }
        })
        .ok();
}

#[cfg(unix)]
mod unix_signals {
    //! Restoring the terminal when alc is killed rather than exiting.
    //!
    //! The handler runs in a signal context, so it may only call
    //! async-signal-safe functions. `tcsetattr` is one; allocating,
    //! formatting or locking are not. It therefore restores the termios
    //! saved before raw mode was entered, writes fixed escape strings chosen
    //! by two flags, and re-raises the signal with the default disposition so the exit
    //! status still says the process was signalled.

    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Once, OnceLock};

    use anyhow::{Context, Result};

    use crate::remote::screen::ModeScanner;

    /// `libc::termios` is a plain C struct with no interior mutability, and
    /// this one is written once before any handler can run and only read
    /// afterwards.
    struct Saved(libc::termios);
    // SAFETY: written once through `OnceLock`, never mutated after, and
    // read only as a value to hand back to `tcsetattr`.
    unsafe impl Sync for Saved {}

    static INSTALL: Once = Once::new();
    static SAVED: OnceLock<Saved> = OnceLock::new();

    /// What the handler cannot work out for itself: whether the session is on
    /// the alternate screen, and whether it changed the keyboard protocol.
    static ALTERNATE: AtomicBool = AtomicBool::new(false);
    static KEYBOARD: AtomicBool = AtomicBool::new(false);

    /// Tells the handler what a session's output has changed.
    pub(super) fn note(modes: &ModeScanner) {
        ALTERNATE.store(modes.modes().alt, Ordering::Relaxed);
        KEYBOARD.store(modes.keyboard_changed(), Ordering::Relaxed);
    }

    /// Drops what the terminal has sent and nobody has read: mouse movement
    /// and answers to the agent's questions, which a shell would take for
    /// typing.
    pub(super) fn discard_input() {
        // SAFETY: a plain call on this process's stdin.
        unsafe { libc::tcflush(std::io::stdin().as_raw_fd(), libc::TCIFLUSH) };
    }

    pub(super) fn save_and_install() -> Result<()> {
        let fd = std::io::stdin().as_raw_fd();
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `termios` is a valid, owned, correctly sized buffer and
        // `fd` is this process's stdin, which `TerminalGuard::acquire` has
        // already confirmed is a terminal.
        let read = unsafe { libc::tcgetattr(fd, &raw mut termios) };
        if read != 0 {
            return Err(std::io::Error::last_os_error())
                .context("failed to read the terminal's settings");
        }
        let _ = SAVED.set(Saved(termios));

        INSTALL.call_once(|| {
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
                // SAFETY: `handler` is async-signal-safe; see the module note.
                unsafe {
                    libc::signal(
                        signal,
                        handler as extern "C" fn(libc::c_int) as libc::sighandler_t,
                    )
                };
            }
        });
        Ok(())
    }

    extern "C" fn handler(signal: libc::c_int) {
        // SAFETY: async-signal-safe calls only. `OnceLock::get` is a
        // relaxed load and a read; it neither allocates nor locks.
        unsafe {
            if let Some(saved) = SAVED.get() {
                libc::tcsetattr(0, libc::TCSANOW, &saved.0);
            }
            let say = |bytes: &[u8]| libc::write(1, bytes.as_ptr().cast(), bytes.len());
            // More pops than an agent pushes: the shell's own are not there
            // while a command it started runs.
            const KEYS: &[u8] = b"\x1b[<9u\x1b[>4m";
            let keyboard = KEYBOARD.load(Ordering::Relaxed);
            say(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?25h");
            if keyboard {
                say(KEYS);
            }
            if ALTERNATE.load(Ordering::Relaxed) {
                say(b"\x1b[?1049l");
                if keyboard {
                    say(KEYS);
                }
            }
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquiring_a_terminal_fails_when_stdio_is_not_one() {
        // Under `cargo test` stdout is captured, so this is the redirected
        // case: `--share` must refuse rather than write escape sequences
        // into whatever the user redirected to.
        let Err(error) = TerminalGuard::acquire() else {
            panic!("acquiring a terminal must fail when stdio is redirected");
        };
        assert!(
            error.to_string().contains("interactive terminal"),
            "unexpected error: {error}"
        );
    }

    /// What reaches the agent and whether the terminal detaches, for reads
    /// that arrive one after the other.
    fn type_in(reads: &[&[u8]]) -> (Vec<u8>, bool) {
        let mut keys = DetachKeys::default();
        let mut forward = Vec::new();
        for read in reads {
            let (bytes, detach) = keys.split(read);
            forward.extend(bytes);
            if detach {
                return (forward, true);
            }
        }
        (forward, false)
    }

    /// Ctrl-\ as terminals send it: the byte, the kitty protocol with and
    /// without its optional parts, with Caps or Num Lock on, on a keyboard
    /// whose own layout has something else there, and modifyOtherKeys.
    const LEADS: [&[u8]; 8] = [
        b"\x1c",
        b"\x1b[92;5u",
        b"\x1b[92;5:1u",
        b"\x1b[92;69u",
        b"\x1b[92;133u",
        b"\x1b[1105::92;5u",
        b"\x1b[92;5;92u",
        b"\x1b[27;5;92~",
    ];

    /// The same for `d`; all but the first need an agent that asked for every
    /// key to be reported.
    const DETACHES: [&[u8]; 4] = [b"d", b"\x1b[100u", b"\x1b[100;1:1u", b"\x1b[1074::100;129u"];

    /// Claude Code switches the kitty protocol and modifyOtherKeys on as it
    /// starts, and Ctrl-\ is no longer one byte from then on. Only the byte
    /// was looked for, so in Ghostty, kitty, WezTerm or iTerm2 there was no
    /// way to detach.
    #[test]
    fn the_detach_sequence_is_recognised_however_the_terminal_sends_it() {
        for lead in LEADS {
            for key in DETACHES {
                let whole = [b"abc", lead, key].concat();
                let seen = format!("{lead:?} {key:?}");
                assert_eq!(type_in(&[&whole]), (b"abc".to_vec(), true), "{seen}");
                // The two keystrokes routinely land in different reads.
                assert_eq!(
                    type_in(&[b"abc", lead, key]),
                    (b"abc".to_vec(), true),
                    "{seen}"
                );
            }
        }
    }

    /// Between the two keys the terminal may say that the mouse moved, that
    /// the window lost focus, or answer the agent. The agent gets those, and
    /// the sequence still works.
    #[test]
    fn a_report_between_the_two_keys_does_not_break_the_sequence() {
        let reports: [&[u8]; 6] = [
            b"\x1b[<35;80;12M",
            b"\x1b[<0;80;12m",
            b"\x1b[I",
            b"\x1b[O",
            b"\x1b[?1u",
            b"\x1b[12;40R",
        ];
        for (lead, report) in LEADS
            .iter()
            .flat_map(|lead| reports.map(|report| (lead, report)))
        {
            assert_eq!(
                type_in(&[lead, report, b"d"]),
                (report.to_vec(), true),
                "{report:?}"
            );
        }
    }

    /// Or that the first key was let go of. That is part of the keystroke: the
    /// agent hears of it after the key itself, or not at all.
    #[test]
    fn the_leads_release_goes_where_the_lead_goes() {
        let up: &[u8] = b"\x1b[92;5:3u";
        for lead in LEADS {
            assert_eq!(type_in(&[lead, up, b"d"]), (Vec::new(), true));
            let typed = [lead, up, b"x"].concat();
            assert_eq!(type_in(&[lead, up, b"x"]), (typed, false));
            assert_eq!(type_in(&[up]), (up.to_vec(), false));
        }
    }

    /// Of any other key let go of meanwhile the agent hears at once. It was
    /// told that the key went down, and after a detach nothing would tell it
    /// that the key is up.
    #[test]
    fn another_keys_release_is_the_agents() {
        let ups: [&[u8]; 4] = [
            b"\x1b[97;1:3u",
            b"\x1b[57442;5:3u",
            b"\x1b[57442;5u",
            b"\x1b[1;1:3A",
        ];
        for (lead, up) in LEADS.iter().flat_map(|lead| ups.map(|up| (lead, up))) {
            assert_eq!(type_in(&[lead, up, b"d"]), (up.to_vec(), true), "{up:?}");
            let typed = [up, *lead, b"x"].concat();
            assert_eq!(type_in(&[lead, up, b"x"]), (typed, false), "{up:?}");
        }
    }

    /// The bytes of one key can arrive in two reads, over a slow connection
    /// above all, and cut anywhere. The first two are given to the agent at
    /// once, as they are what the Escape key and Alt+[ send. A lead that began
    /// so is given to it whole.
    #[test]
    fn a_key_cut_between_two_reads_is_still_that_key() {
        for lead in LEADS {
            for cut in 1..lead.len() {
                let (one, two) = lead.split_at(cut);
                let given = if cut < 3 { lead.to_vec() } else { Vec::new() };
                assert_eq!(type_in(&[one, two, b"d"]), (given, true), "{one:?} {two:?}");
            }
            for cut in 1..b"\x1b[I".len() {
                let (one, two) = b"\x1b[I".split_at(cut);
                let given = [lead, one, two].concat();
                assert_eq!(type_in(&[lead, one, two, b"d"]), (given, true), "{two:?}");
            }
        }
        for key in [
            &b"\x1b"[..],
            b"\x1b[",
            b"\x1bx",
            b"\x1b\x1b",
            b"\x1b[A",
            b"\x1bOP",
        ] {
            assert_eq!(
                type_in(&[key]),
                (key.to_vec(), false),
                "waits after {key:?}"
            );
        }
        for typed in [
            &["\x1b", "[", "1"][..],
            &["\x1b[", "2", "0"],
            &["\x1b", "[1", "2;"],
        ] {
            let reads: Vec<&[u8]> = typed.iter().map(|read| read.as_bytes()).collect();
            assert_eq!(type_in(&reads), (typed.concat().into_bytes(), false));
        }
        assert_eq!(type_in(&[b"\x1b", b"\x1cd"]), (b"\x1b".to_vec(), true));
        let endless = [b"\x1b[".to_vec(), vec![b'1'; 200]].concat();
        assert_eq!(type_in(&[&endless]), (endless.clone(), false));
    }

    /// Text is the agent's whatever is in it and however it arrives, and the
    /// keys work again after.
    #[test]
    fn a_paste_is_never_the_detach_sequence() {
        let paste: &[u8] = b"\x1b[200~abc\x1cdxyz \x1b[92;5ud \x1b[20\x1b\x1b[201~";
        for size in 1..=paste.len() {
            let mut reads: Vec<&[u8]> = paste.chunks(size).collect();
            assert_eq!(type_in(&reads), (paste.to_vec(), false), "by {size}");
            reads.push(b"\x1cd");
            assert_eq!(type_in(&reads), (paste.to_vec(), true), "by {size}");
        }
        for end in 1..paste.len() {
            let (one, two) = paste.split_at(end);
            assert_eq!(
                type_in(&[one, two, b"\x1cd"]),
                (paste.to_vec(), true),
                "cut at {end}"
            );
        }
    }

    /// Whatever is typed, and wherever the reads cut it: the agent gets every
    /// byte once, and the terminal detaches exactly when it would have.
    #[test]
    fn where_the_reads_are_cut_never_matters() {
        let pieces: [&[u8]; 16] = [
            b"\x1c",
            b"d",
            b"x",
            b"\x1b",
            b"\x1b[",
            b"\x1b[A",
            b"\x1b[I",
            b"\x1b[92;5u",
            b"\x1b[92;5:3u",
            b"\x1b[27;5;92~",
            b"\x1b[100u",
            b"\x1b[97;1:3u",
            b"\x1b[<35;8;1M",
            b"\x1b[200~\x1cd\x1b[201~",
            b"\x1b[200",
            "\u{4e2d}".as_bytes(),
        ];
        let mut seed = 1_u32;
        let mut below = |limit: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % limit
        };
        for _ in 0..20_000 {
            let typed = (0..1 + below(5))
                .map(|_| pieces[below(16)])
                .collect::<Vec<_>>()
                .concat();
            let (_, detach) = type_in(&[&typed]);
            let mut reads: Vec<&[u8]> = Vec::new();
            let mut rest = typed.as_slice();
            while !rest.is_empty() {
                let (read, after) = rest.split_at(1 + below(rest.len()));
                reads.push(read);
                rest = after;
            }
            let (_, detached) = type_in(&reads);
            assert_eq!(detached, detach, "{typed:?} as {reads:?}");
            if !detached {
                // A lead key still waiting for its next key, or a sequence
                // for its end, is not lost: one more key brings it out.
                reads.push(b"x");
                reads.push(b"xx");
                let mut given = type_in(&reads).0;
                let mut wanted = [typed.as_slice(), b"xxx"].concat();
                // A report overtakes a lead key that is held back, and
                // nothing else changes places.
                if !typed.contains(&0x1c) && !typed.windows(2).any(|two| two == b"92") {
                    assert_eq!(given, wanted, "{typed:?} as {reads:?}");
                }
                wanted.sort_unstable();
                given.sort_unstable();
                assert_eq!(given, wanted, "{typed:?} as {reads:?}");
            }
        }
    }

    #[test]
    fn the_lead_key_alone_still_reaches_the_agent() {
        // Ctrl-\ followed by anything else was a real keystroke, and a
        // terminal program has a use for nearly every one of them.
        let others: [&[u8]; 9] = [
            b"x",
            b"D",
            b"\x04",
            b"\x1b[100;5u",
            b"\x1b[A",
            b"\x1b[1;2B",
            b"\x1b[27;5;100~",
            b"\x1b",
            "é".as_bytes(),
        ];
        for lead in LEADS {
            for other in others {
                let typed = [lead, other].concat();
                assert_eq!(type_in(&[lead, other]), (typed, false), "{other:?}");
            }
            // Twice is a keystroke for the agent, and `d` after it a letter.
            let twice = [lead, lead, b"d"].concat();
            assert_eq!(type_in(&[lead, lead, b"d"]), (twice, false), "{lead:?}");
        }
    }

    #[test]
    fn ordinary_input_passes_through_untouched() {
        let inputs: [&[u8]; 8] = [
            b"git commit -m 'fix'\r",
            "中文 d é".as_bytes(),
            b"\x1b",
            b"\x1b[",
            b"\x1b[200~d\x1b[201~",
            b"\x1b[92u\x1b[92;2ud",
            b"\x1b]11;rgb:0000/0000/0000\x07\x1bP>|ghostty 1.2\x1b\\",
            b"\x1b[;;u\x1b[99999999;5u\x1b[~\x1b[27;5~\xff\x9c",
        ];
        for typed in inputs {
            for size in 1..=typed.len() {
                let reads: Vec<&[u8]> = typed.chunks(size).collect();
                assert_eq!(
                    type_in(&reads),
                    (typed.to_vec(), false),
                    "{typed:?} by {size}"
                );
            }
        }
    }

    #[test]
    fn size_is_never_degenerate() {
        let (cols, rows) = size();
        assert!(cols >= 20 && rows >= 4, "{cols}x{rows}");
    }

    /// What a Windows console will take: every write whole characters, a
    /// character split between two relay chunks put back together, and a
    /// chunk that starts in the middle of one drawn rather than refused.
    #[test]
    fn the_console_writer_only_ever_writes_whole_characters() {
        let mut written = Vec::new();
        {
            let mut console = WholeCharacters::new(&mut written);
            // "中" is e4 b8 ad, split across two writes.
            console.write_all(b"a\xe4\xb8").unwrap();
            console.write_all(b"\xadb").unwrap();
            // An orphan continuation byte, as a chunk that joined the stream
            // late would start with.
            console.write_all(b"\xadc").unwrap();
        }
        assert_eq!(String::from_utf8(written).unwrap(), "a中b\u{fffd}c");
    }

    fn after(stream: &[u8]) -> ModeScanner {
        let mut modes = ModeScanner::new();
        let mut shown = Vec::new();
        let mut output = SessionOutput {
            inner: &mut shown,
            modes: &mut modes,
        };
        output.write_all(stream).unwrap();
        output.flush().unwrap();
        assert_eq!(
            shown, stream,
            "the agent's bytes reach the terminal unchanged"
        );
        modes
    }

    /// An agent that exits has put the terminal in order itself. `?1049l`
    /// sent regardless moved the cursor back up to where the agent had last
    /// saved it, and the shell's prompt overwrote the agent's last words.
    #[test]
    fn an_agent_that_never_left_the_normal_screen_keeps_its_cursor() {
        let modes = after(b"\x1b7Claude Code didn't start\r\n");
        assert_eq!(goodbye(&modes, false, 40), "\x1b[m");
    }

    #[test]
    fn detaching_ends_the_agents_modes_and_prints_below_its_interface() {
        let inline = after(b"\x1b[?1004h\x1b[>4;2m a prompt box");
        assert_eq!(
            goodbye(&inline, true, 40),
            "\x1b[m\x1b[?1004l\x1b[>4m\x1b[40;1H\r\n"
        );
        // Leaving the alternate screen puts the cursor back by itself.
        let full_screen = after(b"\x1b[?1049h\x1b[?1003h");
        assert_eq!(
            goodbye(&full_screen, true, 40),
            "\x1b[m\x1b[?1003l\x1b[?1049l"
        );
    }
}
