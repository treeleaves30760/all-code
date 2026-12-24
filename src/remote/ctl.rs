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
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::remote::wire::SessionCard;
use crate::wait::{ProcessId, Worker, process_alive};

/// The generation-aware launch contract, independent of the release version.
///
/// 2: `--mux` (pairmux) replaced `--tmux`, so `CreateRequest::mux` and the
/// card's `mux` mean something a protocol-1 hub never heard of. A client
/// asking for `--mux` refuses a hub that answers with anything older
/// (`remote::share`) rather than have the flag dropped in silence.
pub(crate) const PROTOCOL: u32 = 2;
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
        /// This terminal has just launched the session, so it is shown the
        /// agent's output from the first byte rather than a screen.
        #[serde(default)]
        launched: bool,
    },
    /// A local terminal's size, which takes the session's size from a page
    /// holding it (`Session::resize_from_terminal`). Out of band, because the
    /// relay itself carries only terminal bytes and a size change is not
    /// one - and because a `--mux` terminal has no relay at all: it is its
    /// own pairmux client, and this is how it still reaches the mirror.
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
    /// Mint and adopt new credentials in the owning process. No replacement
    /// secret crosses the connection authenticated with the previous one.
    RotateTokens,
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
pub(crate) const ROTATE_TOKENS_CAPABILITY: &str = "rotate-tokens-v1";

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
    /// Whether the agent should run inside pairmux, so this terminal and the
    /// browser can hold different sizes.
    ///
    /// A flag rather than a resolved [`Mux`](crate::remote::mux::Mux): the
    /// socket is named after the session id, and the id does not exist until
    /// the hub has minted one.
    #[serde(default)]
    pub mux: bool,
    /// What the client's own `pairmux version` said, and about which file
    /// (`mux::Vouch`), so a hub that finds the same unchanged file does not
    /// start the same process again. Only ever saves a check: a hub that
    /// finds another binary, or this one changed, checks it itself, and an
    /// older hub ignores the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mux_vouch: Option<crate::remote::mux::Vouch>,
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
    /// When the hub's process started (`crate::wait::ProcessId`), so a pid
    /// the system has since given to another process is not taken for the
    /// hub. Absent in a record written by an older alc, which is then judged
    /// by its pid as before, and never as certainly alive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<u64>,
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

impl HubRecord {
    /// The hub's process as this record names it.
    pub(crate) fn process(&self) -> ProcessId {
        ProcessId {
            pid: self.pid,
            started: self.started,
        }
    }
}

/// Whether the hub a record names is still running. With a start time the
/// answer is exact: a pid now held by a process that started at another
/// moment is a hub that is gone. A record from an older alc has only the
/// pid: a pid nothing holds is still certainly gone, but a pid something
/// holds may be anyone's, so it is `Unknown`, never `Alive`.
pub(crate) fn hub_worker(hub: ProcessId) -> Worker {
    match hub.started {
        Some(_) => hub.look(),
        None if process_alive(hub.pid) => Worker::Unknown,
        None => Worker::Gone,
    }
}

/// Sends one request and reads one reply.
pub(crate) fn request(config_dir: &Path, secret: &str, body: &CtlRequest) -> Result<CtlReply> {
    request_at(&crate::runtime::run_dir(config_dir), secret, body)
}

/// How long any request but a create waits for its answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// The most a create waits for its answer, however alive the hub is.
///
/// A create is not answered until the agent is running: under `--mux` that
/// is several process starts (the pairmux server, the agent inside it, the
/// mirror's attach) plus the looks that confirm each, and where one process
/// start takes seconds that is well past `REPLY_TIMEOUT`. So a create waits
/// for as long as there is evidence the hub is still at it - the connection
/// open and the hub's process alive (`CreateWait`) - and this only bounds a
/// hub that is alive but stuck.
const CREATE_CEILING: Duration = Duration::from_secs(5 * 60);

/// When a create still unanswered is explained to the person waiting.
const CREATE_NOTE_AFTER: Duration = Duration::from_secs(5);

