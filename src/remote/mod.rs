//! Remote control: running a coding agent under a pseudo-terminal and
//! mirroring it to both the user's own terminal and a small embedded web
//! server, so the session can be watched and driven from a browser.
//!
//! # Why a terminal, and not each agent's own protocol
//!
//! alc launches nineteen coding agents across its provider kinds. Only
//! some of them expose a machine-readable control channel, and the ones that
//! do disagree about everything: transport, session identity, and what an
//! approval even is. Half of them offer nothing usable at all. The terminal
//! is the one substrate all of them share, so that is the floor this is built
//! on, and a session works the same whichever agent and whichever provider
//! it runs. Per-agent structured channels layer over it later; nothing here
//! depends on them.
//!
//! # Security posture
//!
//! Typing into this page is remote code execution on the user's machine, so
//! the default is deliberately narrow: loopback only, a mandatory token, an
//! exact `Host` match including the port - the DNS-rebinding defence a
//! localhost server needs - and a required `Origin` on the WebSocket
//! upgrade. Reaching a session from a phone is a step the user takes on
//! purpose. Either the LAN setting or --bind-lan opens a new hub to the
//! network. A running hub keeps its original bind.
//!
//! alc also reads no configuration from the working repository. That gives
//! "a checked-in file can never enable sharing" as a property of the code
//! rather than a rule someone has to remember.

mod assets;
mod caps;
mod ctl;
mod fanout;
mod files;
mod hub;
mod id;
mod input;
mod journal;
mod listing;
mod local;
mod model_probe;
mod mux;
mod permission;
mod pty;
mod qr;
mod request;
mod ring;
mod screen;
mod scrub;
mod server;
mod session;
mod settings;
mod submit;
mod tunnel;
mod utf8;
mod web;
mod web_install;
mod web_watch;
#[cfg(windows)]
pub(crate) mod win;
mod wire;

use std::env;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};

use crate::config::Store;
use crate::launch::LaunchSpec;
use crate::remote::permission::EscalationGate;
use crate::remote::settings::RemoteSettings;
use crate::runtime::RuntimeScope;

// Re-exported for the configuration TUI, which edits these directly.
pub(crate) use crate::remote::caps::SafetyRung;
pub(crate) use crate::remote::request::constant_time_eq;
pub(crate) use crate::remote::settings::{Bind as RemoteBind, RemoteSettings as Settings};
// The background bridge keeps its token and port in the same 0700 run
// directory, minted the same way. `Secrets` is also this module's own.
pub(crate) use crate::remote::settings::{Secrets, create_token, generate_token, restricted_dir};
pub use crate::remote::tunnel::Provider as TunnelProvider;
use crate::remote::wire::ExitInfo;

/// What `alc remote` was asked to do.
#[derive(Debug, Clone)]
pub enum RemoteCommand {
    Status,
    Enable,
    Disable,
    RotateTokens,
    /// Answer to another name, for a tunnel.
    AllowHost {
        host: String,
    },
    /// Print the link to the page.
    Url,
    /// Print the link with a QR code a phone can scan.
    Qr,
    /// Run a tunnel in the foreground and answer to its hostname meanwhile.
    Tunnel(TunnelProvider),
    /// Turn sharing every session on or off.
    AutoShare {
        on: bool,
    },
    /// Report the resolved posture without binding anything.
    DryRun,
    /// The page's customisation folder: settings, themes and mods.
    Web(WebCommand),
}

/// What `alc remote web` was asked to do.
#[derive(Debug, Clone)]
pub enum WebCommand {
    Path,
    Check,
    List,
    Install {
        source: String,
        name: Option<String>,
        enable: bool,
        force: bool,
    },
    Enable(String),
    Disable(String),
    Remove(String),
    New {
        id: String,
        template: String,
        name: Option<String>,
    },
    Catalog,
    Add {
        id: String,
        force: bool,
    },
    Layouts,
    ApplyLayout {
        id: String,
        enable_mods: bool,
    },
    ResetLayout,
    RemoveLayout(String),
}

/// Runs the agent under a pty, mirrors it to this terminal and to a loopback
/// web server, and returns the agent's exit code.
///
/// The session lives exactly as long as this process. Detaching it into a
/// hub that outlives the terminal is the next milestone; until then, closing
/// the terminal closes the session, which is at least the behaviour a user
/// already expects from a foreground command.
pub fn share(
    store: &Store,
    mut spec: LaunchSpec,
    lan_requested: bool,
    name: Option<String>,
    permission: Option<String>,
    wants_mux: bool,
) -> Result<u8> {
    let settings = RemoteSettings::load(&store.dir)?;
    if !settings.enabled {
        bail!("remote control is turned off; run `alc remote on` to enable it");
    }
    // Parsed before the environment checks below, so a typo in a value the
    // user typed is named whether or not they are at a terminal.
    let requested = requested_rung(permission.as_deref())?;
    // Checked before any work: a scripted `alc claude -p … > out.txt` must
    // fail loudly here rather than fill that file with escape sequences.
    require_terminal("sharing a session")?;
    // Resolved here rather than in the hub, even though the hub is what
    // starts the session: a missing or too-old pairmux is the user's own
    // machine answering, and they should hear it from the command they
    // typed rather than as a failure relayed back over a control socket
    // from a daemon they did not know they had started.
    let mux = wants_mux.then(mux::find).transpose()?;

    let permission = permission::arm_at_launch(&mut spec, requested);
    let secrets = Secrets::load_or_create(&store.dir)?;
    let cwd = env::current_dir().context("failed to read the current directory")?;
    let agent = spec.agent;
    let name = match name {
        Some(name) => {
            id::validate_name(&name)?;
            name
        }
        None => id::default_name(agent, &cwd),
    };
    let (cols, rows) = local::size();

    // The hub owns the session, so it survives this terminal closing and
    // shares one page with every other session on the machine.
    let hub = hub::spawn_or_join(&store.dir, &secrets, lan_requested)?;
    if let Some(refusal) = hub::hub_cannot_carry(&hub.alc, hub.pid, &spec) {
        bail!("{refusal}");
    }
    // A hub from before `--mux` would drop the flag it has never heard of
    // and start a plain session, which is not what was asked for.
    if wants_mux && hub.protocol < ctl::PROTOCOL {
        bail!(
            "the running hub (alc {}, pid {}) predates `--mux`; run `alc hub stop` once its \
             sessions are done and retry, or drop the flag",
            hub.alc,
            hub.pid
        );
    }
    if spec.forward.is_some() {
        let hello = ctl::request(&store.dir, &secrets.ctl, &ctl::CtlRequest::Hello)?;
        if !matches!(hello, ctl::CtlReply::Hello { capabilities, .. } if capabilities.iter().any(|capability| capability == crate::bridge_host::FORWARD_CAPABILITY))
        {
            bail!(
                "the running hub cannot carry API observation; run `alc hub stop` and retry, or omit --metrics"
            );
        }
    }
    let create = ctl::CreateRequest {
        alc: env!("CARGO_PKG_VERSION").to_owned(),
        generation: hub::generation_identity(),
        protocol: ctl::PROTOCOL,
        spec: hub::to_wire(&spec)?,
        cwd: cwd.display().to_string(),
        // The agent must run in the environment of the shell that asked for
        // it, not the one that happened to start the hub.
        environ: env::vars().collect(),
        name: name.clone(),
        cols,
        rows,
        scrollback_bytes: settings.scrollback_bytes,
        permission,
        mux: wants_mux,
        mux_vouch: mux.as_ref().and_then(mux::vouch),
    };
    let session_id = match ctl::request(
        &store.dir,
        &secrets.ctl,
        &ctl::CtlRequest::Create(Box::new(create)),
    )? {
        ctl::CtlReply::Created { id } => id,
        other => bail!("the hub answered a create with {other:?}"),
    };

    // What the hub actually bound, not what this command asked for: a hub
    // that was already running keeps its own bind, and printing a LAN link
    // (and a QR code for it) to a loopback-only hub would hand the phone a
    // link that cannot connect.
    let operator =
        Secrets::read_operator_at(&Secrets::run_dir(&store.dir), crate::runtime::scope())?;
    let url = server::page_url(hub.port, &operator, hub.lan);
    println!("alc session {session_id} ({name})");
    println!("  open  {url}");
    println!(
        "  hub   {} (pid {}) · this link grants input; keep it to yourself",
        if hub.lan {
            format!("0.0.0.0:{} · reachable from this network", hub.port)
        } else {
            format!("127.0.0.1:{} · loopback only", hub.port)
        },
        hub.pid
    );
    if lan_requested && !hub.lan {
        println!(
            "  note  the hub was already running on loopback, so --bind-lan did not apply; \
             it takes effect when the hub next starts"
        );
    }
    match qr::plan(&url, &qr::Terminal::detect()) {
        // Every share would otherwise print the same two-line note; one line
        // that points at the way to a phone is enough here, and
        // `alc remote qr` gives the full answer.
        qr::Show::Loopback => println!(
            "  phone loopback-only; `alc remote tunnel tailscale|cloudflare` or `--bind-lan` reaches it from a phone"
        ),
        show => qr::print(&show),
    }
    match &mux {
        // pairmux owns the keyboard now, so the key alc would otherwise name
        // is not the one that works: `ctrl-\ then d` here would send the
        // user's first detach attempt straight into the agent. `ctrl-b` is
        // pairmux's prefix, and its server reads no configuration of the
        // user's that could change it.
        Some(found) => {
            println!("{}", mux_keys(found));
            // The one thing about `--mux` a user has to be told, because it
            // is not what a terminal usually promises: an open page sets the
            // size until this terminal acts on it again. A terminal showing
            // a corner of the page's size is not broken, and the way back is
            // one resize away.
            println!(
                "  size  an open page sets it until you resize this terminal, which takes it back; \
                 the page's \"Fit to this page\" takes it again"
            );
        }
        None => println!("  keys  ctrl-\\ then d detaches; the session keeps running"),
    }
    println!("  again `alc remote url` prints the link once the agent covers these lines");
    std::io::stdout().flush().ok();

    attach(
        &Secrets::run_dir(&store.dir),
        crate::runtime::scope(),
        &session_id,
        cols,
        rows,
        Arrival::Launch,
    )
}

