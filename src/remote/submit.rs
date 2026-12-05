//! Sending a composed prompt *and* submitting it: the page's send button.
//!
//! # Why the Enter waits
//!
//! A prompt goes to the agent as one paste (`Session::paste`), and the Enter
//! that submits it must not arrive with it. Codex reads a burst of input that
//! ends in Enter as pasted text with a newline in it: on Windows it gets the
//! paste as key events through ConPTY, buffers characters that arrive close
//! together, and turns an Enter inside that burst into a line break. Measured
//! against Codex 0.171.0 through a plain hub session: text and Enter written
//! back to back leave the text in Codex's input line with an empty line under
//! it, and nothing is submitted; Codex draws the text about 100 ms after it
//! arrives, once its burst ends, and an Enter written the moment that echo is
//! seen submits. Claude Code and the other agents take an Enter at any time,
//! so waiting costs them a little latency and nothing else.
//!
//! So the Enter is written once the agent has shown it took the text:
//!
//! * **The echo.** The end of the text appears on the screen once more than
//!   it did before the text went in, and then the output pauses for
//!   `ECHO_SETTLE`. This is the fast path, and what Codex and Claude Code
//!   take for an ordinary prompt.
//! * **Quiet.** An agent that draws a long paste as a placeholder (Codex's
//!   and Claude Code's `[Pasted Content …]`), or redraws so that the count
//!   does not move, still prints something; once it has printed and then
//!   paused for `QUIET`, the agent is done with the text. `QUIET` is longer
//!   than the gap Codex leaves between its first reaction (a cursor move,
//!   1-2 ms after the text) and its echo (95-110 ms measured), so the gap is
//!   never taken for the pause. The pause is counted only from the agent's
//!   own output, never from alc's write: an agent slow to read its input (a
//!   loaded machine) would otherwise get the Enter right behind the text.
//! * **At most `MOST`** after the text went in, the Enter goes anyway: an
//!   agent that is busy redraws a spinner for as long as it works and is
//!   never quiet, one that prints nothing at all for a paste never shows a
//!   signal, and a send the user asked for must not hang on either.
//!
//! The Enter is never written without the text having been delivered first:
//! on a `--mux` session that means after its `pairmux send` returned.

use std::time::{Duration, Instant};

/// The pause after the echo before Enter. Codex's own drawing of the text
/// comes in a few chunks within a couple of milliseconds; this waits those
/// out with room to spare.
pub(crate) const ECHO_SETTLE: Duration = Duration::from_millis(30);

/// The pause in output, counted from the text going in or from its last
/// output since, that says the agent has taken the text without an echo
/// this could recognise.
pub(crate) const QUIET: Duration = Duration::from_millis(150);

/// The longest the Enter waits after the text went in.
pub(crate) const MOST: Duration = Duration::from_secs(1);

/// How many characters of the text's end are looked for on screen. Long
/// enough not to be found by chance, short enough to fit on one row of the
/// narrowest screen alc allows.
const NEEDLE_CHARS: usize = 16;

/// What the agent has shown since the text went in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seen {
    /// When the text was delivered.
    pub written: Instant,
    /// The last output since then, if any.
    pub last_output: Option<Instant>,
    /// Whether the screen shows the text's echo.
    pub echoed: bool,
}

/// When to write the Enter: `None` for now, or the time to look again.
pub(crate) fn enter_due(seen: Seen, now: Instant) -> Option<Instant> {
    let most = seen.written + MOST;
    // Nothing printed yet: the agent may not even have read the text (a
    // loaded machine, a starved process), and a pause counted from our own
    // write would put the Enter right behind the text when it does.
    let Some(last) = seen.last_output else {
        return (now < most).then_some(most);
    };
    let last = last.max(seen.written);
    let mut due = (last + QUIET).min(most);
    if seen.echoed {
        due = due.min(last + ECHO_SETTLE);
    }
    (now < due).then_some(due)
}

/// The text the page sends, as it is pasted: without the line breaks at its
/// end, which would put an empty line under the prompt before the Enter.
pub(crate) fn trimmed(text: &str) -> &str {
    text.trim_end_matches(['\r', '\n'])
}

