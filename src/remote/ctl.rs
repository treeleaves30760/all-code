//! The control channel between an `alc` command and a running hub.
//!
//! Separate from the browser's HTTP plane on purpose. This one creates
//! processes: it takes a resolved `LaunchSpec` and spawns an agent from it.
//! A browser token must never be able to reach that, so it is a different
//! socket with a different credential, and on unix it is not a network
//! socket at all - a 0600 unix socket inside the 0700 run directory, which
//! the kernel's own permission check gates before a byte is read.
//!
//! Windows has no unix sockets in a form portable enough to rely on here, so
//! it falls back to a loopback TCP listener on an ephemeral port. There the
//! `ctl` secret is the only gate, which is why the secret is required on
//! every request on both platforms rather than only where it is load-bearing.
//!
//! Framing is one JSON object per line. The payloads are small and
//! infrequent (create, list, kill), and a line-delimited protocol stays
//! debuggable with nothing but a socket tool.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::remote::wire::SessionCard;

/// The generation-aware launch contract, independent of the release version.
pub(crate) const PROTOCOL: u32 = 1;
pub(crate) const REQUEST_METRICS_CAPABILITY: &str = "request-metrics-v3";

/// A control connection, whatever it is made of on this platform.
#[cfg(unix)]
pub(crate) type CtlStream = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
pub(crate) type CtlStream = std::net::TcpStream;

#[cfg(unix)]
pub(crate) type CtlListener = std::os::unix::net::UnixListener;
#[cfg(not(unix))]
pub(crate) type CtlListener = std::net::TcpListener;

/// What a client asks the hub to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub(crate) enum CtlRequest {
    /// Confirms this is a hub, which one, and where its page is.
    Hello,
    /// Spawns an agent from an already-resolved launch.
    Create(Box<CreateRequest>),
    List,
    Kill {
        id: String,
    },
    Rename {
        id: String,
        name: String,
    },
    /// Turns this connection into a raw byte relay for one session: the
    /// bytes the pty produces, and the bytes it should consume. Sent by a
    /// terminal attaching to a session the hub owns.
    Attach {
        id: String,
        cols: u16,
        rows: u16,
    },
    /// A local terminal's size, which takes the session's size from a page
    /// holding it (`Session::resize_from_terminal`). Out of band, because the
    /// relay itself carries only terminal bytes and a size change is not
    /// one - and because a `--tmux` terminal has no relay at all: it is its
    /// own tmux client, and this is how it still reaches the mirror.
    Resize {
        id: String,
        cols: u16,
        rows: u16,
    },
    /// Ends the hub. Refused while sessions are live unless `drain`.
    Shutdown {
        drain: bool,
    },
    /// Reads `remote.toml`'s `allowed_hosts` again, so `alc remote
    /// allow-host` reaches a running hub without ending its sessions.
    /// Answered only by a hub whose hello lists [`LIVE_HOSTS_CAPABILITY`].
    ReloadHosts,
    /// Answers to one exact hostname for as long as this connection stays
    /// open, for a tunnel `alc remote tunnel` is running in the foreground.
    ///
    /// Tied to the connection rather than to a later "release" request so
    /// that every way the tunnel's alc can end - Ctrl-C, a closed terminal,
    /// a kill - takes the name away with it: the kernel closes the socket
    /// and the hub notices. Nothing is written to `remote.toml`.
    HoldHost {
        host: String,
    },
}

/// A hub that can change which names it answers to without a restart.
pub(crate) const LIVE_HOSTS_CAPABILITY: &str = "live-hosts-v1";