/// When it is explained if no process can be watched for it (an unreadable
/// hub record, or an older hub's without a start time): that wait can only
/// end at the hub's answer, a closed connection or `CREATE_CEILING`, so the
/// person waiting hears what it is and how to stop it sooner.
const UNWATCHED_NOTE_AFTER: Duration = Duration::from_secs(2);

/// How often a waiting create checks that the hub is still alive.
const CREATE_LOOK: Duration = Duration::from_secs(1);

/// Talks to the explicit owner of a session, without changing process scope.
pub(crate) fn request_at(run_dir: &Path, secret: &str, body: &CtlRequest) -> Result<CtlReply> {
    let mut stream = connect_at(run_dir)?;
    // A create, and a drain that stops every session's processes, take as
    // long as starting and stopping processes takes; anything else is
    // answered from the hub's memory.
    let patient = match body {
        CtlRequest::Create(create) => Some(Patient::Create { mux: create.mux }),
        CtlRequest::Shutdown { .. } => Some(Patient::Shutdown),
        _ => None,
    };
    stream.set_read_timeout(Some(if patient.is_some() {
        CREATE_LOOK
    } else {
        REPLY_TIMEOUT
    }))?;
    stream.set_write_timeout(Some(REPLY_TIMEOUT))?;
    let envelope = serde_json::json!({ "secret": secret, "request": body });
    let mut line = serde_json::to_string(&envelope)?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .context("failed to send a request to the hub")?;
    stream.flush().ok();

    let mut reader = BufReader::new(stream);
    let reply = match patient {
        None => {
            let mut reply = String::new();
            match reader.read_line(&mut reply) {
                Ok(read) if read > 0 => reply,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    // Not the same failure as a closed connection, and saying
                    // it was sent people looking for a crash that never was.
                    bail!(
                        "the hub did not answer within {}s; run `alc hub status`",
                        REPLY_TIMEOUT.as_secs()
                    )
                }
                Ok(_) => bail!("the hub closed the connection without answering"),
                Err(error) => {
                    return Err(error).context("the hub closed the connection without answering");
                }
            }
        }
        Some(patient) => {
            // Read now rather than at each look: the record names the hub
            // this connection reached, and is what says which process to
            // watch. A hub that wrote none is judged by its connection alone.
            let hub = read_hub_record_at(run_dir)
                .ok()
                .flatten()
                .map(|hub| hub.process());
            let wait = CreateWait {
                ceiling: CREATE_CEILING,
                note_after: CREATE_NOTE_AFTER,
                unwatched_note_after: UNWATCHED_NOTE_AFTER,
                hub,
                look: &hub_worker,
                note: &|pid, watched| {
                    let doing = match patient {
                        Patient::Create { mux: true } => "start the agent under pairmux",
                        Patient::Create { mux: false } => "start the agent",
                        Patient::Shutdown => "stop its sessions",
                    };
                    if !watched {
                        eprintln!("{}", unwatched_note(doing, pid, CREATE_CEILING, run_dir));
                        return;
                    }
                    let hub =
                        pid.map_or_else(|| "the hub".to_owned(), |pid| format!("hub pid {pid}"));
                    eprintln!(
                        "alc: waiting for the hub to {doing} ({hub} is still running); \
                         this can take a while where starting a process is slow. What it is \
                         doing is logged in {}",
                        crate::remote::journal::path(run_dir).display()
                    );
                },
            };
            match patient {
                Patient::Create { .. } => wait.read(&mut reader)?,
                // A hub asked to stop that is gone has done what it was
                // asked, whether or not its answer got out first.
                Patient::Shutdown => wait
                    .read_unless_gone(&mut reader, "stopped")?
                    .unwrap_or_else(|| "{\"reply\":\"ok\"}".to_owned()),
            }
        }
    };
    let reply: CtlReply =
        serde_json::from_str(reply.trim()).context("the hub sent an answer alc cannot read")?;
    if let CtlReply::Error { message } = &reply {
        bail!("{message}");
    }
    Ok(reply)
}

