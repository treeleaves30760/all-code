//! The chatgpt.com Codex contract: what goes up, and what comes back.
//!
//! Every one of alc's three surfaces ends here. The shapes are transcribed
//! from a captured corpus rather than from documentation, because the endpoint
//! has none — see `tests/fixtures/codex/` and [`super::fixtures`].
//!
//! Three of those shapes are load-bearing and none of them are guessable:
//!
//! * tools ride as a `developer` **input item** of type `additional_tools`,
//!   not as the top-level `tools` array the public Responses API takes;
//! * the system prompt is a `developer` **message**, first after the tools;
//! * `store` must be `false` and `input` must be a list. The server answers
//!   `400 {"detail":"Store must be set to false"}` and
//!   `400 {"detail":"Input must be a list"}` respectively — both captured.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::Duration;

use axum::http::StatusCode;
use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ReasoningEffort;
use crate::launch::codex_login_command;
use crate::usage::observer::{RequestObservation, StreamObservation, WireProtocol};
use crate::usage::records::{Outcome, OutputBasis};

use super::affinity::RequestAffinity;
use super::auth::Credentials;
use super::{BridgeError, BridgeState};

/// Where every turn goes.
///
/// One of two chatgpt.com endpoints alc calls now: [`super::models`] asks the
/// same host what this account may drive, precisely so the list alc offers
/// and the party that serves it cannot disagree about what exists.
pub(crate) const CODEX_RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";

/// Sent as both `originator` and `user-agent`. Codex gates the
/// `responses-lite` behaviour on recognising its own CLI, so this is not
/// cosmetic: a different string gets a different (worse) upstream.
pub(crate) const USER_AGENT: &str = "codex_cli_rs";

/// Request headers observed on every captured upstream call, beside
/// `authorization`, `chatgpt-account-id`, `accept` and `content-type`.
pub(crate) const OPENAI_BETA: &str = "responses=experimental";
pub(crate) const CODEX_BETA_FEATURES: &str = "remote_compaction_v2";
pub(crate) const RESPONSES_LITE_HEADER: &str = "x-openai-internal-codex-responses-lite";

/// Which upstream lane a request asks for.
///
/// `responses-lite` is not free, and the price is paid by the body rather than
/// the header: with the lite header set, chatgpt.com refuses any request that
/// does not *also* carry `reasoning.context: "all_turns"` and
/// `parallel_tool_calls: false`, naming both in turn. Measured against
/// `gpt-5.6-terra` on 2026-09-09; the same body without the header is served.
///
/// So the two translating surfaces ask for [`Lane::Lite`], because they write
/// bodies that satisfy it. [`super::responses`] forwards a body it did not
/// write, and asking for lite there would refuse every client that had not
/// happened to spell those two fields the way Codex does — including all three
/// of the agents that use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    /// The cheaper path, for a body built to its constraints.
    Lite,
    /// The plain Responses endpoint, for a body alc is only carrying.
    Plain,
}

/// `client_metadata` over HTTP. The header above carries the flag; this is the
/// body's echo of it.
pub(crate) const LITE_METADATA_KEY: &str = "lite";
/// `client_metadata` over the WebSocket lane, where there are no per-request
/// headers, so the header name is spelled into the key.
pub(crate) const LITE_METADATA_WS_KEY: &str =
    "ws_request_header_x_openai_internal_codex_responses_lite";

/// How long to wait for chatgpt.com's response *headers*.
///
/// Only the handshake is bounded. Once the status line is in, a turn is
/// allowed to think for as long as it likes and [`BODY_IDLE_TIMEOUT`] takes
/// over — the two are separate because "never connected" and "connected and
/// thinking" need opposite answers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a started stream may go without producing a byte.
///
/// Five minutes, matching the bridge being replaced: long enough that a deep
/// reasoning turn is never cut off, short enough that a socket the far end
/// silently dropped does not hang an agent forever.
///
/// Shared with [`super::responses`], which relays a body rather than decoding
/// it but is waiting on the same socket for the same reason.
pub(crate) const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// The request body posted to [`CODEX_RESPONSES_URL`].
///
/// Field presence differs by transport and that difference is real: the HTTP
/// lane sends `stream` and omits `type`; the WebSocket lane sends
/// `type: "response.create"` and omits `stream` (the socket is the stream).
/// Both were captured; see the `messages-tool-call-streaming` and
/// `chat-completions-nonstreaming` fixtures.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct UpstreamRequest {
    pub model: String,
    /// `"response.create"` on the WebSocket lane only.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Always `false`. Anything else is a 400 from the server.
    pub store: bool,
    /// Set on the HTTP lane. The Chat Completions surface sets it `true` even
    /// for a non-streaming client and aggregates the stream itself — upstream
    /// has no non-streaming mode worth using.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// `false` on every captured request. Codex's own CLI serialises tool
    /// calls, and the Messages translation has no way to interleave two
    /// in-flight `tool_use` blocks.
    pub parallel_tool_calls: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Reasoning>,
    pub text: TextOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_metadata: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// Must be a list, and carries the tools, the system prompt and the
    /// conversation in that order.
    pub input: Vec<InputItem>,
    /// The client's output cap, provider APIs only. chatgpt.com refuses
    /// `max_output_tokens` outright, so it is never serialised.
    #[serde(skip)]
    pub max_output_tokens: Option<u64>,
    /// Provider APIs only, for the same reason.
    #[serde(skip)]
    pub temperature: Option<f64>,
}

