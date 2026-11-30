//! Upstream Responses events rendered as the Anthropic event stream, and the
//! fold that turns the same frames into one non-streaming message.

use std::collections::BTreeMap;

use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{
    ContentBlock, ContentDelta, MessageDelta, MessagesEvent, MessagesResponse, MessagesUsage,
};
use crate::bridge::BridgeError;
use crate::bridge::upstream::{self, OutputItem, UpstreamEvent, Usage};

// ---------------------------------------------------------------------------
// Upstream stream -> Anthropic stream
// ---------------------------------------------------------------------------

/// One block Anthropic has open, keyed by the upstream `output_index` that
/// feeds it.
///
/// Two indices exist and they are not the same number: upstream's
/// `output_index` counts its own items including the reasoning ones a client
/// never sees, and Anthropic's `index` counts only the blocks that were
/// emitted. Keying the map on the first and storing the second is what keeps
/// them from being confused.
enum OpenBlock {
    Text {
        index: u32,
    },
    /// A reasoning item shown as a `thinking` block (Antigravity only).
    Thinking {
        index: u32,
    },
    Tool {
        index: u32,
        arguments: String,
        emitted: bool,
    },
}

impl OpenBlock {
    fn index(&self) -> u32 {
        match self {
            Self::Text { index } | Self::Thinking { index } | Self::Tool { index, .. } => *index,
        }
    }
}

/// The state one `/v1/messages` turn accumulates while its upstream stream
/// runs.
///
/// Both response modes drive this: streaming writes each frame out as it comes,
/// non-streaming folds the same frames into one message. Sharing it is what
/// stops the two from disagreeing about, say, whether a tool call ended the
/// turn.
pub(crate) struct Turn {
    message_id: String,
    model: String,
    estimated_input_tokens: u64,
    started: bool,
    finished: bool,
    /// Anthropic's next block index. Only ever counts blocks actually emitted.
    next_index: u32,
    blocks: BTreeMap<u32, OpenBlock>,
    saw_tool_use: bool,
    /// Whether reasoning is shown as `thinking` blocks. Codex's reasoning is
    /// encrypted state no client can read, so only Antigravity turns it on.
    thinking: bool,
    /// Who served the turn, as its refusals name it.
    vendor: &'static str,
}

