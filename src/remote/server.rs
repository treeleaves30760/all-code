//! The session server: static page, JSON routes, and the WebSocket that
//! carries a session's terminal.
//!
//! Thread per connection, blocking sockets, no runtime. The concurrency here
//! is a handful of viewers on one machine, and an async runtime would add
//! seventy crates to buy scheduling this does not need - on Windows a ConPTY
//! needs a thread per pipe regardless, so the hard half would stay
//! thread-shaped anyway.
//!
//! Routing is deliberately dull: a fixed table of static assets, three JSON
//! routes, and one upgrade path. There is no filesystem behind any of it, so
//! path traversal has nothing to reach. Every request - including the ones
//! that need no token - goes through `Guard::check`, so a route added later
//! cannot accidentally be added past the `Host` and `Origin` checks.

use std::collections::BTreeMap;
use std::io::{BufReader, Cursor, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tungstenite::Message;

use crate::remote::assets;
use crate::remote::caps::{CAPS, SafetyRung};
use crate::remote::fanout::Frame;
use crate::remote::files;
use crate::remote::permission::{self, EscalationGate};
use crate::remote::request::{Denied, Grade, HostPattern, Method, Request, read_request};
use crate::remote::session::Session;
use crate::remote::settings::{Bind, RemoteSettings, Secrets};
use crate::remote::web::{self, ModFile, WebDir};
use crate::remote::web_install;
use crate::remote::wire::{ClientFrame, Hello, NoticeLevel, ServerFrame};

/// How long a peer may take to send a complete request head before the
/// connection is dropped. Bounds a trickle that would otherwise hold a
/// thread open indefinitely.
const HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// The largest request head accepted, matching `request.rs`'s own bound.
const MAX_HEAD: usize = 16 * 1024;

/// How long a WebSocket thread waits for a client frame before turning back
/// to drain its output queue. Short enough that output is not delayed
/// perceptibly, long enough not to spin.
const WS_TICK: Duration = Duration::from_millis(40);

/// How often a viewer is pinged, and how long it may go without answering.
///
/// A phone that walks into a tunnel does not close its socket - the
/// connection just stops, and without this the server would hold the slot
/// until the operating system's own keepalive gave up, which can be minutes.
const PING_EVERY: Duration = Duration::from_secs(20);
const PONG_DEADLINE: Duration = Duration::from_secs(60);

/// Every session this server can show. One entry today, a map because the
/// hub that outlives a terminal is the next milestone and this is the shape
/// it needs.
#[derive(Default)]
pub(crate) struct Registry {
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
}

impl Registry {
    pub(crate) fn insert(&self, session: Arc<Session>) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.insert(session.id().to_owned(), session);
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(id).cloned())
    }

    pub(crate) fn remove(&self, id: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(id);
        }
    }

    pub(crate) fn cards(&self) -> Vec<crate::remote::wire::SessionCard> {
        self.sessions
            .lock()
            .map(|sessions| sessions.values().map(|session| session.card()).collect())
            .unwrap_or_default()
    }
}

/// The usage report the page polls, rebuilt at most this often.
///
/// The page polls sessions every five seconds and would happily poll this on
/// the same clock; a vendor call per poll would be rude to the vendor and slow
/// for the viewer. One minute is what the Codex CLI itself uses for the same
/// numbers.
const USAGE_TTL: Duration = Duration::from_secs(60);

/// A usage report shared by every connection thread.
///
/// The rebuild happens under the lock on purpose: several polls arriving at
/// once then wait for one fetch instead of each starting their own. It never
/// runs inside `Registry::cards()`, which holds a different lock that the
/// whole page depends on.
struct UsageCache {
    config_dir: std::path::PathBuf,
    state: Mutex<Option<(Instant, crate::usage::UsageReport)>>,
}

impl UsageCache {
    fn new(config_dir: &std::path::Path) -> Self {
        Self {
            config_dir: config_dir.to_path_buf(),
            state: Mutex::new(None),
        }
    }

    fn report(&self) -> Result<crate::usage::UsageReport> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("the usage cache lock was poisoned"))?;
        if let Some((built, report)) = state.as_ref()
            && built.elapsed() < USAGE_TTL
        {
            return Ok(report.clone());
        }

        let store = crate::config::Store::load(Some(self.config_dir.clone()))?;
        // The hub's own environment belongs to whichever shell started it, so
        // discovery here reads configuration and the home directory only. A
        // profile that pins its account directory is the way to be certain,
        // and the page says so. The Keychain is off limits from a daemon: a
        // background read would raise a dialog on a desktop nobody is at.
        let report = crate::usage::build_report(
            &store,
            None,
            crate::usage::ResolvedBy::Hub,
            &crate::usage::accounts::Env::hub_safe(),
            crate::usage::accounts::ClaudeStores::FileOnly,
        );
        *state = Some((Instant::now(), report.clone()));
        Ok(report)
    }
}

/// The page's usage history, one entry per range and zone it has asked for.
///
/// Reading native Claude and Codex histories is the slow part of `alc usage`,
/// and the page asks again every time the usage tab is opened, so answers
/// are kept for the same minute as the account report.
struct HistoryCache {
    config_dir: std::path::PathBuf,
    state: Mutex<BTreeMap<(u32, String), (Instant, crate::usage::history::History)>>,
}

impl HistoryCache {
    fn new(config_dir: &std::path::Path) -> Self {
        Self {
            config_dir: config_dir.to_path_buf(),
            state: Mutex::new(BTreeMap::new()),
        }
    }

    fn history(&self, days: u32, zone: &str) -> Result<crate::usage::history::History> {
        let days = days.clamp(1, crate::usage::history::MAX_DAYS);
        let zone = crate::usage::history::timezone(Some(zone));
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("the history cache lock was poisoned"))?;
        state.retain(|_, (built, _)| built.elapsed() < USAGE_TTL);
        if let Some((_, history)) = state.get(&(days, zone.clone())) {
            return Ok(history.clone());
        }
        let store = crate::config::Store::load(Some(self.config_dir.clone()))?;
        let history = crate::usage::history::build(&store, days, &zone)?;
        // Bounded: a page cycling ranges and zones cannot grow this forever.
        if state.len() >= 8 {
            state.clear();
        }
        state.insert((days, zone), (Instant::now(), history.clone()));
        Ok(history)
    }
}

/// Everything a connection thread needs that outlives the connection.
/// Named for what it does rather than `Context`, which `anyhow` already
/// owns in this file.
struct Serving {
    guard: crate::remote::request::Guard,
    registry: Arc<Registry>,
    gate: EscalationGate,
    /// The loosest rung a browser may reach without a confirmation typed at
    /// a terminal on this machine.
    ceiling: SafetyRung,
    usage: UsageCache,
    history: HistoryCache,
    /// The page's settings, themes and mods.
    web: WebDir,
    /// The index's policy and the folder revision it was built at. `/` needs
    /// no token, so hashing every mod on each request would let anyone who
    /// can reach the port make the hub read them over and over.
    policy: Mutex<Option<(String, String)>>,
}

impl Serving {
    fn policy(&self) -> String {
        let revision = self.web.revision();
        if let Ok(cached) = self.policy.lock()
            && let Some((at, policy)) = cached.as_ref()
            && *at == revision
        {
            return policy.clone();
        }
        let policy = web::content_security_policy(&self.web.script_hashes());
        if let Ok(mut cached) = self.policy.lock() {
            *cached = Some((revision, policy.clone()));
        }
        policy
    }
}

pub(crate) struct Server {
    listener: TcpListener,
    context: Arc<Serving>,
    connections: Arc<AtomicUsize>,
    max_connections: usize,
    address: SocketAddr,
}

