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
use std::path::{Path, PathBuf};

use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::config::{Agent, Provider, Store};
use crate::launch::{BridgePlan, LaunchOverrides, LaunchSpec};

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