/// Everything the hub needs to spawn an agent on the client's behalf.
///
/// `cwd` and `environ` are the reason this type exists. The hub is a
/// long-lived process started from whichever shell happened to run the first
/// `alc --share`; spawning into ITS directory with ITS environment would
/// mean the second session, started from a different repository, quietly
/// edited the first one's. Both travel with every request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CreateRequest {
    /// The alc that built `spec`.
    ///
    /// The client refuses a hub of another version before it gets this far
    /// (`hub::spawn_or_join`), which covers the common case of a hub left
    /// running across an upgrade. This covers the other one: two alc
    /// installs on the same machine, where the older client does not know to
    /// check. It arrives empty from a client that predates the field, which
    /// is itself a mismatch and refused the same way.
    #[serde(default)]
    pub alc: String,
    /// Missing from legacy callers. A generation hub accepts only its own
    /// immutable executable identity, not a caller's release-version claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    #[serde(default)]
    pub protocol: u32,
    pub spec: WireSpec,
    pub cwd: String,
    pub environ: Vec<(String, String)>,
    pub name: String,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_bytes: usize,
    /// What alc believes it launched the agent in, if anything.
    pub permission: crate::remote::permission::PermState,
    /// Whether the agent should run inside tmux, so this terminal and the
    /// browser can hold different sizes.
    ///
    /// A flag rather than a resolved [`Tmux`](crate::remote::tmux::Tmux):
    /// the socket is named after the session id, and the id does not exist
    /// until the hub has minted one.
    #[serde(default)]
    pub tmux: bool,
}

/// A `LaunchSpec` in a form that survives a socket.
///
/// `OsString` has no portable serialisation, and a launch that cannot be
/// represented as UTF-8 is refused loudly rather than lossily converted -
/// silently mangling a path in an agent's arguments would be far worse than
/// declining to share that one session.
///
/// Every field of [`LaunchSpec`](crate::launch::LaunchSpec) has to appear
/// here. The two that once did not - `bridge` and `file_setup` - were
/// reconstructed as `None` and `vec![]` on the hub side, so a shared
/// `alc --codex claude` reached Claude Code with the Codex model picker in
/// its arguments and no bridge behind it: the agent asked
/// api.anthropic.com for `gpt-6-astra` and was told, correctly, that no such
/// model exists. `hub::to_wire` now destructures the spec exhaustively so a
/// field added later cannot go missing the same silent way.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WireSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub provider_name: String,
    pub provider_kind: String,
    pub agent: String,
    /// The Codex bridge this session runs against, if any. The hub is the
    /// process that starts it, so the plan has to reach the hub.
    ///
    /// `default` only covers the easy direction, an older client talking to
    /// this hub. The dangerous direction is the other one - a hub still
    /// running yesterday's binary drops a field it has never heard of in
    /// silence, which is how this bug worked in the first place - and no
    /// serde attribute here can catch that, because the attribute would be
    /// on the old build. `hub::spawn_or_join` refuses such a hub instead.
    #[serde(default)]
    pub bridge: Option<crate::launch::BridgePlan>,
    #[serde(default)]
    pub forward: Option<crate::agents::metrics::ForwardPlan>,
    /// Claude Code's settings document and the Codex route behind it. The hub
    /// finishes and writes it, and starts the bridge the route needs, so it
    /// has to arrive whole - `hub::spawn_or_join` refuses a hub too old to
    /// know the field rather than let it be dropped in silence.
    #[serde(default)]
    pub settings_plan: Option<crate::agents::claude_settings::SettingsPlan>,
    /// The Codex `auth.json` the client resolved in its own shell, so the
    /// hub does not go looking for one in the environment it happens to
    /// have. A path, never a credential.
    #[serde(default)]
    pub codex_auth_file: Option<String>,
    /// Claude Code's own `settings.json`, resolved in the client's shell for
    /// the same reason: `CLAUDE_CONFIG_DIR` and `HOME` belong to whoever
    /// typed the command, not to the daemon.
    ///
    /// The dangerous direction costs less here than it does for `bridge`: a
    /// hub still running yesterday's binary drops this in silence and the
    /// session's pinned model is not put back afterwards - a stale default,
    /// which `alc doctor` reports, rather than a mis-launch. It is set only
    /// on a bridged launch, and `hub_cannot_carry` already refuses a
    /// version-mismatched hub for those.
    #[serde(default)]
    pub claude_settings_file: Option<String>,
    /// Files the launch must write before the agent starts. Carries the Kimi
    /// builder's merged config, which holds an API key - no worse than this
    /// message's `env` and `secret_values`, which already do.
    #[serde(default)]
    pub file_setup: Vec<crate::launch::FileSetup>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub secret_values: Vec<String>,
    pub secret_env: Vec<String>,
}

