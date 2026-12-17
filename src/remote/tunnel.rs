//! `alc remote tunnel`: puts the page on a tunnel in one command.
//!
//! The manual version was three steps that had to happen in the right order
//! and against the right port: allow the tunnel's hostname, restart the hub
//! so it noticed, start the tunnel against whichever port this runtime's hub
//! happened to get. A Cloudflare quick tunnel made it worse, because its
//! hostname is random and only known once the tunnel prints it.
//!
//! This runs the tunnel in the foreground and asks the running hub to answer
//! to exactly that tunnel's hostname for as long as the tunnel lives (see
//! `CtlRequest::HoldHost`). Nothing is written to `remote.toml`, no wildcard
//! is added, and the hub drops this hold when the control connection ends.
//! Another hold or a configured rule may still allow the same name.
//!
//! The tunnel program connects to the hub on loopback. The hub still uses
//! its configured bind, which can also expose it directly on the LAN.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::remote::{ctl, hub, qr};

/// Which tunnel to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// `cloudflared tunnel --url`: a quick tunnel, public, random hostname.
    Cloudflare,
    /// `tailscale serve`: HTTPS inside your tailnet only.
    Tailscale,
}

impl Provider {
    fn program(self) -> &'static str {
        match self {
            Self::Cloudflare => "cloudflared",
            Self::Tailscale => "tailscale",
        }
    }

    fn install_hint(self) -> &'static str {
        match self {
            Self::Cloudflare => {
                if cfg!(target_os = "macos") {
                    "install it with `brew install cloudflared`"
                } else if cfg!(windows) {
                    "install it with `winget install --id Cloudflare.cloudflared`"
                } else {
                    "install cloudflared from https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/"
                }
            }
            Self::Tailscale => {
                "install Tailscale from https://tailscale.com/download and sign in, then run this again"
            }
        }
    }
}

/// The hub a tunnel is opened for, as `remote::run_command` resolved it.
pub(crate) struct Target {
    pub run_dir: PathBuf,
    pub ctl: String,
    pub port: u16,
    pub operator: String,
    /// The runtime, for the status line when more than one could exist.
    pub scope: String,
}

/// How long cloudflared gets to print its hostname. A quick tunnel is
/// usually up in two or three seconds; this is for a slow network.
const CLOUDFLARE_STARTUP: Duration = Duration::from_secs(60);

/// How long after the hostname appears alc waits for cloudflared to report
/// a registered connection before printing the link anyway.
const CLOUDFLARE_CONNECTED: Duration = Duration::from_secs(15);

/// How long alc waits after sending SIGTERM to the tunnel before killing it.
///
/// cloudflared finishes requests in flight before exiting, and a service
/// manager stopping alc waits longer than this before escalating to SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Lines of the tunnel program's output kept to show if it fails.
const TAIL: usize = 30;

/// Finds the tunnel program, or says how to install it.
pub(crate) fn find(provider: Provider) -> Result<PathBuf> {
    if let Ok(found) = which::which(provider.program()) {
        return Ok(found);
    }
    // The Mac App Store and standalone Tailscale apps ship the CLI inside
    // the bundle and only put it on PATH if asked to.
    if provider == Provider::Tailscale && cfg!(target_os = "macos") {
        let bundled = Path::new("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        if bundled.is_file() {
            return Ok(bundled.to_owned());
        }
    }
    bail!(
        "`{}` is not installed (or not on PATH); {}",
        provider.program(),
        provider.install_hint()
    )
}

/// Runs the tunnel until it ends or Ctrl-C, holding its hostname on the hub
/// meanwhile.
pub(crate) fn run(provider: Provider, program: &Path, target: &Target) -> Result<u8> {
    let local = format!("http://127.0.0.1:{}", target.port);
    interrupts_reach_only_the_tunnel();
    match provider {
        Provider::Cloudflare => run_cloudflare(program, &local, target),
        Provider::Tailscale => run_tailscale(program, &local, target),
    }
}

fn run_cloudflare(program: &Path, local: &str, target: &Target) -> Result<u8> {
    println!(
        "starting a Cloudflare quick tunnel to {local} (runtime {})…",
        target.scope
    );
    let mut command = tunnel_command(program);
    command.args(["tunnel", "--no-autoupdate", "--url", local]);
    let (mut child, lines) = spawn(command)?;
    let mut tail = VecDeque::new();

    // The hostname is cloudflared's to choose, so nothing can be allowed
    // until it has said what it is.
    let host = match wait_for(
        &mut child,
        &lines,
        &mut tail,
        CLOUDFLARE_STARTUP,
        &STOP,
        STOP_GRACE,
        cloudflare_host,
    ) {
        Ok(host) => host,
        Err(error) if startup_cancelled(STOP.is_interrupted(), &error) => {
            println!("tunnel cancelled before it started.");
            return Ok(0);
        }
        Err(error) => {
            return Err(
                anyhow::Error::new(error).context("cloudflared did not open a quick tunnel")
            );
        }
    };
    let hold = ctl::hold_host_at(&target.run_dir, &target.ctl, &host)?;
    let connected = wait_for(
        &mut child,
        &lines,
        &mut tail,
        CLOUDFLARE_CONNECTED,
        &STOP,
        STOP_GRACE,
        |line| line.contains("Registered tunnel connection").then_some(()),
    );
    match connected {
        Ok(()) => {}
        Err(error) if startup_cancelled(STOP.is_interrupted(), &error) => {
            release_hold(hold, &host, 0);
            return Ok(0);
        }
        Err(error @ WaitError::Exited { .. }) => {
            drop(hold);
            return Err(anyhow::Error::new(error)
                .context("cloudflared exited before registering a tunnel connection"));
        }
        Err(WaitError::TimedOut { .. }) => {
            // Not fatal: the hostname is live, cloudflared just has not said
            // its edge connection is registered yet.
            eprintln!(
                "cloudflared has not confirmed its connection yet; the link may take a moment to start working"
            );
        }
    }

    announce(&host, target, Exposure::Internet);
    let code = follow(&mut child, &lines, &STOP, STOP_GRACE, |line| {
        // cloudflared logs every connection event; only its errors are news.
        if line.contains(" ERR ") {
            eprintln!("  cloudflared: {}", line.trim());
        }
    });
    release_hold(hold, &host, code);
    Ok(code)
}

