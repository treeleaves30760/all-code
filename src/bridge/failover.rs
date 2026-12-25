//! Failover: a turn the bridge's upstream refuses for quota is answered by a
//! fallback profile instead, and the session carries on.
//!
//! The agent resends the whole conversation on every request, so the bridge
//! holds everything a second provider needs to take the next turn. What this
//! module adds is the decision of when, and the care that the turn arrives
//! somewhere that can read it.
//!
//! ## When
//!
//! Only a refusal that arrives before a byte of the answer has gone to the
//! agent, and only a quota refusal: HTTP 429, HTTP 402 (the "out of credits"
//! answer OpenRouter and DeepSeek give), and Codex's own exhausted-plan frame
//! ([`super::upstream::UpstreamStream::exhausted_quota`]). Nothing else moves
//! a session:
//!
//! * 400, 401 and 403 are the user's to fix - a bad request, a bad key - and
//!   would follow the session to any provider, or hide a broken login behind a
//!   working one;
//! * 5xx and connection failures are not followed either, in this version.
//!   They are usually a blip the agent's own retry outlasts, and a provider
//!   that is down is not one whose quota is spent: moving a session for an
//!   outage would quietly bill another account for something that clears in a
//!   minute. A local server that is not running is the one case where a
//!   connection failure is a fact rather than a blip; it is left out on
//!   purpose until there is a way to tell the two apart that does not guess;
//! * a stream that fails once it has started is never retried anywhere: the
//!   agent has already shown part of the answer.
//!
//! ## For how long
//!
//! A refused upstream cools down, and while it does the session's turns go
//! straight to the fallback rather than knocking on the limited door each
//! time. The wait is the upstream's own when it names one ([`retry_hint`]:
//! the body's `resets_in_seconds`, `retry-after`, Codex's window headers, the
//! OpenAI and Anthropic reset headers), otherwise [`DEFAULT_COOLDOWN`], and
//! never more than [`MAX_COOLDOWN`] - a plan that resets in six days is asked
//! again hourly, so credits bought in the meantime are noticed. The first
//! turn after the wait goes to the primary again. State is in memory, per
//! bridge process; the background bridge shares one primary cooldown among
//! the routes on one login, because they share the quota it describes.
//!
//! ## History
//!
//! A failed-over turn carries the primary's history. Text, tool calls and
//! tool results translate to any wire. Reasoning does not: Codex's is
//! encrypted for its own account, and what an API provider streams is
//! summary text with no signature. The API wires never send reasoning items
//! ([`super::api`]), so only a turn bound for a Codex login needs care, and it
//! gets it here: a reasoning item with no `encrypted_content` is always
//! dropped (chatgpt.com cannot look up an item it never stored), and once a
//! fallback has served any turn on this bridge every reasoning item is
//! dropped, because there is no telling whose account sealed it. The cost is
//! reasoning continuity on a Codex primary after an episode, not a refusal.
//!
//! ## Telling the user
//!
//! Never on the agent's screen. Each switch, and each return, is a line in
//! [`EVENTS_FILE`] that `alc bridge status` and `alc doctor` summarise, and
//! every turn a fallback serves is a usage row under the fallback's own
//! profile, provider and model, marked with the profile whose session it was.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::affinity::RequestAffinity;
use super::auth::AuthManager;
use super::upstream::{self, Effort, InputItem, Reasoning, UpstreamRequest, UpstreamStream};
use super::{BridgeError, BridgeState, Upstream, UpstreamKind};
use crate::config::{Agent, ProviderKind, ReasoningEffort, Store};
use crate::usage::ledger::Ledger;
use crate::usage::observer::RequestObservation;
use crate::usage::records::Outcome;

/// Where switches and returns are recorded, inside alc's config directory.
pub(crate) const EVENTS_FILE: &str = "failover.jsonl";
/// How long a refused upstream is left alone when it named no wait.
pub(crate) const DEFAULT_COOLDOWN: Duration = Duration::from_secs(5 * 60);
/// The shortest wait honoured: a `retry-after: 0` must not turn into a
/// request per turn against an upstream that has just refused.
const MIN_COOLDOWN: Duration = Duration::from_secs(5);
/// The longest: see the module notes.
pub(crate) const MAX_COOLDOWN: Duration = Duration::from_secs(60 * 60);
/// How far back `alc bridge status` looks for a switch worth mentioning.
const STATUS_WINDOW: u64 = 24 * 60 * 60;

