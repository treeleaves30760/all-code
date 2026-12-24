//! Tracks the DEC private modes an agent's TUI has turned on.
//!
//! alc snapshots a running session for a browser that connects late by dumping
//! the terminal emulator's grid (`avt::Vt::dump()`). That dump is cells: text,
//! colours, cursor position. It is not the terminal's *mode* state, and the
//! modes are most of what makes a TUI usable. A viewer handed only the cells
//! gets a screen that looks right and behaves wrongly:
//!
//! - Without bracketed paste (`?2004`), a paste into Claude Code arrives as
//!   bare keystrokes and the first newline inside it submits the prompt — half
//!   of what the viewer meant to send goes to the model, and the rest lands in
//!   whatever the agent does next.
//! - Without mouse reporting (`?1000`/`?1002`/`?1003`, and the `?1006`
//!   encoding that carries columns past 223), clicking anything in OpenCode
//!   does nothing at all.
//! - Without the alternate screen (`?1049`), the dumped cells are painted over
//!   the viewer's scrollback instead of into the full-screen buffer the agent
//!   believes it owns.
//!
//! So the mirror runs this scanner over the same bytes it feeds the emulator,
//! and `prelude()` replays the modes ahead of the cells.
//!
//! It is deliberately not a VT parser — avt already is one, and a second full
//! implementation is a second thing to get wrong. It recognises the *shape* of
//! a CSI and of an OSC, well enough to read `CSI ? … h`/`l` and to know when a
//! string has ended, and steps over everything else without looking at it. The
//! one payload it does read is OSC 52, to notice a clipboard read request; see
//! `saw_clipboard_read`.
//!
//! The user's own terminal needs the opposite as well. It outlives the session
//! it shows - the detach keys give it back to a shell - and whatever the agent
//! had switched on stays on: a shell under `CSI > 4 ; 2 m` is sent
//! `ESC [ 27 ; 5 ; 99 ~` for a Ctrl+C. So the scanner also follows the
//! keyboard protocols and any other private mode, and `undo()` says how to
//! switch off what it saw switched on, and nothing else.
//!
//! Every sequence can arrive split across `feed` calls. A PTY read ends
//! wherever the kernel buffer did, so the boundary lands between the `?` and
//! the `h` often enough to matter, and the parser state therefore lives in the
//! struct rather than in a loop over one chunk.

use std::str;

/// The DEC private modes the scanner follows, in the order `prelude` replays
/// them.
///
/// The alternate screen leads: `?1049h` clears the screen it switches to, so a
/// prelude that entered it after the snapshot's cells had been written would
/// blank the very content it exists to deliver. The rest are independent of
/// each other and of order.
const TRACKED: [u16; 10] = [1049, 47, 1047, 2004, 1000, 1002, 1003, 1006, 1004, 1];

/// The three DEC modes that reach the one alternate screen buffer. They are
/// tracked separately so that `prelude` replays the one the agent actually
/// used, but they are not three screens; see `finish_csi`.
const ALT_SCREEN: [u16; 3] = [1049, 47, 1047];

/// The longest CSI worth reading: `?` plus a dozen `;`-separated mode numbers
/// is already far past anything a real program emits. Something longer is a
/// stream that has lost sync, not a sequence.
const CSI_MAX: usize = 64;

/// How much of an OSC string is kept while it is being read. The only OSC this
/// inspects is `52;<targets>;?`, complete in a handful of bytes; past this the
/// payload is a clipboard write's base64 or a window title, and is consumed
/// and dropped rather than stored.
const OSC_KEEP: usize = 64;

/// Where an OSC string stops being believable and is abandoned mid-flight.
/// Without it, a program that writes `ESC ]` and never terminates it would
/// park the scanner in the OSC state for the rest of the session, blind to
/// every mode change after that point. Abandoning is safe in the other
/// direction too: the payloads that legitimately run long are base64 or plain
/// text, neither of which contains the ESC this resynchronises on.
const OSC_ABANDON: usize = 8 * 1024;

/// How many modes outside `TRACKED` are remembered for `undo`, and how many
/// keyboard flags per screen. A program uses a handful; the bound is for a
/// stream that is not one, such as a binary file printed to the terminal.
const OTHERS_MAX: usize = 32;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

/// The modes a late-joining viewer has to be told about, summarised.
///
/// Deliberately coarser than what the scanner tracks: a viewer needs to know
/// *that* mouse input is wanted, while the prelude replays exactly which
/// reporting mode was asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ScreenModes {
    /// `?1049`, `?47` or `?1047`: the agent is drawing on the alternate
    /// screen, so the snapshot's cells belong there and not in scrollback.
    pub alt: bool,
    /// `?2004`: pasted text arrives wrapped in `ESC [ 200 ~` … `ESC [ 201 ~`,
    /// which is what stops a newline inside a paste from submitting it.
    pub bracketed_paste: bool,
    /// Any of `?1000` (clicks), `?1002` (clicks and drags) or `?1003` (all
    /// motion).
    pub mouse: bool,
    /// `?1006`: SGR mouse encoding. Set independently of the modes above, and
    /// meaningless without one of them.
    pub mouse_sgr: bool,
    /// `?1004`: the agent asked to be told when the terminal gains or loses
    /// focus.
    pub focus: bool,
    /// `?1` (DECCKM): cursor keys send `ESC O A` rather than `ESC [ A`.
    pub app_cursor: bool,
}

