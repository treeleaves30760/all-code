//! `POST /v1/messages` and `POST /v1/messages/count_tokens` — Claude Code.
//!
//! The only surface where the model is not pinned: Claude Code switches model
//! and reasoning effort per request, so both come out of the body and
//! [`BridgeConfig::effort`](super::BridgeConfig::effort) is always `None` here.
//!
//! Everything in this file is measured against the
//! `messages-tool-call-streaming` fixture: an Anthropic request carrying one
//! tool and a system prompt, the upstream request it became, the SSE that came
//! back, and — in `events/*-050-downstream-event.json` — the exact Anthropic
//! stream the working bridge emitted from it. That last set is the golden
//! output; reproducing it is what "correct" means for this file.
//!
//! Two shapes of that capture decide the design of everything below.
//!
//! The upstream stream is not one event per Anthropic frame. Five upstream
//! events produced `message_start`, three `ping`s and one
//! `content_block_start`, because `message_start` is emitted lazily in front of
//! whatever the first client-visible frame turns out to be, and every
//! lifecycle event that carries nothing a client can use becomes a `ping` so a
//! silent model does not look like a dead socket. So [`Turn`] carries the
//! state and yields a list per event, rather than a pure function doing it.
//!
//! And the two token figures in that stream disagree on purpose: 73 on
//! `message_start`, 138 on `message_delta`. The first is this file's own
//! estimate, made before a single upstream byte has arrived, and the second is
//! what the model actually charged. Claude Code reads the first to draw a
//! context meter and the second to decide when to compact.

mod request;
mod response;
#[cfg(test)]
mod test_support;
mod tokens;
mod translate;
mod turn;

pub(crate) use request::{ContentBlock, Message, MessagesRequest, SystemPrompt, ToolDefinition};
// Named nowhere outside `request` today; re-exported so that every path the
// single-file module offered still resolves.
#[allow(unused_imports)]
pub(crate) use request::MessageContent;
pub(crate) use response::{
    ContentDelta, CountTokensResponse, MessageDelta, MessagesEvent, MessagesResponse, MessagesUsage,
};
pub(crate) use tokens::estimate_input_tokens;
pub(crate) use translate::to_upstream;
pub(crate) use turn::Turn;
use turn::collect;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;

use super::affinity::RequestAffinity;
use super::upstream;
use super::{BridgeError, BridgeState, sse_frame};

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Replaces a Claude model id with the Codex model of the same tier, when this
/// bridge serves Claude Code. See [`super::tiers`].
fn serve_codex_model(config: &super::BridgeConfig, request: &mut MessagesRequest) {
    if let Some(served) = config
        .claude_tiers
        .as_ref()
        .and_then(|tiers| tiers.serve_as(&request.model))
    {
        request.model = served.to_owned();
    }
}

/// `POST /v1/messages`.
///
/// Raw bytes rather than `Json<T>` so that a body this bridge cannot read is
/// refused in Anthropic's own error envelope, naming what was wrong with it,
/// instead of in axum's.
pub(crate) async fn handle_messages(
    State(state): State<Arc<BridgeState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match messages(&state, &headers, &body).await {
        Ok(response) => response,
        Err(error) => error.anthropic(),
    }
}

