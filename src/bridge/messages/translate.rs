//! Claude Code's request, translated into the bridge's upstream request.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{ContentBlock, Message, MessagesRequest, SystemPrompt, ToolDefinition};
use crate::bridge::BridgeError;
use crate::bridge::affinity::RequestAffinity;
use crate::bridge::upstream::{
    self, ContentPart, Effort, FunctionCallOutput, InputItem, Reasoning, TextOptions, Tool,
    UpstreamRequest,
};

/// The role Codex reserves for everything that is not the conversation: the
/// tool declarations and the system prompt both ride under it.
const DEVELOPER: &str = "developer";

// ---------------------------------------------------------------------------
// Translation
// ---------------------------------------------------------------------------

/// Turns an Anthropic request into the upstream body.
///
/// `input` is built in the order the capture fixes and the server depends on:
/// the tools as one `additional_tools` developer item, the system prompt as a
/// developer message, then the conversation. User text becomes `input_text`,
/// assistant text `output_text`, `tool_use` becomes a `function_call` whose
/// `arguments` is JSON *as a string*, and `tool_result` becomes a
/// `function_call_output` keyed by `tool_use_id`.
///
/// Reasoning effort comes from the request and from nowhere else — first
/// `output_config.effort`, then a `thinking` budget. `BridgeConfig` is not a
/// parameter for exactly that reason: its `effort` is `None` on this surface
/// by contract, and taking it here would invite a later edit to start reading
/// it.
///
/// The body produced is framed for the WebSocket lane — `type:
/// "response.create"`, no `stream`, the long `client_metadata` key — because
/// that is the lane the capture was taken on and matching it exactly is what
/// makes the golden test worth having. [`UpstreamRequest::over_http`], which
/// the send path applies, re-frames it for the transport this bridge actually
/// speaks.
pub(crate) fn to_upstream(
    request: &MessagesRequest,
    affinity: Option<&RequestAffinity>,
) -> Result<UpstreamRequest, BridgeError> {
    if request.model.trim().is_empty() {
        return Err(BridgeError::invalid(
            "`model` is required: this bridge has no pinned model to fall back to",
        ));
    }
    if request.messages.is_empty() {
        return Err(BridgeError::invalid(
            "`messages` must not be empty: there is no turn to take",
        ));
    }

    let mut input = Vec::new();
    if !request.tools.is_empty() {
        input.push(InputItem::AdditionalTools {
            role: DEVELOPER.to_owned(),
            tools: request.tools.iter().map(tool).collect(),
        });
    }
    if let Some(system) = request
        .system
        .as_ref()
        .map(SystemPrompt::text)
        .filter(|text| !text.is_empty())
    {
        input.push(InputItem::Message {
            role: DEVELOPER.to_owned(),
            content: vec![ContentPart::InputText { text: system }],
        });
    }
    for message in &request.messages {
        append_message(message, &mut input);
    }

    Ok(UpstreamRequest {
        model: request.model.clone(),
        kind: Some("response.create".to_owned()),
        store: false,
        stream: None,
        parallel_tool_calls: false,
        reasoning: Some(Reasoning {
            effort: effort(request.output_config.as_ref(), request.thinking.as_ref()),
            context: Some("all_turns".to_owned()),
            summary: None,
        }),
        text: TextOptions {
            verbosity: Some("low".to_owned()),
            format: None,
        },
        client_metadata: Some(BTreeMap::from([(
            upstream::LITE_METADATA_WS_KEY.to_owned(),
            "true".to_owned(),
        )])),
        instructions: None,
        include: None,
        tool_choice: request.tool_choice.as_ref().and_then(tool_choice),
        prompt_cache_key: affinity.map(|affinity| affinity.cache_key.clone()),
        input,
        max_output_tokens: None,
        temperature: None,
    })
}