/// Where the scanner sits inside an escape sequence, carried across `feed`
/// calls because a chunk boundary can fall on any byte.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    /// Saw ESC; the next byte decides what kind of sequence this is.
    Escape,
    /// Inside `ESC [ …`, collecting parameter and intermediate bytes.
    Csi,
    /// Inside `ESC ] …`, collecting the string until BEL or ST.
    Osc,
    /// Saw ESC inside an OSC string: a `\` makes it ST and ends the string,
    /// anything else means the emitter dropped the string mid-flight.
    OscEscape,
    /// Inside a DCS, SOS, PM or APC string (`ESC P`, `ESC X`, `ESC ^`,
    /// `ESC _`). Its payload is not inspected, only consumed: a real
    /// terminal treats everything up to ST as opaque, so a `CSI ? 1049 h`
    /// appearing inside a sixel image or a kitty graphics command must NOT
    /// be applied. Scanning it as ordinary output would put a late-joining
    /// viewer on an alternate screen the agent never entered.
    Str,
    /// Saw ESC inside such a string; `\` ends it.
    StrEscape,
}

/// An incremental scanner for the private modes, run alongside the emulator.
#[derive(Debug, Default)]
pub(crate) struct ModeScanner {
    state: State,
    /// Whether each `TRACKED` mode is currently set, by the same index. Kept
    /// per mode rather than as a `ScreenModes` so that a TUI which asked for
    /// `?1003` gets `?1003` back from `prelude` and not a weaker stand-in.
    on: [bool; TRACKED.len()],
    /// Everything between `ESC [` and the final byte of the CSI being read,
    /// the leading `?` included. Never longer than `CSI_MAX`.
    csi: Vec<u8>,
    /// The first `OSC_KEEP` bytes of the OSC string being read.
    osc: Vec<u8>,
    /// How long that string has actually run, counting what `osc` dropped.
    osc_len: usize,
    clipboard_read: bool,
    /// Private modes outside `TRACKED` that are not at their default: on,
    /// except for the two that start on (see `starts_on`), which are off.
    others: Vec<u16>,
    /// The kitty keyboard flags pushed and not yet popped (`CSI > … u`), for
    /// the normal and the alternate screen: a terminal keeps one stack each.
    keyboard: [Vec<u16>; 2],
    /// `CSI > 4 ; <n> m`, xterm's modifyOtherKeys, when it is not at 0.
    other_keys: Option<u16>,
    /// A scroll region narrower than the screen is set (`CSI … r`).
    region: bool,
    /// The cursor's shape was changed (`CSI … SP q`).
    cursor_shape: bool,
}

