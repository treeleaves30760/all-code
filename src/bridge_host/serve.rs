//! The background bridge process. See the module above for why it exists.

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use futures_util::StreamExt;

use crate::bridge::auth::AuthManager;
use crate::bridge::{BridgeConfig, BridgeError, BridgeState, UpstreamKind};
use crate::config::Agent;

use super::files;
use super::files::RouteKind;

/// How long a bridge with nothing to do stays up. The helper Claude Code runs
/// before a request starts it again, so this only decides how long an idle
/// process lingers.
const IDLE_LIMIT: Duration = Duration::from_secs(60 * 60);
const IDLE_CHECK: Duration = Duration::from_secs(60);
/// How long an explicit stop waits for streaming turns before it ends them.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How many times a start asks a port it could not bind whether an alc bridge
/// is there, and how long it waits between asking. Four pauses, a little over
/// a second, is all the delay this adds by itself; each ask is separately
/// bounded by the hello timeout.
const PROBE_TRIES: u32 = 5;
const PROBE_PAUSE: Duration = Duration::from_millis(300);

pub(crate) struct Host {
    config_dir: PathBuf,
    token: String,
    port: u16,
    instance: String,
    observer_key: super::observer_auth::ObserverKey,
    routes: Mutex<HashMap<String, Arc<BridgeState>>>,
    logins: Mutex<HashMap<PathBuf, Arc<AuthManager>>>,
    /// One quota per login, so one cooldown per login: every route over an
    /// `auth.json` stays off it once any of them has been refused.
    cooldowns: Mutex<HashMap<PathBuf, Arc<crate::bridge::failover::Cooldown>>>,
    forward: Mutex<HashMap<String, ForwardEntry>>,
    activity: Activity,
    stop: Arc<tokio::sync::Notify>,
}

/// The target is replaced only with a superset of this frozen route's accepted
/// credential digests. Other sessions still holding the previous key continue
/// working; no secret is stored here and keys never cross route identities.
struct ForwardEntry {
    key_digests: Vec<String>,
    target: Arc<crate::usage::forward::ForwardTarget>,
}

/// Whether anything is using the bridge: requests still in flight, and when
/// the last one started or finished, in Unix seconds.
struct Activity {
    in_flight: AtomicUsize,
    last: AtomicU64,
}

impl Activity {
    fn new(now: u64) -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            last: AtomicU64::new(now),
        }
    }

    /// How long the bridge has had nothing to do at `now`. Zero while any
    /// request - a turn streaming for ten minutes included - is in flight.
    fn idle_for(&self, now: u64) -> Duration {
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return Duration::ZERO;
        }
        Duration::from_secs(now.saturating_sub(self.last.load(Ordering::SeqCst)))
    }
}

impl Host {
    fn new(config_dir: &Path, token: String, port: u16) -> Result<Self> {
        Ok(Self {
            config_dir: config_dir.to_owned(),
            token,
            port,
            instance: crate::remote::generate_token()?,
            observer_key: super::observer_auth::ObserverKey::load(config_dir)?,
            routes: Mutex::default(),
            logins: Mutex::default(),
            cooldowns: Mutex::default(),
            forward: Mutex::default(),
            activity: Activity::new(crate::usage::ledger::now_unix()),
            stop: Arc::new(tokio::sync::Notify::new()),
        })
    }

    /// The bridge state for route `id`, built from its record the first time.
    ///
    /// The build runs on tokio's blocking pool, never on a request's worker:
    /// it reads the route file.
    async fn route(self: &Arc<Self>, id: &str) -> Result<Arc<BridgeState>, BridgeError> {
        if let Some(state) = self
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
        {
            return Ok(Arc::clone(state));
        }
        let host = Arc::clone(self);
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || host.build_route(&id))
            .await
            .map_err(|error| {
                BridgeError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "api_error",
                    format!("alc's background bridge could not set up a route: {error}"),
                )
            })?
    }

    /// The one credential manager this process keeps for `auth_file`: a
    /// Codex refresh token is single-use, so two managers over one file would
    /// spend it twice.
    fn login(&self, auth_file: &Path) -> Arc<AuthManager> {
        Arc::clone(
            self.logins
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(auth_file.to_owned())
                .or_insert_with(|| Arc::new(AuthManager::new(auth_file.to_owned()))),
        )
    }

    /// Blocking: see [`Self::route`].
    fn build_route(&self, id: &str) -> Result<Arc<BridgeState>, BridgeError> {
        let record = files::read_route(&self.config_dir, id)
            .ok()
            .flatten()
            .ok_or_else(|| {
                BridgeError::new(
                    StatusCode::NOT_FOUND,
                    "not_found_error",
                    format!(
                        "alc's background bridge has no route {id}; start `alc claude` once with \
                         that profile to recreate it"
                    ),
                )
            })?;
        let ledger = Some(self.config_dir.join(crate::usage::ledger::LEDGER_FILE));
        let network = crate::network::Network::current().map_err(|error| {
            BridgeError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "api_error",
                format!("{error:#}"),
            )
        })?;
        let built = match record.kind {
            RouteKind::Codex => {
                let login = self.login(&record.auth_file);
                // Read from this process's config and environment: see
                // `bridge::failover::resolve` for what that means for keys.
                let failover = crate::bridge::failover::for_bridge(
                    crate::bridge::failover::Setup {
                        config_dir: &self.config_dir,
                        network: &network,
                        primary: &record.profile,
                        agent: Agent::Claude,
                        primary_login: Some(&record.auth_file),
                        primary_cooldown: Arc::clone(
                            self.cooldowns
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .entry(record.auth_file.clone())
                                .or_default(),
                        ),
                        ledger: ledger.clone(),
                    },
                    &|auth_file| self.login(auth_file),
                );
                let config = BridgeConfig {
                    auth_file: record.auth_file.clone(),
                    effort: None,
                    responses_api: false,
                    agent: Agent::Claude,
                    provider: record.profile.clone(),
                    ledger,
                    code_assist: None,
                    claude_tiers: Some(record.tiers),
                    upstream: UpstreamKind::Codex,
                };
                BridgeState::with_auth(config, login, &network).map(|state| match failover {
                    Some(failover) => state.with_failover(failover),
                    None => state,
                })
            }
        };
        let state = Arc::new(built.map_err(|error| {
            BridgeError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "api_error",
                format!("{error:#}"),
            )
        })?);
        // Two first requests can race to build one route; the first one in
        // is the one every later request gets.
        Ok(Arc::clone(
            self.routes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id.to_owned())
                .or_insert(state),
        ))
    }
}

