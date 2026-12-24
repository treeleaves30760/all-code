//! The types the browser and the session server exchange.
//!
//! Two encodings share one WebSocket. Terminal output is BINARY with a
//! one-byte opcode and an 8-byte sequence number, because it is the only
//! high-volume traffic and JSON-escaping raw escape sequences would roughly
//! double it. Everything else is a JSON text frame, which stays readable in
//! a browser's network panel and costs nothing at control-message rates.
//!
//! The sequence number counts bytes ever written to the session, so a client
//! that reconnects can name exactly where it stopped. See `ring::SeqRing`
//! for what happens when that point has already been evicted.

use serde::{Deserialize, Serialize};

/// Incremental terminal output: `[0x01][u64 big-endian seq][raw bytes]`.
/// `seq` is the sequence AFTER these bytes, so a client stores it directly.
pub(crate) const OP_OUTPUT: u8 = 0x01;

/// A full screen restore: `[0x02][u64 big-endian seq][utf8]`. Sent instead
/// of a delta when the client's cursor is no longer in the buffer, and on a
/// first connection.
pub(crate) const OP_SNAPSHOT: u8 = 0x02;

/// Frames the browser sends. Every one is a JSON text frame; `Auth` must be
/// the first, and a connection that sends anything else first is closed
/// without a reply.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub(crate) enum ClientFrame {
    Auth {
        token: String,
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
        /// The last sequence this client saw, when reconnecting.
        #[serde(default)]
        since: Option<u64>,
        /// Take the session's size for this page (see `Resize`).
        #[serde(default)]
        take: bool,
    },
    /// Keystrokes, forwarded to the pty verbatim.
    Input {
        data: String,
    },
    /// A block of text the user composed outside the terminal. Wrapped in
    /// bracketed-paste markers when the agent has that mode on, so a
    /// multi-line prompt does not submit itself line by line.
    Paste {
        data: String,
        /// Press Enter after it, once the agent has taken the text
        /// (`Session::submit`): the page's send button. Not simply an `\r`
        /// at the end, which Codex takes for a line break in the paste.
        #[serde(default)]
        submit: bool,
    },
    Resize {
        cols: u16,
        rows: u16,
        /// Take the session's size for this page ("fit to this page"), from
        /// a terminal or another page. Without it a resize moves the grid
        /// only if this page already holds the size.
        #[serde(default)]
        take: bool,
    },
    /// Hand the session's size back to the terminal that last stated one.
    Release,
    Pong,
    /// On the list socket: compare the list now with what this page was last
    /// sent, and send it if they differ. The page's slow safety check; a
    /// session socket ignores it.
    List,
    /// Send this connection the whole screen now (an `OP_SNAPSHOT`), as a
    /// viewer that fell behind the hub's own queue is sent it. A page whose
    /// terminal cannot parse output as fast as it arrives asks for this
    /// rather than parse a backlog (`createFlow` in `web/core.js`). Only
    /// this connection is answered; the session and its other viewers see
    /// nothing. Either grade may ask. New after 3.2.0: an older hub rejects
    /// the unknown tag and ignores the frame.
    Screen,
}

/// JSON text frames the server sends. Terminal bytes go out as binary
/// instead; see `OP_OUTPUT`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub(crate) enum ServerFrame {
    /// Always the first frame after a successful auth. Boxed because the
    /// card dwarfs every other variant, and this enum is passed by value on
    /// every notice and every keepalive.
    Hello(Box<Hello>),
    Notice {
        level: NoticeLevel,
        message: String,
    },
    Exit {
        code: Option<i32>,
        signal: Option<String>,
    },
    /// The session's grid changed size. Sent ahead of the output drawn for
    /// it, so a page that frames the grid can resize before that output
    /// arrives.
    Size {
        cols: u16,
        rows: u16,
        /// Whether a page holds the session's size, so a page that had
        /// fitted it learns when a terminal took it back.
        fitted: bool,
        /// Which page holds it (the `viewer` its hello carried), so a page
        /// learns when another page took it.
        holder: Option<u64>,
    },
    /// The session's card changed while this viewer was attached: the model,
    /// effort or activity the agent reports, its name or its permission
    /// mode. Carries the whole card, as `hello` does, so a page replaces
    /// what it drew rather than merging fields it has to know the names of.
    ///
    /// New after 3.2.0. A page from 3.2.0 or before ignores a `t` it does
    /// not know (`onControl`'s default), and a newer page against an older
    /// hub simply never receives one and keeps its five-second poll, which
    /// now carries the same fields (`refresh` in `app.js`).
    Card {
        session: Box<SessionCard>,
        /// The session list's generation this change took (`listing`), so a
        /// page can tell a list frame built before it from one built after.
        /// Zero for a session no list watches.
        #[serde(rename = "gen")]
        generation: u64,
    },
    Ping,
}