impl ModeScanner {
    /// Switches off every `TRACKED` mode, for a terminal that missed some of
    /// the stream and may hold any of them. `prelude` then sets the ones that
    /// are on. The alternate screen first: leaving it moves the cursor.
    pub(crate) const RESET: &'static str = "\x1b[?1049l\x1b[?47l\x1b[?1047l\x1b[?2004l\x1b[?1000l\
         \x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?1l";

    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feeds one read from the PTY. Sequences may be split across calls at any
    /// byte and are still recognised.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.step(byte);
        }
    }

    pub(crate) fn modes(&self) -> ScreenModes {
        ScreenModes {
            alt: ALT_SCREEN.iter().any(|&mode| self.is_on(mode)),
            bracketed_paste: self.is_on(2004),
            mouse: self.is_on(1000) || self.is_on(1002) || self.is_on(1003),
            mouse_sgr: self.is_on(1006),
            focus: self.is_on(1004),
            app_cursor: self.is_on(1),
        }
    }

    /// The escape sequences that put a freshly-opened terminal into the modes
    /// currently set, emitted before a snapshot's cell content.
    ///
    /// Only `h` (set) sequences appear. Every tracked mode is off in a terminal
    /// that has just opened, so a mode this scanner never saw set needs nothing
    /// said about it, and a mode that was set and then reset needs nothing
    /// either.
    pub(crate) fn prelude(&self) -> String {
        let mut out = String::new();
        for (mode, on) in TRACKED.iter().zip(self.on) {
            if on {
                out.push_str(&format!("\x1b[?{mode}h"));
            }
        }
        out
    }

    /// `prelude` for a terminal somebody types at, which adds the keyboard
    /// protocols the agent asked for: without them Shift+Enter is a plain
    /// Enter once more after `alc attach`. A page is not told, because its
    /// terminal implements neither.
    pub(crate) fn terminal_prelude(&self) -> String {
        let mut out = String::new();
        if let Some(level) = self.other_keys {
            out.push_str(&format!("\x1b[>4;{level}m"));
        }
        for flags in &self.keyboard[0] {
            out.push_str(&format!("\x1b[>{flags}u"));
        }
        out.push_str(&self.prelude());
        if self.modes().alt {
            for flags in &self.keyboard[1] {
                out.push_str(&format!("\x1b[>{flags}u"));
            }
        }
        out
    }

    /// Whether the agent has a keyboard protocol switched on.
    #[cfg(unix)]
    pub(crate) fn keyboard_changed(&self) -> bool {
        self.other_keys.is_some() || self.keyboard.iter().any(|pushed| !pushed.is_empty())
    }

    /// The sequences that put a terminal back the way it was before it was
    /// shown this stream, however abruptly the stream stopped.
    ///
    /// Only what was seen switched on is switched off. `?1049l` is why it
    /// matters: it also moves the cursor to where it was last saved, whether
    /// or not the alternate screen was in use, and a shell prompt then lands
    /// on top of the agent's last lines.
    pub(crate) fn undo(&self) -> String {
        let mut out = String::new();
        // A stream cut inside a string would swallow what follows it. One cut
        // inside a CSI is abandoned by the ESC that comes next.
        if matches!(
            self.state,
            State::Osc | State::OscEscape | State::Str | State::StrEscape
        ) {
            out.push_str("\x1b\\");
        }
        out.push_str("\x1b[m");
        if self.region {
            // Resetting the region also homes the cursor.
            out.push_str("\x1b7\x1b[r\x1b8");
        }
        if self.cursor_shape {
            out.push_str("\x1b[0 q");
        }
        for (&mode, on) in TRACKED.iter().zip(self.on) {
            if on && !ALT_SCREEN.contains(&mode) {
                out.push_str(&format!("\x1b[?{mode}l"));
            }
        }
        for &mode in &self.others {
            let back = if starts_on(mode) { 'h' } else { 'l' };
            out.push_str(&format!("\x1b[?{mode}{back}"));
        }
        let pop = |out: &mut String, pushed: &[u16]| {
            if !pushed.is_empty() {
                out.push_str(&format!("\x1b[<{}u", pushed.len()));
            }
        };
        if self.modes().alt {
            pop(&mut out, &self.keyboard[1]);
            for (&mode, on) in TRACKED.iter().zip(self.on) {
                if on && ALT_SCREEN.contains(&mode) {
                    out.push_str(&format!("\x1b[?{mode}l"));
                }
            }
        }
        pop(&mut out, &self.keyboard[0]);
        if self.other_keys.is_some() {
            out.push_str("\x1b[>4m");
        }
        out
    }

    /// True once the stream has asked to READ the clipboard (OSC 52 with a `?`
    /// payload). alc never answers one: the reply is injected into the agent's
    /// stdin, so a hostile file the agent merely printed could exfiltrate the
    /// viewer's clipboard into the model's context. The session surfaces this
    /// as a warning.
    pub(crate) fn saw_clipboard_read(&self) -> bool {
        self.clipboard_read
    }

    fn is_on(&self, mode: u16) -> bool {
        index_of(mode).is_some_and(|index| self.on[index])
    }

    fn step(&mut self, byte: u8) {
        match self.state {
            State::Ground => {
                if byte == ESC {
                    self.state = State::Escape;
                }
            }
            State::Escape => self.step_escape(byte),
            State::Csi => self.step_csi(byte),
            State::Osc => self.step_osc(byte),
            State::OscEscape => {
                if byte == b'\\' {
                    self.finish_osc();
                } else {
                    // The emitter abandoned the string. The byte is re-read as
                    // the one after an ESC, which is what recovers a
                    // `CSI ? … h` written straight after an unterminated OSC.
                    self.discard_osc();
                    self.step_escape(byte);
                }
            }
            State::Str => self.step_str(byte),
            State::StrEscape => {
                if byte == b'\\' {
                    self.discard_osc();
                } else {
                    self.discard_osc();
                    self.step_escape(byte);
                }
            }
        }
    }

    fn step_escape(&mut self, byte: u8) {
        match byte {
            b'[' => {
                self.csi.clear();
                self.state = State::Csi;
            }
            b']' => {
                self.osc.clear();
                self.osc_len = 0;
                self.state = State::Osc;
            }
            // DCS, SOS, PM and APC all carry an opaque payload terminated
            // by ST. Consumed without inspection; see `State::Str`.
            b'P' | b'X' | b'^' | b'_' => {
                self.osc.clear();
                self.osc_len = 0;
                self.state = State::Str;
            }
            // A second ESC restarts: the first one introduced nothing.
            ESC => self.state = State::Escape,
            // Two-byte sequences (`ESC 7`, `ESC =`, a stray ST) and every
            // other introducer alc does not track.
            _ => self.state = State::Ground,
        }
    }

    fn step_csi(&mut self, byte: u8) {
        match byte {
            // Intermediate (0x20-0x2f) and parameter (0x30-0x3f) bytes.
            0x20..=0x3f => {
                if self.csi.len() < CSI_MAX {
                    self.csi.push(byte);
                } else {
                    self.discard_csi();
                }
            }
            // A final byte ends the sequence whether or not alc cares about it.
            0x40..=0x7e => {
                self.finish_csi(byte);
                self.discard_csi();
            }
            ESC => self.state = State::Escape,
            // A C0 control or an 8-bit byte in the middle of a CSI: a real
            // terminal executes the control and reads on, but whatever this
            // was, it was not a mode change.
            _ => self.discard_csi(),
        }
    }

    /// Applies `CSI ? <params> h` (set) and `CSI ? <params> l` (reset). One
    /// sequence carries any number of `;`-separated modes, which is how a TUI
    /// turns on mouse reporting and its encoding in a single write.
    fn finish_csi(&mut self, final_byte: u8) {
        let enable = match final_byte {
            b'h' => true,
            b'l' => false,
            b'u' => return self.keyboard_flags(),
            b'm' => return self.other_keys(),
            // `CSI r` alone is the whole screen again. A private `CSI ? … r`
            // restores saved modes, which nothing alc launches uses.
            b'r' if !self.csi.starts_with(b"?") => {
                self.region = !self.csi.is_empty();
                return;
            }
            // `CSI <n> SP q`; 0 is the shape the user chose.
            b'q' if self.csi.ends_with(b" ") => {
                self.cursor_shape = !matches!(self.csi.as_slice(), b" " | b"0 ");
                return;
            }
            _ => return,
        };
        // Without the `?` this is an ANSI mode — `CSI 4 h` is insert mode —
        // which shares the numbers with the private set and means something
        // else entirely.
        let Some(params) = self.csi.strip_prefix(b"?") else {
            return;
        };
        for mode in params.split(|&byte| byte == b';').filter_map(parse_mode) {
            // `params` borrows `self.csi` across the whole loop, so this
            // touches `self.on` directly rather than through a `&mut self`
            // method the borrow checker would reject.
            if let Some(index) = index_of(mode) {
                self.on[index] = enable;
            } else {
                self.others.retain(|&other| other != mode);
                if enable != starts_on(mode) && self.others.len() < OTHERS_MAX {
                    self.others.push(mode);
                }
            }
            // A reset through any one of ?47/?1047/?1049 returns to the normal
            // screen whichever of them the program entered through, so the
            // whole group clears together. Treating them as three independent
            // flags would strand a late viewer on the alternate screen for the
            // rest of the session whenever a TUI enters with ?1049h and leaves
            // with ?47l.
            if !enable && ALT_SCREEN.contains(&mode) {
                for alt in ALT_SCREEN {
                    if let Some(index) = index_of(alt) {
                        self.on[index] = false;
                    }
                }
            }
        }
    }

    /// The kitty keyboard protocol: `CSI > <flags> u` pushes, `CSI < <n> u`
    /// pops, and `CSI = <flags> ; <how> u` changes the flags in use. `CSI ? u`
    /// only asks.
    fn keyboard_flags(&mut self) {
        let screen = usize::from(self.modes().alt);
        let stack = &mut self.keyboard[screen];
        let Some((&kind, params)) = self.csi.split_first() else {
            return;
        };
        let first = params
            .split(|&byte| byte == b';')
            .next()
            .and_then(parse_mode);
        match kind {
            b'>' if stack.len() < OTHERS_MAX => stack.push(first.unwrap_or(0)),
            b'<' => {
                let popped = usize::from(first.unwrap_or(1));
                stack.truncate(stack.len().saturating_sub(popped));
            }
            // Changed in place, so there may be nothing to pop. Counted as a
            // push: popping an empty stack also clears the flags.
            b'=' => {
                stack.pop();
                stack.extend(first.filter(|&flags| flags != 0));
            }
            _ => {}
        }
    }

    /// `CSI > 4 ; <n> m`. Without the `>` an `m` is a colour.
    fn other_keys(&mut self) {
        let Some(params) = self.csi.strip_prefix(b">") else {
            return;
        };
        let mut params = params.split(|&byte| byte == b';').map(parse_mode);
        if params.next() == Some(Some(4)) {
            self.other_keys = params.next().flatten().filter(|&level| level != 0);
        }
    }

    fn step_osc(&mut self, byte: u8) {
        match byte {
            BEL => self.finish_osc(),
            ESC => self.state = State::OscEscape,
            _ => {
                self.osc_len += 1;
                if self.osc_len > OSC_ABANDON {
                    self.discard_osc();
                } else if self.osc.len() < OSC_KEEP {
                    self.osc.push(byte);
                }
            }
        }
    }

    /// Consumes a DCS/SOS/PM/APC payload, sharing the OSC buffer's bound so
    /// an unterminated one cannot grow without limit either.
    fn step_str(&mut self, byte: u8) {
        match byte {
            BEL => self.discard_osc(),
            ESC => self.state = State::StrEscape,
            _ => {
                self.osc_len += 1;
                if self.osc_len > OSC_ABANDON {
                    self.discard_osc();
                }
            }
        }
    }

    fn finish_osc(&mut self) {
        if is_clipboard_read(&self.osc) {
            self.clipboard_read = true;
        }
        self.discard_osc();
    }

    /// Drops the OSC string in progress and returns to ground. Also the way a
    /// completed string is retired, so the buffer is empty for the next one.
    fn discard_osc(&mut self) {
        self.osc.clear();
        self.osc_len = 0;
        self.state = State::Ground;
    }

    fn discard_csi(&mut self) {
        self.csi.clear();
        self.state = State::Ground;
    }
}