impl UpstreamRequest {
    /// Re-frames a body for the HTTP lane, which is the only transport this
    /// bridge speaks.
    ///
    /// Three fields differ between the lanes and none of the differences are
    /// cosmetic: `type: "response.create"` is the WebSocket envelope's own
    /// discriminator and is meaningless to the HTTP endpoint, `stream` says
    /// nothing on a socket that already is one, and the `client_metadata` flag
    /// spells the header name into its key only where there are no headers to
    /// carry it.
    ///
    /// [`send`] applies this rather than trusting callers to, because a
    /// surface built against the captured WebSocket body — the one its golden
    /// test compares against — would otherwise post that body verbatim and
    /// fail every real turn while its tests stayed green. Idempotent, so a
    /// caller that already framed for HTTP loses nothing.
    ///
    /// `stream` goes to `true` unconditionally: every surface reads the SSE
    /// and aggregates for a client that did not ask to stream, because the
    /// non-streaming upstream returns the same content later and with no way
    /// to report progress.
    pub(crate) fn over_http(mut self) -> Self {
        self.kind = None;
        self.stream = Some(true);
        if let Some(metadata) = self.client_metadata.as_mut()
            && let Some(value) = metadata.remove(LITE_METADATA_WS_KEY)
        {
            metadata.insert(LITE_METADATA_KEY.to_owned(), value);
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Reasoning {
    /// Omitted for Claude Code, which sends its own per request; pinned for
    /// every other agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// `"all_turns"` on every captured request. Dropping it loses reasoning
    /// continuity across a tool-call round trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// The effort ladder chatgpt.com accepts.
///
/// Narrower than [`crate::config::ReasoningEffort`], which also has `Ultra`
/// and `Persistent`: both are reachable through `alc codex` natively but not
/// through this endpoint, and `cli::resolve_codex_defaults` already clamps
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Effort {
    None,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// Clamps alc's ladder onto the one chatgpt.com accepts.
///
/// [`ReasoningEffort::Ultra`] exists on GPT-6 through `alc codex` speaking to
/// the model directly, but this endpoint refuses the word. Clamping to `max`
/// keeps the session running at the highest tier that is actually reachable;
/// forwarding it would turn a preference into a refused turn.
impl From<ReasoningEffort> for Effort {
    fn from(effort: ReasoningEffort) -> Self {
        match effort {
            ReasoningEffort::Low => Self::Low,
            ReasoningEffort::Medium => Self::Medium,
            ReasoningEffort::High => Self::High,
            ReasoningEffort::Xhigh => Self::Xhigh,
            // Persistent is a mode of the Codex client: what Codex itself sends
            // for it is `disabled`, alongside instructions and a deadline this
            // bridge has no loop to honour.
            ReasoningEffort::Max | ReasoningEffort::Ultra | ReasoningEffort::Persistent => {
                Self::Max
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TextOptions {
    /// `"low"` on every captured request: the surfaces above want the model's
    /// answer, not its narration of the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Value>,
}

/// One entry of `input`.
///
/// Internally tagged on `type`, which is what makes `additional_tools` and
/// `message` distinguishable despite both carrying `role: "developer"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum InputItem {
    /// The tools. Always `role: "developer"`, always first.
    #[serde(rename = "additional_tools")]
    AdditionalTools { role: String, tools: Vec<Tool> },
    /// `role` is `developer` (system prompt), `user`, or `assistant`.
    #[serde(rename = "message")]
    Message {
        role: String,
        content: Vec<ContentPart>,
    },
    /// An assistant turn's tool call, replayed on the next request.
    #[serde(rename = "function_call")]
    FunctionCall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        call_id: String,
        name: String,
        /// JSON, as a string. Not an object — the server rejects an object.
        arguments: String,
    },
    /// The result the client fed back for a `function_call`.
    #[serde(rename = "function_call_output")]
    FunctionCallOutput {
        call_id: String,
        output: FunctionCallOutput,
    },
    /// Opaque reasoning state handed back so a multi-turn tool loop keeps its
    /// chain of thought. `encrypted_content` is never inspected.
    #[serde(rename = "reasoning")]
    Reasoning {
        id: String,
        #[serde(default)]
        summary: Vec<Value>,
        /// Empty, absent or `null` for an unsigned reasoning item; all three
        /// read as `""`.
        #[serde(default, deserialize_with = "null_as_empty")]
        encrypted_content: String,
    },
}

/// A string field a client may send as `null`: Responses clients that
/// rebuild reasoning items rather than replaying them write
/// `"encrypted_content": null` for an unsigned one, which is the same
/// statement as `""` and must not fail the whole request.
fn null_as_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// `output` of a `function_call_output`: a bare string, or content parts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum FunctionCallOutput {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum ContentPart {
    #[serde(rename = "input_text")]
    InputText { text: String },
    #[serde(rename = "output_text")]
    OutputText { text: String },
    #[serde(rename = "input_image")]
    InputImage {
        image_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// A function tool, inside [`InputItem::AdditionalTools`].
///
/// `strict` was `false` on the captured request. Setting it `true` makes the
/// server validate arguments against `parameters`, and agent-supplied schemas
/// are not reliably strict-mode legal (missing `additionalProperties: false`,
/// optional fields absent from `required`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Tool {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub strict: bool,
    /// The JSON Schema, verbatim from the client.
    pub parameters: Value,
}

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

/// One `data:` payload off the upstream stream.
///
/// Internally tagged on `type` rather than on the SSE `event:` name, because
/// the two transports disagree about whether there is one: the HTTP lane sends
/// `event:` lines, the WebSocket lane sends bare `data:`. Both captures are in
/// the corpus and both must parse.
///
/// [`UpstreamEvent::Other`] absorbs everything not listed. New event types
/// appear upstream without warning and a stream must not fail over one.
///
/// Several payload fields below have no reader today, and are kept anyway:
/// this endpoint has no published schema, so the decoded shape here is alc's
/// only written record of what the corpus showed arriving. A field deleted for
/// being unread is a fact the next person has to re-capture.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum UpstreamEvent {
    #[serde(rename = "response.created")]
    Created { response: ResponseObject },
    #[serde(rename = "response.in_progress")]
    InProgress { response: ResponseObject },
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded { output_index: u32, item: OutputItem },
    #[serde(rename = "response.output_item.done")]
    OutputItemDone { output_index: u32, item: OutputItem },
    #[serde(rename = "response.content_part.added")]
    ContentPartAdded {
        output_index: u32,
        content_index: u32,
        part: Value,
    },
    #[serde(rename = "response.content_part.done")]
    ContentPartDone {
        output_index: u32,
        content_index: u32,
        part: Value,
    },
    #[serde(rename = "response.output_text.delta")]
    OutputTextDelta {
        output_index: u32,
        content_index: u32,
        delta: String,
    },
    #[serde(rename = "response.output_text.done")]
    OutputTextDone {
        output_index: u32,
        content_index: u32,
        text: String,
    },
    #[serde(rename = "response.function_call_arguments.delta")]
    FunctionCallArgumentsDelta {
        output_index: u32,
        item_id: String,
        delta: String,
    },
    #[serde(rename = "response.function_call_arguments.done")]
    FunctionCallArgumentsDone {
        output_index: u32,
        item_id: String,
        arguments: String,
    },
    /// Reasoning text, from a provider API only: the Messages surface
    /// renders it as a `thinking` block. chatgpt.com sends none, because the
    /// Codex bodies alc builds ask for no reasoning summary.
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningSummaryTextDelta {
        output_index: u32,
        #[serde(default)]
        item_id: String,
        delta: String,
    },
    #[serde(rename = "response.completed")]
    Completed { response: ResponseObject },
    /// Sent when the turn stopped short (token cap, upstream cutoff). The
    /// Messages surface must map it to `stop_reason: "max_tokens"`, not to a
    /// clean stop.
    #[serde(rename = "response.incomplete")]
    Incomplete { response: ResponseObject },
    #[serde(rename = "response.failed")]
    Failed { response: ResponseObject },
    /// The upstream's own error frame, outside a response envelope.
    #[serde(rename = "error")]
    Error {
        #[serde(default)]
        error: Value,
    },
    /// Headers replayed into the stream on the WebSocket lane, where the
    /// client never saw the HTTP response headers.
    #[serde(rename = "codex.response.metadata")]
    Metadata {
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// Quota state. `rate_limits.limit_reached` with no credits is a terminal
    /// 429 and must be surfaced as one rather than silently emptying a stream.
    #[serde(rename = "codex.rate_limits")]
    RateLimits(Box<RateLimits>),
    /// Timing telemetry. Carries nothing a client needs; drop it.
    #[serde(rename = "responsesapi.websocket_timing")]
    WebsocketTiming,
    #[serde(other)]
    Other,
}

impl UpstreamEvent {
    /// Whether this event ends the turn.
    ///
    /// A surface has to know, because the stream does not always close after
    /// its last meaningful frame: the WebSocket-transcoded lane trails
    /// telemetry, and a connection that is being pooled upstream stays open.
    /// Waiting for EOF instead of for this would add the idle timeout to the
    /// end of every turn.
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. }
                | Self::Incomplete { .. }
                | Self::Failed { .. }
                | Self::Error { .. }
        )
    }
}

/// The `response` envelope carried by the lifecycle events.
///
/// Deliberately partial: the captured object has thirty-odd fields and alc
/// reads six. Unknown fields are ignored, so an upstream addition is a no-op.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ResponseObject {
    pub id: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub created_at: Option<u64>,
    /// `in_progress`, `completed`, `incomplete`, `failed`.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub error: Option<Value>,
}

/// Token counts, arriving only on the terminal event.
///
/// `input_tokens` here is the upstream's real figure. The Messages surface has
/// already sent `message_start` with a local estimate by the time it lands
/// (73 estimated against 138 actual, in the captured turn), which is why the
/// corrected numbers are re-sent on `message_delta`.
#[allow(dead_code)] // see UpstreamEvent's note on unread wire fields
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(crate) struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub input_tokens_details: Option<InputTokensDetails>,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// Cache reads and writes are included in the upstream's total input count.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(crate) struct InputTokensDetails {
    #[serde(default)]
    pub cached_tokens: Option<u64>,
    #[serde(default)]
    pub cache_write_tokens: Option<u64>,
}

/// An item of the response's output, on `output_item.added` / `.done`.
#[allow(dead_code)] // see UpstreamEvent's note on unread wire fields
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum OutputItem {
    /// A tool call. `call_id` is what the client answers with; `id` is the
    /// upstream's handle, and the two are different strings — the argument
    /// deltas key off `id`, the client's `tool_result` keys off `call_id`.
    #[serde(rename = "function_call")]
    FunctionCall {
        id: String,
        call_id: String,
        name: String,
        #[serde(default)]
        arguments: String,
        #[serde(default)]
        status: Option<String>,
    },
    #[serde(rename = "message")]
    Message {
        id: String,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        content: Vec<Value>,
        #[serde(default)]
        status: Option<String>,
    },
    #[serde(rename = "reasoning")]
    Reasoning {
        id: String,
        #[serde(default)]
        summary: Vec<Value>,
        #[serde(default)]
        encrypted_content: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[allow(dead_code)] // see UpstreamEvent's note on unread wire fields
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RateLimits {
    #[serde(default)]
    pub plan_type: Option<String>,
    #[serde(default)]
    pub rate_limits: Option<RateLimitWindows>,
    #[serde(default)]
    pub credits: Option<Credits>,
}

#[allow(dead_code)] // see UpstreamEvent's note on unread wire fields
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RateLimitWindows {
    #[serde(default)]
    pub allowed: Option<bool>,
    #[serde(default)]
    pub limit_reached: Option<bool>,
    #[serde(default)]
    pub primary: Option<RateLimitWindow>,
    #[serde(default)]
    pub secondary: Option<RateLimitWindow>,
}

#[allow(dead_code)] // see UpstreamEvent's note on unread wire fields
#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct RateLimitWindow {
    #[serde(default)]
    pub used_percent: f64,
    #[serde(default)]
    pub window_minutes: u64,
    #[serde(default)]
    pub reset_after_seconds: u64,
}

#[allow(dead_code)] // see UpstreamEvent's note on unread wire fields
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Credits {
    #[serde(default)]
    pub has_credits: bool,
    #[serde(default)]
    pub unlimited: bool,
    #[serde(default)]
    pub balance: Option<String>,
}

impl RateLimits {
    /// True when the account is out of quota with nothing to fall back on.
    ///
    /// Credits override an exhausted window: the event still says
    /// `limit_reached`, and the turn still succeeds.
    pub(crate) fn is_terminal(&self) -> bool {
        let reached = self
            .rate_limits
            .as_ref()
            .and_then(|windows| windows.limit_reached)
            .unwrap_or(false);
        let rescued = self
            .credits
            .as_ref()
            .is_some_and(|credits| credits.has_credits || credits.unlimited);
        reached && !rescued
    }

    /// When the exhausted window frees up: the latest reset among the windows
    /// at their limit, or among all of them when none says it is full.
    pub(crate) fn reset_after(&self) -> Option<Duration> {
        let windows = self.rate_limits.as_ref()?;
        let present: Vec<RateLimitWindow> = [windows.primary, windows.secondary]
            .into_iter()
            .flatten()
            .collect();
        let full: Vec<&RateLimitWindow> = present
            .iter()
            .filter(|window| window.used_percent >= 100.0)
            .collect();
        let candidates = if full.is_empty() {
            present.iter().collect()
        } else {
            full
        };
        candidates
            .into_iter()
            .map(|window| window.reset_after_seconds)
            .filter(|seconds| *seconds > 0)
            .max()
            .map(Duration::from_secs)
    }

    /// This state as the 429 it amounts to, in the words every surface has
    /// always used for it.
    pub(crate) fn refusal(&self) -> BridgeError {
        BridgeError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            QUOTA_EXHAUSTED,
        )
        .with_retry_after(self.reset_after())
    }
}

/// What a terminal `codex.rate_limits` frame is told as.
pub(crate) const QUOTA_EXHAUSTED: &str = "the ChatGPT plan's Codex quota is exhausted and the account has no \
     credits left; the window resets on its own, or `alc` can be pointed \
     at another provider";

// ---------------------------------------------------------------------------
// SSE framing
// ---------------------------------------------------------------------------

/// One parsed Server-Sent Events frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SseFrame {
    /// The `event:` line, absent on the WebSocket-transcoded lane.
    pub event: Option<String>,
    /// The joined `data:` lines.
    pub data: String,
}

/// Splits an SSE body into frames.
///
/// Shared rather than per-surface because all three read the same stream, and
/// because the two lanes frame differently: `event:` + `data:` over HTTP, bare
/// `data:` over the WebSocket transcode. Callers dispatch on the JSON `type`
/// field, so a missing `event:` line costs nothing.
pub(crate) fn parse_sse(body: &str) -> Vec<SseFrame> {
    let mut frames = Vec::new();
    let mut event: Option<String> = None;
    let mut data: Vec<&str> = Vec::new();

    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                frames.push(SseFrame {
                    event: event.take(),
                    data: data.join("\n"),
                });
                data.clear();
            }
            event = None;
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => event = Some(value.to_owned()),
            "data" => data.push(value),
            _ => {}
        }
    }
    if !data.is_empty() {
        frames.push(SseFrame {
            event,
            data: data.join("\n"),
        });
    }
    frames
}

