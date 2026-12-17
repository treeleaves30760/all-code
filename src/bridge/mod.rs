//! alc's own Codex bridge.
//!
//! The bridge alc ships today is a vendored crate serving five providers; alc
//! reaches one of them over three of its wire surfaces. When `gpt-6-astra`
//! could not be routed, the fix was two entries in two hard-coded allowlists
//! inside code alc could not edit. This module is the answer to that: the same
//! contract, in the tree, small enough to read in an afternoon.
//!
//! It is deliberately not the default. `ALC_BRIDGE=native` selects it;
//! everything else keeps the vendored crate, because that one currently works.
//!
//! ## Shape of the thing
//!
//! Three request surfaces ([`messages`], [`responses`], [`chat`]) fan into one
//! upstream ([`upstream`]): `POST https://chatgpt.com/backend-api/codex/responses`,
//! answering Server-Sent Events. [`auth`] supplies the bearer token,
//! [`server`] does the routing. Nothing else is in here, and nothing else
//! should be.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::json;
use tokio::net::TcpListener;

use crate::config::ReasoningEffort;

pub(crate) mod affinity;
pub(crate) mod api;
pub(crate) mod auth;
pub(crate) mod chat;
pub(crate) mod code_assist;
pub(crate) mod failover;
pub(crate) mod messages;
pub(crate) mod models;
pub(crate) mod responses;
pub(crate) mod server;
pub(crate) mod tiers;
pub(crate) mod upstream;

#[cfg(test)]
pub(crate) mod fixtures;

/// What a bridge session needs to serve one agent.
///
/// The bridge this replaced took these through process environment
/// variables, which forced `launch.rs` into an `unsafe { set_var }` on the
/// launch path. Running in-process and owning the code, alc just hands them
/// over.
#[derive(Debug, Clone)]
pub(crate) struct BridgeConfig {
    /// The Codex CLI's `auth.json`, already resolved (`CODEX_HOME`, then
    /// `~/.codex`). The bridge reads and rotates it; it never runs a login.
    pub auth_file: PathBuf,
    /// Pinned effort for the agents that pick one at launch. Always `None` for
    /// Claude Code, which sends its own effort on every request.
    ///
    /// Wider than the ladder chatgpt.com accepts:
    /// [`ReasoningEffort::Ultra`] has no upstream spelling and must be clamped
    /// to `max` on the way into [`upstream::Effort`], not forwarded.
    pub effort: Option<ReasoningEffort>,
    /// Whether `/v1/responses` and `/v1/chat/completions` are routed at all.
    /// Mirrors the vendored bridge's `CCP_CODEX_RESPONSES_API`. Every plan the
    /// in-process bridge is built from sets it now; the one config that does
    /// not is the background bridge's, for Claude Code, which serves only the
    /// Messages routes under a router of its own (`crate::bridge_host`).
    pub responses_api: bool,
    /// Who this bridge is serving, so the turns it sees can be attributed to a
    /// provider and an agent in the usage ledger.
    pub agent: crate::config::Agent,
    pub provider: String,
    /// Where to append those turn rows. `None` in tests and anywhere the
    /// ledger is deliberately not written.
    pub ledger: Option<PathBuf>,
    /// Claude Code only: the Codex models Claude's own tiers land on, so a
    /// request naming a Claude model is answered by Codex rather than refused
    /// upstream. `None` for every other agent, which pins its model at launch.
    pub claude_tiers: Option<tiers::ModelTiers>,
    /// Codex or a provider's own API.
    pub upstream: UpstreamKind,
    /// agy only: the Code Assist surface it reaches the Codex login through
    /// ([`code_assist`]). `None` for every other agent, and the routes are
    /// then absent.
    pub code_assist: Option<code_assist::CodeAssistConfig>,
}

/// Which upstream a bridge serves its three surfaces from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpstreamKind {
    /// chatgpt.com, signed with [`BridgeConfig::auth_file`].
    Codex,
    /// A provider's own API, for an agent that cannot speak its wire
    /// ([`api`]).
    Api(crate::config::ApiEndpoint),
}

/// The live half of [`UpstreamKind`]: what a handler signs requests with.
pub(crate) enum Upstream {
    Codex(Arc<auth::AuthManager>),
    Api(Arc<api::ApiUpstream>),
}

/// Everything a handler shares: config, credentials, and one HTTP client.
///
/// One client for the process, so connection reuse survives across a session's
/// requests — Codex turns arrive in bursts and a fresh TLS handshake per turn
/// is visible latency.
pub(crate) struct BridgeState {
    pub config: BridgeConfig,
    /// Shared by every route over the same login in the background bridge: a
    /// Codex refresh token is single-use.
    pub upstream: Upstream,
    pub http: crate::network::Http,
    /// Set once at startup, so recording a turn costs no lookup and no lock.
    pub ledger: Option<Arc<crate::usage::ledger::Ledger>>,
    /// The profiles that answer when this upstream refuses for quota. `None`
    /// unless the launched profile names a `fallback`, and then every send
    /// takes exactly the path it took before failover existed.
    pub failover: Option<failover::Failover>,
}

impl BridgeState {
    #[cfg(test)]
    pub(crate) fn new(config: BridgeConfig) -> Result<Self> {
        Self::with_network(config, &crate::network::Network::current()?)
    }

    pub(crate) fn with_network(
        config: BridgeConfig,
        network: &crate::network::Network,
    ) -> Result<Self> {
        let upstream = match &config.upstream {
            UpstreamKind::Codex => {
                Upstream::Codex(Arc::new(auth::AuthManager::new(config.auth_file.clone())))
            }
            UpstreamKind::Api(endpoint) => Upstream::Api(Arc::new(api::ApiUpstream::with_network(
                endpoint.clone(),
                network,
            )?)),
        };
        Self::with_upstream(config, upstream, network)
    }