pub(crate) fn router(host: Arc<Host>) -> Router {
    let guarded = Router::new()
        .route("/alc/hello", get(hello))
        .route("/alc/stop", post(stop))
        .route("/alc/forward", post(register_forward))
        .route("/r/{route}/v1/messages", post(messages))
        .route("/r/{route}/v1/messages/count_tokens", post(count_tokens))
        // Added innermost first, so only a request that got past the token
        // reaches the activity clock. `/healthz` is unauthenticated on
        // purpose - a supervisor or a watch loop polling it once a minute
        // would otherwise hold an idle bridge open for ever - and a request
        // that presented no token alc issued is nothing this bridge can do
        // work for either.
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&host),
            track_activity,
        ))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&host),
            require_token,
        ));
    let forwarding = Router::new()
        .route("/f/{route}/{*suffix}", any(forward))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&host),
            track_activity,
        ));
    Router::new()
        .route("/healthz", get(|| async { (StatusCode::OK, "ok") }))
        .route("/alc/observer-hello", get(observer_hello))
        .route(
            "/alc/observer-forward",
            post(register_observer_forward).layer(DefaultBodyLimit::max(8192)),
        )
        .merge(guarded)
        .merge(forwarding)
        // A long session's turn carries megabytes; the upstream decides what
        // is too large, as it does for the in-process adapter.
        .layer(DefaultBodyLimit::disable())
        .with_state(host)
}

async fn require_token(State(host): State<Arc<Host>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    // Every credential the request carries, not the first header that
    // happens to be present: alc's own Codex document sets
    // `ANTHROPIC_API_KEY` to the empty string, and a client that forwards
    // that empty `x-api-key` alongside the bearer the helper gave it is
    // presenting the right token in the other header.
    let mut presented = headers
        .get_all("x-api-key")
        .into_iter()
        .filter_map(|value| value.to_str().ok())
        .chain(
            headers
                .get_all(header::AUTHORIZATION)
                .into_iter()
                .filter_map(|value| value.to_str().ok())
                .filter_map(|value| value.strip_prefix("Bearer ")),
        );
    if presented.any(|token| same(token.as_bytes(), host.token.as_bytes())) {
        return next.run(request).await;
    }
    BridgeError::auth(
        "this request did not carry the token of alc's background bridge; Claude Code gets it \
         from `alc claude-credential` through apiKeyHelper - run `alc bridge status`",
    )
    .anthropic()
}

/// Compares without an early exit, so the time taken says nothing about how
/// much of a guess was right.
fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0_u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Counts a request as activity until the last byte of its response has gone,
/// so a turn that streams for ten minutes keeps the bridge up.
async fn track_activity(State(host): State<Arc<Host>>, request: Request, next: Next) -> Response {
    let guard = InFlight::begin(Arc::clone(&host));
    let response = next.run(request).await;
    let (parts, body) = response.into_parts();
    // The guard rides the body's stream: it is dropped when the stream is,
    // which is the last byte of the response or the client walking away -
    // never when this function returns. Deleting this capture is deleting the
    // guarantee, which is why two tests drive a real streaming response
    // through here rather than moving the counter by hand.
    let body = Body::from_stream(body.into_data_stream().map(move |chunk| {
        let _held = &guard;
        chunk
    }));
    Response::from_parts(parts, body)
}

struct InFlight(Arc<Host>);

