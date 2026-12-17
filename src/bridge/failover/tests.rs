//! Failover against loopback stand-ins for the providers: every upstream
//! here is an axum server on 127.0.0.1 that answers as it is told. Nothing
//! reaches a network, and no test reads a real alc, Codex or Claude home.

use std::sync::atomic::{AtomicU64, AtomicUsize};

use axum::body::{Body, Bytes};
use axum::http::Request;
use serde_json::json;
use tower::ServiceExt;

use super::*;
use crate::bridge::upstream::{ContentPart, FunctionCallOutput, TextOptions};
use crate::bridge::{BridgeConfig, server};
use crate::config::{ApiEndpoint, ApiWire, AuthStyle, Credentials, Provider};
use crate::usage::ledger::{LEDGER_FILE, read_records};

/// What a stand-in provider answers.
#[derive(Clone)]
enum Answer {
    /// A refusal: status, headers, body.
    Refuse(u16, Vec<(&'static str, String)>, String),
    /// A Chat Completions stream saying `text`.
    Chat(&'static str),
    /// An Anthropic Messages stream saying `text`.
    Messages(&'static str),
}

struct StandIn {
    base: String,
    hits: Arc<AtomicUsize>,
    answer: Arc<Mutex<Answer>>,
    bodies: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StandIn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StandIn {
    async fn start(answer: Answer) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let answer = Arc::new(Mutex::new(answer));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let app = {
            let (hits, answer, bodies) = (hits.clone(), answer.clone(), bodies.clone());
            axum::Router::new().fallback(move |body: Bytes| {
                let (hits, answer, bodies) = (hits.clone(), answer.clone(), bodies.clone());
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                        bodies.lock().unwrap().push(value);
                    }
                    let answer = answer.lock().unwrap().clone();
                    respond(answer)
                }
            })
        };
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base,
            hits,
            answer,
            bodies,
            task,
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn answer(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }

    fn last_body(&self) -> Value {
        self.bodies.lock().unwrap().last().cloned().unwrap()
    }

    fn endpoint(&self, kind: ProviderKind, wire: ApiWire) -> ApiEndpoint {
        let path = match wire {
            ApiWire::Chat => "/v1/chat/completions",
            ApiWire::Responses => "/v1/responses",
            ApiWire::Messages => "/v1/messages",
        };
        ApiEndpoint {
            kind,
            wire,
            url: format!("{}{path}", self.base),
            auth: AuthStyle::Bearer,
            key: Some("sk-test-never-a-real-key".to_owned()),
        }
    }
}

fn respond(answer: Answer) -> axum::response::Response {
    let builder = axum::response::Response::builder();
    match answer {
        Answer::Refuse(status, headers, body) => {
            let mut builder = builder
                .status(status)
                .header("content-type", "application/json");
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            builder.body(Body::from(body)).unwrap()
        }
        Answer::Chat(text) => {
            let frames = [
                json!({"id": "c1", "choices": [{"index": 0,
                       "delta": {"role": "assistant", "content": text}}]}),
                json!({"id": "c1", "choices": [{"index": 0, "delta": {},
                       "finish_reason": "stop"}]}),
                json!({"id": "c1", "choices": [],
                       "usage": {"prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17}}),
            ];
            let mut body: String = frames
                .iter()
                .map(|frame| format!("data: {frame}\n\n"))
                .collect();
            body.push_str("data: [DONE]\n\n");
            builder
                .header("content-type", "text/event-stream")
                .body(Body::from(body))
                .unwrap()
        }
        Answer::Messages(text) => {
            let frames = [
                json!({"type": "message_start", "message": {"id": "msg_1",
                       "usage": {"input_tokens": 9, "output_tokens": 1}}}),
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": text}}),
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                       "usage": {"output_tokens": 3}}),
                json!({"type": "message_stop"}),
            ];
            let body: String = frames
                .iter()
                .map(|frame| {
                    format!(
                        "event: {}\ndata: {frame}\n\n",
                        frame["type"].as_str().unwrap()
                    )
                })
                .collect();
            builder
                .header("content-type", "text/event-stream")
                .body(Body::from(body))
                .unwrap()
        }
    }
}

const START_MS: u64 = 1_800_000_000_000;

fn clock() -> (Arc<AtomicU64>, Clock) {
    let now = Arc::new(AtomicU64::new(START_MS));
    let read = Arc::clone(&now);
    (now, Arc::new(move || read.load(Ordering::SeqCst)))
}

fn advance(now: &AtomicU64, seconds: u64) {
    now.fetch_add(seconds * 1000, Ordering::SeqCst);
}

fn plan(profile: &str, endpoint: ApiEndpoint) -> FallbackPlan {
    FallbackPlan {
        profile: profile.to_owned(),
        kind: endpoint.kind,
        model: format!("{profile}-model"),
        effort: None,
        upstream: UpstreamKind::Api(endpoint),
        auth_file: None,
    }
}

fn no_codex_login(_: &Path) -> Arc<AuthManager> {
    unreachable!("these fallbacks are all API profiles")
}

fn failover(dir: &Path, plans: Vec<FallbackPlan>, clock: Clock) -> Failover {
    Failover::new(
        Setup {
            config_dir: dir,
            network: &crate::network::Network::current().unwrap(),
            primary: "primary",
            agent: Agent::Claude,
            primary_login: None,
            primary_cooldown: Arc::default(),
            ledger: Some(dir.join(LEDGER_FILE)),
        },
        plans,
        Some(dir.join(EVENTS_FILE)),
        &no_codex_login,
    )
    .with_clock(clock)
}

/// A bridge serving Claude Code from the stand-in `primary`, the way a
/// launch on an OpenAI-only profile builds one.
fn bridge(dir: &Path, primary: &StandIn, failover: Option<Failover>) -> Arc<BridgeState> {
    let state = BridgeState::new(BridgeConfig {
        auth_file: PathBuf::new(),
        effort: None,
        responses_api: true,
        agent: Agent::Claude,
        provider: "primary".to_owned(),
        ledger: Some(dir.join(LEDGER_FILE)),
        claude_tiers: None,
        upstream: UpstreamKind::Api(primary.endpoint(ProviderKind::Openai, ApiWire::Chat)),
        code_assist: None,
    })
    .unwrap();
    Arc::new(match failover {
        Some(failover) => state.with_failover(failover),
        None => state,
    })
}

async fn post(state: &Arc<BridgeState>, path: &str, body: &Value) -> (StatusCode, String) {
    let (router, token) = server::router(Arc::clone(state), 9000).unwrap();
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "127.0.0.1:9000")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn turn() -> Value {
    json!({"model": "gpt-6.1-sol", "max_tokens": 1000, "stream": true,
           "messages": [{"role": "user", "content": "Say hello."}]})
}

fn events(dir: &Path) -> Vec<Event> {
    std::fs::read_to_string(dir.join(EVENTS_FILE))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn rate_limited(seconds: u64) -> Answer {
    Answer::Refuse(
        429,
        vec![("retry-after", seconds.to_string())],
        r#"{"error":{"message":"Rate limit reached for requests","type":"requests"}}"#.to_owned(),
    )
}

#[tokio::test]
async fn a_rate_limited_turn_is_answered_whole_by_the_fallback_and_billed_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let primary = StandIn::start(rate_limited(120)).await;
    let backup = StandIn::start(Answer::Chat("Hello from the fallback")).await;
    let (_, clock) = clock();
    let failover = failover(
        dir.path(),
        vec![plan(
            "backup",
            backup.endpoint(ProviderKind::Openrouter, ApiWire::Chat),
        )],
        clock,
    );
    let state = bridge(dir.path(), &primary, Some(failover));

    let (status, body) = post(&state, "/v1/messages", &turn()).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.matches("event: message_start").count(), 1, "{body}");
    assert!(body.contains("Hello from the fallback"), "{body}");
    assert!(body.contains("\"stop_reason\":\"end_turn\""), "{body}");
    assert!(
        body.trim_end()
            .ends_with("data: {\"type\":\"message_stop\"}"),
        "{body}"
    );
    assert!(!body.contains("\"type\":\"error\""), "{body}");
    // The Claude Code client sees the model it asked for, whoever served it.
    assert!(body.contains("\"model\":\"gpt-6.1-sol\""), "{body}");
    assert_eq!((primary.hits(), backup.hits()), (1, 1));
    let sent = backup.last_body();
    assert_eq!(sent["model"], "backup-model", "the fallback's own model");
    assert_eq!(sent["max_tokens"], 1000, "the client's cap still travels");

    let records = read_records(dir.path()).records;
    assert_eq!(records.len(), 2, "{records:?}");
    let refused = records
        .iter()
        .find(|record| record.profile.as_deref() == Some("primary"))
        .unwrap();
    assert_eq!(refused.outcome, Outcome::Failed);
    assert_eq!(refused.failover_from, None);
    let served = records
        .iter()
        .find(|record| record.profile.as_deref() == Some("backup"))
        .unwrap();
    assert_eq!(served.outcome, Outcome::Completed);
    assert_eq!(served.provider.as_deref(), Some("openrouter"));
    assert_eq!(served.model.as_deref(), Some("backup-model"));
    assert_eq!(served.failover_from.as_deref(), Some("primary"));
    assert_eq!(served.tokens.input_tokens, Some(12));

    let logged = events(dir.path());
    assert_eq!(logged.len(), 1, "{logged:?}");
    match &logged[0] {
        Event::Failover {
            primary,
            to,
            reason,
            retry_at,
            ..
        } => {
            assert_eq!((primary.as_str(), to.as_str()), ("primary", "backup"));
            assert!(
                reason.contains("rate_limit_error") && reason.contains("429"),
                "{reason}"
            );
            assert_eq!(*retry_at, Some(START_MS / 1000 + 120));
        }
        other => panic!("not a failover: {other:?}"),
    }
    let text = std::fs::read_to_string(dir.path().join(EVENTS_FILE)).unwrap();
    assert!(!text.contains("sk-test"), "no key in the event log");
    assert!(
        !text.contains("Rate limit reached"),
        "no upstream words either"
    );
}

#[tokio::test]
async fn later_turns_stay_on_the_fallback_until_the_wait_is_over_then_go_home() {
    let dir = tempfile::tempdir().unwrap();
    let primary = StandIn::start(rate_limited(120)).await;
    let backup = StandIn::start(Answer::Chat("Hello from the fallback")).await;
    let (now, clock) = clock();
    let failover = failover(
        dir.path(),
        vec![plan(
            "backup",
            backup.endpoint(ProviderKind::Openrouter, ApiWire::Chat),
        )],
        clock,
    );
    let state = bridge(dir.path(), &primary, Some(failover));

    post(&state, "/v1/messages", &turn()).await;
    advance(&now, 60);
    let (status, body) = post(&state, "/v1/messages", &turn()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Hello from the fallback"), "{body}");
    assert_eq!(
        (primary.hits(), backup.hits()),
        (1, 2),
        "the limited primary is not asked again inside its wait"
    );

    primary.answer(Answer::Chat("Hello from the primary"));
    advance(&now, 61);
    let (status, body) = post(&state, "/v1/messages", &turn()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Hello from the primary"), "{body}");
    assert_eq!((primary.hits(), backup.hits()), (2, 2));

    let logged = events(dir.path());
    assert!(
        matches!(logged.last(), Some(Event::Recovered { .. })),
        "{logged:?}"
    );
    // One row per request actually sent: the turn that skipped the primary
    // left no row there.
    let records = read_records(dir.path()).records;
    let rows = |profile: &str| {
        records
            .iter()
            .filter(|record| record.profile.as_deref() == Some(profile))
            .count()
    };
    assert_eq!((rows("primary"), rows("backup")), (2, 2), "{records:?}");
}

#[tokio::test]
async fn without_a_fallback_the_refusal_is_the_one_alc_always_gave() {
    let dir = tempfile::tempdir().unwrap();
    let primary = StandIn::start(rate_limited(120)).await;
    let state = bridge(dir.path(), &primary, None);

    let (status, body) = post(&state, "/v1/messages", &turn()).await;

    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"type": "error", "error": {"type": "rate_limit_error",
               "message": "Rate limit reached for requests"}})
    );
    assert!(!dir.path().join(EVENTS_FILE).exists());
}

#[tokio::test]
async fn when_every_fallback_refuses_too_the_primarys_refusal_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let primary = StandIn::start(rate_limited(120)).await;
    let backup = StandIn::start(Answer::Refuse(
        401,
        Vec::new(),
        r#"{"error":{"message":"No auth credentials found"}}"#.to_owned(),
    ))
    .await;
    let (_, clock) = clock();
    let failover = failover(
        dir.path(),
        vec![plan(
            "backup",
            backup.endpoint(ProviderKind::Openrouter, ApiWire::Chat),
        )],
        clock,
    );
    let state = bridge(dir.path(), &primary, Some(failover));

    let (status, body) = post(&state, "/v1/messages", &turn()).await;

    // A 429, not the fallback's 401: Claude Code would answer a 401 by
    // sending the user to log in again, to the wrong thing.
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let error: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(error["error"]["type"], "rate_limit_error");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("Rate limit reached for requests"),
        "{message}"
    );
    assert!(message.contains("'backup' answered"), "{message}");
    assert_eq!(backup.hits(), 1);
}