    /// The same, over a Codex credential manager the caller already holds.
    pub(crate) fn with_auth(
        config: BridgeConfig,
        auth: Arc<auth::AuthManager>,
        network: &crate::network::Network,
    ) -> Result<Self> {
        Self::with_upstream(config, Upstream::Codex(auth), network)
    }

    /// Over an upstream the caller already built: the background bridge shares
    /// one per login across its routes.
    fn with_upstream(
        config: BridgeConfig,
        upstream: Upstream,
        network: &crate::network::Network,
    ) -> Result<Self> {
        // A Codex turn can stream for minutes. Only the reader can tell
        // "thinking" from "hung", so there is no total request timeout.
        let http = network
            .client(|builder| builder.user_agent(upstream::USER_AGENT))
            .context("failed to build the Codex bridge's HTTP client")?;
        // Read once here rather than per turn: it is the id the requests
        // already carry as a header, and reading the file on every frame
        // would be a syscall per turn for a number that cannot change while
        // the session runs.
        let (kind, account) = match &upstream {
            Upstream::Codex(auth) => (crate::config::ProviderKind::Codex, auth.stored_account_id()),
            Upstream::Api(api) => (api.endpoint.kind, None),
        };
        let ledger = config.ledger.clone().map(|path| {
            Arc::new(crate::usage::ledger::Ledger::new(
                path,
                config.agent,
                config.provider.clone(),
                kind,
                account,
            ))
        });
        Ok(Self {
            config,
            upstream,
            http,
            ledger,
            failover: None,
        })
    }

    /// The same state, answering quota refusals from `failover`'s profiles.
    pub(crate) fn with_failover(mut self, failover: failover::Failover) -> Self {
        self.failover = Some(failover);
        self
    }
}

/// Serves the bridge on an already-bound listener until `shutdown` resolves.
///
/// Shaped like the vendored bridge's own `serve_listener` was, so
/// `launch::Bridge::start` can pick between them without restructuring: the
/// port is reserved by the caller with the standard library, so the agent's
/// base URL is known before any runtime exists.
///
/// The state is built by the caller rather than here, so that a failure to
/// build it is reported before the launch announces the bridge as ready — a
/// broken client is a message worth reading, not a ten-second timeout.
pub(crate) async fn serve(
    listener: TcpListener,
    state: Arc<BridgeState>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    axum::serve(listener, server::router(state))
        .with_graceful_shutdown(shutdown)
        .await
        .context("the Codex bridge stopped serving")
}

/// A refusal, in the one shape every surface has to be able to render.
///
/// The three surfaces disagree about the JSON envelope but not about the
/// facts, so the facts live here and each surface renders them
/// ([`BridgeError::anthropic`], [`BridgeError::openai`]). Acceptance criterion
/// 5 — "degrades honestly" — is this type's whole job: `message` names the real
/// cause, never a generic upstream failure.
#[derive(Debug, Clone)]
pub(crate) struct BridgeError {
    pub status: StatusCode,
    /// The Anthropic/OpenAI error taxonomy value: `invalid_request_error`,
    /// `authentication_error`, `rate_limit_error`, `api_error`,
    /// `overloaded_error`.
    pub kind: &'static str,
    pub message: String,
    /// How long the upstream said to wait, when a refusal said so: a
    /// `retry-after`, a rate-limit reset header, or a quota window's reset.
    /// Read only by [`failover`], to decide how long to stay off this
    /// upstream; never rendered, so a refusal reads exactly as it always did.
    pub retry_after: Option<std::time::Duration>,
}

impl BridgeError {
    pub(crate) fn new(status: StatusCode, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    /// The same refusal, carrying the wait its upstream asked for.
    pub(crate) fn with_retry_after(mut self, wait: Option<std::time::Duration>) -> Self {
        self.retry_after = wait;
        self
    }

    /// The client sent something this bridge cannot translate.
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", message)
    }

    /// `auth.json` is missing, unparseable, or its refresh was refused. The
    /// message must say which, and say `codex login`.
    pub(crate) fn auth(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "authentication_error", message)
    }

    /// chatgpt.com answered, and what it answered was a failure. The upstream
    /// text is carried through verbatim — it is the only party that knows.
    pub(crate) fn upstream(status: StatusCode, message: impl Into<String>) -> Self {
        Self::new(status, "api_error", message)
    }

    /// `{"type":"error","error":{"type":…,"message":…}}` — Messages surface.
    pub(crate) fn anthropic(&self) -> Response {
        let body = json!({
            "type": "error",
            "error": { "type": self.kind, "message": self.message },
        });
        (self.status, axum::Json(body)).into_response()
    }

    /// `{"error":{"message":…,"type":…,"param":null,"code":null}}` — Responses
    /// and Chat Completions surfaces.
    pub(crate) fn openai(&self) -> Response {
        let body = json!({
            "error": {
                "message": self.message,
                "type": self.kind,
                "param": serde_json::Value::Null,
                "code": serde_json::Value::Null,
            },
        });
        (self.status, axum::Json(body)).into_response()
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for BridgeError {}

/// Serialises `value` into a `data:` frame, terminated by the blank line SSE
/// requires. Every surface streams, and every one of them got this wrong at
/// least once in the crate being replaced.
pub(crate) fn sse_frame(event: &str, value: &impl Serialize) -> String {
    let data = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned());
    format!("event: {event}\ndata: {data}\n\n")
}

/// `bytes` random bytes as lowercase hex, for the ids the bridge mints.
pub(crate) fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    let _ = getrandom::fill(&mut buffer);
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}