/// The local client runs with `--quiet`. Whether `Ctrl-b` then `?` brings up
/// help depends on that client's version, which can differ from the hub's.
fn mux_keys(found: &mux::Found) -> String {
    let help = if found.version >= mux::AGENT_STATE_VERSION {
        ", ctrl-b then ? lists the keys"
    } else {
        ""
    };
    format!(
        "  keys  ctrl-b then d detaches{help} ({}); the session keeps running",
        found.label()
    )
}

/// How a terminal came to be attaching, which decides whether attaching
/// states its size to a `--mux` session (see `attach_mux`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// The terminal that just launched the session, which was created at
    /// this terminal's size already.
    Launch,
    /// `alc attach`: somebody deliberately putting a terminal on a session
    /// that may have been at a page's size for hours.
    Reattach,
}

/// Puts this terminal on a session the hub owns.
///
/// Returns the agent's exit code when the session ends, and 0 when the user
/// detaches - detaching is a success, and reporting the agent's last status
/// for it would be a lie about a session that is still running.
///
/// For a plain session this terminal holds the size unless a page takes
/// it: the pty is one grid, it is put at this terminal's size as the relay
/// opens, and `watch_resize` below takes it back from a page whenever this
/// terminal is resized. A page that is not holding it draws that grid scaled
/// to fit its window rather than resizing it, so the two never take turns
/// without somebody having just acted.
pub(crate) fn attach(
    run_dir: &Path,
    scope: &RuntimeScope,
    session_id: &str,
    cols: u16,
    rows: u16,
    arrival: Arrival,
) -> Result<u8> {
    // A `--mux` session is not relayed. The whole point of `--mux` is that
    // this terminal becomes a second, independent pairmux client, so it runs
    // one rather than reading the mirror's bytes - which also keeps it off
    // the scrubbed stream it would otherwise be one more reader of.
    if let Some(card) = card_for(run_dir, scope, session_id)
        && let Some(host) = card.mux
    {
        return attach_mux(run_dir, scope, session_id, &host, arrival);
    }

    let secret = Secrets::read_ctl_at(run_dir, scope)?;
    let launched = arrival == Arrival::Launch;
    let stream = hub::attach_stream_at(run_dir, &secret, session_id, cols, rows, launched)?;
    let mut terminal = local::TerminalGuard::acquire()?;

    let detached = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));

    let input = stream
        .try_clone()
        .context("failed to open the session's input channel")?;
    let closer = stream
        .try_clone()
        .context("failed to open the session's input channel")?;
    local::pump_stdin(
        input,
        Arc::clone(&detached),
        Arc::clone(&finished),
        // Tells the hub this terminal has gone, which closes the hub's end
        // and so ends the relay below, blocked reading the session's output;
        // see `pump_stdin`. The sending half only: shutting both on a Windows
        // loopback connection with unread data resets it instead.
        move || {
            let _ = closer.shutdown(std::net::Shutdown::Write);
        },
    );

    local::watch_resize(
        Arc::clone(&finished),
        resize_for(run_dir, scope, session_id),
    );

    // This thread owns the terminal until the session ends or the user
    // detaches, which is what keeps the process alive.
    #[cfg(windows)]
    hub::relay(stream, local::WholeCharacters::new(terminal.output()));
    #[cfg(not(windows))]
    hub::relay(stream, terminal.output());
    finished.store(true, Ordering::Release);
    let detached = detached.load(Ordering::Acquire);
    terminal.release(detached);

    if detached {
        say_detached(run_dir, scope, session_id);
        return Ok(0);
    }

    // The relay ended because the agent did. Ask what it exited with.
    Ok(card_for(run_dir, scope, session_id)
        .and_then(|card| card.exit)
        .as_ref()
        .map(exit_code)
        .unwrap_or(0))
}

/// What a terminal that let go of a session is told: that it runs on, and the
/// two ways back to it. The link is repeated because the agent covered the
/// lines it was first printed on.
fn say_detached(run_dir: &Path, scope: &RuntimeScope, session_id: &str) {
    println!("detached; the session is still running.");
    println!("  back  `alc attach {session_id}`");
    if let Ok(Some(hub)) = ctl::read_hub_record_at(run_dir)
        && let Ok(operator) = Secrets::read_operator_at(run_dir, scope)
    {
        println!("  page  {}", server::page_url(hub.port, &operator, hub.lan));
    }
}

/// A terminal may outlive a rotation. Keep its owner, not a copy of the
/// credential that happened to work at attach time.
fn resize_for(run_dir: &Path, scope: &RuntimeScope, session_id: &str) -> impl Fn(u16, u16) + use<> {
    let run_dir = run_dir.to_owned();
    let scope = scope.clone();
    let id = session_id.to_owned();
    move |cols, rows| {
        if let Ok(secret) = Secrets::read_ctl_at(&run_dir, &scope) {
            let _ = ctl::request_at(
                &run_dir,
                &secret,
                &ctl::CtlRequest::Resize {
                    id: id.clone(),
                    cols,
                    rows,
                },
            );
        }
    }
}

/// Puts this terminal on a `--mux` session the hub owns, as a pairmux client
/// in its own right.
///
/// Nothing about the mirror changes: the hub still holds its own client, and
/// the page still shows what the agent draws. This terminal never sizes the
/// agent's terminal itself (`--ignore-size`, see `mux::Mux::terminal_argv`),
/// and takes part in alc's sizing instead: its size is reported to the
/// hub, which resizes the *mirror* to it (`Session::resize_from_terminal`).
/// The mirror stays the only sizing client and exactly the terminal's size,
/// which is what the scrubber and the permission probe need, and this
/// terminal then fits because the agent's terminal is its size. Until it
/// acts, a page may hold the size, and this terminal shows whatever of it
/// fits, anchored top-left: padded when it is larger, clipped when it is
/// smaller.
///
/// It acts when it is resized, and when `alc attach` puts it on the session
/// (`Arrival::Reattach`). The terminal that has just launched the session
/// does not state its size on arrival: the session was created at that very
/// size a moment ago, so stating it could change nothing - except that a
/// page that opened in between, and took the size as a `--mux` page does,
/// would have it snatched straight back, and the first thing the user saw
/// would be the two of them fighting.
///
/// The exit code comes from pairmux, not from the attach client, which
/// exits 0 for a detach and for the agent ending alike.
fn attach_mux(
    run_dir: &Path,
    scope: &RuntimeScope,
    session_id: &str,
    host: &mux::Mux,
    arrival: Arrival,
) -> Result<u8> {
    // Resolved again rather than carried from `share`: `alc attach` reaches
    // here without having been through it, and a terminal that cannot run
    // pairmux should hear that here rather than fail obscurely one line
    // later.
    let found = mux::find()?;
    let mut command = std::process::Command::new(&found.binary);
    // Never a sizing client: the hub resizes the mirror to this terminal
    // instead, below. See `mux::Mux::terminal_argv`. And in alc's own
    // environment, so a shell that is itself inside a pairmux terminal (or
    // tmux) makes no difference to which server this reaches.
    command
        .env_clear()
        .envs(host.environment())
        .args(host.terminal_argv());
    // Printed before the terminal is handed to pairmux, which is the last
    // moment anything alc writes will be read.
    println!(
        "an open page can set this session's size; resizing this terminal takes it back \
         (until then a smaller terminal shows the top-left corner)"
    );
    // The resize lands on the mirror over the control socket, so it is a
    // request like the relay's, captured with this session's own runtime.
    let state_size = resize_for(run_dir, scope, session_id);
    if arrival == Arrival::Reattach {
        let (cols, rows) = local::size();
        state_size(cols, rows);
    }
    let finished = Arc::new(AtomicBool::new(false));
    local::watch_resize(Arc::clone(&finished), state_size);

    let status = command
        .status()
        .with_context(|| format!("failed to run {}", found.binary.display()));
    finished.store(true, Ordering::Release);
    let status = status?;

    // The client's own status cannot answer this: it exits 0 for a detach
    // and for the agent ending alike. pairmux is asked first - the attach
    // client can end a moment before the hub has noticed anything - and
    // the card after it, for a session the hub has already finished with.
    match host.probe(&found.binary) {
        Some(snapshot) if !snapshot.dead => {
            if status.success() {
                say_detached(run_dir, scope, session_id);
                return Ok(0);
            }
            bail!(
                "pairmux could not put this terminal on session {session_id}; the session is \
                 still running, so try `alc attach {session_id}` again"
            );
        }
        Some(snapshot) if snapshot.exit.is_some() => {
            return Ok(snapshot.exit.as_ref().map(exit_code).unwrap_or(0));
        }
        _ => {}
    }
    // Ended, and pairmux has nothing more to say: stopped by force, or
    // already torn down. The card has whatever the hub recorded, once the
    // hub has caught up.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match card_for(run_dir, scope, session_id) {
            Some(card) if card.exit.is_some() => {
                return Ok(card.exit.as_ref().map(exit_code).unwrap_or(0));
            }
            Some(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            _ => return Ok(0),
        }
    }
}