/// How a create waits for its one-line answer: in `CREATE_LOOK` slices (the
/// stream's read timeout), going on while the connection is open and the
/// hub's process is alive, saying once after `note_after` what it is waiting
/// for, and giving up at `ceiling`.
struct CreateWait<'a> {
    ceiling: Duration,
    note_after: Duration,
    /// `note_after` for a wait with no process to watch (`watched`).
    unwatched_note_after: Duration,
    /// The hub's process, when its record names one.
    hub: Option<ProcessId>,
    /// Whether that process is still running (`hub_worker`).
    look: &'a dyn Fn(ProcessId) -> Worker,
    /// Told the hub's pid, if known, and whether its process is watched.
    note: &'a dyn Fn(Option<u32>, bool),
}

/// What a wait that watches no process says, once: what it waits for, that
/// it can take minutes where starting a process is slow and it cannot tell
/// a slow hub from a stuck one, and how to stop or look.
fn unwatched_note(doing: &str, pid: Option<u32>, ceiling: Duration, run_dir: &Path) -> String {
    let hub = pid.map_or_else(
        || "the hub".to_owned(),
        |pid| format!("the hub (pid {pid})"),
    );
    format!(
        "alc: waiting for {hub} to {doing}; alc cannot watch the hub's process (its record \
         names none it can check), so this waits up to {} minutes for an answer, which can take \
         that long where starting a process is slow. Ctrl-C stops waiting; what the hub is doing \
         is logged in {}, and `alc hub stop` then `alc hub start --foreground` shows it as it \
         happens",
        ceiling.as_secs() / 60,
        crate::remote::journal::path(run_dir).display()
    )
}

/// The requests whose answer is waited for as long as the hub is alive.
#[derive(Debug, Clone, Copy)]
enum Patient {
    Create { mux: bool },
    Shutdown,
}