impl Server {
    /// Binds the session server.
    ///
    /// Loopback unless the user has asked for a LAN bind twice over - once
    /// in the settings file and once on the command line. One switch is too
    /// easy to leave on by accident, and what is on the other side of this
    /// socket is a shell.
    pub(crate) fn bind(
        config_dir: &std::path::Path,
        settings: &RemoteSettings,
        secrets: &Secrets,
        lan_requested: bool,
    ) -> Result<Self> {
        // Either switch is enough. Binding to the network is the shape of
        // the request when someone wants a session on their phone, and the
        // token is what guards the socket either way.
        let lan = lan_requested || settings.bind == Bind::Lan;
        let host = if lan {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };

        let listener = TcpListener::bind(SocketAddr::new(host, settings.port))
            .or_else(|_| TcpListener::bind(SocketAddr::new(host, 0)))
            .context("failed to bind the remote-control server")?;
        let address = listener
            .local_addr()
            .context("failed to read the remote-control server's address")?;

        let guard = crate::remote::request::Guard {
            hosts: std::sync::RwLock::new(allowed_hosts(address, settings, lan, &[])),
            operator: secrets.operator.clone(),
            viewer: secrets.viewer.clone(),
        };
        let ceiling = settings
            .max_permission
            .parse()
            .unwrap_or(SafetyRung::AutoEdit);

        // The folder and its reference are made here, so the first person to
        // open the page - or the agent they ask - finds AGENTS.md waiting. A
        // read-only config directory only costs the scaffold, not the hub.
        let web = WebDir::new(config_dir);
        let _ = web.scaffold();

        Ok(Self {
            listener,
            context: Arc::new(Serving {
                guard,
                registry: Arc::new(Registry::default()),
                gate: EscalationGate::new(config_dir)?,
                ceiling,
                usage: UsageCache::new(config_dir),
                history: HistoryCache::new(config_dir),
                web,
                policy: Mutex::new(None),
            }),
            connections: Arc::new(AtomicUsize::new(0)),
            max_connections: settings.max_connections,
            address,
        })
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) fn registry(&self) -> Arc<Registry> {
        Arc::clone(&self.context.registry)
    }

    /// The handle a hub uses to change which names this server answers to
    /// while it runs.
    pub(crate) fn host_control(&self, config_dir: &std::path::Path) -> HostControl {
        HostControl {
            context: Arc::clone(&self.context),
            address: self.address,
            config_dir: config_dir.to_owned(),
        }
    }

    /// Accepts connections until the process ends. Runs on its own thread;
    /// a session's lifetime, not this loop, is what ends the program.
    pub(crate) fn serve(self) {
        thread::Builder::new()
            .name("alc-remote-accept".to_owned())
            .spawn(move || {
                for stream in self.listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    if self.connections.load(Ordering::Relaxed) >= self.max_connections {
                        // Refusing is better than queueing: a client that
                        // waits behind a full server looks like a hang.
                        let _ = respond(
                            &stream,
                            503,
                            "text/plain; charset=utf-8",
                            None,
                            b"too many connections",
                        );
                        continue;
                    }
                    self.connections.fetch_add(1, Ordering::Relaxed);

                    let context = Arc::clone(&self.context);
                    let connections = Arc::clone(&self.connections);
                    thread::Builder::new()
                        .name("alc-remote-conn".to_owned())
                        .spawn(move || {
                            handle(stream, &context);
                            connections.fetch_sub(1, Ordering::Relaxed);
                        })
                        .ok();
                }
            })
            .ok();
    }
}

/// Re-reads which names a running server answers to.
///
/// What it can add is bounded by what a restart would have added: the names
/// in `remote.toml`, which only this account can write, plus exact names a
/// tunnel holding the hub's control channel is open on (`hub::Hub` keeps
/// those, and drops each when its connection closes). The loopback names and
/// the LAN decision are recomputed exactly as at bind time, so a reload can
/// never put a loopback-bound hub on the network.
pub(crate) struct HostControl {
    context: Arc<Serving>,
    address: SocketAddr,
    config_dir: std::path::PathBuf,
}

impl HostControl {
    pub(crate) fn apply(&self, held: &[String]) -> Result<()> {
        let settings = RemoteSettings::load(&self.config_dir)?;
        let lan = self.address.ip().is_unspecified();
        self.context
            .guard
            .replace_hosts(allowed_hosts(self.address, &settings, lan, held));
        Ok(())
    }
}

/// Every name this server answers to.
///
/// The loopback entries carry the port, which is what makes the check a
/// DNS-rebinding defence rather than a formality: an attacker's page at
/// evil.com can be pointed at 127.0.0.1, and the port is the part it cannot
/// borrow. A tunnel's hostname is added by the user, and is allowed with or
/// without a port because a tunnel terminating on 443 sends none.
fn allowed_hosts(
    address: SocketAddr,
    settings: &RemoteSettings,
    lan: bool,
    held: &[String],
) -> Vec<HostPattern> {
    let port = address.port();
    let mut hosts = vec![
        HostPattern::Exact(format!("127.0.0.1:{port}")),
        HostPattern::Exact(format!("localhost:{port}")),
        HostPattern::Exact(format!("[::1]:{port}")),
    ];
    if lan {
        for address in lan_addresses() {
            hosts.push(HostPattern::Exact(format!("{address}:{port}")));
        }
    }
    hosts.extend(
        settings
            .allowed_hosts
            .iter()
            .map(|entry| HostPattern::parse(entry)),
    );
    // Held names are exact by construction (`Hub` refuses a wildcard), so a
    // tunnel can never widen this past the one hostname it is serving.
    hosts.extend(held.iter().map(|entry| HostPattern::Exact(entry.clone())));
    hosts
}

/// The link a viewer opens.
///
/// The token rides in the URL fragment, which no browser sends to a server
/// and which therefore lands in no proxy and no access log.
pub(crate) fn page_url(port: u16, token: &str, lan: bool) -> String {
    let host = if lan {
        local_lan_address().unwrap_or_else(|| "127.0.0.1".to_owned())
    } else {
        "127.0.0.1".to_owned()
    };
    format!("http://{host}:{port}/#k={token}")
}

/// This machine's first non-loopback IPv4 address, for printing a link a
/// phone on the same network can open. Discovered by asking the routing
/// table where a packet to a public address would leave from - a UDP
/// "connect" sends nothing, it only resolves the source address.
fn local_lan_address() -> Option<String> {
    lan_addresses().into_iter().next()
}

/// This machine's non-loopback addresses, for answering to the name a phone
/// on the same network will use.
///
/// Discovered by asking the routing table where a packet to a public address
/// would leave from - a UDP `connect` sends nothing, it only resolves the
/// source address - so no interface enumeration is needed and it works the
/// same on every platform.
fn lan_addresses() -> Vec<String> {
    let mut found = Vec::new();
    for probe in ["192.0.2.1:9", "[2001:db8::1]:9"] {
        let Ok(socket) = std::net::UdpSocket::bind(if probe.starts_with('[') {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        }) else {
            continue;
        };
        if socket.connect(probe).is_err() {
            continue;
        }
        let Ok(local) = socket.local_addr() else {
            continue;
        };
        let address = local.ip();
        if address.is_loopback() || address.is_unspecified() {
            continue;
        }
        // An IPv6 literal is bracketed inside a Host header.
        let rendered = if address.is_ipv6() {
            format!("[{address}]")
        } else {
            address.to_string()
        };
        if !found.contains(&rendered) {
            found.push(rendered);
        }
    }
    found
}

fn handle(stream: TcpStream, context: &Serving) {
    let _ = stream.set_read_timeout(Some(HEAD_TIMEOUT));
    let _ = stream.set_nodelay(true);

    // The head is PEEKED rather than read, so a WebSocket upgrade can be
    // handed to tungstenite with the handshake still sitting in the socket
    // where it expects to find it.
    let Some(head) = peek_head(&stream) else {
        let _ = respond(
            &stream,
            400,
            "text/plain; charset=utf-8",
            None,
            b"bad request",
        );
        return;
    };
    // A cheap look, only to choose a branch. Both branches then parse the
    // request properly and run the same guard, so this decides nothing on
    // its own - which is why it is allowed to be approximate.
    if looks_like_upgrade(&head) {
        // An upgrade carries no body, so the peeked head IS the whole
        // request and can be parsed and guarded as it stands.
        let Ok(peeked) = read_request(&mut BufReader::new(Cursor::new(&head))) else {
            let _ = respond(
                &stream,
                400,
                "text/plain; charset=utf-8",
                None,
                b"bad request",
            );
            return;
        };
        if let Err(denied) = context.guard.check(&peeked, true) {
            refuse(&stream, denied);
            return;
        }
        serve_websocket(stream, &peeked, context);
        return;
    }

    // Everything else is read properly off the socket, body included. The
    // peek above only decided which of these two paths to take: a POST's
    // body is not in the head, and parsing the head alone would answer a
    // perfectly good request with "bad request".
    let mut reader = BufReader::new(&stream);
    let request = match read_request(&mut reader) {
        Ok(request) => request,
        Err(_) => {
            let _ = respond(
                &stream,
                400,
                "text/plain; charset=utf-8",
                None,
                b"bad request",
            );
            return;
        }
    };

    let grade = match context.guard.check(&request, is_public(&request.path)) {
        Ok(grade) => grade,
        Err(denied) => {
            refuse(&stream, denied);
            return;
        }
    };

    let _ = serve_http(&stream, &request, grade, context);
}

