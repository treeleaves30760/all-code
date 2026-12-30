use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use anyhow::{Context, Result};

use crate::agents;
use crate::config::{Agent, AuthStyle, Provider, Store};

mod bridge;
mod codex;
mod files;
mod helpers;
mod preview;
mod process;
mod session;
mod spec;
#[cfg(test)]
mod test_support;

pub(crate) use bridge::{
    api_bridge_plan, api_endpoint, bridge_codex_models, bridge_label, bridge_plan,
};
pub use codex::codex_context_window;
pub(crate) use codex::{
    codex_auth_file, codex_home_for, codex_login_command, default_codex_auth_file,
    default_codex_home, normalize_codex_model, resolve_codex_effort, resolve_codex_model,
};
#[cfg(unix)]
pub(crate) use files::unix_mode;
pub(crate) use helpers::{
    account_home, anthropic_shaped, has_effort_override, has_model_override, has_option, home_dir,
    home_or_account, key_or_error, name_model_on_resume, openai_style_base_url, prepend_args,
    resumes, split_chat_url, toml_string,
};
pub(crate) use preview::settings_preview;
use process::agent_binary_override;
#[cfg(test)]
pub(crate) use process::agent_binary_override_name;
pub(crate) use process::run_session_command;
pub use session::execute;
pub(crate) use session::{SessionGuards, prepare};
pub use spec::{BridgeApi, BridgePlan, FileSetup, LaunchOverrides, LaunchSpec};

/// What a launch says once the agent's program is known, said by the client
/// for a shared launch. The hub performs that launch, and what it prints
/// goes to its log, where the person at the terminal does not see it.
///
/// It is about the program this client finds. A hub started with another
/// `PATH` can find another copy of the agent, and then this is not about
/// the one it starts.
pub(crate) fn notes_for_a_shared_launch(spec: &LaunchSpec) {
    if !matches!(spec.agent, Agent::Qwen | Agent::Copilot) {
        return;
    }
    let Ok(program) = process::resolve_program(&spec.program, spec.agent) else {
        return;
    };
    match spec.agent {
        Agent::Qwen => crate::agents::qwen::finish_for_binary(spec, &program),
        Agent::Copilot => crate::agents::copilot::finish_for_binary(&program),
        _ => {}
    }
}

/// Bearer auth for a profile whose kind authenticates nothing by default but
/// has a key anyway: a vLLM or llama.cpp server started with `--api-key`.
/// Without it `alc config key` on a vLLM, Ollama, or custom profile saves a key
/// that every agent builder skips, and the server answers each launch with 401.
pub(crate) fn with_key_auth<'a>(
    store: &Store,
    profile: &str,
    provider: &'a Provider,
) -> Cow<'a, Provider> {
    if provider.auth != AuthStyle::None || store.credentials.key_for(profile, provider).is_none() {
        return Cow::Borrowed(provider);
    }
    let mut provider = provider.clone();
    provider.auth = AuthStyle::Bearer;
    Cow::Owned(provider)
}