/// Whether a refusal is one this module acts on. See the module notes for
/// everything that is deliberately not.
pub(crate) fn is_quota_refusal(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::PAYMENT_REQUIRED
    )
}

// ---------------------------------------------------------------------------
// Plans: what a fallback is, resolved from the config
// ---------------------------------------------------------------------------

/// One fallback profile, resolved down to what the bridge signs and sends.
#[derive(Debug, Clone)]
pub(crate) struct FallbackPlan {
    pub profile: String,
    pub kind: ProviderKind,
    /// The profile's own default model. A failed-over turn is sent with this
    /// rather than the model the primary was asked for, which the fallback
    /// would not know.
    pub model: String,
    /// The profile's pinned effort, when it pins one; the request's own
    /// effort stands otherwise.
    pub effort: Option<ReasoningEffort>,
    pub upstream: UpstreamKind,
    /// The Codex `auth.json`, for a Codex fallback.
    pub auth_file: Option<PathBuf>,
}

impl FallbackPlan {
    /// The key this fallback signs with, so a launch can mark it for masking.
    pub(crate) fn key(&self) -> Option<&str> {
        match &self.upstream {
            UpstreamKind::Api(endpoint) => endpoint.key.as_deref(),
            UpstreamKind::Codex => None,
        }
    }
}

/// `primary`'s fallbacks, each resolved or with the reason it cannot be.
///
/// Read the way the profile would be read if it were launched: the key from
/// `credentials.toml` or the profile's `api_key_env` in *this* process's
/// environment, the Codex login from the profile's `codex_home` or the
/// environment's. So where this runs matters, and the callers say where:
/// the launch in the user's shell checks the list, and the bridge resolves it
/// again where it runs. `primary_login` is the Codex login the session is
/// already on, if any: a fallback signing in with the same one shares its
/// quota and could not help.
pub(crate) fn resolve(
    store: &Store,
    primary: &str,
    primary_login: Option<&Path>,
) -> Vec<(String, Result<FallbackPlan>)> {
    let Some(provider) = store.config.providers.get(primary) else {
        return Vec::new();
    };
    provider
        .fallback
        .iter()
        // Turned off is a choice, not a fault: the profile is skipped, as
        // it would be if it were not listed.
        .filter(|name| {
            store
                .config
                .providers
                .get(*name)
                .is_none_or(|fallback| fallback.enabled)
        })
        .map(|name| (name.clone(), plan(store, name, primary_login)))
        .collect()
}

fn plan(store: &Store, name: &str, primary_login: Option<&Path>) -> Result<FallbackPlan> {
    let provider = store
        .config
        .providers
        .get(name)
        .with_context(|| format!("profile '{name}' does not exist"))?;
    if !provider.enabled {
        bail!(
            "profile '{name}' is turned off; turn it on with `alc config upsert {name} --enable`"
        );
    }
    if provider.kind == ProviderKind::Codex {
        let auth_file = crate::launch::codex_auth_file(provider)?;
        if primary_login == Some(auth_file.as_path()) {
            bail!(
                "profile '{name}' signs in with the same Codex login as the session it would take over, \
                 so it shares that quota; give it a `codex_home` of its own"
            );
        }
        if !auth_file.is_file() {
            bail!(
                "Codex credentials for profile '{name}' were not found at {}; run {}",
                auth_file.display(),
                crate::launch::codex_login_command(&auth_file)
            );
        }
        return Ok(FallbackPlan {
            profile: name.to_owned(),
            kind: provider.kind,
            model: crate::launch::resolve_codex_model(provider)?,
            effort: provider
                .reasoning_effort
                .or(crate::launch::resolve_codex_effort(provider)?),
            upstream: UpstreamKind::Codex,
            auth_file: Some(auth_file),
        });
    }
    store.credentials.check_shell_key(name, provider, None)?;
    let provider = crate::launch::with_key_auth(store, name, provider);
    let wire = provider.api_wire().with_context(|| {
        format!(
            "profile '{name}' ({}) offers no API alc's bridge speaks",
            provider.kind
        )
    })?;
    let model = provider.model.trim().to_owned();
    if model.is_empty() {
        bail!(
            "profile '{name}' names no model; set one with `alc config upsert {name} --model <id>`"
        );
    }
    let endpoint = crate::launch::api_endpoint(store, name, &provider, wire)?;
    Ok(FallbackPlan {
        profile: name.to_owned(),
        kind: provider.kind,
        model,
        effort: provider.reasoning_effort,
        upstream: UpstreamKind::Api(endpoint),
        auth_file: None,
    })
}

