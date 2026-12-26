pub mod agy;
pub mod aider;
pub mod claude;
mod claude_own;
pub mod claude_settings;
pub mod cline;
pub mod codex;
pub mod copilot;
pub mod crush;
pub mod gemini;
pub mod goose;
pub mod grok;
pub mod hermes;
pub mod junie;
pub mod kilo;
pub mod kimi;
pub(crate) mod metrics;
pub mod opencode;
pub mod openhands;
pub mod pi;
mod project_models;
pub mod qwen;
pub mod vibe;

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Agent, Provider, Store};
use crate::launch::{BridgePlan, LaunchOverrides, LaunchSpec};

/// Strips `//` line comments and `/* */` block comments outside JSON double-quoted
/// strings, preserving `//` and `/*` sequences inside string literals.
/// OpenCode also accepts a final comma in an object or array.
fn strip_json_comments(input: &str, trailing_commas: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push(ch);
            continue;
        }

        if ch == '/' {
            match chars.peek() {
                Some('/') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '*' && chars.peek() == Some(&'/') {
                            chars.next();
                            break;
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }

        if trailing_commas
            && matches!(ch, '}' | ']')
            && let Some(before) = out.trim_end().strip_suffix(',')
            && !before.trim_end().ends_with(['{', '['])
        {
            out.truncate(before.len());
        }
        out.push(ch);
    }

    out
}

/// Qwen Code, OpenCode and Kilo read project settings before a request. Keep
/// the stripped text for OpenCode's substitutions. A parse error can quote file
/// contents, so report only the file name and the reason we cannot check it.
fn read_project_settings(path: &Path, agent: Agent) -> Result<Option<(Value, String)>> {
    let error = |reason: &str| {
        anyhow!(
            "cannot check {} because {reason}. Fix the file or run `{}` directly.",
            path.display(),
            agent.as_str()
        )
    };
    match fs::metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound && !path.is_symlink() => return Ok(None),
        Err(_) => return Err(error("alc cannot read it")),
        Ok(meta) if !meta.is_file() => return Err(error("it is not a regular file")),
        Ok(_) => {}
    }
    let raw = fs::read_to_string(path).map_err(|_| error("alc cannot read it"))?;
    // A line comment must not hide the next setting on CR-only lines.
    let raw = if raw.contains('\r') {
        raw.replace('\r', "\n")
    } else {
        raw
    };
    let text = strip_json_comments(&raw, matches!(agent, Agent::Opencode | Agent::Kilo));
    let settings = serde_json::from_str(&text).map_err(|_| error("alc cannot parse it as JSON"))?;
    Ok(Some((settings, text)))
}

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
        Agent::Junie => junie::build(spec, store, profile_name, provider, passthrough, overrides),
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
        Agent::Hermes | Agent::Grok | Agent::Junie => anyhow::bail!("{}", spec.agent.requirement()),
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
