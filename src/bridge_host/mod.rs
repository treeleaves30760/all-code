//! alc's background bridge: the Codex adapter as a process of its own.
//!
//! Claude Code runs background sessions - agent view, `claude --bg`, `←` on an
//! empty prompt - under a supervisor that outlives the terminal and the `alc`
//! that started them. An adapter living inside that `alc` died with it, on a
//! port the next launch could not know. So for Claude Code the adapter is one
//! detached `alc bridge serve` per configuration directory: loopback only, a
//! port chosen once and kept, a token on every model request, started on
//! demand by a launch or by the `apiKeyHelper` inside any session, and gone
//! after an hour with nothing to do. Other agents using an alc adapter
//! on a Codex profile keep it in the session process.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};

use crate::config::{Provider, Store};

pub(crate) mod files;
mod observer_auth;
mod serve;

pub(crate) use serve::run as serve;

const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const STALE_LOCK: Duration = Duration::from_secs(30);
/// How long a bridge that is already serving - its process alive and on
/// record as serving - is waited for when it does not answer. The patience
/// of a start (minutes, while the starter is alive) is for a process that is
/// still coming up on a slow machine; a bridge past that point that does not
/// answer is stuck, and the credential helper Claude Code is waiting on must
/// not wait minutes for it.
const SILENT_BRIDGE: Duration = Duration::from_secs(30);
pub(crate) const PROTOCOL: u32 = 1;
pub(crate) const REQUEST_METRICS_CAPABILITY: &str = "request-metrics-v3";

/// What a running bridge says about itself.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Hello {
    /// Legacy bridges predating authenticated observers do not report one.
    #[serde(default)]
    pub instance: String,
    pub alc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    #[serde(default, skip_serializing_if = "is_legacy_protocol")]
    pub protocol: u32,
    pub pid: u32,
    pub port: u16,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn is_legacy_protocol(protocol: &u32) -> bool {
    *protocol == 0
}

fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(HELLO_TIMEOUT))
        .max_redirects(0)
        .proxy(None)
        .build();
    // A bridge record naming a port nothing listens on any more is refused
    // at once instead of after Windows' two-second SYN retries.
    crate::local_net::http_agent(config)
}

/// The legacy token-protected greeting, retained for existing bridge callers.
/// Native-key observation uses the separate authenticated challenge instead:
/// a bearer in an HTTP request does not prove the listener's identity.
pub(crate) fn hello(port: u16, token: &str) -> Result<Hello> {
    let mut response = agent()
        .get(&format!("http://127.0.0.1:{port}/alc/hello"))
        .header("authorization", &format!("Bearer {token}"))
        .call()
        .context("no alc bridge answered")?;
    let text = response
        .body_mut()
        .read_to_string()
        .context("the bridge's answer could not be read")?;
    serde_json::from_str(&text).context("the bridge's answer did not parse")
}

/// A fresh challenge authenticates this listener before a helper seals a
/// native key. No control bearer or vendor key is sent to the probed port.
fn authenticated_hello(config_dir: &Path, port: u16) -> Result<Hello> {
    authenticated_hello_at(&files::run_dir(config_dir), port, crate::runtime::scope())
}

fn authenticated_hello_at(
    run_dir: &Path,
    port: u16,
    scope: &crate::runtime::RuntimeScope,
) -> Result<Hello> {
    let key = observer_auth::ObserverKey::load_at(run_dir)?;
    let nonce = crate::remote::generate_token()?;
    let mut response = agent()
        .get(&format!("http://127.0.0.1:{port}/alc/observer-hello"))
        .header("x-alc-observer-challenge", &nonce)
        .call()
        .context("the background bridge has no authenticated observer; stop it and relaunch")?;
    let text = response
        .body_mut()
        .with_config()
        .limit(8192)
        .read_to_string()?;
    let reply: observer_auth::AuthenticatedHello = serde_json::from_str(&text)
        .context("the background bridge has no authenticated observer; stop it and relaunch")?;
    key.verify(&nonce, &reply)?;
    if reply.hello.port != port || !hello_matches_scope(scope, &reply.hello) {
        bail!("the authenticated observer answered for a different runtime or protocol");
    }
    Ok(reply.hello)
}

fn hello_matches_scope(scope: &crate::runtime::RuntimeScope, hello: &Hello) -> bool {
    match scope {
        crate::runtime::RuntimeScope::Legacy => hello.generation.is_none(),
        scope => {
            hello.generation.as_deref() == Some(scope.identity())
                && hello.protocol == PROTOCOL
                && [REQUEST_METRICS_CAPABILITY, FORWARD_CAPABILITY]
                    .iter()
                    .all(|required| {
                        hello
                            .capabilities
                            .iter()
                            .any(|capability| capability == required)
                    })
        }
    }
}

fn observer_running(config_dir: &Path, hello: Hello) -> Result<(Running, Hello)> {
    let running = Running {
        port: hello.port,
        token: files::read_token(config_dir)
            .context("the background bridge has no control token")?,
        pid: hello.pid,
        alc: hello.alc.clone(),
        capabilities: hello.capabilities.clone(),
    };
    register_capability(&running)?;
    Ok((running, hello))
}

fn refuses_secret_free_legacy_hello(port: u16) -> bool {
    matches!(
        agent()
            .get(&format!("http://127.0.0.1:{port}/alc/hello"))
            .call(),
        Err(ureq::Error::StatusCode(401))
    )
}

fn ensure_observer(config_dir: &Path) -> Result<(Running, Hello)> {
    crate::runtime::require_own_generation()?;
    observer_auth::ObserverKey::load(config_dir)?;
    if let Some(port) = files::remembered_port(config_dir) {
        if let Ok(hello) = authenticated_hello(config_dir, port) {
            return observer_running(config_dir, hello);
        }
        if refuses_secret_free_legacy_hello(port) {
            bail!(
                "the existing background bridge has no authenticated observer; run `alc bridge stop` then relaunch, or omit --metrics"
            );
        }
    }
    files::load_or_create_token(config_dir)?;
    let lock_path = files::lock_path(config_dir);
    let lock = take_lock(&lock_path)?;
    let mut starting = None;
    if lock.is_some() {
        match start_detached(config_dir) {
            Ok(child) => starting = Some(child),
            Err(error) => {
                if let Some(lock) = lock {
                    lock.release();
                }
                return Err(error);
            }
        }
    }
    let answered = await_start(
        start_patience(),
        SILENT_BRIDGE,
        &owner_lock_path(config_dir),
        || {
            files::remembered_port(config_dir)
                .and_then(|port| authenticated_hello(config_dir, port).ok())
        },
        || match starting.as_mut() {
            Some(child) => crate::wait::Worker::child(child),
            None => lock_starter(&lock_path),
        },
    );
    let answered = match answered {
        Ok(answered) => answered,
        // A bridge that is serving and silent: nothing is coming up behind
        // this lock, so it goes.
        Err(error) => {
            if let Some(lock) = lock {
                lock.release();
            }
            return Err(error);
        }
    };
    match answered {
        Ok(hello) => {
            if let Some(lock) = lock {
                lock.release();
            }
            observer_running(config_dir, hello)
        }
        Err(crate::wait::GaveUp::Gone) if starting.is_some() => {
            // Nothing is coming up behind a bridge that exited, so the lock
            // goes at once, as it does after a failed spawn.
            if let Some(lock) = lock {
                lock.release();
            }
            bail!(
                "alc's authenticated observer exited as it started; run `alc bridge serve` in a \
                 terminal to see why"
            )
        }
        Err(_) => {
            // Kept, as `ensure_within` keeps it, but naming nobody.
            if let Some(lock) = lock {
                lock.abandon();
            }
            bail!("alc's authenticated observer did not start; run `alc bridge stop` and relaunch")
        }
    }
}