/// Splits a *live* byte stream into frames.
///
/// [`parse_sse`] cannot do this alone: a chunk ends wherever TCP decided to
/// cut it, routinely mid-frame and sometimes mid-character. So the split
/// happens on bytes — the separator is ASCII and cannot appear inside a
/// multi-byte sequence, so a completed frame is always whole text — and the
/// decode happens afterwards, through the one parser.
#[derive(Debug, Default)]
pub(crate) struct SseDecoder {
    buffer: Vec<u8>,
    /// How far into `buffer` the search has already looked without finding a
    /// separator. Without it every chunk rescans the whole pending frame,
    /// which is quadratic on a turn that arrives one token per chunk — which
    /// is every turn.
    scanned: usize,
}

impl SseDecoder {
    pub(crate) fn pending_bytes(&self) -> usize {
        self.buffer.len()
    }

    /// Feeds one chunk and returns whatever frames it completed.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        loop {
            let from = self.scanned;
            let Some((end, next)) = frame_boundary(&self.buffer[from..]) else {
                // The separator is three bytes at its longest and can straddle
                // the join, so the next search resumes two bytes back.
                self.scanned = self.buffer.len().saturating_sub(2);
                return frames;
            };
            let text = String::from_utf8_lossy(&self.buffer[..from + end]).into_owned();
            self.buffer.drain(..from + next);
            self.scanned = 0;
            frames.extend(parse_sse(&text));
        }
    }

    /// Flushes a trailing frame that arrived without its blank line.
    ///
    /// Every captured stream terminates its last frame properly, but a
    /// connection cut between the final `data:` line and the separator would
    /// otherwise drop a `response.completed` on the floor and leave the
    /// surface reporting a turn that actually finished as a truncated one.
    pub(crate) fn finish(&mut self) -> Vec<SseFrame> {
        if self.buffer.is_empty() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&self.buffer).into_owned();
        self.buffer.clear();
        self.scanned = 0;
        parse_sse(&text)
    }
}

/// Where the first complete frame's text ends, and where the next one starts.
fn frame_boundary(buffer: &[u8]) -> Option<(usize, usize)> {
    buffer.iter().enumerate().find_map(|(index, byte)| {
        if *byte != b'\n' {
            return None;
        }
        match (buffer.get(index + 1), buffer.get(index + 2)) {
            (Some(&b'\n'), _) => Some((index, index + 2)),
            (Some(&b'\r'), Some(&b'\n')) => Some((index, index + 3)),
            _ => None,
        }
    })
}

