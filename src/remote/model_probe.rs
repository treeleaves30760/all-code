//! Reading a running session's model back off its screen.
//!
//! The model a card shows is the one alc launched the agent with. Every
//! agent can change it afterwards - Claude Code's and Codex's `/model`, the
//! page's command-deck button that types `/model` - and alc is not told: the
//! agent talks to its provider directly, or through a bridge that is shared
//! between sessions and so cannot say which session a request came from
//! (see the note on `Session::observe_model`). What every agent does do is
//! say so on screen when the model changes, and this module reads that line.
//!
//! The same caveat as the permission probe (`permission::probe`) applies, and
//! for the same reason: an agent restyling its confirmation silently stops a
//! pattern matching. So a pattern only ever *reports*: nothing alc decides
//! depends on it, and a reading that never comes leaves the card at the last
//! model it knew, which is what it showed before this module existed.
//!
//! # Where the patterns come from
//!
//! alc's tests may not run a real agent. Each pattern was taken from the
//! agent's own installed build or, for Codex 0.171's status line and its
//! `Model changed to` line, from a live screen held by alc's hub; the
//! comment on each says which.
//! Claude Code's `Set model to` line has also been checked against the exact
//! text real `/model` runs recorded as the command's output in Claude Code's
//! own transcripts (`RECORDED` in the tests). That is the markdown the
//! screen is drawn from, not the drawn screen: whether a code span keeps
//! its backticks, which glyph prefixes the line, and where it wraps are
//! still unseen. The parsers accept the variants that matter (backticks or
//! none, a glyph prefix, a wrap at a word boundary) rather than assume one.
//!
//! A reply that quotes a confirmation mid-sentence is not read: the agent's
//! own line starts its row (`after_line_start`). One that starts a row with
//! the exact sentence cannot be told apart and is read.

use crate::config::Agent;

/// What a line on screen says the agent is now running on. `None` in a
/// field means the line did not say, not that the value is gone: Claude Code's
/// `/effort` names an effort and no model, and the model stays as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelReading {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// The reasoning-effort words Codex prints. Its lines put the effort after
/// the model with nothing around it, so only a word from this list is taken
/// for one. Claude Code's lines delimit theirs (`with … effort`, `Set effort
/// level to …:`), and there any single word is read: a closed list there
/// would have missed `ultracode`, a real value no list here had heard of.
const EFFORTS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
    "auto",
];

/// One kind of line, and how to read it.
struct Pattern {
    /// Text the line must contain before `parse` is asked. Case-sensitive:
    /// these are the agent's own words, and a looser match would pick up the
    /// same words in a reply.
    needle: &'static str,
    parse: fn(&str) -> Option<ModelReading>,
    /// Looked for only among the last this many non-blank rows: for a line
    /// the agent draws in its own footer, so a reply that happens to have
    /// its shape is not read.
    footer: Option<usize>,
}

/// Claude Code (checked against the strings in the 2026-12 native build, and
/// against `/model` output recorded in real transcripts - see the module note).
///
/// * `Set model to ${name}` followed by ` for this session only` or ` and
///   saved as your default for new sessions`, then optionally ` with ${effort}
///   effort` or ` · ${effort} effort ...`. The name is wrapped in a markdown
///   code span (`PA()` in the bundle), so it may or may not keep backticks
///   once drawn. A bare `Set model to ${name}` also exists, for a cloud
///   session's model; it has no terminator and is not read, because nothing
///   on the row says where its name ends.
/// * `Set effort level to ${effort}` then a `:` and a sentence.
const CLAUDE: &[Pattern] = &[
    Pattern {
        needle: "Set model to ",
        parse: claude_set_model,
        footer: None,
    },
    Pattern {
        needle: "Set effort level to ",
        parse: claude_set_effort,
        footer: None,
    },
];