/// What the hub answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "kebab-case")]
pub(crate) enum CtlReply {
    Hello {
        alc: String,
        instance: String,
        port: u16,
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<String>,
        #[serde(default)]
        protocol: u32,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    Created {
        id: String,
    },
    Sessions {
        sessions: Vec<SessionCard>,
    },
    Ok,
    Error {
        message: String,
    },
    /// The launch a tmux pane's launcher came to collect. See `pane`.
    PaneLaunch {
        launch: Box<crate::remote::pane::PaneLaunch>,
    },
}

/// Where the control socket lives. Inside the 0700 run directory, so on unix
/// the directory's own mode is the first gate.
pub(crate) fn socket_path(config_dir: &Path) -> PathBuf {
    socket_path_at(&crate::runtime::run_dir(config_dir))
}

pub(crate) fn socket_path_at(run_dir: &Path) -> PathBuf {
    run_dir.join("ctl.sock")
}

/// Where the hub records what it is, for a client deciding whether to join.
pub(crate) fn hub_record_path(config_dir: &Path) -> PathBuf {
    hub_record_path_at(&crate::runtime::run_dir(config_dir))
}

pub(crate) fn hub_record_path_at(run_dir: &Path) -> PathBuf {
    run_dir.join("hub.json")
}

/// What a running hub publishes about itself. Token *values* are never in
/// here: a client reads its own from the token files, which are 0600.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HubRecord {
    pub pid: u32,
    pub port: u16,
    pub instance: String,
    pub alc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    #[serde(default)]
    pub protocol: u32,
    /// Whether the listener is on the network rather than loopback, so a
    /// later `alc sessions` can print the address a phone actually opens.
    #[serde(default)]
    pub lan: bool,
    /// Windows has no unix socket here, so the control channel is a
    /// loopback port instead. Defaulted so a record written by another
    /// platform - or by an older alc - still parses rather than reading as
    /// "no hub".
    #[cfg(not(unix))]
    #[serde(default)]
    pub ctl_port: u16,
}

/// Sends one request and reads one reply.
pub(crate) fn request(config_dir: &Path, secret: &str, body: &CtlRequest) -> Result<CtlReply> {
    request_at(&crate::runtime::run_dir(config_dir), secret, body)
}

/// Talks to the explicit owner of a session, without changing process scope.
pub(crate) fn request_at(run_dir: &Path, secret: &str, body: &CtlRequest) -> Result<CtlReply> {
    let mut stream = connect_at(run_dir)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(10)))?;
    let envelope = serde_json::json!({ "secret": secret, "request": body });
    let mut line = serde_json::to_string(&envelope)?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .context("failed to send a request to the hub")?;
    stream.flush().ok();

    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .context("the hub closed the connection without answering")?;
    let reply: CtlReply =
        serde_json::from_str(reply.trim()).context("the hub sent an answer alc cannot read")?;
    if let CtlReply::Error { message } = &reply {
        bail!("{message}");
    }
    Ok(reply)
}

/// Asks the hub to answer to `host` and returns the connection that keeps it
/// doing so. Dropping the stream - or this process ending - releases it.
pub(crate) fn hold_host_at(run_dir: &Path, secret: &str, host: &str) -> Result<CtlStream> {
    let mut stream = connect_at(run_dir)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(10)))?;
    let body = CtlRequest::HoldHost {
        host: host.to_owned(),
    };
    let envelope = serde_json::json!({ "secret": secret, "request": body });
    let mut line = serde_json::to_string(&envelope)?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .context("failed to send a request to the hub")?;
    stream.flush().ok();
    // One byte at a time, so nothing past the reply is taken off the socket
    // into a buffer that is then thrown away. The reply is one short line.
    let mut reply = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => bail!("the hub closed the connection without answering"),
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) if reply.len() < 64 * 1024 => reply.push(byte[0]),
            Ok(_) => bail!("the hub sent an answer alc cannot read"),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("the hub did not answer"),
        }
    }
    let reply: CtlReply =
        serde_json::from_slice(&reply).context("the hub sent an answer alc cannot read")?;
    match reply {
        CtlReply::Ok => Ok(stream),
        CtlReply::Error { message } => bail!("{message}"),
        other => bail!("the hub answered a hold with {other:?}"),
    }
}