/// The end of `text` to look for on screen, with all whitespace taken out
/// (the agent wraps and indents it), or `None` when there is too little to
/// be told apart from what is already there.
pub(crate) fn needle(text: &str) -> Option<String> {
    let tail: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    if tail.len() < 4 {
        return None;
    }
    let from = tail.len().saturating_sub(NEEDLE_CHARS);
    Some(tail[from..].iter().collect())
}

/// How many times `needle` is on `rows`, whitespace ignored, rows joined so
/// that a wrapped line is found across the wrap.
pub(crate) fn count(rows: &[String], needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let joined: String = rows
        .iter()
        .flat_map(|row| row.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    joined.matches(needle).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(at: Instant, millis: u64) -> Instant {
        at + Duration::from_millis(millis)
    }

    #[test]
    fn with_no_output_the_enter_waits_for_the_agent_or_the_bound() {
        // A quiet terminal after alc's own write is not a sign the agent
        // took the text: it may not have read it yet.
        let t = Instant::now();
        let seen = Seen {
            written: t,
            last_output: None,
            echoed: false,
        };
        assert_eq!(enter_due(seen, ms(t, 150)), Some(ms(t, 1000)));
        assert_eq!(enter_due(seen, ms(t, 1000)), None);
        // Its first output starts the pause.
        let read = Seen {
            last_output: Some(ms(t, 400)),
            ..seen
        };
        assert_eq!(enter_due(read, ms(t, 401)), Some(ms(t, 550)));
    }

    /// What Codex 0.171 does: a cursor move at once, nothing for about
    /// 100 ms while it holds the burst, then the text. The gap must not be
    /// taken for the agent being done.
    #[test]
    fn codex_s_gap_before_its_echo_is_not_taken_for_quiet() {
        let t = Instant::now();
        let mut seen = Seen {
            written: t,
            last_output: Some(ms(t, 1)),
            echoed: false,
        };
        assert!(enter_due(seen, ms(t, 100)).is_some());
        // The echo at 110 ms: Enter 30 ms after the output pauses.
        seen.last_output = Some(ms(t, 110));
        seen.echoed = true;
        assert_eq!(enter_due(seen, ms(t, 111)), Some(ms(t, 140)));
        assert_eq!(enter_due(seen, ms(t, 140)), None);
    }

    #[test]
    fn output_that_never_stops_gets_its_enter_at_the_bound() {
        let t = Instant::now();
        let seen = Seen {
            written: t,
            last_output: Some(ms(t, 990)),
            echoed: false,
        };
        assert_eq!(enter_due(seen, ms(t, 995)), Some(ms(t, 1000)));
        assert_eq!(enter_due(seen, ms(t, 1000)), None);
        // Echoed or not, never later than the bound.
        let echoed = Seen {
            echoed: true,
            last_output: Some(ms(t, 999)),
            ..seen
        };
        assert_eq!(enter_due(echoed, ms(t, 999)), Some(ms(t, 1000)));
    }

    #[test]
    fn output_from_before_the_text_counts_from_the_text() {
        let t = Instant::now();
        let seen = Seen {
            written: ms(t, 500),
            last_output: Some(t),
            echoed: true,
        };
        assert_eq!(enter_due(seen, ms(t, 500)), Some(ms(t, 530)));
    }

    #[test]
    fn the_needle_is_the_end_of_the_text_without_whitespace() {
        assert_eq!(
            needle("Reply with the single word ALPHA").as_deref(),
            Some("esinglewordALPHA")
        );
        assert_eq!(needle("hi").as_deref(), None);
        assert_eq!(needle("a b c d").as_deref(), Some("abcd"));
        assert_eq!(needle("多語言的提示詞").as_deref(), Some("多語言的提示詞"));
    }

    #[test]
    fn the_echo_is_counted_across_a_wrap_and_indentation() {
        let rows: Vec<String> = ["› Reply with the single", "  word ALPHA", "", "• ALPHA"]
            .iter()
            .map(|row| (*row).to_owned())
            .collect();
        let needle = needle("Reply with the single word ALPHA").unwrap();
        assert_eq!(count(&rows, &needle), 1);
        assert_eq!(count(&rows, ""), 0);
    }

    #[test]
    fn only_line_breaks_at_the_end_are_trimmed() {
        assert_eq!(trimmed("one\ntwo\r\n\n"), "one\ntwo");
        assert_eq!(trimmed("  spaced  "), "  spaced  ");
        assert_eq!(trimmed("\n"), "");
    }
}