/// One Anthropic message, appended as the one-or-more upstream items it is.
///
/// A single Anthropic message can hold text and a tool call, or text and two
/// tool results; upstream those are separate top-level items and their order
/// relative to the text is meaningful. Hence the flush: text accumulates until
/// something that is not text forces it out, keeping the sequence the client
/// wrote.
fn append_message(message: &Message, input: &mut Vec<InputItem>) {
    let assistant = message.role == "assistant";
    let mut parts: Vec<ContentPart> = Vec::new();
    let role = if assistant { "assistant" } else { "user" };

    for block in message.content.blocks() {
        match block {
            ContentBlock::Text { text } => parts.push(if assistant {
                ContentPart::OutputText { text }
            } else {
                ContentPart::InputText { text }
            }),
            ContentBlock::Image { source } => {
                if let Some(image_url) = image_url(&source) {
                    parts.push(ContentPart::InputImage {
                        image_url,
                        detail: None,
                    });
                }
            }
            ContentBlock::ToolUse {
                id,
                name,
                input: arguments,
            } => {
                flush(role, &mut parts, input);
                input.push(InputItem::FunctionCall {
                    // Upstream's own `id` for the call is not ours to invent,
                    // and it is optional; `call_id` is the handle both sides
                    // agreed on and the only one the server matches against.
                    id: None,
                    call_id: id,
                    name,
                    arguments: serde_json::to_string(&arguments)
                        .unwrap_or_else(|_| "{}".to_owned()),
                });
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                flush(role, &mut parts, input);
                input.push(InputItem::FunctionCallOutput {
                    call_id: tool_use_id,
                    output: tool_result(content.as_ref(), is_error.unwrap_or(false)),
                });
            }
            // Thinking has no upstream container on this path: Codex carries
            // its own reasoning across turns through `reasoning.context`, and
            // replaying an Anthropic thinking block as text would present the
            // model's own scratchpad back to it as if a user had written it.
            // Dropped rather than relayed: upstream has no place for them, and
            // an unknown block is one this bridge has not been taught yet.
            ContentBlock::Thinking { .. }
            | ContentBlock::RedactedThinking { .. }
            | ContentBlock::Unsupported => {}
        }
    }
    flush(role, &mut parts, input);
}

fn flush(role: &str, parts: &mut Vec<ContentPart>, input: &mut Vec<InputItem>) {
    if parts.is_empty() {
        return;
    }
    input.push(InputItem::Message {
        role: role.to_owned(),
        content: std::mem::take(parts),
    });
}

fn tool(definition: &ToolDefinition) -> Tool {
    Tool {
        kind: "function".to_owned(),
        name: definition.name.clone(),
        description: definition.description.clone(),
        // Never strict: the server would then validate arguments against this
        // schema, and agent-supplied schemas are not reliably strict-legal.
        strict: false,
        parameters: if definition.input_schema.is_object() {
            definition.input_schema.clone()
        } else {
            // The server requires an object schema. A tool declared without
            // one still works — it just takes no arguments — so substituting
            // is kinder than refusing the whole turn over one tool.
            json!({"type": "object", "properties": {}})
        },
    }
}

/// Anthropic's tool choice in the Responses API's spelling.
///
/// Returns `None` for anything unrecognised, which leaves the field off and
/// lets upstream apply its own default rather than refusing a request over a
/// preference.
fn tool_choice(choice: &Value) -> Option<Value> {
    match choice.get("type").and_then(Value::as_str)? {
        "auto" => Some(json!("auto")),
        "any" | "required" => Some(json!("required")),
        "none" => Some(json!("none")),
        "tool" => choice
            .get("name")
            .and_then(Value::as_str)
            .map(|name| json!({"type": "function", "name": name})),
        _ => None,
    }
}