/// Everything a bridge needs to build its [`Failover`], from where it runs.
pub(crate) struct Setup<'a> {
    pub config_dir: &'a Path,
    pub network: &'a crate::network::Network,
    /// The launched profile.
    pub primary: &'a str,
    pub agent: Agent,
    /// The Codex login the session runs on, when it runs on one.
    pub primary_login: Option<&'a Path>,
    /// Shared by every bridge state over the same primary login.
    pub primary_cooldown: Arc<Cooldown>,
    /// The usage ledger, when turns are recorded at all.
    pub ledger: Option<PathBuf>,
}

/// The failover for a bridge, or `None` when the launched profile names no
/// fallback - which is the common case, and costs one read of `config.toml`.
///
/// A fallback that cannot be set up here is left out and recorded as
/// unavailable rather than refusing the bridge: the launch already checked
/// the list in the user's shell, so what fails here is this process's view of
/// it (an environment variable the background bridge never saw), and the
/// session's own provider still works. `login` hands out the Codex credential
/// manager for an `auth.json`, so a process that already holds one for that
/// file shares it: a Codex refresh token is single-use.
pub(crate) fn for_bridge(
    setup: Setup<'_>,
    login: &dyn Fn(&Path) -> Arc<AuthManager>,
) -> Option<Failover> {
    let store = Store::load(Some(setup.config_dir.to_owned())).ok()?;
    let resolved = resolve(&store, setup.primary, setup.primary_login);
    if resolved.is_empty() {
        return None;
    }
    let events = Some(setup.config_dir.join(EVENTS_FILE));
    let mut plans = Vec::new();
    for (name, plan) in resolved {
        match plan {
            Ok(plan) => plans.push(plan),
            Err(error) => append(
                events.as_deref(),
                &Event::Unavailable {
                    ts: crate::usage::ledger::now_unix(),
                    agent: setup.agent,
                    primary: setup.primary.to_owned(),
                    fallback: name,
                    reason: format!("{error:#}"),
                },
            ),
        }
    }
    let failover = Failover::new(setup, plans, events, login);
    // Nothing usable is the same as nothing listed: the bridge then serves
    // exactly as it would without a list.
    (!failover.fallbacks.is_empty()).then_some(failover)
}

// ---------------------------------------------------------------------------
// Live state
// ---------------------------------------------------------------------------

/// Milliseconds since the Unix epoch. Passed in so a test can move time.
pub(crate) type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    })
}

/// An upstream that refused for quota, and until when it is left alone.
#[derive(Debug, Default)]
pub(crate) struct Cooldown(Mutex<Option<Cooling>>);

#[derive(Debug, Clone)]
struct Cooling {
    until_ms: u64,
    reason: String,
}

impl Cooldown {
    fn active(&self, now_ms: u64) -> Option<Cooling> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|cooling| cooling.until_ms > now_ms)
    }

    fn start(&self, now_ms: u64, error: &BridgeError) -> Cooling {
        let wait = error
            .retry_after
            .unwrap_or(DEFAULT_COOLDOWN)
            .clamp(MIN_COOLDOWN, MAX_COOLDOWN);
        let cooling = Cooling {
            until_ms: now_ms.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)),
            reason: describe(error),
        };
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(cooling.clone());
        cooling
    }

    /// Ends a cooldown, saying whether there was one.
    fn clear(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .is_some()
    }
}

