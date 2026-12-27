//! The hub: a process that owns sessions so they outlive the terminal that
//! started them, and so every one of them appears on a single page.
//!
//! `alc <agent> --share` becomes a thin client. It resolves the launch as it
//! always did, hands the resolved spec to the hub over the control socket,
//! and then attaches its own terminal to the session the hub created. Close
//! that terminal and the session keeps running; open the page and every
//! session is on it, whichever directory or agent it came from.
//!
//! # What travels with a create, and why
//!
//! The hub is long-lived and was started from whichever shell happened to
//! run the first `alc --share`. Spawning an agent into ITS directory with
//! ITS environment would mean a second session, started from a different
//! repository, quietly editing the first one's - so the client's working
//! directory and full environment travel with every request and are applied
//! to the child.
//!
//! The client's environment is layered ON the hub's rather than replacing it:
//! the hub is spawned with `Command::new` and no `env_clear`, and the pty's
//! base environment is this process's. That is fine for the child, whose
//! every meaningful variable is overridden by name - but it means anything
//! the hub itself resolves out of `std::env` while preparing a launch reads
//! the wrong shell's answer. What a launch needs from the user's environment
//! is therefore resolved client-side and carried: the agent's binary
//! override, the Codex `auth.json`, Claude Code's own `settings.json`, the
//! model and effort. Anything added later has to travel the same way.
//!
//! # What a hub crash leaves behind
//!
//! On unix a pty child is its own session leader, so `kill -9` on the hub
//! does not take the agents with it: they reparent to init and keep running,
//! still holding temporary files the hub would have cleaned up - including
//! the plaintext key file the Kimi builder writes. A record per session is
//! therefore written to disk at spawn and removed on a clean exit, and the
//! next hub to start reaps whatever the last one left.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::{Agent, ProviderKind, ReasoningEffort};
use crate::launch::{self, LaunchSpec};
use crate::remote::ctl::{
    self, CreateRequest, CtlReply, CtlRequest, CtlStream, HubRecord, WireSpec,
};
use crate::remote::pty::PtyCommand;
use crate::remote::screen::ModeScanner;
use crate::remote::server::{Registry, Server, ServerControl};
use crate::remote::session::{MuxHost, Session, SessionSpec};
use crate::remote::settings::{RemoteSettings, Secrets};
use crate::remote::wire::decode_binary;
use crate::remote::{id, mux};

/// How long a client waits for a hub it just started to publish itself.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an exited session's card stays on the page before it is reaped,
/// so a session that failed at launch can still be read.
const LINGER: Duration = Duration::from_secs(900);

/// How long a control connection has to present its request before the hub
/// gives up on it.
const ENVELOPE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a draining hub waits for its agents to end before it stops
/// their pairmux terminals itself. `alc hub stop` waits for its answer for as
/// long as the hub is alive (`ctl::request_at`): stopping each terminal is a
/// process start, which on a slow machine took the whole drain past the ten
/// seconds it once allowed.
const DRAIN_GRACE: Duration = Duration::from_secs(3);

pub(crate) struct Hub {
    config_dir: PathBuf,
    registry: Arc<Registry>,
    instance: String,
    port: u16,
    /// Serialises the part of a launch that touches shared state outside the
    /// hub's own memory.
    ///
    /// The hub serves each control connection on its own thread, and
    /// `launch::prepare` is where a session's bridge is started and its
    /// temporary files are written. Two Codex-backed creates arriving
    /// together would otherwise be reading and rotating the same
    /// `~/.codex/auth.json` from two threads with nothing between them.
    ///
    /// (The bridge no longer configures itself through this process's
    /// environment - it takes a `BridgeConfig` by value - so the lock is
    /// narrower than it once was, and the environment it used to guard is
    /// the reason the comment said `set_var`.)
    spawning: Mutex<()>,
    stop: AtomicBool,
    /// Shares credentials with the page and controls its host list.
    server: ServerControl,
}

impl Hub {
    /// Runs the hub in this process until it is told to stop.
    pub(crate) fn run(config_dir: &Path, bind_lan: bool) -> Result<u8> {
        require_spawn_scope()?;
        let settings = RemoteSettings::load(config_dir)?;
        // Even a foreground start must own this namespace before looking at
        // orphan records. The lock lives for the whole hub, not just startup.
        let dir = crate::remote::settings::ensure_run_dir(config_dir)?;
        // Take locks in the same order as the CLI. Keep rotation out until
        // the CLI can discover this hub and ask it to replace live tokens.
        let rotating = crate::remote::settings::lock_rotation(&dir)?;
        let owner_lock = dir.join("hub.owner.lock");
        let mut owner = crate::file_lock::FileLock::acquire_timeout(&owner_lock, Duration::ZERO)
            .context("a hub already owns this runtime; use `alc sessions` to find it")?;
        // Named in the lock by pid and start time (`crate::wait::ProcessId`),
        // as the bridge's owner lock is, so whoever reads it can tell this
        // hub from a later process given the same pid. Cleared when the lock
        // is dropped, at the end of this function.
        owner.record_holder();
        // A rotation with no running hub takes this lock too. Only read
        // the credentials after it has finished publishing them.
        let secrets = Secrets::load_or_create(config_dir)?;
        if probe(config_dir, &secrets).is_some() || ctl::connect(config_dir).is_ok() {
            bail!("a hub is already listening in this runtime; its sessions were left untouched");
        }
        let instance = id::generate(Agent::Claude)?
            .split('-')
            .next_back()
            .unwrap_or("00000")
            .to_owned();

        crate::remote::journal::open(&Secrets::run_dir(config_dir));
        crate::remote::journal::line(format!(
            "hub started: alc {} ({})",
            env!("CARGO_PKG_VERSION"),
            crate::runtime::scope().identity()
        ));

        reap_orphans(config_dir);
        // Before the first session of this hub exists, so every `--mux`
        // session directory in the runtime belongs to a hub that is gone.
        mux::reap_orphans(&Secrets::run_dir(config_dir));

        let server = Server::bind(config_dir, &settings, &secrets, bind_lan)?;
        let server_address = server.address();
        let port = server_address.port();
        let registry = server.registry();
        let control = server.control(config_dir);
        server.serve();

        let listener = ctl::listen(config_dir)?;
        #[cfg(not(unix))]
        let ctl_port = listener.local_addr()?.port();

        let own = crate::wait::ProcessId::current();
        let record = HubRecord {
            pid: own.pid,
            started: own.started,
            port,
            instance: instance.clone(),
            alc: env!("CARGO_PKG_VERSION").to_owned(),
            generation: generation_identity(),
            protocol: ctl::PROTOCOL,
            lan: server_address.ip().is_unspecified(),
            #[cfg(not(unix))]
            ctl_port,
        };
        crate::config::atomic_write(
            &ctl::hub_record_path(config_dir),
            serde_json::to_string(&record)?.as_bytes(),
            false,
        )?;
        drop(rotating);

        let hub = Arc::new(Self {
            config_dir: config_dir.to_owned(),
            registry,
            instance,
            port,
            spawning: Mutex::new(()),
            stop: AtomicBool::new(false),
            server: control,
        });

        let reaper = Arc::clone(&hub);
        thread::Builder::new()
            .name("alc-hub-reaper".to_owned())
            .spawn(move || reaper.reap_loop())
            .ok();

        for stream in listener.incoming() {
            if hub.stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let hub = Arc::clone(&hub);
            thread::Builder::new()
                .name("alc-hub-ctl".to_owned())
                .spawn(move || hub.serve_control(stream))
                .ok();
        }

        // The per-session records are deliberately NOT swept here. Some
        // sessions are still live at this point, and their records are the
        // only note of the temporary files they hold - including the Kimi
        // builder's plaintext key file. Each record is removed when its own
        // session is reaped, and whatever is left after a hub dies badly is
        // reaped by the next hub's `reap_orphans`, which is what the records
        // exist for.
        let _ = std::fs::remove_file(ctl::hub_record_path(config_dir));
        let _ = std::fs::remove_file(ctl::socket_path(config_dir));
        crate::remote::journal::line("hub stopped");
        Ok(0)
    }

    fn serve_control(&self, stream: CtlStream) {
        let Ok(peer) = stream.try_clone() else { return };
        // Until the envelope has been read and checked, whoever connected is
        // nobody in particular - on Windows the control channel is a loopback
        // port any local account can reach - so it gets a deadline as well as
        // the size cap `read_inbound` applies. Cleared straight after: an
        // attached terminal's relay reads this connection for as long as the
        // person stays attached.
        let _ = peer.set_read_timeout(Some(ENVELOPE_TIMEOUT));
        let mut reader = BufReader::new(stream);
        let inbound = ctl::read_request(&mut reader, |secret| {
            self.server.guard().accepts_ctl(secret)
        });
        let _ = peer.set_read_timeout(None);
        let request = match inbound {
            Ok(request) => request,
            Err(error) => {
                let _ = reply(
                    &peer,
                    &CtlReply::Error {
                        message: error.to_string(),
                    },
                );
                return;
            }
        };

        match request {
            CtlRequest::Hello => {
                let _ = reply(
                    &peer,
                    &CtlReply::Hello {
                        alc: env!("CARGO_PKG_VERSION").to_owned(),
                        instance: self.instance.clone(),
                        port: self.port,
                        pid: std::process::id(),
                        generation: generation_identity(),
                        protocol: ctl::PROTOCOL,
                        capabilities: vec![
                            crate::bridge_host::FORWARD_CAPABILITY.to_owned(),
                            ctl::REQUEST_METRICS_CAPABILITY.to_owned(),
                            ctl::LIVE_HOSTS_CAPABILITY.to_owned(),
                            ctl::ROTATE_TOKENS_CAPABILITY.to_owned(),
                        ],
                    },
                );
            }
            CtlRequest::Create(create) => match self.create(*create) {
                Ok(id) => {
                    let _ = reply(&peer, &CtlReply::Created { id });
                }
                Err(error) => {
                    crate::remote::journal::line(format!("create failed: {error:#}"));
                    let _ = reply(
                        &peer,
                        &CtlReply::Error {
                            message: format!("{error:#}"),
                        },
                    );
                }
            },
            CtlRequest::List => {
                let _ = reply(
                    &peer,
                    &CtlReply::Sessions {
                        sessions: self.registry.cards(),
                    },
                );
            }
            CtlRequest::Kill { id } => match self.registry.get(&id) {
                Some(session) => {
                    let _ = session.kill();
                    let _ = reply(&peer, &CtlReply::Ok);
                }
                None => {
                    let _ = reply(
                        &peer,
                        &CtlReply::Error {
                            message: format!("no session matches '{id}'"),
                        },
                    );
                }
            },
            CtlRequest::Rename { id, name } => {
                let outcome = id::validate_name(&name).and_then(|()| {
                    self.registry
                        .get(&id)
                        .map(|session| session.rename(name.clone()))
                        .context("no session matches that id")
                });
                let _ = match outcome {
                    Ok(()) => reply(&peer, &CtlReply::Ok),
                    Err(error) => reply(
                        &peer,
                        &CtlReply::Error {
                            message: error.to_string(),
                        },
                    ),
                };
            }
            CtlRequest::Attach {
                id,
                cols,
                rows,
                launched,
            } => {
                let Some(session) = self.registry.get(&id) else {
                    let _ = reply(
                        &peer,
                        &CtlReply::Error {
                            message: format!("no session matches '{id}'"),
                        },
                    );
                    return;
                };
                if cols > 0 && rows > 0 {
                    let _ = session.resize_from_terminal(cols, rows);
                }
                if reply(&peer, &CtlReply::Ok).is_err() {
                    return;
                }
                relay_terminal(&session, peer, reader, rows, launched);
            }
            CtlRequest::RotateTokens => {
                let answer = match self.server.guard().rotate(&self.config_dir) {
                    Ok(()) => CtlReply::Ok,
                    Err(error) => CtlReply::Error {
                        message: format!("{error:#}"),
                    },
                };
                let _ = reply(&peer, &answer);
            }
            CtlRequest::ReloadHosts => {
                let _ = match self.server.apply_hosts() {
                    Ok(()) => reply(&peer, &CtlReply::Ok),
                    Err(error) => reply(
                        &peer,
                        &CtlReply::Error {
                            message: format!("{error:#}"),
                        },
                    ),
                };
            }
            CtlRequest::HoldHost { host } => self.hold_host(&host, &peer, reader),
            CtlRequest::Resize { id, cols, rows } => {
                if let Some(session) = self.registry.get(&id) {
                    let _ = session.resize_from_terminal(cols, rows);
                }
                let _ = reply(&peer, &CtlReply::Ok);
            }
            CtlRequest::Shutdown { drain } => {
                let sessions = self.registry.sessions();
                let live = sessions
                    .iter()
                    .filter(|session| !session.has_exited())
                    .count();
                if live > 0 && !drain {
                    let _ = reply(
                        &peer,
                        &CtlReply::Error {
                            message: format!(
                                "{live} session(s) are still running; pass --drain to stop them too"
                            ),
                        },
                    );
                    return;
                }
                for session in &sessions {
                    let _ = session.kill();
                }
                // `kill` only asks, and for a `--mux` session it is the
                // session's watcher that stops the terminal once the agent
                // has gone. This process is about to exit and take that
                // watcher with it, so without this a drained `--mux` session
                // whose agent ignored the hangup would be left running with
                // nothing watching it. The agents get a moment to go the
                // polite way first, then the terminals are stopped here
                // whether or not they did.
                let deadline = Instant::now() + DRAIN_GRACE;
                while Instant::now() < deadline
                    && sessions.iter().any(|session| !session.has_exited())
                {
                    thread::sleep(Duration::from_millis(50));
                }
                for session in &sessions {
                    session.end_mux();
                }
                let _ = reply(&peer, &CtlReply::Ok);
                self.stop.store(true, Ordering::Relaxed);
                // Unblocks the accept loop, which is otherwise parked.
                let _ = ctl::connect(&self.config_dir);
            }
        }
    }

