pub mod agy;
pub mod aider;
pub mod claude;
pub mod claude_settings;
pub mod cline;
pub mod codex;
pub mod copilot;
pub mod crush;
pub mod gemini;
pub mod goose;
pub mod grok;
pub mod hermes;
pub mod kilo;
pub mod kimi;
pub(crate) mod metrics;
pub mod opencode;
pub mod openhands;
pub mod pi;
pub mod qwen;
pub mod vibe;

use std::ffi::OsString;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::config::{Agent, Provider, Store};
use crate::launch::{BridgePlan, LaunchOverrides, LaunchSpec};

/// What `<program> --version` printed, as (status, stdout, stderr).
///
/// Run without reading the caller's terminal. As in the updater, a
/// wrapper's descendants must not keep a pipe open past the deadline, so
/// output goes to temporary files. Only a small version banner is useful.
///
/// `stderr` is kept only when asked for, and then apart from stdout: Pi
/// before 0.77.0 prints its version there, while for other agents it is
/// noise that must not cost the answer. `cwd` is the session's directory
/// when a hub launches for someone else, because a version manager's shim
/// picks the version by directory.
fn version_output(
    program: &Path,
    timeout: Duration,
    cwd: Option<&Path>,
    keep_stderr: bool,
) -> Option<(ExitStatus, String, String)> {
    const OUTPUT_LIMIT: u64 = 64 * 1024;
    let mut stdout = tempfile::tempfile().ok()?;
    let mut stderr = keep_stderr.then(tempfile::tempfile).transpose().ok()?;
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().ok()?);
    match &stderr {
        Some(file) => command.stderr(file.try_clone().ok()?),
        None => command.stderr(Stdio::null()),
    };
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().ok()?;
    let small = |file: &std::fs::File| file.metadata().is_ok_and(|meta| meta.len() <= OUTPUT_LIMIT);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if Instant::now() < deadline
                    && small(&stdout)
                    && stderr.as_ref().is_none_or(small) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = |file: &mut std::fs::File| {
        file.rewind().ok()?;
        let mut output = Vec::new();
        file.take(OUTPUT_LIMIT + 1).read_to_end(&mut output).ok()?;
        (output.len() as u64 <= OUTPUT_LIMIT).then(|| String::from_utf8_lossy(&output).into_owned())
    };
    let printed = text(&mut stdout)?;
    let errors = match stderr.as_mut() {
        Some(file) => text(file)?,
        None => String::new(),
    };
    Some((status, printed, errors))
}

fn profile_hash(profile: &str) -> String {
    Sha256::digest(profile.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Keep state separate even for profiles with the same endpoint. The
/// absolute path survives a change of working directory in the hub.
fn profile_data_dir(config_dir: &Path, agent: Agent, profile: &str) -> Result<PathBuf> {
    let hash = profile_hash(profile);
    Ok(std::path::absolute(config_dir)?
        .join(agent.as_str())
        .join(format!("data-{hash}")))
}

/// System management locations are fixed in a shipped binary. Integration
/// tests point debug builds at an isolated directory instead.
fn system_path(default: &str, _test_var: &str) -> Option<PathBuf> {
    if !cfg!(unix) || cfg!(test) {
        return None;
    }
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(_test_var) {
        return Some(path.into());
    }
    Some(default.into())
}

/// Report the option name alone. An attached value may be a credential.
fn refuse_flag(agent: Agent, flag: &str, reason: &str) -> Result<()> {
    anyhow::bail!(
        "cannot pass `{flag}` through `alc {agent}` because {reason}. Run `{agent}` directly to use it"
    )
}

pub fn build(
    agent: Agent,
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    match agent {
        Agent::Claude => claude::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Cline => cline::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Hermes => hermes::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Grok => grok::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Codex => codex::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Crush => crush::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Copilot => {
            copilot::build(spec, store, profile_name, provider, passthrough, overrides)
        }
        Agent::Opencode => {
            opencode::build(spec, store, profile_name, provider, passthrough, overrides)
        }
        Agent::Openhands => {
            openhands::build(spec, store, profile_name, provider, passthrough, overrides)
        }
        Agent::Pi => pi::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Goose => goose::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Vibe => vibe::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Qwen => qwen::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Kimi => kimi::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Agy => agy::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Kilo => kilo::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Aider => aider::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Gemini => gemini::build(spec, store, profile_name, provider, passthrough, overrides),
    }
}

/// Hand the agent the running session bridge's endpoint and credential.
pub fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    match spec.agent {
        Agent::Claude => claude::apply_bridge(spec, base_url, token, plan),
        Agent::Cline => cline::apply_bridge(spec, base_url, token, plan),
        Agent::Hermes | Agent::Grok => anyhow::bail!("{}", spec.agent.requirement()),
        Agent::Codex => codex::apply_bridge(spec, base_url, token, plan),
        Agent::Copilot => copilot::apply_bridge(spec, base_url, token, plan),
        Agent::Crush => crush::apply_bridge(spec, base_url, token, plan),
        Agent::Goose => goose::apply_bridge(spec, base_url, token, plan),
        Agent::Kimi => kimi::apply_bridge(spec, base_url, token, plan),
        Agent::Opencode => opencode::apply_bridge(spec, base_url, token, plan),
        Agent::Openhands => openhands::apply_bridge(spec, base_url, token, plan),
        Agent::Pi => pi::apply_bridge(spec, base_url, token, plan),
        Agent::Vibe => vibe::apply_bridge(spec, base_url, token, plan),
        Agent::Qwen => qwen::apply_bridge(spec, base_url, token, plan),
        Agent::Agy => agy::apply_bridge(spec, base_url, token, plan),
        Agent::Kilo => kilo::apply_bridge(spec, base_url, token, plan),
        Agent::Aider => aider::apply_bridge(spec, base_url, token, plan),
        Agent::Gemini => gemini::apply_bridge(spec, base_url, token, plan),
    }
}