/// Codex (checked against the strings in `codex.exe` 0.128.0).
///
/// * `Model changed to ` - the rest is formatted at run time and is not in
///   the binary as text, so `${model}` then an optional effort word is
///   assumed from the slash command's own wording ("choose what model and
///   reasoning effort to use"). A trailing ` for ${mode}` is dropped: the
///   binary carries ` for Pair Programming` beside it.
/// * The session header's `model: ${model} ${effort}  /model to change` row.
///   The binary has `/model to change` next to the effort words; the
///   `model:` label in front of it is the header's layout as Codex has drawn
///   it for many releases, and is the part not seen in this build.
///
/// Codex 0.171.0 (seen on a live screen through alc's own hub, 2026-12-05)
/// no longer draws that header: its welcome box names only the version and
/// the folder. What names the model from the start is the status line under
/// the input box, `GPT-6.2-Sol low fast · D:\…\project` - the model's
/// display name, the effort, a speed tier, then the folder, and after a
/// turn ` · ` and the thread's title. It is read only in the footer (the
/// last `CODEX_FOOTER` non-blank rows), only with a model-shaped first word
/// and a path after the first ` · ` (`codex_status`).
///
/// One model, one spelling: the status line says `GPT-6.2-Sol` where
/// `Model changed to` says `gpt-6.2-sol`, and Codex's own config says the
/// latter; likewise `GPT-6.1 Terra` and `gpt-6.1-terra` (both seen live
/// after a session-only `/model`, the status line updated with the
/// confirmation above it). Every Codex reading is lowercased, the words of
/// a display name joined with `-` (`codex_status`, `codex_name`), so the
/// card does not flip between the two as the screen changes.
const CODEX: &[Pattern] = &[
    Pattern {
        needle: "Model changed to ",
        parse: codex_changed,
        footer: None,
    },
    Pattern {
        needle: "/model to change",
        parse: codex_header,
        footer: None,
    },
    Pattern {
        needle: " · ",
        parse: codex_status,
        footer: Some(CODEX_FOOTER),
    },
];

/// How many of the last non-blank rows hold Codex's footer: the input box's
/// last row, the status line, and the hint row under it, with one to spare.
const CODEX_FOOTER: usize = 4;

/// The patterns for an agent. Empty for the agents nobody has found a line
/// for; their card keeps the launch model, as it always did.
fn patterns(agent: Agent) -> &'static [Pattern] {
    match agent {
        Agent::Claude => CLAUDE,
        Agent::Codex => CODEX,
        _ => &[],
    }
}

/// Whether there is anything to read for this agent at all, so a session
/// whose agent has no patterns never takes the screen's lock for them.
pub(crate) fn reads(agent: Agent) -> bool {
    !patterns(agent).is_empty()
}

/// The newest model line on `rows` - the bottom-most one that parses - and
/// the text it was read from.
///
/// The text is returned so the caller can tell a new line from the same one
/// read again: a confirmation stays on screen for as long as nothing pushes
/// it off, and must count once. A line whose name runs past the end of its
/// row is read together with the next row, joined at a space, since the
/// agents wrap at word boundaries.
pub(crate) fn read(agent: Agent, rows: &[String]) -> Option<(ModelReading, String)> {
    let patterns = patterns(agent);
    if patterns.is_empty() {
        return None;
    }
    // Where each footer begins: the index of the n-th non-blank row from
    // the bottom.
    let footer_from = |size: usize| {
        rows.iter()
            .enumerate()
            .rev()
            .filter(|(_, row)| !row.trim().is_empty())
            .nth(size.saturating_sub(1))
            .map_or(0, |(at, _)| at)
    };
    for (at, row) in rows.iter().enumerate().rev() {
        for pattern in patterns {
            if !row.contains(pattern.needle) {
                continue;
            }
            if pattern.footer.is_some_and(|size| at < footer_from(size)) {
                continue;
            }
            let line = row.trim().to_owned();
            if let Some(reading) = (pattern.parse)(&line) {
                return Some((reading, line));
            }
            if let Some(next) = rows.get(at + 1) {
                let joined = format!("{line} {}", next.trim());
                if let Some(reading) = (pattern.parse)(&joined) {
                    return Some((reading, joined));
                }
            }
        }
    }
    None
}