fn run_tailscale(program: &Path, local: &str, target: &Target) -> Result<u8> {
    let status = tunnel_command(program)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("failed to ask tailscale for its status")?;
    if !status.status.success() {
        bail!("`tailscale status` failed; is the Tailscale service running? (`tailscale up`)");
    }
    let host = tailscale_host(&String::from_utf8_lossy(&status.stdout))?;
    // The name is known up front here, so it is held before the tunnel
    // exists: the first request through it is already answered.
    let hold = ctl::hold_host_at(&target.run_dir, &target.ctl, &host)?;

    println!(
        "starting `tailscale serve` for https://{host} → {local} (runtime {})…",
        target.scope
    );
    let mut command = tunnel_command(program);
    command.args(["serve", local]);
    let (mut child, lines) = spawn(command)?;
    let mut tail = VecDeque::new();

    // tailscale's own messages matter here - the first run may ask for HTTPS
    // to be enabled on the tailnet, with a link to do it - so they are all
    // passed through, and the page link is printed once tailscale says it is
    // serving rather than on a guess.
    let ready = wait_for(
        &mut child,
        &lines,
        &mut tail,
        Duration::MAX,
        &STOP,
        STOP_GRACE,
        |line| {
            eprintln!("  tailscale: {}", line.trim_end());
            tailscale_ready(line, &host).then_some(())
        },
    );
    if let Err(error) = ready {
        if startup_cancelled(STOP.is_interrupted(), &error) {
            release_hold(hold, &host, 0);
            return Ok(0);
        }
        drop(hold);
        return Err(anyhow::Error::new(error).context("`tailscale serve` did not start"));
    }

    announce(&host, target, Exposure::Tailnet);
    let code = follow(&mut child, &lines, &STOP, STOP_GRACE, |line| {
        eprintln!("  tailscale: {}", line.trim_end());
    });
    release_hold(hold, &host, code);
    Ok(code)
}

fn release_hold(hold: ctl::CtlStream, host: &str, code: u8) {
    drop(hold);
    if code == 0 {
        println!("tunnel closed. Released this tunnel's hold on {host}");
    } else {
        eprintln!("released this tunnel's hold on {host}.");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exposure {
    Internet,
    Tailnet,
}

/// The link, its code, and what handing it out means.
fn announce(host: &str, target: &Target, exposure: Exposure) {
    let url = format!("https://{host}/#k={}", target.operator);
    println!();
    println!("  open  {url}");
    qr::print(&qr::plan(&url, &qr::Terminal::detect()));
    for line in warning(exposure) {
        println!("  {line}");
    }
    println!(
        "  to replace this link, run `alc --runtime {} remote token --rotate` and check the result.",
        target.scope
    );
    println!("  ctrl-c closes the tunnel; your sessions keep running.");
}

/// What the user is told about the link they are about to scan or share.
fn warning(exposure: Exposure) -> [&'static str; 2] {
    match exposure {
        Exposure::Internet => [
            "this link is on the public internet: anyone who has it can type into your sessions,",
            "with your permissions on this machine. Keep it to yourself.",
        ],
        Exposure::Tailnet => [
            "reachable from devices in your tailnet: anyone there who has this link can type into",
            "your sessions, with your permissions on this machine. Keep it to yourself.",
        ],
    }
}

/// The tunnel only needs the local address, never a bearer from the shell.
fn tunnel_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    for (name, _) in crate::remote::settings::ROLES {
        command.env_remove(name);
    }
    command
}

/// Starts the tunnel program with its output collected line by line.
///
/// Ties the tunnel's lifetime to alc where the platform supports it: on Linux
/// via `PR_SET_PDEATHSIG` (SIGTERM when alc dies, including on SIGKILL) and on
/// Windows via a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job object. macOS has no
/// kernel equivalent to `PR_SET_PDEATHSIG`, so a `SIGKILL` to alc there cannot
/// stop the tunnel automatically; SIGTERM, SIGHUP and SIGINT are handled.
fn spawn(mut command: Command) -> Result<(ChildGuard, Receiver<String>)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;

        // `PR_SET_PDEATHSIG` fires when the thread that called `fork` exits,
        // not merely when the whole process does. `tunnel::run` runs
        // synchronously on the main thread for the entire lifetime of
        // `alc remote tunnel`, so that thread only exits when alc itself does.
        let parent_pid = std::process::id() as libc::pid_t;
        // SAFETY: `prctl`, `getppid`, and `_exit` are async-signal-safe and
        // perform no allocation or locking between `fork` and `exec`.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // Close the fork-to-prctl race: if alc died before `prctl`
                // ran, our parent has already changed and PDEATHSIG will never
                // fire.
                if libc::getppid() != parent_pid {
                    libc::_exit(0);
                }
                Ok(())
            });
        }
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to start {:?}", command.get_program()))?;
    #[cfg(windows)]
    let job = match crate::remote::win::KillOnCloseJob::assign(&child) {
        Ok(job) => Some(job),
        Err(error) => {
            eprintln!(
                "warning: could not bind tunnel to a Windows job object ({error}); the tunnel would outlive alc if alc is killed"
            );
            None
        }
    };
    let (sender, lines) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        pump(stdout, sender.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        pump(stderr, sender);
    }
    Ok((
        ChildGuard {
            child,
            #[cfg(unix)]
            term_sent: None,
            #[cfg(unix)]
            killed: false,
            #[cfg(windows)]
            _job: job,
        },
        lines,
    ))
}