/// Whether the peeked head is a WebSocket handshake.
///
/// Deliberately not a parse: a request with a body would fail the real
/// parser here, because the body is not in the peeked head - which is how
/// every POST used to be answered with "bad request".
fn looks_like_upgrade(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    text.contains("upgrade: websocket")
        || text
            .lines()
            .any(|line| line.starts_with("upgrade:") && line.contains("websocket"))
}

fn refuse(stream: &TcpStream, denied: Denied) {
    let (status, message) = match denied {
        Denied::Host => (403, "host not allowed"),
        Denied::Origin => (403, "origin not allowed"),
        Denied::Token => (401, "unauthorized"),
    };
    let _ = respond(
        stream,
        status,
        "text/plain; charset=utf-8",
        None,
        message.as_bytes(),
    );
}

fn is_public(path: &str) -> bool {
    path == "/" || path == "/healthz" || path.starts_with("/assets/")
}

/// Reads the request head without consuming it, so an upgrade can be handed
/// to tungstenite with the handshake still in the socket where it expects
/// it - while the same parser and the same guard decide every route.
///
/// Bounded twice over: by `MAX_HEAD`, matching what `read_request` itself
/// enforces, and by a deadline, so a peer that sends one byte at a time
/// cannot hold the thread open. The buffer grows only when a peek filled
/// it, because growing on a short read would exhaust the bound in a few
/// milliseconds and cut off a merely slow client.
fn peek_head(stream: &TcpStream) -> Option<Vec<u8>> {
    let deadline = Instant::now() + HEAD_TIMEOUT;
    let mut buffer = vec![0_u8; 2048];
    loop {
        let read = stream.peek(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        if let Some(end) = find_head_end(&buffer[..read]) {
            return Some(buffer[..end].to_vec());
        }
        if read == buffer.len() {
            if buffer.len() >= MAX_HEAD {
                return None;
            }
            buffer.resize((buffer.len() * 2).min(MAX_HEAD), 0);
            continue;
        }
        if Instant::now() >= deadline {
            return None;
        }
        // The peer has sent everything it has so far and it is not yet a
        // complete head; give it a moment rather than spinning on peek.
        thread::sleep(Duration::from_millis(5));
    }
}

fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|start| start + 4)
}