/// The opening frame's payload.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Hello {
    pub session: SessionCard,
    pub grade: &'static str,
    pub seq: u64,
    /// This connection's own id, as `Size::holder` names it.
    pub viewer: u64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SessionState {
    Running,
    Exited,
}

/// What the agent's own CLI last reported about its turn. All three are
/// running sessions, even when the agent is waiting for someone to approve
/// a tool call. Only the terminal can tell us the process has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AgentActivity {
    Working,
    Idle,
    Blocked,
}

/// How a session ended. A signalled death and a plain `exit 1` are the same
/// byte in a process exit code, and a card that cannot tell them apart
/// reports a killed agent as a failing one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<String>,
}

/// One row on the session list, and the header above an attached terminal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionCard {
    pub id: String,
    pub name: String,
    pub agent: String,
    pub provider: String,
    pub provider_kind: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: String,
    /// The agent's own process id, so a session can be found from another
    /// terminal without hunting for it.
    pub pid: Option<u32>,
    pub state: SessionState,
    /// A missing report says nothing about whether the agent is idle.
    /// Leave it out altogether, as a hub from before agent hooks does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<AgentActivity>,
    pub exit: Option<ExitInfo>,
    pub cols: u16,
    pub rows: u16,
    pub viewers: usize,
    /// Seconds since the unix epoch. Rendered locally by the browser, which
    /// knows the viewer's timezone and alc does not.
    pub started_at: u64,
    /// True when the agent has no permission model at all, so a viewer can
    /// see that nothing is gating its tool calls. Pi is the case this
    /// exists for.
    pub unsandboxed: bool,
    pub permission: crate::remote::permission::PermState,
    /// The pairmux terminal the agent runs in, when the launch asked for one.
    ///
    /// On the card rather than kept in the hub because it is what a terminal
    /// needs in order to attach as its own pairmux client - which is the
    /// entire point of `--mux`, and something only the client can do for
    /// itself. It also lets `alc sessions` mark which sessions detach with
    /// pairmux's prefix rather than with alc's own key, before the user is
    /// inside one.
    ///
    /// The socket is a unix-domain socket in a 0700 directory of the user's
    /// own, so the browser it is also sent to can do nothing with it. A card
    /// from a hub older than protocol 2 carries `tmux` instead, which this
    /// build does not read: such a session is attached through the hub's
    /// relay, which works for either.
    #[serde(default)]
    pub mux: Option<crate::remote::mux::Mux>,
    /// A page holds this session's size rather than a terminal; a terminal
    /// takes it back when it is resized or attached.
    #[serde(default)]
    pub fitted: bool,
}