/// Forwards one pipe's lines. Kept reading for the tunnel's whole life, or
/// a chatty cloudflared would fill the pipe and stall.
fn pump(pipe: impl Read + Send + 'static, sender: mpsc::Sender<String>) {
    thread::Builder::new()
        .name("alc-tunnel-output".to_owned())
        .spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if sender
                            .send(String::from_utf8_lossy(&line).into_owned())
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        })
        .ok();
}

/// Why `wait_for` stopped without seeing the line it looked for.
#[derive(Debug)]
enum WaitError {
    Exited { status: ExitStatus, tail: String },
    TimedOut { tail: String },
}

impl fmt::Display for WaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exited { status, tail } => write!(f, "it exited ({status}){tail}"),
            Self::TimedOut { tail } => {
                write!(f, "it gave no sign of being ready in time{tail}")
            }
        }
    }
}

impl std::error::Error for WaitError {}

/// Reads lines until `found` picks one, the program exits, or `limit`
/// passes. On failure the error carries the program's last lines, which is
/// usually where it said why.
///
/// An exit is only reported once the output has run dry: the program's last
/// lines are still in the channel when it is first seen to have gone, and
/// they are the ones that say why. A stop that was asked for is passed on
/// to the program on every turn of the loop, output or not.
fn wait_for<T>(
    child: &mut ChildGuard,
    lines: &Receiver<String>,
    tail: &mut VecDeque<String>,
    limit: Duration,
    signals: &StopSignals,
    grace: Duration,
    mut found: impl FnMut(&str) -> Option<T>,
) -> std::result::Result<T, WaitError> {
    let deadline = Instant::now().checked_add(limit);
    let mut disconnected = false;
    loop {
        // While a stop is in progress the deadline no longer applies, and a
        // deadline already passed must not turn this into a busy loop.
        let step = match deadline {
            Some(deadline) if !signals.should_terminate_child() => deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250)),
            _ => Duration::from_millis(250),
        };
        let mut dry = disconnected;
        if disconnected {
            // Both pipes are closed but the program may still be running.
            thread::sleep(Duration::from_millis(50));
        } else {
            match lines.recv_timeout(step) {
                Ok(line) => {
                    if let Some(value) = found(&line) {
                        return Ok(value);
                    }
                    if tail.len() == TAIL {
                        tail.pop_front();
                    }
                    tail.push_back(line.trim_end().to_owned());
                }
                Err(RecvTimeoutError::Timeout) => dry = true,
                Err(RecvTimeoutError::Disconnected) => {
                    disconnected = true;
                    dry = true;
                }
            }
        }
        match child.poll_stop(signals, grace) {
            StopStep::Exited(status) if dry => {
                return Err(WaitError::Exited {
                    status,
                    tail: shown(tail),
                });
            }
            StopStep::Killed(notice) => eprintln!("{notice}"),
            StopStep::Exited(_) | StopStep::Running | StopStep::Unknown(_) => {}
        }
        // A stop in progress ends with the program's exit, which the kill
        // after the grace period guarantees; it is not a start-up timeout.
        if dry
            && !signals.should_terminate_child()
            && deadline.is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(WaitError::TimedOut { tail: shown(tail) });
        }
    }
}

fn shown(tail: &VecDeque<String>) -> String {
    if tail.is_empty() {
        String::new()
    } else {
        format!(
            "; its last output:\n{}",
            tail.iter().cloned().collect::<Vec<_>>().join("\n")
        )
    }
}