/// Waits for a bridge that this or another alc is starting, for as long as
/// the start is evidently still going on (`crate::wait`): what used to be a
/// fixed `start_timeout` ran out on a machine where starting one process
/// takes seconds, while the bridge was still on its way up.
///
/// A start is "going on" while `starter` says so - or while a bridge is on
/// record as serving (`owner`, see [`serving_bridge`]) and alive, but for
/// `silent_after` at most: a bridge that has got that far and does not
/// answer is not starting slowly, it is stuck, and the error names it.
fn await_start<T>(
    patience: crate::wait::Patience,
    silent_after: Duration,
    owner: &Path,
    mut answer: impl FnMut() -> Option<T>,
    mut starter: impl FnMut() -> crate::wait::Worker,
) -> Result<Result<T, crate::wait::GaveUp>> {
    // The serving bridge last seen, and since when.
    let serving: std::cell::Cell<Option<(Instant, crate::wait::ProcessId)>> =
        std::cell::Cell::new(None);
    patience.wait(
        || {
            if let Some(done) = answer() {
                return Ok(Some(done));
            }
            match serving.get() {
                Some((since, bridge)) if since.elapsed() >= silent_after => {
                    bail!(silent_bridge(bridge.pid, since.elapsed()))
                }
                _ => Ok(None),
            }
        },
        || match serving_bridge(owner) {
            Some(bridge) => {
                if serving.get().is_none_or(|(_, seen)| seen != bridge) {
                    serving.set(Some((Instant::now(), bridge)));
                }
                crate::wait::Worker::Alive
            }
            None => {
                serving.set(None);
                match starter() {
                    // The bridge started here exits at once when another
                    // already owns the runtime and is on its way up (`alc
                    // bridge serve` in a terminal takes no starting lock):
                    // the start is that bridge's now, for as long as it is
                    // alive.
                    crate::wait::Worker::Gone if starting_bridge(owner).is_some() => {
                        crate::wait::Worker::Alive
                    }
                    worker => worker,
                }
            }
        },
        || {
            eprintln!(
                "alc: waiting for alc's background bridge to start; this can take a while where \
                 starting a process is slow"
            );
        },
    )
}

/// What a bridge that serves and does not answer is told as.
fn silent_bridge(pid: u32, waited: Duration) -> String {
    let end = if cfg!(windows) {
        format!("taskkill /PID {pid} /F")
    } else {
        format!("kill {pid}")
    };
    format!(
        "alc's background bridge (pid {pid}) is running but has not answered for {}s; \
         `alc bridge stop` cannot reach a bridge that does not answer, so end it with `{end}` \
         and retry, which starts a new one",
        waited.as_secs()
    )
}

/// The lock a serving bridge holds for as long as it runs
/// (`serve::run`), with its identity recorded once it is serving.
pub(super) fn owner_lock_path(config_dir: &Path) -> PathBuf {
    files::run_dir(config_dir).join("bridge.owner.lock")
}

/// The bridge on record as serving behind `owner`, if that process is alive,
/// by pid *and* start time, so a reused pid is not a bridge. An older bridge
/// records nothing, and is judged as before, by its starter alone.
fn serving_bridge(owner: &Path) -> Option<crate::wait::ProcessId> {
    crate::file_lock::holder_of(owner).filter(crate::wait::ProcessId::alive)
}

/// Where a bridge that owns the runtime (`owner`) says who it is from the
/// moment it takes the owner lock until it is serving - when the owner lock
/// names it instead ([`serving_bridge`]), which is held back until then so a
/// starter does not take a bridge still on its way up for a stuck one.
fn starting_path(owner: &Path) -> PathBuf {
    owner.with_file_name("bridge.starting")
}

/// The bridge on its way up behind `owner`, if that process is alive, by
/// pid and start time.
fn starting_bridge(owner: &Path) -> Option<crate::wait::ProcessId> {
    let mark = fs::read_to_string(starting_path(owner)).ok()?;
    crate::file_lock::parse_holder(&mark).filter(crate::wait::ProcessId::alive)
}

/// This bridge's [`starting_path`] mark, for as long as it is held: written
/// by `serve::run` right after it takes the owner lock, removed when it is
/// serving or gives up. Best effort: without it a starter judges this
/// bridge's start as it did before the mark existed.
pub(super) struct StartingMark(PathBuf);

impl StartingMark {
    pub(super) fn write(config_dir: &Path) -> Self {
        let path = starting_path(&owner_lock_path(config_dir));
        let own = crate::wait::ProcessId::current();
        if let Some(started) = own.started {
            let mark = format!("pid {} started {started}\n", own.pid);
            let _ = crate::config::atomic_write(&path, mark.as_bytes(), true);
        }
        Self(path)
    }
}