pub(crate) fn connect(config_dir: &Path) -> Result<CtlStream> {
    connect_at(&crate::runtime::run_dir(config_dir))
}

#[cfg(unix)]
pub(crate) fn connect_at(run_dir: &Path) -> Result<CtlStream> {
    let path = socket_path_at(run_dir);
    CtlStream::connect(&path).with_context(|| {
        format!(
            "no hub is listening at {}; start one with `alc hub start`",
            path.display()
        )
    })
}

#[cfg(not(unix))]
pub(crate) fn connect_at(run_dir: &Path) -> Result<CtlStream> {
    let record = read_hub_record_at(run_dir)?
        .context("no hub is running; start one with `alc hub start`")?;
    CtlStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], record.ctl_port)),
        std::time::Duration::from_secs(2),
    )
    .context("no hub is listening; start one with `alc hub start`")
}

/// Binds the control socket, replacing a stale one left by a hub that died.
#[cfg(unix)]
pub(crate) fn listen(config_dir: &Path) -> Result<CtlListener> {
    let path = socket_path(config_dir);
    // A unix socket file outlives the process that made it, so a hub killed
    // with SIGKILL leaves one behind. Connecting to it is what tells the two
    // cases apart: refused means nothing is there.
    if path.exists() && CtlStream::connect(&path).is_err() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = CtlListener::bind(&path)
        .with_context(|| format!("failed to listen on {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to restrict {}", path.display()))?;
    }
    Ok(listener)
}

#[cfg(not(unix))]
pub(crate) fn listen(_config_dir: &Path) -> Result<CtlListener> {
    CtlListener::bind("127.0.0.1:0").context("failed to open the hub's control port")
}

/// The longest request line the hub will read.
///
/// A create carries the client's whole environment, which is the largest
/// thing alc sends - tens of kilobytes on a busy machine - so this leaves it
/// ample room while still bounding what a stranger can make the hub hold.
const MAX_ENVELOPE: u64 = 4 * 1024 * 1024;

/// Who is on the other end of a control connection, once they have shown
/// what they hold.
#[derive(Debug)]
pub(crate) enum Inbound {
    /// An `alc` command, holding the control secret.
    Request(CtlRequest),
    /// A tmux pane's launcher, holding the one-time token it was started
    /// with and nothing else. The hub hands over the one launch that token
    /// stands for and nothing more, so the secret that creates processes is
    /// never on a pane's command line. See `pane`.
    Pane { token: String },
}

/// Reads one message off a connection: a pane collecting its launch, or a
/// request that is checked against the secret before anything else in it is
/// looked at.
pub(crate) fn read_inbound<R: BufRead>(reader: &mut R, secret: &str) -> Result<Inbound> {
    let mut line = String::new();
    // Capped, because nothing on this line has been authenticated yet: on
    // Windows this is a loopback port any local account can connect to, and
    // one that never sent a newline would otherwise be read into memory for
    // as long as it kept sending.
    reader
        .by_ref()
        .take(MAX_ENVELOPE)
        .read_line(&mut line)
        .context("failed to read a control request")?;
    if !line.ends_with('\n') && line.len() as u64 >= MAX_ENVELOPE {
        bail!("a control request was longer than any request alc sends");
    }
    let envelope: serde_json::Value =
        serde_json::from_str(line.trim()).context("a control request was not valid JSON")?;
    if let Some(token) = envelope.get("pane").and_then(serde_json::Value::as_str) {
        return Ok(Inbound::Pane {
            token: token.to_owned(),
        });
    }
    read_envelope(&envelope, secret).map(Inbound::Request)
}

