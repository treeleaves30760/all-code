//! Finding, running and rendering the agent's command line.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use anyhow::{Context, Result, anyhow, bail};

use super::helpers::home_dir;
use crate::config::{Agent, Store};

/// `alc claude attach|logs|stop|kill|respawn|rm|daemon …`: straight to Claude
/// Code, which manages its background sessions itself. The session already
/// carries its settings file, and waking it runs the helper that starts the
/// bridge, so alc adds nothing but the Claude Code config directory a pinned
/// profile names - and records no launch, because none starts.
pub(crate) fn run_session_command(
    store: &Store,
    requested_provider: Option<&str>,
    args: &[OsString],
    dry_run: bool,
) -> Result<u8> {
    let (profile_name, provider) = store.config.resolve(Agent::Claude, requested_provider)?;
    let program = agent_binary_override(Agent::Claude).unwrap_or_else(|| OsString::from("claude"));
    let config_dir = provider.pinned_claude_config_dir().map(OsString::from);
    if dry_run {
        let mut parts = Vec::new();
        if let Some(dir) = &config_dir {
            parts.push(format!("CLAUDE_CONFIG_DIR={}", shell_quote(dir)));
        }
        parts.push(shell_quote(&program));
        parts.extend(args.iter().map(|arg| shell_quote(arg)));
        println!(
            "agent: claude\nprovider: {profile_name} ({})\ncommand: {}",
            provider.kind,
            parts.join(" ")
        );
        return Ok(0);
    }
    let program = resolve_program(&program, Agent::Claude)?;
    let mut command = Command::new(&program);
    // Respawning an existing session can bring its loopback bridge back.
    command
        .args(args)
        .envs(crate::network::child_exclusions(&[]));
    if let Some(dir) = &config_dir {
        command.env("CLAUDE_CONFIG_DIR", dir);
    }
    let status = command
        .status()
        .with_context(|| format!("failed to launch {}", program.display()))?;
    Ok(exit_code(status))
}

pub(crate) fn agent_binary_override_name(agent: Agent) -> &'static str {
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

pub(super) fn agent_binary_override(agent: Agent) -> Option<OsString> {
    env::var_os(agent_binary_override_name(agent)).filter(|value| !value.is_empty())
}

pub(super) fn resolve_program(program: &OsStr, agent: Agent) -> Result<PathBuf> {
    let as_path = PathBuf::from(program);
    let resolved = if as_path.components().count() > 1 || as_path.is_absolute() {
        if as_path.exists() {
            as_path
        } else {
            bail!(
                "configured {agent} binary does not exist: {}",
                as_path.display()
            );
        }
    } else {
        which::which(program).map_err(|_| {
            anyhow!(
                "'{agent}' is not installed or not on PATH; install it from {}, then retry `alc {agent}`",
                agent.install_page()
            )
        })?
    };
    if agent == Agent::Kimi {
        crate::agents::kimi::reject_archived_cli(&resolved)?;
    }
    Ok(resolved)
}

/// Signing in to Codex takes Codex CLI, which someone who came for another
/// agent may not have.
pub(super) fn codex_login_missing(auth_file: &Path) -> anyhow::Error {
    let codex = agent_binary_override(Agent::Codex).unwrap_or_else(|| "codex".into());
    let install = match which::which(codex) {
        Ok(_) => String::new(),
        Err(_) => format!(
            "install Codex CLI from {}, then ",
            Agent::Codex.install_page()
        ),
    };
    // A profile can keep its own Codex home, where a plain `codex login` does
    // not write.
    let usual = env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".codex")));
    let login = match auth_file.parent() {
        Some(home)
            if usual.as_deref() != Some(home)
                && auth_file.file_name() == Some("auth.json".as_ref()) =>
        {
            format!("`codex login` with CODEX_HOME set to {}", home.display())
        }
        _ => "`codex login`".to_owned(),
    };
    anyhow!(
        "Codex credentials were not found at {}; {install}run {login} and retry",
        auth_file.display()
    )
}

pub(super) fn exit_code(status: ExitStatus) -> u8 {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}

pub(super) fn is_secret_env(name: &OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    upper.contains("API_KEY") || upper.contains("AUTH_TOKEN") || upper.ends_with("_TOKEN")
}

pub(super) fn shell_quote(value: &OsStr) -> String {
    let value = value.to_string_lossy();
    if value.is_empty() {
        return "''".to_owned();
    }
    if value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "-._/:=@".contains(character))
    {
        value.into_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}