/// One session's card, by id, or `None` when no hub can say.
///
/// Errors are folded into `None` on purpose: both callers are asking a
/// question they have a sensible answer for either way - "is this a `--mux`
/// session" and "did the agent exit" - and a hub that has gone away between
/// the attach and this call should not turn a clean detach into a failure.
fn card_for(run_dir: &Path, scope: &RuntimeScope, session_id: &str) -> Option<wire::SessionCard> {
    let secret = Secrets::read_ctl_at(run_dir, scope).ok()?;
    list_at(run_dir, &secret)
        .ok()?
        .into_iter()
        .find(|card| card.id == session_id)
}

/// A signalled agent is reported as failing, matching what a shell reports
/// for the same death and what `launch::execute` already returns.
fn exit_code(exit: &ExitInfo) -> u8 {
    exit.code
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}

/// What `--mux` would do on this machine: the pairmux it found, or why it
/// could not use one.
///
/// Exists for `--dry-run`, which has to be able to admit that the launch it
/// is describing would be refused - the same promise the adapter check makes
/// a few lines above it.
pub fn mux_status() -> Result<String> {
    mux::find().map(|found| found.label())
}

fn requested_rung(permission: Option<&str>) -> Result<Option<SafetyRung>> {
    permission.map(str::parse::<SafetyRung>).transpose()
}

/// Adds to `spec` the permission flags a shared launch would add, for
/// `--dry-run`.
///
/// A shared launch arms the rung before the hub ever sees the spec, so a dry
/// run that skipped this would print a command line the real run does not
/// spawn - and the permission flag is the one argument a reader checking a
/// shared session most needs to see.
pub fn arm_for_dry_run(spec: &mut LaunchSpec, permission: Option<&str>) -> Result<()> {
    permission::arm_at_launch(spec, requested_rung(permission)?);
    Ok(())
}

/// Whether the user has asked for every session to be shared.
///
/// Unreadable settings answer `false`: a standing preference is not worth
/// failing a launch over, and `alc remote status` reports the real error.
pub fn shares_by_default(store: &Store) -> bool {
    RemoteSettings::load(&store.dir)
        .map(|settings| settings.enabled && settings.auto_share)
        .unwrap_or(false)
}

/// Whether this invocation is one that CAN be shared.
///
/// Sharing needs a terminal on both ends. `--share` says so loudly when
/// there is not one; the standing preference just stays out of the way.
pub fn can_share() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// `doing` names what the user asked for: "sharing a session".
fn require_terminal(doing: &str) -> Result<()> {
    if can_share() {
        return Ok(());
    }
    bail!(
        "{doing} needs an interactive terminal; \
         it cannot be combined with redirected input or output"
    )
}

pub fn run_command(store: &Store, command: RemoteCommand) -> Result<u8> {
    match command {
        RemoteCommand::Status | RemoteCommand::DryRun => {
            let settings = RemoteSettings::load(&store.dir)?;
            let dir = Secrets::run_dir(&store.dir);
            println!("remote control: {}", on_off(settings.enabled));
            print!("share by default: {}", on_off(settings.auto_share));
            // Sharing off makes the preference a no-op; saying so here keeps
            // this block, `alc doctor` and the config screen telling one story.
            if settings.auto_share && !settings.enabled {
                print!(" (inactive; remote control is off)");
            }
            println!();
            println!("bind:           {}", settings.bind);
            let hosts = if settings.allowed_hosts.is_empty() {
                "(no additional names)".to_owned()
            } else {
                settings.allowed_hosts.join(", ")
            };
            println!("also answers to: {hosts}");
            println!(
                "port:           {}",
                if settings.port == 0 {
                    "ephemeral".to_owned()
                } else {
                    settings.port.to_string()
                }
            );
            println!(
                "ceiling:        {} (higher mode requests need `alc confirm`)",
                settings.ceiling_label()
            );
            println!(
                "settings:       {}",
                RemoteSettings::path(&store.dir).display()
            );
            println!(
                "credentials:    {} (values are never printed)",
                dir.display()
            );
            if matches!(command, RemoteCommand::DryRun) {
                println!("\nno socket was bound and no session was started.");
            }
            Ok(0)
        }
        RemoteCommand::Enable | RemoteCommand::Disable => {
            let mut settings = RemoteSettings::load(&store.dir)?;
            settings.enabled = matches!(command, RemoteCommand::Enable);
            settings.save(&store.dir)?;
            println!("remote control: {}", on_off(settings.enabled));
            if !settings.enabled {
                println!(
                    "new shares and tunnels are off. Running hubs and existing links still work."
                );
            }
            Ok(0)
        }
        RemoteCommand::AllowHost { host } => {
            let settings = RemoteSettings::allow_host(&store.dir, &host)?;
            println!("saved allowed hosts: {}", settings.allowed_hosts.join(", "));
            // No hub, or none that can be found, is the common case here:
            // the name is saved and the next hub starts with it.
            for owner in owners(store).unwrap_or_default() {
                if !owner.has(ctl::LIVE_HOSTS_CAPABILITY) {
                    println!(
                        "the hub in runtime {} (alc {}) predates live host changes and answers to the new name \
                         only after it restarts; let its sessions finish, then `alc hub stop`",
                        owner.scope, owner.record.alc
                    );
                    continue;
                }
                match ctl::request_at(&owner.run_dir, &owner.ctl, &ctl::CtlRequest::ReloadHosts) {
                    Ok(_) => println!(
                        "the running hub (runtime {}) answers to it now; its sessions were left running",
                        owner.scope
                    ),
                    Err(error) => eprintln!(
                        "could not update the hub in runtime {}: {error:#}; it picks the name up when it next starts",
                        owner.scope
                    ),
                }
            }
            Ok(0)
        }
        RemoteCommand::Url => {
            let urls = page_urls(store)?;
            if urls.is_empty() {
                return Ok(1);
            }
            for url in urls {
                println!("{url}");
            }
            Ok(0)
        }
        RemoteCommand::Qr => {
            let urls = page_urls(store)?;
            if urls.is_empty() {
                return Ok(1);
            }
            let terminal = qr::Terminal::detect();
            // One explanation for all the loopback links, not one per link.
            let mut loopback = false;
            let mut reachable = false;
            for url in &urls {
                println!("{url}");
                match qr::plan(url, &terminal) {
                    qr::Show::Loopback => loopback = true,
                    qr::Show::Nothing => {}
                    show => {
                        reachable = true;
                        qr::print(&show);
                    }
                }
            }
            if loopback && reachable {
                println!(
                    "the 127.0.0.1 link works on this machine only; a phone needs the other one."
                );
            } else if loopback {
                for line in qr::LOOPBACK_NOTE {
                    println!("{line}");
                }
            }
            Ok(0)
        }
        RemoteCommand::Tunnel(provider) => open_tunnel(store, provider),
        RemoteCommand::AutoShare { on } => {
            let mut settings = RemoteSettings::load(&store.dir)?;
            settings.auto_share = on;
            settings.save(&store.dir)?;
            println!("share every session: {}", on_off(on));
            // `shares_by_default` is `enabled && auto_share`, so promising a
            // shared session here while remote control is off would be a
            // straight untruth - and the user would go looking for the
            // reason in the wrong place.
            if on && !settings.enabled {
                println!(
                    "remote control is off, so nothing shares yet; turn it on with `alc remote on`."
                );
            } else if on {
                println!("`alc <agent>` now shares without --share; `--no-share` opts one out.");
            }
            Ok(0)
        }
        RemoteCommand::Web(command) => run_web(store, command),
        RemoteCommand::RotateTokens => rotate_tokens(&store.dir, ctl::connect, ctl::request_at),
    }
}