#[tokio::test]
async fn a_refusal_that_is_not_about_quota_never_moves_the_session() {
    for (code, kind) in [
        (400, "api_error"),
        (401, "authentication_error"),
        (403, "authentication_error"),
        (500, "api_error"),
        (503, "api_error"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let primary = StandIn::start(Answer::Refuse(
            code,
            vec![("retry-after", "30".to_owned())],
            r#"{"error":{"message":"no"}}"#.to_owned(),
        ))
        .await;
        let backup = StandIn::start(Answer::Chat("unreachable")).await;
        let (_, clock) = clock();
        let failover = failover(
            dir.path(),
            vec![plan(
                "backup",
                backup.endpoint(ProviderKind::Openrouter, ApiWire::Chat),
            )],
            clock,
        );
        let state = bridge(dir.path(), &primary, Some(failover));

        let (status, body) = post(&state, "/v1/messages", &turn()).await;
        assert_eq!(status.as_u16(), code, "{body}");
        let error: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(error["error"]["type"], kind, "{code}");
        assert_eq!(backup.hits(), 0, "{code} must not reach the fallback");
        assert!(
            !state.failover.as_ref().unwrap().primary_cooling(),
            "{code}"
        );
        assert!(events(dir.path()).is_empty(), "{code}");
    }
}

/// A conversation the primary produced - its tool call and result, and
/// Claude Code's signed thinking - taken over by an Anthropic fallback.
#[tokio::test]
async fn a_history_full_of_the_primarys_tool_calls_and_thinking_is_accepted_by_the_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let primary = StandIn::start(rate_limited(60)).await;
    let backup = StandIn::start(Answer::Messages("Done.")).await;
    let (_, clock) = clock();
    let failover = failover(
        dir.path(),
        vec![plan(
            "backup",
            backup.endpoint(ProviderKind::Anthropic, ApiWire::Messages),
        )],
        clock,
    );
    let state = bridge(dir.path(), &primary, Some(failover));
    let history = json!({"model": "gpt-6.1-sol", "max_tokens": 1000, "stream": true,
        "system": [{"type": "text", "text": "Be brief."}],
        "tools": [{"name": "read", "description": "Read a file",
                   "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}],
        "messages": [
            {"role": "user", "content": "Open a.txt"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "I should read it.", "signature": "c2lnbmVkLWJ5LWNvZGV4"},
                {"type": "redacted_thinking", "data": "b3BhcXVl"},
                {"type": "text", "text": "Reading."},
                {"type": "tool_use", "id": "call_codex_1", "name": "read", "input": {"path": "a.txt"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_codex_1", "content": "hello"}]},
            {"role": "user", "content": "And now?"}]});

    let (status, body) = post(&state, "/v1/messages", &history).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Done."), "{body}");
    let sent = backup.last_body();
    assert_eq!(sent["model"], "backup-model");
    assert_eq!(sent["system"], "Be brief.");
    let text = sent.to_string();
    assert!(
        !text.contains("thinking") && !text.contains("c2lnbmVk") && !text.contains("b3BhcXVl"),
        "{text}"
    );
    assert_eq!(
        sent["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Open a.txt"}]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "Reading."},
                {"type": "tool_use", "id": "call_codex_1", "name": "read", "input": {"path": "a.txt"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_codex_1", "content": "hello"},
                {"type": "text", "text": "And now?"}]},
        ])
    );
}