/// Reads one request off a connection, checking the secret before anything
/// else is looked at.
#[cfg(test)]
pub(crate) fn read_request<R: BufRead>(reader: &mut R, secret: &str) -> Result<CtlRequest> {
    match read_inbound(reader, secret)? {
        Inbound::Request(request) => Ok(request),
        Inbound::Pane { .. } => bail!("a pane token is not a control request"),
    }
}

fn read_envelope(envelope: &serde_json::Value, secret: &str) -> Result<CtlRequest> {
    let presented = envelope
        .get("secret")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    // Constant-time, for the same reason the browser plane's is: on Windows
    // this socket is reachable by any local process.
    if !crate::remote::request::constant_time_eq(presented.as_bytes(), secret.as_bytes()) {
        bail!("the control secret does not match");
    }
    serde_json::from_value(
        envelope
            .get("request")
            .cloned()
            .context("a control request had no body")?,
    )
    .context("a control request named an operation alc does not have")
}

pub(crate) fn read_hub_record(config_dir: &Path) -> Result<Option<HubRecord>> {
    read_hub_record_at(&crate::runtime::run_dir(config_dir))
}

pub(crate) fn read_hub_record_at(run_dir: &Path) -> Result<Option<HubRecord>> {
    let path = hub_record_path_at(run_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_without_the_secret_is_refused_before_it_is_looked_at() {
        let line = r#"{"request":{"op":"list"}}"#.to_owned() + "\n";
        let error = read_request(&mut line.as_bytes(), "the-real-secret").unwrap_err();
        assert!(error.to_string().contains("secret"), "{error}");
    }

    #[test]
    fn a_request_with_the_wrong_secret_is_refused() {
        let line = r#"{"secret":"guess","request":{"op":"list"}}"#.to_owned() + "\n";
        assert!(read_request(&mut line.as_bytes(), "the-real-secret").is_err());
    }

    #[test]
    fn a_request_with_the_right_secret_parses() {
        let line = r#"{"secret":"the-real-secret","request":{"op":"list"}}"#.to_owned() + "\n";
        let request = read_request(&mut line.as_bytes(), "the-real-secret").unwrap();
        assert!(matches!(request, CtlRequest::List));
    }

    #[test]
    fn an_unknown_operation_is_an_error_rather_than_a_default() {
        let line = r#"{"secret":"s","request":{"op":"detonate"}}"#.to_owned() + "\n";
        assert!(read_request(&mut line.as_bytes(), "s").is_err());
    }

    /// Nothing on the line is authenticated yet, so a peer that never sends
    /// a newline gets a refusal rather than the hub's memory.
    #[test]
    fn an_endless_request_is_refused_before_it_is_read_whole() {
        let endless = std::io::repeat(b'x');
        let mut reader = BufReader::new(endless);
        let error = read_inbound(&mut reader, "s").unwrap_err();
        assert!(error.to_string().contains("longer"), "{error}");
    }

    #[test]
    fn a_pane_token_is_its_own_credential_and_nothing_else() {
        let line = r#"{"pane":"00ff"}"#.to_owned() + "\n";
        assert!(matches!(
            read_inbound(&mut line.as_bytes(), "s").unwrap(),
            Inbound::Pane { token } if token == "00ff"
        ));
        // A pane token opens no request: the request is still refused
        // without the secret, whatever else the line carries.
        let both = r#"{"request":{"op":"list"}}"#.to_owned() + "\n";
        assert!(read_inbound(&mut both.as_bytes(), "s").is_err());
    }

    #[test]
    fn the_socket_lives_inside_the_owner_only_run_directory() {
        let temp = tempfile::tempdir().unwrap();
        let socket = socket_path(temp.path());
        assert!(socket.starts_with(temp.path().join("run")));
        assert_eq!(socket.file_name().unwrap(), "ctl.sock");
    }
}