    /// Answers to `host` until this control connection closes.
    ///
    /// Exact names only: a tunnel knows the one hostname it is serving, and
    /// a wildcard held this way would let any name under it in for as long
    /// as the tunnel ran - wider than anything the user asked for by opening
    /// it. A wildcard stays a deliberate `alc remote allow-host`.
    fn hold_host(&self, host: &str, peer: &CtlStream, mut reader: BufReader<CtlStream>) {
        let _hold = match held_host_entry(host).and_then(|host| self.server.guard().hold_host(host))
        {
            Ok(hold) => hold,
            Err(error) => {
                let _ = reply(
                    peer,
                    &CtlReply::Error {
                        message: format!("{error:#}"),
                    },
                );
                return;
            }
        };
        if reply(peer, &CtlReply::Ok).is_ok() {
            // Nothing is expected on this connection; it is read only to
            // learn when it closes, however its owner ended.
            let mut sink = [0_u8; 256];
            loop {
                match reader.read(&mut sink) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
    }

    /// Spawns an agent on a client's behalf.
    fn create(&self, request: CreateRequest) -> Result<String> {
        let CreateRequest {
            alc,
            generation,
            protocol,
            spec,
            cwd,
            environ,
            name,
            cols,
            rows,
            scrollback_bytes,
            permission,
            mux: wants_mux,
            mux_vouch,
        } = request;
        validate_create_identity(crate::runtime::scope(), generation.as_deref(), protocol)?;
        // The release check still protects the explicitly selected legacy
        // namespace. Generation identity above is stronger: two builds bearing
        // the same version cannot accidentally share a launch contract.
        if alc != env!("CARGO_PKG_VERSION") {
            let named = if alc.is_empty() {
                "an alc too old to say which".to_owned()
            } else {
                format!("alc {alc}")
            };
            bail!(
                "this hub is alc {}, and the request came from {named}; run `alc hub stop` and \
                 retry so both halves are the same build",
                env!("CARGO_PKG_VERSION")
            );
        }

        let cwd = PathBuf::from(cwd);
        if !cwd.is_dir() {
            bail!("{} is not a directory on this machine", cwd.display());
        }

        let agent = spec.agent.parse::<Agent>()?;
        // The hub creates processes, so it refuses to create anything that
        // is not one of the agents alc knows - a compromised browser
        // token cannot reach this socket, but defence in depth is cheap here
        // and the alternative is an arbitrary-execution primitive.
        //
        // The escape hatch is read from the CLIENT's environment, not the
        // hub's: `ALC_<AGENT>_BIN` is something a person sets in the shell
        // they are launching from, and the hub was started by whichever
        // shell happened to share first.
        let program = PathBuf::from(&spec.program);
        let stem = program
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let known = Agent::ALL
            .iter()
            .any(|known| stem.starts_with(known.as_str()));
        let overridden = environ
            .iter()
            .any(|(name, value)| name == binary_override(agent) && !value.is_empty());
        if !known && !overridden {
            bail!(
                "'{stem}' is not one of the agents alc launches; set {} if that is deliberate",
                binary_override(agent)
            );
        }

        let spec = from_wire(spec, &environ)?;
        let id = id::generate(agent)?;

        // Held across `prepare`, not only across the spawn: the bridge it
        // may start configures itself through this process's environment,
        // which every other session the hub is starting shares.
        let prepared = {
            let _serialised = self
                .spawning
                .lock()
                .map_err(|_| anyhow::anyhow!("the hub's spawn lock was poisoned"))?;
            launch::prepare(spec, &self.config_dir, Some(&cwd))?
        };

        let record = OrphanRecord {
            id: id.clone(),
            cleanup: prepared.cleanup_paths(),
        };
        record.write(&self.config_dir).ok();

        // The agent is started here, not by `Session::start`, when it runs
        // in pairmux: the pty then hosts a `pairmux attach` client, and the
        // agent lives in a terminal on the other side of the server.
        //
        // `prepared.spec` is passed to `new` for the agent, including the
        // permission flag `permission::arm_at_launch` put at the front of
        // its argv. With `--bare --agent-hooks`, pairmux adds flags and
        // preserves the permission flag and Claude Code's `--settings` path.
        // Only the socket and terminal names reach the attach client.
        // Getting that backwards would arm the gate on pairmux and leave
        // the agent running in whatever mode it defaults to, while the card
        // reported the rung the user asked for at the highest confidence
        // alc has.
        //
        // Kept alongside `mux` because `Session::start` takes ownership of
        // it, and the failure path below still has to reach the server.
        let mut orphan: Option<(mux::Mux, PathBuf)> = None;
        let (command, mux) = match wants_mux {
            true => {
                // Every step below waits on a pairmux client, each bounded
                // (`mux::Step`); how long each took goes in the hub's log, so
                // a create that is slow - or never finishes - can be read
                // back afterwards step by step.
                let started = Instant::now();
                // The client's own check of the same file stands for this
                // one (`mux::find_vouched`); otherwise it is one process.
                let found = mux::find_vouched(mux_vouch.as_ref())
                    .inspect_err(|_| step_note(&id, "pairmux version", started))?;
                step_note(&id, "pairmux version", started);
                let session = mux::Mux::for_session(&id, &Secrets::run_dir(&self.config_dir))?;
                let launch = mux::Launch::agent(&prepared.program, &prepared.spec)?;
                // A program pairmux cannot start leaves nothing behind, but
                // any other failure may have left a server or the agent
                // running, so the session is stopped either way.
                let creating = Instant::now();
                let created = session
                    .create(&found, &launch, &cwd, cols, rows)
                    .inspect_err(|_| {
                        step_note(&id, "pairmux new", creating);
                        let _ = session.stop(&found.binary);
                    })?;
                step_note(&id, "pairmux new", creating);
                // The mirror is the one sizing client: this pty is how
                // whoever holds the size - a page's resize frame, or the
                // user's terminal taking it back - reaches pairmux. Its
                // environment is alc's own, not the launch's: the attach
                // client only needs to talk to a socket, and giving it the
                // provider key would put that key in a second process for no
                // reason at all.
                let command = session.mirror_command(&found.binary);
                orphan = Some((session.clone(), found.binary.clone()));
                let host = MuxHost {
                    mux: session,
                    binary: found.binary,
                    pid: created.pid,
                };
                (command, Some(host))
            }
            false => (PtyCommand::agent(&prepared.program, &prepared.spec), None),
        };

        // A failure from here on has to take the pairmux terminal with it.
        // The agent is already running at this point, with the launch's
        // credentials in its environment, and nothing else knows the socket:
        // the session that would have carried it never existed, so
        // `Session::kill` cannot reach it, `alc sessions` cannot list it,
        // and `reap_orphans` would delete the temporary config it is still
        // reading while the agent itself carried on.
        //
        // Under `--mux` it is also running held: nothing it prints is
        // processed until the mirror `Session::start` spawns attaches
        // (`--hold-output`), and the mirror is the only client that can
        // release it - nothing else knows the socket yet, and a terminal
        // attaching with `--ignore-size` would not. `Session::start` returns
        // only once that attach is confirmed, and stops the server itself
        // when it is refused; the stop below covers everything else that can
        // fail first, such as the mirror not spawning at all.
        let starting = Instant::now();
        let session = Session::start(
            SessionSpec {
                id: id.clone(),
                name,
                cols,
                rows,
                scrollback_bytes,
                permission,
            },
            command,
            prepared.spec,
            &cwd,
            prepared.guards,
            mux,
        )
        .inspect_err(|_| {
            if let Some(host) = &orphan {
                step_note(&id, "mirror attach", starting);
                let _ = host.0.stop(&host.1);
            }
        })?;
        if orphan.is_some() {
            step_note(&id, "mirror attach", starting);
        }
        self.registry.insert(session);
        Ok(id)
    }

    /// Removes exited sessions once their cards have had time to be read,
    /// and clears their on-disk records.
    fn reap_loop(self: Arc<Self>) {
        let mut exited: BTreeMap<String, Instant> = BTreeMap::new();
        while !self.stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(1));
            // Ids only: building every card here would read every session's
            // screen once a second for the life of the hub.
            for id in self.registry.exited_ids() {
                let since = exited.entry(id.clone()).or_insert_with(Instant::now);
                if since.elapsed() > LINGER {
                    self.registry.remove(&id);
                    OrphanRecord::clear(&self.config_dir, &id);
                    exited.remove(&id);
                }
            }
        }
    }
}

fn binary_override(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "ALC_CLAUDE_BIN",
        Agent::Codex => "ALC_CODEX_BIN",
        Agent::Opencode => "ALC_OPENCODE_BIN",
        Agent::Pi => "ALC_PI_BIN",
        Agent::Copilot => "ALC_COPILOT_BIN",
        Agent::Goose => "ALC_GOOSE_BIN",
        Agent::Qwen => "ALC_QWEN_BIN",
        Agent::Kimi => "ALC_KIMI_BIN",
        Agent::Agy => "ALC_AGY_BIN",
        Agent::Kilo => "ALC_KILO_BIN",
        Agent::Aider => "ALC_AIDER_BIN",
        Agent::Gemini => "ALC_GEMINI_BIN",
        Agent::Crush => "ALC_CRUSH_BIN",
        Agent::Openhands => "ALC_OPENHANDS_BIN",
        Agent::Vibe => "ALC_VIBE_BIN",
        Agent::Cline => "ALC_CLINE_BIN",
        Agent::Hermes => "ALC_HERMES_BIN",
        Agent::Grok => "ALC_GROK_BIN",
        Agent::Junie => "ALC_JUNIE_BIN",
    }
}