/// The Responses surface on an API profile (Codex CLI on a Chat-only
/// provider) fails over the same way, and hands back Responses events.
#[tokio::test]
async fn the_responses_surface_fails_over_too() {
    let dir = tempfile::tempdir().unwrap();
    let primary = StandIn::start(Answer::Refuse(
        402,
        Vec::new(),
        r#"{"error":{"message":"Insufficient credits"}}"#.to_owned(),
    ))
    .await;
    let backup = StandIn::start(Answer::Chat("Hello from the fallback")).await;
    let (_, clock) = clock();
    let failover = failover(
        dir.path(),
        vec![plan(
            "backup",
            backup.endpoint(ProviderKind::Openrouter, ApiWire::Chat),
        )],
        clock,
    );
    let state = bridge(dir.path(), &primary, Some(failover));
    let request = json!({"model": "gpt-6.1-sol", "stream": true, "input": [
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "gAAAA-sealed"},
        {"type": "function_call", "call_id": "call_1", "name": "shell", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "call_1", "output": "ok"}]});

    let (status, body) = post(&state, "/v1/responses", &request).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Hello from the fallback"), "{body}");
    assert!(body.contains("event: response.completed"), "{body}");
    let sent = backup.last_body().to_string();
    assert!(
        !sent.contains("gAAAA"),
        "no sealed reasoning reaches another provider: {sent}"
    );
    assert!(sent.contains("call_1"), "{sent}");
}

