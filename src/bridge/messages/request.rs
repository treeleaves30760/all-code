//! The Anthropic Messages request as Claude Code sends it, and the content
//! blocks that travel in both directions.

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// An Anthropic Messages request.
///
/// `model` is required here even though the vendored bridge tolerated its
/// absence: with no pinned model there is nothing to fall back to, and a
/// silent default is how `gpt-6-astra` requests ended up somewhere else.
///
/// What is missing is deliberate. `max_tokens`, `temperature`, `top_p`,
/// `stop_sequences` and `metadata` reach no field on the Codex upstream; on
/// Antigravity `max_tokens` and `temperature` reach `generationConfig`.
/// chatgpt.com refuses every one of them outright —
/// `{"detail":"Unsupported parameter: temperature"}`, measured 2026-09-09 — so
/// there is nothing here to carry them into.
/// `stop_sequences` is the one that costs something real: a client relying on
/// it gets a turn that runs past its stop string, and the alternative was
/// refusing that client's every request.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct MessagesRequest {
    pub model: String,
    #[serde(default)]
    pub messages: Vec<Message>,
    /// A bare string or a list of blocks; Claude Code sends both spellings.
    #[serde(default)]
    pub system: Option<SystemPrompt>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    #[serde(default)]
    pub tool_choice: Option<Value>,
    /// `{"type":"enabled","budget_tokens":N}`. Maps to upstream reasoning
    /// effort, which is a ladder rather than a budget, so the mapping is
    /// lossy by construction.
    #[serde(default)]
    pub thinking: Option<Value>,
    /// `{"effort": "max"}` — how Claude Code actually spells reasoning effort,
    /// and the only thing `alc claude --effort` ends up as on the wire.
    /// Captured from a live session on 2026-09-09, alongside a `thinking` of
    /// `{"type":"adaptive","display":"omitted"}` that carries no budget at
    /// all: without this field the flag is silently ignored.
    #[serde(default)]
    pub output_config: Option<Value>,
    /// Antigravity's `maxOutputTokens`; chatgpt.com refuses it, so the Codex
    /// body never carries it.
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub temperature: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum SystemPrompt {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

impl SystemPrompt {
    /// The prompt as the single `input_text` part Codex expects.
    ///
    /// Claude Code splits its system prompt into blocks so it can attach cache
    /// controls to each; upstream has no per-block cache control and no second
    /// developer message, so the blocks are rejoined. A blank line between
    /// them, because they were written as separate paragraphs and running them
    /// together changes what the model reads.
    pub(super) fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Blocks(blocks) => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Message {
    /// `user` or `assistant`.
    pub role: String,
    pub content: MessageContent,
}

/// Anthropic allows a bare string wherever a block list is allowed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum MessageContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

impl MessageContent {
    /// Both spellings as blocks, so the translation has one shape to walk.
    pub(super) fn blocks(&self) -> Vec<ContentBlock> {
        match self {
            Self::Text(text) => vec![ContentBlock::Text { text: text.clone() }],
            Self::Blocks(blocks) => blocks.clone(),
        }
    }
}

/// A content block, in either direction.
///
/// `ToolResult` is the one that constrains the translation: its `tool_use_id`
/// is the `call_id` upstream handed out, not the `id` its own output item
/// carried, and confusing the two produces a turn upstream silently ignores.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum ContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image { source: Value },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        #[serde(default)]
        content: Option<Value>,
        #[serde(default)]
        is_error: Option<bool>,
    },
    #[serde(rename = "thinking")]
    Thinking {
        thinking: String,
        #[serde(default)]
        signature: Option<String>,
    },
    #[serde(rename = "redacted_thinking")]
    RedactedThinking { data: String },
    /// A block this bridge has not been taught.
    ///
    /// Anthropic adds block types, and an agent that starts sending one must
    /// not have its whole turn refused by the thing in the middle. Dropped on
    /// the way upstream exactly as `Thinking` is - losing one block is a
    /// smaller failure than losing the conversation.
    #[serde(other)]
    Unsupported,
}

/// A tool, as Claude Code declares it.
///
/// Note `input_schema` here against `parameters` upstream: the rename is the
/// entire difference, and it is why tools cannot simply be forwarded.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ToolDefinition {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Absent on some tool declarations, and a missing schema is not a
    /// reason to refuse the turn: `tool()` already substitutes an empty
    /// object schema for anything that is not one.
    #[serde(default)]
    pub input_schema: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anthropic adds content-block types. The bridge in the middle must not
    /// turn one it has not been taught into a refused turn.
    #[test]
    fn an_unknown_content_block_is_dropped_rather_than_refusing_the_turn() {
        let message: Message = serde_json::from_value(serde_json::json!({
            "role": "user",
            "content": [
                { "type": "text", "text": "before" },
                { "type": "some_future_block", "whatever": 1 },
                { "type": "text", "text": "after" }
            ]
        }))
        .expect("an unknown block must still parse");

        let blocks = message.content.blocks();
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[1], ContentBlock::Unsupported));
    }

    /// A tool declared without a schema is a tool alc can still pass on.
    #[test]
    fn a_tool_without_a_schema_still_parses() {
        let tool: ToolDefinition = serde_json::from_value(serde_json::json!({
            "name": "no_schema",
            "description": "takes nothing"
        }))
        .expect("a missing input_schema must not refuse the turn");
        assert_eq!(tool.name, "no_schema");
    }
}