fn reply(stream: &CtlStream, body: &CtlReply) -> Result<()> {
    let mut stream = stream;
    let mut line = serde_json::to_string(body)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    Ok(())
}

/// What the hub keeps on disk so the next one can clean up after a crash.
#[derive(serde::Serialize, serde::Deserialize)]
struct OrphanRecord {
    id: String,
    cleanup: Vec<String>,
}

impl OrphanRecord {
    fn dir(config_dir: &Path) -> PathBuf {
        Secrets::run_dir(config_dir).join("sessions")
    }

    fn write(&self, config_dir: &Path) -> Result<()> {
        let dir = Self::dir(config_dir);
        crate::remote::settings::restricted_dir(&dir)?;
        crate::config::atomic_write(
            &dir.join(format!("{}.json", self.id)),
            serde_json::to_string(self)?.as_bytes(),
            true,
        )
    }

    fn clear(config_dir: &Path, id: &str) {
        let _ = std::fs::remove_file(Self::dir(config_dir).join(format!("{id}.json")));
    }
}

/// Removes files a previous hub was killed before it could clean up.
///
/// The Kimi builder writes the provider's key into a temporary config file
/// so the agent can read it; `SessionGuards` deletes it when the session
/// ends. A hub that is SIGKILLed never runs that, and the key would sit on
/// disk indefinitely.
fn reap_orphans(config_dir: &Path) {
    let dir = OrphanRecord::dir(config_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if let Ok(record) = serde_json::from_str::<OrphanRecord>(&text) {
            for path in record.cleanup {
                let _ = std::fs::remove_file(path);
            }
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// The client's ambient variables that the session keeps: the ones the
/// launch neither removes nor sets itself. The removed ones would go at the
/// end anyway, and must not look like the launch's own until then.
///
/// Windows has one variable for every spelling of a name, and the session's
/// variables are applied in the order of a map that tells the spellings
/// apart. An ambient `Openai_Base_Url` sorts after the launch's
/// `OPENAI_BASE_URL` and would be the value the agent sees, so there a name
/// the launch sets is dropped from the ambient ones in any spelling.
fn ambient<'a>(
    environ: &'a [(String, String)],
    launch_env: &'a [(String, String)],
    env_remove: &'a [String],
    windows: bool,
) -> impl Iterator<Item = &'a (String, String)> {
    let same = move |a: &str, b: &str| match windows {
        true => a.to_uppercase() == b.to_uppercase(),
        false => a == b,
    };
    environ.iter().filter(move |(name, _)| {
        !env_remove.iter().any(|removed| same(removed, name))
            && !(windows && launch_env.iter().any(|(own, _)| same(own, name)))
    })
}

/// Rebuilds a `LaunchSpec` on the hub side.
///
/// Destructured for the same reason [`to_wire`] is, and in the other
/// direction: a field added to `WireSpec` that nobody remembers to read here
/// would arrive on the socket and go nowhere. Between the two, a field can
/// only be lost by writing code that says so.
fn from_wire(spec: WireSpec, environ: &[(String, String)]) -> Result<LaunchSpec> {
    let WireSpec {
        program,
        args,
        env: launch_env,
        env_remove,
        provider_name,
        provider_kind,
        agent,
        bridge,
        forward,
        settings_plan,
        codex_auth_file,
        claude_settings_file,
        file_setup,
        model,
        effort,
        secret_values,
        secret_env,
    } = spec;

    // Parsed here rather than taken from the caller, so the agent this spec
    // launches and the agent named on the wire cannot be two values that
    // merely happen to agree - and so no field of `WireSpec` is bound to `_`
    // in a destructure whose whole purpose is that none can go unread.
    let agent: Agent = agent.parse()?;

    let mut env: BTreeMap<OsString, OsString> =
        ambient(environ, &launch_env, &env_remove, cfg!(windows))
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
            .collect();
    // The launch's own environment wins over the client's ambient one: the
    // builder put provider credentials there deliberately.
    for (name, value) in &launch_env {
        env.insert(OsString::from(name), OsString::from(value));
    }

    Ok(LaunchSpec {
        program: OsString::from(program),
        args: args.into_iter().map(OsString::from).collect(),
        env,
        env_remove: env_remove.into_iter().map(OsString::from).collect(),
        provider_name,
        provider_kind: provider_kind.parse().unwrap_or(ProviderKind::Custom),
        agent,
        // Carried, not dropped. `launch::prepare` starts the bridge from
        // this and hands the session a `SessionGuards` that stops it again,
        // so a shared Codex session gets the same adapter an unshared one
        // does instead of talking straight to the model vendor.
        bridge,
        forward,
        // Carried for the same reason, and a costlier one to get wrong: a
        // Claude Code launch whose settings document never arrived is a
        // session pointed straight back at Anthropic.
        settings_plan,
        codex_auth_file: codex_auth_file.map(PathBuf::from),
        claude_settings_file: claude_settings_file.map(PathBuf::from),
        file_setup,
        model,
        effort: effort
            .as_deref()
            .and_then(|effort| effort.parse::<ReasoningEffort>().ok()),
        secret_env: secret_env.into_iter().map(OsString::from).collect(),
        secret_values,
        kept_route: Vec::new(),
    })
}

/// Turns a resolved launch into something that survives a socket.
pub(crate) fn to_wire(spec: &LaunchSpec) -> Result<WireSpec> {
    fn text(value: &OsStr, what: &str) -> Result<String> {
        value.to_str().map(str::to_owned).with_context(|| {
            format!(
                "this launch has a {what} that is not valid UTF-8, which alc cannot hand to the hub"
            )
        })
    }

    // Destructured rather than read field by field, so adding a field to
    // `LaunchSpec` fails to compile here instead of quietly not crossing the
    // wire. `bridge` and `file_setup` were dropped exactly that way, and the
    // session that reached the user was an agent pointed at a model only the
    // missing bridge could serve.
    let LaunchSpec {
        program,
        args,
        env,
        env_remove,
        provider_name,
        provider_kind,
        agent,
        bridge,
        forward,
        settings_plan,
        codex_auth_file,
        claude_settings_file,
        file_setup,
        model,
        effort,
        secret_env,
        secret_values,
        // Which of `env`'s names an adapter set for the route. `run_spec`
        // has used it by now, and the hub has no use for it.
        kept_route: _,
    } = spec;

    Ok(WireSpec {
        program: text(program, "program path")?,
        args: args
            .iter()
            .map(|arg| text(arg, "argument"))
            .collect::<Result<_>>()?,
        env: env
            .iter()
            .map(|(name, value)| Ok((text(name, "variable name")?, text(value, "variable")?)))
            .collect::<Result<_>>()?,
        env_remove: env_remove
            .iter()
            .map(|name| text(name, "variable name"))
            .collect::<Result<_>>()?,
        provider_name: provider_name.clone(),
        provider_kind: provider_kind.to_string(),
        agent: agent.as_str().to_owned(),
        bridge: bridge.clone(),
        forward: forward.clone(),
        settings_plan: settings_plan.clone(),
        codex_auth_file: codex_auth_file
            .as_ref()
            .map(|path| text(path.as_os_str(), "Codex credential path"))
            .transpose()?,
        claude_settings_file: claude_settings_file
            .as_ref()
            .map(|path| text(path.as_os_str(), "Claude Code settings path"))
            .transpose()?,
        file_setup: file_setup.clone(),
        model: model.clone(),
        effort: effort.map(|effort| effort.to_string()),
        secret_values: secret_values.clone(),
        secret_env: secret_env
            .iter()
            .map(|name| text(name, "variable name"))
            .collect::<Result<_>>()?,
    })
}

/// A selector chooses an owner for management; it never changes the build
/// used to create a session. An older pinned executable keeps using itself.
pub(crate) fn require_spawn_scope() -> Result<()> {
    crate::runtime::require_own_generation()
}

pub(crate) fn generation_identity() -> Option<String> {
    match crate::runtime::scope() {
        crate::runtime::RuntimeScope::Legacy => None,
        scope => Some(scope.identity().to_owned()),
    }
}

fn validate_create_identity(
    scope: &crate::runtime::RuntimeScope,
    generation: Option<&str>,
    protocol: u32,
) -> Result<()> {
    match scope {
        crate::runtime::RuntimeScope::Legacy if generation.is_some() => {
            bail!("a generation launch cannot be created in the legacy hub")
        }
        crate::runtime::RuntimeScope::Legacy => Ok(()),
        scope if generation == Some(scope.identity()) && protocol == ctl::PROTOCOL => Ok(()),
        scope => bail!(
            "this hub owns runtime {scope} and protocol {}; the launch named a different runtime or protocol",
            ctl::PROTOCOL
        ),
    }
}

/// Returns a running hub, starting one only inside this build's namespace.
/// A process lock serialises starters, while `Hub::run` separately holds the
/// lifetime ownership lock before any orphan cleanup.
pub(crate) fn spawn_or_join(
    config_dir: &Path,
    secrets: &Secrets,
    bind_lan: bool,
) -> Result<HubRecord> {
    require_spawn_scope()?;
    crate::runtime::claim_namespace(config_dir)?;
    if let Some(record) = probe(config_dir, secrets) {
        return Ok(record);
    }
    let lock = Secrets::run_dir(config_dir).join("hub.start.lock");
    // The starter holding the lock copies alc into the runtime, starts the
    // hub and waits for it: several process starts, which on a slow machine
    // outlast any fixed wait. So this waits for as long as that starter is
    // alive (`crate::wait`).
    let _starting =
        crate::file_lock::FileLock::acquire_while_holder_lives(&lock, STARTUP_TIMEOUT, |holder| {
            let holder =
                holder.map_or_else(|| "another alc".to_owned(), |pid| format!("pid {pid}"));
            eprintln!(
                "alc: waiting for {holder}, which is starting the hub; this can take a while \
                 where starting a process is slow"
            );
        })?;
    // Another starter may have published while this one waited for the lock.
    if let Some(record) = probe(config_dir, secrets) {
        return Ok(record);
    }
    let mut hub = start_detached(config_dir, bind_lan)?;
    let (up, joined) = await_hub(
        crate::wait::Patience::new(STARTUP_TIMEOUT, Duration::from_millis(100)),
        hub.id(),
        &Secrets::run_dir(config_dir).join("hub.owner.lock"),
        || probe(config_dir, secrets),
        || crate::wait::Worker::child(&mut hub),
        |pid| {
            eprintln!(
                "alc: waiting for the hub (pid {pid}) to come up; this can take a while where \
                 starting a process is slow"
            );
        },
    )?;
    let runtime = crate::runtime::scope();
    match up {
        Ok(record) => Ok(record),
        Err(crate::wait::GaveUp::Gone) => match joined {
            Some(pid) => bail!(
                "the hub another alc was starting (pid {pid}) exited before it came up; run \
                 `alc hub start --foreground --runtime {runtime}` to see why"
            ),
            None => bail!(
                "the hub exited as it started; run `alc hub start --foreground --runtime \
                 {runtime}` to see why"
            ),
        },
        Err(_) => bail!(
            "the hub did not come up; run `alc hub start --foreground --runtime {runtime}` to \
             see why"
        ),
    }
}

/// Waits for a hub to publish its record (`probe`), first behind the hub
/// this starter spawned (`child`, pid `spawned`).
///
/// That hub exits at once when another hub already owns the runtime
/// (`owner_lock`) - `alc hub start --foreground` still starting in another
/// terminal, which takes no start lock - and the record is then that hub's
/// to publish. So when the spawned hub is gone and the owner lock names a
/// holder that is alive (pid *and* start time, which `Hub::run` records as
/// it takes the lock), the wait goes on behind that process, under the same
/// patience; only with no live holder is the start over. Returns the pid of
/// the holder joined, if one was.
fn await_hub<T>(
    patience: crate::wait::Patience,
    spawned: u32,
    owner_lock: &Path,
    mut probe: impl FnMut() -> Option<T>,
    mut child: impl FnMut() -> crate::wait::Worker,
    mut note: impl FnMut(u32),
) -> Result<(Result<T, crate::wait::GaveUp>, Option<u32>)> {
    let joined = std::cell::Cell::new(None::<u32>);
    let up = patience.wait(
        || Ok(probe()),
        || match child() {
            crate::wait::Worker::Gone => {
                match crate::file_lock::holder_of(owner_lock).map(|holder| (holder, holder.look()))
                {
                    Some((holder, crate::wait::Worker::Alive)) => {
                        joined.set(Some(holder.pid));
                        crate::wait::Worker::Alive
                    }
                    _ => crate::wait::Worker::Gone,
                }
            }
            worker => worker,
        },
        || note(joined.get().unwrap_or(spawned)),
    )?;
    Ok((up, joined.get()))
}

/// Asks whatever is listening whether it is a hub, and whether it is the one
/// this record describes. A stale `hub.json` from a crashed hub answers
/// nothing, and a different program on the port answers wrongly.
///
/// The version comes from the live reply rather than the record, because the
/// record was written when that hub started and `alc update` replaces the
/// binary underneath it without stopping it.
fn probe(config_dir: &Path, secrets: &Secrets) -> Option<HubRecord> {
    let record = ctl::read_hub_record(config_dir).ok().flatten()?;
    match ctl::request(config_dir, &secrets.ctl, &CtlRequest::Hello) {
        Ok(CtlReply::Hello {
            alc,
            instance,
            port,
            generation,
            protocol,
            capabilities,
            ..
        }) if instance == record.instance
            && hello_matches_scope(
                crate::runtime::scope(),
                generation.as_deref(),
                protocol,
                &capabilities,
            ) =>
        {
            Some(HubRecord {
                port,
                alc,
                generation,
                protocol,
                ..record
            })
        }
        _ => None,
    }
}

/// A hostname a tunnel may hold: one exact DNS name, no port, no wildcard.
pub(crate) fn held_host_entry(host: &str) -> Result<String> {
    let host = crate::remote::settings::normalize_host_entry(host)?;
    let valid = host.contains('.')
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if !valid {
        bail!("'{host}' is not a single hostname a tunnel can hold");
    }
    Ok(host)
}

pub(crate) fn hello_matches_scope(
    scope: &crate::runtime::RuntimeScope,
    generation: Option<&str>,
    protocol: u32,
    capabilities: &[String],
) -> bool {
    match scope {
        crate::runtime::RuntimeScope::Legacy => generation.is_none(),
        scope => {
            generation == Some(scope.identity())
                && protocol == ctl::PROTOCOL
                && capabilities
                    .iter()
                    .any(|value| value == ctl::REQUEST_METRICS_CAPABILITY)
                && capabilities
                    .iter()
                    .any(|value| value == crate::bridge_host::FORWARD_CAPABILITY)
        }
    }
}

/// Why a hub already running some other version of alc cannot carry this
/// launch, if it cannot.
///
/// The session is launched by the hub's binary, from a request this one
/// serialised, and the two only agree about that request while they are the
/// same build. The cost of getting it wrong is not a parse error: a
/// `WireSpec` field the older hub has never heard of is dropped in silence by
/// serde, which is exactly how a shared `alc --codex claude` came to run with
/// no bridge - so an upgrade that left yesterday's hub listening would have
/// gone on reproducing the bug it fixed.
///
/// Scoped to launches that actually carry something a version apart can lose.
/// A plain `alc --openrouter opencode --share` is fully described by fields
/// every version has had, and refusing it would turn a patch release into an
/// outage for sessions it serves perfectly well.
///
/// Pure and parameterised so the four cases are asserted rather than assumed.
pub(crate) fn hub_cannot_carry(hub_alc: &str, hub_pid: u32, spec: &LaunchSpec) -> Option<String> {
    let ours = env!("CARGO_PKG_VERSION");
    if hub_alc == ours {
        return None;
    }
    if spec.bridge.is_none()
        && spec.forward.is_none()
        && spec.settings_plan.is_none()
        && spec.file_setup.is_empty()
    {
        return None;
    }
    Some(format!(
        "this session needs alc's own wiring for the agent (the translation bridge to the Codex \
         login or a provider's API, or Claude Code's settings), and the hub that would run it is alc \
         {hub_alc} (pid {hub_pid}) while this is alc {ours}; an older hub drops what it does not \
         recognise and would launch the agent with no bridge behind it. Run `alc hub stop` and \
         retry, or `--no-share` to run this one outside the hub"
    ))
}

/// Starts a hub that outlives this process.
fn start_detached(config_dir: &Path, bind_lan: bool) -> Result<std::process::Child> {
    let alc = crate::runtime::materialize_exe(config_dir)?;
    let mut command = Command::new(alc);
    command
        .arg("--config-dir")
        .arg(config_dir)
        .args(["--runtime", crate::runtime::scope().identity()])
        .args(["hub", "start", "--foreground"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if bind_lan {
        command.arg("--bind-lan");
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so the terminal's Ctrl-C and the shell's
        // SIGHUP on exit do not reach it - which is the whole point of a
        // session that outlives the terminal.
        command.process_group(0);
        // And nothing of its starter's beyond the three streams above: a hub
        // runs for days, and would hold whatever else it was handed that long.
        crate::detach::inherit_only_std(&mut command);
    }
    // Not a plain `spawn` on Windows: see `win::spawn_detached` for the two
    // ways one goes wrong there, one of which kept remote control off the
    // platform entirely.
    #[cfg(windows)]
    return crate::remote::win::spawn_detached(&mut command).context("failed to start the hub");
    #[cfg(not(windows))]
    command.spawn().context("failed to start the hub")
}

/// One line in the hub's log for one step of a `--mux` create.
fn step_note(id: &str, step: &str, since: Instant) {
    crate::remote::journal::line(format!(
        "create {id} --mux: {step} {:.2}s",
        since.elapsed().as_secs_f64()
    ));
}

/// Runs one attached terminal: the session's output out, the terminal's
/// keystrokes in, until either end goes away.
///
/// The attached terminal is a viewer like any browser, so it goes
/// through the same fan-out - which is what keeps a lagging phone from
/// ever slowing the local terminal down, and vice versa.
fn relay_terminal(
    session: &Arc<Session>,
    peer: CtlStream,
    mut reader: BufReader<CtlStream>,
    rows: u16,
    launched: bool,
) {
    let crate::remote::fanout::Subscription { rx: feed, handle } = session.subscribe();
    let viewer = handle.id();
    // A session whose agent has already ended sent its one `Close` before
    // this terminal subscribed, and nothing else would ever end the relay:
    // the terminal would sit there until the detach keys, which then report
    // a session still running and lose the exit code. So it is told here,
    // after the screen below. Race-free because the session records its exit
    // before it broadcasts `Close`, and both go through locks this
    // subscription has just taken: either the subscription was listed in time
    // to get that `Close`, or the exit is already visible here. Closing twice
    // is harmless.
    if session.has_exited() {
        handle.close();
    }

    // The terminal that launched the session gets the agent's own bytes from
    // the first one, so it looks as it would have without `--share`: an agent
    // that does not clear the screen draws below the lines alc has just
    // printed, the page's link among them. A snapshot starts from the
    // top-left corner and was drawn over them. The bytes also carry a
    // question the agent asked before this terminal arrived, such as where
    // the cursor is, which a snapshot does not and nobody then answered.
    //
    // A terminal joining an existing session needs the screen, not the
    // backlog - the same snapshot a browser gets, on a screen made ready for
    // it. For a session that has ended it is the agent's last screen, which
    // is all of its output a terminal arriving now can see.
    let mut out = Shown::on(peer);
    let from_start = launched.then(|| session.output_from_start()).flatten();
    let (drawn, opening) = match from_start {
        Some(opening) => opening,
        None => {
            let (seq, screen) = session.terminal_screen();
            (seq, [make_room(rows).into_bytes(), screen].concat())
        }
    };
    if out.write_all(&opening).is_err() {
        session.unsubscribe(viewer);
        return;
    }
    let _ = out.flush();

    let input = Arc::clone(session);
    let lagging = Arc::clone(&handle);
    let pump = thread::Builder::new()
        .name("alc-hub-attach-in".to_owned())
        .spawn(move || {
            let mut buffer = [0_u8; 4096];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    // An agent that can no longer take input is ending;
                    // the relay hears so from the session and ends this
                    // viewer then, after its last output.
                    Ok(read) => {
                        let _ = input.input(&buffer[..read]);
                    }
                }
            }
            // The terminal stopped sending, which is what detaching looks
            // like from here: `alc attach` shuts its end down on the
            // detach keys. Told through the viewer's own queue, which is
            // all the relay sleeps on; once the relay has already ended
            // this is a no-op.
            handle.close();
            // A detached terminal is still blocked reading this
            // connection, and dropping one handle to it closes nothing
            // while another is open - measured on Windows, where the
            // detach keys did nothing at all until the agent next drew.
            // Only the sending half: see the note after the relay.
            let _ = reader.get_ref().shutdown(std::net::Shutdown::Write);
        });

    let repair = |shown: &ModeScanner| {
        lagging.take_lagging().then(|| {
            let (seq, screen) = session.terminal_screen();
            let room = make_room(rows.max(session.terminal_rows()));
            let ready = shown.undo() + &room;
            (seq, [ready.into_bytes(), screen].concat())
        })
    };
    relay_frames(&feed, &mut out, drawn, repair);
    // Nothing reads the queue from here on, so a `close` still to come
    // from the pump finds it gone rather than full.
    drop(feed);

    session.unsubscribe(viewer);
    // The session is over for this terminal. Shut down rather than only
    // dropped, for the same reason as above: the pump still holds a
    // handle, so a drop alone would leave the terminal waiting for a key
    // press before it got its shell back.
    //
    // The sending half only, which the terminal reads as the end of the
    // stream once it has everything before it. Shutting both halves on a
    // Windows loopback connection that still has unread data resets it,
    // and the terminal lost the agent's last output - measured, 0 of 4000
    // bytes arriving. The pump reads on until the terminal closes its
    // end, which is what the join below waits for.
    let _ = out.to.shutdown(std::net::Shutdown::Write);
    drop(out);
    if let Ok(handle) = pump {
        let _ = handle.join();
    }
}

/// An attached terminal's connection, and the modes it has been told to be
/// in: what has to be undone before a new screen can start from nothing.
struct Shown<W> {
    to: W,
    modes: ModeScanner,
}

impl<W: Write> Shown<W> {
    fn on(to: W) -> Self {
        let modes = ModeScanner::new();
        Self { to, modes }
    }

    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.modes.feed(bytes);
        self.to.write_all(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// Scrolls whatever a terminal of `rows` rows shows into its scrollback and
/// leaves the cursor at the top-left of an empty screen, where a snapshot
/// starts. Line feeds from the last row, wherever that is, rather than an
/// erase alone, which several terminals do not keep the text of. The erase is
/// for a terminal that has grown since it last said its size.
fn make_room(rows: u16) -> String {
    let feeds = "\r\n".repeat(usize::from(rows));
    format!("\x1b[m\x1b[999;1H{feeds}\x1b[H\x1b[J")
}

/// Writes one attached terminal's queue to it until the queue says the
/// terminal is done with, and returns how many times it woke.
///
/// It sleeps on the queue alone, with no clock behind it: an attached
/// terminal on a quiet session costs nothing at all. Everything that ends
/// the relay arrives on that queue as `Close` - the session ending, after its
/// last output, and the terminal detaching, from the thread reading its
/// keystrokes - and the fanout keeps a slot free for `Close`, so it is heard
/// even by a terminal that had fallen a whole queue behind. A hub told to
/// stop ends its sessions, which is the first of those.
///
/// `drawn` is the sequence the terminal already shows, and a frame at or
/// below it is one that was queued before the opening screen was taken: drawn
/// again, it would be on the terminal twice. `repair` answers with a screen
/// and its sequence when output was dropped because the queue was full, as a
/// slow connection's can be; the fanout sees to it that a frame follows to
/// ask it.
fn relay_frames<W: Write>(
    feed: &crate::remote::fanout::Feed,
    out: &mut Shown<W>,
    mut drawn: u64,
    repair: impl Fn(&ModeScanner) -> Option<(u64, Vec<u8>)>,
) -> u64 {
    let mut wakes = 0_u64;
    while let Ok(frame) = feed.recv() {
        wakes += 1;
        if let Some((seq, screen)) = repair(&out.modes) {
            drawn = seq;
            if out.write_all(&screen).is_err() {
                break;
            }
        }
        let written = match &*frame {
            crate::remote::fanout::Frame::Binary(bytes) => match decode_binary(bytes) {
                // A terminal wants the bytes, not the sequence number a
                // browser uses to resynchronise.
                Some((seq, output)) if seq > drawn => out.write_all(output),
                _ => Ok(()),
            },
            crate::remote::fanout::Frame::Text(_) | crate::remote::fanout::Frame::Nudge => Ok(()),
            crate::remote::fanout::Frame::Close => break,
        };
        if written.is_err() || out.flush().is_err() {
            break;
        }
    }
    wakes
}

/// Attaches this terminal to a session the hub owns.
///
/// After the request is accepted the connection stops being line-delimited
/// JSON and becomes a raw byte relay in both directions - the same bytes the
/// pty produces and consumes, so nothing has to be re-encoded.
pub(crate) fn attach_stream_at(
    run_dir: &Path,
    secret: &str,
    id: &str,
    cols: u16,
    rows: u16,
    launched: bool,
) -> Result<CtlStream> {
    let mut stream = ctl::connect_at(run_dir)?;
    let envelope = serde_json::json!({
        "secret": secret,
        "request": {
            "op": "attach", "id": id, "cols": cols, "rows": rows, "launched": launched,
        },
    });
    let mut line = serde_json::to_string(&envelope)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let answer = read_reply_line(&mut stream)?;
    match serde_json::from_str::<CtlReply>(answer.trim()) {
        Ok(CtlReply::Ok) => Ok(stream),
        Ok(CtlReply::Error { message }) => bail!("{message}"),
        _ => bail!("the hub answered an attach with something else"),
    }
}

/// Reads the hub's one-line reply to an attach, and not a byte past it.
///
/// The hub sends the screen straight after that line, and a buffered reader
/// takes whatever has already arrived - measured on Windows, where the two
/// reach the socket together and the snapshot was read into a buffer that
/// was then thrown away, so every reattached terminal started blank. A reply
/// is a few dozen bytes, so reading them one at a time costs nothing.
fn read_reply_line<R: Read>(stream: &mut R) -> Result<String> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.push(byte[0]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("the hub closed the attach without answering"),
        }
    }
    String::from_utf8(line).context("the hub answered an attach with something alc cannot read")
}

/// Copies bytes from a reader to a writer until either end closes. Used for
/// both directions of an attached terminal.
pub(crate) fn relay<R: Read, W: Write>(mut from: R, mut to: W) {
    let mut buffer = [0_u8; 8192];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if to.write_all(&buffer[..read]).is_err() || to.flush().is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_start_sweeps_abandoned_rotation_before_reading_credentials() {
        let _lock = crate::remote::settings::tests::lock();
        let temp = tempfile::tempdir().unwrap();
        let dir = crate::remote::settings::ensure_run_dir(temp.path()).unwrap();
        let stale = dir.join(".rotate-aB12cD");
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join("ctl.old"), "old").unwrap();
        // Stop startup before binding a socket or creating a session.
        std::fs::create_dir(dir.join("ctl.token")).unwrap();
        let error = Hub::run(temp.path(), false).unwrap_err();
        assert!(error.to_string().contains("ctl.token"), "{error:#}");
        assert!(!stale.exists());
    }

    mod relay {
        use super::*;
        use crate::remote::fanout::{Fanout, Frame, QUEUE_DEPTH};
        use crate::remote::wire::{OP_OUTPUT, encode_binary};

        /// Runs `relay_frames` on its own thread, as the hub does, and hands
        /// back what it wrote and how often it woke once it ends.
        fn relaying(
            feed: crate::remote::fanout::Feed,
        ) -> std::sync::mpsc::Receiver<(Vec<u8>, u64, Instant)> {
            let (done, finished) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let mut out = Shown::on(Vec::new());
                let wakes = relay_frames(&feed, &mut out, 0, |_| None);
                let _ = done.send((out.to, wakes, Instant::now()));
            });
            finished
        }

        fn output(fanout: &Fanout, seq: u64, bytes: &[u8]) {
            fanout.broadcast(Frame::Binary(encode_binary(OP_OUTPUT, seq, bytes)));
        }

        /// The cost this exists to remove: the relay used to look up from a
        /// quiet session four times a second per attached terminal. Idle now,
        /// it does not wake at all, and a detach still ends it at once.
        #[test]
        fn an_idle_attached_terminal_wakes_for_nothing_and_a_detach_ends_it_at_once() {
            let fanout = Fanout::new();
            let subscription = fanout.subscribe();
            let handle = Arc::clone(&subscription.handle);
            let finished = relaying(subscription.rx);
            output(&fanout, 1, b"hello");
            thread::sleep(Duration::from_secs(3));
            assert!(finished.try_recv().is_err(), "the relay ended by itself");

            // What the thread reading the terminal does when it stops sending.
            let detached = Instant::now();
            handle.close();
            let (out, wakes, ended) = finished.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(ended.duration_since(detached) < Duration::from_millis(500));
            assert_eq!(out, b"hello");
            // One for the output, one for the detach; none in three idle
            // seconds (the 250 ms tick made twelve).
            assert_eq!(wakes, 2);
        }

        /// A session that ends is noticed after its last output, even by a
        /// terminal that had fallen a whole queue behind: the end used to be
        /// dropped with the rest of a full queue and found by the tick.
        #[test]
        fn a_session_that_ends_reaches_a_terminal_that_fell_behind() {
            let fanout = Fanout::new();
            let subscription = fanout.subscribe();
            for seq in 1..=(QUEUE_DEPTH as u64 + 20) {
                output(&fanout, seq, b"x");
            }
            fanout.broadcast(Frame::Close);
            let finished = relaying(subscription.rx);
            let (out, _, _) = finished.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(out.len(), QUEUE_DEPTH);
        }

        /// The session's end is still heard after its output on a live
        /// relay, without any detach.
        #[test]
        fn a_session_that_ends_ends_the_relay_after_its_last_output() {
            let fanout = Fanout::new();
            let subscription = fanout.subscribe();
            let finished = relaying(subscription.rx);
            thread::sleep(Duration::from_millis(300));
            output(&fanout, 1, b"bye");
            let ended_at = Instant::now();
            fanout.broadcast(Frame::Close);
            let (out, wakes, ended) = finished.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(out, b"bye");
            assert_eq!(wakes, 2);
            assert!(ended.duration_since(ended_at) < Duration::from_millis(500));
        }

        /// A connected pair of control streams of the kind the hub serves
        /// attached terminals on: a loopback TCP connection on Windows, a
        /// Unix socket pair elsewhere. The first is the terminal's end.
        #[cfg(windows)]
        fn ctl_pair() -> (CtlStream, CtlStream) {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (served, _) = listener.accept().unwrap();
            (client, served)
        }
        #[cfg(not(windows))]
        fn ctl_pair() -> (CtlStream, CtlStream) {
            CtlStream::pair().unwrap()
        }

        /// A real session running `script` in the platform's shell.
        fn session_running(script: &str) -> Arc<Session> {
            use std::ffi::OsString;
            let mut spec = LaunchSpec::for_test();
            #[cfg(windows)]
            let program = {
                spec.args = ["/d", "/c", script].iter().map(OsString::from).collect();
                PathBuf::from(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()))
            };
            #[cfg(not(windows))]
            let program = {
                spec.args = ["-c", script].iter().map(OsString::from).collect();
                PathBuf::from("/bin/sh")
            };
            Session::start(
                SessionSpec {
                    id: "claude-RELAYTEST1".to_owned(),
                    name: "claude@relay".to_owned(),
                    cols: 80,
                    rows: 24,
                    scrollback_bytes: 64 * 1024,
                    permission: crate::remote::permission::PermState::unknown(),
                },
                PtyCommand::agent(&program, &spec),
                spec,
                &std::env::temp_dir(),
                crate::launch::SessionGuards::none(),
                None,
            )
            .unwrap()
        }

        /// Puts a terminal on `session` the way the hub does, and hands back
        /// the terminal's end of the connection.
        fn relay_to(session: &Arc<Session>) -> (CtlStream, thread::JoinHandle<()>) {
            relay_as(session, false)
        }

        /// `launched`: as the terminal that started the session.
        fn relay_as(session: &Arc<Session>, launched: bool) -> (CtlStream, thread::JoinHandle<()>) {
            let (client, served) = ctl_pair();
            let reader = BufReader::new(served.try_clone().unwrap());
            let relayed = Arc::clone(session);
            let relay =
                thread::spawn(move || relay_terminal(&relayed, served, reader, 24, launched));
            // Generous: a process start can take seconds on a loaded machine.
            client
                .set_read_timeout(Some(Duration::from_secs(60)))
                .unwrap();
            (client, relay)
        }

        /// A real session behind a real control connection, as the hub runs
        /// an attached terminal: the agent prints `READY` and then waits
        /// until it is stopped.
        fn attached() -> (Arc<Session>, CtlStream, thread::JoinHandle<()>) {
            #[cfg(windows)]
            let script = "echo READY& ping -n 120 127.0.0.1 >nul";
            #[cfg(not(windows))]
            let script = "echo READY; sleep 120";
            let session = session_running(script);
            let (client, relay) = relay_to(&session);
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !String::from_utf8_lossy(&seen).contains("READY") {
                let read = (&client).read(&mut chunk).unwrap();
                assert!(read > 0, "the relay ended before the agent spoke");
                seen.extend_from_slice(&chunk[..read]);
            }
            (session, client, relay)
        }

        /// Reads until the relay ends the stream: everything it sent, and
        /// whether it ended (`false`: the read timed out with it still open).
        fn read_to_end(client: &CtlStream) -> (Vec<u8>, bool) {
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                match (&*client).read(&mut chunk) {
                    Ok(0) => return (seen, true),
                    Ok(read) => seen.extend_from_slice(&chunk[..read]),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        return (seen, false);
                    }
                    Err(_) => return (seen, true),
                }
            }
        }

        /// Reads until the relay ends the stream; how long that took.
        fn until_closed(client: &CtlStream, from: Instant) -> Duration {
            let _ = read_to_end(client);
            from.elapsed()
        }

        /// A terminal put on a session whose agent has already exited - `alc
        /// <agent> --share` with an agent that fails at once, or `alc attach`
        /// on a session still listed after its end - gets the agent's last
        /// screen and then its shell back, and the session holds the exit code
        /// `alc attach` hands back once the stream ends. The session's one
        /// `Close` went out before this terminal subscribed, so nothing on its
        /// queue would ever end it: this hung until the detach keys, which
        /// then reported a session still running and lost the exit code.
        #[test]
        fn a_terminal_put_on_a_session_that_already_ended_gets_its_output_and_is_let_go() {
            #[cfg(windows)]
            let script = "echo BYE-FROM-AGENT& exit /b 3";
            #[cfg(not(windows))]
            let script = "echo BYE-FROM-AGENT; exit 3";
            let session = session_running(script);
            let deadline = Instant::now() + Duration::from_secs(60);
            while !session.has_exited() {
                assert!(Instant::now() < deadline, "the stand-in agent never ended");
                thread::sleep(Duration::from_millis(20));
            }

            let attached = Instant::now();
            let (client, relay) = relay_to(&session);
            client
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            let (seen, ended) = read_to_end(&client);
            let took = attached.elapsed();
            drop(client);
            assert!(ended, "the relay left the terminal waiting for {took:?}");
            relay.join().unwrap();
            assert!(took < Duration::from_secs(10), "took {took:?}");
            assert!(
                String::from_utf8_lossy(&seen).contains("BYE-FROM-AGENT"),
                "the agent's output was not shown: {:?}",
                String::from_utf8_lossy(&seen)
            );
            // What `remote::attach` reads back once the stream ends.
            let exit = session.card().exit.expect("no exit recorded");
            assert_eq!(crate::remote::exit_code(&exit), 3);
        }

        /// What an 80x24 terminal shows: its rows, and where the cursor is.
        #[cfg(not(windows))]
        fn shown(vt: &avt::Vt) -> (Vec<String>, (usize, usize)) {
            let cursor = vt.cursor();
            (vt.text(), (cursor.col, cursor.row))
        }

        /// The terminal that launches a session has just been given its
        /// link, and the agent's output follows under it exactly as the
        /// agent wrote it. It used to be sent a screen, which starts from the
        /// top-left corner: whatever did not clear the screen itself was
        /// drawn over the link, and a question the agent had asked before
        /// the terminal arrived was gone.
        #[cfg(not(windows))]
        #[test]
        fn the_terminal_that_launched_a_session_keeps_what_alc_printed() {
            let said = "\x1b[6nWelcome\x1b[1m to the\x1b[m agent\r\n";
            let session =
                session_running("printf '\\033[6nWelcome\\033[1m to the\\033[m agent\\n'; exit 3");
            let deadline = Instant::now() + Duration::from_secs(60);
            while !session.has_exited() {
                assert!(Instant::now() < deadline, "the stand-in agent never ended");
                thread::sleep(Duration::from_millis(20));
            }
            let (client, relay) = relay_as(&session, true);
            let (seen, _) = read_to_end(&client);
            drop(client);
            relay.join().unwrap();
            assert_eq!(String::from_utf8(seen.clone()).unwrap(), said);

            let mut terminal = avt::Vt::new(80, 24);
            terminal.feed_str("alc session\r\n  open  http://127.0.0.1:8787/#k=x\r\n");
            terminal.feed_str(std::str::from_utf8(&seen).unwrap());
            let (rows, cursor) = shown(&terminal);
            assert_eq!(
                rows[..3],
                [
                    "alc session",
                    "  open  http://127.0.0.1:8787/#k=x",
                    "Welcome to the agent"
                ]
            );
            assert_eq!(cursor, (0, 3));
        }

        /// An agent's write can end in the middle of a character. A terminal
        /// that attaches right then is given the first half with the screen,
        /// as the second half is all the next frame holds.
        #[cfg(not(windows))]
        #[test]
        fn a_character_cut_in_two_by_an_attach_is_whole_on_the_terminal() {
            let session = session_running(
                "stty -echo; printf 'READY \\344\\270'; read go; printf '\\255\\n'; exit 0",
            );
            let deadline = Instant::now() + Duration::from_secs(60);
            while !session.terminal_screen().1.ends_with(b"\xe4\xb8") {
                assert!(Instant::now() < deadline, "the half character never came");
                thread::sleep(Duration::from_millis(20));
            }
            let (client, relay) = relay_to(&session);
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !seen.ends_with(b"\xe4\xb8") {
                let read = (&client).read(&mut chunk).unwrap();
                assert!(read > 0, "the relay ended before the agent spoke");
                seen.extend_from_slice(&chunk[..read]);
            }
            session.input(b"\n").unwrap();
            let (rest, _) = read_to_end(&client);
            seen.extend_from_slice(&rest);
            drop(client);
            relay.join().unwrap();
            let seen = String::from_utf8(seen).expect("whole characters only");
            assert!(seen.ends_with("中\r\n"), "{seen:?}");
        }

        /// `alc attach` from a shell with output on its screen shows the
        /// session's screen, not a mixture of the two, and the shell's output
        /// is in the scrollback rather than gone.
        #[cfg(not(windows))]
        #[test]
        fn a_terminal_with_something_on_it_shows_the_sessions_screen_alone() {
            let session =
                session_running("printf 'title\\n\\n> \\033[10;5Hbox'; echo READY; sleep 120");
            let (client, relay) = relay_to(&session);
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !String::from_utf8_lossy(&seen).contains("READY") {
                let read = (&client).read(&mut chunk).unwrap();
                assert!(read > 0, "the relay ended before the agent spoke");
                seen.extend_from_slice(&chunk[..read]);
            }
            client.shutdown(std::net::Shutdown::Both).unwrap();
            drop(client);
            relay.join().unwrap();

            let mut fresh = avt::Vt::new(80, 24);
            fresh.feed_str(&session.snapshot());
            for before in [
                "$ ",
                "one\r\ntwo\r\n$ alc attach\r\n",
                &"line\r\n".repeat(60),
            ] {
                let mut used = avt::Vt::new(80, 24);
                used.feed_str(before);
                used.feed_str(&make_room(24));
                used.feed_str(&session.snapshot());
                let (rows, cursor) = shown(&used);
                let (wanted, wanted_cursor) = shown(&fresh);
                assert_eq!(rows[rows.len() - 24..], wanted[wanted.len() - 24..]);
                assert_eq!(cursor, wanted_cursor);
                let first = before.lines().next().unwrap();
                assert_eq!(rows[0].trim_end(), first.trim_end(), "scrolled, not erased");
            }
            let _ = session.kill();
        }

        /// Output queued between the terminal subscribing and its screen being
        /// taken is on that screen already.
        #[test]
        fn output_the_opening_screen_already_holds_is_not_drawn_twice() {
            let fanout = Fanout::new();
            let subscription = fanout.subscribe();
            output(&fanout, 3, b"old");
            output(&fanout, 6, b"new");
            fanout.broadcast(Frame::Close);
            let mut out = Shown::on(Vec::new());
            relay_frames(&subscription.rx, &mut out, 3, |_| None);
            assert_eq!(out.to, b"new");
        }

        /// A terminal on a slow connection falls behind and output for it is
        /// dropped. It gets the current screen instead of a hole, and none of
        /// the output that was still queued and is on that screen.
        #[test]
        fn a_terminal_that_fell_behind_is_shown_the_current_screen() {
            let fanout = Fanout::new();
            let subscription = fanout.subscribe();
            let last = QUEUE_DEPTH as u64 + 20;
            for seq in 1..=last {
                output(&fanout, seq, b"x");
            }
            fanout.broadcast(Frame::Close);
            let mut out = Shown::on(Vec::new());
            out.write_all(b"\x1b[>5u").unwrap();
            out.to.clear();
            relay_frames(&subscription.rx, &mut out, 0, |shown| {
                let screen = [shown.undo().as_bytes(), b"the screen"].concat();
                subscription.handle.take_lagging().then_some((last, screen))
            });
            // What it had been told is undone before it is told again: a
            // second push would outlive the agent's one pop.
            assert_eq!(out.to, b"\x1b[m\x1b[<1uthe screen");
        }

        /// The terminal detaching ends the relay at once while the agent is
        /// quiet, and the session carries on.
        #[test]
        fn a_terminal_that_detaches_from_a_quiet_session_is_let_go_at_once() {
            let (session, client, relay) = attached();
            thread::sleep(Duration::from_secs(1));
            let detached = Instant::now();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let took = until_closed(&client, detached);
            drop(client);
            relay.join().unwrap();
            assert!(took < Duration::from_secs(2), "took {took:?}");
            assert!(!session.has_exited(), "detaching ended the session");
            let _ = session.kill();
        }

        /// A session that ends - stopped from anywhere, or by a hub being
        /// told to stop, which ends every session the same way - gives the
        /// terminal its shell back promptly.
        #[test]
        fn a_session_that_ends_gives_an_attached_terminal_back_promptly() {
            let (session, client, relay) = attached();
            thread::sleep(Duration::from_secs(1));
            assert!(!session.has_exited(), "the stand-in agent ended by itself");
            let stopped = Instant::now();
            // The result is not looked at, as everywhere else in the tests:
            // on Windows the killer can report an error for a process it did
            // stop. Whether it stopped is what is asserted.
            let _ = session.kill();
            let took = until_closed(&client, stopped);
            drop(client);
            relay.join().unwrap();
            assert!(took < Duration::from_secs(10), "took {took:?}");
        }

        /// A terminal that cannot be written to any more ends the relay.
        #[test]
        fn a_terminal_that_refuses_writes_ends_the_relay() {
            struct Broken;
            impl Write for Broken {
                fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                    Err(std::io::ErrorKind::BrokenPipe.into())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let fanout = Fanout::new();
            let subscription = fanout.subscribe();
            output(&fanout, 1, b"lost");
            let mut broken = Shown::on(Broken);
            assert_eq!(relay_frames(&subscription.rx, &mut broken, 0, |_| None), 1);
        }
    }

    /// A tunnel holds the one name it serves; anything that would let more
    /// than that name in is refused before the host list is touched.
    #[test]
    fn a_tunnel_can_hold_one_exact_hostname_and_nothing_wider() {
        assert_eq!(
            held_host_entry(" Quiet-River-Blue.TryCloudflare.com ").unwrap(),
            "quiet-river-blue.trycloudflare.com"
        );
        assert!(held_host_entry("box.tail1a2b.ts.net").is_ok());
        for wider in [
            "*.trycloudflare.com",
            "trycloudflare.com:443",
            "localhost",
            "https://x.trycloudflare.com",
            "-bad.example",
            "a..example",
            "",
        ] {
            assert!(held_host_entry(wider).is_err(), "{wider}");
        }
    }

    #[test]
    fn generation_identity_not_release_text_gates_a_create() {
        let own = crate::runtime::RuntimeScope::parse("0123456789ab").unwrap();
        assert!(validate_create_identity(&own, Some("0123456789ab"), ctl::PROTOCOL).is_ok());
        assert!(validate_create_identity(&own, None, ctl::PROTOCOL).is_err());
        assert!(validate_create_identity(&own, Some("fedcba987654"), ctl::PROTOCOL).is_err());
        assert!(validate_create_identity(&own, Some("0123456789ab"), 0).is_err());
        assert!(validate_create_identity(&crate::runtime::RuntimeScope::Legacy, None, 0).is_ok());
        assert!(
            validate_create_identity(
                &crate::runtime::RuntimeScope::Legacy,
                Some("0123456789ab"),
                ctl::PROTOCOL
            )
            .is_err()
        );
    }

    #[test]
    fn generation_hello_requires_measured_request_and_forward_capabilities() {
        let own = crate::runtime::RuntimeScope::parse("0123456789ab").unwrap();
        let capabilities = vec![
            ctl::REQUEST_METRICS_CAPABILITY.to_owned(),
            crate::bridge_host::FORWARD_CAPABILITY.to_owned(),
        ];
        assert!(hello_matches_scope(
            &own,
            Some(own.identity()),
            ctl::PROTOCOL,
            &capabilities
        ));
        assert!(!hello_matches_scope(
            &own,
            Some(own.identity()),
            ctl::PROTOCOL,
            &[]
        ));
        assert!(!hello_matches_scope(
            &own,
            None,
            ctl::PROTOCOL,
            &capabilities
        ));
        assert!(hello_matches_scope(
            &crate::runtime::RuntimeScope::Legacy,
            None,
            0,
            &[]
        ));
    }

    /// The screen follows the reply on the same connection, and has to be
    /// left there for the relay: a terminal that reattached used to start
    /// blank because the reply's reader had already taken it.
    #[test]
    fn reading_an_attach_reply_leaves_the_screen_behind_it_unread() {
        let mut stream = std::io::Cursor::new(b"{\"reply\":\"ok\"}\n\x1b[2Jthe screen".to_vec());
        let answer = read_reply_line(&mut stream).unwrap();
        assert!(matches!(
            serde_json::from_str::<CtlReply>(&answer),
            Ok(CtlReply::Ok)
        ));
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"\x1b[2Jthe screen");
    }

    #[test]
    fn a_spec_round_trips_through_the_wire_form() {
        let mut spec = LaunchSpec::for_test();
        spec.args = vec![OsString::from("--model"), OsString::from("gpt-5.6-terra")];
        spec.set_secret_env("ALC_PROVIDER_API_KEY", "never-print-this-value");
        spec.model = Some("gpt-5.6-terra".to_owned());
        // A note for this process alone: the variable crosses, the note
        // does not.
        spec.env.insert("NO_PROXY".into(), "llm.example".into());
        spec.kept_route.push("NO_PROXY".into());

        let wire = to_wire(&spec).unwrap();
        let back = from_wire(wire, &[]).unwrap();

        assert!(back.kept_route.is_empty());
        assert_eq!(
            back.env.get(&OsString::from("NO_PROXY")),
            Some(&OsString::from("llm.example"))
        );
        assert_eq!(back.args, spec.args);
        assert_eq!(back.model, spec.model);
        assert_eq!(back.secret_values, spec.secret_values);
        assert_eq!(
            back.env.get(&OsString::from("ALC_PROVIDER_API_KEY")),
            Some(&OsString::from("never-print-this-value"))
        );
    }

    /// The property the two named tests below are instances of: a launch
    /// that crosses the socket is the same launch on the other side.
    ///
    /// Whole-struct equality against a fixture that is empty nowhere, rather
    /// than a list of fields somebody remembered to assert - the previous
    /// round trip checked four of thirteen fields, and the two it did not
    /// check are the two that were being dropped.
    #[test]
    fn every_field_of_a_launch_survives_the_wire() {
        let spec = LaunchSpec::saturated();
        let back = from_wire(to_wire(&spec).unwrap(), &[]).unwrap();
        assert_eq!(back, spec);
    }

    /// The other half: a field that crosses as a placeholder passes the
    /// equality test above only if the fixture had that placeholder too, so
    /// the fixture's own non-emptiness is checked rather than assumed.
    #[test]
    fn nothing_in_the_saturated_fixture_is_empty() {
        let wire = serde_json::to_value(to_wire(&LaunchSpec::saturated()).unwrap()).unwrap();
        let object = wire.as_object().expect("a JSON object");
        assert!(!object.is_empty());
        for (name, value) in object {
            let empty = value.is_null()
                || value.as_str() == Some("")
                || value.as_array().is_some_and(Vec::is_empty)
                || value.as_object().is_some_and(serde_json::Map::is_empty);
            assert!(!empty, "`{name}` is empty, so it proves nothing: {value}");
        }
    }

    /// The regression this file exists to not repeat.
    ///
    /// A shared `alc --codex claude` reached Claude Code with the Codex model
    /// picker in its arguments and `bridge: None` behind it, so the agent
    /// asked api.anthropic.com for `gpt-6-astra` and was told - correctly -
    /// that no such model exists. The plan and the file setup have to survive
    /// the socket, because the hub is the process that acts on them.
    #[test]
    fn a_bridged_launch_keeps_its_bridge_and_its_file_setup() {
        let mut spec = LaunchSpec::for_test();
        let options = crate::model_catalog::ModelCatalog::built_in().models;
        spec.bridge = Some(crate::launch::BridgePlan {
            model: "gpt-6-astra".to_owned(),
            effort: None,
            context_window: Some(272_000),
            options: options.clone(),
            api: crate::launch::BridgeApi::Messages,
            upstream: None,
        });
        spec.codex_auth_file = Some(PathBuf::from("/work/codex/auth.json"));
        spec.file_setup = vec![crate::launch::FileSetup::WriteTemp {
            path: PathBuf::from("/tmp/alc-kimi.json"),
            contents: "{\"apiKey\":\"never-print-this-value\"}".to_owned(),
            secret: true,
            cleanup: true,
        }];

        let back = from_wire(to_wire(&spec).unwrap(), &[]).unwrap();

        // The client's CODEX_HOME, not the hub's: the hub's belongs to
        // whichever shell started it, which may have been another project
        // days ago.
        assert_eq!(
            back.codex_auth_file,
            Some(PathBuf::from("/work/codex/auth.json"))
        );
        let plan = back.bridge.expect("the bridge plan crossed the wire");
        assert_eq!(plan.model, "gpt-6-astra");
        assert_eq!(plan.api, crate::launch::BridgeApi::Messages);
        assert_eq!(plan.context_window, Some(272_000));
        assert_eq!(plan.options, options);
        match back.file_setup.as_slice() {
            [crate::launch::FileSetup::WriteTemp { path, secret, .. }] => {
                assert_eq!(path, &PathBuf::from("/tmp/alc-kimi.json"));
                assert!(secret, "a secret file stays marked secret on the hub side");
            }
            other => panic!("the file setup did not survive the wire: {other:?}"),
        }
    }

    /// The plan is what makes a shared `alc --codex claude` reach Codex at
    /// all now, so it has to cross the socket whole - route, login path and
    /// all - because the hub is the process that finishes and writes it.
    #[test]
    fn a_claude_settings_plan_crosses_the_wire_whole() {
        let spec = LaunchSpec::saturated();
        let back = from_wire(to_wire(&spec).unwrap(), &[]).unwrap();
        assert_eq!(back.settings_plan, spec.settings_plan);
        let route = back.codex_route().expect("the route crossed");
        assert_eq!(route.auth_file, PathBuf::from("/work/codex/auth.json"));
    }

    #[test]
    fn the_clients_environment_reaches_the_child_but_never_overrides_the_launch() {
        // Both halves matter. Without the client's environ the agent runs
        // with the hub's, which belongs to whichever shell started it; if
        // the client's won, an ambient ANTHROPIC_API_KEY would override the
        // provider key the builder resolved.
        let mut spec = LaunchSpec::for_test();
        spec.set_secret_env("ANTHROPIC_API_KEY", "the-resolved-provider-key");
        spec.env_remove.push("ANTHROPIC_HOST".into());
        let wire = to_wire(&spec).unwrap();

        let environ = vec![
            ("PATH".to_owned(), "/client/bin".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "an-ambient-key".to_owned()),
            ("ANTHROPIC_HOST".to_owned(), "an-ambient-host".to_owned()),
        ];
        let back = from_wire(wire, &environ).unwrap();
        // `--metrics` would take it for the launch's own address.
        assert!(!back.env.contains_key(&OsString::from("ANTHROPIC_HOST")));

        assert_eq!(
            back.env.get(&OsString::from("PATH")),
            Some(&OsString::from("/client/bin"))
        );
        assert_eq!(
            back.env.get(&OsString::from("ANTHROPIC_API_KEY")),
            Some(&OsString::from("the-resolved-provider-key"))
        );
    }

    #[test]
    fn an_ambient_variable_in_another_spelling_does_not_outlive_the_launchs_own() {
        let environ: Vec<(String, String)> = [
            ("Path", "/client/bin"),
            ("Openai_Base_Url", "http://ambient.example/v1"),
            ("openai_api_key", "an-ambient-key"),
            ("anthropic_host", "an-ambient-host"),
            ("OPENAI_BASE_URL", "http://ambient-upper.example/v1"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        let launch_env = vec![
            (
                "OPENAI_BASE_URL".to_owned(),
                "http://profile.example/v1".to_owned(),
            ),
            ("OPENAI_API_KEY".to_owned(), "the-profile-key".to_owned()),
        ];
        let removed = vec!["ANTHROPIC_HOST".to_owned()];
        let kept = |windows: bool| -> Vec<&str> {
            ambient(&environ, &launch_env, &removed, windows)
                .map(|(name, _)| name.as_str())
                .collect()
        };
        // One variable for every spelling: only what the launch leaves
        // alone stays.
        assert_eq!(kept(true), ["Path"]);
        // Elsewhere the spellings are different variables, and the launch's
        // own replaces the one with its exact name later on.
        assert_eq!(
            kept(false),
            [
                "Path",
                "Openai_Base_Url",
                "openai_api_key",
                "anthropic_host",
                "OPENAI_BASE_URL"
            ]
        );
    }

    /// The same through the whole rebuild, on the platform the tests run on.
    #[test]
    fn a_rebuilt_spec_has_one_value_for_each_variable_of_the_platform() {
        let mut spec = LaunchSpec::for_test();
        spec.env
            .insert("OPENAI_BASE_URL".into(), "http://profile.example/v1".into());
        let environ = vec![(
            "Openai_Base_Url".to_owned(),
            "http://ambient.example/v1".to_owned(),
        )];
        let back = from_wire(to_wire(&spec).unwrap(), &environ).unwrap();
        let seen: Vec<String> = PtyCommand::agent(Path::new("agent"), &back)
            .environment()
            .into_iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("OPENAI_BASE_URL"))
            .map(|(_, value)| value)
            .collect();
        let has = |value: &str| seen.iter().any(|seen| seen == value);
        assert!(has("http://profile.example/v1"), "{seen:?}");
        // One variable there, so the ambient spelling must be gone. Two
        // different variables elsewhere.
        assert_eq!(has("http://ambient.example/v1"), !cfg!(windows), "{seen:?}");
    }

    #[test]
    fn network_settings_reach_both_the_shared_pty_and_the_mux_agent() {
        let mut spec = LaunchSpec::for_test();
        let hosts = "corp,127.0.0.1,localhost,::1";
        for key in ["NO_PROXY", "no_proxy"] {
            spec.env.insert(key.into(), hosts.into());
        }
        let mut environ = vec![("NO_PROXY".to_owned(), "corp".to_owned())];
        for key in ["NODE_EXTRA_CA_CERTS", "REQUESTS_CA_BUNDLE", "SSL_CERT_FILE"] {
            environ.push((key.to_owned(), format!("{key}.pem")));
        }
        let back = from_wire(to_wire(&spec).unwrap(), &environ).unwrap();
        let program = Path::new("agent");
        let shared = PtyCommand::agent(program, &back).environment();
        let mux = mux::Launch::agent(program, &back).unwrap();
        for env in [shared, mux.env] {
            for (key, value) in &environ[1..] {
                assert!(env.iter().any(|(k, v)| k == key && v == value), "{key}");
            }
            for key in ["NO_PROXY", "no_proxy"] {
                assert!(
                    env.iter().any(|(k, v)| {
                        let matches = if cfg!(windows) {
                            k.eq_ignore_ascii_case(key)
                        } else {
                            k == key
                        };
                        matches && v == hosts
                    }),
                    "{key}"
                );
            }
        }
    }

    /// The upgrade path this bug's fix would otherwise not survive: a hub
    /// left running from the build that had the bug drops the new wire
    /// fields in silence, so joining it would go on shipping the same
    /// broken session from a binary that believes it is fixed.
    #[test]
    fn a_hub_running_another_version_of_alc_is_refused_only_for_what_it_could_lose() {
        let plain = LaunchSpec::for_test();
        let mut bridged = LaunchSpec::for_test();
        bridged.bridge = Some(crate::launch::BridgePlan {
            model: "gpt-6-astra".to_owned(),
            effort: None,
            context_window: None,
            options: Vec::new(),
            api: crate::launch::BridgeApi::Messages,
            upstream: None,
        });

        // A version apart plus something it can drop: refused, by name.
        let refusal = hub_cannot_carry("1.4.1", 4321, &bridged).expect("refused");
        assert!(refusal.contains("1.4.1"), "{refusal}");
        assert!(refusal.contains("4321"), "{refusal}");
        assert!(refusal.contains("alc hub stop"), "{refusal}");

        // A version apart, but nothing an older hub could lose: a patch
        // release must not take every plain shared session down with it.
        assert_eq!(hub_cannot_carry("1.4.1", 4321, &plain), None);

        // The same build: never in the way.
        let ours = env!("CARGO_PKG_VERSION");
        assert_eq!(hub_cannot_carry(ours, 4321, &bridged), None);
        assert_eq!(hub_cannot_carry(ours, 4321, &plain), None);

        // Claude Code's settings plan is as easy for an older hub to drop,
        // and dropping it is as costly: the session would reach Anthropic.
        let mut planned = LaunchSpec::for_test();
        planned.settings_plan = LaunchSpec::saturated().settings_plan;
        assert!(hub_cannot_carry("1.4.1", 4321, &planned).is_some());
        assert_eq!(hub_cannot_carry(ours, 4321, &planned), None);
    }

    #[test]
    fn a_launch_alc_cannot_represent_is_refused_rather_than_mangled() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let mut spec = LaunchSpec::for_test();
            spec.args = vec![OsString::from_vec(vec![0xff, 0xfe])];
            let error = to_wire(&spec).unwrap_err();
            assert!(error.to_string().contains("not valid UTF-8"), "{error}");
        }
    }
}