fn request(input: Vec<InputItem>) -> UpstreamRequest {
    UpstreamRequest {
        model: "primary-model".to_owned(),
        kind: None,
        store: false,
        stream: Some(true),
        parallel_tool_calls: true,
        reasoning: None,
        text: TextOptions {
            verbosity: None,
            format: None,
        },
        client_metadata: None,
        instructions: Some("Be brief.".to_owned()),
        include: None,
        tool_choice: None,
        prompt_cache_key: None,
        input,
        max_output_tokens: Some(100),
        temperature: None,
    }
}

fn reasoning_item(sealed: &str) -> InputItem {
    InputItem::Reasoning {
        id: "rs_0".to_owned(),
        summary: Vec::new(),
        encrypted_content: sealed.to_owned(),
    }
}

fn history() -> Vec<InputItem> {
    vec![
        InputItem::Message {
            role: "user".to_owned(),
            content: vec![ContentPart::InputText {
                text: "hi".to_owned(),
            }],
        },
        reasoning_item("gAAAA-sealed-by-the-primary"),
        reasoning_item(""),
        InputItem::FunctionCall {
            id: Some("fc_0".to_owned()),
            call_id: "call_1".to_owned(),
            name: "shell".to_owned(),
            arguments: "{}".to_owned(),
        },
        InputItem::FunctionCallOutput {
            call_id: "call_1".to_owned(),
            output: FunctionCallOutput::Text("ok".to_owned()),
        },
    ]
}