impl InFlight {
    fn begin(host: Arc<Host>) -> Self {
        host.activity.in_flight.fetch_add(1, Ordering::SeqCst);
        host.activity
            .last
            .store(crate::usage::ledger::now_unix(), Ordering::SeqCst);
        Self(host)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0
            .activity
            .last
            .store(crate::usage::ledger::now_unix(), Ordering::SeqCst);
        self.0.activity.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn greeting(host: &Host) -> super::Hello {
    super::Hello {
        instance: host.instance.clone(),
        alc: env!("CARGO_PKG_VERSION").to_owned(),
        pid: std::process::id(),
        port: host.port,
        generation: match crate::runtime::scope() {
            crate::runtime::RuntimeScope::Legacy => None,
            scope => Some(scope.identity().to_owned()),
        },
        protocol: match crate::runtime::scope() {
            crate::runtime::RuntimeScope::Legacy => 0,
            crate::runtime::RuntimeScope::Generation(_) => super::PROTOCOL,
        },
        capabilities: vec![
            super::FORWARD_CAPABILITY.to_owned(),
            super::REQUEST_METRICS_CAPABILITY.to_owned(),
        ],
    }
}

async fn hello(State(host): State<Arc<Host>>) -> Response {
    axum::Json(greeting(&host)).into_response()
}

async fn observer_hello(State(host): State<Arc<Host>>, headers: HeaderMap) -> Response {
    let expected_host = format!("127.0.0.1:{}", host.port);
    let mut hosts = headers.get_all(header::HOST).iter();
    let mut challenges = headers.get_all("x-alc-observer-challenge").iter();
    let nonce = challenges.next().and_then(|value| value.to_str().ok());
    if headers.contains_key(header::ORIGIN)
        || hosts.next().and_then(|value| value.to_str().ok()) != Some(expected_host.as_str())
        || hosts.next().is_some()
        || challenges.next().is_some()
        || nonce.is_none_or(|nonce| {
            nonce.len() != 43
                || !nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let hello = greeting(&host);
    let Ok(proof) = host.observer_key.proof(nonce.unwrap_or_default(), &hello) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    axum::Json(super::observer_auth::AuthenticatedHello { hello, proof }).into_response()
}

async fn register_observer_forward(
    State(host): State<Arc<Host>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected_host = format!("127.0.0.1:{}", host.port);
    let mut hosts = headers.get_all(header::HOST).iter();
    if headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key("x-api-key")
        || hosts.next().and_then(|value| value.to_str().ok()) != Some(expected_host.as_str())
        || hosts.next().is_some()
        || body.len() > 8192
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(body) = std::str::from_utf8(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(control) = host
        .observer_key
        .open_forward_control(&host.instance, host.port, body)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !same(control.token.as_bytes(), host.token.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _activity = InFlight::begin(Arc::clone(&host));
    register_forward_inner(host, control.registration).await
}

async fn register_forward(
    State(host): State<Arc<Host>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if headers.contains_key(header::ORIGIN) || body.len() > 8192 {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(registration) = serde_json::from_slice::<super::ForwardRegistration>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    register_forward_inner(host, registration).await
}

async fn register_forward_inner(
    host: Arc<Host>,
    registration: super::ForwardRegistration,
) -> Response {
    // Route and CA bundle reads must not stall a worker serving active streams.
    tokio::task::spawn_blocking(move || build_forward_target(&host, registration))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn build_forward_target(host: &Host, registration: super::ForwardRegistration) -> Response {
    if registration.key_digests.is_empty()
        || registration.key_digests.len() > 4
        || registration.key_digests.iter().any(|digest| {
            digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(Some(route)) = files::read_forward(&host.config_dir, &registration.route) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ledger = Arc::new(crate::usage::ledger::Ledger::new(
        host.config_dir.join(crate::usage::ledger::LEDGER_FILE),
        Agent::Claude,
        route.profile,
        route.kind,
        None,
    ));
    let mut entries = host.forward.lock().unwrap_or_else(PoisonError::into_inner);
    let mut key_digests = entries
        .get(&route.id)
        .map_or_else(Vec::new, |entry| entry.key_digests.clone());
    for digest in registration.key_digests {
        if !key_digests.contains(&digest) {
            key_digests.push(digest);
        }
    }
    // A bounded set prevents repeated local registrations from growing the
    // host without limit. Refusal leaves the previous live target intact.
    if key_digests.len() > 256 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match crate::usage::forward::ForwardTarget::new(&route.upstream, ledger, key_digests.clone()) {
        Ok(target) => {
            entries.insert(
                route.id,
                ForwardEntry {
                    key_digests,
                    target: Arc::new(target),
                },
            );
            StatusCode::NO_CONTENT.into_response()
        }
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn forward(
    State(host): State<Arc<Host>>,
    UrlPath((route, _)): UrlPath<(String, String)>,
    mut request: Request,
) -> Response {
    let expected_host = format!("127.0.0.1:{}", host.port);
    let mut hosts = request.headers().get_all(header::HOST).iter();
    if request.headers().contains_key(header::ORIGIN)
        || hosts.next().and_then(|host| host.to_str().ok()) != Some(expected_host.as_str())
        || hosts.next().is_some()
        || request
            .uri()
            .authority()
            .is_some_and(|authority| authority.as_str() != expected_host)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut auth = request.headers().get_all(header::AUTHORIZATION).iter();
    let mut keys = request.headers().get_all("x-api-key").iter();
    let authorization = auth.next();
    let api_key = keys.next();
    if auth.next().is_some() || keys.next().is_some() {
        return BridgeError::auth("ambiguous local observer credentials").anthropic();
    }
    let authorization = authorization
        .filter(|value| !value.is_empty() && !matches!(value.as_bytes(), b"Bearer" | b"Bearer "))
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.strip_prefix("Bearer "))
        });
    let api_key = api_key
        .filter(|value| !value.is_empty())
        .map(|value| value.to_str().ok());
    let credential = match (authorization, api_key) {
        // Claude Code puts what its apiKeyHelper prints in both headers
        // (measured with 2.1.352). One credential twice is not ambiguous.
        (Some(Some(bearer)), Some(Some(key))) if same(bearer.as_bytes(), key.as_bytes()) => {
            Some(key)
        }
        (Some(_), Some(_)) => {
            return BridgeError::auth("ambiguous local observer credentials").anthropic();
        }
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => {
            return BridgeError::auth("missing local observer credential").anthropic();
        }
    };
    let Some(credential) = credential else {
        return BridgeError::auth("invalid local observer credential").anthropic();
    };
    let Ok(native_key) = host.observer_key.open(&route, &host.instance, credential) else {
        return BridgeError::auth("invalid local observer credential; rerun apiKeyHelper")
            .anthropic();
    };
    // The vendor gets the key in the headers the client chose, as it would
    // without the observer.
    let mut native = Vec::new();
    for (name, value) in [
        (
            header::AUTHORIZATION,
            authorization.map(|_| format!("Bearer {native_key}")),
        ),
        (
            header::HeaderName::from_static("x-api-key"),
            api_key.map(|_| native_key.clone()),
        ),
    ] {
        let Some(value) = value else { continue };
        let Ok(mut value) = header::HeaderValue::from_str(&value) else {
            return BridgeError::auth("invalid local observer credential").anthropic();
        };
        value.set_sensitive(true);
        native.push((name, value));
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    request.headers_mut().remove("x-api-key");
    request.headers_mut().extend(native);
    let target = host
        .forward
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&route)
        .map(|entry| Arc::clone(&entry.target));
    let Some(target) = target else {
        return BridgeError::auth("forwarding route has not registered a credential; rerun its apiKeyHelper or relaunch with --metrics").anthropic();
    };
    // The raw URI, rather than decoded wildcard, retains escapes verbatim.
    let prefix = format!("/f/{route}");
    let path = request.uri().path();
    let Some(raw) = path
        .strip_prefix(&prefix)
        .filter(|suffix| suffix.starts_with('/'))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let raw = raw.to_owned();
    crate::usage::forward::relay(target, &raw, request).await
}

async fn stop(State(host): State<Arc<Host>>) -> StatusCode {
    host.stop.notify_one();
    StatusCode::ACCEPTED
}

async fn messages(
    State(host): State<Arc<Host>>,
    UrlPath(route): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match host.route(&route).await {
        Ok(state) => crate::bridge::messages::handle_messages(State(state), headers, body).await,
        Err(error) => error.anthropic(),
    }
}

async fn count_tokens(
    State(host): State<Arc<Host>>,
    UrlPath(route): UrlPath<String>,
    body: Bytes,
) -> Response {
    match host.route(&route).await {
        Ok(state) => crate::bridge::messages::handle_count_tokens(State(state), body).await,
        Err(error) => error.anthropic(),
    }
}

async fn watch_idle(host: Arc<Host>) {
    loop {
        tokio::time::sleep(IDLE_CHECK).await;
        if host.activity.idle_for(crate::usage::ledger::now_unix()) >= IDLE_LIMIT {
            host.stop.notify_one();
            return;
        }
    }
}

/// Runs the bridge until it is stopped or has been idle for [`IDLE_LIMIT`].
pub(crate) fn run(config_dir: &Path) -> Result<u8> {
    crate::runtime::require_own_generation()?;
    let token = files::load_or_create_token(config_dir)?;
    let mut owner = crate::file_lock::FileLock::acquire_timeout(
        &super::owner_lock_path(config_dir),
        Duration::ZERO,
    )
    .context("a bridge already owns this runtime; its token and settings were left untouched")?;
    // Who owns the runtime, until the owner lock says so below: a starter
    // whose own bridge found this one here waits for this one.
    let starting = super::StartingMark::write(config_dir);
    let (listener, port, token) = bind(config_dir, token)?;
    listener
        .set_nonblocking(true)
        .context("failed to prepare the bridge's listener")?;
    // Seen only when run in a terminal; a detached bridge has no stderr.
    eprintln!("alc bridge listening on 127.0.0.1:{port}");
    let host = Arc::new(Host::new(config_dir, token, port)?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("failed to start the bridge's runtime")?;
    // On record as serving from here on: a starter that finds this process
    // alive and its endpoint silent knows the start is over and the bridge is
    // stuck, and waits for it only briefly (`SILENT_BRIDGE`). Held, and
    // cleared, with the owner lock.
    owner.record_holder();
    drop(starting);
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(listener)
            .context("failed to hand the bridge's listener to its runtime")?;
        tokio::spawn(watch_idle(Arc::clone(&host)));
        let stop = Arc::clone(&host.stop);
        axum::serve(listener, router(host))
            .with_graceful_shutdown(async move {
                stop.notified().await;
                // A turn still streaming gets a few seconds, then the process
                // ends it: `alc bridge stop` is a request, not a suggestion.
                tokio::spawn(async {
                    tokio::time::sleep(STOP_GRACE).await;
                    std::process::exit(0);
                });
            })
            .await
            .context("the bridge stopped serving")
    })?;
    Ok(0)
}

/// Binds the remembered port, or moves: a new port, a new token, and alc's
/// settings files rewritten to follow. A port held by this bridge already is
/// not a reason to move - that is a second start losing a race.
fn bind(config_dir: &Path, token: String) -> Result<(TcpListener, u16, String)> {
    let previous = files::remembered_port(config_dir);
    if let Some(port) = previous {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => return Ok((listener, port, token)),
            // Something already holds the port, which is the one case where
            // asking who is there is worth the wait. See `serving_there`.
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                if serving_there(config_dir, port) {
                    bail!("an alc bridge is already serving on 127.0.0.1:{port}")
                }
                if matches!(
                    crate::runtime::scope(),
                    crate::runtime::RuntimeScope::Generation(_)
                ) {
                    bail!(
                        "another listener occupies runtime {}'s remembered bridge port 127.0.0.1:{port}; resolve the conflict before restarting this runtime; its token and settings were left unchanged",
                        crate::runtime::scope()
                    );
                }
            }
            Err(error)
                if matches!(
                    crate::runtime::scope(),
                    crate::runtime::RuntimeScope::Generation(_)
                ) =>
            {
                return Err(error).with_context(|| format!(
                    "could not bind runtime {}'s remembered bridge port 127.0.0.1:{port}; its token and settings were left unchanged",
                    crate::runtime::scope()
                ));
            }
            // Legacy alone retains its historical port migration contract.
            Err(_) => {}
        }
    }
    for _ in 0..50 {
        let port = files::choose_port()?;
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        files::remember_port(config_dir, port)?;
        let token = match previous {
            Some(old) => {
                let rotated = files::rotate_token(config_dir)?;
                let moved = files::move_settings_origin(config_dir, old, port);
                if !moved.failed.is_empty() {
                    // Seen only when run in a terminal, like the listening
                    // line; a detached bridge has no stderr. Serving anyway
                    // is the point: the files that were rewritten work, and
                    // one that was not is no worse off for this bridge
                    // being up.
                    eprintln!(
                        "alc bridge: {} of alc's settings files still name 127.0.0.1:{old}, so a \
                         session started from one will not reach this bridge: {}",
                        moved.failed.len(),
                        moved.failed.join("; ")
                    );
                }
                rotated
            }
            None => token,
        };
        return Ok((listener, port, token));
    }
    bail!(
        "could not find a free loopback port for the bridge between {} and {}",
        files::PORT_RANGE.start,
        files::PORT_RANGE.end - 1
    )
}

/// Whether an alc bridge for this configuration is serving on `port`, asked
/// more than once.
///
/// A listening socket answers TCP before its server answers HTTP. From the
/// moment a sibling start binds the remembered port, the operating system
/// completes handshakes into its backlog while that sibling is still setting
/// the socket non-blocking, building its runtime and handing the listener
/// over - so a hello that connects and then times out means "not answering
/// yet" at least as often as it means "not an alc bridge". Believing one
/// timeout would move this start to a port of its own, rotating the token out
/// from under the sibling about to serve on the remembered one: every request
/// to it then fails the token check, the helper hands back the rotated token
/// and that fails too, and the port stays held by a bridge nothing can use
/// until it idles out an hour later.
fn serving_there(config_dir: &Path, port: u16) -> bool {
    serving_there_at(&files::run_dir(config_dir), port, crate::runtime::scope())
}

fn serving_there_at(run_dir: &Path, port: u16, scope: &crate::runtime::RuntimeScope) -> bool {
    says_yes(PROBE_TRIES, PROBE_PAUSE, || {
        if super::authenticated_hello_at(run_dir, port, scope).is_ok() {
            return true;
        }
        // An old bridge has no observer challenge endpoint. In Legacy only,
        // its genuine token-protected greeting is still its identity: never
        // rotate its token or rewrite its live settings for that absence.
        matches!(scope, crate::runtime::RuntimeScope::Legacy)
            && super::refuses_secret_free_legacy_hello(port)
            && files::read_token_at(run_dir).is_some_and(|token| {
                super::hello(port, &token).is_ok_and(|hello| {
                    hello.port == port && super::hello_matches_scope(scope, &hello)
                })
            })
    })
}

/// Whether `ask` says yes within `tries`, waiting `pause` between attempts.
fn says_yes(tries: u32, pause: Duration, mut ask: impl FnMut() -> bool) -> bool {
    for attempt in 0..tries {
        if attempt > 0 {
            std::thread::sleep(pause);
        }
        if ask() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    fn host(config_dir: &Path) -> Arc<Host> {
        Arc::new(
            Host::new(
                config_dir,
                "t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx".to_owned(),
                24_817,
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn forwarding_registration_merges_keys_only_inside_one_frozen_route() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        let route = files::ForwardRoute::new(
            "work",
            crate::config::ProviderKind::Anthropic,
            "https://example.test",
        )
        .unwrap();
        let other = files::ForwardRoute::new(
            "other",
            crate::config::ProviderKind::Anthropic,
            "https://other.test",
        )
        .unwrap();
        files::write_forward(temp.path(), &route).unwrap();
        files::write_forward(temp.path(), &other).unwrap();
        let first = crate::usage::forward::key_digest("first-key");
        let second = crate::usage::forward::key_digest("second-key");
        for (id, digest) in [
            (&route.id, &first),
            (&route.id, &second),
            (&other.id, &second),
        ] {
            assert_eq!(
                register_forward_inner(
                    Arc::clone(&host),
                    super::super::ForwardRegistration {
                        route: id.clone(),
                        key_digests: vec![digest.clone()],
                    }
                )
                .await
                .status(),
                StatusCode::NO_CONTENT
            );
        }
        let entries = host.forward.lock().unwrap();
        assert_eq!(entries[&route.id].key_digests, vec![first, second.clone()]);
        assert_eq!(entries[&other.id].key_digests, vec![second]);
    }

    async fn status(
        host: Arc<Host>,
        method: &str,
        path: &str,
        auth: &[(&str, &str)],
    ) -> StatusCode {
        let mut request = axum::http::Request::builder().method(method).uri(path);
        for (name, value) in auth {
            request = request.header(*name, *value);
        }
        router(host)
            .oneshot(request.body(Body::from("{}")).unwrap())
            .await
            .unwrap()
            .status()
    }

    /// One route answering a body in two chunks, behind the real middleware,
    /// so what the tests below assert is the middleware's doing and not the
    /// test's: the in-flight count has no other writer.
    fn streaming_router(host: &Arc<Host>) -> Router {
        Router::new()
            .route(
                "/stream",
                get(|| async {
                    Body::from_stream(futures_util::stream::iter([
                        Ok::<_, std::io::Error>(Bytes::from_static(b"one")),
                        Ok(Bytes::from_static(b"two")),
                    ]))
                }),
            )
            .layer(middleware::from_fn_with_state(
                Arc::clone(host),
                track_activity,
            ))
    }

    async fn streamed(host: &Arc<Host>) -> Response {
        streaming_router(host)
            .oneshot(
                axum::http::Request::builder()
                    .uri("/stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn only_the_health_check_answers_without_the_token() {
        let temp = tempfile::tempdir().unwrap();
        let token = "t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx";
        assert_eq!(
            status(host(temp.path()), "GET", "/healthz", &[]).await,
            StatusCode::OK
        );
        assert_eq!(
            status(host(temp.path()), "GET", "/alc/hello", &[]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(
                host(temp.path()),
                "GET",
                "/alc/hello",
                &[("x-api-key", "wrong")]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(
                host(temp.path()),
                "GET",
                "/alc/hello",
                &[("x-api-key", token)]
            )
            .await,
            StatusCode::OK
        );
        let bearer = format!("Bearer {token}");
        assert_eq!(
            status(
                host(temp.path()),
                "GET",
                "/alc/hello",
                &[("authorization", &bearer)]
            )
            .await,
            StatusCode::OK
        );
        assert_eq!(
            status(
                host(temp.path()),
                "POST",
                "/r/codex-0123456789ab/v1/messages",
                &[]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
    }

    /// alc's own Codex document sets `ANTHROPIC_API_KEY` to the empty string
    /// to keep a stray key out of the session, so a client may forward an
    /// empty `x-api-key` next to the bearer the helper gave it. Taking the
    /// first header that is present and stopping there answered that request
    /// 401, with nothing in it to diagnose.
    #[tokio::test]
    async fn forwarding_registration_needs_control_token_and_model_routes_need_native_auth() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        let route = files::ForwardRoute::new(
            "work",
            crate::config::ProviderKind::Anthropic,
            "https://example.test",
        )
        .unwrap();
        files::write_forward(temp.path(), &route).unwrap();
        let bytes = serde_json::to_vec(&super::super::ForwardRegistration {
            route: route.id.clone(),
            key_digests: vec![crate::usage::forward::key_digest("native-test-key")],
        })
        .unwrap();
        for headers in [
            vec![],
            vec![("authorization", "Bearer wrong")],
            vec![
                (
                    "authorization",
                    "Bearer t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx",
                ),
                ("origin", "https://evil.test"),
            ],
        ] {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri("/alc/forward");
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = router(host.clone())
                .oneshot(request.body(Body::from(bytes.clone())).unwrap())
                .await
                .unwrap();
            assert!(!response.status().is_success());
            assert!(host.forward.lock().unwrap().is_empty());
        }
        let response = router(host.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/alc/forward")
                    .header(
                        "authorization",
                        "Bearer t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx",
                    )
                    .body(Body::from(bytes))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(host.forward.lock().unwrap().len(), 1);
        let path = format!("/f/{}/v1/messages", route.id);
        for headers in [
            vec![],
            vec![("host", "evil.test")],
            vec![("host", "127.0.0.1:24817"), ("origin", "https://evil.test")],
        ] {
            assert_eq!(
                status(host.clone(), "POST", &path, &headers).await,
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            status(host.clone(), "POST", &path, &[("host", "127.0.0.1:24817")]).await,
            StatusCode::UNAUTHORIZED
        );
        let blank = Arc::new(
            Host::new(
                temp.path(),
                "t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx".to_owned(),
                24_817,
            )
            .unwrap(),
        );
        assert_eq!(
            status(
                blank,
                "POST",
                &path,
                &[
                    ("host", "127.0.0.1:24817"),
                    ("authorization", "Bearer native-test-key")
                ]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
        assert!(!temp.path().join(crate::usage::ledger::LEDGER_FILE).exists());
    }

    #[tokio::test]
    async fn observer_greeting_proves_a_fresh_challenge_without_holding_the_host_open() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        let nonce = crate::remote::generate_token().unwrap();
        let response = router(host.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri("/alc/observer-hello")
                    .header("host", "127.0.0.1:24817")
                    .header("x-alc-observer-challenge", &nonce)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let reply: super::super::observer_auth::AuthenticatedHello =
            serde_json::from_slice(&body).unwrap();
        host.observer_key.verify(&nonce, &reply).unwrap();
        assert_eq!(reply.hello.instance, host.instance);
        assert_eq!(host.activity.in_flight.load(Ordering::SeqCst), 0);
        let bearer = format!(
            "Bearer {}",
            host.observer_key
                .seal("route-one", &host.instance, "native-test-key")
                .unwrap()
        );
        assert_eq!(
            status(
                host.clone(),
                "POST",
                "/alc/stop",
                &[("authorization", &bearer)]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(host, "POST", "/alc/forward", &[("authorization", &bearer)]).await,
            StatusCode::UNAUTHORIZED
        );
    }

    /// Claude Code puts what its `apiKeyHelper` prints in both credential
    /// headers. The vendor must get its own key in the headers the client
    /// used, and never the sealed credential.
    #[tokio::test]
    async fn one_credential_in_both_headers_reaches_the_vendor_as_its_key_in_both() {
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = format!("http://{}", listener.local_addr().unwrap());
        let vendor = Router::new().fallback(move |headers: HeaderMap| {
            sent.send(headers).unwrap();
            async { "{}" }
        });
        tokio::spawn(async move { axum::serve(listener, vendor).await });

        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        let route =
            files::ForwardRoute::new("work", crate::config::ProviderKind::Custom, &upstream)
                .unwrap();
        files::write_forward(temp.path(), &route).unwrap();
        let registered = register_forward_inner(
            Arc::clone(&host),
            super::super::ForwardRegistration {
                route: route.id.clone(),
                key_digests: vec![crate::usage::forward::key_digest("native-test-key")],
            },
        )
        .await;
        assert_eq!(registered.status(), StatusCode::NO_CONTENT);
        let key = host
            .observer_key
            .seal(&route.id, &host.instance, "native-test-key")
            .unwrap();
        let bearer = format!("Bearer {key}");
        let path = format!("/f/{}/v1/messages", route.id);
        let here = ("host", "127.0.0.1:24817");
        for (headers, in_key, in_bearer) in [
            (
                vec![here, ("x-api-key", &key), ("authorization", &bearer)],
                true,
                true,
            ),
            (vec![here, ("x-api-key", &key)], true, false),
            (
                vec![here, ("x-api-key", ""), ("authorization", &bearer)],
                false,
                true,
            ),
        ] {
            assert_eq!(
                status(host.clone(), "POST", &path, &headers).await,
                StatusCode::OK
            );
            let got = received.recv().await.unwrap();
            let values = |name: &str| {
                got.get_all(name)
                    .iter()
                    .map(|value| value.to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            let expected = |present: bool, value: &str| {
                present
                    .then(|| value.to_owned())
                    .into_iter()
                    .collect::<Vec<_>>()
            };
            assert_eq!(values("x-api-key"), expected(in_key, "native-test-key"));
            assert_eq!(
                values("authorization"),
                expected(in_bearer, "Bearer native-test-key")
            );
        }

        // Every other pairing: only one credential, given once or twice,
        // gets through, and whatever gets through is swapped for the key.
        let second = host
            .observer_key
            .seal(&route.id, &host.instance, "native-test-key")
            .unwrap();
        assert_ne!(key, second);
        let keys = ["", &key, &second, "wrong", "native-test-key", "\u{e9}"];
        let bearers = [
            String::new(),
            "Bearer".to_owned(),
            "Bearer ".to_owned(),
            bearer.clone(),
            format!("Bearer {second}"),
            format!("bearer {key}"),
            format!("Bearer  {key}"),
            format!("Basic {key}"),
            key.clone(),
            "Bearer wrong".to_owned(),
            "Bearer native-test-key".to_owned(),
            "Bearer \u{e9}".to_owned(),
        ];
        let empty = ["", "Bearer", "Bearer "];
        for in_key in keys {
            for in_bearer in &bearers {
                let sealed = |value: &str| value == key || value == second;
                let token = in_bearer.strip_prefix("Bearer ").unwrap_or("");
                let allowed = match (in_key.is_empty(), empty.contains(&in_bearer.as_str())) {
                    (true, true) => false,
                    (false, true) => sealed(in_key),
                    (true, false) => sealed(token),
                    (false, false) => sealed(in_key) && in_key == token,
                };
                let headers = [here, ("x-api-key", in_key), ("authorization", in_bearer)];
                let status = status(host.clone(), "POST", &path, &headers).await;
                let expected = if allowed {
                    StatusCode::OK
                } else {
                    StatusCode::UNAUTHORIZED
                };
                assert_eq!(status, expected, "{in_key:?} with {in_bearer:?}");
                let got = received.try_recv().ok();
                assert_eq!(got.is_some(), allowed);
                for value in got.iter().flat_map(HeaderMap::values) {
                    let value = String::from_utf8_lossy(value.as_bytes());
                    assert!(!value.contains(&key) && !value.contains(&second));
                }
            }
        }
    }

    #[tokio::test]
    async fn encrypted_observer_registration_requires_the_existing_control_token() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        let route = files::ForwardRoute::new(
            "work",
            crate::config::ProviderKind::Anthropic,
            "https://example.test",
        )
        .unwrap();
        files::write_forward(temp.path(), &route).unwrap();
        let registration = || super::super::ForwardRegistration {
            route: route.id.clone(),
            key_digests: vec![crate::usage::forward::key_digest("native-test-key")],
        };
        for (token, status) in [
            ("wrong", StatusCode::UNAUTHORIZED),
            (host.token.as_str(), StatusCode::NO_CONTENT),
        ] {
            let sealed = host
                .observer_key
                .seal_forward_control(&greeting(&host), token, registration())
                .unwrap();
            let response = router(host.clone())
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri("/alc/observer-forward")
                        .header("host", "127.0.0.1:24817")
                        .body(Body::from(sealed))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
        assert_eq!(host.forward.lock().unwrap().len(), 1);
        let key = host
            .observer_key
            .seal(&route.id, &host.instance, "native-test-key")
            .unwrap();
        let path = format!("/f/{}/v1/messages", route.id);
        for headers in [
            vec![
                ("host", "127.0.0.1:24817"),
                ("x-api-key", key.as_str()),
                ("x-api-key", key.as_str()),
            ],
            vec![
                ("host", "127.0.0.1:24817"),
                ("x-api-key", key.as_str()),
                ("authorization", "Bearer conflicting"),
            ],
            vec![
                ("host", "127.0.0.1:24817"),
                ("x-api-key", "native-test-key"),
            ],
        ] {
            assert_eq!(
                status(host.clone(), "POST", &path, &headers).await,
                StatusCode::UNAUTHORIZED
            );
        }
        assert!(!temp.path().join(crate::usage::ledger::LEDGER_FILE).exists());
    }

    #[tokio::test]
    async fn an_empty_api_key_does_not_hide_a_correct_bearer_token() {
        let temp = tempfile::tempdir().unwrap();
        let bearer = format!("Bearer {}", "t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx");
        assert_eq!(
            status(
                host(temp.path()),
                "GET",
                "/alc/hello",
                &[("x-api-key", ""), ("authorization", &bearer)]
            )
            .await,
            StatusCode::OK
        );
        // And the other half: considering every credential is not accepting
        // a request that presents none that is right.
        assert_eq!(
            status(
                host(temp.path()),
                "GET",
                "/alc/hello",
                &[("x-api-key", "wrong"), ("authorization", "Bearer wrong")]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
    }

    /// `/healthz` is deliberately unauthenticated, so anything at all can ask
    /// whether the bridge is up: a supervisor, a monitoring script, a watch
    /// loop somebody left running. Counting those asks as activity stopped
    /// the idle hour from ever elapsing.
    #[tokio::test]
    async fn asking_whether_the_bridge_is_up_is_not_work_for_it() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        // A clock set back far enough that anything the middleware stores
        // over it is unmistakable.
        host.activity.last.store(1_000, Ordering::SeqCst);

        for (method, path, auth) in [
            ("GET", "/healthz", &[][..]),
            ("GET", "/alc/hello", &[("x-api-key", "wrong")][..]),
        ] {
            status(Arc::clone(&host), method, path, auth).await;
            assert_eq!(
                host.activity.last.load(Ordering::SeqCst),
                1_000,
                "{method} {path} is not a turn"
            );
        }

        // The other half: a request that carries the token does count, so
        // the assertions above are about which requests count and not about
        // a middleware that stopped counting altogether.
        assert_eq!(
            status(
                Arc::clone(&host),
                "GET",
                "/alc/hello",
                &[("x-api-key", "t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx")]
            )
            .await,
            StatusCode::OK
        );
        assert!(host.activity.last.load(Ordering::SeqCst) > 1_000);
    }

    #[tokio::test]
    async fn an_unknown_route_is_named_not_served() {
        let temp = tempfile::tempdir().unwrap();
        let auth: &[(&str, &str)] = &[("x-api-key", "t0ken-for-tests-only-xxxxxxxxxxxxxxxxxxxx")];
        assert_eq!(
            status(
                host(temp.path()),
                "POST",
                "/r/codex-0123456789ab/v1/messages",
                auth
            )
            .await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(
                host(temp.path()),
                "POST",
                "/r/..%2F..%2Fsecrets/v1/messages",
                auth
            )
            .await,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn idle_means_nothing_in_flight_for_the_whole_limit() {
        let activity = Activity::new(1_000);
        assert_eq!(activity.idle_for(1_000 + 3_599), Duration::from_secs(3_599));
        activity.in_flight.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            activity.idle_for(1_000 + 99_999),
            Duration::ZERO,
            "a long turn is not idleness"
        );
        activity.in_flight.fetch_sub(1, Ordering::SeqCst);
        assert!(activity.idle_for(1_000 + 3_600) >= IDLE_LIMIT);
    }

    /// The guarantee section 6.5 rests on, driven through the middleware that
    /// makes it rather than by poking the counter: headers out is not the end
    /// of a turn, the last byte of its body is.
    #[tokio::test]
    async fn a_streaming_turn_is_in_flight_until_its_last_byte() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());
        assert_eq!(host.activity.in_flight.load(Ordering::SeqCst), 0);

        let response = streamed(&host).await;
        assert_eq!(
            host.activity.in_flight.load(Ordering::SeqCst),
            1,
            "the response has only begun"
        );
        assert_eq!(
            host.activity
                .idle_for(crate::usage::ledger::now_unix() + 99_999),
            Duration::ZERO,
            "a turn still streaming is not idleness, however long it takes"
        );

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"onetwo");
        assert_eq!(host.activity.in_flight.load(Ordering::SeqCst), 0);
        assert!(
            host.activity
                .idle_for(crate::usage::ledger::now_unix() + 3_600)
                >= IDLE_LIMIT
        );
    }

    /// A client that disconnects mid-turn leaves a body nobody reads to the
    /// end. It must not hold the bridge awake for the rest of the hour.
    #[tokio::test]
    async fn a_client_that_walks_away_mid_turn_lets_the_bridge_go_idle() {
        let temp = tempfile::tempdir().unwrap();
        let host = host(temp.path());

        let response = streamed(&host).await;
        assert_eq!(host.activity.in_flight.load(Ordering::SeqCst), 1);
        drop(response);
        assert_eq!(
            host.activity.in_flight.load(Ordering::SeqCst),
            0,
            "an abandoned body is not a turn still running"
        );
        assert!(
            host.activity
                .idle_for(crate::usage::ledger::now_unix() + 3_600)
                >= IDLE_LIMIT
        );
    }

    /// A port that refuses to bind is asked more than once who holds it,
    /// because a sibling that has bound but is not serving yet answers TCP
    /// and not HTTP. One timed-out ask is not a free port.
    #[test]
    fn a_port_is_asked_until_it_answers_or_the_tries_run_out() {
        // Answering only on the third ask is the case a single ask gets
        // wrong: a sibling that bound the port a moment ago and is still
        // building its runtime.
        let mut asked = 0;
        assert!(says_yes(PROBE_TRIES, Duration::ZERO, || {
            asked += 1;
            asked == 3
        }));
        assert_eq!(asked, 3, "it stops asking once someone answers");

        let mut asked = 0;
        assert!(!says_yes(PROBE_TRIES, Duration::ZERO, || {
            asked += 1;
            false
        }));
        assert_eq!(
            asked, PROBE_TRIES,
            "and only gives up on the port after every try"
        );
    }

    #[test]
    fn tokens_are_compared_whole() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"abcd"));
        assert!(!same(b"", b"a"));
    }
}