fn serve_http(
    stream: &TcpStream,
    request: &Request,
    grade: Option<Grade>,
    context: &Serving,
) -> Result<()> {
    let registry = &*context.registry;
    // Everything that changes the page's folder: settings, layouts, mods,
    // backgrounds. Operator-only, like every other route that changes
    // something: a viewer link sees the operator's page, it does not get to
    // restyle it.
    if request.method != Method::Get && request.path.starts_with("/api/web/") {
        if grade < Some(Grade::Operator) {
            return respond(
                stream,
                403,
                "text/plain; charset=utf-8",
                None,
                b"this link can watch but not change the page",
            );
        }
        return match web_write(request, &context.web) {
            Ok(Some(body)) => respond(
                stream,
                200,
                "application/json; charset=utf-8",
                None,
                &serde_json::to_vec(&body)?,
            ),
            Ok(None) => respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
            Err(error) => {
                let body = serde_json::to_vec(&serde_json::json!({ "error": error.to_string() }))?;
                respond(stream, 400, "application/json; charset=utf-8", None, &body)
            }
        };
    }

    // Stopping a session is the one destructive thing the page can do, so
    // it is a method of its own rather than a POST that could be reached by
    // a form submission, and it needs operator rights.
    if request.method == Method::Delete {
        let Some(id) = request.path.strip_prefix("/api/sessions/") else {
            return respond(stream, 404, "text/plain; charset=utf-8", None, b"not found");
        };
        if grade < Some(Grade::Operator) {
            return respond(
                stream,
                403,
                "text/plain; charset=utf-8",
                None,
                b"this link can watch but not stop a session",
            );
        }
        return match registry.get(id) {
            Some(session) => {
                session.notify(NoticeLevel::Warn, "a viewer stopped this session");
                let _ = session.kill();
                respond(
                    stream,
                    200,
                    "application/json; charset=utf-8",
                    None,
                    br#"{"stopped":true}"#,
                )
            }
            None => respond(
                stream,
                404,
                "text/plain; charset=utf-8",
                None,
                b"no session",
            ),
        };
    }

    // Changing a session's permission mode. A POST rather than a GET
    // because it acts, and operator-only because tightening is the only
    // half a viewer could be trusted with and splitting the route by
    // direction would be a second place to get the check wrong.
    if request.method == Method::Post
        && let Some(id) = request
            .path
            .strip_prefix("/api/sessions/")
            .and_then(|rest| rest.strip_suffix("/permission"))
    {
        if grade < Some(Grade::Operator) {
            return respond(
                stream,
                403,
                "text/plain; charset=utf-8",
                None,
                b"this link can watch but not change permissions",
            );
        }
        let Some(session) = registry.get(id) else {
            return respond(
                stream,
                404,
                "text/plain; charset=utf-8",
                None,
                b"no session",
            );
        };
        let Ok(body) = serde_json::from_slice::<PermissionRequest>(&request.body) else {
            return respond(
                stream,
                400,
                "text/plain; charset=utf-8",
                None,
                b"expected {\"rung\":\"plan|ask|auto-edit|auto|full\"}",
            );
        };
        let Ok(rung) = body.rung.parse::<SafetyRung>() else {
            return respond(
                stream,
                400,
                "text/plain; charset=utf-8",
                None,
                b"unknown permission rung",
            );
        };

        let applied = match permission::apply(
            &session,
            rung,
            context.ceiling,
            &context.gate,
            body.ticket.as_deref(),
        ) {
            Ok(applied) => applied,
            Err(error) => {
                let body = serde_json::json!({ "error": error.to_string() });
                return respond(
                    stream,
                    500,
                    "application/json; charset=utf-8",
                    None,
                    &serde_json::to_vec(&body)?,
                );
            }
        };
        // Everyone watching is told, including the local terminal's own
        // viewer: a mode change is exactly the kind of thing another person
        // holding the link should not be able to do invisibly.
        session.notify(
            NoticeLevel::Warn,
            format!("a viewer asked for permission mode: {rung}"),
        );
        let status = if matches!(
            applied,
            crate::remote::caps::Applied::NeedsConfirmation { .. }
        ) {
            409
        } else {
            200
        };
        return respond(
            stream,
            status,
            "application/json; charset=utf-8",
            None,
            &serde_json::to_vec(&applied)?,
        );
    }

    if request.method != Method::Get {
        return respond(
            stream,
            405,
            "text/plain; charset=utf-8",
            None,
            b"method not allowed",
        );
    }

    if let Some(asset) = assets::find(&request.path) {
        // The index carries the hash of every enabled mod's script, so the
        // page may run those exact bytes inline and nothing else. Read per
        // request: an edited mod is picked up by a reload, with no restart.
        if asset.path == "/" {
            let policy = context.policy();
            return respond_with_policy(
                stream,
                200,
                asset.content_type,
                Some("gzip"),
                asset.gzipped,
                &policy,
            );
        }
        return respond(stream, 200, asset.content_type, Some("gzip"), asset.gzipped);
    }

    match request.path.as_str() {
        "/healthz" => respond(
            stream,
            200,
            "application/json; charset=utf-8",
            None,
            br#"{"ok":true}"#,
        ),
        // The page renders its permission control as a pure function of
        // this, so an agent alc cannot drive shows a disabled control with
        // the reason on it rather than a button that does nothing.
        "/api/caps" => {
            let body = serde_json::to_vec(&serde_json::json!({
                "agents": CAPS,
                "ceiling": context.ceiling,
            }))?;
            respond(stream, 200, "application/json; charset=utf-8", None, &body)
        }
        "/api/sessions" => {
            // Reached only with a token: `is_public` does not list it.
            debug_assert!(grade.is_some());
            let body = serde_json::to_vec(&registry.cards())?;
            respond(stream, 200, "application/json; charset=utf-8", None, &body)
        }
        // Answered for both grades rather than refused for one: the page
        // forgets its token on any 401 or 403, so a refusal here would log a
        // viewer out of the whole page. A viewer sees the numbers with the
        // identity taken off instead.
        "/api/usage" => {
            debug_assert!(grade.is_some());
            let body = match context.usage.report() {
                Ok(report) if grade >= Some(Grade::Operator) => serde_json::to_vec(&report)?,
                Ok(report) => serde_json::to_vec(&report.redacted())?,
                // A fixed sentence, never the error itself. Building the
                // report reads `credentials.toml`, and a TOML parse error
                // quotes the line it failed on - which is the line holding an
                // API key. That must not be able to reach a browser, and a
                // viewer's browser least of all.
                Err(_) => {
                    let body = serde_json::to_vec(&serde_json::json!({
                        "error": "the usage report could not be built; run `alc usage` on the machine running the hub"
                    }))?;
                    return respond(stream, 500, "application/json; charset=utf-8", None, &body);
                }
            };
            respond(stream, 200, "application/json; charset=utf-8", None, &body)
        }
        "/api/usage/history" => {
            debug_assert!(grade.is_some());
            // The page offers three ranges; anything else is rounded to one
            // of them, so a link cannot make the hub rebuild a history per
            // integer it can think of.
            let days = match request
                .query_param("days")
                .and_then(|days| days.parse::<u32>().ok())
                .unwrap_or(30)
            {
                0..=7 => 7,
                8..=30 => 30,
                _ => 90,
            };
            let zone = request.query_param("tz").unwrap_or_default();
            match context.history.history(days, &zone) {
                Ok(history) => respond(
                    stream,
                    200,
                    "application/json; charset=utf-8",
                    None,
                    &serde_json::to_vec(&history)?,
                ),
                // Fixed text for the same reason as /api/usage: the error
                // can quote a config file.
                Err(_) => {
                    let body = serde_json::to_vec(&serde_json::json!({
                        "error": "the usage history could not be built; run `alc usage` on the machine running the hub"
                    }))?;
                    respond(stream, 500, "application/json; charset=utf-8", None, &body)
                }
            }
        }
        // Settings, themes and the list of mods, for both grades: a viewer
        // sees the page the operator made. Only the operator is told where
        // the folder is.
        "/api/web" => {
            debug_assert!(grade.is_some());
            let snapshot = context.web.snapshot(grade >= Some(Grade::Operator));
            let body = serde_json::to_vec(&serde_json::json!({
                "settings": snapshot.settings,
                "settingsError": snapshot.settings_error,
                "mods": snapshot.mods,
                "themes": snapshot.themes,
                "revision": snapshot.revision,
                "dir": snapshot.dir,
                "layouts": snapshot.layouts,
                "backgrounds": snapshot.backgrounds,
                "catalog": snapshot.catalog,
                "slots": web::SLOTS,
                "presets": web::BACKGROUND_PRESETS,
                // The page otherwise learns its grade only from a session's
                // socket, and a settings page drawn before one is opened
                // would offer a viewer controls the server will refuse.
                "grade": if grade >= Some(Grade::Operator) { "operator" } else { "viewer" },
                "hub": {
                    "version": env!("CARGO_PKG_VERSION"),
                    "ceiling": context.ceiling,
                    "sessions": registry.cards().len(),
                },
            }))?;
            respond(stream, 200, "application/json; charset=utf-8", None, &body)
        }
        // A background image, for both grades: a viewer sees the page the
        // operator made. Served to `fetch` with the token and drawn from a
        // blob, since a CSS url() cannot carry one.
        path if path.starts_with("/api/web/backgrounds/") => {
            debug_assert!(grade.is_some());
            let name = path.trim_start_matches("/api/web/backgrounds/");
            match context.web.read_background(name) {
                Ok((bytes, kind)) => respond(stream, 200, kind, None, &bytes),
                Err(_) => respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
            }
        }
        // One enabled mod's script or stylesheet, as text. The page runs the
        // script inline under the hash the index's policy names, so what is
        // served here and what is hashed there are read from the same file.
        path if path.starts_with("/api/web/mods/") => {
            debug_assert!(grade.is_some());
            let rest = path.trim_start_matches("/api/web/mods/");
            let (id, file) = match rest.split_once('/') {
                Some((id, "mod.js")) => (id, ModFile::Script),
                Some((id, "mod.css")) => (id, ModFile::Style),
                _ => return respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
            };
            let (settings, error) = context.web.load_settings();
            if error.is_some() || settings.disabled_mods.iter().any(|off| off == id) {
                return respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    b"mod is off",
                );
            }
            match context.web.mod_file(id, file) {
                Ok(text) => respond(
                    stream,
                    200,
                    "text/plain; charset=utf-8",
                    None,
                    text.as_bytes(),
                ),
                Err(error) => respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    error.to_string().as_bytes(),
                ),
            }
        }
        // The file panel. Operator-only: a viewer link is something to hand
        // to a person to watch, and the project's source tree is more than
        // the screen they were handed.
        path if path.starts_with("/api/sessions/")
            && (path.ends_with("/files") || path.ends_with("/file")) =>
        {
            let (id, listing) = match path.trim_start_matches("/api/sessions/").rsplit_once('/') {
                Some((id, "files")) => (id, true),
                Some((id, _)) => (id, false),
                None => {
                    return respond(stream, 404, "text/plain; charset=utf-8", None, b"not found");
                }
            };
            if grade < Some(Grade::Operator) {
                return respond(
                    stream,
                    403,
                    "text/plain; charset=utf-8",
                    None,
                    b"this link can watch but not open files",
                );
            }
            let Some(session) = registry.get(id) else {
                return respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    b"no session",
                );
            };
            let relative = request.query_param("path").unwrap_or_default();
            let answer = if listing {
                files::list(session.cwd(), &relative)
                    .and_then(|body| Ok(serde_json::to_vec(&body)?))
            } else {
                files::read(session.cwd(), &relative, session.secrets())
                    .and_then(|body| Ok(serde_json::to_vec(&body)?))
            };
            match answer {
                Ok(body) => respond(stream, 200, "application/json; charset=utf-8", None, &body),
                // The messages are alc's own fixed sentences (see `files`),
                // never an OS error quoting a path outside the root.
                Err(error) => {
                    let body =
                        serde_json::to_vec(&serde_json::json!({ "error": error.to_string() }))?;
                    respond(stream, 404, "application/json; charset=utf-8", None, &body)
                }
            }
        }
        path if path.starts_with("/api/sessions/") => {
            let id = path.trim_start_matches("/api/sessions/");
            match registry.get(id) {
                Some(session) => {
                    let body = serde_json::to_vec(&session.card())?;
                    respond(stream, 200, "application/json; charset=utf-8", None, &body)
                }
                None => respond(
                    stream,
                    404,
                    "text/plain; charset=utf-8",
                    None,
                    b"no session",
                ),
            }
        }
        _ => respond(stream, 404, "text/plain; charset=utf-8", None, b"not found"),
    }
}

fn respond(
    stream: &TcpStream,
    status: u16,
    content_type: &str,
    encoding: Option<&str>,
    body: &[u8],
) -> Result<()> {
    respond_with_policy(
        stream,
        status,
        content_type,
        encoding,
        body,
        &web::content_security_policy(&[]),
    )
}