/// Rotation targets only the selected runtime. Discovery for listings skips
/// unresponsive hubs, which would be unsafe to interpret as "no hub" here.
fn rotate_tokens(
    config_dir: &Path,
    connect: impl FnOnce(&Path) -> Result<ctl::CtlStream>,
    request: impl Fn(&Path, &str, &ctl::CtlRequest) -> Result<ctl::CtlReply>,
) -> Result<u8> {
    use crate::file_lock::{FileLock, LockTimeout};
    use ctl::{CtlReply, CtlRequest};

    Secrets::require_file_tokens()?;
    let scope = crate::runtime::scope();
    let dir = Secrets::run_dir(config_dir);
    if !dir.try_exists()? {
        settings::ensure_run_dir(config_dir)?;
    }
    let _rotating = settings::lock_rotation(&dir)?;
    let owner =
        match FileLock::acquire_timeout(&dir.join("hub.owner.lock"), std::time::Duration::ZERO) {
            Ok(lock) => Some(lock),
            Err(error) if error.is::<LockTimeout>() => None,
            Err(error) => return Err(error),
        };
    let record = ctl::read_hub_record(config_dir)
        .context("could not check the hub. Treat the old tokens as valid until the hub restarts")?;
    // Older hubs may not take the owner lock. Treat even an unreadable
    // record as a possible owner unless we can prove it has exited.
    let absent = owner.is_some()
        && match &record {
            Some(record) => matches!(ctl::hub_worker(record.process()), crate::wait::Worker::Gone),
            None if ctl::hub_record_path(config_dir).try_exists()? => false,
            None if !ctl::socket_path(config_dir).try_exists()? => true,
            // Unix socket files can survive a crash. Connection refusal proves
            // the listener is gone. A permissions error proves nothing.
            None => connect(config_dir).is_err_and(|error| {
                error.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(
                        io.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                    )
                })
            }),
        };
    if absent {
        Secrets::rotate(config_dir)?;
        println!("rotated the stored control, operator and viewer tokens for runtime {scope}");
        return Ok(0);
    }

    let secret = Secrets::read_ctl_at(&dir, scope);
    if let (Ok(secret), Some(record)) = (&secret, &record)
        && let Ok(CtlReply::Hello {
            instance,
            generation,
            protocol,
            capabilities,
            ..
        }) = request(&dir, secret, &CtlRequest::Hello)
        && instance == record.instance
        && hub::hello_matches_scope(scope, generation.as_deref(), protocol, &capabilities)
        && capabilities
            .iter()
            .any(|cap| cap == ctl::ROTATE_TOKENS_CAPABILITY)
    {
        // A lost acknowledgement could mean the hub already rotated. Never
        // overwrite its new credentials with a second set in that case.
        let reason = match request(&dir, secret, &CtlRequest::RotateTokens) {
            Ok(CtlReply::Ok) => {
                println!(
                    "rotated the control, operator and viewer tokens for runtime {scope}. The running hub now refuses the old tokens and links"
                );
                return Ok(0);
            }
            Ok(CtlReply::Error { message }) => message,
            // request_at also returns hub refusals as ordinary errors.
            Err(error) => format!("{error:#}"),
            Ok(_) => "unexpected rotation reply".to_owned(),
        };
        bail!("{reason}. Treat the old tokens as valid until the hub restarts");
    }

    settings::restricted_dir(&dir)?;
    Secrets::rotate_pages(&dir).context(
        "failed to replace the page tokens. Treat the old tokens as valid until the hub restarts",
    )?;
    bail!(
        "could not update the running hub in runtime {scope}. Only the operator and viewer token files \
         were rotated. Old page tokens and links stay valid until the hub restarts. The control token \
         was kept so you can stop the hub. After its sessions finish, run `alc --runtime {scope} hub stop`, \
         then rotate again with that runtime's executable"
    )
}

/// The local half of the escalation gate.
///
/// Requires terminal input. As with any terminal check, a PTY qualifies.
pub fn confirm(store: &Store, ticket: &str) -> Result<u8> {
    if !std::io::stdin().is_terminal() {
        bail!("`alc confirm` has to be run at a terminal on this machine; that is what it is for");
    }
    let gate = EscalationGate::new(&store.dir)?;
    let (rung, session) = gate.grant(ticket)?;
    if let Some(id) = session {
        println!("granted: {rung} for {id}");
        println!("the page can apply it once, within the next minute.");
    } else {
        eprintln!("warning: this older hub cannot enforce session binding or atomic single use");
        println!("granted: {rung}");
    }
    Ok(0)
}

/// What `alc hub` and the session commands were asked to do.
#[derive(Debug, Clone)]
pub enum HubCommand {
    /// Start a hub, detached unless `foreground`.
    Start {
        foreground: bool,
        bind_lan: bool,
    },
    Stop {
        drain: bool,
        /// Every owner the lookup finds, each drained.
        all: bool,
    },
    Status,
    List {
        json: bool,
    },
    Attach {
        id: String,
    },
    Kill {
        id: String,
    },
    Rename {
        id: String,
        name: String,
    },
}

pub fn run_hub(store: &Store, command: HubCommand) -> Result<u8> {
    match command {
        HubCommand::Start {
            foreground: true,
            bind_lan,
        } => hub::Hub::run(&store.dir, bind_lan),
        HubCommand::Start {
            foreground: false,
            bind_lan,
        } => {
            let secrets = Secrets::load_or_create(&store.dir)?;
            let record = hub::spawn_or_join(&store.dir, &secrets, bind_lan)?;
            println!(
                "hub running on {}:{} (pid {}, runtime {})",
                if record.lan { "0.0.0.0" } else { "127.0.0.1" },
                record.port,
                record.pid,
                crate::runtime::scope()
            );
            Ok(0)
        }
        HubCommand::Stop { all: true, .. } => stop_all(store),
        HubCommand::Stop { drain, all: false } => {
            let owners = owners(store)?;
            let owner = stop_owner(&owners)?;
            ctl::request_at(
                &owner.run_dir,
                &owner.ctl,
                &ctl::CtlRequest::Shutdown { drain },
            )?;
            println!("hub stopped (runtime {})", owner.scope);
            Ok(0)
        }
        HubCommand::Status => {
            let owners = owners(store)?;
            if owners.is_empty() {
                if let Some(record) = ctl::read_hub_record(&store.dir)? {
                    println!(
                        "hub:      not running (a stale record names pid {})",
                        record.pid
                    );
                } else {
                    println!("hub:      not running");
                }
                return Ok(1);
            }
            let settings = RemoteSettings::load(&store.dir)?;
            for owner in &owners {
                println!("runtime:  {}", owner.scope);
                println!(
                    "hub:      running (pid {}, alc {})",
                    owner.record.pid, owner.record.alc
                );
                let urls = owner.page_urls(&settings);
                if urls.is_empty() {
                    println!(
                        "page:     unavailable ({})",
                        unreadable_token_message(&owner.scope)
                    );
                } else {
                    for url in urls {
                        println!("page:     {url}");
                    }
                }
                println!("sessions: {}", list_at(&owner.run_dir, &owner.ctl)?.len());
            }
            Ok(0)
        }
        HubCommand::List { json } => {
            let owners = owners(store)?;
            if owners.is_empty() && crate::runtime::scope_is_explicit() {
                bail!(
                    "no hub is running in runtime {}; start one with `alc hub start`",
                    crate::runtime::scope()
                );
            }
            let sessions = owned_sessions(&owners)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sessions)?);
                return Ok(0);
            }
            let settings = RemoteSettings::load(&store.dir)?;
            for owner in &owners {
                let urls = owner.page_urls(&settings);
                if urls.is_empty() {
                    println!(
                        "page [{}] unavailable ({})",
                        owner.scope,
                        unreadable_token_message(&owner.scope)
                    );
                } else {
                    for url in urls {
                        println!("page [{}] {url}", owner.scope);
                    }
                }
            }
            println!();
            if sessions.is_empty() {
                println!("no shared sessions; start one with `alc <agent> --share`");
                return Ok(0);
            }
            // For a person only: scripts read these rows.
            if std::io::stdout().is_terminal() {
                println!("{SESSION_COLUMNS}");
            }
            for session in &sessions {
                println!("{}", session_row(session));
            }
            Ok(0)
        }
        HubCommand::Attach { id } => {
            require_terminal("attaching to a session")?;
            let owners = owners(store)?;
            let (owner, id) = resolve_owned(&owners, &id)?;
            let (cols, rows) = local::size();
            attach(
                &owner.run_dir,
                &owner.scope,
                &id,
                cols,
                rows,
                Arrival::Reattach,
            )
        }
        HubCommand::Kill { id } => {
            let owners = owners(store)?;
            let (owner, id) = resolve_owned(&owners, &id)?;
            ctl::request_at(
                &owner.run_dir,
                &owner.ctl,
                &ctl::CtlRequest::Kill { id: id.clone() },
            )?;
            println!("stopped {id}");
            Ok(0)
        }
        HubCommand::Rename { id, name } => {
            let owners = owners(store)?;
            let (owner, id) = resolve_owned(&owners, &id)?;
            ctl::request_at(
                &owner.run_dir,
                &owner.ctl,
                &ctl::CtlRequest::Rename {
                    id: id.clone(),
                    name: name.clone(),
                },
            )?;
            println!("{id} is now '{name}'");
            Ok(0)
        }
    }
}