/// One decoded upstream event, with the payload it came from.
///
/// The raw text rides along because [`UpstreamEvent::Other`] is otherwise
/// opaque: a surface meeting an event type nobody has modelled yet can at
/// least name it, and an `error` frame's detail lives in fields no struct here
/// claims.
#[derive(Debug, Clone)]
pub(crate) struct UpstreamFrame {
    pub raw: String,
    pub event: UpstreamEvent,
}

/// What one SSE frame turned out to be.
#[derive(Debug)]
enum Decoded {
    Event(Box<UpstreamFrame>),
    /// The `[DONE]` sentinel: nothing follows.
    End,
    /// A frame carrying no payload — a keepalive, or a comment.
    Empty,
}

/// Reads one frame.
///
/// `[DONE]` never appeared in the captured corpus, because a Codex turn ends
/// on `response.completed`, but it is how every other OpenAI-shaped stream
/// signs off and feeding it to `serde_json` would fail a turn that had already
/// succeeded.
fn decode_frame(frame: &SseFrame) -> Result<Decoded, BridgeError> {
    let data = frame.data.trim();
    if data.is_empty() {
        return Ok(Decoded::Empty);
    }
    if data == "[DONE]" {
        return Ok(Decoded::End);
    }
    let event = serde_json::from_str(data).map_err(|error| {
        BridgeError::upstream(
            StatusCode::BAD_GATEWAY,
            format!("chatgpt.com sent a stream frame that is not JSON: {error}"),
        )
    })?;
    Ok(Decoded::Event(Box::new(UpstreamFrame {
        raw: data.to_owned(),
        event,
    })))
}

/// A turn in progress, from whichever upstream the bridge serves.
///
/// `peeked` holds frames already read off the wire but not yet handed to the
/// surface: [`UpstreamStream::exhausted_quota`] reads the quota frames a
/// Codex stream may open with before deciding whether the turn is servable
/// at all. Empty on every path that never asks, which is every path without
/// a fallback.
pub(crate) struct UpstreamStream {
    source: Source,
    peeked: VecDeque<Option<Result<UpstreamFrame, BridgeError>>>,
}

/// Both boxed: each holds a live response and a decoder, and the enum would
/// otherwise be as large as the larger of them on every surface's stack.
enum Source {
    Codex(Box<CodexStream>),
    Api(Box<super::api::ApiStream>),
}

impl UpstreamStream {
    fn new(response: reqwest::Response, observation: Option<RequestObservation>) -> Self {
        Self::of(Source::Codex(Box::new(CodexStream::new(
            response,
            observation,
        ))))
    }

    pub(crate) fn api(stream: super::api::ApiStream) -> Self {
        Self::of(Source::Api(Box::new(stream)))
    }

    fn of(source: Source) -> Self {
        Self {
            source,
            peeked: VecDeque::new(),
        }
    }

    /// The next event, or `None` once the stream is spent. Both sources speak
    /// the same Responses events.
    pub(crate) async fn next(&mut self) -> Option<Result<UpstreamFrame, BridgeError>> {
        if let Some(frame) = self.peeked.pop_front() {
            return frame;
        }
        self.read().await
    }

    async fn read(&mut self) -> Option<Result<UpstreamFrame, BridgeError>> {
        match &mut self.source {
            Source::Codex(stream) => stream.next().await,
            Source::Api(stream) => stream.next().await,
        }
    }

    /// The quota refusal this stream opens with, if it opens with one.
    ///
    /// The WebSocket lane tells quota in-band, as a `codex.rate_limits` frame
    /// ahead of `response.created`, and a 200 carrying an exhausted plan is a
    /// 429 in all but status ([`RateLimits::is_terminal`]). Only the leading
    /// quota and metadata frames are read, plus the one after them; every
    /// frame read is kept and handed out again by [`Self::next`], so a stream
    /// that turns out to be servable reaches the surface exactly as it
    /// arrived. Nothing has been relayed to the client at this point, which
    /// is what makes the refusal safe to act on.
    pub(crate) async fn exhausted_quota(&mut self) -> Option<BridgeError> {
        loop {
            let frame = self.read().await;
            let refusal = match &frame {
                Some(Ok(UpstreamFrame {
                    event: UpstreamEvent::RateLimits(limits),
                    ..
                })) if limits.is_terminal() => Some(limits.refusal()),
                _ => None,
            };
            if refusal.is_some() {
                return refusal;
            }
            let leading = matches!(
                &frame,
                Some(Ok(UpstreamFrame {
                    event: UpstreamEvent::RateLimits(_) | UpstreamEvent::Metadata { .. },
                    ..
                }))
            );
            let spent = frame.is_none();
            self.peeked.push_back(frame);
            if !leading || spent {
                return None;
            }
        }
    }
}

/// A Codex turn in progress: chatgpt.com's SSE, decoded as the bytes land.
struct CodexStream {
    response: reqwest::Response,
    decoder: SseDecoder,
    ready: VecDeque<SseFrame>,
    finished: bool,
    observation: Option<Box<StreamObservation>>,
}

impl CodexStream {
    fn new(response: reqwest::Response, observation: Option<RequestObservation>) -> Self {
        Self {
            response,
            decoder: SseDecoder::default(),
            ready: VecDeque::new(),
            finished: false,
            observation: observation.map(|request| Box::new(StreamObservation::new(request))),
        }
    }