/// A refusal in a few words fit for a status line: its taxonomy and status,
/// never the upstream's own text, which is unbounded and not this file's to
/// keep.
fn describe(error: &BridgeError) -> String {
    format!("{} ({})", error.kind, error.status)
}

/// One fallback, live.
pub(crate) struct Fallback {
    profile: String,
    model: String,
    effort: Option<ReasoningEffort>,
    upstream: Upstream,
    ledger: Option<Arc<Ledger>>,
    cooldown: Cooldown,
}

impl Fallback {
    /// The request as this fallback takes it: its own model, its own pinned
    /// effort, and for a Codex login the body shape chatgpt.com's lite lane
    /// insists on (`reasoning.context: "all_turns"`, no parallel calls) and
    /// no reasoning items, none of which it sealed.
    fn adapt(&self, mut request: UpstreamRequest) -> UpstreamRequest {
        request.model.clone_from(&self.model);
        if let Some(effort) = self.effort {
            reasoning(&mut request).effort = Some(Effort::from(effort));
        }
        if matches!(self.upstream, Upstream::Codex(_)) {
            reasoning(&mut request).context = Some("all_turns".to_owned());
            request.parallel_tool_calls = false;
            request.store = false;
            request
                .input
                .retain(|item| !matches!(item, InputItem::Reasoning { .. }));
        }
        request
    }
}

fn reasoning(request: &mut UpstreamRequest) -> &mut Reasoning {
    request.reasoning.get_or_insert(Reasoning {
        effort: None,
        context: None,
        summary: None,
    })
}

/// A bridge's fallbacks, and what it remembers about using them.
pub(crate) struct Failover {
    primary: String,
    agent: Agent,
    primary_cooldown: Arc<Cooldown>,
    fallbacks: Vec<Fallback>,
    /// Whether a fallback has served a turn here, so the history now holds
    /// reasoning a Codex primary did not seal.
    mixed: AtomicBool,
    /// The fallback the last turn went to, while one is serving.
    serving: Mutex<Option<String>>,
    events: Option<PathBuf>,
    clock: Clock,
}

impl Failover {
    fn new(
        setup: Setup<'_>,
        plans: Vec<FallbackPlan>,
        events: Option<PathBuf>,
        login: &dyn Fn(&Path) -> Arc<AuthManager>,
    ) -> Self {
        let Setup {
            primary,
            agent,
            primary_cooldown,
            ledger,
            network,
            ..
        } = setup;
        let mut fallbacks = Vec::new();
        for plan in plans {
            let (upstream, account) = match (&plan.upstream, &plan.auth_file) {
                (UpstreamKind::Codex, Some(auth_file)) => {
                    let auth = login(auth_file);
                    let account = auth.stored_account_id();
                    (Upstream::Codex(auth), account)
                }
                (UpstreamKind::Api(endpoint), _) => {
                    match super::api::ApiUpstream::with_network(endpoint.clone(), network) {
                        Ok(api) => (Upstream::Api(Arc::new(api)), None),
                        Err(error) => {
                            append(
                                events.as_deref(),
                                &Event::Unavailable {
                                    ts: crate::usage::ledger::now_unix(),
                                    agent,
                                    primary: primary.to_owned(),
                                    fallback: plan.profile.clone(),
                                    reason: format!("{error:#}"),
                                },
                            );
                            continue;
                        }
                    }
                }
                // A plan is built with its login or not at all.
                (UpstreamKind::Codex, None) => continue,
            };
            let ledger = ledger.as_deref().map(|path| {
                Arc::new(Ledger::new(
                    path.to_owned(),
                    agent,
                    plan.profile.clone(),
                    plan.kind,
                    account,
                ))
            });
            fallbacks.push(Fallback {
                profile: plan.profile,
                model: plan.model,
                effort: plan.effort,
                upstream,
                ledger,
                cooldown: Cooldown::default(),
            });
        }
        Self {
            primary: primary.to_owned(),
            agent,
            primary_cooldown,
            fallbacks,
            mixed: AtomicBool::new(false),
            serving: Mutex::new(None),
            events,
            clock: system_clock(),
        }
    }