/// Strips what decoration a drawn name can carry: markdown backticks, and
/// Claude Code's `(default)` marker on the model a bare `/model` resets to.
fn clean_name(name: &str) -> Option<String> {
    let name = name.replace('`', "");
    let name = name.trim();
    let name = name.strip_suffix("(default)").unwrap_or(name).trim();
    // A model name is a short label. Anything long is a sentence the needle
    // happened to appear in.
    if name.is_empty() || name.chars().count() > 64 {
        return None;
    }
    Some(name.to_owned())
}

/// A word as it is drawn, without the code-span backticks or emphasis
/// around it, lowercased.
fn bare_word(word: &str) -> String {
    word.trim_matches(|c: char| c == '`' || c == '*' || c.is_ascii_punctuation())
        .to_lowercase()
}

/// An effort word from Codex's closed list (see `EFFORTS`).
fn effort_word(word: &str) -> Option<String> {
    let word = bare_word(word);
    EFFORTS.contains(&word.as_str()).then_some(word)
}

/// An effort word in a place that says it is one: any single short word of
/// letters, digits, `-` or `_`.
fn delimited_effort(word: &str) -> Option<String> {
    let word = bare_word(word);
    let valid = !word.is_empty()
        && word.len() <= 24
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then_some(word)
}

/// The effort in `with high effort` / `· high effort`: the word directly
/// before the word `effort`.
fn effort_before_effort(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .windows(2)
        .find(|pair| pair[1].trim_matches(|c: char| c.is_ascii_punctuation()) == "effort")
        .and_then(|pair| delimited_effort(pair[0]))
}

/// The text after `needle`, if `needle` starts the line: nothing in front of
/// it but blanks and the glyphs Claude Code draws before command output
/// (`⎿`, `●`). This is what tells the confirmation from a reply that quotes
/// it - `The docs say "Set model to …"` has words and a quote mark in front -
/// and from the prompt line echoing it back (`> Set model to …`). A reply
/// that puts the exact sentence at the very start of a line is still read;
/// nothing on the screen tells that one apart.
fn after_line_start<'a>(line: &'a str, needle: &str) -> Option<&'a str> {
    let (before, rest) = line.split_once(needle)?;
    let decoration = before
        .chars()
        .all(|c| !c.is_alphanumeric() && !matches!(c, '"' | '\'' | '`' | '>' | '“' | '‘' | '«'));
    decoration.then_some(rest)
}

fn claude_set_model(line: &str) -> Option<ModelReading> {
    let rest = after_line_start(line, "Set model to ")?;
    const ENDS: [&str; 2] = [" for this session only", " and saved as your default"];
    let cut = ENDS.iter().filter_map(|end| rest.find(end)).min()?;
    let model = clean_name(&rest[..cut])?;
    Some(ModelReading {
        model: Some(model),
        effort: effort_before_effort(&rest[cut..]),
    })
}

fn claude_set_effort(line: &str) -> Option<ModelReading> {
    let rest = after_line_start(line, "Set effort level to ")?;
    let word = rest
        .split(|c: char| c.is_whitespace() || c == ':')
        .find(|word| !word.is_empty())?;
    Some(ModelReading {
        model: None,
        effort: Some(delimited_effort(word)?),
    })
}

/// A Codex model slug: one word of the characters model ids are made of,
/// with a digit or a hyphen in it - every OpenAI slug has one (`o3`,
/// `gpt-5.1-codex`, `codex-mini-latest`), and an English word does not.
fn slug(word: &str) -> Option<String> {
    let word = word.trim_matches('`');
    let valid = !word.is_empty()
        && word.len() <= 64
        && word.chars().any(|c| c.is_ascii_digit() || c == '-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'));
    valid.then(|| word.to_owned())
}

/// `gpt-5.1-codex high`, as both Codex lines put it: a slug, then an effort
/// word if there is one. Anything else after the slug is left alone.
fn slug_and_effort(text: &str) -> Option<ModelReading> {
    let mut words = text.split_whitespace();
    let model = slug(words.next()?)?;
    Some(ModelReading {
        model: Some(model),
        effort: words.next().and_then(effort_word),
    })
}