    /// The next event, or `None` once the stream is spent.
    ///
    /// An event type this bridge has never seen arrives as
    /// [`UpstreamEvent::Other`] rather than as an error — upstream adds types
    /// without warning, and a turn it answered correctly must not fail on one.
    /// A frame that is not JSON at all is a different thing and does fail,
    /// because past that point nothing downstream can be trusted.
    async fn next(&mut self) -> Option<Result<UpstreamFrame, BridgeError>> {
        loop {
            while let Some(frame) = self.ready.pop_front() {
                match decode_frame(&frame) {
                    Ok(Decoded::Event(frame)) => return Some(Ok(*frame)),
                    Ok(Decoded::End) => self.finished = true,
                    Ok(Decoded::Empty) => {}
                    Err(error) => {
                        self.finished = true;
                        return Some(Err(error));
                    }
                }
            }
            if self.finished {
                return None;
            }
            match tokio::time::timeout(BODY_IDLE_TIMEOUT, self.response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    if let Some(observation) = &mut self.observation {
                        observation.push(&chunk);
                    }
                    let frames = self.decoder.push(&chunk);
                    self.ready.extend(frames);
                }
                Ok(Ok(None)) => {
                    self.finished = true;
                    if let Some(observation) = &mut self.observation {
                        observation.eof();
                    }
                    let frames = self.decoder.finish();
                    self.ready.extend(frames);
                }
                Ok(Err(error)) => {
                    self.finished = true;
                    if let Some(observation) = &self.observation {
                        observation.request.finish(Outcome::Truncated);
                    }
                    return Some(Err(BridgeError::upstream(
                        StatusCode::BAD_GATEWAY,
                        format!("the Codex stream broke: {}", describe(&error)),
                    )));
                }
                Err(_) => {
                    self.finished = true;
                    if let Some(observation) = &self.observation {
                        observation.request.finish(Outcome::TimedOut);
                    }
                    return Some(Err(BridgeError::new(
                        StatusCode::GATEWAY_TIMEOUT,
                        "api_error",
                        format!(
                            "chatgpt.com sent nothing for {}s; the Codex stream is stalled",
                            BODY_IDLE_TIMEOUT.as_secs()
                        ),
                    )));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// The header set observed on every captured HTTP-lane call, and nothing else.
///
/// `originator` and `user-agent` both carry [`USER_AGENT`] because Codex gates
/// the cheaper `responses-lite` behaviour on recognising its own CLI in both.
/// The lite header is what selects the lane on this transport — the capture
/// carries it on a request whose body had no `client_metadata` at all — which
/// is why it is [`Lane`]'s decision and not a constant. Every other header is
/// the same on both lanes.
pub(crate) fn request_headers(
    credentials: &Credentials,
    auth_file: &Path,
    streaming: bool,
    lane: Lane,
    affinity: Option<&RequestAffinity>,
) -> Result<HeaderMap, BridgeError> {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "accept",
        HeaderValue::from_static(if streaming {
            "text/event-stream"
        } else {
            "application/json"
        }),
    );
    headers.insert("user-agent", HeaderValue::from_static(USER_AGENT));
    headers.insert("originator", HeaderValue::from_static(USER_AGENT));
    headers.insert("openai-beta", HeaderValue::from_static(OPENAI_BETA));
    headers.insert(
        "x-codex-beta-features",
        HeaderValue::from_static(CODEX_BETA_FEATURES),
    );
    if lane == Lane::Lite {
        headers.insert(RESPONSES_LITE_HEADER, HeaderValue::from_static("true"));
    }
    headers.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {}", credentials.access_token)).map_err(|_| {
            BridgeError::auth(format!(
                "the stored Codex access token cannot be sent as a header; run {}",
                codex_login_command(auth_file)
            ))
        })?,
    );
    // Codex refuses a request without this even when the bearer token is
    // good, so a credential set that lacks it is worth naming here rather than
    // relaying a 400 that says nothing about credentials.
    let account_id = credentials.account_id.as_deref().ok_or_else(|| {
        BridgeError::auth(format!(
            "the Codex credentials carry no ChatGPT account id; run {} to refresh them",
            codex_login_command(auth_file)
        ))
    })?;
    headers.insert(
        "chatgpt-account-id",
        HeaderValue::from_str(account_id).map_err(|_| {
            BridgeError::auth("the stored ChatGPT account id cannot be sent as a header")
        })?,
    );
    if let Some(affinity) = affinity {
        affinity.apply_headers(&mut headers).map_err(|message| {
            BridgeError::new(StatusCode::INTERNAL_SERVER_ERROR, "api_error", message)
        })?;
    }
    Ok(headers)
}

/// Posts a body to chatgpt.com and hands back whatever it answered, refusal
/// included.
///
/// Deliberately does not judge the status: `/v1/responses` is a passthrough
/// and its clients are owed the server's own verdict, byte for byte. Callers
/// that translate use [`send`], which does judge it.
pub(crate) async fn post(
    state: &BridgeState,
    body: Bytes,
    streaming: bool,
    lane: Lane,
) -> Result<reqwest::Response, BridgeError> {
    let super::Upstream::Codex(auth) = &state.upstream else {
        return Err(BridgeError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "api_error",
            "a bridge on another upstream reached the Codex transport; this is an alc bug - please report it",
        ));
    };
    post_with_affinity(state, auth, body, streaming, lane, None).await
}

async fn post_with_affinity(
    state: &BridgeState,
    auth: &super::auth::AuthManager,
    body: Bytes,
    streaming: bool,
    lane: Lane,
    affinity: Option<&RequestAffinity>,
) -> Result<reqwest::Response, BridgeError> {
    // A fallback can use a different login from the bridge's primary profile.
    let headers = |credentials: &Credentials| {
        request_headers(credentials, auth.display_path(), streaming, lane, affinity)
    };
    let credentials = auth.credentials(&state.http).await?;
    let response = post_once(state, headers(&credentials)?, body.clone()).await?;
    if response.status() != StatusCode::UNAUTHORIZED {
        return Ok(response);
    }
    // A token that passed the local expiry check can still be refused: revoked
    // upstream, or rotated by another Codex process since this one cached it.
    // One forced rotation and one retry is the difference between a session
    // that keeps working and a turn the user has to type again.
    let refreshed = auth
        .force_refresh(&state.http, Some(&credentials.access_token))
        .await?;
    post_once(state, headers(&refreshed)?, body).await
}

/// Sends a translated request and hands back the events it produced.
///
/// Always streams, whatever the client asked for: the surfaces aggregate a
/// non-streaming answer themselves, because upstream's non-streaming mode
/// returns the same content later with nothing to show in the meantime.
pub(crate) fn observation(
    state: &BridgeState,
    model: &str,
    client_streaming: bool,
    downstream_message: Option<&str>,
    output_basis: OutputBasis,
) -> Option<RequestObservation> {
    state.ledger.as_ref().map(|ledger| {
        let request = RequestObservation::new(
            std::sync::Arc::clone(ledger),
            model,
            client_streaming,
            WireProtocol::Responses,
            output_basis,
        );
        if let Some(id) = downstream_message {
            request.add_id("messages", id);
        }
        request
    })
}

pub(crate) async fn send_with_affinity(
    state: &BridgeState,
    request: UpstreamRequest,
    affinity: Option<&RequestAffinity>,
    observed: Option<RequestObservation>,
) -> Result<UpstreamStream, BridgeError> {
    if let Some(failover) = &state.failover {
        return super::failover::send(state, failover, request, affinity, observed).await;
    }
    send_on(state, &state.upstream, request, affinity, observed).await
}

/// Sends a translated request to `upstream`, which is the bridge's own on
/// every path but a failover's ([`super::failover`]).
pub(crate) async fn send_on(
    state: &BridgeState,
    upstream: &super::Upstream,
    request: UpstreamRequest,
    affinity: Option<&RequestAffinity>,
    observed: Option<RequestObservation>,
) -> Result<UpstreamStream, BridgeError> {
    let auth = match upstream {
        super::Upstream::Api(api) => return super::api::send(state, api, request, observed).await,
        super::Upstream::Codex(auth) => auth,
    };
    let request = request.over_http();
    let body = serde_json::to_vec(&request).map_err(|error| {
        BridgeError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "api_error",
            format!(
                "could not serialise the Codex request for {}: {error}",
                request.model
            ),
        )
    })?;
    let response = match post_with_affinity(
        state,
        auth,
        Bytes::from(body),
        true,
        Lane::Lite,
        affinity,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if let Some(observation) = &observed {
                observation.finish(if error.status == StatusCode::GATEWAY_TIMEOUT {
                    Outcome::TimedOut
                } else {
                    Outcome::Failed
                });
            }
            return Err(error);
        }
    };
    let status = response.status();
    if !status.is_success() {
        if let Some(observation) = &observed {
            observation.finish(Outcome::Failed);
        }
        let headers = response.headers().clone();
        let body = response.bytes().await.unwrap_or_default();
        return Err(
            status_error(status, &body, auth.display_path()).with_retry_after(
                super::failover::retry_hint(
                    status,
                    &headers,
                    &body,
                    crate::usage::ledger::now_unix(),
                ),
            ),
        );
    }
    Ok(UpstreamStream::new(response, observed))
}

async fn post_once(
    state: &BridgeState,
    headers: HeaderMap,
    body: Bytes,
) -> Result<reqwest::Response, BridgeError> {
    let request = state
        .http
        .client
        .post(CODEX_RESPONSES_URL)
        .headers(headers)
        .body(body);
    match tokio::time::timeout(HEADER_TIMEOUT, request.send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(BridgeError::new(
            StatusCode::BAD_GATEWAY,
            "api_error",
            format!(
                "could not reach chatgpt.com: {}",
                state.http.describe(error)
            ),
        )),
        Err(_) => Err(BridgeError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "api_error",
            format!(
                "chatgpt.com did not answer within {}s",
                HEADER_TIMEOUT.as_secs()
            ),
        )),
    }
}