impl CreateWait<'_> {
    fn read(&self, reader: &mut impl BufRead) -> Result<String> {
        match self.read_unless_gone(reader, "created the session")? {
            Some(line) => Ok(line),
            None => bail!(
                "the hub (pid {}) exited before the session was created; run \
                 `alc hub start --foreground` to see why",
                self.hub.map(|hub| hub.pid).unwrap_or_default()
            ),
        }
    }

    /// The answer, or `None` when the hub's process exited without giving
    /// one. `done` says what a stuck hub has not done yet.
    fn read_unless_gone(&self, reader: &mut impl BufRead, done: &str) -> Result<Option<String>> {
        let started = Instant::now();
        let mut line = Vec::new();
        // A record with a start time names a process whose life is watched;
        // anything less (no record, or an older hub's pid alone) is not.
        let watched = self.hub.is_some_and(|hub| hub.started.is_some());
        let waited = crate::wait::Patience {
            // A hub that wrote no record is judged by its connection alone.
            unproven: self.ceiling,
            ceiling: self.ceiling,
            note_after: if watched {
                self.note_after
            } else {
                self.unwatched_note_after
            },
            // Every try already waits one look, in the stream's read timeout.
            look: Duration::ZERO,
            poll: Duration::ZERO,
        }
        .wait(
            || loop {
                match reader.read_until(b'\n', &mut line) {
                    // A partial line is kept in `line` across a timed-out read,
                    // so a reply that arrives in pieces is put back together.
                    Ok(_) if line.ends_with(b"\n") => return Ok(Some(())),
                    Ok(_) => bail!("the hub closed the connection without answering"),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        return Ok(None);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        return Err(error)
                            .context("the hub closed the connection without answering");
                    }
                }
            },
            // Nothing yet: still worth waiting for only while the hub is.
            || self.hub.map_or(Worker::Unknown, self.look),
            || (self.note)(self.hub.map(|hub| hub.pid), watched),
        )?;
        match waited {
            Ok(()) => String::from_utf8(line)
                .map(Some)
                .context("the hub sent an answer alc cannot read"),
            Err(crate::wait::GaveUp::Gone) => Ok(None),
            Err(crate::wait::GaveUp::Stuck | crate::wait::GaveUp::Silent) => bail!(
                "the hub is still running but has not {done} after {}s; \
                 run `alc hub status`, or `alc hub stop` and retry",
                started.elapsed().as_secs()
            ),
        }
    }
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
    // A record left by a hub that died names a port nothing listens on; that
    // is refused at once rather than after Windows' SYN retries (`local_net`).
    crate::local_net::connect(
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

/// Reads one request off a connection, checking the secret before anything
/// else is looked at.
pub(crate) fn read_request<R: BufRead>(
    reader: &mut R,
    authenticate: impl FnOnce(&str) -> bool,
) -> Result<CtlRequest> {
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
    let presented = envelope
        .get("secret")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    // Check the current token after reading. A peer that connected before
    // rotation cannot hold the old secret open by delaying its first line.
    if !authenticate(presented) {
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
    use std::cell::Cell;
    use std::collections::VecDeque;

    /// A hub's side of a create, as the client's reads see it: each entry is
    /// either a timed-out read (the hub still working) or some bytes.
    struct Slow {
        steps: VecDeque<Option<&'static [u8]>>,
        /// How long each timed-out read takes, standing in for `CREATE_LOOK`.
        look: Duration,
    }

    impl Read for Slow {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.steps.pop_front() {
                None => Ok(0),
                Some(None) => {
                    std::thread::sleep(self.look);
                    Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
                }
                Some(Some(bytes)) => {
                    buf[..bytes.len()].copy_from_slice(bytes);
                    Ok(bytes.len())
                }
            }
        }
    }

    /// A hub record's process, with a start time the looks below ignore.
    fn hub(pid: u32) -> Option<ProcessId> {
        Some(ProcessId {
            pid,
            started: Some(1),
        })
    }

    fn worker(alive: bool) -> Worker {
        if alive { Worker::Alive } else { Worker::Gone }
    }

    fn slow(steps: impl IntoIterator<Item = Option<&'static [u8]>>) -> BufReader<Slow> {
        BufReader::new(Slow {
            steps: steps.into_iter().collect(),
            look: Duration::from_millis(5),
        })
    }

    /// The fixed ten seconds this replaced gave up on a `--mux` create while
    /// the hub was still starting processes. Many looks with nothing to read
    /// are fine while the hub is alive, and the person waiting is told why,
    /// once.
    #[test]
    fn a_create_waits_as_long_as_the_hub_is_alive_and_says_why_once() {
        let notes = Cell::new(0);
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_millis(20),
            unwatched_note_after: Duration::from_secs(60),
            hub: hub(4242),
            look: &|hub| worker(hub.pid == 4242),
            note: &|pid, _| {
                assert_eq!(pid, Some(4242));
                notes.set(notes.get() + 1);
            },
        };
        let mut steps = vec![None; 30];
        // A reply that arrives in pieces, with a wait in between.
        steps.push(Some(&b"{\"reply\":\"crea"[..]));
        steps.push(None);
        steps.push(Some(&b"ted\",\"id\":\"x\"}\n"[..]));
        let line = wait.read(&mut slow(steps)).unwrap();
        assert_eq!(line, "{\"reply\":\"created\",\"id\":\"x\"}\n");
        assert_eq!(notes.get(), 1);
    }

    #[test]
    fn a_quick_create_says_nothing() {
        let notes = Cell::new(0);
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            hub: hub(1),
            look: &|_| Worker::Alive,
            note: &|_, _| notes.set(notes.get() + 1),
        };
        let line = wait
            .read(&mut slow([None, Some(&b"{\"reply\":\"ok\"}\n"[..])]))
            .unwrap();
        assert_eq!(line, "{\"reply\":\"ok\"}\n");
        assert_eq!(notes.get(), 0);
    }

    #[test]
    fn a_hub_that_dies_while_creating_ends_the_wait_at_once() {
        let looks = Cell::new(0);
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            hub: hub(7),
            look: &|_| {
                looks.set(looks.get() + 1);
                worker(looks.get() < 3)
            },
            note: &|_, _| {},
        };
        let error = wait.read(&mut slow(vec![None; 100])).unwrap_err();
        assert!(error.to_string().contains("pid 7"), "{error}");
        assert!(error.to_string().contains("exited"), "{error}");
        assert_eq!(looks.get(), 3);
    }

    #[test]
    fn a_closed_connection_ends_the_wait_however_alive_the_hub_is() {
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            hub: hub(1),
            look: &|_| Worker::Alive,
            note: &|_, _| {},
        };
        let error = wait
            .read(&mut slow([None, Some(&b"{\"reply\""[..])]))
            .unwrap_err();
        assert!(error.to_string().contains("closed"), "{error}");
    }

    /// A wait with no process to watch - no readable record, or an older
    /// hub's pid without a start time - can only run to the ceiling, which
    /// is minutes. Within seconds it says so, once, with how to stop it and
    /// where to look; a watched hub keeps the existing note and its timing.
    #[test]
    fn a_wait_with_no_process_to_watch_says_so_early_and_once() {
        let older = ProcessId {
            pid: 77,
            started: None,
        };
        for hub in [None, Some(older)] {
            let notes = std::cell::RefCell::new(Vec::new());
            let wait = CreateWait {
                ceiling: Duration::from_millis(400),
                note_after: Duration::from_secs(60),
                unwatched_note_after: Duration::from_millis(20),
                hub,
                look: &|_| Worker::Unknown,
                note: &|pid, watched| notes.borrow_mut().push((pid, watched)),
            };
            let error = wait.read(&mut slow(vec![None; 10_000])).unwrap_err();
            assert!(error.to_string().contains("has not created"), "{error}");
            assert_eq!(*notes.borrow(), [(hub.map(|hub| hub.pid), false)]);
        }
        // Watched: the unwatched timing does not apply.
        let notes = Cell::new(0);
        let wait = CreateWait {
            ceiling: Duration::from_millis(200),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_millis(20),
            hub: hub(5),
            look: &|_| Worker::Alive,
            note: &|_, _| notes.set(notes.get() + 1),
        };
        wait.read(&mut slow(vec![None; 10_000])).unwrap_err();
        assert_eq!(notes.get(), 0);

        let text = unwatched_note("start the agent", None, CREATE_CEILING, Path::new("run"));
        assert!(
            text.starts_with("alc: waiting for the hub to start the agent"),
            "{text}"
        );
        for needed in [
            "5 minutes",
            "where starting a process is slow",
            "Ctrl-C",
            "`alc hub start --foreground`",
        ] {
            assert!(text.contains(needed), "{needed}: {text}");
        }
    }

    #[test]
    fn a_live_hub_that_never_answers_is_given_up_on_at_the_ceiling() {
        let wait = CreateWait {
            ceiling: Duration::from_millis(50),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            // No record: judged by the connection alone, until the ceiling.
            hub: None,
            look: &|_| unreachable!("no pid to ask about"),
            note: &|_, _| {},
        };
        let started = Instant::now();
        let error = wait.read(&mut slow(vec![None; 10_000])).unwrap_err();
        assert!(error.to_string().contains("has not created"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// `alc hub stop --drain` stops each `--mux` session's pairmux server, a
    /// process start apiece; the ten seconds it used to wait ran out while
    /// the hub was still doing that, and said the hub had closed the
    /// connection.
    #[test]
    fn a_drain_is_waited_for_while_the_hub_is_alive() {
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            hub: hub(9),
            look: &|_| Worker::Alive,
            note: &|_, _| {},
        };
        let mut steps = vec![None; 40];
        steps.push(Some(&b"{\"reply\":\"ok\"}\n"[..]));
        let line = wait.read_unless_gone(&mut slow(steps), "stopped").unwrap();
        assert_eq!(line.as_deref(), Some("{\"reply\":\"ok\"}\n"));
    }

    #[test]
    fn a_hub_that_exits_before_answering_a_stop_has_stopped() {
        let looks = Cell::new(0);
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            hub: hub(9),
            look: &|_| {
                looks.set(looks.get() + 1);
                worker(looks.get() < 4)
            },
            note: &|_, _| {},
        };
        let line = wait
            .read_unless_gone(&mut slow(vec![None; 100]), "stopped")
            .unwrap();
        assert_eq!(line, None);
        assert_eq!(looks.get(), 4);
    }

    #[test]
    fn this_process_is_alive_and_a_pid_nothing_holds_is_not() {
        assert!(process_alive(std::process::id()));
        // Past any pid either platform hands out.
        assert!(!process_alive(0x7fff_fff0));
    }

    /// A hub record whose pid the system has since given to another, live
    /// process - here this test's own pid with a start time it does not have
    /// - is a hub that is gone, not one to wait five minutes on.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_recycled_pid_is_not_taken_for_the_hub() {
        let own = ProcessId::current();
        let started = own.started.expect("this platform reads a start time");
        assert_eq!(hub_worker(own), Worker::Alive);
        let stranger = ProcessId {
            pid: own.pid,
            started: Some(started + 1),
        };
        assert_eq!(hub_worker(stranger), Worker::Gone);

        // Through the wait itself: the record names this process with the
        // wrong start time, and the create ends at the first look.
        let wait = CreateWait {
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            unwatched_note_after: Duration::from_secs(60),
            hub: Some(stranger),
            look: &hub_worker,
            note: &|_, _| {},
        };
        let started = Instant::now();
        let error = wait.read(&mut slow(vec![None; 10_000])).unwrap_err();
        assert!(error.to_string().contains("exited"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A record an older alc wrote names a pid alone. A live pid is not
    /// proof - it may be anyone's - so it reads as no evidence (the wait goes
    /// on by the connection, as it always did); a pid nothing holds is gone.
    #[test]
    fn an_older_record_without_a_start_time_is_never_certainly_alive() {
        let old = ProcessId {
            pid: std::process::id(),
            started: None,
        };
        assert_eq!(hub_worker(old), Worker::Unknown);
        let gone = ProcessId {
            pid: 0x7fff_fff0,
            started: None,
        };
        assert_eq!(hub_worker(gone), Worker::Gone);

        let record: HubRecord = serde_json::from_str(
            r#"{"pid":12,"port":1,"instance":"abcde","alc":"3.2.0","protocol":2}"#,
        )
        .unwrap();
        assert_eq!(record.process(), old_pid(12));
    }

    fn old_pid(pid: u32) -> ProcessId {
        ProcessId { pid, started: None }
    }

    /// The hub writes its start time; a reader gets it back.
    #[test]
    fn a_hub_record_carries_the_start_time() {
        let record: HubRecord = serde_json::from_str(
            r#"{"pid":12,"started":99,"port":1,"instance":"abcde","alc":"3.2.0","protocol":2}"#,
        )
        .unwrap();
        assert_eq!(
            record.process(),
            ProcessId {
                pid: 12,
                started: Some(99)
            }
        );
        let text = serde_json::to_string(&record).unwrap();
        assert!(text.contains("\"started\":99"), "{text}");
    }

    fn read_request(reader: &mut impl BufRead, secret: &str) -> Result<CtlRequest> {
        super::read_request(reader, |candidate| candidate == secret)
    }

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
        let error = read_request(&mut reader, "s").unwrap_err();
        assert!(error.to_string().contains("longer"), "{error}");
    }

    #[test]
    fn the_socket_lives_inside_the_owner_only_run_directory() {
        let temp = tempfile::tempdir().unwrap();
        let socket = socket_path(temp.path());
        assert!(socket.starts_with(temp.path().join("run")));
        assert_eq!(socket.file_name().unwrap(), "ctl.sock");
    }
}
