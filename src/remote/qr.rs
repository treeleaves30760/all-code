//! The page link as a QR code in the terminal, so a phone's camera opens it.
//!
//! Typing an 80-character link with a 43-character token into a phone is the
//! step that made "drive it from your phone" a chore. A code fixes that, but
//! only for a link the phone can actually reach: a `127.0.0.1` link scanned
//! from a phone opens the phone's own loopback, so it gets a sentence saying
//! so instead of a code that looks like it should work.
//!
//! Every decision here is a pure function of the link and a [`Terminal`]
//! value, so the rules - nothing extra when piped, nothing for loopback,
//! nothing that would wrap - are asserted in tests rather than looked at.

use std::env;
use std::io::IsTerminal;

use qrcodegen::{QrCode, QrCodeEcc};

/// Light modules around the code. The specification asks for four; two is
/// what phone cameras read without trouble off a screen, and it keeps a
/// typical link's code at 41 columns rather than 45.
const QUIET: i32 = 2;

/// Columns the code is indented by, to sit under the `  open  ` line.
const INDENT: usize = 2;

/// What the terminal on stdout can take, measured once by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Terminal {
    /// Whether stdout is a terminal at all. A pipe gets the plain text it
    /// always got, byte for byte: scripts read these commands.
    pub tty: bool,
    /// Its width, when it could be asked.
    pub columns: Option<u16>,
    /// Whether it draws Unicode block characters and ANSI colours. A legacy
    /// Windows console without virtual-terminal processing does neither.
    pub can_draw: bool,
}

impl Terminal {
    pub(crate) fn detect() -> Self {
        let tty = std::io::stdout().is_terminal();
        Self {
            tty,
            // A pty nobody sized reports zero columns, which is "unknown"
            // rather than "too narrow for anything".
            columns: tty
                .then(|| crossterm::terminal::size().ok().map(|(cols, _)| cols))
                .flatten()
                .filter(|cols| *cols > 0),
            can_draw: tty && can_draw(),
        }
    }
}

/// Whether block characters and colours will come out as drawn.
///
/// The colours are not decoration here: the code is painted black on white
/// explicitly, because a terminal's own foreground and background swap places
/// between light and dark themes and an inverted code is one some cameras
/// will not read. So a terminal that cannot take colour gets no code.
fn can_draw() -> bool {
    if env::var_os("ALC_ASCII").is_some() || env::var("TERM").is_ok_and(|term| term == "dumb") {
        return false;
    }
    #[cfg(windows)]
    {
        // Rust writes to the console through the wide API, so the code page
        // does not matter; whether escape sequences are honoured does.
        crossterm::ansi_support::supports_ansi()
    }
    #[cfg(not(windows))]
    {
        ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
            .is_none_or(|value| {
                let value = value.to_ascii_lowercase();
                value.contains("utf-8") || value.contains("utf8")
            })
    }
}

/// Whether a link can be opened from another device at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// `127.0.0.1`, `localhost` or `[::1]`: this machine only.
    Loopback,
    /// A LAN address or a tunnel's hostname.
    Network,
}

/// Reads the host out of a page link. Anything unreadable counts as
/// loopback, which is the answer that prints no code.
pub(crate) fn reach(url: &str) -> Reach {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or("");
    let authority = rest.split(['/', '#', '?']).next().unwrap_or("");
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host.to_ascii_lowercase();
    let loopback = host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback() || address.is_unspecified());
    if loopback {
        Reach::Loopback
    } else {
        Reach::Network
    }
}

/// What to print under a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Show {
    /// Nothing: stdout is not a terminal.
    Nothing,
    /// A phone cannot open this link; say so and how to get one it can.
    Loopback,
    /// The code, as lines ready to print (colours included).
    Code(Vec<String>),
    /// The code would wrap; it needs this many columns.
    TooNarrow { needs: usize },
    /// The terminal cannot draw it.
    CannotDraw,
}