/// Passes output on until the tunnel ends, then says how it ended.
///
/// Like `wait_for`, it reads what the program still had to say before it
/// reports the exit.
fn follow(
    child: &mut ChildGuard,
    lines: &Receiver<String>,
    signals: &StopSignals,
    grace: Duration,
    mut each: impl FnMut(&str),
) -> u8 {
    let mut disconnected = false;
    let status = loop {
        let mut dry = disconnected;
        if disconnected {
            thread::sleep(Duration::from_millis(50));
        } else {
            match lines.recv_timeout(Duration::from_millis(250)) {
                Ok(line) => each(&line),
                Err(RecvTimeoutError::Timeout) => dry = true,
                Err(RecvTimeoutError::Disconnected) => {
                    disconnected = true;
                    dry = true;
                }
            }
        }
        match child.poll_stop(signals, grace) {
            StopStep::Exited(status) if dry => break Ok(status),
            StopStep::Killed(notice) => eprintln!("{notice}"),
            // With its output closed and its status unreadable there is
            // nothing left that could say the program ended.
            StopStep::Unknown(error) if disconnected => break Err(error),
            StopStep::Exited(_) | StopStep::Running | StopStep::Unknown(_) => {}
        }
    };
    let (code, message) = tunnel_exit(signals.is_interrupted(), status);
    if let Some(message) = message {
        eprintln!("{message}");
    }
    code
}

/// Whether a failed start-up wait was a user-requested cancel rather than a
/// start-up failure.
///
/// Only a program exit after an interrupt counts: a timeout with no exit
/// means the tunnel did not stop on Ctrl-C (or timed out before one arrived).
fn startup_cancelled(interrupted: bool, error: &WaitError) -> bool {
    interrupted && matches!(error, WaitError::Exited { .. })
}

/// Decides the exit code and stderr line once the tunnel process has ended.
///
/// A tunnel ended by Ctrl-C exits non-zero on some platforms and zero on
/// others; either way it ended because it was asked to, so that is a
/// success. Without an interrupt, the tunnel died on its own and the caller
/// (a person or a service manager) needs a non-zero exit.
fn tunnel_exit(interrupted: bool, wait: io::Result<ExitStatus>) -> (u8, Option<String>) {
    if interrupted {
        return (0, None);
    }
    let detail = match wait {
        Ok(status) => status.to_string(),
        Err(error) => format!("could not read exit status: {error}"),
    };
    (
        1,
        Some(format!(
            "tunnel ended on its own ({detail}); the link no longer works"
        )),
    )
}

/// What alc says when the tunnel program had to be killed.
#[cfg(unix)]
fn forced_kill_notice() -> &'static str {
    "tunnel did not stop when asked and was killed"
}

/// What one look at the tunnel program found.
enum StopStep {
    Running,
    /// It outlasted the grace period after being asked to stop, and was
    /// killed just now. Carries the line to print.
    #[cfg_attr(not(unix), allow(dead_code))]
    Killed(&'static str),
    Exited(ExitStatus),
    /// Its status could not be read.
    Unknown(io::Error),
}

/// Kills the tunnel if alc leaves early, so an error path cannot leave a
/// public tunnel running to a hub that no longer answers to it.
struct ChildGuard {
    child: Child,
    #[cfg(unix)]
    term_sent: Option<Instant>,
    #[cfg(unix)]
    killed: bool,
    // Closed on drop after `child` has been waited for in `Drop::drop`.
    #[cfg(windows)]
    _job: Option<crate::remote::win::KillOnCloseJob>,
}

impl ChildGuard {
    fn poll_stop(&mut self, signals: &StopSignals, grace: Duration) -> StopStep {
        match self.child.try_wait() {
            Ok(Some(status)) => return StopStep::Exited(status),
            Ok(None) => {}
            Err(error) => return StopStep::Unknown(error),
        }
        #[cfg(unix)]
        {
            if !signals.should_terminate_child() {
                return StopStep::Running;
            }
            if let Some(sent) = self.term_sent {
                if !self.killed && sent.elapsed() >= grace {
                    let _ = self.child.kill();
                    self.killed = true;
                    return StopStep::Killed(forced_kill_notice());
                }
            } else {
                send_sigterm(self.child.id());
                self.term_sent = Some(Instant::now());
            }
        }
        #[cfg(not(unix))]
        let _ = (signals, grace);
        StopStep::Running
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(unix)]
fn send_sigterm(pid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pid)
        && pid > 0
    {
        // SAFETY: `try_wait` returned `None` on this thread immediately before
        // this call, so the child has not been reaped and its pid cannot have
        // been reused. `pid > 0` ensures we never signal our own process group.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

/// Signals observed while a tunnel is running.
///
/// `interrupted` is set for any requested close (Ctrl-C, SIGTERM, SIGHUP, or
/// Ctrl-Break on Windows). `terminate_child` is set only when alc itself was
/// signalled without the terminal also signalling the tunnel child (SIGTERM or
/// SIGHUP on Unix), so alc must forward termination to the child.
struct StopSignals {
    interrupted: AtomicBool,
    terminate_child: AtomicBool,
}

impl StopSignals {
    const fn new() -> Self {
        Self {
            interrupted: AtomicBool::new(false),
            terminate_child: AtomicBool::new(false),
        }
    }

    fn reset(&self) {
        self.interrupted.store(false, Ordering::Release);
        self.terminate_child.store(false, Ordering::Release);
    }

    fn record_interrupt(&self) {
        self.interrupted.store(true, Ordering::Release);
    }

    #[cfg(unix)]
    fn record_terminate(&self) {
        // Store `interrupted` before `terminate_child` so any thread observing
        // `terminate_child` with Acquire also observes `interrupted`.
        self.interrupted.store(true, Ordering::Release);
        self.terminate_child.store(true, Ordering::Release);
    }

    fn is_interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Acquire)
    }