/// `respond`, with the page's own policy: the index is the one response
/// whose policy names the mods' script hashes.
fn respond_with_policy(
    stream: &TcpStream,
    status: u16,
    content_type: &str,
    encoding: Option<&str>,
    body: &[u8],
    policy: &str,
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         content-type: {content_type}\r\n\
         content-length: {}\r\n\
         cache-control: no-store\r\n\
         referrer-policy: no-referrer\r\n\
         x-content-type-options: nosniff\r\n\
         x-frame-options: DENY\r\n\
         content-security-policy: {policy}\r\n\
         connection: close\r\n",
        body.len()
    );
    if let Some(encoding) = encoding {
        head.push_str(&format!("content-encoding: {encoding}\r\n"));
    }
    head.push_str("\r\n");

    let mut stream = stream;
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

/// Runs one viewer's WebSocket for the life of the connection.
///
/// A single thread owns the socket in both directions. Splitting it would be
/// natural and is wrong here: tungstenite answers pings and close frames
/// from inside `read`, so a second writer on the same descriptor interleaves
/// with those replies and corrupts the stream at teardown.
fn serve_websocket(stream: TcpStream, request: &Request, context: &Serving) {
    let registry = &*context.registry;
    let guard = &context.guard;
    let Some(id) = request.query_param("session") else {
        return;
    };
    // Deliberately NOT looked up yet. Refusing a bad id before the handshake
    // would answer "does this session exist" to an unauthenticated peer,
    // because a real id completes the upgrade and a made-up one drops the
    // connection outright.
    let Ok(mut socket) = tungstenite::accept(stream) else {
        return;
    };
    let _ = socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(20)));

    // The token is the first frame or the connection ends. Nothing about
    // the session is revealed before it arrives - not even that the id
    // names a real session.
    let authenticated = match socket.read() {
        Ok(Message::Text(text)) => match serde_json::from_str::<ClientFrame>(&text) {
            Ok(ClientFrame::Auth {
                token,
                cols,
                rows,
                since,
                take,
            }) => guard
                .grade_token(&token)
                .map(|grade| (grade, since, cols, rows, take)),
            _ => None,
        },
        _ => None,
    };
    let Some((grade, since, cols, rows, take)) = authenticated else {
        let _ = socket.close(None);
        let _ = socket.flush();
        return;
    };

    // Only now, once the peer has proved it holds a token, does an unknown
    // id look any different from a known one.
    let Some(session) = registry.get(&id) else {
        let _ = socket.close(None);
        let _ = socket.flush();
        return;
    };

    // A page states a size only when it means to hold it - a `--tmux`
    // session as it opens, a plain one once "Fit to this page" is on - and
    // says so with `take`; a page that is not holding the size frames the
    // grid instead. Honoured here as well as on a `resize` frame because the
    // browser's first geometry arrives on the auth frame, before this reply.
    let subscription = session.subscribe();
    let viewer = subscription.handle.id();
    if grade >= Grade::Operator && cols > 0 && rows > 0 {
        let _ = session.resize_from_viewer(Some(viewer), cols, rows, take);
    }

    let hello = ServerFrame::Hello(Box::new(Hello {
        session: session.card(),
        grade: if grade >= Grade::Operator {
            "operator"
        } else {
            "viewer"
        },
        seq: session.seq(),
        viewer,
    }));
    if let Ok(rendered) = serde_json::to_string(&hello) {
        let _ = socket.send(Message::Text(rendered.into()));
    }
    let _ = socket.send(Message::Binary(session.catch_up(since).into()));
    if session.has_exited() {
        let card = session.card();
        if let Some(exit) = card.exit
            && let Ok(rendered) = serde_json::to_string(&ServerFrame::Exit {
                code: exit.code,
                signal: exit.signal,
            })
        {
            let _ = socket.send(Message::Text(rendered.into()));
        }
    }
    let _ = socket.flush();

    let _ = socket.get_ref().set_read_timeout(Some(WS_TICK));

    let mut last_ping = Instant::now();
    let mut last_seen = Instant::now();

    loop {
        if last_seen.elapsed() > PONG_DEADLINE {
            break;
        }
        if last_ping.elapsed() >= PING_EVERY {
            last_ping = Instant::now();
            if let Ok(rendered) = serde_json::to_string(&ServerFrame::Ping)
                && socket.send(Message::Text(rendered.into())).is_err()
            {
                break;
            }
        }

        // Drain everything queued for this viewer first, so output is never
        // held behind a read that is only waiting for a keystroke.
        let mut closed = false;
        while let Ok(frame) = subscription.rx.try_recv() {
            let sent = match &*frame {
                Frame::Binary(bytes) => socket.send(Message::Binary(bytes.clone().into())),
                Frame::Text(text) => socket.send(Message::Text(text.clone().into())),
                Frame::Close => {
                    closed = true;
                    break;
                }
            };
            if sent.is_err() {
                closed = true;
                break;
            }
        }
        if socket.flush().is_err() {
            break;
        }
        if closed {
            let _ = socket.close(None);
            let _ = socket.flush();
            break;
        }

        // Dropped output is repaired with the current screen rather than a
        // replay: the screen is both smaller and more use than a backlog.
        if subscription.handle.take_lagging() {
            let frame = session.catch_up(None);
            if socket.send(Message::Binary(frame.into())).is_err() {
                break;
            }
            let notice = ServerFrame::Notice {
                level: NoticeLevel::Info,
                message: "this view fell behind and was refreshed".to_owned(),
            };
            if let Ok(rendered) = serde_json::to_string(&notice) {
                let _ = socket.send(Message::Text(rendered.into()));
            }
        }

        match socket.read() {
            Ok(Message::Text(text)) => {
                last_seen = Instant::now();
                if let Ok(frame) = serde_json::from_str::<ClientFrame>(&text)
                    && !apply(&session, viewer, frame, grade)
                {
                    let notice = ServerFrame::Notice {
                        level: NoticeLevel::Warn,
                        message: "this link can watch but not type".to_owned(),
                    };
                    if let Ok(rendered) = serde_json::to_string(&notice) {
                        let _ = socket.send(Message::Text(rendered.into()));
                    }
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => last_seen = Instant::now(),
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }

    // A page that fitted a plain session to itself and then went away would
    // otherwise leave the launching terminal drawing for the page's size. A
    // `--tmux` window stays where it is; see `Session::viewer_left`.
    let _ = session.viewer_left(viewer);
    session.unsubscribe(viewer);
}

/// The page folder's write routes. `Ok(None)` is a 404; an error is a 400
/// carrying its message, which is alc's own sentence about the folder.
fn web_write(request: &Request, web: &WebDir) -> Result<Option<serde_json::Value>> {
    use serde_json::json;
    let rest = request.path.trim_start_matches("/api/web/");
    let parts: Vec<&str> = rest.split('/').collect();
    let body_json = || -> Result<serde_json::Value> {
        serde_json::from_slice(&request.body).context("the body is not JSON")
    };
    let text = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(|field| field.as_str())
            .map(str::to_owned)
    };
    Ok(Some(match (request.method, parts.as_slice()) {
        (Method::Post, ["settings"]) => json!(web.save_settings(&request.body)?),
        // `packages/` is what a 2.8 page or script calls a layout.
        (Method::Post, ["layouts" | "packages", id]) => json!(web.save_layout(id, &request.body)?),
        (Method::Post, ["layouts" | "packages", id, "apply"]) => {
            // An operator link only, like every write here: the one place a
            // mod nobody has switched on can be, in a single request.
            let enable_mods = serde_json::from_slice::<serde_json::Value>(&request.body)
                .ok()
                .and_then(|body| body.get("enableMods").and_then(|value| value.as_bool()))
                == Some(true);
            json!(web.apply_layout(id, enable_mods)?)
        }
        (Method::Delete, ["layouts" | "packages", id]) => {
            web.remove_layout(id)?;
            json!({ "removed": id })
        }
        (Method::Post, ["layout", "reset"]) => json!(web.reset_layout()?),
        (Method::Post, ["catalog"]) => {
            let body = body_json()?;
            let kind: web::CatalogKind = serde_json::from_value(
                body.get("kind").cloned().unwrap_or(serde_json::Value::Null),
            )
            .context("kind is mod, layout or theme")?;
            let id = text(&body, "id").context("an id is needed")?;
            let force = body.get("force").and_then(|value| value.as_bool()) == Some(true);
            web.install_official(kind, &id, force)?;
            json!({ "installed": id })
        }
        (Method::Post, ["mods", id, "create"]) => {
            let body = body_json()?;
            let template = text(&body, "template").unwrap_or_else(|| "widget".to_owned());
            web.create_mod(id, &template, text(&body, "name").as_deref())?;
            json!({ "created": id, "dir": web.root().join("mods").join(id).display().to_string() })
        }
        // Switching a mod is a route of its own, never a field of a
        // settings save (see `save_settings`). An id that is not installed
        // is a 404, not a quiet success.
        (Method::Post, ["mods", id, verb @ ("enable" | "disable")]) => {
            if !web.has_mod(id) {
                return Ok(None);
            }
            let on = *verb == "enable";
            web.set_enabled(id, on)?;
            json!({ "id": id, "enabled": on })
        }
        (Method::Delete, ["mods", id]) => {
            web.remove_mod(id)?;
            json!({ "removed": id })
        }
        (Method::Post, ["install"]) => {
            let body = body_json()?;
            let source = text(&body, "source").context("a source is needed")?;
            let source = web_install::Source::parse(&source)?;
            // A folder on the hub's disk is the CLI's business; the page
            // installs from GitHub only.
            if matches!(source, web_install::Source::Folder(_)) {
                anyhow::bail!(
                    "the page installs from GitHub; use `alc remote web install` for a folder"
                );
            }
            let bundle = web_install::fetch(&source, text(&body, "name").as_deref())?;
            let force = body.get("force").and_then(|value| value.as_bool()) == Some(true);
            let installed = web_install::install(web, &bundle, &source.label(), false, force)?;
            json!({ "mods": installed.mods, "themes": installed.themes, "layouts": installed.layouts })
        }
        (Method::Post, ["backgrounds", name]) => {
            web.save_background(name, &request.body)?;
            json!({ "saved": name })
        }
        (Method::Delete, ["backgrounds", name]) => {
            web.remove_background(name)?;
            json!({ "removed": name })
        }
        _ => return Ok(None),
    }))
}

/// The body of a permission change.
#[derive(serde::Deserialize)]
struct PermissionRequest {
    rung: String,
    /// A ticket from `alc confirm`, when the change needs one.
    #[serde(default)]
    ticket: Option<String>,
}

/// Applies one client frame. Returns false when the frame needed operator
/// rights the connection does not have, so the caller can say so once
/// rather than dropping input silently.
fn apply(session: &Session, viewer: u64, frame: ClientFrame, grade: Grade) -> bool {
    let operator = grade >= Grade::Operator;
    match frame {
        ClientFrame::Input { data } => {
            if !operator {
                return false;
            }
            if session.input(data.as_bytes()).is_err() {
                session.notify(NoticeLevel::Error, "the agent is no longer accepting input");
            }
        }
        ClientFrame::Paste { data } => {
            if !operator {
                return false;
            }
            if session.paste(&data).is_err() {
                session.notify(NoticeLevel::Error, "the agent is no longer accepting input");
            }
        }
        ClientFrame::Resize { cols, rows, take } => {
            if !operator {
                return false;
            }
            let _ = session.resize_from_viewer(Some(viewer), cols, rows, take);
        }
        ClientFrame::Release => {
            if !operator {
                return false;
            }
            let _ = session.release_viewer(Some(viewer));
        }
        ClientFrame::Auth { .. } | ClientFrame::Pong => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(bind: Bind, lan_requested: bool) -> (tempfile::TempDir, Server) {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: "operator-token-for-tests-0000".to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            bind,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, lan_requested).unwrap();
        (config, server)
    }

    #[test]
    fn the_default_bind_stays_on_loopback() {
        let (_temp, server) = bound(Bind::Loopback, false);
        assert!(
            server.address().ip().is_loopback(),
            "bound to {}",
            server.address()
        );
    }

    /// Either switch is enough. Reaching a session from a phone on the same
    /// Wi-Fi is the shape of the request, and the token is what guards the
    /// socket either way - requiring a config edit as well was friction
    /// with no security to show for it.
    #[test]
    fn either_the_flag_or_the_setting_binds_to_the_network() {
        for (bind, flag) in [
            (Bind::Loopback, true),
            (Bind::Lan, false),
            (Bind::Lan, true),
        ] {
            let (_temp, server) = bound(bind, flag);
            assert!(
                server.address().ip().is_unspecified(),
                "bind={bind} flag={flag} stayed on {}",
                server.address()
            );
        }
    }

    #[test]
    fn the_url_carries_the_token_in_the_fragment() {
        // A fragment is never sent to a server and never lands in a proxy or
        // an access log.
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: "operator-token-for-tests-0000".to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let url = page_url(server.address().port(), &secrets.operator, false);
        assert!(url.contains("/#k="), "{url}");
        let (before, _) = url.split_once('#').unwrap();
        assert!(!before.contains(&secrets.operator), "{url}");
    }
}

/// The tests that put a real agent behind the server.
///
/// Unix only, because the fixture spawns `/bin/sh` under a pty. What they
/// cover beyond that - the `Host` and `Origin` rules, token grades, the
/// static-asset allowlist - is also covered by the pure tests in
/// `request.rs`, which do run everywhere; these add the integration over an
/// actual session on top.
#[cfg(all(test, unix))]
mod live_tests {
    use super::*;
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader};
    use std::path::Path;

    use crate::launch::{LaunchSpec, SessionGuards};
    use crate::remote::pty::PtyCommand;
    use crate::remote::session::SessionSpec;

    struct Harness {
        /// Held so the temp config directory outlives the server.
        _config: tempfile::TempDir,
        address: SocketAddr,
        operator: String,
        viewer: String,
        session: Arc<Session>,
    }

    /// A server in front of a real pty running `sh`, so every test exercises
    /// the same path a session does rather than a stand-in.
    fn harness() -> Harness {
        let secrets = Secrets {
            ctl: "ctl-token-for-tests-only-0000".to_owned(),
            operator: "operator-token-for-tests-0000".to_owned(),
            viewer: "viewer-token-for-tests-000000".to_owned(),
        };
        let settings = RemoteSettings {
            port: 0,
            ..RemoteSettings::default()
        };
        let config = tempfile::tempdir().unwrap();
        let server = Server::bind(config.path(), &settings, &secrets, false).unwrap();
        let address = server.address();

        let mut spec = LaunchSpec::for_test();
        spec.args = vec![OsString::from("-c"), OsString::from("sleep 30")];
        let session = Session::start(
            SessionSpec {
                id: "codex-TESTTESTTE".to_owned(),
                name: "codex@test".to_owned(),
                cols: 80,
                rows: 24,
                scrollback_bytes: 64 * 1024,
                permission: crate::remote::permission::PermState::unknown(),
            },
            PtyCommand::agent(Path::new("/bin/sh"), &spec),
            spec,
            Path::new("/"),
            SessionGuards::none(),
            None,
        )
        .unwrap();

        server.registry().insert(Arc::clone(&session));
        server.serve();
        Harness {
            _config: config,
            address,
            operator: secrets.operator,
            viewer: secrets.viewer,
            session,
        }
    }

    /// Points every login the usage report would read at an empty
    /// directory of the test's own, so the report never reads the machine's
    /// Codex or Claude login, nor asks a vendor about one. The hub reads
    /// no `CODEX_HOME` (`Env::hub_safe`), so the profiles pin their account
    /// directories instead; agy's profile is off, as alc never reads its login.
    fn isolate_usage(harness: &Harness) -> tempfile::TempDir {
        let accounts = tempfile::tempdir().unwrap();
        let codex_home = accounts.path().join("codex");
        let claude_dir = accounts.path().join("claude");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::create_dir_all(&claude_dir).unwrap();

        let mut store =
            crate::config::Store::load(Some(harness._config.path().to_path_buf())).unwrap();
        for provider in store.config.providers.values_mut() {
            match provider.kind {
                crate::config::ProviderKind::Codex => {
                    provider.codex_home = Some(codex_home.to_string_lossy().into_owned());
                }
                crate::config::ProviderKind::Anthropic => {
                    provider.claude_config_dir = Some(claude_dir.to_string_lossy().into_owned());
                    provider.api_key_env = None;
                }
                // An API key read from the environment would be asked
                // about at the vendor.
                _ => provider.enabled = false,
            }
        }
        store.save().unwrap();
        accounts
    }

    /// Sends a raw request and returns the whole response.
    fn request(address: SocketAddr, head: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        let mut response = String::new();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            response.push_str(&line);
            line.clear();
        }
        response
    }

    fn status(response: &str) -> &str {
        response.lines().next().unwrap_or_default()
    }

    #[test]
    fn a_json_route_without_a_token_is_refused() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                harness.address.port()
            ),
        );
        assert!(status(&response).contains("401"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_foreign_host_header_is_refused_even_with_a_valid_token() {
        // The DNS-rebinding case: evil.com can be made to resolve to
        // 127.0.0.1, so the address the request arrived on proves nothing.
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: evil.com:{}\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.address.port(),
                harness.operator
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_host_header_without_the_port_is_refused() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.operator
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn the_usage_route_needs_a_token_and_answers_both_grades() {
        let harness = harness();
        let _accounts = isolate_usage(&harness);
        let ask = |token: Option<&str>| {
            let authorization = match token {
                Some(token) => format!("Authorization: Bearer {token}\r\n"),
                None => String::new(),
            };
            request(
                harness.address,
                &format!(
                    "GET /api/usage HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                     {authorization}Connection: close\r\n\r\n",
                    harness.address.port()
                ),
            )
        };

        let anonymous = ask(None);
        assert!(status(&anonymous).contains("401"), "{anonymous}");

        // A viewer must get an answer rather than a refusal: the page forgets
        // its token on any 401 or 403, so refusing here would log it out.
        for token in [&harness.operator, &harness.viewer] {
            let response = ask(Some(token));
            assert!(status(&response).contains("200"), "{response}");
            assert!(response.contains("\"accounts\""), "{response}");
            assert!(!response.contains(&harness.operator), "{response}");
            assert!(!response.contains(&harness.viewer), "{response}");
        }

        // A link handed out to watch a terminal must not also hand over the
        // operator's home directory - which is their account name.
        let viewer = ask(Some(&harness.viewer));
        let body = viewer.split("\r\n\r\n").nth(1).unwrap_or_default();
        for home in ["/Users/", "/home/", "/var/folders/"] {
            assert!(
                !body.contains(home),
                "a viewer was told a filesystem path: {body}"
            );
        }
        let _ = harness.session.kill();
    }

    #[test]
    fn the_web_routes_serve_mods_under_their_hashes_and_guard_saves() {
        let harness = harness();
        let web = harness._config.path().join("web");
        std::fs::create_dir_all(web.join("mods/hello")).unwrap();
        std::fs::write(web.join("mods/hello/mod.js"), "alc.toast('hi');").unwrap();
        std::fs::write(web.join("mods/hello/mod.css"), "body{}").unwrap();
        let port = harness.address.port();
        let get = |token: Option<&str>, path: &str| {
            let authorization = token
                .map(|token| format!("Authorization: Bearer {token}\r\n"))
                .unwrap_or_default();
            request(
                harness.address,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     {authorization}Connection: close\r\n\r\n"
                ),
            )
        };
        let post = |token: &str, body: &str| {
            request(
                harness.address,
                &format!(
                    "POST /api/web/settings HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };

        // The index names the enabled script's hash; nothing else does.
        let index = get(None, "/");
        let hash = web::csp_hash("alc.toast('hi');");
        assert!(index.contains(&hash), "{index}");
        let other = get(None, "/assets/app.js");
        assert!(!other.contains(&hash));

        // Bound to a token, both grades; only the operator learns the folder.
        assert!(status(&get(None, "/api/web")).contains("401"));
        let operator = get(Some(&harness.operator), "/api/web");
        assert!(operator.contains("\"hello\""), "{operator}");
        assert!(operator.contains(&*web.to_string_lossy()), "{operator}");
        let viewer = get(Some(&harness.viewer), "/api/web");
        assert!(status(&viewer).contains("200"), "{viewer}");
        assert!(viewer.contains("\"grade\":\"viewer\""), "{viewer}");
        assert!(operator.contains("\"grade\":\"operator\""), "{operator}");
        assert!(!viewer.contains(&*web.to_string_lossy()), "{viewer}");

        let script = get(Some(&harness.viewer), "/api/web/mods/hello/mod.js");
        assert!(script.ends_with("alc.toast('hi');"), "{script}");
        // Refused one way or another - the request parser or the id check.
        let escape = get(Some(&harness.operator), "/api/web/mods/..%2F..%2Fx/mod.js");
        assert!(!status(&escape).contains("200"), "{escape}");
        assert!(
            status(&get(
                Some(&harness.operator),
                "/api/web/mods/hello/mod.json"
            ))
            .contains("404")
        );

        // A viewer cannot save; an operator's save is clamped and kept.
        assert!(status(&post(&harness.viewer, r#"{"theme":"dark"}"#)).contains("403"));
        let saved = post(
            &harness.operator,
            r#"{"theme":"fjord","disabledMods":["hello"]}"#,
        );
        assert!(status(&saved).contains("200"), "{saved}");
        // A save does not switch mods; the mod's own route does.
        assert!(saved.contains("\"disabledMods\":[]"), "{saved}");
        let off = request(
            harness.address,
            &format!(
                "POST /api/web/mods/hello/disable HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                 Authorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                harness.operator
            ),
        );
        assert!(status(&off).contains("200"), "{off}");
        assert!(status(&post(&harness.operator, "not json")).contains("400"));

        // Turned off, the script is neither hashed nor served.
        let index = get(None, "/");
        assert!(!index.contains(&hash), "{index}");
        assert!(
            status(&get(Some(&harness.operator), "/api/web/mods/hello/mod.js")).contains("404")
        );
        let _ = harness.session.kill();
    }

    #[test]
    fn the_file_routes_answer_an_operator_and_refuse_a_viewer() {
        let harness = harness();
        let id = harness.session.id().to_owned();
        let ask = |token: &str, route: &str| {
            request(
                harness.address,
                &format!(
                    "GET /api/sessions/{id}/{route} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                     Authorization: Bearer {token}\r\nConnection: close\r\n\r\n",
                    harness.address.port()
                ),
            )
        };

        let listing = ask(&harness.operator, "files?path=");
        assert!(status(&listing).contains("200"), "{listing}");
        assert!(listing.contains("\"entries\""), "{listing}");

        let escape = ask(&harness.operator, "file?path=..%2F..%2Fetc%2Fpasswd");
        assert!(status(&escape).contains("404"), "{escape}");
        assert!(!escape.contains("root:"), "{escape}");

        for route in ["files?path=", "file?path=x"] {
            let refused = ask(&harness.viewer, route);
            assert!(status(&refused).contains("403"), "{refused}");
        }
        let _ = harness.session.kill();
    }

    #[test]
    fn the_page_and_its_assets_load_without_a_token() {
        // The page has to run before it can read the token out of the URL
        // fragment, so the static files cannot require one.
        let harness = harness();
        for path in ["/", "/assets/app.js", "/assets/xterm.js"] {
            let response = request(
                harness.address,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                    harness.address.port()
                ),
            );
            assert!(status(&response).contains("200"), "{path}: {response}");
            assert!(
                response.contains("content-encoding: gzip"),
                "{path} was not compressed"
            );
        }
        let _ = harness.session.kill();
    }

    #[test]
    fn a_session_listing_names_the_session_and_never_the_token() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.address.port(),
                harness.operator
            ),
        );
        assert!(status(&response).contains("200"), "{response}");
        assert!(response.contains("codex-TESTTESTTE"), "{response}");
        assert!(
            !response.contains(&harness.operator) && !response.contains(&harness.viewer),
            "a response echoed a token"
        );
        let _ = harness.session.kill();
    }

    #[test]
    fn a_page_takes_a_plain_sessions_size_only_when_asked_and_gives_it_back() {
        let harness = harness();
        let session = &harness.session;
        // A plain resize from a page is ignored: the terminal owns the size.
        session.resize_from_viewer(Some(7), 132, 40, false).unwrap();
        assert_eq!((session.card().cols, session.card().rows), (80, 24));
        assert!(!session.card().fitted);
        // Asked to take it, the page holds it.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (132, 40, true));
        // Another viewer letting go does not release this one's hold.
        session.release_viewer(Some(8)).unwrap();
        assert!(session.card().fitted);
        // Letting go hands back the terminal's size.
        session.release_viewer(Some(7)).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (80, 24, false));
        // A terminal resize takes it back from a page that holds it.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        session.resize_from_terminal(100, 30).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (100, 30, false));
        session.release_viewer(Some(7)).unwrap();
        assert_eq!((session.card().cols, session.card().rows), (100, 30));
        // Nor can that page move it again without asking: it lost the size.
        session.resize_from_viewer(Some(7), 132, 40, false).unwrap();
        assert_eq!((session.card().cols, session.card().rows), (100, 30));
        // Retaken, the holder's own resizes move it without asking again,
        // and another page's do not.
        session.resize_from_viewer(Some(7), 132, 40, true).unwrap();
        session.resize_from_viewer(Some(7), 120, 36, false).unwrap();
        session.resize_from_viewer(Some(8), 90, 20, false).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (120, 36, true));
        // A plain page going away hands the size back, as letting go does.
        session.viewer_left(8).unwrap();
        assert!(session.card().fitted);
        session.viewer_left(7).unwrap();
        let card = session.card();
        assert_eq!((card.cols, card.rows, card.fitted), (100, 30, false));
    }

    #[test]
    fn the_studio_routes_write_for_an_operator_only() {
        let harness = harness();
        let port = harness.address.port();
        let send = |method: &str, token: &str, path: &str, body: &str| {
            request(
                harness.address,
                &format!(
                    "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };
        let install = r#"{"kind":"mod","id":"clock"}"#;
        assert!(
            status(&send("POST", &harness.viewer, "/api/web/catalog", install)).contains("403")
        );
        assert!(
            status(&send(
                "POST",
                &harness.operator,
                "/api/web/catalog",
                install
            ))
            .contains("200")
        );
        let web = harness._config.path().join("web");
        assert!(web.join("mods/clock/mod.js").is_file());

        let package = r#"{"name":"P","mods":["clock"]}"#;
        assert!(
            status(&send(
                "POST",
                &harness.operator,
                "/api/web/layouts/p",
                package
            ))
            .contains("200")
        );
        assert!(web.join("layouts/p.json").is_file());
        let applied = send("POST", &harness.operator, "/api/web/layouts/p/apply", "{}");
        assert!(status(&applied).contains("200"), "{applied}");
        assert!(applied.contains("\"activeLayout\":\"p\""), "{applied}");
        // The 2.8 route still answers.
        let again = send("POST", &harness.operator, "/api/web/packages/p/apply", "{}");
        assert!(status(&again).contains("200"), "{again}");
        assert!(
            status(&send("POST", &harness.viewer, "/api/web/layout/reset", "")).contains("403")
        );
        let reset = send("POST", &harness.operator, "/api/web/layout/reset", "");
        assert!(status(&reset).contains("200"), "{reset}");
        assert!(reset.contains("\"activeLayout\":null"), "{reset}");
        let snapshot = send("GET", &harness.viewer, "/api/web", "");
        assert!(
            snapshot.contains("\"legacy\":false,\"mods\":[\"clock\"],\"name\":\"P\""),
            "{snapshot}"
        );
        let bad = send(
            "POST",
            &harness.operator,
            "/api/web/layouts/..%2Fx",
            package,
        );
        assert!(status(&bad).contains("400"), "{bad}");
        assert!(status(&send("DELETE", &harness.viewer, "/api/web/layouts/p", "")).contains("403"));
        assert!(
            status(&send("DELETE", &harness.operator, "/api/web/layouts/p", "")).contains("200")
        );
        assert!(status(&send("POST", &harness.operator, "/api/web/nothing", "{}")).contains("404"));

        let created = send(
            "POST",
            &harness.operator,
            "/api/web/mods/fresh/create",
            r#"{"template":"widget"}"#,
        );
        assert!(status(&created).contains("200"), "{created}");
        assert!(web.join("mods/fresh/mod.js").is_file());
        // A folder on the hub is the CLI's business, not a link's.
        let folder = send(
            "POST",
            &harness.operator,
            "/api/web/install",
            &format!("{{\"source\":{:?}}}", web.display().to_string()),
        );
        assert!(status(&folder).contains("400"), "{folder}");
    }

    #[test]
    fn a_mod_is_switched_by_its_own_route() {
        let harness = harness();
        let port = harness.address.port();
        let send = |method: &str, token: &str, path: &str, body: &str| {
            request(
                harness.address,
                &format!(
                    "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
                     Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            )
        };
        let web = harness._config.path().join("web");
        std::fs::create_dir_all(web.join("mods/hello")).unwrap();
        std::fs::write(web.join("mods/hello/mod.css"), "body{}").unwrap();
        std::fs::write(web.join("settings.json"), r#"{"disabledMods":["hello"]}"#).unwrap();

        let refused = send("POST", &harness.viewer, "/api/web/mods/hello/enable", "{}");
        assert!(status(&refused).contains("403"), "{refused}");
        let unknown = send(
            "POST",
            &harness.operator,
            "/api/web/mods/ghost/enable",
            "{}",
        );
        assert!(status(&unknown).contains("404"), "{unknown}");
        let on = send(
            "POST",
            &harness.operator,
            "/api/web/mods/hello/enable",
            "{}",
        );
        assert!(status(&on).contains("200"), "{on}");
        let settings = std::fs::read_to_string(web.join("settings.json")).unwrap();
        assert!(!settings.contains("\"hello\""), "{settings}");
        let off = send(
            "POST",
            &harness.operator,
            "/api/web/mods/hello/disable",
            "{}",
        );
        assert!(status(&off).contains("200"), "{off}");
        let settings = std::fs::read_to_string(web.join("settings.json")).unwrap();
        assert!(settings.contains("\"hello\""), "{settings}");
        // A whole-settings save cannot switch it back on.
        let save = send(
            "POST",
            &harness.operator,
            "/api/web/settings",
            r#"{"disabledMods":[]}"#,
        );
        assert!(status(&save).contains("200"), "{save}");
        let settings = std::fs::read_to_string(web.join("settings.json")).unwrap();
        assert!(settings.contains("\"hello\""), "{settings}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_viewer_token_cannot_stop_a_session() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "DELETE /api/sessions/codex-TESTTESTTE HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Authorization: Bearer {}\r\nConnection: close\r\n\r\n",
                harness.address.port(),
                harness.viewer
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        assert!(!harness.session.has_exited());
        let _ = harness.session.kill();
    }

    #[test]
    fn a_websocket_upgrade_without_an_origin_is_refused() {
        // Every browser sends an Origin on a handshake, so one without it is
        // not a page - and a page is the only client whose origin the
        // browser would have policed on our behalf.
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /ws?session=codex-TESTTESTTE HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Upgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
                harness.address.port()
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn a_websocket_upgrade_from_a_foreign_origin_is_refused() {
        let harness = harness();
        let response = request(
            harness.address,
            &format!(
                "GET /ws?session=codex-TESTTESTTE HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Origin: https://evil.example\r\n\
                 Upgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
                harness.address.port()
            ),
        );
        assert!(status(&response).contains("403"), "{response}");
        let _ = harness.session.kill();
    }

    #[test]
    fn an_unknown_path_is_not_reachable_through_traversal() {
        let harness = harness();
        for path in [
            "/assets/../../../etc/passwd",
            "/etc/passwd",
            "/assets/%2e%2e/app.js",
        ] {
            let response = request(
                harness.address,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                    harness.address.port()
                ),
            );
            assert!(
                !status(&response).contains("200"),
                "{path} was served: {response}"
            );
        }
        let _ = harness.session.kill();
    }
}