/// A Codex reading with its model in the one spelling the card uses (see
/// the note on `CODEX`).
fn codex_name(reading: ModelReading) -> ModelReading {
    ModelReading {
        model: reading.model.map(|model| model.to_lowercase()),
        effort: reading.effort,
    }
}

fn codex_changed(line: &str) -> Option<ModelReading> {
    let (_, rest) = line.split_once("Model changed to ")?;
    let rest = rest.split(" for ").next().unwrap_or(rest);
    slug_and_effort(rest.trim_end_matches(['│', '|', ' '])).map(codex_name)
}

fn codex_header(line: &str) -> Option<ModelReading> {
    let (before, _) = line.split_once("/model to change")?;
    let (_, value) = before.rsplit_once("model:")?;
    slug_and_effort(value).map(codex_name)
}

/// Codex 0.171's status line: `GPT-6.2-Sol low fast · D:\…\project`, maybe
/// followed by ` · ` and a thread title. Nothing but blanks before the
/// model; after it at most two lowercase words (the effort, then the speed
/// tier) before the first ` · `; after that a path. A model without an
/// effort shows none, and a word that is not an effort is not taken for one.
fn codex_status(line: &str) -> Option<ModelReading> {
    let (head, rest) = line.split_once(" · ")?;
    let place = rest.split(" · ").next().unwrap_or(rest).trim();
    let is_path = place.starts_with('~') || place.contains('\\') || place.contains('/');
    if !is_path {
        return None;
    }
    let words: Vec<&str> = head.split_whitespace().collect();
    let first = slug(words.first()?)?;
    // A display name can go on in capitalised words (`GPT-6.1 Terra`, the
    // id `gpt-6.1-terra`); a capitalised effort word is not one of them.
    let named = 1 + words[1..].iter().take_while(|word| name_word(word)).count();
    if named > 3 {
        return None;
    }
    let after = &words[named..];
    let plain = |word: &&str| word.chars().all(|c| c.is_ascii_lowercase());
    if after.len() > 2 || !after.iter().all(plain) {
        return None;
    }
    let mut model = first;
    for word in &words[1..named] {
        model.push('-');
        model.push_str(word);
    }
    Some(codex_name(ModelReading {
        model: Some(model),
        effort: after.first().and_then(|word| effort_word(word)),
    }))
}