    fn should_terminate_child(&self) -> bool {
        self.terminate_child.load(Ordering::Acquire)
    }
}

/// Process-wide signal flags for `alc remote tunnel`.
static STOP: StopSignals = StopSignals::new();

pub(crate) fn record_interrupt() {
    STOP.record_interrupt();
}

/// Lets Ctrl-C end the tunnel and not alc, and forwards SIGTERM/SIGHUP from
/// alc to the tunnel.
///
/// The terminal delivers Ctrl-C to the tunnel program and to alc alike.
/// The tunnel should die of it; alc should outlive it by long enough to
/// close the hold and say the tunnel is gone. A handler rather than an
/// ignore disposition, because an ignored SIGINT is inherited across exec
/// and the tunnel would then never stop. SIGTERM and SIGHUP reach alc alone
/// (e.g. from `kill` or a service manager), so their handler asks the wait
/// loop to signal the tunnel child.
fn interrupts_reach_only_the_tunnel() {
    STOP.reset();
    #[cfg(unix)]
    {
        extern "C" fn on_sigint(_: libc::c_int) {
            record_interrupt();
        }
        extern "C" fn on_terminate(_: libc::c_int) {
            STOP.record_terminate();
        }
        // SAFETY: both handlers only store to process-wide AtomicBools, which
        // is async-signal-safe.
        unsafe {
            libc::signal(
                libc::SIGINT,
                on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGTERM,
                on_terminate as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGHUP,
                on_terminate as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
    #[cfg(windows)]
    crate::remote::win::ignore_console_interrupts();
}

/// The quick tunnel's hostname, if this line of cloudflared's output is the
/// one that announces it.
///
/// cloudflared's log also carries Cloudflare's own documentation and terms
/// links and, on failure, the `api.trycloudflare.com` endpoint it called, so
/// "the first https link" would be wrong. Only a single-label name under
/// `trycloudflare.com` that is not the API counts.
pub(crate) fn cloudflare_host(line: &str) -> Option<String> {
    const SUFFIX: &str = ".trycloudflare.com";
    line.match_indices("https://").find_map(|(at, scheme)| {
        let rest = &line[at + scheme.len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
            .unwrap_or(rest.len());
        let host = rest[..end].trim_end_matches('.').to_ascii_lowercase();
        let label = host.strip_suffix(SUFFIX)?;
        if label.is_empty() || label.contains('.') || label == "api" {
            return None;
        }
        hub::held_host_entry(&host).ok()
    })
}

/// This machine's name in its tailnet, from `tailscale status --json`.
pub(crate) fn tailscale_host(json: &str) -> Result<String> {
    let status: serde_json::Value =
        serde_json::from_str(json).context("tailscale's status was not JSON alc can read")?;
    let state = status
        .get("BackendState")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if state != "Running" {
        bail!(
            "Tailscale is not connected (state: {}); run `tailscale up` and try again",
            if state.is_empty() { "unknown" } else { state }
        );
    }
    let name = status
        .pointer("/Self/DNSName")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim_end_matches('.');
    if name.is_empty() {
        bail!(
            "this machine has no tailnet name; turn on MagicDNS and HTTPS certificates in the Tailscale admin console"
        );
    }
    hub::held_host_entry(name)
}

/// Whether `tailscale serve` has said it is serving this machine's name.
pub(crate) fn tailscale_ready(line: &str, host: &str) -> bool {
    line.contains(&format!("https://{host}")) || line.contains("Press Ctrl+C to exit")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from cloudflared 2024.x starting a quick tunnel, including
    /// the lines that carry other https links.
    const CLOUDFLARED: &str = "\
2024-05-01T10:00:00Z INF Thank you for trying Cloudflare Tunnel. Doing so, without a Cloudflare account, is a quick way to experiment and try it out. However, be aware that these account-less Tunnels have no uptime guarantee, are subject to the Cloudflare Online Services Terms of Use (https://www.cloudflare.com/website-terms/), and Cloudflare reserves the right to investigate your use of Tunnels for violations of such terms. If you intend to use Tunnels in production you should use a pre-created named tunnel by following: https://developers.cloudflare.com/cloudflare-one/connections/connect-networks
2024-05-01T10:00:00Z INF Requesting new quick Tunnel on trycloudflare.com...
2024-05-01T10:00:02Z INF +--------------------------------------------------------------------------------------------+
2024-05-01T10:00:02Z INF |  Your quick Tunnel has been created! Visit it at (it may take some time to be reachable):  |
2024-05-01T10:00:02Z INF |  https://seasonal-deck-organisms-sf.trycloudflare.com                                      |
2024-05-01T10:00:02Z INF +--------------------------------------------------------------------------------------------+
2024-05-01T10:00:02Z INF Cannot determine default configuration path. No file [config.yml config.yaml] in [~/.cloudflared ~/.cloudflare-warp ~/cloudflare-warp /etc/cloudflared /usr/local/etc/cloudflared]
2024-05-01T10:00:02Z INF Version 2024.4.1
2024-05-01T10:00:03Z INF Registered tunnel connection connIndex=0 connection=1b3b5c1e event=0 ip=198.41.200.13 location=sjc07 protocol=quic
";

    #[test]
    fn the_quick_tunnel_hostname_is_read_from_cloudflareds_banner() {
        let found: Vec<String> = CLOUDFLARED.lines().filter_map(cloudflare_host).collect();
        assert_eq!(found, ["seasonal-deck-organisms-sf.trycloudflare.com"]);
    }

    /// A failed request names the API endpoint, which must never be taken
    /// for the tunnel's own name.
    #[test]
    fn the_api_endpoint_and_other_links_are_not_a_tunnel() {
        for line in [
            r#"2024-05-01T10:00:01Z ERR failed to request quick Tunnel: Post "https://api.trycloudflare.com/tunnel": dial tcp: lookup api.trycloudflare.com: no such host"#,
            "see https://developers.cloudflare.com/cloudflare-one/",
            "https://trycloudflare.com/",
            "https://a.b.trycloudflare.com",
            "https://evil.example/?x=.trycloudflare.com",
            "https://evil-trycloudflare.com",
            "no link here",
        ] {
            assert_eq!(cloudflare_host(line), None, "{line}");
        }
    }

    #[test]
    fn a_hostname_is_lowercased_and_stops_at_the_first_non_host_character() {
        assert_eq!(
            cloudflare_host("INF |  https://Quiet-River.TryCloudflare.com/ |").as_deref(),
            Some("quiet-river.trycloudflare.com")
        );
    }

    /// Trimmed from `tailscale status --json` on a connected machine.
    #[test]
    fn the_tailnet_name_comes_from_tailscale_status() {
        let json = r#"{"Version":"1.76.1","BackendState":"Running",
            "Self":{"HostName":"box","DNSName":"box.tail1a2b.ts.net.","Online":true}}"#;
        assert_eq!(tailscale_host(json).unwrap(), "box.tail1a2b.ts.net");
    }

    #[test]
    fn a_stopped_or_nameless_tailscale_says_what_to_do() {
        let stopped = r#"{"BackendState":"Stopped","Self":{"DNSName":""}}"#;
        assert!(
            tailscale_host(stopped)
                .unwrap_err()
                .to_string()
                .contains("tailscale up")
        );
        let nameless = r#"{"BackendState":"Running","Self":{"DNSName":""}}"#;
        assert!(
            tailscale_host(nameless)
                .unwrap_err()
                .to_string()
                .contains("MagicDNS")
        );
        assert!(tailscale_host("not json").is_err());
    }

    #[test]
    fn tailscale_serve_is_ready_when_it_names_the_link() {
        let host = "box.tail1a2b.ts.net";
        assert!(tailscale_ready("https://box.tail1a2b.ts.net/", host));
        assert!(tailscale_ready("Press Ctrl+C to exit.", host));
        assert!(!tailscale_ready("Available within your tailnet:", host));
        assert!(!tailscale_ready(
            "Serve is not enabled on your tailnet. To enable, visit: https://login.tailscale.com/f/serve?node=x",
            host
        ));
    }

    /// The warning is printed with every tunnel link, and has to say the two
    /// things a user must know: who can reach it, and what it lets them do.
    #[test]
    fn the_public_tunnel_says_who_can_use_the_link() {
        let public = warning(Exposure::Internet).join(" ");
        assert!(public.contains("public internet"));
        assert!(public.contains("anyone who has it can type"));
        assert!(warning(Exposure::Tailnet).join(" ").contains("tailnet"));
        for exposure in [Exposure::Internet, Exposure::Tailnet] {
            assert!(!warning(exposure).join(" ").contains("revokes it"));
        }
    }

    #[test]
    fn a_tunnel_child_does_not_inherit_pinned_tokens() {
        let command = tunnel_command(Path::new("tunnel"));
        for variable in ["ALC_REMOTE_CTL", "ALC_REMOTE_OPERATOR", "ALC_REMOTE_VIEWER"] {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == variable && value.is_none())
            );
        }
    }

    #[test]
    fn a_missing_program_names_how_to_install_it() {
        let hint = Provider::Cloudflare.install_hint();
        assert!(hint.contains("cloudflared"), "{hint}");
        assert!(Provider::Tailscale.install_hint().contains("tailscale.com"));
    }

    fn exit_status(code: i32) -> ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(code as u32)
        }
    }