struct Owner {
    scope: crate::runtime::RuntimeScope,
    run_dir: PathBuf,
    record: ctl::HubRecord,
    ctl: String,
    operator: Option<String>,
    /// What the hub said it can do, from the hello that found it.
    capabilities: Vec<String>,
}

impl Owner {
    fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|value| value == capability)
    }

    fn page_urls(&self, settings: &RemoteSettings) -> Vec<String> {
        let Some(operator) = &self.operator else {
            return Vec::new();
        };
        let mut urls = vec![server::page_url(
            self.record.port,
            operator,
            self.record.lan,
        )];
        // Legacy keeps the tunnel links it has always advertised. A tunnel
        // without a port cannot distinguish generations, so a generation only
        // advertises names when it owns the configured listener.
        if matches!(self.scope, crate::runtime::RuntimeScope::Legacy)
            || self.record.port == settings.port
        {
            for host in &settings.allowed_hosts {
                if !host.starts_with("*.") {
                    urls.push(format!("https://{host}/#k={operator}"));
                }
            }
        }
        urls
    }
}

/// A management lookup reads owners' existing state, never creates tokens in
/// a dormant namespace. The explicit selector narrows a lookup; otherwise
/// Legacy and all retained generations participate, including id ambiguity.
fn owners(store: &Store) -> Result<Vec<Owner>> {
    let scopes = if crate::runtime::scope_is_explicit() {
        vec![crate::runtime::scope().clone()]
    } else {
        crate::runtime::discover_scopes(&store.dir)?
    };
    let mut owners = Vec::new();
    for scope in scopes {
        let run_dir = crate::runtime::run_dir_for(&store.dir, &scope);
        let Some(record) = ctl::read_hub_record_at(&run_dir)? else {
            continue;
        };
        let Ok(ctl_secret) = Secrets::read_ctl_at(&run_dir, &scope) else {
            continue;
        };
        let Ok(ctl::CtlReply::Hello {
            alc,
            instance,
            port,
            pid,
            generation,
            protocol,
            capabilities,
        }) = ctl::request_at(&run_dir, &ctl_secret, &ctl::CtlRequest::Hello)
        else {
            continue;
        };
        if instance != record.instance
            || !hub::hello_matches_scope(&scope, generation.as_deref(), protocol, &capabilities)
        {
            continue;
        }
        let operator = Secrets::read_operator_at(&run_dir, &scope).ok();
        owners.push(Owner {
            scope,
            run_dir,
            ctl: ctl_secret,
            operator,
            capabilities,
            record: ctl::HubRecord {
                alc,
                port,
                pid,
                generation,
                protocol,
                ..record
            },
        });
    }
    Ok(owners)
}

/// `alc hub stop --all`: drains every owner the lookup finds, carrying on
/// past one that fails so a single wedged hub does not keep the rest alive.
fn stop_all(store: &Store) -> Result<u8> {
    let owners = owners(store)?;
    if owners.is_empty() {
        println!("no hub is running; nothing to stop");
        return Ok(0);
    }
    let mut failed = 0;
    for owner in &owners {
        let sessions = list_at(&owner.run_dir, &owner.ctl)
            .map(|cards| {
                cards
                    .iter()
                    .filter(|card| card.state == wire::SessionState::Running)
                    .count()
            })
            .unwrap_or(0);
        match ctl::request_at(
            &owner.run_dir,
            &owner.ctl,
            &ctl::CtlRequest::Shutdown { drain: true },
        ) {
            Ok(_) => println!(
                "hub stopped (runtime {}, {sessions} session(s) ended)",
                owner.scope
            ),
            Err(error) => {
                failed += 1;
                eprintln!(
                    "could not stop the hub in runtime {}: {error:#}",
                    owner.scope
                );
            }
        }
    }
    Ok(u8::from(failed > 0))
}

fn stop_owner(owners: &[Owner]) -> Result<&Owner> {
    match owners {
        [owner] => Ok(owner),
        [] => bail!("no hub is running; start one with `alc hub start`"),
        _ => {
            let names = owners
                .iter()
                .map(|owner| owner.scope.identity())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "more than one hub is running ({names}); choose one with --runtime <id|legacy>, or stop them all with --all; none were stopped"
            )
        }
    }
}

#[derive(serde::Serialize)]
struct OwnedSession {
    #[serde(flatten)]
    card: wire::SessionCard,
    runtime: String,
}

fn owned_sessions(owners: &[Owner]) -> Result<Vec<OwnedSession>> {
    let mut sessions = Vec::new();
    for owner in owners {
        for card in list_at(&owner.run_dir, &owner.ctl)? {
            sessions.push(OwnedSession {
                card,
                runtime: owner.scope.identity().to_owned(),
            });
        }
    }
    Ok(sessions)
}

/// What the columns of `session_row` are, at its widths.
const SESSION_COLUMNS: &str =
    "SESSION                AGENT    STATE     PERMISSION MUX    RUNTIME      FOLDER";

/// One row of `alc sessions`. The format is a script-facing contract kept
/// exactly as it always was: whitespace-separated columns with the process
/// state (`running` or `exited`) and the bare rung (or `-`). The agent's
/// activity and how much is known about the mode (`permission.confidence`)
/// are in `--json` only.
fn session_row(session: &OwnedSession) -> String {
    let card = &session.card;
    let state = match card.state {
        wire::SessionState::Running => "running",
        wire::SessionState::Exited => "exited",
    };
    format!(
        "{:<22} {:<8} {:<9} {:<10} {:<6} {:<12} {}",
        card.id,
        card.agent,
        state,
        card.permission
            .rung
            .map(|rung| rung.to_string())
            .unwrap_or_else(|| "-".to_owned()),
        if card.mux.is_some() { "mux" } else { "-" },
        session.runtime,
        card.cwd
    )
}

fn list_at(run_dir: &Path, ctl_secret: &str) -> Result<Vec<wire::SessionCard>> {
    match ctl::request_at(run_dir, ctl_secret, &ctl::CtlRequest::List)? {
        ctl::CtlReply::Sessions { sessions } => Ok(sessions),
        other => bail!("the hub answered a list with {other:?}"),
    }
}

struct CollectedPages {
    urls: Vec<String>,
    unreadable: Vec<RuntimeScope>,
}

/// Splits running hubs into the links that can be shown and the runtimes whose
/// operator token could not be read, so callers never mistake an unreadable
/// token for "no links".
fn collect_page_urls(owners: &[Owner], settings: &RemoteSettings) -> CollectedPages {
    let mut urls = Vec::new();
    let mut unreadable = Vec::new();
    for owner in owners {
        if owner.operator.is_none() {
            unreadable.push(owner.scope.clone());
        } else {
            urls.extend(owner.page_urls(settings));
        }
    }
    CollectedPages { urls, unreadable }
}

/// One wording for a running hub whose page token cannot be read, shared by
/// `remote url`, `remote qr`, `remote tunnel`, `hub status` and `sessions` so
/// they cannot drift.
fn unreadable_token_message(scope: &RuntimeScope) -> String {
    format!(
        "could not read the page token for runtime {scope}; `alc --runtime {scope} remote token --rotate` makes a fresh one"
    )
}

/// Each page is paired with the token of its real owner.
pub(crate) fn page_urls(store: &Store) -> Result<Vec<String>> {
    let owners = owners(store)?;
    if owners.is_empty() {
        bail!("no hub is running; start one with `alc <agent> --share`");
    }
    let settings = RemoteSettings::load(&store.dir)?;
    let collected = collect_page_urls(&owners, &settings);
    for scope in &collected.unreadable {
        eprintln!("{}", unreadable_token_message(scope));
    }
    Ok(collected.urls)
}

/// `alc remote tunnel`: finds the hub, makes sure it can take a new name
/// while running, and hands over to the tunnel.
fn open_tunnel(store: &Store, provider: TunnelProvider) -> Result<u8> {
    let settings = RemoteSettings::load(&store.dir)?;
    if !settings.enabled {
        bail!("remote control is turned off; run `alc remote on` to enable it");
    }
    // Before any hub is started or asked anything: a missing program is the
    // likeliest failure, and its answer is an install command.
    let program = tunnel::find(provider)?;

    let mut found = owners(store)?;
    if found.is_empty() {
        // A tunnel to nothing is useless, and starting the hub here is what
        // `alc <agent> --share` would do anyway. No extra LAN request:
        // a configured LAN bind still applies.
        let secrets = Secrets::load_or_create(&store.dir)?;
        hub::spawn_or_join(&store.dir, &secrets, false)?;
        found = owners(store)?;
    }
    let owner = match found.as_slice() {
        [owner] => owner,
        [] => bail!("no hub is running and none could be started; try `alc hub start`"),
        _ => {
            let names = found
                .iter()
                .map(|owner| format!("{} (port {})", owner.scope.identity(), owner.record.port))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "more than one hub is running ({names}); choose the one to put on the tunnel with \
                 --runtime <id|legacy>"
            )
        }
    };
    if !owner.has(ctl::LIVE_HOSTS_CAPABILITY) {
        bail!(
            "the running hub (alc {}, runtime {}) cannot answer to a new name without restarting, and a \
             tunnel to it would only show \"forbidden\"; let its sessions finish, run `alc hub stop`, \
             and run this again",
            owner.record.alc,
            owner.scope
        );
    }
    let Some(operator) = owner.operator.clone() else {
        bail!("{}", unreadable_token_message(&owner.scope));
    };
    tunnel::run(
        provider,
        &program,
        &tunnel::Target {
            run_dir: owner.run_dir.clone(),
            ctl: owner.ctl.clone(),
            port: owner.record.port,
            operator,
            scope: owner.scope.to_string(),
        },
    )
}