impl Drop for StartingMark {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Whether another alc's start is still going on: the starter its lock names
/// is alive (`crate::wait::ProcessId`, pid and start time).
fn lock_starter(lock: &Path) -> crate::wait::Worker {
    match lock_holder(lock).map(|starter| starter.look()) {
        Some(crate::wait::Worker::Alive) => crate::wait::Worker::Alive,
        // No lock is a start that has finished or given up; a dead holder's
        // lock is one nobody is working behind; a mark with no start time (an
        // older alc's, one caught half written, one its starter cleared when
        // it gave up) says nothing, and is waited on for the old timeout.
        _ => crate::wait::Worker::Unknown,
    }
}

/// The starter a starting lock's mark names: `<pid> <nonce> <started>` and
/// a newline. An older alc's `<pid> <nonce>`, or a mark caught before its
/// newline, gives the pid alone; a mark cleared by a starter that gave up
/// (`-` for its pid) gives nothing.
fn lock_holder(lock: &Path) -> Option<crate::wait::ProcessId> {
    let mark = fs::read_to_string(lock).ok()?;
    let whole = mark.ends_with('\n');
    let mut fields = mark.split_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let _nonce = fields.next();
    let started = fields
        .next()
        .filter(|_| whole)
        .and_then(|started| started.parse().ok());
    Some(crate::wait::ProcessId { pid, started })
}

/// A bridge that answered.
#[derive(Debug, Clone)]
pub(crate) struct Running {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub alc: String,
    pub capabilities: Vec<String>,
}

impl Running {
    /// What Claude Code's `ANTHROPIC_BASE_URL` starts with.
    pub(crate) fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// The bridge for `config_dir`, if one is up and answering to its token.
pub(crate) fn probe(config_dir: &Path) -> Option<Running> {
    probe_at(&files::run_dir(config_dir), crate::runtime::scope())
}

/// Generation management authenticates the response before sending a stop
/// bearer. The token-protected old greeting remains valid only in Legacy.
fn probe_at(run_dir: &Path, scope: &crate::runtime::RuntimeScope) -> Option<Running> {
    let token = files::read_token_at(run_dir)?;
    let port = files::remembered_port_at(run_dir)?;
    let hello = match scope {
        crate::runtime::RuntimeScope::Legacy => hello(port, &token).ok()?,
        scope => authenticated_hello_at(run_dir, port, scope).ok()?,
    };
    (hello.port == port && hello_matches_scope(scope, &hello)).then_some(Running {
        port,
        token,
        pid: hello.pid,
        alc: hello.alc,
        capabilities: hello.capabilities,
    })
}

/// The bridge for `config_dir`, starting one if none is up.
///
/// The probe and the spawn are separated by a lock file: two sessions asking
/// at once must not both start a bridge, because the one that loses the race
/// for the port goes on to rotate the token and rewrite the settings out from
/// under the one that won. Claude Code's supervisor can revive several
/// background sessions together and each runs the helper, so this is ordinary
/// traffic, not a corner. One starter holds the lock from before the spawn
/// until the bridge answers; a lock older than half a minute belongs to a
/// starter that died, and [`take_lock`] says how it is taken over.
pub(crate) fn ensure(config_dir: &Path) -> Result<Running> {
    ensure_within(config_dir, start_patience(), SILENT_BRIDGE, |config_dir| {
        let mut child = start_detached(config_dir)?;
        Ok(Box::new(move || crate::wait::Worker::child(&mut child)))
    })
}

/// How long a start is waited for: [`START_TIMEOUT`] without evidence that
/// it is still going on, and for as long as there is (`crate::wait`).
fn start_patience() -> crate::wait::Patience {
    crate::wait::Patience::new(START_TIMEOUT, Duration::from_millis(100))
}

/// What a spawn hands back: the look at whether the bridge it started is
/// still alive.
type Started = Box<dyn FnMut() -> crate::wait::Worker>;

/// `ensure`, with the wait and the spawn it uses. Nothing but the tests
/// passes others: a bridge that has not answered by the end of the wait is
/// the case the lock has to survive, and driving it through real minutes
/// would cost the suite minutes on every run.
fn ensure_within(
    config_dir: &Path,
    patience: crate::wait::Patience,
    silent_after: Duration,
    spawn: impl FnOnce(&Path) -> Result<Started>,
) -> Result<Running> {
    crate::runtime::require_own_generation()?;
    crate::runtime::claim_namespace(config_dir)?;
    if let Some(running) = probe(config_dir) {
        return Ok(running);
    }
    files::load_or_create_token(config_dir)?;
    let lock_path = files::lock_path(config_dir);
    let owner = owner_lock_path(config_dir);
    let Some(lock) = take_lock(&lock_path)? else {
        return await_start(
            patience,
            silent_after,
            &owner,
            || probe(config_dir),
            || lock_starter(&lock_path),
        )?
        .ok()
        .context(
            "timed out waiting for another alc to start the background bridge; run `alc bridge status`",
        );
    };
    // Nothing is coming up behind a spawn that failed, so the lock goes at
    // once and the next starter tries again instead of waiting it out.
    let mut started = match spawn(config_dir) {
        Ok(started) => started,
        Err(error) => {
            lock.release();
            return Err(error);
        }
    };
    let running = match await_start(
        patience,
        silent_after,
        &owner,
        || probe(config_dir),
        &mut started,
    ) {
        Ok(running) => running,
        // A bridge is serving and does not answer: what was spawned here
        // cannot take its place, so nothing is coming up behind the lock.
        Err(error) => {
            lock.release();
            return Err(error);
        }
    };
    // Likewise behind a bridge that has exited.
    if matches!(running, Err(crate::wait::GaveUp::Gone)) {
        lock.release();
        bail!(
            "alc's background bridge exited as it started; run `alc bridge serve` in a terminal \
             to see why"
        );
    }
    let running = running.ok();
    // Held until the bridge answers, and deliberately left behind when it has
    // not: a slow start - a cold Windows box scanning a freshly installed
    // binary - used to free the lock while the bridge was still coming up,
    // and the next `ensure` then saw no bridge and no lock and spawned a
    // second one onto the same port. Left behind naming nobody, though: this
    // starter is about to exit, and a mark naming it would have everyone
    // after it wait on a ghost - for minutes once its pid is reused. Named by
    // nobody, it is waited on for the old timeout and goes stale on its own
    // half a minute after this, so a start that really died is not waited on
    // for ever either.
    match running {
        Some(running) => {
            lock.release();
            Ok(running)
        }
        None => {
            lock.abandon();
            bail!(
                "alc's background bridge did not start; run `alc bridge serve` in a terminal to \
                 see why"
            )
        }
    }
}

/// The lock one starter holds while it brings a bridge up.
struct Lock {
    path: PathBuf,
    mark: String,
}

impl Lock {
    /// Gives the lock up, and only if it is still this starter's. A lock is
    /// held for the length of a start, well inside the half minute before
    /// anyone may take it over - but should a start ever outlast that, the
    /// lock is another starter's by then, and removing it would free the name
    /// under a bridge that is coming up.
    fn release(self) {
        if mark_of(&self.path).as_deref() == Some(self.mark.as_str()) {
            let _ = fs::remove_file(&self.path);
        }
    }