    #[test]
    fn tunnel_exit_succeeds_only_when_an_interrupt_was_recorded() {
        assert_eq!(tunnel_exit(true, Ok(exit_status(0))), (0, None));
        assert_eq!(tunnel_exit(true, Ok(exit_status(1))), (0, None));

        for status in [exit_status(0), exit_status(1)] {
            let expected_status = status.to_string();
            let (code, message) = tunnel_exit(false, Ok(status));
            assert_eq!(code, 1);
            let message = message.expect("unexpected exit prints a diagnostic");
            assert!(message.contains(&expected_status), "{message}");
            assert!(message.contains("link no longer works"), "{message}");
        }

        let (code, message) = tunnel_exit(false, Err(io::Error::other("wait failed")));
        assert_eq!(code, 1);
        let message = message.expect("wait failure prints a diagnostic");
        assert!(message.contains("wait failed"), "{message}");
        assert!(message.contains("link no longer works"), "{message}");
    }

    #[test]
    fn startup_cancelled_only_when_interrupted_and_exited() {
        let exited = WaitError::Exited {
            status: exit_status(1),
            tail: String::new(),
        };
        let timed_out = WaitError::TimedOut {
            tail: String::new(),
        };
        assert!(startup_cancelled(true, &exited));
        assert!(!startup_cancelled(false, &exited));
        assert!(!startup_cancelled(true, &timed_out));
        assert!(!startup_cancelled(false, &timed_out));
    }