fn reasoning_items(request: &UpstreamRequest) -> Vec<String> {
    request
        .input
        .iter()
        .filter_map(|item| match item {
            InputItem::Reasoning {
                encrypted_content, ..
            } => Some(encrypted_content.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_codex_fallback_gets_its_own_model_and_shape_and_none_of_the_primarys_reasoning() {
    let codex = Fallback {
        profile: "second".to_owned(),
        model: "gpt-6.1-sol".to_owned(),
        effort: Some(ReasoningEffort::Ultra),
        upstream: Upstream::Codex(Arc::new(AuthManager::new(PathBuf::from(
            "/nonexistent/auth.json",
        )))),
        ledger: None,
        cooldown: Cooldown::default(),
    };
    let adapted = codex.adapt(request(history()));
    assert_eq!(adapted.model, "gpt-6.1-sol");
    assert!(reasoning_items(&adapted).is_empty());
    let reasoning = adapted.reasoning.as_ref().unwrap();
    assert_eq!(
        reasoning.context.as_deref(),
        Some("all_turns"),
        "the lite lane's price"
    );
    assert_eq!(
        reasoning.effort,
        Some(Effort::Max),
        "ultra clamps as it always does"
    );
    assert!(!adapted.parallel_tool_calls);
    assert_eq!(
        adapted.input.len(),
        3,
        "the conversation itself is untouched"
    );

    // An API fallback keeps the items; its wire never sends them, which
    // `api`'s own tests assert.
    let api = Fallback {
        upstream: Upstream::Api(Arc::new(
            crate::bridge::api::ApiUpstream::new(ApiEndpoint {
                kind: ProviderKind::Openrouter,
                wire: ApiWire::Chat,
                url: "http://127.0.0.1:9/v1/chat/completions".to_owned(),
                auth: AuthStyle::None,
                key: None,
            })
            .unwrap(),
        )),
        effort: None,
        ..codex
    };
    let adapted = api.adapt(request(history()));
    assert_eq!(adapted.reasoning.as_ref().map(|r| r.effort), None);
    let body = crate::bridge::api::chat_body(&adapted);
    assert!(!body.to_string().contains("gAAAA"));
}

#[test]
fn a_codex_primary_never_sees_unsigned_reasoning_and_after_an_episode_none_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let (_, clock) = clock();
    let failover = failover(dir.path(), Vec::new(), clock);
    let codex = Upstream::Codex(Arc::new(AuthManager::new(PathBuf::from(
        "/nonexistent/auth.json",
    ))));

    let mut turn = request(history());
    failover.sanitise(&codex, &mut turn);
    assert_eq!(reasoning_items(&turn), ["gAAAA-sealed-by-the-primary"]);

    let mut body = json!({"input": [
        {"type": "reasoning", "id": "rs_0", "encrypted_content": "gAAAA"},
        {"type": "reasoning", "id": "rs_1", "encrypted_content": null},
        {"type": "reasoning", "id": "rs_2", "encrypted_content": ""},
        {"type": "reasoning", "id": "rs_3"},
        {"type": "message", "role": "user", "content": "hi"}]});
    failover.sanitise_json(&mut body);
    assert_eq!(body["input"].as_array().unwrap().len(), 2, "{body}");
    assert_eq!(body["input"][0]["id"], "rs_0");

    // Once a fallback has served here, whose seal is on an item is unknown.
    failover.mixed.store(true, Ordering::Relaxed);
    let mut turn = request(history());
    failover.sanitise(&codex, &mut turn);
    assert!(reasoning_items(&turn).is_empty());
    failover.sanitise_json(&mut body);
    assert_eq!(body["input"].as_array().unwrap().len(), 1, "{body}");

    // And an API primary's turn is left as the surface built it.
    let api = Upstream::Api(Arc::new(
        crate::bridge::api::ApiUpstream::new(ApiEndpoint {
            kind: ProviderKind::Openai,
            wire: ApiWire::Responses,
            url: "http://127.0.0.1:9/v1/responses".to_owned(),
            auth: AuthStyle::None,
            key: None,
        })
        .unwrap(),
    ));
    let mut turn = request(history());
    failover.sanitise(&api, &mut turn);
    assert_eq!(reasoning_items(&turn).len(), 2);
}

#[test]
fn the_wait_is_read_from_whatever_the_refusal_says() {
    let now = 1_800_000_000;
    let quota = StatusCode::TOO_MANY_REQUESTS;
    let headers = |pairs: &[(&'static str, &str)]| {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    };
    let none = HeaderMap::new();
    let secs = Duration::from_secs;

    // chatgpt.com's own usage-limit body.
    let body = br#"{"error":{"type":"usage_limit_reached","resets_in_seconds":4000}}"#;
    assert_eq!(retry_hint(quota, &none, body, now), Some(secs(4000)));
    let body = format!(r#"{{"error":{{"resets_at":{}}}}}"#, now + 90);
    assert_eq!(
        retry_hint(quota, &none, body.as_bytes(), now),
        Some(secs(90))
    );
    // retry-after, both spellings.
    assert_eq!(
        retry_hint(quota, &headers(&[("retry-after", "17")]), b"", now),
        Some(secs(17))
    );
    let date = chrono::DateTime::from_timestamp(i64::try_from(now).unwrap() + 30, 0)
        .unwrap()
        .to_rfc2822();
    assert_eq!(
        retry_hint(quota, &headers(&[("retry-after", &date)]), b"", now),
        Some(secs(30))
    );
    // Codex's windows: only the one at its limit counts.
    let codex = headers(&[
        ("x-codex-primary-used-percent", "100"),
        ("x-codex-primary-reset-after-seconds", "3600"),
        ("x-codex-secondary-used-percent", "40"),
        ("x-codex-secondary-reset-after-seconds", "500000"),
    ]);
    assert_eq!(retry_hint(quota, &codex, b"", now), Some(secs(3600)));
    // OpenAI's Go-style durations; the later of the two.
    let openai = headers(&[
        ("x-ratelimit-reset-requests", "20ms"),
        ("x-ratelimit-reset-tokens", "6m0s"),
    ]);
    assert_eq!(retry_hint(quota, &openai, b"", now), Some(secs(360)));
    assert_eq!(
        duration_text("1h2m3.5s"),
        Some(Duration::from_millis(3_723_500))
    );
    assert_eq!(duration_text("2"), Some(secs(2)));
    assert_eq!(duration_text("soon"), None);
    // Anthropic's timestamps.
    let at = chrono::DateTime::from_timestamp(i64::try_from(now).unwrap() + 45, 0)
        .unwrap()
        .to_rfc3339();
    assert_eq!(
        retry_hint(
            quota,
            &headers(&[("anthropic-ratelimit-tokens-reset", &at)]),
            b"",
            now
        ),
        Some(secs(45))
    );
    // Nothing said, and anything that is not a quota refusal, is no hint.
    assert_eq!(retry_hint(quota, &none, b"{}", now), None);
    assert_eq!(
        retry_hint(
            StatusCode::SERVICE_UNAVAILABLE,
            &headers(&[("retry-after", "5")]),
            b"",
            now
        ),
        None
    );
    assert_eq!(
        retry_hint(
            StatusCode::PAYMENT_REQUIRED,
            &headers(&[("retry-after", "5")]),
            b"",
            now
        ),
        Some(secs(5))
    );
}

#[test]
fn a_cooldown_is_bounded_both_ways() {
    let cooldown = Cooldown::default();
    let refusal = |wait: Option<u64>| {
        BridgeError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "x")
            .with_retry_after(wait.map(Duration::from_secs))
    };
    let at = |wait| cooldown.start(0, &refusal(wait)).until_ms / 1000;
    assert_eq!(at(None), DEFAULT_COOLDOWN.as_secs());
    assert_eq!(at(Some(0)), MIN_COOLDOWN.as_secs());
    assert_eq!(
        at(Some(600_000)),
        MAX_COOLDOWN.as_secs(),
        "a six-day reset is asked hourly"
    );
    assert!(
        cooldown
            .active(MAX_COOLDOWN.as_millis() as u64 - 1)
            .is_some()
    );
    assert!(cooldown.active(MAX_COOLDOWN.as_millis() as u64).is_none());
    assert!(cooldown.clear());
    assert!(!cooldown.clear());
}

#[test]
fn status_says_who_is_serving_and_why_and_forgets_after_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let path = Some(dir.path().join(EVENTS_FILE));
    let now = 1_800_000_000;
    assert!(
        status_rows(dir.path(), now).is_empty(),
        "nothing happened, nothing said"
    );
    for event in [
        Event::Failover {
            ts: now - 3 * STATUS_WINDOW,
            agent: Agent::Claude,
            primary: "old".to_owned(),
            to: "backup".to_owned(),
            reason: "rate_limit_error (429 Too Many Requests)".to_owned(),
            retry_at: None,
        },
        Event::Failover {
            ts: now - 600,
            agent: Agent::Claude,
            primary: "codex".to_owned(),
            to: "openrouter".to_owned(),
            reason: "rate_limit_error (429 Too Many Requests)".to_owned(),
            retry_at: Some(now + 240),
        },
        Event::Failover {
            ts: now - 900,
            agent: Agent::Opencode,
            primary: "work".to_owned(),
            to: "local".to_owned(),
            reason: "api_error (402 Payment Required)".to_owned(),
            retry_at: None,
        },
        Event::Recovered {
            ts: now - 60,
            agent: Agent::Opencode,
            primary: "work".to_owned(),
        },
        Event::Unavailable {
            ts: now - 30,
            agent: Agent::Claude,
            primary: "codex".to_owned(),
            fallback: "local".to_owned(),
            reason: "profile 'local' is turned off".to_owned(),
        },
    ] {
        append(path.as_deref(), &event);
    }
    let rows = status_rows(dir.path(), now);
    let text: Vec<String> = rows
        .iter()
        .map(|(label, value)| format!("{label}: {value}"))
        .collect();
    assert_eq!(
        text,
        [
            "failover: codex -> openrouter since 10 min ago · codex refused for quota: \
             rate_limit_error (429 Too Many Requests) · asked again in 4 min",
            "failover: work is serving its own turns again, since 1 min ago",
            "fallback: codex's fallback local could not be set up 30s ago: profile 'local' is turned off",
        ]
    );
}

fn store(dir: &Path) -> Store {
    let mut config = crate::config::Config::default();
    let mut openrouter = Provider::for_kind(ProviderKind::Openrouter);
    // Never the developer's own environment variable.
    openrouter.api_key_env = None;
    config.providers.insert("openrouter".to_owned(), openrouter);
    config.providers.get_mut("openai").unwrap().fallback = vec!["openrouter".to_owned()];
    Store {
        dir: dir.to_owned(),
        config,
        credentials: Credentials::default(),
    }
}

#[test]
fn a_fallback_is_resolved_as_its_profile_would_be_launched() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(dir.path());

    let resolved = resolve(&store, "openai", None);
    assert_eq!(resolved.len(), 1);
    let error = format!("{:#}", resolved[0].1.as_ref().unwrap_err());
    assert!(error.contains("openrouter"), "{error}");

    store.set_key("openrouter", "sk-or-test-key".to_owned());
    let (_, plan) = resolve(&store, "openai", None).remove(0);
    let plan = plan.unwrap();
    assert_eq!(plan.model, "anthropic/claude-sonnet-4.6");
    assert_eq!(plan.key(), Some("sk-or-test-key"));
    match &plan.upstream {
        UpstreamKind::Api(endpoint) => {
            assert_eq!(endpoint.wire, ApiWire::Chat);
            assert!(
                endpoint.url.ends_with("/chat/completions"),
                "{}",
                endpoint.url
            );
        }
        UpstreamKind::Codex => panic!("an API profile"),
    }

    store
        .config
        .providers
        .get_mut("openrouter")
        .unwrap()
        .enabled = false;
    // Turned off is skipped, not a fault: no launch is refused over it.
    assert!(resolve(&store, "openai", None).is_empty());

    // A profile with no list resolves to nothing at all.
    assert!(resolve(&store, "anthropic", None).is_empty());
}

#[test]
fn a_codex_fallback_on_the_sessions_own_login_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("auth.json"), "{}").unwrap();
    let mut store = store(dir.path());
    let codex = store.config.providers.get_mut("codex").unwrap();
    codex.codex_home = Some(home.display().to_string());
    codex.model = "gpt-6.1-sol".to_owned();
    codex.reasoning_effort = Some(ReasoningEffort::High);
    store.config.providers.get_mut("openai").unwrap().fallback = vec!["codex".to_owned()];

    let (_, plan) = resolve(&store, "openai", None).remove(0);
    let plan = plan.unwrap();
    assert_eq!(plan.upstream, UpstreamKind::Codex);
    assert_eq!(
        plan.auth_file.as_deref(),
        Some(home.join("auth.json").as_path())
    );
    assert_eq!(plan.effort, Some(ReasoningEffort::High));

    let login = home.join("auth.json");
    let error = format!(
        "{:#}",
        resolve(&store, "openai", Some(&login))[0]
            .1
            .as_ref()
            .unwrap_err()
    );
    assert!(error.contains("same Codex login"), "{error}");
}

#[test]
fn a_bridge_builds_no_failover_unless_the_profile_asks_and_notes_what_it_cannot_set_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(dir.path());
    store
        .config
        .providers
        .get_mut("openai")
        .unwrap()
        .fallback
        .clear();
    store.save().unwrap();
    let network = crate::network::Network::current().unwrap();
    let setup = |primary| Setup {
        network: &network,
        config_dir: dir.path(),
        primary,
        agent: Agent::Claude,
        primary_login: None,
        primary_cooldown: Arc::default(),
        ledger: None,
    };
    assert!(for_bridge(setup("openai"), &no_codex_login).is_none());

    store.config.providers.get_mut("openai").unwrap().fallback = vec!["openrouter".to_owned()];
    store.save().unwrap();
    // No key where this process can read it: the bridge still starts, as it
    // would with no list, and the reason is on record.
    assert!(for_bridge(setup("openai"), &no_codex_login).is_none());
    assert!(matches!(
        events(dir.path()).as_slice(),
        [Event::Unavailable { fallback, .. }] if fallback == "openrouter"
    ));

    store.set_key("openrouter", "sk-or-test-key".to_owned());
    store.save().unwrap();
    let failover = for_bridge(setup("openai"), &no_codex_login).unwrap();
    assert_eq!(failover.fallbacks.len(), 1);
}