async fn messages(
    state: &BridgeState,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, BridgeError> {
    let affinity = RequestAffinity::from_headers(headers);
    let mut request = parse(body)?;
    // A fallback may be an API even when this bridge's own upstream is not;
    // chatgpt.com never sees either field, which are not serialised for it.
    let api = matches!(state.upstream, super::Upstream::Api(_)) || state.failover.is_some();
    serve_codex_model(&state.config, &mut request);
    let mut upstream_request = to_upstream(&request, affinity.as_ref())?;
    if api {
        upstream_request.max_output_tokens = request.max_tokens;
        upstream_request.temperature = request.temperature;
    }
    let downstream_id = message_id();
    let observed = upstream::observation(
        state,
        &upstream_request.model,
        request.stream,
        Some(&downstream_id),
        crate::usage::records::OutputBasis::NonReasoning,
    );
    let turn = Turn::new(
        downstream_id,
        request.model.clone(),
        estimate_input_tokens(&upstream_request),
    );
    let response =
        upstream::send_with_affinity(state, upstream_request, affinity.as_ref(), observed).await?;

    if request.stream {
        return Ok(stream(response, turn));
    }
    Ok(axum::Json(gather(response, turn).await?).into_response())
}

/// `POST /v1/messages/count_tokens`.
///
/// Answers locally and always. Claude Code asks before every turn, so a round
/// trip here would put chatgpt.com's latency in front of each keystroke's
/// worth of typing — and the answer is only used to decide whether to compact,
/// not to bill anyone.
pub(crate) async fn handle_count_tokens(
    State(state): State<Arc<BridgeState>>,
    body: Bytes,
) -> Response {
    match parse(&body).and_then(|mut request| {
        serve_codex_model(&state.config, &mut request);
        to_upstream(&request, None)
    }) {
        Ok(request) => axum::Json(CountTokensResponse {
            input_tokens: estimate_input_tokens(&request),
        })
        .into_response(),
        Err(error) => error.anthropic(),
    }
}

fn parse(body: &Bytes) -> Result<MessagesRequest, BridgeError> {
    serde_json::from_slice(body).map_err(|error| {
        BridgeError::invalid(format!(
            "this is not an Anthropic Messages request: {error}"
        ))
    })
}

/// An Anthropic message id: `msg_` and sixteen random bytes in hex.
///
/// Nothing keys off the value — it exists so a client can correlate the frames
/// of one stream — so a starved RNG produces a duplicate id rather than a
/// failed turn.
fn message_id() -> String {
    let mut bytes = [0_u8; 16];
    let _ = getrandom::fill(&mut bytes);
    let mut id = String::with_capacity(36);
    id.push_str("msg_");
    for byte in bytes {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

/// Reads a whole upstream stream and answers with one message.
///
/// Stops on the terminal event rather than on end-of-body: chatgpt.com trails
/// telemetry after `response.completed` and keeps a pooled connection open, so
/// waiting for EOF would add the idle timeout to the end of every turn.
async fn gather(
    mut response: upstream::UpstreamStream,
    mut turn: Turn,
) -> Result<MessagesResponse, BridgeError> {
    let mut events = Vec::new();
    while let Some(frame) = response.next().await {
        events.extend(turn.accept(&frame?.event)?);
        if turn.is_finished() {
            break;
        }
    }
    events.extend(turn.close());
    collect(events)
}

/// Relays the upstream stream as Anthropic Server-Sent Events.
fn stream(response: upstream::UpstreamStream, turn: Turn) -> Response {
    let body = Body::from_stream(frames(response, turn));
    let mut out = Response::new(body);
    out.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    // Claude Code talks to this over loopback, but a proxy that buffered the
    // stream would turn a live turn into a long pause and one big burst.
    out.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    out
}

/// The pump: upstream events in, encoded Anthropic frames out.
///
/// A hand-rolled `unfold` rather than a spawned task and a channel, so that a
/// client hanging up stops reading, which stops polling, which drops the
/// upstream connection. A task would keep draining chatgpt.com for a turn
/// nobody is listening to.
fn frames(
    response: upstream::UpstreamStream,
    turn: Turn,
) -> impl Stream<Item = Result<String, Infallible>> + Send + 'static {
    struct Pump {
        response: upstream::UpstreamStream,
        turn: Turn,
        pending: VecDeque<MessagesEvent>,
        done: bool,
    }

    let pump = Pump {
        response,
        turn,
        pending: VecDeque::new(),
        done: false,
    };

    futures_util::stream::unfold(pump, |mut pump| async move {
        loop {
            if let Some(event) = pump.pending.pop_front() {
                let frame = sse_frame(event.name(), &event);
                return Some((Ok(frame), pump));
            }
            if pump.done {
                return None;
            }
            match pump.response.next().await {
                Some(Ok(frame)) => match pump.turn.accept(&frame.event) {
                    Ok(events) => {
                        pump.pending.extend(events);
                        // Stop on the terminal event, not on end-of-body:
                        // upstream trails telemetry and pools the connection,
                        // so reading to EOF would hold the turn open after the
                        // client already has every frame of it.
                        pump.done = pump.turn.is_finished();
                    }
                    Err(error) => {
                        pump.pending.extend(pump.turn.fail(&error));
                        pump.done = true;
                    }
                },
                Some(Err(error)) => {
                    pump.pending.extend(pump.turn.fail(&error));
                    pump.done = true;
                }
                None => {
                    pump.pending.extend(pump.turn.close());
                    pump.done = true;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::json;

    use super::test_support::captured_request;
    use super::*;

    #[test]
    fn claude_identity_composes_into_one_cache_route_and_distinct_threads() {
        use crate::bridge::affinity::{CLAUDE_AGENT_HEADER, CLAUDE_SESSION_HEADER};

        let request = captured_request("messages-tool-call-streaming");
        for (incoming, expected_thread) in [
            (
                [(CLAUDE_SESSION_HEADER, "session-a")].as_slice(),
                "session-a",
            ),
            (
                [
                    (CLAUDE_SESSION_HEADER, "session-a"),
                    (CLAUDE_AGENT_HEADER, "agent-a"),
                ]
                .as_slice(),
                "agent-a",
            ),
        ] {
            let mut headers = HeaderMap::new();
            for (name, value) in incoming {
                headers.insert(*name, HeaderValue::from_str(value).unwrap());
            }
            let affinity = RequestAffinity::from_headers(&headers).unwrap();
            let built = to_upstream(&request, Some(&affinity)).unwrap();
            let outgoing = upstream::request_headers(
                &super::super::auth::Credentials {
                    access_token: "token".to_owned(),
                    refresh_token: "refresh".to_owned(),
                    account_id: Some("acct".to_owned()),
                    expires_at_ms: u64::MAX,
                },
                std::path::Path::new("test/auth.json"),
                true,
                upstream::Lane::Lite,
                Some(&affinity),
            )
            .unwrap();

            assert_eq!(built.prompt_cache_key.as_deref(), Some("session-a"));
            assert_eq!(outgoing["session-id"], "session-a");
            assert_eq!(outgoing["thread-id"], expected_thread);
            assert_eq!(outgoing["x-client-request-id"], expected_thread);
        }
    }

    #[test]
    fn absent_or_invalid_claude_identity_composes_into_a_stateless_request() {
        use crate::bridge::affinity::{CLAUDE_AGENT_HEADER, CLAUDE_SESSION_HEADER};

        for headers in [HeaderMap::new(), {
            let mut headers = HeaderMap::new();
            headers.insert(CLAUDE_SESSION_HEADER, HeaderValue::from_static("session-a"));
            headers.insert(CLAUDE_AGENT_HEADER, HeaderValue::from_static("bad agent"));
            headers
        }] {
            let affinity = RequestAffinity::from_headers(&headers);
            let built = to_upstream(
                &captured_request("messages-tool-call-streaming"),
                affinity.as_ref(),
            )
            .unwrap();
            assert!(built.prompt_cache_key.is_none());
        }
    }

    #[test]
    fn valid_affinity_sets_only_the_session_cache_key() {
        let affinity = RequestAffinity {
            cache_key: "session-a".to_owned(),
            thread_id: "agent-a".to_owned(),
        };
        let built = to_upstream(
            &captured_request("messages-tool-call-streaming"),
            Some(&affinity),
        )
        .unwrap();
        assert_eq!(built.prompt_cache_key.as_deref(), Some("session-a"));
    }

    #[test]
    fn a_request_this_bridge_cannot_read_is_refused_with_the_reason() {
        let error = parse(&Bytes::from_static(b"{\"messages\": []}")).unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        assert!(
            error.message.contains("model"),
            "the refusal must name the missing field, got {:?}",
            error.message
        );

        let error = to_upstream(
            &serde_json::from_value(json!({
                "model": "gpt-6-astra",
                "messages": []
            }))
            .unwrap(),
            None,
        )
        .unwrap_err();
        assert!(error.message.contains("messages"), "{:?}", error.message);
    }

    #[test]
    fn a_claude_model_is_served_by_the_codex_model_of_its_tier() {
        let config = crate::bridge::BridgeConfig {
            auth_file: std::path::PathBuf::from("/nonexistent/auth.json"),
            effort: None,
            responses_api: false,
            agent: crate::config::Agent::Claude,
            provider: "codex".to_owned(),
            ledger: None,
            code_assist: None,
            claude_tiers: Some(crate::bridge::tiers::ModelTiers {
                strongest: "gpt-6-astra".to_owned(),
                default: "gpt-5.6-terra".to_owned(),
                cheapest: "gpt-5.6-luna".to_owned(),
            }),
            upstream: crate::bridge::UpstreamKind::Codex,
        };
        let request = |model: &str| -> MessagesRequest {
            serde_json::from_value(serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .unwrap()
        };

        let mut asked = request("claude-opus-5");
        serve_codex_model(&config, &mut asked);
        assert_eq!(asked.model, "gpt-6-astra");

        let mut gpt = request("gpt-5.6-sol");
        serve_codex_model(&config, &mut gpt);
        assert_eq!(gpt.model, "gpt-5.6-sol", "a Codex model is never rewritten");

        // Every other agent pins its model; nothing here may second-guess it.
        let pinned = crate::bridge::BridgeConfig {
            code_assist: None,
            claude_tiers: None,
            ..config
        };
        let mut untouched = request("claude-opus-5");
        serve_codex_model(&pinned, &mut untouched);
        assert_eq!(untouched.model, "claude-opus-5");
    }
}