/// The reasoning rung a request asks for.
///
/// `output_config.effort` is checked first because it is the one Claude Code
/// sends and the one `alc claude --effort` becomes: a live session on
/// 2026-09-09 carried `{"effort":"max"}` there while its `thinking` was
/// `{"type":"adaptive","display":"omitted"}`, which names no budget. Reading
/// only the budget would drop the user's choice on the floor and run every
/// turn at whatever upstream defaults to.
///
/// `ultra` clamps to `max` for the same reason [`Effort`] has no variant for
/// it: alc's ladder has a rung chatgpt.com does not, and a request naming it
/// should be served at the top of the real ladder rather than refused.
///
/// A `thinking` budget is the fallback, for the Anthropic-shaped clients that
/// send one. The two ladders do not correspond — one is a token budget, the
/// other is five words — so the boundaries are placed where Claude Code's own
/// tiers fall: 4000 ("think") lands on `low`, 10000 ("think hard") on
/// `medium`, 31999 ("ultrathink") on `high`, and the wider budgets an SDK
/// caller can ask for climb from there.
///
/// Neither present sends no effort at all. Anthropic's default is no
/// *extended* thinking, which is not the same claim as "do not reason", and
/// `none` upstream is the second one — a downgrade from the medium the capture
/// shows upstream choosing for itself.
fn effort(output_config: Option<&Value>, thinking: Option<&Value>) -> Option<Effort> {
    if let Some(named) = output_config
        .and_then(|config| config.get("effort"))
        .and_then(Value::as_str)
    {
        return match named.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Effort::None),
            "low" => Some(Effort::Low),
            "medium" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            "xhigh" => Some(Effort::Xhigh),
            "max" | "ultra" => Some(Effort::Max),
            // An unknown rung is not worth refusing a turn over; upstream's
            // own default is a better answer than a 400.
            _ => None,
        };
    }
    let thinking = thinking?;
    if thinking.get("type").and_then(Value::as_str) != Some("enabled") {
        return None;
    }
    let budget = thinking.get("budget_tokens").and_then(Value::as_u64)?;
    Some(if budget <= 4_096 {
        Effort::Low
    } else if budget <= 16_384 {
        Effort::Medium
    } else if budget <= 32_768 {
        Effort::High
    } else if budget <= 65_536 {
        Effort::Xhigh
    } else {
        Effort::Max
    })
}

/// A `tool_result` block's content, as the upstream output.
///
/// Text goes across as a bare string, which is what the capture and the Codex
/// CLI both send. The parts form is used only when an image is in there, since
/// a data URL flattened into text is bytes the model cannot see.
fn tool_result(content: Option<&Value>, is_error: bool) -> FunctionCallOutput {
    let mut text: Vec<String> = Vec::new();
    let mut images: Vec<String> = Vec::new();

    if is_error {
        // The client knew this failed and upstream has no `is_error` field, so
        // saying so in the output is the only way the model finds out.
        text.push("[tool execution error]".to_owned());
    }
    match content {
        None => {}
        Some(Value::String(raw)) => text.push(raw.clone()),
        Some(Value::Array(blocks)) => {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => text.push(
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                    Some("image") => match block.get("source").and_then(image_url) {
                        Some(url) => images.push(url),
                        None => text.push("[unreadable image omitted]".to_owned()),
                    },
                    Some(other) => text.push(format!("[unsupported block omitted: {other}]")),
                    None => text.push(block.to_string()),
                }
            }
        }
        Some(other) => text.push(other.to_string()),
    }

    if images.is_empty() {
        return FunctionCallOutput::Text(text.join("\n"));
    }
    let mut parts = vec![ContentPart::InputText {
        text: text.join("\n"),
    }];
    parts.extend(images.into_iter().map(|image_url| ContentPart::InputImage {
        image_url,
        detail: None,
    }));
    FunctionCallOutput::Parts(parts)
}