fn resolve_owned<'a>(owners: &'a [Owner], prefix: &str) -> Result<(&'a Owner, String)> {
    let sessions = owned_sessions(owners)?;
    let id = id::resolve_prefix(sessions.iter().map(|session| &session.card.id), prefix)?;
    let session = sessions
        .iter()
        .find(|session| session.card.id == id)
        .context("the session disappeared while looking up its owner")?;
    let owner = owners
        .iter()
        .find(|owner| owner.scope.identity() == session.runtime)
        .context("the session's owner disappeared")?;
    Ok((owner, id))
}

fn run_web(store: &Store, command: WebCommand) -> Result<u8> {
    let folder = web::WebDir::new(&store.dir);
    folder.scaffold()?;
    match command {
        WebCommand::Path => {
            println!("{}", folder.root().display());
            Ok(0)
        }
        WebCommand::Check => {
            let problems = folder.check();
            if problems.is_empty() {
                let (settings, _) = folder.load_settings();
                let mods = folder.mods(&settings);
                let on = mods.iter().filter(|info| info.enabled).count();
                println!(
                    "ok: {} mod(s), {on} on; {} theme(s); {}",
                    mods.len(),
                    folder.themes().len(),
                    folder.root().display()
                );
                return Ok(0);
            }
            for problem in &problems {
                println!("problem: {problem}");
            }
            Ok(1)
        }
        WebCommand::List => {
            let (settings, error) = folder.load_settings();
            if let Some(error) = &error {
                println!("problem: {error} (no mods load until it is fixed)");
            }
            let mods = folder.mods(&settings);
            if mods.is_empty() {
                println!("no mods in {}", folder.root().join("mods").display());
            }
            for info in &mods {
                let state = if info.error.is_some() {
                    "error"
                } else if info.enabled && error.is_none() {
                    "on"
                } else {
                    "off"
                };
                let source =
                    fs::read_to_string(folder.root().join("mods").join(&info.id).join("SOURCE"))
                        .map(|text| format!("  from {}", text.trim()))
                        .unwrap_or_default();
                println!("{:<5} {:<24} {}{source}", state, info.id, info.name);
                if let Some(problem) = &info.error {
                    println!("      {problem}");
                }
            }
            for theme in folder.themes() {
                println!("theme {:<24} {}", theme.id, theme.name);
            }
            Ok(0)
        }
        WebCommand::Install {
            source,
            name,
            enable,
            force,
        } => {
            let source = web_install::Source::parse(&source)?;
            println!("fetching {}", source.label());
            let bundle = web_install::fetch(&source, name.as_deref())?;
            let installed = web_install::install(&folder, &bundle, &source.label(), enable, force)?;
            for id in &installed.mods {
                println!(
                    "installed mods/{id} ({})",
                    if enable { "on" } else { "off" }
                );
            }
            for id in &installed.themes {
                println!("installed themes/{id}.json");
            }
            for id in &installed.layouts {
                println!("installed layouts/{id}.json");
            }
            if !enable && !installed.mods.is_empty() {
                println!(
                    "\nmods run with the page's link and are not sandboxed; read them first:\n  {}\nthen turn one on with `alc remote web enable <id>` or the switch in Studio",
                    folder.root().join("mods").display()
                );
                if let Some(id) = installed.layouts.first() {
                    println!(
                        "or apply a layout with its mods in one go: `alc remote web layout apply {id} --enable-mods`"
                    );
                }
            } else if let Some(id) = installed.layouts.first() {
                println!("apply one with `alc remote web layout apply {id}`");
            }
            Ok(0)
        }
        WebCommand::Enable(id) => {
            ensure_mod(&folder, &id)?;
            folder.set_enabled(&id, true)?;
            println!("mods/{id} is on; open pages offer a reload");
            Ok(0)
        }
        WebCommand::Disable(id) => {
            ensure_mod(&folder, &id)?;
            folder.set_enabled(&id, false)?;
            println!("mods/{id} is off");
            Ok(0)
        }
        WebCommand::Remove(id) => {
            folder.remove_mod(&id)?;
            println!("removed mods/{id}");
            Ok(0)
        }
        WebCommand::New { id, template, name } => {
            folder.create_mod(&id, &template, name.as_deref())?;
            let dir = folder.root().join("mods").join(&id);
            println!(
                "created {} from the `{template}` template; it is on",
                dir.display()
            );
            println!("edit mod.js, then run `alc remote web check`; open pages offer a reload");
            Ok(0)
        }
        WebCommand::Catalog => {
            let catalog = folder.catalog();
            let mark = |installed: bool| if installed { "installed" } else { "" };
            println!("mods (alc remote web add <id>):");
            for entry in &catalog.mods {
                println!(
                    "  {:<18} {:<10} {}",
                    entry.id,
                    mark(entry.installed),
                    entry.description
                );
            }
            println!("layouts (alc remote web add <id>, then layout apply <id>):");
            for entry in &catalog.layouts {
                println!(
                    "  {:<18} {:<10} {}",
                    entry.id,
                    mark(entry.installed),
                    entry.description
                );
            }
            println!("themes:");
            for entry in &catalog.themes {
                println!(
                    "  {:<18} {:<10} {}",
                    entry.id,
                    mark(entry.installed),
                    entry.name
                );
            }
            println!("templates (alc remote web new <id> --template <template>):");
            for entry in &catalog.templates {
                println!("  {:<18} {}", entry.id, entry.description);
            }
            Ok(0)
        }
        WebCommand::Add { id, force } => {
            let catalog = folder.catalog();
            let kind = if catalog.mods.iter().any(|entry| entry.id == id) {
                web::CatalogKind::Mod
            } else if catalog.layouts.iter().any(|entry| entry.id == id) {
                web::CatalogKind::Layout
            } else if catalog.themes.iter().any(|entry| entry.id == id) {
                web::CatalogKind::Theme
            } else {
                anyhow::bail!(
                    "alc ships nothing called `{id}`; `alc remote web catalog` lists what it does"
                );
            };
            folder.install_official(kind, &id, force)?;
            match kind {
                web::CatalogKind::Mod => {
                    println!("installed mods/{id} (on); open pages offer a reload")
                }
                web::CatalogKind::Layout => println!(
                    "installed layouts/{id}.json; apply it with `alc remote web layout apply {id}`"
                ),
                web::CatalogKind::Theme => println!("installed themes/{id}.json"),
            }
            Ok(0)
        }
        WebCommand::Layouts => {
            let layouts = folder.layouts();
            let (settings, _) = folder.load_settings();
            if layouts.is_empty() {
                println!(
                    "no layouts in {}; `alc remote web catalog` lists official ones",
                    folder.root().join("layouts").display()
                );
            }
            for info in &layouts {
                let active = if settings.active_layout.as_deref() == Some(info.id.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "{active} {:<20} {}  [{}]{}",
                    info.id,
                    info.def.name,
                    info.def.mods.join(", "),
                    if info.legacy { "  (packages/)" } else { "" }
                );
                if let Some(error) = &info.error {
                    println!("    problem: {error}");
                }
            }
            Ok(0)
        }
        WebCommand::ApplyLayout { id, enable_mods } => {
            let applied = folder.apply_layout(&id, enable_mods)?;
            if !applied.applied {
                println!(
                    "not applied: layout {id} needs mods that were installed from elsewhere and are off:"
                );
                for item in &applied.review {
                    println!("  mods/{}  from {}", item.id, item.source);
                }
                println!(
                    "they run with the page's link and are not sandboxed; read them in\n  {}\nthen run `alc remote web layout apply {id} --enable-mods`",
                    folder.root().join("mods").display()
                );
                return Ok(1);
            }
            for mod_id in &applied.installed {
                println!("installed official mods/{mod_id}");
            }
            for item in &applied.review {
                println!("turned on mods/{} (from {})", item.id, item.source);
            }
            for mod_id in &applied.missing {
                println!("problem: the layout needs mods/{mod_id}, which is not installed");
            }
            println!(
                "applied layout {id}; open pages pick it up{}",
                if applied.reload {
                    " and offer a reload"
                } else {
                    ""
                }
            );
            Ok(0)
        }
        WebCommand::ResetLayout => {
            folder.reset_layout()?;
            println!("back to the default layout; open pages pick it up");
            Ok(0)
        }
        WebCommand::RemoveLayout(id) => {
            folder.remove_layout(&id)?;
            println!("removed layout {id}");
            Ok(0)
        }
    }
}

fn ensure_mod(folder: &web::WebDir, id: &str) -> Result<()> {
    let (settings, _) = folder.load_settings();
    if !folder.mods(&settings).iter().any(|info| info.id == id) {
        anyhow::bail!("there is no mods/{id}; `alc remote web list` shows what is installed");
    }
    Ok(())
}