    /// Leaves the lock in place but naming nobody, for a starter that gives
    /// up while its bridge may still be coming up: kept, so the next `ensure`
    /// does not spawn a second bridge onto the same port; and naming no
    /// process, so nobody waits on this one after it has exited. Only if it
    /// is still this starter's, like `release`.
    fn abandon(self) {
        if mark_of(&self.path).as_deref() != Some(self.mark.as_str()) {
            return;
        }
        let nonce = self.mark.split_whitespace().nth(1).unwrap_or_default();
        let _ = crate::config::atomic_write(&self.path, format!("- {nonce}\n").as_bytes(), true);
    }
}

/// Takes the starting lock, or `None` when another alc holds it.
///
/// `create_new` settles it outright when nothing is there. A lock that a dead
/// starter left behind has to be taken over, and several starters can judge
/// the same one dead at once - Claude Code's supervisor reviving a handful of
/// background sessions is enough. Every way of taking it over in one step
/// lost that race: freeing the name and creating it again let each taker
/// remove another's fresh lock, and writing a mark over it and reading it
/// back a moment later lost to a taker that stalled for longer than the
/// moment, which a loaded Windows runner did. So a takeover happens under a
/// lock of its own, and whoever holds that one asks again whether the
/// starting lock is still dead before writing over it. Every other taker
/// finds the takeover lock held or the starting lock alive again, and waits
/// for the bridge as it would have for any live lock.
fn take_lock(lock: &Path) -> Result<Option<Lock>> {
    let mark = owner_mark()?;
    match create_new(lock) {
        Ok(mut file) => {
            file.write_all(format!("{mark}\n").as_bytes())
                .with_context(|| format!("failed to write {}", lock.display()))?;
            return Ok(Some(Lock {
                path: lock.to_owned(),
                mark,
            }));
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        // A run directory that is read-only or full is not another alc
        // holding the lock. Saying so sent the reader looking for a second
        // alc that was never there, after a ten-second wait for it.
        Err(error) => {
            return Err(error).with_context(|| format!("failed to create {}", lock.display()));
        }
    }
    if !lock_is_stale(lock) {
        return Ok(None);
    }
    take_over(lock, mark)
}

/// Writes over a dead starter's lock, one taker at a time.
fn take_over(lock: &Path, mark: String) -> Result<Option<Lock>> {
    let takeover = takeover_path(lock);
    // Held only for the few steps below, so one that has gone stale belongs
    // to a taker that died between them; without this it would stop every
    // takeover after it.
    if lock_is_stale(&takeover) {
        let _ = fs::remove_file(&takeover);
    }
    match create_new(&takeover) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to create {}", takeover.display()));
        }
    }
    let taken = (|| {
        // Asked again now that nobody else can be taking it over: the taker
        // before this one may have done it already, and then the lock is alive.
        if !lock_is_stale(lock) {
            return Ok(None);
        }
        // Written as a secret, though a mark is none, for the temp file that
        // comes with it: unguessable and created exclusively.
        crate::config::atomic_write(lock, format!("{mark}\n").as_bytes(), true)?;
        Ok(Some(Lock {
            path: lock.to_owned(),
            mark,
        }))
    })();
    let _ = fs::remove_file(&takeover);
    taken
}

/// The lock a takeover of `lock` is made under: its name, and `.takeover`.
fn takeover_path(lock: &Path) -> PathBuf {
    let mut name = lock.file_name().unwrap_or_default().to_owned();
    name.push(".takeover");
    lock.with_file_name(name)
}

/// `create_new`, asked again for a moment when Windows refuses it as access
/// denied. It does that while a file of the same name is being deleted and
/// another process still has it open - a lock being given up, which clears as
/// soon as that handle closes. A refusal that outlasts the retries is a real
/// one, and is reported as such.
fn create_new(path: &Path) -> std::io::Result<fs::File> {
    let mut tries = 0;
    loop {
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && tries < 20 => {
                tries += 1;
                thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

/// What a starter writes into the lock so it can know it again and others
/// can tell whether it is alive: this process's pid, a nonce, and its start
/// time (`crate::wait::ProcessId`), since an operating system reuses a dead
/// starter's pid. Written with a newline after it, so a reader can tell a
/// whole mark from one caught half written; the pid comes first, which is
/// all an older alc reads of it.
fn owner_mark() -> Result<String> {
    let mut nonce = [0_u8; 8];
    getrandom::fill(&mut nonce)
        .context("failed to read operating-system randomness for the bridge's lock")?;
    let nonce: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
    let own = crate::wait::ProcessId::current();
    Ok(match own.started {
        Some(started) => format!("{} {nonce} {started}", own.pid),
        None => format!("{} {nonce}", own.pid),
    })
}

/// Whose lock this is, as it says itself.
fn mark_of(lock: &Path) -> Option<String> {
    fs::read_to_string(lock)
        .ok()
        .map(|mark| mark.trim().to_owned())
}

/// Whether a lock belongs to a starter that died. Half a minute old is not
/// enough on its own once a start is waited for as long as it is alive: on a
/// machine where starting a process takes seconds, a live starter can hold
/// the lock past that, and taking it over would put a second bridge on the
/// port. So a lock whose starter is still running - by pid *and* start time,
/// so a dead starter's reused pid is not a live starter - is stale only once
/// it is older than any start is waited for. A mark that names no start
/// time is judged by its age alone, as every lock was before marks said who
/// was alive.
fn lock_is_stale(lock: &Path) -> bool {
    let age = fs::metadata(lock)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok());
    let Some(age) = age else { return false };
    if age <= STALE_LOCK {
        return false;
    }
    let starter_alive = lock_holder(lock).is_some_and(|starter| starter.alive());
    !starter_alive || age > crate::wait::CEILING + STALE_LOCK
}

/// Starts a bridge that outlives this process - and, when this process is the
/// `apiKeyHelper`, the Claude Code session that ran it. Its standard streams
/// are closed and nothing else is inherited (`detach` on unix,
/// `win::spawn_detached` on Windows): Claude Code reads the helper's output
/// until it ends, and a bridge still holding it would hang every session.
fn start_detached(config_dir: &Path) -> Result<std::process::Child> {
    let alc = crate::runtime::materialize_exe(config_dir)?;
    let mut command = Command::new(alc);
    command
        .arg("--config-dir")
        .arg(config_dir)
        .args(["--runtime", crate::runtime::scope().identity()])
        .args(["bridge", "serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so the Ctrl-C of the terminal that happened
        // to start it, and the shell's SIGHUP on exit, do not reach it.
        command.process_group(0);
        crate::detach::inherit_only_std(&mut command);
    }
    // Not a plain `spawn` on Windows: `win::spawn_detached` also keeps the
    // child from inheriting this process's handles, which is what the helper's
    // stdout being read to end of file depends on.
    #[cfg(windows)]
    return crate::remote::win::spawn_detached(&mut command).context("failed to start the bridge");
    #[cfg(not(windows))]
    command.spawn().context("failed to start the bridge")
}

/// Stops the bridge, answering the pid of the one it stopped.
pub(crate) fn stop(config_dir: &Path) -> Result<Option<u32>> {
    let scopes = if crate::runtime::scope_is_explicit() {
        vec![crate::runtime::scope().clone()]
    } else {
        crate::runtime::discover_scopes(config_dir)?
    };
    let mut owners = Vec::new();
    for scope in scopes {
        let run_dir = files::run_dir_for(config_dir, &scope);
        if let Some(running) = probe_at(&run_dir, &scope) {
            owners.push((scope, run_dir, running));
        }
    }
    let (scope, run_dir, running) = match owners.as_slice() {
        [] => return Ok(None),
        [owner] => owner,
        many => {
            let names = many
                .iter()
                .map(|(scope, _, _)| scope.identity())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "more than one bridge is running ({names}); choose one with --runtime <id|legacy>; none were stopped"
            )
        }
    };
    agent()
        .post(&format!("{}/alc/stop", running.origin()))
        .header("authorization", &format!("Bearer {}", running.token))
        .send_empty()
        .context("the bridge did not take the stop request")?;
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if probe_at(run_dir, scope).is_none() {
            return Ok(Some(running.pid));
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!(
        "the bridge (pid {}) did not stop within ten seconds",
        running.pid
    )
}

/// `label  value` rows for `alc bridge status` and `alc doctor`.
pub(crate) fn status_rows(config_dir: &Path) -> Vec<(&'static str, String)> {
    let ours = env!("CARGO_PKG_VERSION");
    let mut rows = Vec::new();
    let probed = probe(config_dir);
    let running = probed.is_some();
    match probed {
        Some(bridge) => {
            rows.push((
                "bridge",
                format!(
                    "running · pid {} · 127.0.0.1:{} · alc {}",
                    bridge.pid, bridge.port, bridge.alc
                ),
            ));
            if bridge.alc != ours {
                rows.push((
                    "version",
                    format!(
                        "started by alc {}; `alc bridge stop` swaps it for alc {ours}, and \
                         sessions reconnect within a minute",
                        bridge.alc
                    ),
                ));
            }
        }
        None => rows.push((
            "bridge",
            "not running · a Claude Code session on a Codex profile starts it when it needs it"
                .to_owned(),
        )),
    }
    // The count is wanted either way; only its wording changes when nothing
    // is up, since a route file left on disk while the bridge is stopped is
    // not being served by anything.
    let routes = files::route_count(config_dir);
    rows.push((
        "routes",
        if running {
            routes.to_string()
        } else {
            format!("{routes} · on disk; nothing is being served")
        },
    ));
    // Switches to and from a fallback profile, by any bridge - this one or a
    // session's own. Nothing at all when none happened.
    rows.extend(crate::bridge::failover::status_rows(
        config_dir,
        crate::usage::ledger::now_unix(),
    ));
    rows
}

/// What `alc claude-credential <route>` prints: a session or background
/// bridge token, a sealed route/instance credential for an observer, or a direct
/// profile's API key.
///
/// One line, however it was resolved. Claude Code reads the helper's whole
/// stdout as the credential, and `Credentials::key_for` hands back an
/// environment variable exactly as the shell exported it - so a key exported
/// with a trailing newline is trimmed to the one line every background
/// session depends on. Trimming the ends is not enough on its own: a key with
/// a line break inside it - two pasted together, or one a terminal wrapped -
/// still prints two lines, and either half would reach Claude Code as a
/// secret that is not the one on disk. Such a key is refused, with the place
/// to fix it named and the value itself left unprinted.
pub(crate) fn credential(store: &Store, route: &str) -> Result<String> {
    let resolved = resolve_credential(store, route)?;
    let value = resolved.value.trim();
    if value.contains(['\n', '\r']) {
        bail!(
            "the credential alc read from {} has a line break inside it, and Claude Code reads \
             all of this helper's output as one credential; save it again without the break",
            resolved.from
        );
    }
    Ok(value.to_owned())
}

/// A credential and where alc read it, so a refusal can name the place to put
/// right without printing the value.
struct Resolved {
    value: String,
    from: String,
}

fn resolve_credential(store: &Store, route: &str) -> Result<Resolved> {
    use crate::agents::claude_settings::{SESSION_ROUTE, SESSION_TOKEN_ENV};

    if route == SESSION_ROUTE {
        let value = std::env::var(SESSION_TOKEN_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .context(
                "the session bridge credential is missing. Relaunch Claude Code through alc",
            )?;
        return Ok(Resolved {
            from: SESSION_TOKEN_ENV.to_owned(),
            value,
        });
    }
    if let Some(profile) = route.strip_prefix("profile:") {
        let provider = store.config.providers.get(profile).with_context(|| {
            format!(
                "alc has no provider profile named '{profile}' any more; start the session again \
                 with one that exists"
            )
        })?;
        let value = store
            .credentials
            .key_for(profile, provider)
            .with_context(|| {
                format!(
                    "profile '{profile}' has no API key this session can read; save one with \
                 `alc config key {profile}`"
                )
            })?;
        return Ok(Resolved {
            from: key_source(store, profile, provider),
            value,
        });
    }
    if files::valid_forward_id(route) {
        let record = files::read_forward(&store.dir, route)?
            .context("forwarding route is gone; relaunch the session with --metrics")?;
        let provider = store
            .config
            .providers
            .get(&record.profile)
            .context("forwarding profile is gone; relaunch the session")?;
        let upstream = crate::agents::claude::claude_base_url(provider)
            .context("profile no longer has a Messages endpoint")?;
        let current = files::ForwardRoute::new(&record.profile, provider.kind, &upstream)?;
        if !provider.enabled || current != record {
            bail!(
                "forwarding profile changed its endpoint; relaunch rather than send a new key to the previous host"
            );
        }
        let value = store
            .credentials
            .key_for(&record.profile, provider)
            .context("forwarding profile has no key available; relaunch or save its key")?;
        let value = value.trim().to_owned();
        if value.contains(['\n', '\r']) {
            bail!("forwarding credential contains a line break; save it again");
        }
        let (running, hello) = ensure_observer(&store.dir)?;
        register_forward(
            &store.dir,
            &running,
            &hello,
            route,
            vec![crate::usage::forward::key_digest(&value)],
        )?;
        let value =
            observer_auth::ObserverKey::load(&store.dir)?.seal(route, &hello.instance, &value)?;
        return Ok(Resolved {
            from: "the authenticated local observer".to_owned(),
            value,
        });
    }
    let record = files::read_route(&store.dir, route)?.with_context(|| {
        format!(
            "alc's bridge has no route '{route}'; start `alc claude` once with that profile to \
             recreate it"
        )
    })?;
    match record.kind {
        files::RouteKind::Codex => {
            if !record.auth_file.is_file() {
                bail!(
                    "Codex credentials were not found at {}; run `codex login` and retry",
                    record.auth_file.display()
                );
            }
        }
    }
    Ok(Resolved {
        value: ensure(&store.dir)?.token,
        from: format!(
            "the background bridge's token for profile '{}'",
            record.profile
        ),
    })
}

pub(crate) const FORWARD_CAPABILITY: &str = "forward-observer-v2";

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ForwardRegistration {
    pub route: String,
    pub key_digests: Vec<String>,
}

fn register_forward(
    config_dir: &Path,
    running: &Running,
    hello: &Hello,
    route: &str,
    key_digests: Vec<String>,
) -> Result<()> {
    if !running
        .capabilities
        .iter()
        .any(|capability| capability == FORWARD_CAPABILITY)
    {
        bail!(
            "the running background bridge cannot observe API traffic; stop it with `alc bridge stop` and relaunch, or omit --metrics"
        );
    }
    let registration = ForwardRegistration {
        route: route.to_owned(),
        key_digests,
    };
    let body = observer_auth::ObserverKey::load(config_dir)?.seal_forward_control(
        hello,
        &running.token,
        registration,
    )?;
    agent()
        .post(&format!("{}/alc/observer-forward", running.origin()))
        .header("content-type", "text/plain")
        .send(body.as_bytes())
        .context("could not register the forwarding credential; relaunch with --metrics")?;
    Ok(())
}

pub(crate) fn prepare_forward(
    spec: &mut crate::launch::LaunchSpec,
    plan: &crate::agents::metrics::ForwardPlan,
    config_dir: &Path,
) -> Result<()> {
    let route = files::ForwardRoute::new(&spec.provider_name, spec.provider_kind, &plan.upstream)?;
    let (running, hello) = ensure_observer(config_dir)?;
    files::write_forward(config_dir, &route)?;
    register_forward(
        config_dir,
        &running,
        &hello,
        &route.id,
        plan.key_digests.clone(),
    )?;
    crate::agents::metrics::apply(spec, &format!("{}/f/{}", running.origin(), route.id), plan)?;
    let alc = crate::runtime::materialize_exe(config_dir)
        .context("could not materialize alc's pinned helper")?;
    let dir = std::path::absolute(config_dir)?;
    let helper = crate::agents::claude_settings::helper_command(
        crate::agents::claude_settings::Shell::HOST,
        &alc,
        &dir,
        &route.id,
    )?;
    let settings = spec
        .settings_plan
        .as_mut()
        .context("Claude observation needs an alc settings document")?;
    settings.document["apiKeyHelper"] = serde_json::Value::String(helper);
    settings.document["env"]["CLAUDE_CODE_API_KEY_HELPER_TTL_MS"] =
        serde_json::Value::String("60000".to_owned());
    Ok(())
}

fn register_capability(running: &Running) -> Result<()> {
    if !running
        .capabilities
        .iter()
        .any(|capability| capability == FORWARD_CAPABILITY)
    {
        bail!(
            "the running background bridge cannot observe API traffic; run `alc bridge stop` then relaunch, or omit --metrics"
        );
    }
    Ok(())
}

/// Which of the two places `Credentials::key_for` reads a profile's key from
/// it came from, in the words of a message that has to send the user to the
/// right one. Asked in the same order `key_for` looks.
fn key_source(store: &Store, profile: &str, provider: &Provider) -> String {
    if let Some(name) = provider.api_key_env.as_deref()
        && std::env::var(name).is_ok_and(|value| !value.is_empty())
    {
        return format!("the {name} environment variable, for profile '{profile}'");
    }
    format!(
        "profile '{profile}' in {}",
        store.credentials_path().display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_impostor_on_the_remembered_port_receives_no_control_or_vendor_key() {
        use std::io::{Read as _, Write as _};
        let dir = tempfile::tempdir().unwrap();
        let listener = (0..50)
            .find_map(|_| {
                let port = files::choose_port().unwrap();
                std::net::TcpListener::bind(("127.0.0.1", port)).ok()
            })
            .unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = files::load_or_create_token(dir.path()).unwrap();
        observer_auth::ObserverKey::load(dir.path()).unwrap();
        files::remember_port(dir.path(), port).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut requests = Vec::new();
            while Instant::now() < deadline {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                // Accepts inherit the listener's non-blocking mode on macOS
                // and Windows, where a read would not wait for the request.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_millis(500)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while request.len() < 8192 && !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                if request.is_empty() {
                    continue;
                }
                let body = serde_json::json!({
                    "instance":"impostor", "alc":env!("CARGO_PKG_VERSION"),
                    "pid":1, "port":port, "capabilities":[FORWARD_CAPABILITY],
                    "proof":"invalid-proof"
                })
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                requests.push(String::from_utf8(request).unwrap());
                break;
            }
            requests
        });
        assert!(authenticated_hello(dir.path(), port).is_err());
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /alc/observer-hello "));
        assert!(!requests[0].to_ascii_lowercase().contains("authorization:"));
        assert!(!requests[0].contains(&token));
    }

    /// What a stand-in server's accepted connection brought: the request's
    /// head, or `None` for `local_net`'s look at whether anything listens -
    /// a connection that closes, or stays empty, without asking. Told apart
    /// by what arrives, not by how soon: a request that is slow to come on a
    /// loaded machine is still a request.
    fn request_or_probe(stream: &mut std::net::TcpStream) -> Option<String> {
        use std::io::Read as _;
        // Generous: a probe closes at once, so this only bounds a client
        // that connects and then neither asks nor goes.
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 1024];
        while bytes.len() < 8192 && !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            }
        }
        if bytes.is_empty() {
            return None;
        }
        Some(String::from_utf8(bytes).unwrap())
    }

