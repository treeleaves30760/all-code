//! The Anthropic shapes this bridge answers with: the non-streaming message,
//! its usage, the `count_tokens` answer, and the frames of the event stream.

use serde::Serialize;
use serde_json::Value;

use super::ContentBlock;
use crate::bridge::upstream::Usage;

// ---------------------------------------------------------------------------
// Response
// ---------------------------------------------------------------------------

/// A non-streaming answer.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct MessagesResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub role: &'static str,
    pub model: String,
    pub content: Vec<ContentBlock>,
    pub stop_reason: Option<String>,
    pub stop_sequence: Option<String>,
    pub usage: MessagesUsage,
}

/// Anthropic counts ordinary input, cache reads and cache creation separately;
/// the upstream includes all three in `input_tokens`. Output already includes
/// reasoning tokens and is passed through unchanged.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(crate) struct MessagesUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
}

impl From<Usage> for MessagesUsage {
    fn from(usage: Usage) -> Self {
        let details = usage.input_tokens_details.unwrap_or_default();
        let read = details.cached_tokens.unwrap_or_default();
        let write = details.cache_write_tokens.unwrap_or_default();
        let Some(input_tokens) = usage
            .input_tokens
            .checked_sub(read)
            .and_then(|remaining| remaining.checked_sub(write))
        else {
            // An inconsistent breakdown is unknown, not extra input. Preserve
            // the gross count rather than inventing a split or failing a turn.
            return Self {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
            };
        };
        Self {
            input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_input_tokens: Some(write),
            cache_read_input_tokens: Some(read),
        }
    }
}

impl MessagesUsage {
    /// What `message_start` carries: a guess at the input, nothing spent yet,
    /// and no cache counters at all — the capture omits them there, because
    /// claiming zero cache reads before the turn has run would be a claim.
    pub(super) fn estimate(input_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        }
    }
}

/// The answer to `/v1/messages/count_tokens`.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct CountTokensResponse {
    pub input_tokens: u64,
}

/// One frame of the Anthropic event stream.
///
/// The variant set and field spellings are transcribed from the captured
/// downstream events, including the parts that look redundant: `ping` frames
/// carry no data and are still sent, and `message_start` carries a `usage`
/// whose `input_tokens` is a local estimate because the real figure has not
/// arrived yet (73 estimated, 138 actual, in the captured turn). `message_delta`
/// re-states the corrected numbers, which is where a client that cares reads
/// them.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub(crate) enum MessagesEvent {
    #[serde(rename = "message_start")]
    MessageStart { message: MessagesResponse },
    #[serde(rename = "content_block_start")]
    ContentBlockStart {
        index: u32,
        content_block: ContentBlock,
    },
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta { index: u32, delta: ContentDelta },
    #[serde(rename = "content_block_stop")]
    ContentBlockStop { index: u32 },
    #[serde(rename = "message_delta")]
    MessageDelta {
        delta: MessageDelta,
        usage: MessagesUsage,
    },
    #[serde(rename = "message_stop")]
    MessageStop,
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "error")]
    Error { error: Value },
}

impl MessagesEvent {
    /// The `event:` name this frame is sent under, which Anthropic requires to
    /// match the payload's own `type`.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::MessageStart { .. } => "message_start",
            Self::ContentBlockStart { .. } => "content_block_start",
            Self::ContentBlockDelta { .. } => "content_block_delta",
            Self::ContentBlockStop { .. } => "content_block_stop",
            Self::MessageDelta { .. } => "message_delta",
            Self::MessageStop => "message_stop",
            Self::Ping => "ping",
            Self::Error { .. } => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub(crate) enum ContentDelta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    /// Tool arguments arrive as a string of partial JSON, never as an object.
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    /// The signature that closes a thinking block, sent just before its stop.
    #[serde(rename = "signature_delta")]
    Signature { signature: String },
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct MessageDelta {
    /// `end_turn`, `tool_use`, `max_tokens`, or `stop_sequence`.
    pub stop_reason: Option<String>,
    pub stop_sequence: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn cache_usage_partitions_input_without_changing_output() {
        let cases = [
            (
                "reads and writes",
                100,
                Some(json!({"cached_tokens": 60, "cache_write_tokens": 20})),
                Some((20_u64, 60, 20_u64)),
            ),
            (
                "reads only",
                100,
                Some(json!({"cached_tokens": 60})),
                Some((40, 60, 0)),
            ),
            (
                "writes only",
                100,
                Some(json!({"cache_write_tokens": 20})),
                Some((80, 0, 20)),
            ),
            (
                "all cached",
                100,
                Some(json!({"cached_tokens": 60, "cache_write_tokens": 40})),
                Some((0, 60, 40)),
            ),
            (
                "zero",
                0,
                Some(json!({"cached_tokens": 0, "cache_write_tokens": 0})),
                Some((0, 0, 0)),
            ),
            ("missing details", 100, None, Some((100, 0, 0))),
            ("null details", 100, Some(Value::Null), Some((100, 0, 0))),
            ("empty details", 100, Some(json!({})), Some((100, 0, 0))),
            (
                "null read",
                100,
                Some(json!({"cached_tokens": null, "cache_write_tokens": 20})),
                Some((80, 0, 20)),
            ),
            (
                "null write",
                100,
                Some(json!({"cached_tokens": 60, "cache_write_tokens": null})),
                Some((40, 60, 0)),
            ),
            (
                "read exceeds input",
                100,
                Some(json!({"cached_tokens": 101})),
                None,
            ),
            (
                "write exceeds input",
                100,
                Some(json!({"cache_write_tokens": 101})),
                None,
            ),
            (
                "combined exceeds input",
                100,
                Some(json!({"cached_tokens": 60, "cache_write_tokens": 41})),
                None,
            ),
            (
                "maximum valid",
                u64::MAX,
                Some(json!({"cached_tokens": u64::MAX - 1, "cache_write_tokens": 1})),
                Some((0, u64::MAX - 1, 1)),
            ),
            (
                "sum overflows",
                u64::MAX,
                Some(json!({"cached_tokens": u64::MAX, "cache_write_tokens": 1})),
                None,
            ),
        ];
        for (name, input, details, expected) in cases {
            let mut raw = json!({
                "input_tokens": input, "output_tokens": 9,
                "output_tokens_details": {"reasoning_tokens": 7}
            });
            if let Some(details) = details {
                raw["input_tokens_details"] = details;
            }
            let upstream: Usage = serde_json::from_value(raw).unwrap();
            let usage = MessagesUsage::from(upstream);
            let wire = serde_json::to_value(usage).unwrap();
            assert_eq!(
                upstream.input_tokens, input,
                "{name}: upstream stays inclusive"
            );
            assert_eq!(
                usage.output_tokens, 9,
                "{name}: reasoning is already included"
            );
            if let Some((ordinary, read, write)) = expected {
                assert_eq!(
                    wire,
                    json!({
                        "input_tokens": ordinary, "output_tokens": 9,
                        "cache_read_input_tokens": read, "cache_creation_input_tokens": write
                    }),
                    "{name}"
                );
                assert_eq!(
                    u128::from(ordinary) + u128::from(read) + u128::from(write),
                    u128::from(input),
                    "{name}"
                );
            } else {
                assert_eq!(
                    wire,
                    json!({"input_tokens": input, "output_tokens": 9}),
                    "{name}: an invalid breakdown is omitted"
                );
            }
        }
    }
}