/// A further word of a Codex display name: a capital, then lowercase
/// letters or digits, and not an effort word (`Low`).
fn name_word(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && effort_word(word).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_owned()).collect()
    }

    fn reading(model: Option<&str>, effort: Option<&str>) -> ModelReading {
        ModelReading {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        }
    }

    fn model_of(agent: Agent, lines: &[&str]) -> Option<ModelReading> {
        read(agent, &rows(lines)).map(|(reading, _)| reading)
    }

    #[test]
    fn claude_set_model_for_this_session() {
        assert_eq!(
            model_of(
                Agent::Claude,
                &[
                    "> /model opus",
                    "  ⎿  Set model to Opus 4.1 for this session only",
                    ""
                ]
            ),
            Some(reading(Some("Opus 4.1"), None))
        );
    }

    #[test]
    fn claude_set_model_keeps_or_loses_its_backticks() {
        assert_eq!(
            model_of(
                Agent::Claude,
                &["⎿ Set model to `claude-sonnet-4-5` and saved as your default for new sessions"]
            ),
            Some(reading(Some("claude-sonnet-4-5"), None))
        );
    }

    #[test]
    fn claude_set_model_drops_the_default_marker_and_reads_an_effort() {
        assert_eq!(
            model_of(
                Agent::Claude,
                &["Set model to Opus 4.7 (default) for this session only with high effort"]
            ),
            Some(reading(Some("Opus 4.7"), Some("high")))
        );
        assert_eq!(
            model_of(
                Agent::Claude,
                &[
                    "Set model to `Sonnet` and saved as your default for new sessions · `low` effort for this session only"
                ]
            ),
            Some(reading(Some("Sonnet"), Some("low")))
        );
    }

    #[test]
    fn claude_set_model_wrapped_at_a_word_is_read_across_the_two_rows() {
        let lines = [
            "  ⎿  Set model to Opus 4.1",
            "     for this session only",
            "",
        ];
        assert_eq!(
            model_of(Agent::Claude, &lines),
            Some(reading(Some("Opus 4.1"), None))
        );
    }

    #[test]
    fn claude_set_model_without_a_terminator_is_not_read() {
        // The cloud-session form: nothing says where the name ends.
        assert_eq!(
            model_of(Agent::Claude, &["Set model to Opus", "some other line"]),
            None
        );
    }

    #[test]
    fn claude_set_effort_names_only_the_effort() {
        assert_eq!(
            model_of(
                Agent::Claude,
                &["⎿  Set effort level to high: deeper reasoning, slower replies"]
            ),
            Some(reading(None, Some("high")))
        );
        // Delimited, so not held to a list: `ultracode` is a real value.
        assert_eq!(
            model_of(Agent::Claude, &["Set effort level to `ultracode`: all out"]),
            Some(reading(None, Some("ultracode")))
        );
        assert_eq!(
            model_of(
                Agent::Claude,
                &["Try typing Set effort level to high: it will not work"]
            ),
            None
        );
    }

    #[test]
    fn the_bottom_most_line_wins() {
        let lines = [
            "⎿  Set model to Opus 4.1 for this session only",
            "some reply",
            "⎿  Set model to Sonnet 4.5 for this session only",
            "",
        ];
        assert_eq!(
            read(Agent::Claude, &rows(&lines)),
            Some((
                reading(Some("Sonnet 4.5"), None),
                "⎿  Set model to Sonnet 4.5 for this session only".to_owned()
            ))
        );
    }

    #[test]
    fn codex_model_changed_with_and_without_an_effort() {
        assert_eq!(
            model_of(Agent::Codex, &["• Model changed to gpt-5.1-codex high"]),
            Some(reading(Some("gpt-5.1-codex"), Some("high")))
        );
        assert_eq!(
            model_of(Agent::Codex, &["• Model changed to o3"]),
            Some(reading(Some("o3"), None))
        );
        assert_eq!(
            model_of(
                Agent::Codex,
                &["• Model changed to gpt-5.5 medium for Pair Programming"]
            ),
            Some(reading(Some("gpt-5.5"), Some("medium")))
        );
    }

    #[test]
    fn codex_session_header() {
        let lines = [
            "╭──────────────────────────────────────────────╮",
            "│ >_ OpenAI Codex (v0.128.0)                   │",
            "│                                              │",
            "│ model:     gpt-5.1-codex-max xhigh   /model to change │",
            "│ directory: ~/src/alc                         │",
            "╰──────────────────────────────────────────────╯",
        ];
        assert_eq!(
            model_of(Agent::Codex, &lines),
            Some(reading(Some("gpt-5.1-codex-max"), Some("xhigh")))
        );
    }

    /// Codex 0.171.0's start-up screen, 120x30, as alc's hub held it on
    /// 2026-12-05 (`-c model_reasoning_effort="low"`, config model
    /// `gpt-6.2-sol`): no header row, the model only in the status line.
    const CODEX_171_START: &[&str] = &[
        "╭─╮",
        "│ ✨ Update available! 0.171.0 -> 0.174.0 │",
        "│ See https://github.com/openai/codex for installation options. │",
        "│ │",
        "│ See full release notes: │",
        "│ https://github.com/openai/codex/releases/latest │",
        "╰─╯",
        "",
        "",
        "  >_ OpenAI Codex (v0.171.0)",
        "     D:\\Github\\all-code-program\\alc-codex-test",
        "",
        "  To get started, describe a task or try one of these commands:",
        "",
        "  /init - create an AGENTS.md file with instructions for Codex",
        "  /status - show current session configuration",
        "  /permissions - choose what Codex is allowed to do",
        "  /model - choose what model and reasoning effort to use",
        "  /review - review any changes and find issues",
        "",
        "",
        "",
        "",
        "",
        "",
        "",
        "› Ask Codex to do anything",
        "",
        "  GPT-6.2-Sol low fast · D:\\Github\\all-code-program\\alc-codex-test",
        "  ← for agents · ? for shortcuts ⚠ 1 warning · f2 to view",
    ];

    #[test]
    fn codex_171_start_up_names_the_model_in_its_status_line() {
        assert_eq!(
            model_of(Agent::Codex, CODEX_171_START),
            Some(reading(Some("gpt-6.2-sol"), Some("low")))
        );
    }

    #[test]
    fn codex_171_status_line_after_a_turn_carries_the_thread_title() {
        let lines = [
            "› Reply with the single word ALPHA",
            "",
            "• ALPHA",
            "",
            "› Ask Codex to do anything",
            "",
            "  GPT-6.2-Sol low fast · D:\\Github\\all-code-program\\alc-codex-test · Reply with ALPHA",
            "  ← for agents · ? for shortcuts ⚠ 1 warning · f2 to view",
        ];
        assert_eq!(
            model_of(Agent::Codex, &lines),
            Some(reading(Some("gpt-6.2-sol"), Some("low")))
        );
        // A Unix home, no speed tier, no effort.
        assert_eq!(
            model_of(Agent::Codex, &["› hi", "", "  gpt-6-mini · ~/src/alc", ""]),
            Some(reading(Some("gpt-6-mini"), None))
        );
        assert_eq!(
            model_of(Agent::Codex, &["› hi", "  GPT-6.2-Sol fast · /home/me/alc"]),
            Some(reading(Some("gpt-6.2-sol"), None))
        );
    }

    /// After `/model`: the confirmation names the id, the status line the
    /// display name. Both read as one spelling, so the card does not flip.
    #[test]
    fn codex_171_change_and_status_line_agree_on_one_spelling() {
        let changed = ["• Model changed to gpt-6.1-sol low for this session only"];
        let both = [
            "• Model changed to gpt-6.1-sol low for this session only",
            "",
            "› Ask Codex to do anything",
            "",
            "  GPT-6.1-Sol low fast · D:\\work\\alc",
            "  ← for agents · ? for shortcuts",
        ];
        let want = Some(reading(Some("gpt-6.1-sol"), Some("low")));
        assert_eq!(model_of(Agent::Codex, &changed), want);
        assert_eq!(model_of(Agent::Codex, &both), want);
        assert_eq!(
            model_of(Agent::Codex, &["• Model changed to GPT-5.5 high"]),
            Some(reading(Some("gpt-5.5"), Some("high")))
        );
        // Seen live: a display name with a space in it.
        let terra = [
            "• Model changed to gpt-6.1-terra low for this session only",
            "",
            "› Ask Codex to do anything",
            "",
            "  GPT-6.1 Terra low fast · D:\\Github\\all-code-program\\alc-codex-test · Reply with ALPHA",
            "  ← for agents · ? for shortcuts ⚠ 1 warning · f2 to view",
        ];
        assert_eq!(
            model_of(Agent::Codex, &terra),
            Some(reading(Some("gpt-6.1-terra"), Some("low")))
        );
        assert_eq!(
            model_of(Agent::Codex, &terra[2..]),
            Some(reading(Some("gpt-6.1-terra"), Some("low")))
        );
    }

    /// The status line's shape elsewhere on the screen - a reply, a quoted
    /// line, a list - is not a reading, nor is the hint row under it.
    #[test]
    fn codex_status_shapes_outside_the_footer_or_off_shape_are_not_read() {
        let reply_above = [
            "• The footer reads like this:",
            "  GPT-6.2-Sol low fast · D:\\elsewhere",
            "",
            "  and more",
            "  text",
            "  here",
            "› Ask Codex to do anything",
            "  ← for agents · ? for shortcuts",
        ];
        assert_eq!(model_of(Agent::Codex, &reply_above), None);
        for line in [
            "  ← for agents · ? for shortcuts ⚠ 1 warning · f2 to view",
            "  GPT-6.2-Sol low fast · not a path",
            "  Use GPT-6.2-Sol low · D:\\work",
            "  GPT-6.2-Sol is the best model · D:\\work",
            "  GPT-6.2-Sol Low Fast · D:\\work",
            "  - gpt-6.2-sol · ~/notes",
        ] {
            assert_eq!(model_of(Agent::Codex, &["› hi", line]), None, "{line:?}");
        }
        // Claude Code has no status-line pattern.
        assert_eq!(
            model_of(Agent::Claude, &["  GPT-6.2-Sol low fast · D:\\work"]),
            None
        );
    }

    #[test]
    fn a_later_change_beats_the_header_above_it() {
        let lines = [
            "│ model:     gpt-5.1-codex medium   /model to change │",
            "",
            "• Model changed to gpt-5.5 low",
        ];
        assert_eq!(
            model_of(Agent::Codex, &lines),
            Some(reading(Some("gpt-5.5"), Some("low")))
        );
    }

    #[test]
    fn prose_that_mentions_a_model_is_not_a_reading() {
        // Lower-case, as a reply would put it, and a sentence too long to
        // be a name.
        assert_eq!(
            model_of(Agent::Claude, &["you can set model to opus with /model"]),
            None
        );
        let sentence = format!("Set model to {} for this session only", "word ".repeat(30));
        assert_eq!(model_of(Agent::Claude, &[sentence.as_str()]), None);
        assert_eq!(
            model_of(Agent::Codex, &["Model changed to the one you asked for"]),
            None
        );
    }

    /// Lines Claude Code recorded as `/model`'s output in real transcripts,
    /// with what each must read as. Recorded in markdown form; the screen
    /// draws code spans, probably without their backticks, so each is also
    /// checked with the backticks taken out.
    const RECORDED: &[(&str, &str, Option<&str>)] = &[
        (
            "Set model to `Opus 5.5` and saved as your default for new sessions",
            "Opus 5.5",
            None,
        ),
        (
            "Set model to `Opus 5.5` and saved as your default for new sessions with `medium` effort",
            "Opus 5.5",
            Some("medium"),
        ),
        (
            "Set model to `Fable 5.1` and saved as your default for new sessions with `max` effort",
            "Fable 5.1",
            Some("max"),
        ),
        (
            "Set model to `Opus 5 (1M context)` and saved as your default for new sessions with `max` effort",
            "Opus 5 (1M context)",
            Some("max"),
        ),
        (
            "Set model to `Opus 5 (1M context)` and saved as your default for new sessions with `ultracode` effort (ultracode applies to this sess",
            "Opus 5 (1M context)",
            Some("ultracode"),
        ),
        (
            "Set model to Sonnet 4.5 for this session only",
            "Sonnet 4.5",
            None,
        ),
        (
            "Set model to GPT-6-Astra and saved as your default for new sessions",
            "GPT-6-Astra",
            None,
        ),
        (
            "Set model to `GPT-5.6-Sol` and saved as your default for new sessions",
            "GPT-5.6-Sol",
            None,
        ),
    ];

    #[test]
    fn recorded_claude_model_lines_read_with_and_without_backticks() {
        for (line, model, effort) in RECORDED {
            for drawn in [line.to_string(), line.replace('`', "")] {
                for screen in [drawn.clone(), format!("  ⎿  {drawn}")] {
                    assert_eq!(
                        model_of(Agent::Claude, &[screen.as_str(), ""]),
                        Some(reading(Some(model), *effort)),
                        "{screen:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_reply_quoting_the_confirmation_mid_sentence_is_not_a_reading() {
        for quoted in [
            "The docs say \"Set model to X for this session only\" when you switch.",
            "  ⎿  Claude prints `Set model to Opus 5.5 and saved as your default for new sessions`",
            "  > Set model to Opus 5.5 for this session only",
        ] {
            assert_eq!(model_of(Agent::Claude, &[quoted]), None, "{quoted:?}");
        }
    }

    #[test]
    fn an_agent_without_patterns_reads_nothing() {
        assert!(!reads(Agent::Goose));
        assert_eq!(
            model_of(Agent::Goose, &["Model changed to gpt-5 high"]),
            None
        );
        assert!(reads(Agent::Claude) && reads(Agent::Codex));
    }
}