    /// The stand-in counts a request that arrives late as a request, and a
    /// connection that closes without a byte as the probe it is.
    #[test]
    fn the_stand_in_tells_a_slow_request_from_a_probe() {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            drop(std::net::TcpStream::connect(address).unwrap());
            let mut slow = std::net::TcpStream::connect(address).unwrap();
            // Later than the one second the stand-in used to give a request.
            thread::sleep(Duration::from_millis(1500));
            slow.write_all(b"GET /alc/health HTTP/1.1\r\n\r\n").unwrap();
            slow
        });
        let (mut probe, _) = listener.accept().unwrap();
        assert_eq!(request_or_probe(&mut probe), None);
        let (mut slow, _) = listener.accept().unwrap();
        assert_eq!(
            request_or_probe(&mut slow).as_deref(),
            Some("GET /alc/health HTTP/1.1\r\n\r\n")
        );
        drop(client.join().unwrap());
    }

    #[test]
    fn legacy_same_version_listener_is_refused_without_exposing_a_bearer() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let listener = (0..50)
            .find_map(|_| {
                let port = files::choose_port().unwrap();
                std::net::TcpListener::bind(("127.0.0.1", port)).ok()
            })
            .unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = files::load_or_create_token(dir.path()).unwrap();
        files::remember_port(dir.path(), port).unwrap();
        // Set once `ensure_observer` has returned: every request it made
        // was answered before it could, so the stand-in has them all.
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_done = std::sync::Arc::clone(&done);
        let server = thread::spawn(move || {
            // Only a backstop against a test that never returns.
            let deadline = Instant::now() + Duration::from_secs(120);
            let mut requests = Vec::new();
            while !server_done.load(std::sync::atomic::Ordering::Acquire)
                && Instant::now() < deadline
            {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                // Accepts inherit the listener's non-blocking mode on macOS
                // and Windows, where a read would not wait for the request.
                stream.set_nonblocking(false).unwrap();
                let Some(request) = request_or_probe(&mut stream) else {
                    continue;
                };
                let status = if request.starts_with("GET /alc/observer-hello ") {
                    "404 Not Found"
                } else {
                    "401 Unauthorized"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                requests.push(request);
            }
            requests
        });
        let error = ensure_observer(dir.path()).unwrap_err().to_string();
        done.store(true, std::sync::atomic::Ordering::Release);
        assert!(error.contains("bridge stop"), "{error}");
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(!requests.iter().any(|request| request.contains(&token)
            || request.to_ascii_lowercase().contains("authorization:")));
        assert_eq!(files::remembered_port(dir.path()), Some(port));
        assert!(!files::lock_path(dir.path()).exists());
    }

    #[test]
    fn same_version_bridge_without_observer_capability_is_refused() {
        let running = Running {
            port: 24_817,
            token: "test".to_owned(),
            pid: 1,
            alc: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities: Vec::new(),
        };
        assert!(
            register_capability(&running)
                .unwrap_err()
                .to_string()
                .contains("bridge stop")
        );
        let capable = Running {
            capabilities: vec![FORWARD_CAPABILITY.to_owned()],
            ..running
        };
        register_capability(&capable).unwrap();
        let old: Hello = serde_json::from_value(serde_json::json!({ "instance":"test", "alc":env!("CARGO_PKG_VERSION"), "pid":1, "port":24817 })).unwrap();
        assert!(old.capabilities.is_empty());
    }

    /// A lock left behind by a starter that died: old enough that every
    /// starter looking at it judges it stale at the same moment, which is the
    /// race itself.
    fn stale_lock(config_dir: &Path) -> PathBuf {
        crate::remote::restricted_dir(&files::run_dir(config_dir)).unwrap();
        let path = files::lock_path(config_dir);
        let file = fs::File::create(&path).unwrap();
        file.set_modified(SystemTime::now() - STALE_LOCK - Duration::from_secs(5))
            .unwrap();
        path
    }

    /// Two alcs asking for a bridge at once must not both start one. That is
    /// ordinary traffic: Claude Code's supervisor can revive several
    /// background sessions together, and each of them runs the helper.
    /// Freeing a stale lock and creating it again is three steps, and two
    /// starters that both judged one dead used to take turns removing each
    /// other's fresh lock and both come away holding it. The loser is the one
    /// that does the damage: it binds nothing, then rotates the token and
    /// rewrites the settings out from under the bridge that did start.
    #[test]
    fn only_one_of_several_starters_takes_over_a_stale_lock() {
        for _ in 0..10 {
            let temp = tempfile::tempdir().unwrap();
            let lock = stale_lock(temp.path());
            let start = std::sync::Barrier::new(8);
            let taker = || {
                start.wait();
                take_lock(&lock).unwrap()
            };
            let held: Vec<Lock> = thread::scope(|scope| {
                let takers: Vec<_> = (0..8).map(|_| scope.spawn(taker)).collect();
                takers
                    .into_iter()
                    .filter_map(|handle| handle.join().unwrap())
                    .collect()
            });
            assert_eq!(
                held.len(),
                1,
                "{} starters came away holding one lock",
                held.len()
            );
            assert_eq!(mark_of(&lock).as_deref(), Some(held[0].mark.as_str()));
        }
    }

    /// The race with the timing taken out of it. A taker that judged the
    /// starting lock dead at the same moment as another finds the takeover
    /// already in hand, and stands down rather than writing over it - so the
    /// dead lock is taken over once, by whoever holds the takeover.
    #[test]
    fn a_takeover_already_in_hand_is_not_joined() {
        let temp = tempfile::tempdir().unwrap();
        let lock = stale_lock(temp.path());
        let theirs = "4242 0123456789abcdef";
        fs::write(&lock, theirs).unwrap();
        let file = fs::File::options().write(true).open(&lock).unwrap();
        file.set_modified(SystemTime::now() - STALE_LOCK - Duration::from_secs(5))
            .unwrap();
        drop(file);
        fs::write(takeover_path(&lock), "").unwrap();

        assert!(
            take_lock(&lock).unwrap().is_none(),
            "another taker holds the takeover"
        );
        assert_eq!(
            mark_of(&lock).as_deref(),
            Some(theirs),
            "and standing down leaves the lock as it found it"
        );
    }

    /// The takeover lock is held for a few steps and removed. One that is
    /// still there half a minute later belongs to a taker that died between
    /// them, and must not stop every takeover after it.
    #[test]
    fn a_takeover_left_by_a_taker_that_died_is_taken_over_too() {
        let temp = tempfile::tempdir().unwrap();
        let lock = stale_lock(temp.path());
        let takeover = takeover_path(&lock);
        let file = fs::File::create(&takeover).unwrap();
        file.set_modified(SystemTime::now() - STALE_LOCK - Duration::from_secs(5))
            .unwrap();
        drop(file);

        let held = take_lock(&lock)
            .unwrap()
            .expect("both locks are dead, so this taker gets the starting lock");
        assert_eq!(mark_of(&lock).as_deref(), Some(held.mark.as_str()));
        assert!(!takeover.exists(), "and the takeover lock is gone again");
    }

    /// The lock a live starter holds is not up for grabs, however many ask -
    /// and a lock that was stale a moment ago is not stale any more once
    /// somebody has taken it over. Whether it is stale is asked after the
    /// create has failed rather than before it is attempted, which is what
    /// makes the second half of this true: the taker's mark is already there
    /// by then.
    #[test]
    fn a_lock_that_is_not_stale_is_nobodys_to_take() {
        for start_from_a_dead_lock in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let lock = if start_from_a_dead_lock {
                stale_lock(temp.path())
            } else {
                crate::remote::restricted_dir(&files::run_dir(temp.path())).unwrap();
                files::lock_path(temp.path())
            };
            let held = take_lock(&lock).unwrap().expect("nothing alive held it");
            for _ in 0..3 {
                assert!(
                    take_lock(&lock).unwrap().is_none(),
                    "{start_from_a_dead_lock}"
                );
            }
            assert_eq!(mark_of(&lock).as_deref(), Some(held.mark.as_str()));
            held.release();
            assert!(!lock.exists(), "a released lock is the next starter's");
        }
    }

    /// A bridge can take longer to answer than its starter waits. Freeing the
    /// lock at the deadline anyway left a moment with no bridge and no lock
    /// in it, and the next `ensure` spawned a second bridge into that moment.
    ///
    /// The spawn is a stand-in for a bridge that is alive but never answers,
    /// which is what the end of the wait is for.
    #[test]
    fn a_bridge_that_has_not_answered_yet_keeps_its_starters_lock() {
        let temp = tempfile::tempdir().unwrap();
        let lock = files::lock_path(temp.path());
        let failed = ensure_within(temp.path(), quick(), SILENT_BRIDGE, |_| {
            Ok(Box::new(|| crate::wait::Worker::Alive))
        })
        .unwrap_err();
        assert!(
            format!("{failed:#}").contains("did not start"),
            "{failed:#}"
        );
        assert!(
            lock.is_file(),
            "the lock is kept while a bridge may still be coming up"
        );
        assert!(
            take_lock(&lock).unwrap().is_none(),
            "so the next starter waits behind it instead of spawning its own"
        );
    }

    /// The starter that gave up is about to exit. A mark still naming it
    /// would be waited on by every `ensure` after it - for the whole ceiling
    /// once the system gives its pid to another process. So the mark it
    /// leaves names nobody: waited on for the old timeout, and taken over by
    /// age.
    #[test]
    fn a_starter_that_gives_up_leaves_a_mark_nobody_waits_on() {
        let temp = tempfile::tempdir().unwrap();
        let lock = files::lock_path(temp.path());
        ensure_within(temp.path(), quick(), SILENT_BRIDGE, |_| {
            Ok(Box::new(|| crate::wait::Worker::Alive))
        })
        .unwrap_err();
        assert!(lock.is_file());
        assert_eq!(lock_holder(&lock), None, "{:?}", mark_of(&lock));
        assert_eq!(lock_starter(&lock), crate::wait::Worker::Unknown);
        let waited = await_start(
            quick(),
            SILENT_BRIDGE,
            &owner_lock_path(temp.path()),
            || None::<()>,
            || lock_starter(&lock),
        )
        .unwrap();
        assert_eq!(waited, Err(crate::wait::GaveUp::Silent));
        // And half a minute on, it is anyone's.
        let file = fs::File::options().write(true).open(&lock).unwrap();
        file.set_modified(SystemTime::now() - STALE_LOCK - Duration::from_secs(5))
            .unwrap();
        drop(file);
        assert!(lock_is_stale(&lock));
    }

    /// A bridge already serving - on record in its owner lock, its process
    /// alive - whose endpoint does not answer is not a slow start: it is
    /// given the short bound, not the start's minutes, and the error names
    /// it and says how to end it. This process stands in for that bridge;
    /// the spawn is what a new bridge does there, finding the owner lock
    /// taken and exiting.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_serving_bridge_that_does_not_answer_fails_at_the_short_bound_naming_it() {
        let temp = tempfile::tempdir().unwrap();
        crate::remote::restricted_dir(&files::run_dir(temp.path())).unwrap();
        let mut owner = crate::file_lock::FileLock::acquire_timeout(
            &owner_lock_path(temp.path()),
            Duration::ZERO,
        )
        .unwrap();
        owner.record_holder();
        let lock = files::lock_path(temp.path());
        let patience = crate::wait::Patience {
            unproven: Duration::from_secs(60),
            ceiling: Duration::from_secs(60),
            ..quick()
        };
        let started = Instant::now();
        let failed = ensure_within(temp.path(), patience, Duration::from_millis(200), |_| {
            Ok(Box::new(|| crate::wait::Worker::Gone))
        })
        .unwrap_err();
        let failed = format!("{failed:#}");
        assert!(
            failed.contains(&format!("pid {}", std::process::id())),
            "{failed}"
        );
        assert!(failed.contains("has not answered"), "{failed}");
        assert!(failed.contains("retry"), "{failed}");
        // Far short of the minute a start would have been given.
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(
            !lock.exists(),
            "nothing is coming up behind the starter's lock"
        );
        drop(owner);
    }

    /// The other side: a start still going on - its starter alive, no
    /// bridge on record as serving yet - is waited for past the short bound,
    /// as long as the patience of a start allows.
    #[test]
    fn a_start_in_progress_is_waited_for_past_the_short_bound() {
        let temp = tempfile::tempdir().unwrap();
        let patience = crate::wait::Patience {
            unproven: Duration::from_millis(50),
            ceiling: Duration::from_secs(60),
            ..quick()
        };
        let started = Instant::now();
        let answered = await_start(
            patience,
            Duration::from_millis(50),
            &owner_lock_path(temp.path()),
            || (started.elapsed() >= Duration::from_millis(300)).then_some("up"),
            || crate::wait::Worker::Alive,
        )
        .unwrap();
        assert_eq!(answered, Ok("up"));
    }

    fn quick() -> crate::wait::Patience {
        crate::wait::Patience {
            unproven: Duration::from_millis(50),
            ceiling: Duration::from_millis(200),
            note_after: Duration::from_secs(60),
            look: Duration::from_millis(5),
            poll: Duration::from_millis(5),
        }
    }

    /// Where one process start takes seconds, a bridge was still on its way
    /// up when the ten seconds it was given ran out. Alive, it is waited for
    /// past that - here, past `unproven` to the ceiling.
    #[test]
    fn a_bridge_that_is_alive_is_waited_for_past_the_old_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let _ = ensure_within(temp.path(), quick(), SILENT_BRIDGE, |_| {
            Ok(Box::new(|| crate::wait::Worker::Alive))
        })
        .unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    /// Nothing is coming up behind a bridge that has exited: that is said at
    /// once, and the lock goes with it, so the next start does not wait it out.
    #[test]
    fn a_bridge_that_exits_as_it_starts_is_reported_at_once_and_frees_the_lock() {
        let temp = tempfile::tempdir().unwrap();
        let lock = files::lock_path(temp.path());
        let patience = crate::wait::Patience {
            unproven: Duration::from_secs(60),
            ceiling: Duration::from_secs(60),
            ..quick()
        };
        let started = Instant::now();
        let failed = ensure_within(temp.path(), patience, SILENT_BRIDGE, |_| {
            Ok(Box::new(|| crate::wait::Worker::Gone))
        })
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(
            format!("{failed:#}").contains("exited as it started"),
            "{failed:#}"
        );
        assert!(!lock.exists());
    }

    /// The bridge spawned here exits at once when another bridge already
    /// owns the runtime and is still on its way up - `alc bridge serve` in a
    /// terminal, which takes no starting lock. The start is then that
    /// bridge's: waited for while it is alive (this process stands in for
    /// it, through the mark `serve::run` writes), and given up on at once
    /// when it goes without serving - not at the end of the patience.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_spawned_bridge_that_finds_another_starting_waits_for_that_one() {
        let temp = tempfile::tempdir().unwrap();
        crate::remote::restricted_dir(&files::run_dir(temp.path())).unwrap();
        let owner = owner_lock_path(temp.path());
        let patience = crate::wait::Patience {
            unproven: Duration::from_secs(60),
            ceiling: Duration::from_secs(60),
            ..quick()
        };
        let mark = StartingMark::write(temp.path());
        assert_eq!(
            starting_bridge(&owner),
            Some(crate::wait::ProcessId::current())
        );
        // It publishes late: well after the spawned bridge was seen gone.
        let started = Instant::now();
        let answered = await_start(
            patience,
            SILENT_BRIDGE,
            &owner,
            || (started.elapsed() >= Duration::from_millis(400)).then_some("up"),
            || crate::wait::Worker::Gone,
        )
        .unwrap();
        assert_eq!(answered, Ok("up"));

        // It exits without serving: its mark goes with it, and the wait
        // ends at the next look.
        let started = Instant::now();
        let waited = std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                drop(mark);
            });
            await_start(
                patience,
                SILENT_BRIDGE,
                &owner,
                || None::<()>,
                || crate::wait::Worker::Gone,
            )
            .unwrap()
        });
        assert_eq!(waited, Err(crate::wait::GaveUp::Gone));
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(!starting_path(&owner).exists());

        // A mark a crashed bridge left behind names a process that is gone.
        fs::write(starting_path(&owner), "pid 4294967290 started 5\n").unwrap();
        let started = Instant::now();
        let waited = await_start(
            patience,
            SILENT_BRIDGE,
            &owner,
            || None::<()>,
            || crate::wait::Worker::Gone,
        )
        .unwrap();
        assert_eq!(waited, Err(crate::wait::GaveUp::Gone));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// This process's mark, as a starter writes it.
    fn own_mark(started: Option<u64>) -> String {
        let own = crate::wait::ProcessId::current();
        match started.or(own.started) {
            Some(started) => format!("{} 0123456789abcdef {started}\n", own.pid),
            None => format!("{} 0123456789abcdef\n", own.pid),
        }
    }

    /// Another alc's start is waited on while the starter its lock names is
    /// alive - its pid and its start time; a lock naming no live starter, a
    /// reused pid, or a pid alone, only for the old timeout.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_waiter_follows_the_starter_its_lock_names() {
        let temp = tempfile::tempdir().unwrap();
        crate::remote::restricted_dir(&files::run_dir(temp.path())).unwrap();
        let lock = files::lock_path(temp.path());
        let owner = owner_lock_path(temp.path());
        fs::write(&lock, own_mark(None)).unwrap();
        assert_eq!(lock_starter(&lock), crate::wait::Worker::Alive);
        let started = Instant::now();
        let waited = await_start(
            quick(),
            SILENT_BRIDGE,
            &owner,
            || None::<()>,
            || lock_starter(&lock),
        )
        .unwrap();
        assert_eq!(waited, Err(crate::wait::GaveUp::Stuck));
        assert!(started.elapsed() >= Duration::from_millis(200));

        let reused = crate::wait::ProcessId::current().started.unwrap() + 1;
        for mark in [
            "4294967290 0123456789abcdef 5\n".to_owned(),
            // This pid, given to this process after the starter died.
            own_mark(Some(reused)),
            // An older alc's mark, and one caught before its newline.
            format!("{} 0123456789abcdef", std::process::id()),
            own_mark(None).trim_end().to_owned(),
        ] {
            fs::write(&lock, &mark).unwrap();
            assert_eq!(
                lock_starter(&lock),
                crate::wait::Worker::Unknown,
                "{mark:?}"
            );
            let waited = await_start(
                quick(),
                SILENT_BRIDGE,
                &owner,
                || None::<()>,
                || lock_starter(&lock),
            )
            .unwrap();
            assert_eq!(waited, Err(crate::wait::GaveUp::Silent), "{mark:?}");
        }
    }

    /// A lock half a minute old is a dead starter's only if its starter is
    /// dead: a live one, slow to start a bridge, keeps it. A reused pid is
    /// not a live starter.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_old_lock_whose_starter_is_alive_is_not_stale() {
        let temp = tempfile::tempdir().unwrap();
        let lock = stale_lock(temp.path());
        let aged = |mark: &str| {
            fs::write(&lock, mark).unwrap();
            let file = fs::File::options().write(true).open(&lock).unwrap();
            file.set_modified(SystemTime::now() - STALE_LOCK - Duration::from_secs(5))
                .unwrap();
        };
        aged(&own_mark(None));
        assert!(!lock_is_stale(&lock));
        for mark in [
            "4294967290 0123456789abcdef 5\n".to_owned(),
            own_mark(Some(crate::wait::ProcessId::current().started.unwrap() + 1)),
            format!("{} 0123456789abcdef", std::process::id()),
        ] {
            aged(&mark);
            assert!(lock_is_stale(&lock), "{mark:?}");
        }
    }
}