fn index_of(mode: u16) -> Option<usize> {
    TRACKED.iter().position(|&tracked| tracked == mode)
}

/// The private modes a terminal has on from the start: line wrapping and the
/// cursor.
fn starts_on(mode: u16) -> bool {
    matches!(mode, 7 | 25)
}

/// A DEC private mode number, or `None` for an empty or non-numeric parameter.
/// Sub-parameters (`:`-separated) and colour arguments are not modes, so
/// failing to parse them is the outcome that is wanted.
fn parse_mode(param: &[u8]) -> Option<u16> {
    str::from_utf8(param).ok()?.parse().ok()
}

/// `OSC 52 ; <targets> ; <data>`: a `<data>` of `?` asks the terminal to send
/// its clipboard back, anything else is a write (base64, which cannot contain
/// a `?`). Truncation at `OSC_KEEP` can only lose a write's payload — a read
/// request is six bytes — so it never turns a write into a false positive.
fn is_clipboard_read(payload: &[u8]) -> bool {
    payload
        .strip_prefix(b"52;")
        .and_then(|rest| rest.split(|&byte| byte == b';').nth(1))
        == Some(b"?".as_slice())
}

/// Rewrites the colour parameters in `avt`'s dump into the semicolon form.
///
/// `avt::Vt::dump` writes an indexed or 24-bit colour with colons -
/// `38:5:174`, `38:2:215:119:87`. The colon form is ITU T.416's, where a
/// direct colour carries a colour-space id before its channels:
/// `38:2:<space>:R:G:B`. xterm.js follows the standard, so it read the dump's
/// red as the colour space, its green as red and its blue as green, and
/// filled blue with zero. Every 24-bit colour in a snapshot lost its blue:
/// a grey `153:153:153` came out `(153,153,0)`, and a page joining a Claude
/// Code session late saw its whole screen tinted yellow until the agent
/// redrew it. The semicolon form has one reading in every terminal.
///
/// Only an SGR's `38`/`48`/`58` colour groups are touched. Other
/// sub-parameters, such as the `4:3` curly underline, keep their colons -
/// the semicolon spelling of those means something else.
pub(crate) fn semicolon_colours(dump: &str) -> String {
    let bytes = dump.as_bytes();
    let mut out = String::with_capacity(dump.len());
    let mut copied = 0;
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] != ESC || bytes[index + 1] != b'[' {
            index += 1;
            continue;
        }
        let start = index + 2;
        let mut end = start;
        while end < bytes.len()
            && (bytes[end].is_ascii_digit() || bytes[end] == b';' || bytes[end] == b':')
        {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == b'm' && bytes[start..end].contains(&b':') {
            out.push_str(&dump[copied..start]);
            let params = &dump[start..end];
            let groups: Vec<String> = params
                .split(';')
                .map(|group| {
                    let mut parts = group.split(':');
                    let head = parts.next().unwrap_or_default();
                    let kind = parts.clone().next();
                    let colour = matches!(head, "38" | "48" | "58");
                    let plain = parts.clone().count();
                    if colour
                        && ((kind == Some("2") && plain == 4) || (kind == Some("5") && plain == 2))
                    {
                        group.replace(':', ";")
                    } else {
                        group.to_owned()
                    }
                })
                .collect();
            out.push_str(&groups.join(";"));
            copied = end;
        }
        index = end.max(index + 2);
    }
    out.push_str(&dump[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(bytes: &[u8]) -> ModeScanner {
        let mut scanner = ModeScanner::new();
        scanner.feed(bytes);
        scanner
    }

    /// What Claude Code 2.1.352 switches on in a terminal it knows, in the
    /// order it was recorded.
    const CLAUDE_CODE: &[u8] =
        b"\x1b7\x1b8\x1b[?25h\x1b[?2004h\x1b[?2031h\x1b[?1004h\x1b[<u\x1b[>5u\
        \x1b[>4;2m\x1b[?1049h\x1b[H\x1b[<u\x1b[>5u\x1b[>4;2m\x1b[?1000h\x1b[?1002h\x1b[?1003h\
        \x1b[?1006h\x1b[?25l\x1b[?2026h\x1b[H\x1b[?2026l\x1b[>0q\x1b[?u";

    /// Detaching leaves the agent running, so nothing but alc ends what it
    /// started: every mode, both keyboard protocols, and the flags pushed on
    /// the alternate screen before it is left.
    #[test]
    fn undo_ends_everything_a_running_agent_switched_on() {
        assert_eq!(
            scan(CLAUDE_CODE).undo(),
            "\x1b[m\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\
             \x1b[?2031l\x1b[?25h\x1b[<1u\x1b[?1049l\x1b[<1u\x1b[>4m"
        );
    }

    /// `?1049l` moves the cursor even when the alternate screen is not in
    /// use, so a terminal that was never on it must not be sent it.
    #[test]
    fn undo_says_nothing_about_what_was_never_switched_on() {
        assert_eq!(scan(b"").undo(), "\x1b[m");
        assert_eq!(
            scan(b"\x1b7plain \x1b[1;31mtext\x1b[m\r\n").undo(),
            "\x1b[m"
        );
        assert_eq!(scan(b"\x1b[?1049h\x1b[?1049l").undo(), "\x1b[m");
        assert_eq!(
            scan(b"\x1b[>5u\x1b[<u\x1b[>4;2m\x1b[>4;0m").undo(),
            "\x1b[m"
        );
        assert_eq!(scan(b"\x1b[?25l\x1b[?7l\x1b[?25h\x1b[?7h").undo(), "\x1b[m");
        assert_eq!(scan(b"\x1b[2;9r\x1b[r\x1b[5 q\x1b[0 q").undo(), "\x1b[m");
        // A question, an answer to one, and two colours that only look alike.
        assert_eq!(scan(b"\x1b[?u\x1b[?5u\x1b[4;2m\x1b[4m").undo(), "\x1b[m");
    }

    #[test]
    fn undo_leaves_nothing_to_undo_wherever_the_stream_stopped() {
        let mut stream = CLAUDE_CODE.to_vec();
        stream.extend_from_slice(
            b"\x1b[3;20r\x1b[5 q\x1b[?7l\x1b[=3;1u\x1b]0;a title\x07\x1bPq#0\x1b\\",
        );
        for end in 0..=stream.len() {
            let mut scanner = scan(&stream[..end]);
            let undo = scanner.undo();
            scanner.feed(undo.as_bytes());
            assert_eq!(scanner.undo(), "\x1b[m", "after {end} bytes: {undo:?}");
            assert_eq!(scanner.modes(), ScreenModes::default());
        }
    }

    /// A string the stream was cut inside would swallow the undo.
    #[test]
    fn undo_ends_a_string_the_stream_was_cut_inside() {
        for cut in [&b"\x1b]0;a tit"[..], b"\x1b]0;a\x1b", b"\x1bP1;2q#0"] {
            assert_eq!(scan(cut).undo(), "\x1b\\\x1b[m", "{cut:?}");
        }
        assert_eq!(scan(b"\x1b[?20").undo(), "\x1b[m");
    }

    #[test]
    fn a_stream_that_is_not_one_cannot_make_the_scanner_grow() {
        let mut scanner = ModeScanner::new();
        for mode in 3000..4000 {
            scanner.feed(format!("\x1b[?{mode}h\x1b[>1u").as_bytes());
        }
        assert_eq!(scanner.others.len(), OTHERS_MAX);
        assert_eq!(scanner.keyboard[0].len(), OTHERS_MAX);
    }

    #[test]
    fn a_terminal_is_told_the_keyboard_protocol_and_a_page_is_not() {
        let scanner = scan(CLAUDE_CODE);
        assert_eq!(
            scanner.terminal_prelude(),
            format!("\x1b[>4;2m\x1b[>5u{}\x1b[>5u", scanner.prelude())
        );
        assert!(!scanner.prelude().contains('u') && !scanner.prelude().contains('>'));
        // Told that, a second terminal has the same to undo as the first,
        // less the modes neither prelude replays.
        assert_eq!(
            scan(scanner.terminal_prelude().as_bytes()).undo(),
            scanner.undo().replace("\x1b[?2031l\x1b[?25h", "")
        );
    }

    #[test]
    fn the_reset_switches_off_every_tracked_mode() {
        for mode in TRACKED {
            let mut scanner = scan(format!("\x1b[?{mode}h").as_bytes());
            scanner.feed(ModeScanner::RESET.as_bytes());
            assert_eq!(scanner.prelude(), "", "?{mode}");
        }
        assert_eq!(scan(ModeScanner::RESET.as_bytes()).undo(), "\x1b[m");
    }

    #[test]
    fn a_fresh_scanner_reports_every_mode_off() {
        assert_eq!(ModeScanner::new().modes(), ScreenModes::default());
    }

    #[test]
    fn every_tracked_mode_is_set_by_its_own_sequence_and_cleared_by_the_reset() {
        for mode in TRACKED {
            let mut scanner = scan(format!("\x1b[?{mode}h").as_bytes());
            assert!(scanner.is_on(mode), "?{mode}h did not set the mode");
            scanner.feed(format!("\x1b[?{mode}l").as_bytes());
            assert!(!scanner.is_on(mode), "?{mode}l did not reset the mode");
        }
    }

    #[test]
    fn each_summary_field_reports_the_modes_that_feed_it() {
        assert!(scan(b"\x1b[?1049h").modes().alt);
        assert!(scan(b"\x1b[?47h").modes().alt);
        assert!(scan(b"\x1b[?1047h").modes().alt);
        assert!(scan(b"\x1b[?2004h").modes().bracketed_paste);
        assert!(scan(b"\x1b[?1000h").modes().mouse);
        assert!(scan(b"\x1b[?1002h").modes().mouse);
        assert!(scan(b"\x1b[?1003h").modes().mouse);
        assert!(scan(b"\x1b[?1006h").modes().mouse_sgr);
        assert!(scan(b"\x1b[?1004h").modes().focus);
        assert!(scan(b"\x1b[?1h").modes().app_cursor);
    }

    // The three alternate-screen modes reach one buffer between them, so a TUI
    // that enters through one door and leaves through another is still out.
    #[test]
    fn a_reset_through_any_alternate_screen_mode_leaves_the_alternate_screen() {
        for enter in ALT_SCREEN {
            for leave in ALT_SCREEN {
                let mut scanner = scan(format!("\x1b[?{enter}h").as_bytes());
                scanner.feed(format!("\x1b[?{leave}l").as_bytes());
                assert!(!scanner.modes().alt, "entered ?{enter}h, left ?{leave}l");
            }
        }
    }

    // How a TUI actually turns mouse tracking on: one write, several modes.
    #[test]
    fn one_csi_carrying_several_parameters_sets_all_of_them() {
        assert_eq!(
            scan(b"\x1b[?1000;1006;2004h").modes(),
            ScreenModes {
                bracketed_paste: true,
                mouse: true,
                mouse_sgr: true,
                ..ScreenModes::default()
            }
        );
    }

    #[test]
    fn one_csi_carrying_several_parameters_resets_all_of_them() {
        let mut scanner = scan(b"\x1b[?1000;1006;2004h");
        scanner.feed(b"\x1b[?1000;1006;2004l");
        assert_eq!(scanner.modes(), ScreenModes::default());
    }

    // The bug this type exists to avoid: a PTY read ends wherever the kernel
    // buffer did, including between the `?` and the `h`.
    #[test]
    fn a_csi_split_across_two_feeds_at_any_byte_is_still_recognised() {
        let sequence = b"\x1b[?2004h";
        for split in 1..sequence.len() {
            let mut scanner = ModeScanner::new();
            scanner.feed(&sequence[..split]);
            scanner.feed(&sequence[split..]);
            assert!(
                scanner.modes().bracketed_paste,
                "split after {split} byte(s)"
            );
        }
    }

    #[test]
    fn a_multi_parameter_csi_split_across_two_feeds_sets_every_mode_in_it() {
        let sequence = b"\x1b[?1002;1006h";
        for split in 1..sequence.len() {
            let mut scanner = ModeScanner::new();
            scanner.feed(&sequence[..split]);
            scanner.feed(&sequence[split..]);
            let modes = scanner.modes();
            assert!(
                modes.mouse && modes.mouse_sgr,
                "split after {split} byte(s)"
            );
        }
    }

    #[test]
    fn a_startup_burst_fed_one_byte_at_a_time_reaches_the_modes_it_asked_for() {
        let startup = b"\x1b[?1049h\x1b[?1h\x1b[2J\x1b[H\x1b[?2004h\x1b[?1002;1006h";
        let mut scanner = ModeScanner::new();
        for byte in startup {
            scanner.feed(&[*byte]);
        }
        assert_eq!(
            scanner.modes(),
            ScreenModes {
                alt: true,
                bracketed_paste: true,
                mouse: true,
                mouse_sgr: true,
                focus: false,
                app_cursor: true,
            }
        );
    }

    // `CSI 1 h` is an ANSI mode; only `CSI ? 1 h` is DECCKM.
    #[test]
    fn a_mode_without_the_private_marker_is_not_a_dec_private_mode() {
        assert!(!scan(b"\x1b[1h").modes().app_cursor);
    }

    // DECRQM asks whether the mode is set. It must not set it.
    #[test]
    fn a_private_sequence_ending_in_another_final_byte_sets_nothing() {
        assert!(!scan(b"\x1b[?2004$p").modes().bracketed_paste);
    }

    #[test]
    fn ordinary_output_and_untracked_sequences_leave_every_mode_alone() {
        let scanner = scan(b"\x1b[0;1;38;5;213mbuilding\x1b[m\r\n\x1b[2J\x1b]0;alc\x07$ ");
        assert_eq!(scanner.modes(), ScreenModes::default());
    }

    #[test]
    fn an_empty_parameter_is_skipped_without_disturbing_its_neighbours() {
        assert!(scan(b"\x1b[?;2004h").modes().bracketed_paste);
    }

    #[test]
    fn an_osc_52_read_request_raises_the_clipboard_flag() {
        assert!(scan(b"\x1b]52;c;?\x07").saw_clipboard_read());
    }

    #[test]
    fn an_osc_52_write_does_not_raise_the_clipboard_flag() {
        assert!(!scan(b"\x1b]52;c;aGVsbG8sIHdvcmxk\x07").saw_clipboard_read());
    }

    // ST rather than BEL is the other legal terminator, and the one xterm's
    // own documentation uses.
    #[test]
    fn an_osc_52_read_terminated_by_st_raises_the_clipboard_flag() {
        assert!(scan(b"\x1b]52;c;?\x1b\\").saw_clipboard_read());
    }

    #[test]
    fn an_osc_split_across_two_feeds_at_any_byte_is_still_recognised() {
        let sequence = b"\x1b]52;c;?\x07";
        for split in 1..sequence.len() {
            let mut scanner = ModeScanner::new();
            scanner.feed(&sequence[..split]);
            scanner.feed(&sequence[split..]);
            assert!(scanner.saw_clipboard_read(), "split after {split} byte(s)");
        }
    }

    // A title that never terminates must not turn the scanner into a slow
    // memory leak.
    #[test]
    fn an_unterminated_osc_does_not_grow_the_buffer_without_bound() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1b]0;");
        for _ in 0..64 {
            scanner.feed(&[b'x'; 4096]);
        }
        assert!(
            scanner.osc.len() <= OSC_KEEP,
            "kept {} bytes",
            scanner.osc.len()
        );
    }

    // ...nor leave it parked in the OSC state, deaf to every later mode.
    #[test]
    fn the_scanner_resynchronises_after_an_osc_that_is_never_terminated() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1b]0;");
        for _ in 0..64 {
            scanner.feed(&[b'x'; 4096]);
        }
        scanner.feed(b"\x1b[?2004h");
        assert!(scanner.modes().bracketed_paste);
    }

    // An emitter that starts an OSC and then writes something else without
    // terminating it must not swallow what follows.
    #[test]
    fn a_csi_written_straight_after_an_abandoned_osc_is_still_read() {
        assert!(scan(b"\x1b]0;title\x1b[?2004h").modes().bracketed_paste);
    }

    #[test]
    fn a_csi_longer_than_the_cap_is_abandoned_without_growing_the_buffer() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1b[?");
        scanner.feed(&[b'1'; CSI_MAX * 8]);
        assert!(
            scanner.csi.len() <= CSI_MAX,
            "kept {} bytes",
            scanner.csi.len()
        );
    }

    #[test]
    fn a_prelude_replayed_into_a_fresh_scanner_reaches_the_exact_same_modes() {
        let live = scan(b"\x1b[?1049h\x1b[?1h\x1b[?2004h\x1b[?1003;1006h\x1b[?1004h");
        let replayed = scan(live.prelude().as_bytes());
        assert_eq!(replayed.on, live.on);
    }

    // The summary flattens ?1003 to `mouse`; the prelude must not, or a viewer
    // joining an OpenCode session loses motion reporting.
    #[test]
    fn the_prelude_replays_the_mouse_mode_the_agent_actually_asked_for() {
        assert_eq!(
            scan(b"\x1b[?1003;1006h").prelude(),
            "\x1b[?1003h\x1b[?1006h"
        );
    }

    // ?1049h clears the screen it switches to, so it has to precede the
    // snapshot's cells, and therefore everything else in the prelude.
    #[test]
    fn the_prelude_enters_the_alternate_screen_before_anything_else() {
        let prelude = scan(b"\x1b[?2004h\x1b[?1049h").prelude();
        assert!(prelude.starts_with("\x1b[?1049h"), "{prelude:?}");
    }

    #[test]
    fn a_mode_that_was_set_and_reset_again_is_absent_from_the_prelude() {
        assert!(scan(b"\x1b[?2004h\x1b[?2004l").prelude().is_empty());
    }
}