/// Encodes a binary output frame: opcode, sequence, then the payload.
pub(crate) fn encode_binary(opcode: u8, seq: u64, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(9 + payload.len());
    frame.push(opcode);
    frame.extend_from_slice(&seq.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// The sequence and payload of a frame `encode_binary` made.
pub(crate) fn decode_binary(frame: &[u8]) -> Option<(u64, &[u8])> {
    let (seq, payload) = frame.get(1..)?.split_first_chunk()?;
    Some((u64::from_be_bytes(*seq), payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_auth_frame_parses_without_the_optional_fields() {
        let frame: ClientFrame = serde_json::from_str(r#"{"t":"auth","token":"x"}"#).unwrap();
        match frame {
            ClientFrame::Auth {
                token,
                cols,
                rows,
                since,
                take,
            } => {
                assert_eq!(token, "x");
                assert_eq!((cols, rows), (0, 0));
                assert_eq!(since, None);
                assert!(!take);
            }
            other => panic!("expected auth, got {other:?}"),
        }
    }

    #[test]
    fn an_unknown_client_frame_is_rejected_rather_than_ignored() {
        // A typo in a control message must not silently do nothing.
        assert!(serde_json::from_str::<ClientFrame>(r#"{"t":"detonate"}"#).is_err());
    }

    #[test]
    fn a_server_frame_carries_its_tag() {
        let rendered = serde_json::to_string(&ServerFrame::Ping).unwrap();
        assert_eq!(rendered, r#"{"t":"ping"}"#);
    }

    #[test]
    fn a_card_frame_carries_the_whole_card_under_session() {
        let card = SessionCard {
            id: "claude-ABCDEFGHJK".to_owned(),
            name: "claude@work".to_owned(),
            agent: "claude".to_owned(),
            provider: "anthropic".to_owned(),
            provider_kind: "anthropic".to_owned(),
            model: Some("Opus 4.1".to_owned()),
            effort: Some("high".to_owned()),
            cwd: "/work".to_owned(),
            pid: Some(42),
            state: SessionState::Running,
            activity: None,
            exit: None,
            cols: 80,
            rows: 24,
            viewers: 1,
            started_at: 1,
            unsandboxed: false,
            permission: crate::remote::permission::PermState::unknown(),
            mux: None,
            fitted: false,
        };
        let rendered = serde_json::to_string(&ServerFrame::Card {
            session: Box::new(card),
            generation: 7,
        })
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(value["t"], "card");
        assert_eq!(value["gen"], 7);
        assert_eq!(value["session"]["id"], "claude-ABCDEFGHJK");
        assert_eq!(value["session"]["model"], "Opus 4.1");
        assert_eq!(value["session"]["effort"], "high");
        assert!(value["session"].get("activity").is_none());
        assert_eq!(value["session"]["permission"]["confidence"], "assumed");
        // The same shape as a hello's card, so one reader handles both.
        let back: SessionCard = serde_json::from_value(value["session"].clone()).unwrap();
        assert_eq!(back.name, "claude@work");
        assert_eq!(back.activity, None);
        // `t`, `session` and `gen`, nothing else.
        assert_eq!(value.as_object().unwrap().len(), 3, "{rendered}");
    }

    #[test]
    fn a_card_from_before_agent_hooks_can_carry_each_activity_and_drop_it_again() {
        let mut card: SessionCard = serde_json::from_str(
            r#"{
                "id":"claude-ABCDEFGHJK","name":"claude@work","agent":"claude",
                "provider":"anthropic","provider_kind":"anthropic","model":null,"effort":null,
                "cwd":"/work","pid":42,"state":"running","exit":null,"cols":80,"rows":24,
                "viewers":1,"started_at":1,"unsandboxed":false,
                "permission":{"rung":null,"native":null,"confidence":"assumed"},
                "mux":null,"fitted":false
            }"#,
        )
        .unwrap();
        assert_eq!(card.activity, None);
        for (activity, word) in [
            (AgentActivity::Working, "working"),
            (AgentActivity::Idle, "idle"),
            (AgentActivity::Blocked, "blocked"),
        ] {
            card.activity = Some(activity);
            let value = serde_json::to_value(&card).unwrap();
            assert_eq!(value["activity"], word);
            card = serde_json::from_value(value).unwrap();
            assert_eq!(card.activity, Some(activity));
            assert_eq!(card.state, SessionState::Running);
        }
        card.activity = None;
        assert!(
            serde_json::to_value(card)
                .unwrap()
                .get("activity")
                .is_none()
        );
    }

    #[test]
    fn the_list_sockets_check_is_a_client_frame() {
        let frame: ClientFrame = serde_json::from_str(r#"{"t":"list"}"#).unwrap();
        assert!(matches!(frame, ClientFrame::List));
    }

    #[test]
    fn a_page_can_ask_for_the_whole_screen() {
        let frame: ClientFrame = serde_json::from_str(r#"{"t":"screen"}"#).unwrap();
        assert!(matches!(frame, ClientFrame::Screen));
    }

    #[test]
    fn a_binary_frame_puts_the_sequence_in_network_order() {
        let frame = encode_binary(OP_OUTPUT, 0x0102_0304_0506_0708, b"hi");
        assert_eq!(frame[0], OP_OUTPUT);
        assert_eq!(&frame[1..9], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&frame[9..], b"hi");
    }

    #[test]
    fn a_binary_frame_reads_back() {
        let frame = encode_binary(OP_OUTPUT, 0x0102_0304_0506, b"text");
        assert_eq!(
            decode_binary(&frame),
            Some((0x0102_0304_0506, &b"text"[..]))
        );
        let empty = encode_binary(OP_SNAPSHOT, 7, b"");
        assert_eq!(decode_binary(&empty), Some((7, &b""[..])));
        assert_eq!(decode_binary(&empty[..8]), None);
        assert_eq!(decode_binary(b""), None);
    }
}