/// An Anthropic image source as the URL upstream takes.
///
/// Base64 payloads are re-wrapped as a data URL rather than decoded: the bytes
/// are the client's, this bridge has no reason to look at them, and decoding
/// only to re-encode would double the memory a screenshot costs.
fn image_url(source: &Value) -> Option<String> {
    match source.get("type").and_then(Value::as_str)? {
        "url" => source.get("url").and_then(Value::as_str).map(str::to_owned),
        "base64" => {
            let media_type = source.get("media_type").and_then(Value::as_str)?;
            let data = source.get("data").and_then(Value::as_str)?;
            let compact: String = data.split_whitespace().collect();
            (!compact.is_empty()).then(|| format!("data:{media_type};base64,{compact}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::captured_request;
    use super::*;
    use crate::bridge::fixtures::Case;

    #[test]
    fn the_captured_request_translates_into_the_captured_upstream_body() {
        let built = to_upstream(&captured_request("messages-tool-call-streaming"), None).unwrap();
        assert_eq!(
            serde_json::to_value(&built).unwrap(),
            Case::load("messages-tool-call-streaming").upstream_request()
        );
    }

    #[test]
    fn a_tool_result_turn_replays_the_call_id_upstream() {
        let request: MessagesRequest = serde_json::from_value(json!({
            "model": "gpt-6-astra",
            "messages": [
                {"role": "user", "content": "read it"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "on it"},
                    {"type": "tool_use", "id": "call_abc", "name": "read_file",
                     "input": {"path": "/etc/hosts"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_abc",
                     "content": "127.0.0.1 localhost"}
                ]}
            ]
        }))
        .unwrap();

        let built = to_upstream(&request, None).unwrap();
        let input = serde_json::to_value(&built).unwrap()["input"].clone();

        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[0]["content"][0]["type"], "input_text");
        // The assistant's text is its own item and precedes the call, because
        // upstream reads them in order and "on it" was said first.
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[1]["content"][0]["type"], "output_text");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["call_id"], "call_abc");
        assert_eq!(input[2]["arguments"], "{\"path\":\"/etc/hosts\"}");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_abc");
        assert_eq!(input[3]["output"], "127.0.0.1 localhost");
    }

    #[test]
    fn a_failed_tool_result_says_so_in_the_only_field_upstream_reads() {
        let output = tool_result(Some(&json!("no such file")), true);
        let rendered = serde_json::to_value(&output).unwrap();
        assert_eq!(rendered, "[tool execution error]\nno such file");
    }

    #[test]
    fn a_thinking_budget_picks_a_rung_and_its_absence_picks_none() {
        assert_eq!(effort(None, None), None);
        assert_eq!(effort(None, Some(&json!({"type": "disabled"}))), None);
        for (budget, rung) in [
            (4000, Effort::Low),
            (10000, Effort::Medium),
            (31999, Effort::High),
            (200000, Effort::Max),
        ] {
            assert_eq!(
                effort(
                    None,
                    Some(&json!({"type": "enabled", "budget_tokens": budget}))
                ),
                Some(rung),
                "{budget}"
            );
        }
    }

    /// The exact pair a live `alc --codex claude --effort max` session sent on
    /// 2026-09-09: the effort is in `output_config`, and the `thinking` beside
    /// it names no budget at all. Reading only the budget silently ran every
    /// turn at upstream's default.
    #[test]
    fn claude_codes_own_spelling_of_effort_wins_over_the_thinking_block() {
        assert_eq!(
            effort(
                Some(&json!({"effort": "max"})),
                Some(&json!({"type": "adaptive", "display": "omitted"}))
            ),
            Some(Effort::Max)
        );
        // The budget is only consulted when no rung was named.
        assert_eq!(
            effort(
                Some(&json!({"format": {"type": "text"}})),
                Some(&json!({"type": "enabled", "budget_tokens": 4000}))
            ),
            Some(Effort::Low)
        );
    }

    #[test]
    fn every_rung_alc_can_ask_for_reaches_the_ladder_upstream_has() {
        for (named, rung) in [
            ("none", Effort::None),
            ("low", Effort::Low),
            ("medium", Effort::Medium),
            ("high", Effort::High),
            ("xhigh", Effort::Xhigh),
            ("max", Effort::Max),
            // alc's ladder has a rung chatgpt.com does not.
            ("ultra", Effort::Max),
            ("MAX", Effort::Max),
        ] {
            assert_eq!(
                effort(Some(&json!({ "effort": named })), None),
                Some(rung),
                "{named}"
            );
        }
        // An unrecognised rung leaves the choice upstream rather than failing
        // the turn over a word.
        assert_eq!(effort(Some(&json!({"effort": "turbo"})), None), None);
    }

    #[test]
    fn a_system_prompt_in_blocks_becomes_one_developer_message() {
        let request: MessagesRequest = serde_json::from_value(json!({
            "model": "gpt-6-astra",
            "system": [{"type": "text", "text": "one"}, {"type": "text", "text": "two"}],
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();
        let input =
            serde_json::to_value(to_upstream(&request, None).unwrap()).unwrap()["input"].clone();
        assert_eq!(input[0]["role"], "developer");
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["content"][0]["text"], "one\n\ntwo");
        assert_eq!(input.as_array().unwrap().len(), 2);
    }
}