impl Turn {
    pub(crate) fn new(message_id: String, model: String, estimated_input_tokens: u64) -> Self {
        Self {
            message_id,
            model,
            estimated_input_tokens,
            started: false,
            finished: false,
            next_index: 0,
            blocks: BTreeMap::new(),
            saw_tool_use: false,
            thinking: false,
            vendor: "chatgpt.com",
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    /// Translates one upstream event into the Anthropic frames it produces.
    ///
    /// A list, because the mapping is not one-to-one in either direction: the
    /// first event of a stream also drags `message_start` out in front of
    /// itself, `response.completed` produces two frames, and
    /// `codex.response.metadata` produces none.
    ///
    /// The captured pairing is the specification:
    /// `output_item.added(function_call)` -> `content_block_start(tool_use)`
    /// with `input: {}` and `id` set to the **call_id**;
    /// `function_call_arguments.delta` -> `content_block_delta(input_json_delta)`
    /// carrying the delta verbatim; `output_item.done` -> `content_block_stop`;
    /// `response.completed` -> `message_delta` with `stop_reason: "tool_use"`
    /// and the upstream usage, then `message_stop`.
    pub(crate) fn accept(
        &mut self,
        event: &UpstreamEvent,
    ) -> Result<Vec<MessagesEvent>, BridgeError> {
        let mut out = Vec::new();
        if self.finished {
            return Ok(out);
        }
        match event {
            UpstreamEvent::RateLimits(limits) => {
                if limits.is_terminal() {
                    return Err(BridgeError::new(
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limit_error",
                        "the ChatGPT plan's Codex quota is exhausted and the account has no \
                         credits left; the window resets on its own, or `alc` can be pointed \
                         at another provider",
                    ));
                }
                self.ping(&mut out);
            }
            // Nothing a client can render, but a turn that thinks for a minute
            // before its first token still has to look alive.
            UpstreamEvent::Created { .. } | UpstreamEvent::InProgress { .. } => {
                self.ping(&mut out);
            }
            UpstreamEvent::OutputItemAdded { output_index, item } => {
                self.item_added(*output_index, item, &mut out);
            }
            UpstreamEvent::OutputTextDelta {
                output_index,
                delta,
                ..
            } => self.text_delta(*output_index, delta, &mut out),
            UpstreamEvent::FunctionCallArgumentsDelta {
                output_index,
                delta,
                ..
            } => self.tool_delta(*output_index, delta, &mut out),
            // The arguments are already downstream as deltas; this event only
            // matters when they were not, so it seeds and emits nothing.
            UpstreamEvent::FunctionCallArgumentsDone {
                output_index,
                arguments,
                ..
            } => self.tool_arguments(*output_index, arguments),
            UpstreamEvent::OutputItemDone { output_index, item } => {
                self.item_done(*output_index, item, &mut out);
            }
            UpstreamEvent::Completed { response } => {
                self.finish(response.usage, false, &mut out);
            }
            UpstreamEvent::Incomplete { response } => {
                self.finish(response.usage, true, &mut out);
            }
            UpstreamEvent::Failed { response } => {
                return Err(BridgeError::upstream(
                    StatusCode::BAD_GATEWAY,
                    format!(
                        "{} failed the turn: {}",
                        self.vendor,
                        detail(response.error.as_ref())
                    ),
                ));
            }
            UpstreamEvent::Error { error } => {
                return Err(BridgeError::upstream(
                    StatusCode::BAD_GATEWAY,
                    format!("{} returned an error: {}", self.vendor, detail(Some(error))),
                ));
            }
            UpstreamEvent::ReasoningSummaryTextDelta {
                output_index,
                delta,
                ..
            } if self.thinking => {
                self.thinking_delta(*output_index, delta, &mut out);
            }
            // Text-part boundaries, telemetry, replayed headers, and whatever
            // upstream adds next. A new event type must never fail a turn.
            _ => {}
        }
        Ok(out)
    }

    /// The frames that close a turn which failed after it had already begun.
    ///
    /// Once `message_start` is on the wire the status code is spent, so the
    /// only honest way left to name the cause is an Anthropic `error` frame.
    pub(crate) fn fail(&mut self, error: &BridgeError) -> Vec<MessagesEvent> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        self.close_blocks(&mut out);
        self.start(&mut out);
        out.push(MessagesEvent::Error {
            error: json!({"type": error.kind, "message": error.message}),
        });
        self.finished = true;
        out
    }

    /// Closes a turn whose stream ended without a terminal event.
    ///
    /// The socket dropping mid-turn is not success, but the content already
    /// delivered is real, so it is ended as a turn rather than discarded.
    pub(crate) fn close(&mut self) -> Vec<MessagesEvent> {
        let mut out = Vec::new();
        if !self.finished {
            self.finish(None, false, &mut out);
        }
        out
    }

    fn start(&mut self, out: &mut Vec<MessagesEvent>) {
        if self.started {
            return;
        }
        self.started = true;
        out.push(MessagesEvent::MessageStart {
            message: MessagesResponse {
                id: self.message_id.clone(),
                kind: "message",
                role: "assistant",
                model: self.model.clone(),
                content: Vec::new(),
                stop_reason: None,
                stop_sequence: None,
                usage: MessagesUsage::estimate(self.estimated_input_tokens),
            },
        });
    }

    fn ping(&mut self, out: &mut Vec<MessagesEvent>) {
        self.start(out);
        out.push(MessagesEvent::Ping);
    }

    fn open_text(&mut self, output_index: u32, out: &mut Vec<MessagesEvent>) -> u32 {
        let index = self.next_index;
        self.next_index += 1;
        self.blocks.insert(output_index, OpenBlock::Text { index });
        self.start(out);
        out.push(MessagesEvent::ContentBlockStart {
            index,
            content_block: ContentBlock::Text {
                text: String::new(),
            },
        });
        index
    }

    fn item_added(&mut self, output_index: u32, item: &OutputItem, out: &mut Vec<MessagesEvent>) {
        match item {
            OutputItem::Message { .. } => {
                self.open_text(output_index, out);
            }
            OutputItem::FunctionCall { call_id, name, .. } => {
                let index = self.next_index;
                self.next_index += 1;
                self.saw_tool_use = true;
                self.blocks.insert(
                    output_index,
                    OpenBlock::Tool {
                        index,
                        arguments: String::new(),
                        emitted: false,
                    },
                );
                self.start(out);
                out.push(MessagesEvent::ContentBlockStart {
                    index,
                    content_block: ContentBlock::ToolUse {
                        // `call_id`, never the item's `id`: this is the string
                        // the client will send back as `tool_use_id`, and the
                        // one upstream matches the result against.
                        id: call_id.clone(),
                        name: name.clone(),
                        input: json!({}),
                    },
                });
            }
            // Reasoning items carry encrypted state for a replay this bridge
            // does not do, and `Other` is whatever upstream added last week.
            OutputItem::Reasoning { .. } | OutputItem::Other => {}
        }
    }

    fn text_delta(&mut self, output_index: u32, delta: &str, out: &mut Vec<MessagesEvent>) {
        if delta.is_empty() {
            return;
        }
        // Upstream has been observed to start streaming text without an
        // `output_item.added` in front of it; opening the block here costs
        // nothing and losing the first sentence is not recoverable.
        let index = match self.blocks.get(&output_index) {
            Some(block) => block.index(),
            None => self.open_text(output_index, out),
        };
        out.push(MessagesEvent::ContentBlockDelta {
            index,
            delta: ContentDelta::Text {
                text: delta.to_owned(),
            },
        });
    }

    fn thinking_delta(&mut self, output_index: u32, delta: &str, out: &mut Vec<MessagesEvent>) {
        if delta.is_empty() {
            return;
        }
        let index = match self.blocks.get(&output_index) {
            Some(OpenBlock::Thinking { index }) => *index,
            Some(_) => return,
            None => {
                let index = self.next_index;
                self.next_index += 1;
                self.blocks
                    .insert(output_index, OpenBlock::Thinking { index });
                self.start(out);
                out.push(MessagesEvent::ContentBlockStart {
                    index,
                    content_block: ContentBlock::Thinking {
                        thinking: String::new(),
                        signature: Some(String::new()),
                    },
                });
                index
            }
        };
        out.push(MessagesEvent::ContentBlockDelta {
            index,
            delta: ContentDelta::Thinking {
                thinking: delta.to_owned(),
            },
        });
    }

    fn tool_delta(&mut self, output_index: u32, delta: &str, out: &mut Vec<MessagesEvent>) {
        if delta.is_empty() {
            return;
        }
        let Some(OpenBlock::Tool {
            index,
            arguments,
            emitted,
        }) = self.blocks.get_mut(&output_index)
        else {
            return;
        };
        arguments.push_str(delta);
        *emitted = true;
        out.push(MessagesEvent::ContentBlockDelta {
            index: *index,
            delta: ContentDelta::InputJson {
                partial_json: delta.to_owned(),
            },
        });
    }

    fn tool_arguments(&mut self, output_index: u32, complete: &str) {
        let Some(OpenBlock::Tool { arguments, .. }) = self.blocks.get_mut(&output_index) else {
            return;
        };
        if arguments.is_empty() {
            *arguments = complete.to_owned();
        }
    }

    fn item_done(&mut self, output_index: u32, item: &OutputItem, out: &mut Vec<MessagesEvent>) {
        let Some(block) = self.blocks.remove(&output_index) else {
            return;
        };
        match block {
            OpenBlock::Text { index } => out.push(MessagesEvent::ContentBlockStop { index }),
            OpenBlock::Thinking { index } => {
                if let OutputItem::Reasoning {
                    encrypted_content: Some(signature),
                    ..
                } = item
                    && !signature.is_empty()
                {
                    out.push(MessagesEvent::ContentBlockDelta {
                        index,
                        delta: ContentDelta::Signature {
                            signature: signature.clone(),
                        },
                    });
                }
                out.push(MessagesEvent::ContentBlockStop { index });
            }
            OpenBlock::Tool {
                index,
                mut arguments,
                emitted,
            } => {
                // A tool call whose arguments never streamed still has them on
                // the finished item. Without this the client sees a `tool_use`
                // block with `input: {}` and calls the tool with nothing.
                if !emitted {
                    if let OutputItem::FunctionCall {
                        arguments: complete,
                        ..
                    } = item
                        && !complete.is_empty()
                    {
                        arguments = complete.clone();
                    }
                    if !arguments.is_empty() {
                        out.push(MessagesEvent::ContentBlockDelta {
                            index,
                            delta: ContentDelta::InputJson {
                                partial_json: arguments,
                            },
                        });
                    }
                }
                out.push(MessagesEvent::ContentBlockStop { index });
            }
        }
    }

    fn close_blocks(&mut self, out: &mut Vec<MessagesEvent>) {
        // Ascending index order: a client tracking open blocks closes them in
        // the order it opened them.
        let mut open: Vec<u32> = std::mem::take(&mut self.blocks)
            .into_values()
            .map(|block| block.index())
            .collect();
        open.sort_unstable();
        for index in open {
            out.push(MessagesEvent::ContentBlockStop { index });
        }
    }

    fn finish(&mut self, usage: Option<Usage>, incomplete: bool, out: &mut Vec<MessagesEvent>) {
        self.close_blocks(out);
        self.start(out);
        let stop_reason = if incomplete {
            "max_tokens"
        } else if self.saw_tool_use {
            "tool_use"
        } else {
            "end_turn"
        };
        out.push(MessagesEvent::MessageDelta {
            delta: MessageDelta {
                stop_reason: Some(stop_reason.to_owned()),
                stop_sequence: None,
            },
            usage: usage.map(MessagesUsage::from).unwrap_or_default(),
        });
        out.push(MessagesEvent::MessageStop);
        self.finished = true;
    }
}

/// The human-readable half of an upstream error object.
///
/// Acceptance criterion 5 lives here: an unknown model comes back as
/// `{"detail": "..."}`, and relaying that sentence is the difference between a
/// user fixing their model name and a user filing a bug. The digging is
/// [`upstream::error_message`]'s, because a mid-stream `error` frame spells its
/// reason the same four ways a refused POST does and there is no reason for
/// this surface to know a fifth.
fn detail(error: Option<&Value>) -> String {
    error
        .filter(|error| !error.is_null())
        .and_then(|error| serde_json::to_vec(error).ok())
        .and_then(|body| upstream::error_message(&body))
        .unwrap_or_else(|| "no reason given".to_owned())
}

/// Folds a finished turn's frames into the single message a non-streaming
/// client asked for.
///
/// Built from the stream rather than beside it so the two modes cannot drift:
/// whatever a streaming client sees block-by-block is exactly what a
/// non-streaming one gets in one piece.
pub(super) fn collect(events: Vec<MessagesEvent>) -> Result<MessagesResponse, BridgeError> {
    let mut message: Option<MessagesResponse> = None;
    let mut partial_json: BTreeMap<u32, String> = BTreeMap::new();

    for event in events {
        match event {
            MessagesEvent::MessageStart { message: start } => message = Some(start),
            MessagesEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                if let Some(message) = message.as_mut() {
                    // Indices are handed out in order, so an out-of-order one
                    // means the stream is not what this code believes it is.
                    if message.content.len() as u32 == index {
                        message.content.push(content_block);
                    }
                }
            }
            MessagesEvent::ContentBlockDelta { index, delta } => match delta {
                ContentDelta::Text { text } => {
                    if let Some(ContentBlock::Text { text: existing }) = message
                        .as_mut()
                        .and_then(|message| message.content.get_mut(index as usize))
                    {
                        existing.push_str(&text);
                    }
                }
                ContentDelta::InputJson { partial_json: raw } => {
                    partial_json.entry(index).or_default().push_str(&raw);
                }
                ContentDelta::Thinking { thinking } => {
                    if let Some(ContentBlock::Thinking {
                        thinking: existing, ..
                    }) = message
                        .as_mut()
                        .and_then(|message| message.content.get_mut(index as usize))
                    {
                        existing.push_str(&thinking);
                    }
                }
                ContentDelta::Signature { signature } => {
                    if let Some(ContentBlock::Thinking {
                        signature: existing,
                        ..
                    }) = message
                        .as_mut()
                        .and_then(|message| message.content.get_mut(index as usize))
                    {
                        *existing = Some(signature);
                    }
                }
            },
            MessagesEvent::ContentBlockStop { index } => {
                if let Some(raw) = partial_json.remove(&index)
                    && let Some(ContentBlock::ToolUse { input, .. }) = message
                        .as_mut()
                        .and_then(|message| message.content.get_mut(index as usize))
                {
                    // A truncated stream leaves unparseable JSON. An empty
                    // object is a tool call the client can refuse cleanly;
                    // a broken string is one it cannot even read.
                    *input = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
                }
            }
            MessagesEvent::MessageDelta { delta, usage } => {
                if let Some(message) = message.as_mut() {
                    message.stop_reason = delta.stop_reason;
                    message.stop_sequence = delta.stop_sequence;
                    message.usage = usage;
                }
            }
            MessagesEvent::Error { error } => {
                return Err(BridgeError::upstream(
                    StatusCode::BAD_GATEWAY,
                    detail(Some(&error)),
                ));
            }
            MessagesEvent::MessageStop | MessagesEvent::Ping => {}
        }
    }