#[cfg(test)]
mod string_payload_tests {
    use super::*;

    /// The scanner runs alongside `avt`, and what matters is that the two
    /// agree: a mode `avt` applied but the scanner missed would be dropped
    /// from a late joiner's snapshot, and one the scanner invented would be
    /// replayed onto a screen the agent never asked for. `avt`'s parser
    /// takes `(_, ESC) => Escape` from every state, so these tests pin the
    /// scanner to that reading rather than to a stricter one.
    #[test]
    fn a_string_payload_with_no_escape_cannot_set_a_mode() {
        // A kitty graphics command or a sixel image carries arbitrary bytes.
        // Without a string state these were scanned as ordinary output.
        for introducer in *b"PX^_" {
            let mut scanner = ModeScanner::new();
            let mut stream = vec![ESC, introducer];
            stream.extend_from_slice(b"Gf=100;[?1049h[?2004h");
            stream.extend_from_slice(&[ESC, b'\\']);
            scanner.feed(&stream);
            let modes = scanner.modes();
            assert!(
                !modes.alt && !modes.bracketed_paste,
                "ESC {} payload leaked",
                char::from(introducer)
            );
        }
    }

    /// Deliberately asserts the permissive reading, because it is `avt`'s.
    /// A terminal that consumed this would leave the scanner and the
    /// emulator holding different ideas of the screen.
    #[test]
    fn an_escape_inside_a_string_aborts_it_exactly_as_the_emulator_does() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1bPq\x1b[?1049h\x1b\\");
        assert!(scanner.modes().alt);
    }