#[cfg(test)]
mod start_tests {
    use super::*;
    use crate::wait::{GaveUp, Patience, Worker};
    use std::time::Instant;

    fn patience() -> Patience {
        // A wrong wait would run to `unproven` or the ceiling: a minute.
        Patience {
            unproven: Duration::from_secs(60),
            ceiling: Duration::from_secs(60),
            note_after: Duration::from_secs(60),
            look: Duration::from_millis(5),
            poll: Duration::from_millis(5),
        }
    }

    /// The hub spawned here exits at once when another already owns the
    /// runtime - `alc hub start --foreground` still starting in another
    /// terminal - and that hub publishes the record a moment later. This
    /// process stands in for it: it holds the owner lock and is named there,
    /// as `Hub::run` names itself.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_spawned_hub_that_finds_another_starting_joins_it() {
        let temp = tempfile::tempdir().unwrap();
        let owner_lock = temp.path().join("hub.owner.lock");
        let mut owner =
            crate::file_lock::FileLock::acquire_timeout(&owner_lock, Duration::ZERO).unwrap();
        owner.record_holder();
        let started = Instant::now();
        let notes = std::cell::Cell::new(0);
        let (up, joined) = await_hub(
            Patience {
                note_after: Duration::from_millis(50),
                ..patience()
            },
            4242,
            &owner_lock,
            || (started.elapsed() >= Duration::from_millis(400)).then_some("record"),
            || Worker::Gone,
            |pid| {
                assert_eq!(pid, std::process::id(), "the note names the hub waited for");
                notes.set(notes.get() + 1);
            },
        )
        .unwrap();
        assert_eq!(up, Ok("record"));
        assert_eq!(joined, Some(std::process::id()));
        assert_eq!(notes.get(), 1);
        drop(owner);
    }

    /// The hub joined exits without publishing: given up on at the next look,
    /// not at the end of the patience.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_joined_hub_that_exits_without_publishing_fails_promptly() {
        let temp = tempfile::tempdir().unwrap();
        let owner_lock = temp.path().join("hub.owner.lock");
        let mut owner =
            crate::file_lock::FileLock::acquire_timeout(&owner_lock, Duration::ZERO).unwrap();
        owner.record_holder();
        let started = Instant::now();
        let (up, joined) = std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                // As the hub's process ending does: the record, then the lock.
                drop(owner);
            });
            await_hub(
                patience(),
                4242,
                &owner_lock,
                || None::<()>,
                || Worker::Gone,
                |_| {},
            )
            .unwrap()
        });
        assert_eq!(up, Err(GaveUp::Gone));
        assert_eq!(joined, Some(std::process::id()));
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// No live holder - no lock file, a free lock, or a record a crashed hub
    /// left naming a process that is gone - and the spawned hub exited: the
    /// start is over at once, as it always was.
    #[test]
    fn a_spawned_hub_that_exits_with_no_other_owner_fails_at_once() {
        let temp = tempfile::tempdir().unwrap();
        let owner_lock = temp.path().join("hub.owner.lock");
        let attempt = || {
            let started = Instant::now();
            let (up, joined) = await_hub(
                patience(),
                4242,
                &owner_lock,
                || None::<()>,
                || Worker::Gone,
                |_| {},
            )
            .unwrap();
            assert_eq!((up, joined), (Err(GaveUp::Gone), None));
            assert!(started.elapsed() < Duration::from_secs(30));
        };
        attempt();
        // A byte for the lock, then a dead hub's record.
        std::fs::write(&owner_lock, "-pid 4294967290 started 5\n").unwrap();
        assert!(crate::file_lock::holder_of(&owner_lock).is_some());
        attempt();
        // While the spawned hub is alive, it is what is waited on.
        let (up, joined) = await_hub(
            patience(),
            4242,
            &owner_lock,
            || Some("record"),
            || Worker::Alive,
            |_| {},
        )
        .unwrap();
        assert_eq!((up, joined), (Ok("record"), None));
    }
}