    message.ok_or_else(|| {
        BridgeError::upstream(
            StatusCode::BAD_GATEWAY,
            "chatgpt.com closed the stream without sending anything",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::fixtures::Case;
    use crate::bridge::sse_frame;

    /// Replays a captured upstream stream through a fresh [`Turn`].
    fn replay(case: &str, turn: &mut Turn) -> Vec<MessagesEvent> {
        let sse = Case::load(case).upstream_sse();
        let mut out = Vec::new();
        for frame in upstream::parse_sse(&sse) {
            let event: UpstreamEvent =
                serde_json::from_str(&frame.data).expect("the capture parses");
            out.extend(turn.accept(&event).expect("the captured turn succeeded"));
        }
        out
    }

    #[test]
    fn the_captured_stream_replays_the_captured_anthropic_events() {
        let case = Case::load("messages-tool-call-streaming");
        let expected = case.downstream_events();
        // The message id is random per turn and the `message_start` estimate is
        // this file's own arithmetic, so both are seeded from the capture. Every
        // other byte of every frame has to match on its own.
        let seeded = expected[0]["data"]["message"].clone();
        let mut turn = Turn::new(
            seeded["id"].as_str().unwrap().to_owned(),
            seeded["model"].as_str().unwrap().to_owned(),
            seeded["usage"]["input_tokens"].as_u64().unwrap(),
        );

        let actual: Vec<Value> = replay("messages-tool-call-streaming", &mut turn)
            .iter()
            .map(|event| json!({"event": event.name(), "data": event}))
            .collect();

        assert_eq!(actual.len(), expected.len());
        for (index, (actual, expected)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(actual, expected, "frame {index}");
        }
    }

    #[test]
    fn the_same_stream_folds_into_one_non_streaming_message() {
        let mut turn = Turn::new("msg_test".to_owned(), "gpt-5.6-terra".to_owned(), 73);
        let events = replay("messages-tool-call-streaming", &mut turn);
        let message = collect(events).unwrap();

        assert_eq!(message.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(message.usage.input_tokens, 138);
        assert_eq!(message.usage.output_tokens, 21);
        match message.content.as_slice() {
            [ContentBlock::ToolUse { id, name, input }] => {
                assert_eq!(id, "call_piubHZQo0iWT8WOQgeAzt2tW");
                assert_eq!(name, "read_file");
                assert_eq!(input, &json!({"path": "/etc/hosts"}));
            }
            other => panic!("expected one tool_use block, got {other:?}"),
        }
    }

    #[test]
    fn terminal_cache_usage_reaches_streamed_and_collected_messages_once() {
        for (kind, reason) in [
            ("response.completed", "end_turn"),
            ("response.incomplete", "max_tokens"),
        ] {
            let terminal = json!({"type": kind, "response": {
                "id": "resp_cache", "usage": {
                    "input_tokens": 100, "output_tokens": 9, "total_tokens": 109,
                    "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 20},
                    "output_tokens_details": {"reasoning_tokens": 7}
                }
            }});
            let source = [
                json!({"type": "response.created", "response": {"id": "resp_cache"}}),
                json!({"type": "response.output_text.delta", "output_index": 0,
                    "content_index": 0, "delta": "cache-ok"}),
                terminal.clone(),
                terminal,
            ];
            let body: String = source
                .iter()
                .map(|event| sse_frame(event["type"].as_str().unwrap(), event))
                .collect();
            let mut turn = Turn::new("msg_cache".to_owned(), "gpt-6-astra".to_owned(), 73);
            let mut events = Vec::new();
            for frame in upstream::parse_sse(&body) {
                let event: UpstreamEvent = serde_json::from_str(&frame.data).unwrap();
                events.extend(turn.accept(&event).unwrap());
            }
            assert!(turn.is_finished());
            assert!(turn.close().is_empty());
            let wire: String = events
                .iter()
                .map(|event| sse_frame(event.name(), event))
                .collect();
            let frames: Vec<Value> = upstream::parse_sse(&wire)
                .iter()
                .map(|frame| serde_json::from_str(&frame.data).unwrap())
                .collect();
            for kind in ["message_start", "message_delta", "message_stop"] {
                assert_eq!(
                    frames.iter().filter(|frame| frame["type"] == kind).count(),
                    1
                );
            }
            assert_eq!(
                frames[0]["message"]["usage"],
                json!({"input_tokens": 73, "output_tokens": 0})
            );
            assert_eq!(frames.last().unwrap()["type"], "message_stop");
            let final_frame = frames
                .iter()
                .find(|frame| frame["type"] == "message_delta")
                .unwrap();
            let expected = json!({
                "input_tokens": 20, "output_tokens": 9,
                "cache_read_input_tokens": 60, "cache_creation_input_tokens": 20
            });
            assert_eq!(final_frame["usage"], expected);
            assert_eq!(final_frame["delta"]["stop_reason"], reason);
            let message = collect(events).unwrap();
            assert_eq!(serde_json::to_value(message.usage).unwrap(), expected);
            assert_eq!(message.stop_reason.as_deref(), Some(reason));
            assert_eq!(message.model, "gpt-6-astra");
            assert_eq!(
                serde_json::to_value(message.content).unwrap(),
                json!([
                    {"type": "text", "text": "cache-ok"}
                ])
            );
        }
    }

    #[test]
    fn an_exhausted_quota_ends_the_turn_instead_of_emptying_it() {
        let event: UpstreamEvent = serde_json::from_value(json!({
            "type": "codex.rate_limits",
            "rate_limits": {"limit_reached": true},
            "credits": {"has_credits": false, "unlimited": false}
        }))
        .unwrap();
        let mut turn = Turn::new("msg_test".to_owned(), "gpt-6-astra".to_owned(), 1);
        let error = turn.accept(&event).unwrap_err();
        assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error.kind, "rate_limit_error");

        // And the client is told, rather than being handed a stream that just
        // stops: an error frame, after the message it is attached to.
        let frames = turn.fail(&error);
        assert!(matches!(frames[0], MessagesEvent::MessageStart { .. }));
        assert!(matches!(frames[1], MessagesEvent::Error { .. }));
    }

    #[test]
    fn a_refused_turn_relays_the_reason_chatgpt_com_gave() {
        let event: UpstreamEvent = serde_json::from_value(json!({
            "type": "response.failed",
            "response": {
                "id": "resp_1",
                "error": {"code": "model_not_found", "message": "Unknown model: gpt-6-astra"}
            }
        }))
        .unwrap();
        let mut turn = Turn::new("msg_test".to_owned(), "gpt-6-astra".to_owned(), 1);
        let error = turn.accept(&event).unwrap_err();
        // Acceptance criterion 5: the model name the server objected to has to
        // survive into the message, or the user is left guessing at it.
        assert!(
            error.message.contains("Unknown model: gpt-6-astra"),
            "{:?}",
            error.message
        );
    }

    #[test]
    fn a_tool_call_whose_arguments_never_streamed_still_carries_them() {
        let mut turn = Turn::new("msg_test".to_owned(), "gpt-6-astra".to_owned(), 1);
        let added: UpstreamEvent = serde_json::from_value(json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1",
                     "name": "read_file", "arguments": ""}
        }))
        .unwrap();
        let done: UpstreamEvent = serde_json::from_value(json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1",
                     "name": "read_file", "arguments": "{\"path\":\"/tmp\"}"}
        }))
        .unwrap();

        let mut events = turn.accept(&added).unwrap();
        events.extend(turn.accept(&done).unwrap());
        let message = collect(events).unwrap();
        match message.content.as_slice() {
            [ContentBlock::ToolUse { input, .. }] => {
                assert_eq!(input, &json!({"path": "/tmp"}));
            }
            other => panic!("expected one tool_use block, got {other:?}"),
        }
    }
}