/// What `alc doctor` should say about remote control.
///
/// Rows, not verdicts, except for genuine problems: a user
/// who never turns this on must not start seeing a failing doctor because
/// the feature exists.
pub struct RemoteReport {
    pub rows: Vec<(&'static str, String)>,
    /// `(subject, problem, fix)` for conditions that are actually
    /// wrong rather than merely worth knowing.
    pub issues: Vec<(&'static str, String, String)>,
}

pub fn report(store: &Store) -> RemoteReport {
    let mut rows = Vec::new();
    let mut issues = Vec::new();

    let settings = match RemoteSettings::load(&store.dir) {
        Ok(settings) => settings,
        Err(error) => {
            issues.push((
                "remote.toml",
                error.to_string(),
                "fix or delete the file; a malformed one is never silently defaulted,                  because these values are a security posture"
                    .to_owned(),
            ));
            return RemoteReport { rows, issues };
        }
    };

    rows.push(("sharing", on_off(settings.enabled).to_owned()));
    // Reported as what a launch would actually do rather than as the raw
    // field: with sharing off, `auto_share = true` shares nothing, and a
    // bare "on" here would send the reader hunting for a different cause.
    rows.push((
        "share by default",
        match (settings.enabled, settings.auto_share) {
            (false, true) => "on (inactive; sharing is off)".to_owned(),
            (_, auto_share) => on_off(auto_share).to_owned(),
        },
    ));
    rows.push(("bind", settings.bind.to_string()));
    if !settings.allowed_hosts.is_empty() {
        rows.push(("also answers to", settings.allowed_hosts.join(", ")));
    }
    rows.push(("ceiling", settings.ceiling_label()));
    if settings.max_permission.parse::<SafetyRung>().is_err() {
        issues.push((
            "remote.toml",
            format!("permission ceiling: {}", settings.ceiling_label()),
            "set max_permission to plan, ask, auto-edit, auto or full and restart the hub"
                .to_owned(),
        ));
    }
    // A row, never an issue. `--mux` is opt-in, so a user who never types it
    // must not start seeing a failing `alc doctor` because the feature exists
    // - the same rule the agent binaries and the local models follow.
    rows.push((
        "pairmux",
        match mux::find_or_installed() {
            Ok(found) => format!("{} · `--mux` available", found.label()),
            // A row says what is there and the one thing that fixes it, not
            // all a launch would be told: what dropping the flag costs is the
            // right length for the moment they typed it and the wrong length
            // for a status line they did not ask for.
            Err(installed) => match installed {
                Some((found, fix)) => mux::too_old_row(&found, &fix),
                None => format!(
                    "not found · `--mux` needs pairmux {}.{}.{} or newer \
                     (`uv tool install pairmux`)",
                    mux::MIN_VERSION.0,
                    mux::MIN_VERSION.1,
                    mux::MIN_VERSION.2
                ),
            },
        },
    ));

    match ctl::read_hub_record(&store.dir) {
        Ok(Some(record)) => {
            rows.push((
                "hub",
                format!(
                    "pid {} · alc {} · http://127.0.0.1:{}/",
                    record.pid, record.alc, record.port
                ),
            ));
            // A hub outlives the binary that started it, and `alc update`
            // replaces that binary without stopping it. The hub is what
            // actually launches a shared session, from a request this build
            // serialised, so a version apart is a launch neither half fully
            // understands - and the half that loses is the newer one, whose
            // added fields the older hub drops in silence.
            if record.alc != env!("CARGO_PKG_VERSION") {
                issues.push((
                    "hub",
                    format!(
                        "it is alc {}, but this is alc {}; it would launch a shared session from the older build",
                        record.alc,
                        env!("CARGO_PKG_VERSION")
                    ),
                    "alc hub stop".to_owned(),
                ));
            }
        }
        _ => rows.push(("hub", "not running".to_owned())),
    }

    // Where to change any of the above. Without it `alc doctor` reports the
    // sharing posture and leaves the reader with no next step.
    rows.push((
        "settings",
        format!(
            "{} (or `alc config`)",
            RemoteSettings::path(&store.dir).display()
        ),
    ));

    let dir = Secrets::run_dir(&store.dir);
    rows.push(("credentials", dir.display().to_string()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["ctl.token", "operator.token", "viewer.token"] {
            let path = dir.join(name);
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                issues.push((
                    "remote token",
                    format!(
                        "{} is mode {mode:o}; other accounts can read it",
                        path.display()
                    ),
                    format!("chmod 600 {}", path.display()),
                ));
            }
        }
        if let Ok(metadata) = std::fs::metadata(&dir) {
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                issues.push((
                    "remote dir",
                    format!("{} is mode {mode:o}", dir.display()),
                    format!("chmod 700 {}", dir.display()),
                ));
            }
        }
    }

    RemoteReport { rows, issues }
}

pub(crate) fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::caps::{Confidence, SafetyRung};
    use crate::remote::permission::PermState;

    #[test]
    fn rotation_sweeps_only_direct_staging_directories() {
        let _lock = settings::tests::lock();
        let temp = tempfile::tempdir().unwrap();
        let dir = settings::ensure_run_dir(temp.path()).unwrap();
        let stale = tempfile::Builder::new()
            .prefix(".rotate-")
            .tempdir_in(&dir)
            .unwrap()
            .keep();
        fs::write(stale.join("operator.old"), "old").unwrap();
        fs::write(stale.join("viewer.token"), "new").unwrap();
        let keep = [
            "other/.rotate-aB1cD2",
            ".rotate-",
            ".rotate-archive",
            ".rotate-aB1cD2.saved",
            "other.rotate-aB1cD2",
        ];
        for name in keep {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        fs::write(dir.join(".rotate-fIle01"), "ordinary file").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(dir.join("other"), dir.join(".rotate-LiNk01")).unwrap();
            symlink(dir.join("other"), stale.join("nested")).unwrap();
        }

        rotate_tokens(temp.path(), ctl::connect, ctl::request_at).unwrap();
        assert!(!stale.exists());
        for name in keep {
            assert!(dir.join(name).is_dir(), "{name}");
        }
        assert!(dir.join(".rotate-fIle01").is_file());
        #[cfg(unix)]
        assert!(dir.join(".rotate-LiNk01").is_symlink());
    }

    #[test]
    fn a_refused_socket_is_stale_only_with_a_free_owner_lock() {
        use std::io::{Error, ErrorKind};
        let _lock = settings::tests::lock();
        for (busy, kind) in [
            (false, ErrorKind::ConnectionRefused),
            (false, ErrorKind::PermissionDenied),
            (true, ErrorKind::ConnectionRefused),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let old = Secrets::load_or_create(temp.path()).unwrap();
            let dir = Secrets::run_dir(temp.path());
            fs::write(ctl::socket_path(temp.path()), []).unwrap();
            let _owner = busy
                .then(|| crate::file_lock::FileLock::acquire(&dir.join("hub.owner.lock")).unwrap());
            let rotate = rotate_tokens(
                temp.path(),
                |_| {
                    assert!(!busy);
                    Err(Error::from(kind)).context("could not connect")
                },
                |_, _, _| panic!("no record to authenticate"),
            );
            let new = Secrets::load_or_create(temp.path()).unwrap();
            if busy || kind == ErrorKind::PermissionDenied {
                assert!(
                    rotate
                        .unwrap_err()
                        .to_string()
                        .contains("until the hub restarts")
                );
                assert_eq!(old.ctl, new.ctl);
            } else {
                assert_eq!(rotate.unwrap(), 0);
                assert_ne!(old.ctl, new.ctl);
                assert_ne!(old.operator, new.operator);
                assert_ne!(old.viewer, new.viewer);
            }
        }
    }