#[cfg(test)]
mod allowlist_tests {
    use super::*;

    /// Mirrors the check in `create`, which cannot be called without a live
    /// hub.
    fn accepted(program: &str, agent: Agent, environ: &[(String, String)]) -> bool {
        let stem = PathBuf::from(program)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let known = Agent::ALL
            .iter()
            .any(|known| stem.starts_with(known.as_str()));
        let overridden = environ
            .iter()
            .any(|(name, value)| name == binary_override(agent) && !value.is_empty());
        known || overridden
    }

    #[test]
    fn the_hub_spawns_the_agents_it_knows() {
        assert!(accepted("/usr/local/bin/claude", Agent::Claude, &[]));
        assert!(accepted("codex", Agent::Codex, &[]));
        // A path with the platform's own separator; the hub and the client
        // are always on the same machine, so there is no cross-platform
        // case to model here.
        #[cfg(windows)]
        {
            assert!(accepted(r"C:\tools\opencode.exe", Agent::Opencode, &[]));
            assert!(accepted(r"C:\tools\kilo.exe", Agent::Kilo, &[]));
            assert!(accepted(r"C:\tools\kilocode.cmd", Agent::Kilo, &[]));
            assert!(accepted(r"C:\tools\aider.exe", Agent::Aider, &[]));
            assert!(accepted(r"C:\tools\gemini.exe", Agent::Gemini, &[]));
            assert!(accepted(r"C:\tools\crush.exe", Agent::Crush, &[]));
            assert!(accepted(r"C:\tools\openhands.exe", Agent::Openhands, &[]));
            assert!(accepted(r"C:\tools\vibe.exe", Agent::Vibe, &[]));
            assert!(accepted(r"C:\tools\cline.exe", Agent::Cline, &[]));
            assert!(accepted(r"C:\tools\hermes.exe", Agent::Hermes, &[]));
            assert!(accepted(r"C:\tools\grok.exe", Agent::Grok, &[]));
            assert!(accepted(r"C:\tools\junie.exe", Agent::Junie, &[]));
        }
        #[cfg(not(windows))]
        {
            assert!(accepted("/opt/bin/opencode", Agent::Opencode, &[]));
            assert!(accepted("/opt/bin/kilo", Agent::Kilo, &[]));
            assert!(accepted("/opt/bin/kilocode", Agent::Kilo, &[]));
            assert!(accepted("/opt/bin/aider", Agent::Aider, &[]));
            assert!(accepted("/opt/bin/gemini", Agent::Gemini, &[]));
            assert!(accepted("/opt/bin/crush", Agent::Crush, &[]));
            assert!(accepted("/opt/bin/openhands", Agent::Openhands, &[]));
            assert!(accepted("/opt/bin/vibe", Agent::Vibe, &[]));
            assert!(accepted("/opt/bin/cline", Agent::Cline, &[]));
            assert!(accepted("/opt/bin/hermes", Agent::Hermes, &[]));
            assert!(accepted("/opt/bin/grok", Agent::Grok, &[]));
            assert!(accepted("/opt/bin/junie", Agent::Junie, &[]));
        }
    }

    #[test]
    fn the_hub_refuses_to_spawn_anything_else() {
        // The control socket is a process-creation primitive; the guard is
        // what keeps it from being an arbitrary one.
        for program in ["/bin/sh", "curl", "/usr/bin/python3"] {
            assert!(!accepted(program, Agent::Goose, &[]), "{program} accepted");
        }
    }

    #[test]
    fn the_override_is_read_from_the_clients_environment_not_the_hubs() {
        // The hub was started by whichever shell shared first, and
        // `ALC_GOOSE_BIN` is something a person sets in the shell they are
        // launching from - so reading it from the hub's own environment
        // rejected every deliberately overridden binary.
        let environ = vec![("ALC_GOOSE_BIN".to_owned(), "/tmp/stand-in".to_owned())];
        assert!(accepted("/tmp/stand-in", Agent::Goose, &environ));
        // And it is per agent: an override for one does not open another.
        assert!(!accepted("/tmp/stand-in", Agent::Qwen, &environ));
    }

    #[test]
    fn an_empty_override_does_not_open_the_gate() {
        let environ = vec![("ALC_GOOSE_BIN".to_owned(), String::new())];
        assert!(!accepted("/tmp/stand-in", Agent::Goose, &environ));
    }
}