    /// The same failover on another clock, for tests that move time.
    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Whether the primary is cooling down, so a turn should go straight to
    /// the fallbacks.
    pub(crate) fn primary_cooling(&self) -> bool {
        self.primary_cooldown.active(self.now()).is_some()
    }

    /// Notes a quota refusal from the primary.
    pub(crate) fn primary_refused(&self, error: &BridgeError) {
        self.primary_cooldown.start(self.now(), error);
    }

    /// Notes that the primary answered, ending any episode.
    pub(crate) fn primary_served(&self) {
        let cooled = self.primary_cooldown.clear();
        let returned = self
            .serving
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .is_some();
        if cooled || returned {
            append(
                self.events.as_deref(),
                &Event::Recovered {
                    ts: self.now() / 1000,
                    agent: self.agent,
                    primary: self.primary.clone(),
                },
            );
        }
    }

    fn fallback_served(&self, fallback: &Fallback) {
        self.mixed.store(true, Ordering::Relaxed);
        let mut serving = self.serving.lock().unwrap_or_else(PoisonError::into_inner);
        if serving.as_deref() == Some(fallback.profile.as_str()) {
            return;
        }
        *serving = Some(fallback.profile.clone());
        drop(serving);
        let now = self.now();
        let cooling = self.primary_cooldown.active(now);
        append(
            self.events.as_deref(),
            &Event::Failover {
                ts: now / 1000,
                agent: self.agent,
                primary: self.primary.clone(),
                to: fallback.profile.clone(),
                reason: cooling
                    .as_ref()
                    .map_or_else(|| "refused for quota".to_owned(), |c| c.reason.clone()),
                retry_at: cooling.map(|cooling| cooling.until_ms / 1000),
            },
        );
    }

    /// Drops what a Codex upstream cannot read from a request bound for it.
    /// See the module notes; a request to an API upstream is left alone,
    /// because its wire never carries reasoning at all.
    fn sanitise(&self, upstream: &Upstream, request: &mut UpstreamRequest) {
        if !matches!(upstream, Upstream::Codex(_)) {
            return;
        }
        let mixed = self.mixed.load(Ordering::Relaxed);
        request.input.retain(|item| match item {
            InputItem::Reasoning {
                encrypted_content, ..
            } => !mixed && !encrypted_content.is_empty(),
            _ => true,
        });
    }