    #[test]
    fn rotation_reports_the_hubs_refusal_before_the_warning() {
        use ctl::{CtlReply, CtlRequest};
        let _lock = settings::tests::lock();
        let temp = tempfile::tempdir().unwrap();
        let old = Secrets::load_or_create(temp.path()).unwrap();
        let record = serde_json::json!({
            "pid": std::process::id(), "port": 9876, "instance": "mine", "alc": "test"
        });
        fs::write(ctl::hub_record_path(temp.path()), record.to_string()).unwrap();
        let message = "ALC_REMOTE_OPERATOR pins a remote-control token";
        for raw in [true, false] {
            let result = rotate_tokens(temp.path(), ctl::connect, |_, secret, op| {
                assert_eq!(secret, old.ctl);
                match op {
                    CtlRequest::Hello => Ok(CtlReply::Hello {
                        alc: "test".into(),
                        instance: "mine".into(),
                        port: 9876,
                        pid: std::process::id(),
                        generation: None,
                        protocol: ctl::PROTOCOL,
                        capabilities: vec![ctl::ROTATE_TOKENS_CAPABILITY.to_owned()],
                    }),
                    CtlRequest::RotateTokens if raw => Ok(CtlReply::Error {
                        message: message.into(),
                    }),
                    CtlRequest::RotateTokens => bail!("{message}"),
                    _ => panic!("unexpected request"),
                }
            });
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.starts_with(message), "{error}");
            assert!(error.ends_with("until the hub restarts"), "{error}");
            assert!(!error.contains(&old.operator));
            assert_eq!(
                Secrets::load_or_create(temp.path()).unwrap().operator,
                old.operator
            );
        }
    }

    #[test]
    fn rotation_negotiates_with_the_selected_owner_using_the_old_control_token() {
        use ctl::{CtlReply, CtlRequest};
        let _lock = settings::tests::lock();
        for capable in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let dir = Secrets::run_dir(temp.path());
            let old = Secrets::load_or_create(temp.path()).unwrap();
            let guard = request::Guard::new(Vec::new(), old.clone());
            let record = serde_json::json!({
                "pid": std::process::id(), "port": 9876, "instance": "mine", "alc": "test"
            });
            fs::write(ctl::hub_record_path(temp.path()), record.to_string()).unwrap();
            let result = rotate_tokens(temp.path(), ctl::connect, |run_dir, secret, op| {
                assert_eq!(run_dir, dir);
                assert!(guard.accepts_ctl(secret));
                match op {
                    CtlRequest::Hello => Ok(CtlReply::Hello {
                        alc: "test".into(),
                        instance: "mine".into(),
                        port: 9876,
                        pid: std::process::id(),
                        generation: None,
                        protocol: ctl::PROTOCOL,
                        capabilities: if capable {
                            vec![ctl::ROTATE_TOKENS_CAPABILITY.to_owned()]
                        } else {
                            vec![]
                        },
                    }),
                    CtlRequest::RotateTokens if capable => {
                        guard.rotate(temp.path())?;
                        Ok(CtlReply::Ok)
                    }
                    _ => panic!("unexpected request"),
                }
            });
            let new = Secrets::load_or_create(temp.path()).unwrap();
            assert_ne!(old.operator, new.operator);
            assert_ne!(old.viewer, new.viewer);
            assert!(guard.accepts_ctl(&new.ctl));
            if capable {
                assert_eq!(result.unwrap(), 0);
                assert!(!guard.accepts_ctl(&old.ctl));
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("until the hub restarts")
                );
                assert_eq!(old.ctl, new.ctl);
            }
        }
    }

    fn owned(permission: PermState) -> OwnedSession {
        OwnedSession {
            card: wire::SessionCard {
                id: "claude-ABCDEFGHJK".to_owned(),
                name: "claude@work".to_owned(),
                agent: "claude".to_owned(),
                provider: "anthropic".to_owned(),
                provider_kind: "anthropic".to_owned(),
                model: None,
                effort: None,
                cwd: "/work".to_owned(),
                pid: Some(42),
                state: wire::SessionState::Running,
                activity: None,
                exit: None,
                cols: 80,
                rows: 24,
                viewers: 0,
                started_at: 1,
                unsandboxed: false,
                permission,
                mux: None,
                fitted: false,
            },
            runtime: "default".to_owned(),
        }
    }

    #[test]
    fn the_keys_line_only_offers_help_when_the_quiet_client_has_it() {
        let keys = |version| {
            mux_keys(&mux::Found {
                binary: PathBuf::from("pairmux"),
                version,
            })
        };
        assert_eq!(
            keys((1, 11, 3)),
            "  keys  ctrl-b then d detaches (pairmux 1.11.3); the session keeps running"
        );
        assert_eq!(
            keys((1, 12, 0)),
            "  keys  ctrl-b then d detaches, ctrl-b then ? lists the keys (pairmux 1.12.0); the session keeps running"
        );
    }

    #[test]
    fn the_headings_stand_over_their_columns() {
        let mut session = owned(PermState::unknown());
        session.card.mux = Some(mux::Mux::for_session(&session.card.id, Path::new("/r")).unwrap());
        let row = session_row(&session);
        for (heading, value) in [
            ("SESSION", "claude-ABCDEFGHJK"),
            ("AGENT", "claude "),
            ("STATE", "running"),
            ("PERMISSION", "- "),
            ("MUX", "mux"),
            ("RUNTIME", "default"),
            ("FOLDER", "/work"),
        ] {
            let at = SESSION_COLUMNS.find(heading).unwrap();
            assert!(row[at..].starts_with(value), "{heading}: {row}");
        }
    }

    #[test]
    fn activity_is_in_json_and_the_table_still_says_running() {
        let mut session = owned(PermState::unknown());
        session.card.mux = Some(mux::Mux::for_session(&session.card.id, Path::new("/r")).unwrap());
        for (activity, word) in [
            (wire::AgentActivity::Working, "working"),
            (wire::AgentActivity::Idle, "idle"),
            (wire::AgentActivity::Blocked, "blocked"),
        ] {
            session.card.activity = Some(activity);
            assert_eq!(
                session_row(&session),
                "claude-ABCDEFGHJK      claude   running   -          mux    default      /work"
            );
            let json = serde_json::to_value(&session).unwrap();
            assert_eq!(json["state"], "running");
            assert_eq!(json["activity"], word);
        }
    }

    /// `alc hub sessions` prints the same whitespace-separated table it always
    /// did: the bare rung whatever the confidence, so a script splitting on
    /// whitespace reads the same columns. The confidence is in `--json`.
    #[test]
    fn the_sessions_table_keeps_its_columns_whatever_the_confidence() {
        let state = |confidence| PermState {
            rung: Some(SafetyRung::AutoEdit),
            native: None,
            confidence,
        };
        let expected = format!(
            "{:<22} {:<8} {:<9} {:<10} {:<6} {:<12} {}",
            "claude-ABCDEFGHJK", "claude", "running", "auto-edit", "-", "default", "/work"
        );
        for confidence in [
            Confidence::Launched,
            Confidence::Reported,
            Confidence::Assumed,
        ] {
            assert_eq!(session_row(&owned(state(confidence))), expected);
        }
        assert_eq!(
            session_row(&owned(state(Confidence::Launched))),
            "claude-ABCDEFGHJK      claude   running   auto-edit  -      default      /work"
        );
        assert_eq!(
            session_row(&owned(PermState::unknown())),
            "claude-ABCDEFGHJK      claude   running   -          -      default      /work"
        );
        let json = serde_json::to_value(owned(state(Confidence::Launched))).unwrap();
        assert_eq!(json["permission"]["confidence"], "launched");
        assert_eq!(json["permission"]["rung"], "auto-edit");
    }

    fn owner(scope: RuntimeScope, port: u16, operator: Option<&str>) -> Owner {
        Owner {
            scope,
            run_dir: PathBuf::from("/run"),
            record: ctl::HubRecord {
                pid: 42,
                started: None,
                port,
                instance: "inst".to_owned(),
                alc: "test".to_owned(),
                generation: None,
                protocol: ctl::PROTOCOL,
                lan: false,
                #[cfg(not(unix))]
                ctl_port: 0,
            },
            ctl: "ctl-secret".to_owned(),
            operator: operator.map(str::to_owned),
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn collect_page_urls_separates_readable_links_from_unreadable_runtimes() {
        let settings = RemoteSettings::default();
        let gen_scope = RuntimeScope::parse("0123456789ab").unwrap();

        let empty = collect_page_urls(&[], &settings);
        assert!(empty.urls.is_empty());
        assert!(empty.unreadable.is_empty());

        let all_readable = collect_page_urls(
            &[
                owner(RuntimeScope::Legacy, 8787, Some("tok-a")),
                owner(gen_scope.clone(), 8788, Some("tok-b")),
            ],
            &settings,
        );
        assert_eq!(
            all_readable.urls,
            vec![
                "http://127.0.0.1:8787/#k=tok-a",
                "http://127.0.0.1:8788/#k=tok-b",
            ]
        );
        assert!(all_readable.unreadable.is_empty());

        let mixed = collect_page_urls(
            &[
                owner(RuntimeScope::Legacy, 8787, Some("tok-a")),
                owner(gen_scope.clone(), 8788, None),
            ],
            &settings,
        );
        assert_eq!(mixed.urls, vec!["http://127.0.0.1:8787/#k=tok-a"]);
        assert_eq!(mixed.unreadable, vec![gen_scope.clone()]);

        let all_unreadable = collect_page_urls(
            &[
                owner(RuntimeScope::Legacy, 8787, None),
                owner(gen_scope.clone(), 8788, None),
            ],
            &settings,
        );
        assert!(all_unreadable.urls.is_empty());
        assert_eq!(
            all_unreadable.unreadable,
            vec![RuntimeScope::Legacy, gen_scope]
        );
    }

    #[test]
    fn unreadable_token_message_always_qualifies_the_runtime() {
        let gen_scope = RuntimeScope::parse("0123456789ab").unwrap();

        assert_eq!(
            unreadable_token_message(&RuntimeScope::Legacy),
            "could not read the page token for runtime legacy; `alc --runtime legacy remote token --rotate` makes a fresh one"
        );
        assert_eq!(
            unreadable_token_message(&gen_scope),
            "could not read the page token for runtime 0123456789ab; `alc --runtime 0123456789ab remote token --rotate` makes a fresh one"
        );
    }
}