/// Decides what goes under `url` on `terminal`.
pub(crate) fn plan(url: &str, terminal: &Terminal) -> Show {
    if !terminal.tty {
        return Show::Nothing;
    }
    if reach(url) == Reach::Loopback {
        return Show::Loopback;
    }
    if !terminal.can_draw {
        return Show::CannotDraw;
    }
    let Some(lines) = half_blocks(url) else {
        // Longer than any link alc prints; a code nobody can scan is worse
        // than none.
        return Show::CannotDraw;
    };
    let needs = lines.first().map_or(0, |line| line.chars().count()) + INDENT;
    match terminal.columns {
        Some(columns) if usize::from(columns) < needs => Show::TooNarrow { needs },
        _ => Show::Code(paint(&lines)),
    }
}

/// The code for `text`, two module rows to a line, as plain characters.
///
/// Read with the convention that `█`, `▀` and `▄` are the dark parts: the
/// caller paints the line black on white, so the glyph's ink is a dark
/// module whatever the terminal's own theme is.
pub(crate) fn half_blocks(text: &str) -> Option<Vec<String>> {
    // `encode_text` raises the error correction as far as it goes without a
    // larger code, so Low is a floor rather than a choice.
    let code = QrCode::encode_text(text, QrCodeEcc::Low).ok()?;
    let size = code.size();
    let dark = |x: i32, y: i32| code.get_module(x, y);
    let mut lines = Vec::new();
    let mut y = -QUIET;
    while y < size + QUIET {
        let mut line = String::new();
        for x in -QUIET..size + QUIET {
            // `get_module` is false outside the symbol, which is the quiet zone.
            line.push(match (dark(x, y), dark(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        lines.push(line);
        y += 2;
    }
    Some(lines)
}

/// Black on bright white, reset at the end of each line so a terminal that
/// is resized mid-print does not carry the colours into the next prompt.
fn paint(lines: &[String]) -> Vec<String> {
    let indent = " ".repeat(INDENT);
    lines
        .iter()
        .map(|line| format!("{indent}\x1b[30;107m{line}\x1b[0m"))
        .collect()
}

/// The two lines that stand in for a code under a loopback link.
pub(crate) const LOOPBACK_NOTE: [&str; 2] = [
    "this link is loopback-only, so a phone cannot open it (no QR code).",
    "for a phone: `alc remote tunnel tailscale`, `alc remote tunnel cloudflare`, or a hub started with `--bind-lan`",
];

/// Prints what [`plan`] decided, indented under the link line.
pub(crate) fn print(show: &Show) {
    match show {
        Show::Nothing => {}
        Show::Loopback => {
            for line in LOOPBACK_NOTE {
                println!("  {line}");
            }
        }
        Show::Code(lines) => {
            for line in lines {
                println!("{line}");
            }
        }
        Show::TooNarrow { needs } => {
            println!(
                "  (the QR code needs {needs} columns; widen the terminal and run `alc remote qr`)"
            );
        }
        Show::CannotDraw => {
            println!("  (this terminal cannot draw a QR code; open the link above by hand)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAN: &str = "http://192.168.1.42:8787/#k=Qm9vdHN0cmFwLXRva2VuLWZvci10ZXN0cy1vbmx5LWFiYw";
    const TUNNEL: &str = "https://quiet-river-blue-lamp.trycloudflare.com/#k=Qm9vdHN0cmFwLXRva2VuLWZvci10ZXN0cy1vbmx5LWFiYw";

    fn terminal(columns: u16) -> Terminal {
        Terminal {
            tty: true,
            columns: Some(columns),
            can_draw: true,
        }
    }

    #[test]
    fn loopback_links_are_told_apart_from_reachable_ones() {
        for url in [
            "http://127.0.0.1:8787/#k=x",
            "http://localhost:8787/#k=x",
            "http://[::1]:8787/#k=x",
            "http://127.4.5.6:9/#k=x",
            "http://0.0.0.0:8787/#k=x",
            "not a url",
        ] {
            assert_eq!(reach(url), Reach::Loopback, "{url}");
        }
        for url in [
            LAN,
            TUNNEL,
            "https://box.tail1a2b.ts.net/#k=x",
            "http://[fd00::1]:8787/#k=x",
            // A name that merely starts like loopback is not loopback.
            "https://localhost-tunnel.example/#k=x",
        ] {
            assert_eq!(reach(url), Reach::Network, "{url}");
        }
    }

    /// A pipe gets exactly what it got before: no code, no note, not even
    /// for a link a phone could open.
    #[test]
    fn nothing_is_added_when_stdout_is_not_a_terminal() {
        let piped = Terminal {
            tty: false,
            columns: None,
            can_draw: false,
        };
        assert_eq!(plan(LAN, &piped), Show::Nothing);
        assert_eq!(plan("http://127.0.0.1:8787/#k=x", &piped), Show::Nothing);
    }

    #[test]
    fn a_loopback_link_gets_the_explanation_and_never_a_code() {
        assert_eq!(
            plan("http://127.0.0.1:8787/#k=x", &terminal(200)),
            Show::Loopback
        );
        assert!(LOOPBACK_NOTE.join(" ").contains("phone cannot open it"));
        assert!(LOOPBACK_NOTE.join(" ").contains("alc remote tunnel"));
    }

    #[test]
    fn a_reachable_link_fits_in_about_forty_columns() {
        let Show::Code(lines) = plan(LAN, &terminal(80)) else {
            panic!("expected a code");
        };
        let raw = half_blocks(LAN).unwrap();
        let width = raw[0].chars().count();
        assert!(width <= 45, "{width} columns");
        // Half-blocks: two module rows to a line.
        assert_eq!(raw.len(), width.div_ceil(2));
        assert!(lines.iter().all(|line| line.ends_with("\x1b[0m")));
    }

    #[test]
    fn a_narrow_terminal_is_told_the_width_instead_of_getting_a_wrapped_code() {
        let needs = half_blocks(TUNNEL).unwrap()[0].chars().count() + INDENT;
        let narrow = u16::try_from(needs - 1).unwrap();
        assert_eq!(plan(TUNNEL, &terminal(narrow)), Show::TooNarrow { needs });
        assert!(matches!(plan(TUNNEL, &terminal(narrow + 1)), Show::Code(_)));
    }

    #[test]
    fn a_terminal_that_cannot_draw_gets_no_code() {
        let legacy = Terminal {
            tty: true,
            columns: Some(120),
            can_draw: false,
        };
        assert_eq!(plan(LAN, &legacy), Show::CannotDraw);
    }

    /// The drawing is read back into modules and compared with the encoder's
    /// own, so a swapped glyph or an off-by-one row cannot pass for a code.
    #[test]
    fn the_drawing_is_exactly_the_code_for_the_link() {
        let code = QrCode::encode_text(TUNNEL, QrCodeEcc::Low).unwrap();
        let lines = half_blocks(TUNNEL).unwrap();
        for (row, line) in lines.iter().enumerate() {
            for (column, glyph) in line.chars().enumerate() {
                let x = column as i32 - QUIET;
                let y = row as i32 * 2 - QUIET;
                let (top, bottom) = match glyph {
                    '█' => (true, true),
                    '▀' => (true, false),
                    '▄' => (false, true),
                    ' ' => (false, false),
                    other => panic!("unexpected glyph {other:?}"),
                };
                assert_eq!(top, code.get_module(x, y), "({x}, {y})");
                assert_eq!(bottom, code.get_module(x, y + 1), "({x}, {}", y + 1);
            }
        }
    }

    /// The code carries the link and nothing else - the same tokened URL
    /// the text line shows.
    #[test]
    fn the_code_encodes_the_same_link_the_text_shows() {
        let from_link = half_blocks(LAN).unwrap();
        let reference = QrCode::encode_text(LAN, QrCodeEcc::Low).unwrap();
        assert_eq!(
            from_link[0].chars().count(),
            (reference.size() + 2 * QUIET) as usize
        );
        assert_ne!(half_blocks(LAN), half_blocks(&format!("{LAN}x")));
    }
}