/// Turns a refused response into an error that names the refusal.
///
/// The status is relayed rather than flattened into a 500, and the taxonomy
/// follows it: agents retry a `rate_limit_error` and re-authenticate on an
/// `authentication_error`, so mislabelling either turns a recoverable refusal
/// into an abandoned session.
pub(crate) fn status_error(status: StatusCode, body: &[u8], auth_file: &Path) -> BridgeError {
    let detail = error_message(body)
        .unwrap_or_else(|| format!("chatgpt.com refused the request with status {status}"));
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => BridgeError::new(
            status,
            "authentication_error",
            format!(
                "{detail} (if this persists, run {})",
                codex_login_command(auth_file)
            ),
        ),
        StatusCode::TOO_MANY_REQUESTS => BridgeError::new(status, "rate_limit_error", detail),
        _ => BridgeError::upstream(status, detail),
    }
}

/// Digs the server's own words out of a refusal.
///
/// It spells its complaint four ways, and which arrives depends on how far the
/// request got: `{"detail": …}` from the endpoint's own validation (both
/// captured `/v1/responses` refusals are this), `{"error":{"message": …}}`
/// from the model gateway, a bare `{"message": …}` from the edge, and — when
/// the request was accepted and then failed — an `error` frame inside a body
/// that had already returned 200.
///
/// Falling back to the raw text is the point of the last branch: an HTML error
/// page from an intercepting proxy is ugly, but "your requests are being
/// filtered" told plainly beats a bridge inventing "the upstream failed".
pub(crate) fn error_message(body: &[u8]) -> Option<String> {
    if let Ok(value) = serde_json::from_slice::<Value>(body)
        && let Some(message) = json_error_message(&value)
    {
        return Some(message);
    }
    let text = std::str::from_utf8(body).ok()?;
    for frame in parse_sse(text) {
        if let Ok(value) = serde_json::from_str::<Value>(&frame.data)
            && let Some(message) = json_error_message(&value)
        {
            return Some(message);
        }
    }
    let text = text.trim();
    (!text.is_empty()).then(|| truncate(text, 200))
}

/// The pointers a Codex refusal has been observed to put its reason behind, in
/// the order of how specific each one is.
fn json_error_message(value: &Value) -> Option<String> {
    [
        "/error/message",
        "/response/error/message",
        "/detail",
        "/message",
        "/error",
    ]
    .into_iter()
    .find_map(|pointer| match value.pointer(pointer) {
        Some(Value::String(message)) if !message.trim().is_empty() => Some(message.clone()),
        _ => None,
    })
}

/// A `reqwest::Error` displays as "error sending request"; the reason — DNS,
/// TLS, refused, reset — is one or more `source`s below it, and that reason is
/// the whole of what a stuck user needs.
fn describe(error: &dyn std::error::Error) -> String {
    let mut parts = vec![error.to_string()];
    let mut source = error.source();
    while let Some(inner) = source {
        parts.push(inner.to_string());
        source = inner.source();
    }
    parts.join(": ")
}