    #[test]
    fn a_mode_after_a_terminated_string_is_applied_normally() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1bPq;;;\x1b\\\x1b[?2004h");
        assert!(scanner.modes().bracketed_paste);
    }

    #[test]
    fn a_string_split_across_feeds_is_still_consumed() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1b_Gf=100;dat");
        scanner.feed(b"a[?1049h mor");
        scanner.feed(b"e\x1b\\\x1b[?1h");
        assert!(!scanner.modes().alt, "the payload leaked through a split");
        assert!(scanner.modes().app_cursor, "the sequence after ST was lost");
    }

    #[test]
    fn an_unterminated_string_does_not_grow_without_bound() {
        let mut scanner = ModeScanner::new();
        scanner.feed(&[ESC, b'P']);
        scanner.feed(&vec![b'x'; OSC_ABANDON * 2]);
        assert!(scanner.osc.len() <= OSC_KEEP);
        // Abandoned, so the scanner is back in ground and usable again.
        scanner.feed(b"\x1b[?2004h");
        assert!(scanner.modes().bracketed_paste);
    }

    #[test]
    fn a_bel_terminated_string_also_ends() {
        let mut scanner = ModeScanner::new();
        scanner.feed(b"\x1b_Gf=100;payload\x07\x1b[?2004h");
        assert!(scanner.modes().bracketed_paste);
    }

    #[test]
    fn a_dumped_colour_is_rewritten_with_semicolons() {
        let dump = "\x1b[0m\x1b[38:2:153:153:153mgrey\x1b[48:5:16;1mx\x1b[4:3;38:5:174my";
        assert_eq!(
            semicolon_colours(dump),
            "\x1b[0m\x1b[38;2;153;153;153mgrey\x1b[48;5;16;1mx\x1b[4:3;38;5;174my"
        );
    }

    #[test]
    fn a_dump_with_no_colon_colour_is_left_alone() {
        let dump = "plain \x1b[1;31mred\x1b[0m \x1b[2J text";
        assert_eq!(semicolon_colours(dump), dump);
        // Already carrying a colour space: not the form avt writes, kept.
        let spaced = "\x1b[38:2::1:2:3m";
        assert_eq!(semicolon_colours(spaced), spaced);
        assert_eq!(semicolon_colours("café \x1b["), "café \x1b[");
    }
}