pub fn build(
    store: &Store,
    agent: Agent,
    requested_provider: Option<&str>,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<LaunchSpec> {
    let (profile_name, provider) = store.config.resolve(agent, requested_provider)?;
    // Claude Code on its own login never sees the shell's key.
    if agent != Agent::Claude || provider.auth != AuthStyle::Native {
        store
            .credentials
            .check_shell_key(profile_name, provider, Some(agent))?;
    }
    let provider = with_key_auth(store, profile_name, provider);
    let provider: &Provider = &provider;
    let mut spec = LaunchSpec {
        program: OsString::from(agent.as_str()),
        args: Vec::new(),
        env: BTreeMap::new(),
        env_remove: Vec::new(),
        provider_name: profile_name.to_owned(),
        provider_kind: provider.kind,
        agent,
        bridge: None,
        forward: None,
        settings_plan: None,
        codex_auth_file: None,
        claude_settings_file: None,
        file_setup: Vec::new(),
        model: None,
        effort: None,
        secret_env: BTreeSet::new(),
        secret_values: Vec::new(),
        kept_route: Vec::new(),
    };

    if let Some(override_path) = agent_binary_override(agent) {
        spec.program = override_path;
    }

    agents::build(
        agent,
        &mut spec,
        store,
        profile_name,
        provider,
        passthrough,
        overrides,
    )?;

    // Resolved here, where the user's shell is, rather than wherever the
    // bridge ends up being started, and reported here too - a `CODEX_HOME`
    // that resolves to nothing is worth saying in the shell that set it.
    if spec
        .bridge
        .as_ref()
        .is_some_and(|plan| plan.upstream.is_none())
    {
        spec.codex_auth_file = Some(codex_auth_file(provider)?);
    }

    // Claude Code's settings file, resolved in the same shell and for the
    // same reason. Only for a Claude launch on a Codex route: that is the one
    // combination whose model ids no plain `claude` can reach.
    //
    // Deliberately not extended to a local-server launch (Ollama, vLLM),
    // which can pin a local model id the same way. Those ids are not
    // recognisable as alc's doing - a `gemma4:12b` in that file may be
    // exactly what the user meant - and guessing would be alc overruling a
    // choice it cannot read. `alc doctor` reports neither; that is a
    // decision, not an oversight.
    //
    // Unlike `codex_auth_file` a failure here is not worth a refusal: the
    // path resolving to nothing costs a restore, not a launch.
    if spec.codex_route().is_some() {
        spec.claude_settings_file = agents::claude::user_settings_path(provider);
    }

    // The profile's fallbacks, checked in the same shell, so a missing key or
    // login is said before the agent starts rather than found out the day the
    // primary runs dry. The bridge resolves them again where it runs. A launch
    // the bridge does not carry has nothing in between to fail over, and its
    // list is not read at all.
    if spec.is_bridged() {
        for (name, plan) in
            crate::bridge::failover::resolve(store, profile_name, spec.codex_auth_file.as_deref())
        {
            let plan = plan.with_context(|| {
                format!(
                    "provider '{profile_name}' falls back to '{name}', which cannot be used; \
                     fix it or remove it from `fallback`"
                )
            })?;
            if let Some(key) = plan.key().map(str::to_owned) {
                spec.mark_secret_value(&key);
            }
        }
    }

    // Claude Code can take them from its settings too; its builder checks both.
    if agent != Agent::Claude {
        let foreign = provider.foreign_headers(|name| std::env::var(name).ok());
        spec.env_remove
            .extend(foreign.into_iter().map(OsString::from));
    }
    if matches!(agent, Agent::Crush | Agent::Pi) {
        let has_key = store.credentials.key_for(profile_name, provider).is_some();
        let gateway = provider.unwanted_gateway(has_key, |name| std::env::var(name).ok());
        spec.env_remove.extend(gateway.iter().map(OsString::from));
    }

    // Recorded once here rather than at each builder's own resolution site:
    // a bridged launch runs on the plan's model - the in-process bridge's, or
    // a Codex route's default tier where the route is what carries the
    // session - and every other launch on the override or the profile
    // default, which is what the builders each computed. Descriptive only -
    // the agent has already been told.
    spec.model = spec
        .bridge
        .as_ref()
        .map(|plan| plan.model.clone())
        .or_else(|| spec.codex_route().map(|route| route.tiers.default.clone()))
        .or_else(|| overrides.model.clone())
        .or_else(|| (!provider.model.trim().is_empty()).then(|| provider.model.clone()));
    spec.effort = overrides.reasoning_effort.or(provider.reasoning_effort);
    // agy has no `ultra`; its builder sent `max`, so that is what ran.
    if agent == Agent::Agy {
        spec.effort = spec.effort.map(agents::agy::clamp_for_agy);
    }
    Ok(spec)
}

#[cfg(test)]
mod tests;