/// Bounds a relayed message so an HTML page cannot become the error.
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::fixtures::Case;
    use serde_json::json;

    #[test]
    fn a_reasoning_item_with_null_or_absent_encrypted_content_reads_as_unsigned() {
        for item in [
            json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": null}),
            json!({"type": "reasoning", "id": "rs_1", "summary": []}),
        ] {
            let parsed: InputItem = serde_json::from_value(item).unwrap();
            match parsed {
                InputItem::Reasoning {
                    encrypted_content, ..
                } => assert_eq!(encrypted_content, ""),
                other => panic!("not a reasoning item: {other:?}"),
            }
        }
    }

    #[test]
    fn usage_keeps_optional_cache_details_and_inclusive_totals() {
        for (details, expected) in [
            (None, None),
            (Some(Value::Null), None),
            (Some(json!({})), Some((None, None))),
            (
                Some(json!({"cached_tokens": null, "cache_write_tokens": null})),
                Some((None, None)),
            ),
            (
                Some(json!({"cached_tokens": 0, "cache_write_tokens": 0})),
                Some((Some(0), Some(0))),
            ),
            (Some(json!({"cached_tokens": 60})), Some((Some(60), None))),
            (
                Some(json!({"cache_write_tokens": 20})),
                Some((None, Some(20))),
            ),
            (
                Some(json!({"cached_tokens": 60, "cache_write_tokens": 20, "future_counter": 5})),
                Some((Some(60), Some(20))),
            ),
        ] {
            let mut raw = json!({"input_tokens": 100, "output_tokens": 9, "total_tokens": 109});
            if let Some(details) = details {
                raw["input_tokens_details"] = details;
            }
            let usage: Usage = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(usage.input_tokens, 100);
            assert_eq!(usage.output_tokens, 9);
            assert_eq!(usage.total_tokens, 109);
            assert_eq!(
                usage
                    .input_tokens_details
                    .map(|details| (details.cached_tokens, details.cache_write_tokens)),
                expected,
                "{raw}"
            );
        }
    }

    #[test]
    fn the_websocket_lane_frames_without_an_event_line() {
        let frames = parse_sse(&Case::load("messages-tool-call-streaming").upstream_sse());
        assert!(frames.iter().all(|frame| frame.event.is_none()));
        assert_eq!(frames.len(), 17);
    }

    #[test]
    fn the_http_lane_frames_with_one() {
        let frames = parse_sse(&Case::load("chat-completions-nonstreaming").upstream_sse());
        assert_eq!(
            frames.first().unwrap().event.as_deref(),
            Some("response.created")
        );
        assert_eq!(frames.len(), 10);
    }

    #[test]
    fn every_captured_event_parses_into_the_enum() {
        for name in [
            "messages-tool-call-streaming",
            "chat-completions-nonstreaming",
        ] {
            for frame in parse_sse(&Case::load(name).upstream_sse()) {
                let event: UpstreamEvent = serde_json::from_str(&frame.data)
                    .unwrap_or_else(|error| panic!("{name}: {error}: {}", frame.data));
                assert!(
                    !matches!(event, UpstreamEvent::Other),
                    "{name}: unmodelled event type in {}",
                    frame.data
                );
            }
        }
    }

    /// The one hook both translating surfaces share, replayed against the
    /// real captured turns so the numbers it records are the ones chatgpt.com
    /// actually sent.
    #[test]
    fn the_ledger_records_the_usage_of_every_captured_turn() {
        for (name, input, output) in [
            ("chat-completions-nonstreaming", 12, 6),
            ("messages-tool-call-streaming", 138, 21),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ledger = crate::usage::ledger::Ledger::new(
                dir.path().join(crate::usage::ledger::LEDGER_FILE),
                crate::config::Agent::Claude,
                "codex".to_owned(),
                crate::config::ProviderKind::Codex,
                None,
            );
            let observed = RequestObservation::new(
                std::sync::Arc::new(ledger),
                "fallback-model",
                name != "chat-completions-nonstreaming",
                WireProtocol::Responses,
                OutputBasis::NonReasoning,
            );
            let mut stream = StreamObservation::new(observed);
            stream.push_at(Case::load(name).upstream_sse().as_bytes(), 1000);
            stream.eof();

            let records = crate::usage::ledger::read_records(dir.path()).records;
            assert_eq!(records.len(), 1, "{name}");
            assert_eq!(records[0].outcome, Outcome::Completed, "{name}");
            assert_eq!(
                records[0].metrics().ttft_ms.is_some(),
                name != "chat-completions-nonstreaming"
            );
            assert!(records[0].ids.iter().any(|id| id.protocol == "responses"));
            let summary = crate::usage::ledger::summarise(dir.path());
            assert_eq!(summary.rows.len(), 1, "{name}");
            assert_eq!(summary.rows[0].turns, 1, "{name}");
            assert_eq!(summary.rows[0].input_tokens, input, "{name}");
            assert_eq!(summary.rows[0].output_tokens, output, "{name}");
        }
    }

    #[test]
    fn the_captured_stream_records_a_real_token_time_span() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = crate::usage::ledger::Ledger::new(
            dir.path().join(crate::usage::ledger::LEDGER_FILE),
            crate::config::Agent::Claude,
            "codex".to_owned(),
            crate::config::ProviderKind::Codex,
            None,
        );
        let observed = RequestObservation::new(
            std::sync::Arc::new(ledger),
            "fallback-model",
            true,
            WireProtocol::Responses,
            OutputBasis::NonReasoning,
        );
        let mut stream = StreamObservation::new(observed);
        for (index, frame) in parse_sse(&Case::load("messages-tool-call-streaming").upstream_sse())
            .into_iter()
            .enumerate()
        {
            let wire = format!("data: {}\n\n", frame.data);
            stream.push_at(wire.as_bytes(), (index as u64 + 1) * 100_000);
        }
        stream.eof();
        let records = crate::usage::ledger::read_records(dir.path()).records;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, Outcome::Completed);
        let metrics = records[0].metrics();
        assert!(metrics.ttft_ms.is_some_and(|value| value > 0.0));
        assert!(metrics.e2e_tps.is_some_and(|value| value > 0.0));
        assert!(metrics.stream_tps.is_some_and(|value| value > 0.0));
        assert_eq!(metrics.stream_output_basis, OutputBasis::NonReasoning);
        let timing = records[0].timing.as_ref().unwrap();
        assert!(timing.terminal_us > timing.first_visible_us);
    }

    fn codex_stream(body: String) -> UpstreamStream {
        let response = axum::http::Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(body)
            .unwrap();
        UpstreamStream::new(reqwest::Response::from(response), None)
    }

    /// The captured stream opens with a quota frame that has room left: it
    /// is read, kept, and handed out again exactly as it came.
    #[tokio::test]
    async fn a_stream_with_quota_left_is_relayed_untouched_after_the_look() {
        let sse = Case::load("messages-tool-call-streaming").upstream_sse();
        let expected: Vec<String> = parse_sse(&sse)
            .into_iter()
            .map(|frame| frame.data)
            .collect();
        let mut stream = codex_stream(sse);
        assert!(stream.exhausted_quota().await.is_none());
        let mut seen = Vec::new();
        while let Some(frame) = stream.next().await {
            seen.push(frame.unwrap().raw);
        }
        assert_eq!(seen, expected);
    }

    #[tokio::test]
    async fn a_stream_that_opens_on_an_exhausted_plan_is_a_429_with_its_reset() {
        let frame = json!({"type": "codex.rate_limits", "plan_type": "plus",
            "rate_limits": {"allowed": false, "limit_reached": true,
                "primary": {"used_percent": 100, "window_minutes": 300, "reset_after_seconds": 7200},
                "secondary": {"used_percent": 60, "window_minutes": 10080, "reset_after_seconds": 400000}},
            "credits": {"has_credits": false, "unlimited": false, "balance": "0"}});
        let mut stream = codex_stream(format!(
            "data: {frame}\n\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"r\"}}}}\n\n"
        ));
        let refusal = stream.exhausted_quota().await.unwrap();
        assert_eq!(refusal.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refusal.kind, "rate_limit_error");
        assert_eq!(refusal.retry_after, Some(Duration::from_secs(7200)));

        // Credits rescue an exhausted window, as they always have.
        let mut rescued = frame.clone();
        rescued["credits"]["has_credits"] = json!(true);
        let mut stream = codex_stream(format!("data: {rescued}\n\n"));
        assert!(stream.exhausted_quota().await.is_none());
        assert!(matches!(
            stream.next().await.unwrap().unwrap().event,
            UpstreamEvent::RateLimits(_)
        ));
        assert!(stream.next().await.is_none());
    }

    #[test]
    fn the_captured_upstream_requests_round_trip_unchanged() {
        for name in [
            "messages-tool-call-streaming",
            "chat-completions-nonstreaming",
        ] {
            let captured = Case::load(name).upstream_request();
            let parsed: UpstreamRequest = serde_json::from_value(captured.clone()).unwrap();
            assert_eq!(serde_json::to_value(&parsed).unwrap(), captured, "{name}");
        }
    }

    fn credentials() -> Credentials {
        Credentials {
            access_token: "token".to_owned(),
            refresh_token: "refresh".to_owned(),
            account_id: Some("acct-1".to_owned()),
            expires_at_ms: u64::MAX,
        }
    }

    fn header(headers: &HeaderMap, name: &str) -> String {
        headers
            .get(name)
            .unwrap_or_else(|| panic!("no {name} header"))
            .to_str()
            .expect("the header is text")
            .to_owned()
    }

    #[test]
    fn the_upstream_headers_are_the_set_the_capture_shows() {
        let file = Path::new("test/auth.json");
        let headers = request_headers(&credentials(), file, true, Lane::Lite, None).unwrap();
        let metadata = Case::load("chat-completions-nonstreaming").upstream_metadata();
        let captured = metadata["headers"].as_object().unwrap();

        let mut sent: Vec<&str> = headers.keys().map(|name| name.as_str()).collect();
        sent.sort_unstable();
        let mut expected: Vec<&str> = captured.keys().map(String::as_str).collect();
        expected.sort_unstable();
        assert_eq!(sent, expected);

        for (name, value) in captured {
            let captured_value = value.as_str().unwrap();
            // The capture masked the two secrets and left everything else
            // verbatim, so everything else has to match exactly.
            if captured_value.starts_with("[redacted") {
                continue;
            }
            assert_eq!(header(&headers, name), captured_value, "{name}");
        }
        assert_eq!(header(&headers, "authorization"), "Bearer token");
        assert_eq!(header(&headers, "chatgpt-account-id"), "acct-1");
    }

    #[test]
    fn affinity_adds_current_codex_session_and_thread_headers() {
        let affinity = RequestAffinity {
            cache_key: "session-a".to_owned(),
            thread_id: "agent-a".to_owned(),
        };
        let file = Path::new("test/auth.json");
        let headers =
            request_headers(&credentials(), file, true, Lane::Lite, Some(&affinity)).unwrap();
        assert_eq!(header(&headers, "session-id"), "session-a");
        assert_eq!(header(&headers, "thread-id"), "agent-a");
        assert_eq!(header(&headers, "x-client-request-id"), "agent-a");
        assert!(headers.get("session_id").is_none());

        let stateless = request_headers(&credentials(), file, true, Lane::Lite, None).unwrap();
        for name in ["session-id", "thread-id", "x-client-request-id"] {
            assert!(stateless.get(name).is_none(), "{name}");
        }
    }

    #[test]
    fn a_non_streaming_call_asks_for_json_rather_than_events() {
        let metadata = Case::load("responses-passthrough-input-list").upstream_metadata();
        assert_eq!(metadata["headers"]["accept"], "application/json");
        let file = Path::new("test/auth.json");
        let headers = request_headers(&credentials(), file, false, Lane::Lite, None).unwrap();
        assert_eq!(header(&headers, "accept"), "application/json");
    }

    /// The lite header is the *only* difference between the lanes, and it is
    /// the one the passthrough surface cannot afford: with it set, chatgpt.com
    /// demands two more fields in a body that surface did not write.
    #[test]
    fn the_plain_lane_differs_from_the_lite_one_by_exactly_the_lite_header() {
        let file = Path::new("test/auth.json");
        let lite = request_headers(&credentials(), file, true, Lane::Lite, None).unwrap();
        let plain = request_headers(&credentials(), file, true, Lane::Plain, None).unwrap();
        assert!(plain.get(RESPONSES_LITE_HEADER).is_none());
        let mut dropped: Vec<&str> = lite
            .keys()
            .map(|name| name.as_str())
            .filter(|name| plain.get(*name).is_none())
            .collect();
        dropped.sort_unstable();
        assert_eq!(dropped, [RESPONSES_LITE_HEADER]);
        for (name, value) in &plain {
            assert_eq!(lite.get(name), Some(value), "{name}");
        }
    }

    #[test]
    fn an_invalid_token_header_names_the_codex_login_for_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let mut credentials = credentials();
        credentials.access_token = "invalid\ntoken".to_owned();
        let error = request_headers(&credentials, &file, true, Lane::Lite, None).unwrap_err();
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            error.message,
            format!(
                "the stored Codex access token cannot be sent as a header; run `codex login` with CODEX_HOME set to {}",
                dir.path().display()
            )
        );
    }

    #[test]
    fn credentials_without_an_account_id_are_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let mut credentials = credentials();
        credentials.account_id = None;
        let error = request_headers(&credentials, &file, true, Lane::Lite, None).unwrap_err();
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            error.message,
            format!(
                "the Codex credentials carry no ChatGPT account id; run `codex login` with CODEX_HOME set to {} to refresh them",
                dir.path().display()
            )
        );
    }

    #[test]
    fn the_websocket_body_is_reframed_for_the_http_lane() {
        let captured = Case::load("messages-tool-call-streaming").upstream_request();
        let request: UpstreamRequest = serde_json::from_value(captured).unwrap();
        assert_eq!(request.kind.as_deref(), Some("response.create"));

        let framed = serde_json::to_value(request.over_http()).unwrap();
        assert!(framed.get("type").is_none());
        assert_eq!(framed["stream"], true);
        assert_eq!(framed["client_metadata"], json!({ "lite": "true" }));
        // Everything the transport does not own survives the re-framing.
        assert_eq!(framed["store"], false);
        assert_eq!(framed["input"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn reframing_a_body_that_is_already_http_changes_nothing() {
        let captured = Case::load("chat-completions-nonstreaming").upstream_request();
        let request: UpstreamRequest = serde_json::from_value(captured.clone()).unwrap();
        assert_eq!(serde_json::to_value(request.over_http()).unwrap(), captured);
    }

    #[test]
    fn a_stream_cut_into_chunks_decodes_to_the_same_frames() {
        for name in [
            "messages-tool-call-streaming",
            "chat-completions-nonstreaming",
        ] {
            let body = Case::load(name).upstream_sse();
            let whole = parse_sse(&body);
            for size in [1, 7, 64, 4096] {
                let mut decoder = SseDecoder::default();
                let mut frames = Vec::new();
                for chunk in body.as_bytes().chunks(size) {
                    frames.extend(decoder.push(chunk));
                }
                frames.extend(decoder.finish());
                assert_eq!(frames, whole, "{name} in {size}-byte chunks");
            }
        }
    }

    #[test]
    fn a_final_frame_with_no_blank_line_after_it_is_still_delivered() {
        let mut decoder = SseDecoder::default();
        assert!(
            decoder
                .push(b"data: {\"type\":\"response.completed\"")
                .is_empty()
        );
        let frames = decoder.push(b",\"response\":{\"id\":\"resp_1\"}}");
        assert!(frames.is_empty());
        let frames = decoder.finish();
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            decode_frame(&frames[0]).unwrap(),
            Decoded::Event(_)
        ));
    }

    #[test]
    fn a_refusal_is_reported_in_the_servers_own_words() {
        for (name, detail) in [
            (
                "responses-passthrough-input-list",
                "Store must be set to false",
            ),
            ("responses-passthrough-input-string", "Input must be a list"),
        ] {
            let body = serde_json::to_vec(&Case::load(name).upstream_body()).unwrap();
            assert_eq!(error_message(&body).as_deref(), Some(detail), "{name}");
            let error = status_error(StatusCode::BAD_REQUEST, &body, Path::new("test/auth.json"));
            assert_eq!(error.status, StatusCode::BAD_REQUEST);
            assert_eq!(error.message, detail, "{name}");
        }
    }

    #[test]
    fn a_refusal_that_arrived_as_a_stream_frame_still_names_its_reason() {
        let body = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"model not found\"}}\n\n";
        assert_eq!(error_message(body).as_deref(), Some("model not found"));

        // The other spelling: a turn that started, then failed inside its own
        // response envelope after the status line said 200.
        let failed = br#"data: {"type":"response.failed","response":{"id":"resp_1","error":{"message":"the model stopped responding"}}}

"#;
        assert_eq!(
            error_message(failed).as_deref(),
            Some("the model stopped responding")
        );
    }

    #[test]
    fn a_refusal_that_is_not_json_at_all_is_relayed_rather_than_paraphrased() {
        let error = status_error(
            StatusCode::BAD_GATEWAY,
            b"<html>blocked by policy</html>",
            Path::new("test/auth.json"),
        );
        assert!(
            error.message.contains("blocked by policy"),
            "{}",
            error.message
        );
        // An error page long enough to flood a client's log is cut short.
        let long = "x".repeat(5_000);
        assert!(error_message(long.as_bytes()).unwrap().chars().count() <= 201);
    }

    #[test]
    fn an_expired_token_is_refused_as_an_auth_problem_naming_the_fix() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            let error = status_error(
                status,
                br#"{"error":{"message":"Missing or invalid token"}}"#,
                &file,
            );
            assert_eq!(error.kind, "authentication_error");
            assert_eq!(
                error.message,
                format!(
                    "Missing or invalid token (if this persists, run `codex login` with CODEX_HOME set to {})",
                    dir.path().display()
                )
            );
        }
    }

    #[test]
    fn ultra_effort_is_clamped_to_the_ladder_upstream_accepts() {
        assert_eq!(Effort::from(ReasoningEffort::Ultra), Effort::Max);
        assert_eq!(Effort::from(ReasoningEffort::Max), Effort::Max);
        assert_eq!(
            serde_json::to_value(Effort::from(ReasoningEffort::Medium)).unwrap(),
            "medium"
        );
    }

    #[test]
    fn each_captured_stream_ends_on_exactly_one_terminal_event() {
        for name in [
            "messages-tool-call-streaming",
            "chat-completions-nonstreaming",
        ] {
            let body = Case::load(name).upstream_sse();
            let events: Vec<UpstreamEvent> = parse_sse(&body)
                .iter()
                .map(|frame| serde_json::from_str(&frame.data).unwrap())
                .collect();
            assert_eq!(
                events.iter().filter(|event| event.is_terminal()).count(),
                1,
                "{name}"
            );
            assert!(events.last().unwrap().is_terminal(), "{name}");
        }
    }

    #[test]
    fn the_done_sentinel_ends_a_stream_instead_of_failing_it() {
        let frames = parse_sse("data: [DONE]\n\n");
        assert!(matches!(decode_frame(&frames[0]).unwrap(), Decoded::End));
    }

    #[test]
    fn an_event_type_nobody_has_modelled_is_carried_rather_than_refused() {
        let frames = parse_sse("data: {\"type\":\"codex.something.new\",\"n\":1}\n\n");
        let Decoded::Event(frame) = decode_frame(&frames[0]).unwrap() else {
            panic!("an unknown event must still decode");
        };
        assert!(matches!(frame.event, UpstreamEvent::Other));
        assert!(!frame.event.is_terminal());
        // The payload survives, so a surface can say what it dropped.
        assert!(frame.raw.contains("codex.something.new"));
    }

    #[test]
    fn a_frame_that_is_not_json_fails_the_stream() {
        let frames = parse_sse("data: not json\n\n");
        let error = decode_frame(&frames[0]).unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        assert!(error.message.contains("not JSON"), "{}", error.message);
    }
}