    /// Child target for `wait_for_distinguishes_exit_from_timeout`. Returns at
    /// once during normal test runs so `--include-ignored` never stalls here.
    #[test]
    fn wait_for_test_sleeper() {
        if std::env::var_os("ALC_TUNNEL_TEST_SLEEP").is_none() {
            return;
        }
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn wait_for_distinguishes_exit_from_timeout() {
        let exe = std::env::current_exe().unwrap();

        let mut fast = Command::new(&exe);
        fast.args(["--exact", "__alc_tunnel_wait_for_noop__"]);
        let (mut child, lines) = spawn(fast).unwrap();
        let mut tail = VecDeque::new();
        let signals = StopSignals::new();
        let exited = wait_for(
            &mut child,
            &lines,
            &mut tail,
            Duration::from_secs(10),
            &signals,
            STOP_GRACE,
            |line| line.contains("Registered tunnel connection").then_some(()),
        );
        let error = exited.unwrap_err();
        assert!(
            matches!(error, WaitError::Exited { .. }),
            "expected Exited, got {error:?}"
        );
        assert!(error.to_string().starts_with("it exited ("), "{error}");

        let mut slow = Command::new(&exe);
        slow.env("ALC_TUNNEL_TEST_SLEEP", "1")
            .args(["--exact", "remote::tunnel::tests::wait_for_test_sleeper"]);
        let (mut child, lines) = spawn(slow).unwrap();
        let mut tail = VecDeque::new();
        let timed_out = wait_for(
            &mut child,
            &lines,
            &mut tail,
            Duration::from_millis(100),
            &signals,
            STOP_GRACE,
            |line| line.contains("Registered tunnel connection").then_some(()),
        );
        let error = timed_out.unwrap_err();
        assert!(
            matches!(error, WaitError::TimedOut { .. }),
            "expected TimedOut, got {error:?}"
        );
        assert!(
            error
                .to_string()
                .starts_with("it gave no sign of being ready in time"),
            "{error}"
        );
        let before_drop = Instant::now();
        drop(child);
        assert!(
            before_drop.elapsed() < Duration::from_secs(5),
            "ChildGuard took {:?} to stop the timed-out child",
            before_drop.elapsed()
        );
    }

    /// The program's last lines are what say why it ended, and they are
    /// still on their way through the pipe when it is first seen to be gone.
    #[cfg(unix)]
    #[test]
    fn what_the_program_said_last_is_read_before_its_exit_is_reported() {
        let script = r#"i=0; while [ $i -lt 200 ]; do echo "line $i"; i=$((i+1)); done; echo last-words; exit 2"#;
        let signals = StopSignals::new();

        // Long enough for the program to have gone before the first line is
        // read, so every line is one that was left behind.
        let gone = Duration::from_millis(300);

        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let (mut child, lines) = spawn(command).unwrap();
        thread::sleep(gone);
        let mut tail = VecDeque::new();
        let error = wait_for(
            &mut child,
            &lines,
            &mut tail,
            Duration::from_secs(10),
            &signals,
            STOP_GRACE,
            |_| None::<()>,
        )
        .unwrap_err();
        match &error {
            WaitError::Exited { status, tail } => {
                assert_eq!(status.code(), Some(2));
                assert!(tail.ends_with("last-words"), "{tail}");
            }
            other => panic!("expected Exited, got {other:?}"),
        }

        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let (mut child, lines) = spawn(command).unwrap();
        thread::sleep(gone);
        let mut seen = Vec::new();
        let code = follow(&mut child, &lines, &signals, STOP_GRACE, |line| {
            seen.push(line.trim_end().to_owned());
        });
        assert_eq!(code, 1, "the program ended by itself");
        assert_eq!(seen.len(), 201);
        assert_eq!(seen.last().map(String::as_str), Some("last-words"));
    }

    #[cfg(unix)]
    #[test]
    fn terminate_signal_stops_child_during_follow() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let (mut child, lines) = spawn(command).unwrap();
        let signals = StopSignals::new();
        let start = Instant::now();

        let code = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                signals.record_terminate();
            });
            follow(&mut child, &lines, &signals, STOP_GRACE, |_| {})
        });

        assert_eq!(code, 0);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "follow took {:?} to stop sleep",
            start.elapsed()
        );
        assert!(child.child.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn terminate_signal_cancels_wait_for_with_bounded_and_unbounded_limits() {
        for limit in [Duration::from_secs(60), Duration::MAX] {
            let mut command = Command::new("sleep");
            command.arg("30");
            let (mut child, lines) = spawn(command).unwrap();
            let mut tail = VecDeque::new();
            let signals = StopSignals::new();
            let start = Instant::now();

            let result = thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(100));
                    signals.record_terminate();
                });
                wait_for(
                    &mut child,
                    &lines,
                    &mut tail,
                    limit,
                    &signals,
                    STOP_GRACE,
                    |_| None::<()>,
                )
            });

            let error = result.unwrap_err();
            assert!(
                matches!(error, WaitError::Exited { .. }),
                "limit {limit:?}: expected Exited, got {error:?}"
            );
            assert!(startup_cancelled(signals.is_interrupted(), &error));
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "limit {limit:?}: wait_for took {:?}",
                start.elapsed()
            );
            assert!(child.child.try_wait().unwrap().is_some());
        }
    }

    /// Uses `exec sleep 30` after `trap "" TERM` so `sh` is replaced in place
    /// (POSIX preserves ignored signals across `exec`): there is no separate
    /// `sleep` grandchild left behind when alc kills the child after the grace.
    #[cfg(unix)]
    #[test]
    fn child_ignoring_sigterm_is_killed_after_grace() {
        let notice = forced_kill_notice();
        assert!(
            notice.contains("did not stop") && notice.contains("killed"),
            "{notice}"
        );

        let mut command = Command::new("sh");
        command.args(["-c", r#"trap "" TERM; echo ready; exec sleep 30"#]);
        let (mut child, lines) = spawn(command).unwrap();
        let mut tail = VecDeque::new();
        let signals = StopSignals::new();
        wait_for(
            &mut child,
            &lines,
            &mut tail,
            Duration::from_secs(5),
            &signals,
            STOP_GRACE,
            |line| line.contains("ready").then_some(()),
        )
        .unwrap();

        let grace = Duration::from_millis(200);
        signals.record_terminate();
        let start = Instant::now();
        let code = follow(&mut child, &lines, &signals, grace, |_| {});

        assert_eq!(code, 0);
        assert!(child.killed, "expected child to be killed after grace");
        assert!(
            start.elapsed() >= grace && start.elapsed() < Duration::from_secs(5),
            "elapsed {:?}",
            start.elapsed()
        );
        assert!(child.child.try_wait().unwrap().is_some());
    }

    /// Ctrl-C sets `interrupted` without `terminate_child`, because the
    /// terminal already delivered SIGINT to the tunnel; alc must not send
    /// SIGTERM on its own.
    #[cfg(unix)]
    #[test]
    fn interrupt_without_terminate_does_not_signal_child() {
        let mut command = Command::new("sh");
        command.args(["-c", r#"trap "exit 42" TERM; echo ready; sleep 1; exit 7"#]);
        let (mut child, lines) = spawn(command).unwrap();
        let mut tail = VecDeque::new();
        let signals = StopSignals::new();
        wait_for(
            &mut child,
            &lines,
            &mut tail,
            Duration::from_secs(5),
            &signals,
            STOP_GRACE,
            |line| line.contains("ready").then_some(()),
        )
        .unwrap();

        signals.record_interrupt();
        let error = wait_for(
            &mut child,
            &lines,
            &mut tail,
            Duration::from_secs(10),
            &signals,
            STOP_GRACE,
            |_| None::<()>,
        )
        .unwrap_err();
        match &error {
            WaitError::Exited { status, .. } => assert_eq!(
                status.code(),
                Some(7),
                "child should exit normally with 7, not 42 from SIGTERM: {status}"
            ),
            other => panic!("expected Exited, got {other:?}"),
        }
        assert!(startup_cancelled(signals.is_interrupted(), &error));
    }

    /// Stands in for alc: starts a long-lived program the way the tunnel is
    /// started, says its pid, and waits to be killed.
    #[cfg(target_os = "linux")]
    #[test]
    fn stand_in_that_holds_a_program() {
        if std::env::var_os("ALC_TUNNEL_TEST_HOLDER").is_none() {
            return;
        }
        let mut command = Command::new("sleep");
        command.arg("60");
        let (child, _lines) = spawn(command).unwrap();
        println!("held={}", child.child.id());
        // The parent-death signal is tied to the thread that forked, so this
        // one has to stay. Bounded, so a test that failed before killing this
        // process leaves nothing behind for long.
        thread::sleep(Duration::from_secs(30));
    }

    /// The promise itself rather than the setting: the setting is kept per
    /// thread, so a test running on a thread of its own cannot read it back,
    /// and what matters is that the program goes when its parent is killed
    /// with no chance to run anything.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_started_here_ends_when_this_process_is_killed_outright() {
        /// Gone, or a zombie nobody has reaped yet, is not running.
        fn running(pid: u32) -> bool {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                // The state follows the name, which is in brackets and may
                // itself hold brackets and spaces.
                stat.rsplit(')')
                    .next()
                    .and_then(|rest| rest.split_whitespace().next())
                    .is_some_and(|state| state != "Z" && state != "X")
            })
        }

        let mut holder = Command::new(std::env::current_exe().unwrap())
            .env("ALC_TUNNEL_TEST_HOLDER", "1")
            .args([
                "--exact",
                "remote::tunnel::tests::stand_in_that_holds_a_program",
                "--nocapture",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(holder.stdout.take().unwrap());
        let pid: u32 = loop {
            let mut line = String::new();
            assert_ne!(
                output.read_line(&mut line).unwrap(),
                0,
                "the stand-in ended without naming the program it started"
            );
            // The harness may print the test's name on the same line first.
            if let Some(at) = line.find("held=") {
                break line[at + "held=".len()..].trim().parse().unwrap();
            }
        };
        assert!(
            running(pid),
            "the program should be running before the kill"
        );

        holder.kill().unwrap();
        holder.wait().unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while running(pid) {
            assert!(
                Instant::now() < deadline,
                "the program outlived the process that started it"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}