    /// The same care for a Responses body the bridge forwards rather than
    /// rebuilds ([`super::responses`]): its `input` is the client's own.
    pub(crate) fn sanitise_json(&self, body: &mut Value) {
        let mixed = self.mixed.load(Ordering::Relaxed);
        if let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) {
            input.retain(|item| {
                if item.get("type").and_then(Value::as_str) != Some("reasoning") {
                    return true;
                }
                let signed = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .is_some_and(|sealed| !sealed.is_empty());
                signed && !mixed
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// Opens `request` on `upstream`, treating a Codex stream that opens with an
/// exhausted plan as the 429 it is.
async fn open(
    state: &BridgeState,
    upstream: &Upstream,
    request: UpstreamRequest,
    affinity: Option<&RequestAffinity>,
    observed: Option<RequestObservation>,
) -> Result<UpstreamStream, BridgeError> {
    let kept = observed.clone();
    let mut stream = upstream::send_on(state, upstream, request, affinity, observed).await?;
    if matches!(upstream, Upstream::Codex(_))
        && let Some(refusal) = stream.exhausted_quota().await
    {
        if let Some(observation) = kept {
            observation.finish(Outcome::Failed);
        }
        return Err(refusal);
    }
    Ok(stream)
}

/// [`upstream::send_with_affinity`] for a bridge with fallbacks.
pub(crate) async fn send(
    state: &BridgeState,
    failover: &Failover,
    request: UpstreamRequest,
    affinity: Option<&RequestAffinity>,
    observed: Option<RequestObservation>,
) -> Result<UpstreamStream, BridgeError> {
    if failover.primary_cooling() {
        // The request was never sent to the primary; its row would say it was.
        if let Some(observation) = &observed {
            observation.discard();
        }
        let tried = match serve_fallbacks(state, failover, &request, observed.as_ref()).await {
            Ok(stream) => return Ok(stream),
            Err(tried) => tried,
        };
        // Every fallback refused or is cooling too: ask the primary anyway,
        // which may have recovered early and costs one request to find out.
        let observed = observed
            .zip(state.ledger.clone())
            .map(|(observation, ledger)| observation.retarget(ledger, &request.model));
        return match primary(state, failover, request, affinity, observed).await {
            Ok(stream) => Ok(stream),
            Err(error) => Err(tried.explain(error)),
        };
    }
    let template = observed.clone();
    let error = match primary(state, failover, request.clone(), affinity, observed).await {
        Ok(stream) => return Ok(stream),
        Err(error) if is_quota_refusal(error.status) => error,
        Err(error) => return Err(error),
    };
    match serve_fallbacks(state, failover, &request, template.as_ref()).await {
        Ok(stream) => Ok(stream),
        Err(tried) => Err(tried.explain(error)),
    }
}

async fn primary(
    state: &BridgeState,
    failover: &Failover,
    mut request: UpstreamRequest,
    affinity: Option<&RequestAffinity>,
    observed: Option<RequestObservation>,
) -> Result<UpstreamStream, BridgeError> {
    failover.sanitise(&state.upstream, &mut request);
    match open(state, &state.upstream, request, affinity, observed).await {
        Ok(stream) => {
            failover.primary_served();
            Ok(stream)
        }
        Err(error) => {
            if is_quota_refusal(error.status) {
                failover.primary_refused(&error);
            }
            Err(error)
        }
    }
}

/// What the fallbacks said, for the error the agent sees when none answered.
#[derive(Debug, Default)]
pub(crate) struct Tried(Vec<String>);

impl Tried {
    /// `error` - the primary's own refusal - with the fallbacks' answers
    /// appended. The status and taxonomy stay the primary's: a fallback's 401
    /// told to Claude Code as a 401 would send the user to log in again to
    /// the wrong thing.
    pub(crate) fn explain(self, mut error: BridgeError) -> BridgeError {
        if !self.0.is_empty() {
            error.message = format!(
                "{} (alc's fallback profiles could not take the turn either: {})",
                error.message,
                self.0.join("; ")
            );
        }
        error
    }
}

/// Tries each fallback in order, answering with the first stream one opens.
///
/// `template` is the request's observation, if turns are recorded: each
/// attempt is recorded under the fallback that made it, with the session's
/// own profile noted ([`crate::usage::records::UsageRecord::failover_from`]).
pub(crate) async fn serve_fallbacks(
    state: &BridgeState,
    failover: &Failover,
    request: &UpstreamRequest,
    template: Option<&RequestObservation>,
) -> Result<UpstreamStream, Tried> {
    let mut tried = Tried::default();
    for fallback in &failover.fallbacks {
        let now = failover.now();
        if fallback.cooldown.active(now).is_some() {
            tried
                .0
                .push(format!("'{}' is resting after a refusal", fallback.profile));
            continue;
        }
        let adapted = fallback.adapt(request.clone());
        let observed = template
            .zip(fallback.ledger.clone())
            .map(|(template, ledger)| {
                let observation = template.retarget(ledger, &adapted.model);
                observation.update(|record| record.failover_from = Some(failover.primary.clone()));
                observation
            });
        match open(state, &fallback.upstream, adapted, None, observed).await {
            Ok(stream) => {
                failover.fallback_served(fallback);
                return Ok(stream);
            }
            Err(error) => {
                // Whatever the reason - quota, a bad key, a server that is not
                // running - asking again on the very next turn would fail the
                // same way, so this one rests too.
                fallback.cooldown.start(now, &error);
                tried
                    .0
                    .push(format!("'{}' answered {}", fallback.profile, error.message));
            }
        }
    }
    Err(tried)
}

// ---------------------------------------------------------------------------
// How long to wait
// ---------------------------------------------------------------------------

/// The wait a quota refusal names, if it names one; `None` for any other
/// refusal, which is not this module's to time.
///
/// Read in order of how specific each source is: the body's own reset
/// (chatgpt.com's `usage_limit_reached` carries `resets_in_seconds`), the
/// standard `retry-after`, Codex's per-window headers (only windows at their
/// limit count), OpenAI's `x-ratelimit-reset-*`, Anthropic's
/// `anthropic-ratelimit-*-reset`. `now` is Unix seconds.
pub(crate) fn retry_hint(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    now: u64,
) -> Option<Duration> {
    if !is_quota_refusal(status) {
        return None;
    }
    body_reset(body, now)
        .or_else(|| retry_after(headers, now))
        .or_else(|| codex_windows(headers))
        .or_else(|| {
            ["x-ratelimit-reset-requests", "x-ratelimit-reset-tokens"]
                .into_iter()
                .filter_map(|name| header(headers, name).and_then(duration_text))
                .max()
        })
        .or_else(|| {
            [
                "anthropic-ratelimit-requests-reset",
                "anthropic-ratelimit-tokens-reset",
                "anthropic-ratelimit-input-tokens-reset",
                "anthropic-ratelimit-output-tokens-reset",
            ]
            .into_iter()
            .filter_map(|name| header(headers, name).and_then(|text| until_rfc3339(text, now)))
            .max()
        })
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)?
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn body_reset(body: &[u8], now: u64) -> Option<Duration> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let read = |key: &str| {
        value
            .pointer(&format!("/error/{key}"))
            .or_else(|| value.get(key))
            .and_then(Value::as_u64)
    };
    read("resets_in_seconds")
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .or_else(|| {
            read("resets_at")
                .filter(|at| *at > now)
                .map(|at| Duration::from_secs(at - now))
        })
}

fn retry_after(headers: &HeaderMap, now: u64) -> Option<Duration> {
    let text = header(headers, "retry-after")?;
    if let Ok(seconds) = text.parse::<f64>() {
        return (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(text).ok()?.timestamp();
    let at = u64::try_from(at).ok()?;
    (at > now).then(|| Duration::from_secs(at - now))
}

fn codex_windows(headers: &HeaderMap) -> Option<Duration> {
    ["x-codex-primary", "x-codex-secondary"]
        .into_iter()
        .filter(|window| {
            header(headers, &format!("{window}-used-percent"))
                .and_then(|text| text.parse::<f64>().ok())
                .is_some_and(|used| used >= 100.0)
        })
        .filter_map(|window| {
            header(headers, &format!("{window}-reset-after-seconds"))?
                .parse::<u64>()
                .ok()
                .filter(|seconds| *seconds > 0)
        })
        .max()
        .map(Duration::from_secs)
}

fn until_rfc3339(text: &str, now: u64) -> Option<Duration> {
    let at = u64::try_from(chrono::DateTime::parse_from_rfc3339(text).ok()?.timestamp()).ok()?;
    (at > now).then(|| Duration::from_secs(at - now))
}

/// A Go-style duration as OpenAI writes its reset headers - `1s`, `6m0s`,
/// `20ms`, `1h2m3.5s` - or a bare number of seconds.
fn duration_text(text: &str) -> Option<Duration> {
    let mut total = 0.0_f64;
    let mut number = String::new();
    let mut units = 0;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character.is_ascii_digit() || character == '.' {
            number.push(character);
            continue;
        }
        let value: f64 = number.parse().ok()?;
        number.clear();
        let scale = match character {
            'h' => 3600.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                0.001
            }
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        total += value * scale;
        units += 1;
    }
    if !number.is_empty() {
        if units > 0 {
            return None;
        }
        total = number.parse().ok()?;
    }
    (total.is_finite() && total >= 0.0).then(|| Duration::from_secs_f64(total))
}

// ---------------------------------------------------------------------------
// Telling the user
// ---------------------------------------------------------------------------

/// One line of [`EVENTS_FILE`]. Names and reasons only: never a key, never
/// an upstream's own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub(crate) enum Event {
    /// `primary`'s turns go to `to` from now on.
    Failover {
        ts: u64,
        agent: Agent,
        primary: String,
        to: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<u64>,
    },
    /// `primary` answered again.
    Recovered {
        ts: u64,
        agent: Agent,
        primary: String,
    },
    /// A fallback the config names could not be set up where the bridge runs.
    Unavailable {
        ts: u64,
        agent: Agent,
        primary: String,
        fallback: String,
        reason: String,
    },
}

impl Event {
    fn ts(&self) -> u64 {
        match self {
            Self::Failover { ts, .. }
            | Self::Recovered { ts, .. }
            | Self::Unavailable { ts, .. } => *ts,
        }
    }

    fn primary(&self) -> &str {
        match self {
            Self::Failover { primary, .. }
            | Self::Recovered { primary, .. }
            | Self::Unavailable { primary, .. } => primary,
        }
    }
}

/// Appends one event, as the usage ledger appends a row: one `write_all` of
/// one line on an append handle, and a failure dropped - a diagnostic must
/// never cost a turn.
fn append(path: Option<&Path>, event: &Event) {
    use std::io::Write as _;
    let Some(path) = path else {
        return;
    };
    let Ok(mut line) = serde_json::to_string(event) else {
        return;
    };
    line.push('\n');
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
}

/// The events of the last day, oldest first.
pub(crate) fn recent_events(config_dir: &Path, now: u64) -> Vec<Event> {
    let Ok(text) = std::fs::read_to_string(config_dir.join(EVENTS_FILE)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Event>(line).ok())
        .filter(|event| event.ts().saturating_add(STATUS_WINDOW) >= now)
        .collect()
}

/// `label  value` rows for `alc bridge status` and `alc doctor`: the latest
/// switch or return per launched profile over the last day, and any fallback
/// that could not be set up. Nothing at all when nothing happened.
pub(crate) fn status_rows(config_dir: &Path, now: u64) -> Vec<(&'static str, String)> {
    let events = recent_events(config_dir, now);
    let mut latest: Vec<&Event> = Vec::new();
    for event in events
        .iter()
        .filter(|event| !matches!(event, Event::Unavailable { .. }))
    {
        latest.retain(|seen| seen.primary() != event.primary());
        latest.push(event);
    }
    let mut rows = Vec::new();
    for event in latest {
        match event {
            Event::Failover {
                ts,
                primary,
                to,
                reason,
                retry_at,
                ..
            } => {
                let retry = match retry_at {
                    Some(at) if *at > now => format!("asked again in {}", span(at - now)),
                    _ => "asked again on the next turn".to_owned(),
                };
                rows.push((
                    "failover",
                    format!(
                        "{primary} -> {to} since {} ago · {primary} refused for quota: {reason} · {retry}",
                        span(now.saturating_sub(*ts))
                    ),
                ));
            }
            Event::Recovered { ts, primary, .. } => rows.push((
                "failover",
                format!(
                    "{primary} is serving its own turns again, since {} ago",
                    span(now.saturating_sub(*ts))
                ),
            )),
            Event::Unavailable { .. } => {}
        }
    }
    let mut unavailable: Vec<&Event> = Vec::new();
    for event in events
        .iter()
        .filter(|event| matches!(event, Event::Unavailable { .. }))
    {
        unavailable.retain(|seen| match (seen, event) {
            (
                Event::Unavailable {
                    primary: a,
                    fallback: x,
                    ..
                },
                Event::Unavailable {
                    primary: b,
                    fallback: y,
                    ..
                },
            ) => (a, x) != (b, y),
            _ => true,
        });
        unavailable.push(event);
    }
    for event in unavailable {
        if let Event::Unavailable {
            ts,
            primary,
            fallback,
            reason,
            ..
        } = event
        {
            rows.push((
                "fallback",
                format!(
                    "{primary}'s fallback {fallback} could not be set up {} ago: {reason}",
                    span(now.saturating_sub(*ts))
                ),
            ));
        }
    }
    rows
}

fn span(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{} min", seconds / 60),
        _ => format!("{}h{:02}", seconds / 3600, (seconds % 3600) / 60),
    }
}

#[cfg(test)]
mod tests;
