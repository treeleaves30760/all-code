use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::claude_own::{self, OwnSetup};
use crate::agents::claude_settings::{
    self, CodexDocument, KeyedDocument, LocalDocument, NativeDocument, SettingsPlan,
};
use crate::bridge_host::files::RouteRecord;
use crate::config::{AuthStyle, Provider, ProviderKind, ReasoningEffort, Store};
use crate::launch::{
    BridgePlan, LaunchOverrides, LaunchSpec, has_model_override, has_option, key_or_error,
    resolve_codex_effort, resolve_codex_model,
};

/// Claude Code subcommands that manage a background session by its id. They
/// talk to Claude Code's own supervisor, need no provider, and must not be
/// handed alc's model flags, which would land in front of the subcommand.
const SESSION_COMMANDS: [&str; 7] = ["attach", "logs", "stop", "kill", "respawn", "rm", "daemon"];

/// Claude Code commands that never open a model connection: they manage the
/// installation, its settings, its plugins and its logins. On the full launch
/// path each of them wrote a route, started the hour-lived bridge and counted
/// a session in the usage ledger. `ultrareview` belongs here too: it runs on
/// Anthropic's servers under Claude Code's own login, which a provider's
/// settings document would only get in the way of.
///
/// `agents` does not: agent view dispatches real work, on the provider alc
/// gives it.
const NO_MODEL_COMMANDS: [&str; 17] = [
    "auth",
    "auto-mode",
    "doctor",
    "import",
    "install",
    "mcp",
    "plugin",
    "plugins",
    "project",
    "setup-token",
    "ultrareview",
    "update",
    "upgrade",
    "-v",
    "--version",
    "-h",
    "--help",
];

/// Why alc hands this invocation to Claude Code as it is, with no provider,
/// or `None` when it is a session to launch. The reason is worded to finish
/// alc's refusals of flags that cannot apply to it.
pub(crate) fn runs_directly(args: &[OsString]) -> Option<&'static str> {
    let first = args.first()?.to_str()?;
    if SESSION_COMMANDS.contains(&first) {
        Some("manages an existing background session")
    } else if NO_MODEL_COMMANDS.contains(&first) {
        Some("never reaches a model")
    } else {
        None
    }
}

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    clear_cloud_provider_env(spec);

    // A profile that pins a Claude Code config directory launches against
    // that login, so the account `alc usage` reports for this profile is the
    // account the session spends.
    if let Some(dir) = provider.pinned_claude_config_dir() {
        spec.env
            .insert(OsString::from("CLAUDE_CONFIG_DIR"), OsString::from(dir));
    }

    // The Codex login reaches Claude Code through alc's background bridge,
    // which speaks Messages whatever the profile's own protocol says.
    let bridged = provider.kind == ProviderKind::Codex;
    // Any other provider Claude Code cannot speak to is reached through alc's
    // in-process bridge, which translates Messages to the provider's wire.
    let api_plan = if bridged {
        None
    } else {
        crate::launch::api_bridge_plan(
            spec,
            store,
            profile_name,
            provider,
            overrides,
            crate::launch::BridgeApi::Messages,
        )?
    };
    if !bridged && api_plan.is_none() && !provider.speaks_anthropic() {
        bail!(
            "provider '{profile_name}' speaks {}, but Claude Code needs Anthropic Messages; use an Anthropic-compatible endpoint, OpenRouter, a local Ollama, llama.cpp or vLLM, or `alc --codex claude`",
            provider.protocol
        );
    }
    let key = store.credentials.key_for(profile_name, provider);
    let native = !bridged && api_plan.is_none() && on_claudes_own_login(provider, key.as_deref());

    let (passthrough, user_settings) = claude_settings::take_user_settings(passthrough)?;
    // `claude agents …` takes alc's defaults as its own options, which have
    // to come after the subcommand to be its dispatch defaults.
    let subcommand = passthrough
        .first()
        .filter(|first| *first == "agents")
        .map(|first| first.to_string_lossy().into_owned());
    let lead = usize::from(subcommand.is_some());
    spec.args.extend_from_slice(&passthrough[..lead]);
    let rest = &passthrough[lead..];

    let (mut document, mut route, offered) = match provider.kind {
        ProviderKind::Codex => codex_plan(spec, store, profile_name, provider, rest, overrides)?,
        ProviderKind::Antigravity => {
            bail!(
                "{}",
                crate::config::agy_login_is_agy_only(profile_name, crate::config::Agent::Claude)
            )
        }
        _ if api_plan.is_some() => {
            spec.args.extend_from_slice(rest);
            let plan = api_plan.expect("checked by the guard");
            // The bridge's port is not known yet; `apply_bridge` writes it.
            // Every alias lands on the profile's model, as on a local server:
            // the bridge serves only what the profile names.
            let document = claude_settings::local_document(&LocalDocument {
                base_url: claude_settings::BRIDGE_ORIGIN,
                model: &plan.model,
                small_model: provider
                    .small_model
                    .as_deref()
                    .filter(|value| !value.is_empty()),
                context_window: plan.context_window,
                placeholder: "",
                local_server: true,
                local_env: &[],
            });
            spec.bridge = Some(plan);
            (document, None, Vec::new())
        }
        _ => {
            spec.args.extend_from_slice(rest);
            let document = if native {
                native_document(spec, profile_name, provider, overrides)?
            } else {
                provider_document(spec, store, profile_name, provider, key, overrides)?
            };
            (document, None, Vec::new())
        }
    };
    if let Some(user) = &user_settings {
        claude_settings::merge_user_settings(&mut document, user);
    }
    // A bridge gets no credential and forwards no header of Claude Code's.
    if !bridged && spec.bridge.is_none() {
        let own = OwnSetup::read(
            user_settings_path(provider).as_deref(),
            env::current_dir().ok().as_deref(),
            rest,
        );
        let given = user_settings
            .as_ref()
            .is_some_and(|user| user.pointer("/env/ANTHROPIC_BASE_URL").is_some());
        if let Some(gateway) = own.apply(&mut document, profile_name, provider)? {
            // With the scheme, since a short password alone is not masked.
            if let Some((password, _)) = gateway.split_once('@') {
                spec.mark_secret_value(&format!("{password}@"));
            }
            let gateway = claude_own::host(&gateway);
            eprintln!("note: Claude Code's settings name {gateway}, so this session goes there.");
        } else if native
            && !given
            && !own.has_credential(&document)
            && let Some((problem, fix)) =
                provider.login_past_gateway(profile_name, |name| env::var(name).ok())
        {
            eprintln!(
                "note: {problem}.\n\
                 To use the gateway: {fix}\n\
                 To hide this note: alc config upsert {profile_name} --auth native"
            );
        }
    }
    if spec.bridge.is_some() {
        // The command-line settings must win over the user's and project's
        // credentials, including any --settings merged above. Keep the helper
        // in the plan so prepare publishes the pinned executable as usual.
        document["apiKeyHelper"] = Value::String(helper(store, claude_settings::SESSION_ROUTE)?);
        let env = document["env"]
            .as_object_mut()
            .context("Claude Code's bridged launch needs a settings environment")?;
        env.insert(
            "ANTHROPIC_BASE_URL".into(),
            claude_settings::BRIDGE_ORIGIN.into(),
        );
        env.insert("ANTHROPIC_API_KEY".into(), "".into());
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), "".into());
        env.remove(claude_settings::SESSION_TOKEN_ENV);
    }
    if let Some(original) = &route
        && matches!(
            crate::runtime::scope(),
            crate::runtime::RuntimeScope::Generation(_)
        )
    {
        let frozen =
            original.with_tiers(claude_settings::effective_tiers(&document, &original.tiers));
        if frozen.id != original.id {
            // Rewrite only alc's own references. An explicitly overridden
            // apiKeyHelper or endpoint remains the user's override.
            if document.get("apiKeyHelper").and_then(Value::as_str)
                == Some(helper(store, &original.id)?.as_str())
            {
                document["apiKeyHelper"] = Value::String(helper(store, &frozen.id)?);
            }
            let before = format!("{}/r/{}", claude_settings::BRIDGE_ORIGIN, original.id);
            if document
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str)
                == Some(&before)
            {
                document["env"]["ANTHROPIC_BASE_URL"] = Value::String(format!(
                    "{}/r/{}",
                    claude_settings::BRIDGE_ORIGIN,
                    frozen.id
                ));
            }
        }
        route = Some(frozen);
    }
    spec.settings_plan = Some(SettingsPlan {
        document,
        subcommand,
        route,
        offered,
    });
    Ok(())
}

/// Points Claude Code's settings at the in-process bridge that translates
/// for a provider it cannot speak to ([`crate::launch::api_bridge_plan`]).
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    if plan.upstream.is_none() {
        bail!(
            "Claude Code was handed an in-process adapter plan for a login it reaches through the \
             background bridge; this is an alc bug - please report it"
        );
    }
    let env = spec
        .settings_plan
        .as_mut()
        .and_then(|plan| plan.document.get_mut("env"))
        .and_then(Value::as_object_mut)
        .context("Claude Code's bridged launch needs a settings environment")?;
    env.insert(
        "ANTHROPIC_BASE_URL".into(),
        Value::String(base_url.to_owned()),
    );
    spec.set_secret_env(claude_settings::SESSION_TOKEN_ENV, token);
    Ok(())
}

/// Whether this launch leaves Claude Code on its own login.
fn on_claudes_own_login(provider: &Provider, key: Option<&str>) -> bool {
    // Never a local server, whatever its profile says its auth style is: it
    // serves only what it loaded, so Claude Code's own login has nothing to
    // mean there - and alc has no business sending a claude.ai token to a
    // machine on the desk or in the lab.
    if provider.kind.is_local_server() {
        return false;
    }
    match provider.auth {
        AuthStyle::Native => true,
        // No configured key means the user selected Claude's native login.
        AuthStyle::ApiKey => key.is_none() && provider.kind == ProviderKind::Anthropic,
        AuthStyle::Bearer | AuthStyle::None => false,
    }
}

/// Claude Code on its own login: alc points it at the endpoint and the model,
/// and the login answers. The credential is Claude Code's, but the model is
/// alc's - carried in the environment, it was lost the first time a session
/// went to the background and came back on Claude Code's default.
fn native_document(
    spec: &mut LaunchSpec,
    profile_name: &str,
    provider: &Provider,
    overrides: &LaunchOverrides,
) -> Result<Value> {
    let base_url = claude_base_url(provider)
        .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?;
    // Do not let an unrelated ambient token override the login.
    spec.env_remove.push(OsString::from("ANTHROPIC_API_KEY"));
    spec.env_remove.push(OsString::from("ANTHROPIC_AUTH_TOKEN"));
    Ok(claude_settings::native_document(&NativeDocument {
        base_url: &base_url,
        model: overrides.model.as_deref().unwrap_or(&provider.model),
        small_model: provider
            .small_model
            .as_deref()
            .filter(|value| !value.is_empty()),
        context_window: overrides.context_window,
    }))
}

fn codex_plan(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    rest: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<(Value, Option<RouteRecord>, Vec<String>)> {
    let model = match &overrides.model {
        Some(model) => model.clone(),
        None => resolve_codex_model(provider)?,
    };
    let effort = overrides
        .reasoning_effort
        .or(provider.reasoning_effort)
        .or(resolve_codex_effort(provider)?)
        .unwrap_or(ReasoningEffort::Medium);
    if !has_model_override(rest) {
        spec.args
            .extend([OsString::from("--model"), OsString::from(&model)]);
    }
    if !has_option(rest, "--effort", "--effort") {
        spec.args
            .extend([OsString::from("--effort"), OsString::from(effort.as_str())]);
    }
    spec.args.extend_from_slice(rest);

    // Resolved here, in the user's shell: a CODEX_HOME set for this project
    // must be the login the route signs with, wherever the bridge runs.
    let auth_file = crate::launch::codex_auth_file(provider)?;
    spec.codex_auth_file = Some(auth_file.clone());
    let options = &overrides.model_options;
    let tiers = claude_settings::tiers_for(&model, options);
    let route = RouteRecord::new(profile_name, auth_file, tiers.clone());
    let document = claude_settings::codex_document(&CodexDocument {
        model: &model,
        options,
        context_window: overrides.context_window,
        tiers: &tiers,
        route: &route.id,
        helper: helper(store, &route.id)?,
    });
    // The starting model as well as the picker's rows: `--model` takes a
    // hand-typed id, and one outside the catalog must still be recognised as
    // alc's doing by the default-model guard.
    let mut offered: Vec<String> = options.iter().map(|option| option.id.clone()).collect();
    if !offered.contains(&model) {
        offered.push(model);
    }
    Ok((document, Some(route), offered))
}

fn provider_document(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    key: Option<String>,
    overrides: &LaunchOverrides,
) -> Result<Value> {
    let base_url = claude_base_url(provider)
        .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?;
    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let small_model = provider
        .small_model
        .as_deref()
        .filter(|value| !value.is_empty());
    let is_set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    let local_server = provider.kind.is_local_server();
    let local_env = if local_server {
        local_server_env(provider.kind, is_set)
    } else {
        Vec::new()
    };
    // Nothing to fetch a credential for: a keyless endpoint has none, and a
    // local server pinned to Claude's own login has nothing to sign with
    // either - it is still the placeholder token and the pins.
    if provider.auth == AuthStyle::None || (local_server && provider.auth == AuthStyle::Native) {
        return Ok(claude_settings::local_document(&LocalDocument {
            base_url: &base_url,
            model,
            small_model,
            context_window: overrides.context_window,
            placeholder: if provider.kind == ProviderKind::Ollama {
                "ollama"
            } else {
                "alc"
            },
            local_server,
            local_env: &local_env,
        }));
    }
    let key = key_or_error(profile_name, provider, key)?;
    // Recorded so a shared session can scrub it from the screen; never put in
    // the environment or the document - Claude Code asks for it at run time.
    spec.mark_secret_value(&key);
    let mut document = claude_settings::keyed_document(&KeyedDocument {
        base_url: &base_url,
        model,
        small_model,
        context_window: overrides.context_window,
        // A gateway's key from the shell would win over the helper.
        key_env: provider
            .api_key_env
            .as_deref()
            .filter(|_| provider.shell_key().is_some()),
        helper: helper(store, &format!("profile:{profile_name}"))?,
        pin_auto_mode: provider.kind != ProviderKind::Anthropic,
    });
    // A local server's pins follow the kind, not the auth style, as Ollama's
    // always have: a llama.cpp started with `--api-key`, or an Ollama behind
    // an authenticating proxy, still serves only the model it loaded.
    if local_server {
        claude_settings::pin_local_server(&mut document, model, small_model, &local_env);
    }
    Ok(document)
}

/// The helper line for `route`, naming this very alc and its configuration
/// directory by absolute path.
fn helper(store: &Store, route: &str) -> Result<String> {
    let alc = crate::runtime::planned_exe(&store.dir)
        .context("failed to plan alc's pinned apiKeyHelper")?;
    let dir = std::path::absolute(&store.dir)
        .with_context(|| format!("failed to resolve {}", store.dir.display()))?;
    claude_settings::helper_command(claude_settings::Shell::HOST, &alc, &dir, route)
}

/// Talking to any host other than Anthropic's, Claude Code leaves its
/// runtime's idle timeout on and abandons a request that has not produced a
/// byte after about six minutes; its SDK then caps the wait for response
/// headers at ten. A laptop model can need longer than either just to read
/// the ~30k-token prompt Claude Code opens every session with, and Ollama
/// sends nothing at all until the first generated token.
///
/// llama.cpp answers the other way round: the response headers within a
/// couple of seconds, then silence until the whole prompt is read - half a
/// minute for 11k tokens on a shared 27B server, a quarter of an hour for
/// 200k. Claude Code's stream watchdogs time that silence out after five
/// minutes on any `ANTHROPIC_BASE_URL`, independently of the idle timeout
/// above, and the retry reads the prompt again. Thirty minutes is the most
/// the byte-level watchdog accepts.
pub(crate) const LOCAL_SERVER_TIMEOUT_ENV: [(&str, &str); 3] = [
    ("API_FORCE_IDLE_TIMEOUT", "0"),
    ("API_TIMEOUT_MS", "1800000"),
    ("CLAUDE_STREAM_IDLE_TIMEOUT_MS", "1800000"),
];

/// Claude Code request features a model's own chat template can refuse.
///
/// llama.cpp and vLLM render the model's Hugging Face chat template, and many
/// of those - Qwen's among them - raise on a system message anywhere but
/// first: llama.cpp answers 500, `System message must be at the beginning`.
/// Claude Code sends exactly that for a model it does not recognise, its
/// environment block as a `role: "system"` message after the first user turn.
/// Its own recovery turns the feature off only on a 400 in wording it knows,
/// so against a 500 it resends the same request until it gives up.
///
/// `CLAUDE_CODE_MODEL_CAPABILITIES` is Claude Code's model capability
/// override: `-` turns one off, and with no `model=` in front the entry covers
/// every model, here all the one local model anyway. With both off the block
/// rides in the first user turn as a `<system-reminder>`, as it does for
/// models older than the feature. The documented
/// `ANTHROPIC_DEFAULT_*_MODEL_SUPPORTED_CAPABILITIES` would say the same, but
/// Claude Code ignores those behind `ANTHROPIC_BASE_URL`.
pub(crate) const CHAT_TEMPLATE_CAPABILITIES: (&str, &str) = (
    "CLAUDE_CODE_MODEL_CAPABILITIES",
    "-mid_conv_system,-mid_conv_tool_change",
);

/// The timeout variables to inject for a local server, minus any the user
/// already set (`is_set`), whose own value must win.
pub(crate) fn local_server_timeout_env(
    is_set: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    LOCAL_SERVER_TIMEOUT_ENV
        .into_iter()
        .filter(|(name, _)| !is_set(name))
        .collect()
}

/// Everything a `kind` local server needs beyond its pins: the timeouts, and
/// for a server that renders the model's own chat template the capabilities
/// it would refuse - each minus a value the user already set.
pub(crate) fn local_server_env(
    kind: ProviderKind,
    is_set: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    let template = matches!(kind, ProviderKind::Llamacpp | ProviderKind::Vllm);
    let mut env = local_server_timeout_env(&is_set);
    if template && !is_set(CHAT_TEMPLATE_CAPABILITIES.0) {
        env.push(CHAT_TEMPLATE_CAPABILITIES);
    }
    env
}

/// Claude Code's own user-level settings file.
///
/// alc reads it in two places - `pinned_model` below, and the launch guard
/// that puts that one key back - and writes exactly one key of it, only when
/// alc's own adapter is what put a value there. Everything else in the file
/// is Claude Code's.
///
/// `CLAUDE_CONFIG_DIR` moves it, and Claude Code requires that to be
/// absolute; anything else is ignored rather than guessed at, because a
/// relative path here would have alc reading some file inside the current
/// repository and calling it the user's settings.
///
/// Resolved in the shell the user typed into, never in the hub: both inputs
/// come out of the environment, and a daemon started from some other shell
/// days ago would answer for that shell's `CLAUDE_CONFIG_DIR`. The resolved
/// path travels on `LaunchSpec::claude_settings_file` for the same reason
/// `codex_auth_file` does.
pub(crate) fn user_settings_path(provider: &Provider) -> Option<PathBuf> {
    resolve_claude_config_dir(
        provider.pinned_claude_config_dir(),
        env::var_os("CLAUDE_CONFIG_DIR"),
        crate::launch::home_dir(),
    )
    .map(|dir| dir.join("settings.json"))
}

/// The resolution itself, taking its inputs rather than reading them, so a
/// test can pin one arrangement without a process-wide environment variable
/// that every other test in the binary shares.
pub(crate) fn resolve_claude_config_dir(
    profile_dir: Option<&str>,
    config_dir: Option<OsString>,
    user_home: Option<PathBuf>,
) -> Option<PathBuf> {
    // The profile beats the environment for the reason the Codex home does:
    // a named profile must not move with whatever the shell happens to hold.
    if let Some(dir) = profile_dir {
        let path = PathBuf::from(dir);
        return path.is_absolute().then_some(path);
    }
    match config_dir.filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            path.is_absolute().then_some(path)
        }
        None => Some(user_home?.join(".claude")),
    }
}

/// The model Claude Code will start every session on when nothing overrides
/// it, read from `settings.json`.
///
/// Worth reading because of where that value comes from: Claude Code writes
/// the model it settles on into that file as "your default for new
/// sessions", so a GPT model reached through `alc --codex claude` becomes the
/// default for plain `claude` too - and plain `claude` has no bridge, so the
/// next session outside alc asks api.anthropic.com for a model it has never
/// heard of and is told so.
///
/// alc still cannot stop Claude Code writing its own settings. What it does
/// instead is read this before a bridged launch and put the value back when
/// the agent exits (`DefaultModelGuard`). A session killed outright leaves a
/// record that the next alc command completes (`recover_stale_defaults`),
/// which leaves `alc doctor` reading it for what neither can cover: a pin
/// written by an alc older than 1.8.0, a record kept in another
/// `--config-dir`, or a value set by hand.
///
/// A file that is missing, unreadable, or not JSON reads as "no opinion".
/// For the diagnostic that is because a parse error in somebody else's
/// config is not alc's to report; for the guard it is the stronger promise -
/// a file alc cannot parse is a file alc will not rewrite.
pub(crate) fn pinned_model(settings: &Path) -> Option<String> {
    let text = fs::read_to_string(settings).ok()?;
    let document: Value = serde_json::from_str(&text).ok()?;
    document
        .get("model")?
        .as_str()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
}

/// Whether `model` is one only alc's Codex adapter can serve.
///
/// `offered` is the ids alc itself put in Claude Code's picker, which is the
/// precise answer. The `gpt-` prefix answers for the models a Codex newer
/// than that list has and it does not: a stale catalog against a Codex
/// release is how `gpt-6-astra` became unreachable in the first place, and
/// api.anthropic.com serves none of those ids either way.
///
/// Takes the ids rather than a `ModelCatalog` because the two callers have
/// different ones to hand: `alc doctor` has the cache on disk, and the
/// launch guard has the list this session was actually given - with no
/// `Store` in reach, and running inside a hub whose own config directory is
/// not the user's.
pub(crate) fn bridge_only_model(offered: &[String], model: &str) -> bool {
    offered.iter().any(|offered| offered == model) || model.starts_with("gpt-")
}

/// What a bridged session leaves alc to do about Claude Code's own default
/// model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DefaultModelFix {
    /// Nothing. Either the key is absent, or it names a model alc's adapter
    /// had no part in - a real Claude model the user picked mid-session is
    /// theirs, and putting the old value back over it would be alc
    /// overruling a choice it was never asked about.
    Leave,
    /// Put this value back: it is what the file said before the session.
    Restore(String),
    /// Drop the key. Reached when the value alc found before the session was
    /// itself adapter-only, which means an earlier session's pin outlived
    /// its guard. Re-pinning it would carry a broken default forward
    /// forever, so it goes, and Claude Code chooses for itself again.
    Remove,
}

/// The decision, over the three things it depends on, so the cases can be
/// asserted rather than assumed: what the file said before the session, what
/// it says now, and which models this session offered.
///
/// The `current: None` arm is the one that needs explaining. A key that has
/// gone missing during the session is nearly always another guard's
/// `Remove`, which is what two overlapping bridged sessions do to each
/// other, and the last one out is then the only thing left that still
/// remembers what the user actually had. So it puts it back, and that is
/// what makes two overlapping sessions converge on the user's own default
/// whichever order they exit in, rather than on no default at all. Claude
/// Code's picker writes values rather than removing them, so the alternative
/// reading, that the user cleared it deliberately mid-session, is the far
/// rarer one.
pub(crate) fn decide_default_model(
    previous: Option<&str>,
    current: Option<&str>,
    offered: &[String],
) -> DefaultModelFix {
    let restorable = previous.filter(|previous| !bridge_only_model(offered, previous));
    let Some(current) = current else {
        return match restorable {
            Some(previous) => DefaultModelFix::Restore(previous.to_owned()),
            None => DefaultModelFix::Leave,
        };
    };
    if !bridge_only_model(offered, current) {
        return DefaultModelFix::Leave;
    }
    match restorable {
        Some(previous) => DefaultModelFix::Restore(previous.to_owned()),
        None => DefaultModelFix::Remove,
    }
}

/// Restores Claude Code's own default model when a bridged session ends.
///
/// This is the one file belonging to another tool that alc writes, and the
/// exception is narrow enough to state in full: alc is what caused the value
/// (it taught Claude Code's picker models only its adapter can serve), it
/// touches the single `model` key and nothing else, and it writes nothing at
/// all unless the value in the file is one of those adapter-only ids. A user
/// who switched to a real Claude model mid-session keeps it.
///
/// Held by `launch::SessionGuards`, so it fires wherever a session ends -
/// `launch::execute` reaping the child, or the hub's pump thread reaching the
/// pty's EOF, `--mux` sessions included. It is a `Drop`, so `kill -9` or a lost
/// power supply skips it - which is why the snapshot is not only held here
/// but also written to disk as a record (`HeldRecord`) for the length of the
/// session. A record whose owner is gone is completed by the next alc
/// command that looks (`recover_stale_defaults`), with the same decision and
/// the user's original value, rather than by the `Remove` arm above, which
/// could only drop the key and lose what the user had.
///
/// Every failure is swallowed. It runs while a session is being torn down,
/// there is no one left to tell, and a settings file alc could not rewrite
/// is the state `alc doctor` already knows how to describe. A record that
/// could not be written leaves the guard exactly as it was before records
/// existed: it still restores on a clean exit.
pub(crate) struct DefaultModelGuard {
    settings: PathBuf,
    previous: Option<String>,
    offered: Vec<String>,
    records: PathBuf,
    held: Option<HeldRecord>,
}

impl DefaultModelGuard {
    /// Takes the snapshot and records it in `records`. Call before the agent
    /// starts.
    ///
    /// Snapshot and record are taken under the records lock, so a recovery
    /// running in another alc either finishes before the snapshot is read -
    /// and this session starts from the repaired value - or finds this
    /// session's record already live and waits for it. Without the lock it
    /// could repair the file between the two, and this session would carry a
    /// snapshot of the very pin that had just been repaired.
    pub(crate) fn arm(settings: PathBuf, offered: Vec<String>, records: &Path) -> Self {
        let _records_lock = lock_records(records);
        let previous = pinned_model(&settings);
        let held = HeldRecord::write(
            records,
            &DefaultModelRecord {
                settings: settings.clone(),
                previous: previous.clone(),
                offered: offered.clone(),
            },
        )
        .ok();
        Self {
            settings,
            previous,
            offered,
            records: records.to_owned(),
            held,
        }
    }

    /// Ends the guard as `kill -9` would: the record stays on disk, its
    /// owner's lock is released, and nothing is restored.
    #[cfg(test)]
    fn crash(mut self) {
        let held = self.held.take();
        std::mem::forget(self);
        drop(held);
    }
}

impl Drop for DefaultModelGuard {
    fn drop(&mut self) {
        // Taken for the write as well as for the sweep after it, so this
        // restore and a recovery in another alc never read-modify-write the
        // same file at once. A lock that cannot be had in time does not stop
        // the restore - that is the guard's whole job - only the sweep.
        let records_lock = lock_records(&self.records);
        let fix = decide_default_model(
            self.previous.as_deref(),
            pinned_model(&self.settings).as_deref(),
            &self.offered,
        );
        let _ = apply_default_model_fix(&self.settings, &fix);
        if let Some(held) = self.held.take() {
            held.release();
        }
        // A crashed session's record that waited for this one to end is
        // completed now, from the state this session left the file in. See
        // `recover_stale_defaults` for why it waited.
        if records_lock.is_some() {
            let _ = recover_locked(&self.records);
        }
    }
}

/// Writes what `fix` says, answering whether anything was written.
fn apply_default_model_fix(settings: &Path, fix: &DefaultModelFix) -> Result<bool> {
    let value = match fix {
        DefaultModelFix::Leave => return Ok(false),
        DefaultModelFix::Restore(model) => Some(model.as_str()),
        DefaultModelFix::Remove => None,
    };
    write_default_model(settings, value)?;
    Ok(true)
}

/// Where a bridged session's snapshot of Claude Code's default model is kept
/// on disk while the session runs.
///
/// Inside alc's config directory, but deliberately not inside one runtime
/// generation's run directory: a record must be found by whichever alc runs
/// next, and after `alc update` that is a different generation from the one
/// that crashed. The directory is almost always empty - a record lives
/// exactly as long as its session - which is what lets every command afford
/// to look.
pub(crate) fn default_model_records(config_dir: &Path) -> PathBuf {
    config_dir.join("run").join("claude-default-model")
}

/// Serializes everything that reads or writes the records, and every write
/// alc makes to the `model` key through them. Never removed: see `file_lock`.
const RECORDS_LOCK: &str = "records.lock";

/// How long a guard or a recovery waits for another one to finish. Each holds
/// the lock for a few file operations, so this is only reached by an alc that
/// is stuck, and then the waiter gets on without it.
const RECORDS_LOCK_WAIT: Duration = Duration::from_secs(2);

fn lock_records(records: &Path) -> Option<crate::file_lock::FileLock> {
    owner_only_dir(records).ok()?;
    crate::file_lock::FileLock::acquire_timeout(&records.join(RECORDS_LOCK), RECORDS_LOCK_WAIT).ok()
}

/// The records directory, created if needed and kept to its owner on unix,
/// as the hub keeps its own run directory (`remote::settings::restricted_dir`,
/// which is private to that module). A record names the user's settings file
/// and nothing more, but it is nobody else's to read or plant.
fn owner_only_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to restrict {} to its owner", dir.display()))?;
    }
    Ok(())
}

/// What a guard knows, as it is kept on disk. It holds no secret, and must
/// not: a settings path, a model id, and the model ids the session offered.
#[derive(Debug, Serialize, Deserialize)]
struct DefaultModelRecord {
    settings: PathBuf,
    previous: Option<String>,
    offered: Vec<String>,
}

/// A record on disk and the lock that says its owner is alive.
///
/// The liveness test is an OS file lock (`file_lock::FileLock`) on a file
/// beside the record, held from before the record is written until after it
/// is removed - the mechanism the hub's `hub.owner.lock` already relies on.
/// A pid would do the same job worse: it is checked differently on every
/// platform, and an operating system hands a dead owner's pid to the next
/// process, which would keep a crashed session's record "alive" for as long
/// as that stranger ran. A lock is released by the kernel when its holder
/// dies, however it dies, and its descriptor is close-on-exec, so the agent
/// alc spawns does not inherit it and keep it held.
struct HeldRecord {
    record: PathBuf,
    lock_path: PathBuf,
    lock: crate::file_lock::FileLock,
}

impl HeldRecord {
    /// Locks first, then writes: a recovery finds records by listing them, so
    /// a record must not be visible for even a moment before its lock is
    /// held, or it would read as a crash.
    fn write(records: &Path, contents: &DefaultModelRecord) -> Result<Self> {
        owner_only_dir(records)?;
        let mut id = [0_u8; 8];
        getrandom::fill(&mut id)
            .map_err(|error| anyhow::anyhow!("failed to read system randomness: {error}"))?;
        let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let lock_path = records.join(format!("{id}.lock"));
        let record = records.join(format!("{id}.json"));
        let lock = crate::file_lock::FileLock::acquire_timeout(&lock_path, Duration::ZERO)?;
        let encoded = serde_json::to_vec(contents).context("failed to encode the record")?;
        // As a secret for the exclusive, unguessable temp file and the 0600
        // mode, not because the record holds one.
        if let Err(error) = crate::config::atomic_write(&record, &encoded, true) {
            drop(lock);
            let _ = fs::remove_file(&lock_path);
            return Err(error);
        }
        Ok(Self {
            record,
            lock_path,
            lock,
        })
    }

    /// Removes the record, then gives up the lock and its file - in that
    /// order, so a record is never seen without a live lock beside it.
    fn release(self) {
        let _ = fs::remove_file(&self.record);
        drop(self.lock);
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// One repair `recover_stale_defaults` made, for whoever wants to say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recovered {
    pub(crate) settings: PathBuf,
    pub(crate) fix: DefaultModelFix,
    /// The adapter-only value the file held before the repair.
    pub(crate) replaced: Option<String>,
}

impl Recovered {
    /// A sentence for the terminal and for `alc doctor`.
    pub(crate) fn describe(&self) -> String {
        let replaced = self.replaced.as_deref().unwrap_or("none");
        match &self.fix {
            DefaultModelFix::Restore(model) => format!(
                "put Claude Code's default model back to '{model}' (was '{replaced}') in {}",
                self.settings.display()
            ),
            DefaultModelFix::Remove => format!(
                "removed the Codex-only default model '{replaced}' from {}",
                self.settings.display()
            ),
            DefaultModelFix::Leave => format!("left {} as it was", self.settings.display()),
        }
    }
}

/// Completes the guards that never ran: records whose owner is no longer
/// alive.
///
/// Each is given the decision its guard would have made, against the file as
/// it is now, so everything `decide_default_model` promises still holds - a
/// real Claude model the user picked since is kept, and a snapshot that was
/// itself adapter-only is never put back. Several stale records for one file
/// are applied one after another, which is the overlap its note describes,
/// and converges the same way whichever is applied first.
///
/// The one new case is a crashed record beside a *live* session on the same
/// settings file, and that record waits. Completing it at once could only be
/// as good as waiting, and sometimes worse: a live session that started on
/// the crashed one's pin remembers that pin as "what the user had", so the
/// repair would be undone by the live guard's `Remove` the moment its Claude
/// Code wrote a GPT model again - and the user's own value, which only the
/// record remembered, would be gone with the record. Waiting costs nothing
/// either, since the file names a GPT model while a bridged session runs
/// anyway. So the record stays, and the live guard's own `Drop` completes it
/// as that session ends, against whatever that session left.
///
/// A record whose settings file is missing or no longer parses is removed
/// without writing anything, because `write_default_model` refuses both - a
/// file alc cannot parse is a file alc will not rewrite. A record that does
/// not parse itself is removed too.
///
/// Cheap when there is nothing to do, which is nearly always: one listing of
/// a directory that usually does not exist, and nothing is created or locked
/// unless a record is there. Every failure is swallowed - this runs ahead of
/// launches that must not be stopped by it.
pub(crate) fn recover_stale_defaults(records: &Path) -> Vec<Recovered> {
    if record_entries(records).is_empty() {
        return Vec::new();
    }
    // Another alc holding the lock is doing this same work.
    match lock_records(records) {
        Some(_records_lock) => recover_locked(records),
        None => Vec::new(),
    }
}

/// The records in `records`, each with the lock file beside it, in a stable
/// order. Only `<id>.json` names count: `atomic_write`'s temp files and the
/// locks are not records.
fn record_entries(records: &Path) -> Vec<(PathBuf, PathBuf)> {
    let Ok(entries) = fs::read_dir(records) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_suffix(".json")?;
            if id.is_empty() || id.starts_with('.') {
                return None;
            }
            Some((entry.path(), records.join(format!("{id}.lock"))))
        })
        .collect();
    found.sort();
    found
}

/// The sweep itself, for a caller already holding the records lock.
fn recover_locked(records: &Path) -> Vec<Recovered> {
    let mut live = Vec::new();
    let mut stale = Vec::new();
    for (record, lock_path) in record_entries(records) {
        match crate::file_lock::FileLock::acquire_timeout(&lock_path, Duration::ZERO) {
            Ok(lock) => stale.push((record, lock_path, lock)),
            // Held, or impossible to tell. Either way not this sweep's to
            // touch, and the file it guards is one a stale record waits on.
            Err(_) => {
                if let Some(owner) = read_record(&record) {
                    live.push(same_file(&owner.settings));
                }
            }
        }
    }

    let mut recovered = Vec::new();
    for (record, lock_path, lock) in stale {
        let contents = read_record(&record);
        if let Some(contents) = &contents {
            if live.contains(&same_file(&contents.settings)) {
                continue;
            }
            let current = pinned_model(&contents.settings);
            let fix = decide_default_model(
                contents.previous.as_deref(),
                current.as_deref(),
                &contents.offered,
            );
            if apply_default_model_fix(&contents.settings, &fix).unwrap_or(false) {
                recovered.push(Recovered {
                    settings: contents.settings.clone(),
                    fix,
                    replaced: current,
                });
            }
        }
        // Completed, or a record that does not parse and never will.
        let _ = fs::remove_file(&record);
        drop(lock);
        let _ = fs::remove_file(&lock_path);
    }
    recovered
}

fn read_record(record: &Path) -> Option<DefaultModelRecord> {
    serde_json::from_str(&fs::read_to_string(record).ok()?).ok()
}

/// Two spellings of one settings file compare equal once resolved; a file
/// that is gone compares as written.
fn same_file(settings: &Path) -> PathBuf {
    fs::canonicalize(settings).unwrap_or_else(|_| settings.to_owned())
}

/// Sets or removes the top-level `model` key of an existing JSON file,
/// leaving every other key as it was.
///
/// The file must already exist and already parse: alc is putting a value
/// back, not deciding that Claude Code should have a settings file. Three
/// things are carried across the write so that it really is one key and
/// nothing else that changes:
///
/// * **The real path.** `atomic_write` renames over its destination, which
///   would replace a symlink with a regular file - and a settings.json
///   symlinked into a dotfiles repository is a common arrangement, where
///   that would both break the link and leave the actual file still pinned.
///   So the link is followed first and the target is what gets written.
/// * **The unix mode.** `atomic_write` creates its temp file at 0644, which
///   would relax a settings file the user restricted; the same care
///   `launch::upsert_json_key` takes over an agent's own config.
/// * **An unguessable temp name**, which is what `secret` buys here rather
///   than any secrecy: the alternative is a fixed `.settings.json.tmp`
///   opened with `truncate`, and two guards firing together - two bridged
///   sessions ended by one `alc hub stop --drain` - would interleave their
///   bytes into it and rename the result over the user's settings. With a
///   random `create_new` name each write lands whole and the last rename
///   wins.
///
/// Rewriting does reformat: serde_json's map is a `BTreeMap` here, so the
/// keys come back sorted and indented its way. That is the cost of the only
/// write alc makes, and it is paid only by a file whose `model` key alc's
/// own adapter is responsible for.
fn write_default_model(settings: &Path, model: Option<&str>) -> Result<()> {
    let settings = &fs::canonicalize(settings)
        .with_context(|| format!("failed to resolve {}", settings.display()))?;
    let text = fs::read_to_string(settings)
        .with_context(|| format!("failed to read {}", settings.display()))?;
    let mut document: Value = serde_json::from_str(&text)
        .with_context(|| format!("failed to parse {} as JSON", settings.display()))?;
    let object = document
        .as_object_mut()
        .with_context(|| format!("{} is not a JSON object", settings.display()))?;
    match model {
        Some(model) => object.insert("model".to_owned(), Value::String(model.to_owned())),
        None => object.remove("model"),
    };

    #[cfg(unix)]
    let previous_mode = crate::launch::unix_mode(settings)?;

    let encoded = serde_json::to_vec_pretty(&document).context("failed to encode JSON")?;
    crate::config::atomic_write(settings, &encoded, true)?;

    #[cfg(unix)]
    if let Some(mode) = previous_mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(settings, fs::Permissions::from_mode(mode))
            .with_context(|| format!("failed to restore permissions on {}", settings.display()))?;
    }
    Ok(())
}

fn clear_cloud_provider_env(spec: &mut LaunchSpec) {
    for name in [
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        spec.env_remove.push(OsString::from(name));
    }
}

pub(crate) fn claude_base_url(provider: &Provider) -> Option<String> {
    provider.effective_anthropic_base_url().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_server_timeouts_are_injected_when_unset() {
        assert_eq!(
            local_server_timeout_env(|_| false),
            vec![
                ("API_FORCE_IDLE_TIMEOUT", "0"),
                ("API_TIMEOUT_MS", "1800000"),
                ("CLAUDE_STREAM_IDLE_TIMEOUT_MS", "1800000"),
            ]
        );
    }

    #[test]
    fn the_settings_file_follows_claude_codes_own_rules() {
        // Built rather than spelled: `/work/claude` is an absolute path on
        // unix and a relative one on Windows, which would make this test
        // assert the opposite of itself on one of the two platforms.
        let home = env::temp_dir().join("ada");
        let elsewhere = env::temp_dir().join("work-claude");
        assert!(home.is_absolute() && elsewhere.is_absolute());

        let settings = |profile: Option<&str>, env: Option<OsString>, home: Option<PathBuf>| {
            resolve_claude_config_dir(profile, env, home).map(|dir| dir.join("settings.json"))
        };

        assert_eq!(
            settings(None, None, Some(home.clone())),
            Some(home.join(".claude").join("settings.json"))
        );
        assert_eq!(
            settings(
                None,
                Some(elsewhere.clone().into_os_string()),
                Some(home.clone())
            ),
            Some(elsewhere.join("settings.json"))
        );
        // Claude Code requires an absolute CLAUDE_CONFIG_DIR and ignores
        // anything else; guessing would have alc reading a file inside
        // whatever repository it happens to be standing in.
        assert_eq!(
            settings(
                None,
                Some(OsString::from("relative/claude")),
                Some(home.clone())
            ),
            None
        );
        assert_eq!(settings(None, None, None), None);
    }

    /// The field exists so a second Claude login is a second profile; if the
    /// environment could still win, the account `alc usage` reports would not
    /// be the account the session spends.
    #[test]
    fn a_pinned_config_dir_beats_the_environment_and_must_be_absolute() {
        let home = env::temp_dir().join("ada");
        let pinned = env::temp_dir().join("work-claude");
        let ambient = env::temp_dir().join("shell-claude");

        assert_eq!(
            resolve_claude_config_dir(
                pinned.to_str(),
                Some(ambient.clone().into_os_string()),
                Some(home.clone())
            ),
            Some(pinned)
        );
        assert_eq!(
            resolve_claude_config_dir(Some("relative/claude"), None, Some(home)),
            None
        );
    }

    #[test]
    fn a_pinned_model_is_read_and_anything_unreadable_is_no_opinion() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");

        assert_eq!(pinned_model(&settings), None, "a file that is not there");

        fs::write(
            &settings,
            r#"{"model": "gpt-5.6-sol", "tui": "fullscreen"}"#,
        )
        .unwrap();
        assert_eq!(pinned_model(&settings), Some("gpt-5.6-sol".to_owned()));

        fs::write(&settings, r#"{"tui": "fullscreen"}"#).unwrap();
        assert_eq!(pinned_model(&settings), None, "no model key");

        fs::write(&settings, r#"{"model": "   "}"#).unwrap();
        assert_eq!(pinned_model(&settings), None, "blank is not a model");

        // Someone else's malformed config is not alc's to report.
        fs::write(&settings, "{not json").unwrap();
        assert_eq!(pinned_model(&settings), None);
    }

    #[test]
    fn a_user_set_timeout_variable_is_left_alone() {
        assert_eq!(
            local_server_timeout_env(|name| name == "API_TIMEOUT_MS"),
            vec![
                ("API_FORCE_IDLE_TIMEOUT", "0"),
                ("CLAUDE_STREAM_IDLE_TIMEOUT_MS", "1800000"),
            ]
        );
        assert!(local_server_timeout_env(|_| true).is_empty());
    }

    fn offered() -> Vec<String> {
        vec!["gpt-6-astra".to_owned(), "kimi-k2-thinking".to_owned()]
    }

    /// The records directory for a test: inside its temp dir, never alc's
    /// real config directory.
    fn records(dir: &tempfile::TempDir) -> PathBuf {
        default_model_records(&dir.path().join("alc"))
    }

    #[test]
    fn a_model_is_bridge_only_by_the_offered_list_or_the_gpt_prefix() {
        assert!(bridge_only_model(&offered(), "gpt-6-astra"), "offered");
        // Not in the list and not `gpt-` prefixed, but alc offered it, which
        // is the case the list exists for: a Codex-served id that does not
        // look like one.
        assert!(bridge_only_model(&offered(), "kimi-k2-thinking"));
        // A Codex newer than the catalog alc has. The prefix answers for it.
        assert!(bridge_only_model(&[], "gpt-7-nova"), "prefix, empty list");
        assert!(!bridge_only_model(&offered(), "opus[1m]"));
        assert!(!bridge_only_model(&offered(), "claude-sonnet-4-5"));
    }

    #[test]
    fn the_default_model_decision_covers_every_arrangement() {
        use DefaultModelFix::*;

        // Nothing pinned before or after: alc has no business here.
        assert_eq!(decide_default_model(None, None, &offered()), Leave);
        // The key went missing during the session. Nearly always another
        // guard's `Remove`, so the value this session remembers is the last
        // record of what the user had - see the note on the function.
        assert_eq!(
            decide_default_model(Some("opus[1m]"), None, &offered()),
            Restore("opus[1m]".to_owned())
        );
        assert_eq!(
            decide_default_model(Some("gpt-6-astra"), None, &offered()),
            Leave,
            "nothing worth putting back, and the key is already gone"
        );
        assert_eq!(
            decide_default_model(Some("opus[1m]"), Some("opus[1m]"), &offered()),
            Leave,
            "untouched"
        );
        // Switched to a real Claude model mid-session. That is a choice alc
        // was never asked about, and putting the old value back over it
        // would be alc overruling it.
        assert_eq!(
            decide_default_model(Some("opus[1m]"), Some("sonnet"), &offered()),
            Leave
        );

        // The case the guard exists for.
        assert_eq!(
            decide_default_model(Some("opus[1m]"), Some("gpt-6-astra"), &offered()),
            Restore("opus[1m]".to_owned())
        );

        // Nothing was pinned before, so there is nothing to put back.
        assert_eq!(
            decide_default_model(None, Some("gpt-6-astra"), &offered()),
            Remove
        );
        // An earlier session's pin outlived its guard. Re-pinning it would
        // carry a broken default forward forever, so this is the self-heal.
        assert_eq!(
            decide_default_model(Some("gpt-5.6-sol"), Some("gpt-6-astra"), &offered()),
            Remove
        );
        assert_eq!(
            decide_default_model(Some("gpt-6-astra"), Some("gpt-6-astra"), &offered()),
            Remove,
            "a pin this session never touched is still cleared"
        );
    }

    /// Two bridged sessions overlapping, in both exit orders.
    ///
    /// Session B snapshots the pin session A is still using, so a guard that
    /// only ever restored its own snapshot would have B remove the key and A
    /// then find nothing to put back - leaving the user with no default at
    /// all, which is not what they had either. Both orders must land on
    /// `opus[1m]`.
    #[test]
    fn two_overlapping_sessions_converge_on_what_the_user_actually_had() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");

        for b_first in [true, false] {
            fs::write(&settings, r#"{"model": "opus[1m]"}"#).unwrap();
            let a = DefaultModelGuard::arm(settings.clone(), offered(), &records(&dir));
            // What Claude Code writes once the session settles on a bridged
            // model, and what B therefore snapshots.
            fs::write(&settings, r#"{"model": "gpt-6-astra"}"#).unwrap();
            let b = DefaultModelGuard::arm(settings.clone(), offered(), &records(&dir));

            if b_first {
                drop(b);
                drop(a);
            } else {
                drop(a);
                drop(b);
            }
            assert_eq!(
                pinned_model(&settings),
                Some("opus[1m]".to_owned()),
                "b_first={b_first}"
            );
        }
    }

    /// A settings.json symlinked into a dotfiles repository is a common
    /// arrangement, and `atomic_write` renames over its destination - so
    /// without following the link first, the restore would replace the link
    /// with a regular file and leave the real file still pinned.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_settings_file_is_written_through_rather_than_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles-settings.json");
        let link = dir.path().join("settings.json");
        fs::write(&real, r#"{"model": "gpt-6-astra", "tui": "fullscreen"}"#).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        write_default_model(&link, Some("opus[1m]")).unwrap();

        assert!(
            fs::symlink_metadata(&link).unwrap().is_symlink(),
            "still a link"
        );
        assert_eq!(
            pinned_model(&real),
            Some("opus[1m]".to_owned()),
            "the real file"
        );
        let document: Value = serde_json::from_str(&fs::read_to_string(&real).unwrap()).unwrap();
        assert_eq!(document["tui"], "fullscreen");
    }

    #[test]
    fn restoring_the_default_model_leaves_every_other_key_alone() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(
            &settings,
            r#"{"$schema": "https://example.test/s.json", "model": "gpt-6-astra",
                "permissions": {"defaultMode": "auto"}, "cleanupPeriodDays": 99999}"#,
        )
        .unwrap();

        write_default_model(&settings, Some("opus[1m]")).unwrap();
        let document: Value =
            serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(document["model"], "opus[1m]");
        // The keys alc has no opinion about. This is the assertion that
        // catches a rewrite that dropped one.
        assert_eq!(document["$schema"], "https://example.test/s.json");
        assert_eq!(document["permissions"]["defaultMode"], "auto");
        assert_eq!(document["cleanupPeriodDays"], 99999);

        write_default_model(&settings, None).unwrap();
        let document: Value =
            serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        assert!(document.get("model").is_none(), "the key is gone");
        assert_eq!(document["permissions"]["defaultMode"], "auto");
    }

    #[test]
    fn a_guard_writes_nothing_when_there_is_nothing_of_alcs_to_undo() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let original = "{\n  \"model\": \"opus[1m]\",\n  \"tui\": \"fullscreen\"\n}\n";
        fs::write(&settings, original).unwrap();

        drop(DefaultModelGuard::arm(
            settings.clone(),
            offered(),
            &records(&dir),
        ));

        // Byte-for-byte: a session that left no adapter-only model behind
        // must not even reformat the file.
        assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    }

    #[test]
    fn a_guard_puts_back_what_it_found_and_clears_a_pin_it_inherited() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");

        fs::write(&settings, r#"{"model": "opus[1m]"}"#).unwrap();
        let guard = DefaultModelGuard::arm(settings.clone(), offered(), &records(&dir));
        // What Claude Code does when the session settles on a bridged model.
        fs::write(&settings, r#"{"model": "gpt-6-astra"}"#).unwrap();
        drop(guard);
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));

        // The same run again, starting from the pin a killed session left.
        let guard = DefaultModelGuard::arm(settings.clone(), offered(), &records(&dir));
        fs::write(&settings, r#"{"model": "gpt-6-astra"}"#).unwrap();
        drop(guard);
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));

        fs::write(&settings, r#"{"model": "gpt-5.6-sol"}"#).unwrap();
        drop(DefaultModelGuard::arm(
            settings.clone(),
            offered(),
            &records(&dir),
        ));
        assert_eq!(pinned_model(&settings), None, "an inherited pin is cleared");
    }

    #[test]
    fn a_settings_file_alc_cannot_parse_or_find_is_not_written() {
        let dir = tempfile::tempdir().unwrap();

        // Missing: alc is putting a value back, not deciding that Claude
        // Code should have a settings file.
        let absent = dir.path().join("gone").join("settings.json");
        drop(DefaultModelGuard::arm(
            absent.clone(),
            offered(),
            &records(&dir),
        ));
        assert!(!absent.exists(), "no file and no directory were created");

        // Unparseable: a file alc cannot read is a file alc will not write.
        let broken = dir.path().join("settings.json");
        fs::write(&broken, "{not json").unwrap();
        drop(DefaultModelGuard::arm(
            broken.clone(),
            offered(),
            &records(&dir),
        ));
        assert_eq!(fs::read_to_string(&broken).unwrap(), "{not json");
    }

    #[cfg(unix)]
    #[test]
    fn restoring_the_default_model_keeps_a_restricted_files_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, r#"{"model": "gpt-6-astra"}"#).unwrap();
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();

        write_default_model(&settings, Some("opus[1m]")).unwrap();

        let mode = fs::metadata(&settings).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "atomic_write's 0644 must not have leaked");
    }

    /// The `.json` records still on disk, whoever owns them.
    fn record_count(records: &Path) -> usize {
        record_entries(records).len()
    }

    /// What Claude Code does once a session settles on a bridged model.
    fn claude_code_picks(settings: &Path, model: &str) {
        fs::write(settings, format!(r#"{{"model": "{model}"}}"#)).unwrap();
    }

    #[test]
    fn a_guard_keeps_a_record_while_it_lives_and_removes_it_on_a_clean_exit() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");

        let guard = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        assert_eq!(record_count(&records), 1);
        let (record, _) = &record_entries(&records)[0];
        let contents = read_record(record).unwrap();
        assert_eq!(contents.settings, settings);
        assert_eq!(contents.previous.as_deref(), Some("opus[1m]"));
        assert_eq!(contents.offered, offered());

        claude_code_picks(&settings, "gpt-6-astra");
        drop(guard);
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));
        assert_eq!(record_count(&records), 0, "a clean exit leaves no record");
        let leftovers: Vec<_> = fs::read_dir(&records)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != RECORDS_LOCK)
            .collect();
        assert!(leftovers.is_empty(), "nothing but the lock: {leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_records_directory_and_its_records_are_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");
        let guard = DefaultModelGuard::arm(settings, offered(), &records);

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&records), 0o700);
        assert_eq!(mode(&record_entries(&records)[0].0), 0o600);
        drop(guard);
    }

    /// The gap the records close: a session killed outright, then the next
    /// alc command, which finds the user's own value and puts it back.
    #[test]
    fn a_crashed_sessions_record_is_completed_with_the_users_original_value() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        fs::write(&settings, r#"{"model": "opus[1m]", "tui": "fullscreen"}"#).unwrap();

        let guard = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        fs::write(
            &settings,
            r#"{"model": "gpt-6-astra", "tui": "fullscreen"}"#,
        )
        .unwrap();
        guard.crash();
        assert_eq!(pinned_model(&settings), Some("gpt-6-astra".to_owned()));
        assert_eq!(record_count(&records), 1, "the crash left its record");

        let repaired = recover_stale_defaults(&records);
        assert_eq!(
            repaired,
            vec![Recovered {
                settings: settings.clone(),
                fix: DefaultModelFix::Restore("opus[1m]".to_owned()),
                replaced: Some("gpt-6-astra".to_owned()),
            }]
        );
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));
        let document: Value =
            serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(document["tui"], "fullscreen", "one key and nothing else");
        assert_eq!(record_count(&records), 0);
        assert!(recover_stale_defaults(&records).is_empty(), "done once");
    }

    #[test]
    fn a_crash_before_anything_was_pinned_drops_the_bridged_pin() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        fs::write(&settings, r#"{"tui": "fullscreen"}"#).unwrap();

        let guard = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        claude_code_picks(&settings, "gpt-6-astra");
        guard.crash();

        let repaired = recover_stale_defaults(&records);
        assert_eq!(repaired.len(), 1);
        assert_eq!(repaired[0].fix, DefaultModelFix::Remove);
        assert_eq!(pinned_model(&settings), None);
    }

    /// A session that starts after the crash must snapshot the repaired
    /// value, not the leftover pin - which is why `launch::prepare` recovers
    /// before it arms.
    #[test]
    fn the_next_session_snapshots_the_repaired_value() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");
        let crashed = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        claude_code_picks(&settings, "gpt-6-astra");
        crashed.crash();

        recover_stale_defaults(&records);
        let next = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        assert_eq!(next.previous.as_deref(), Some("opus[1m]"));
        claude_code_picks(&settings, "gpt-6-astra");
        drop(next);
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));
    }

    #[test]
    fn a_live_sessions_record_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");

        let live = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        claude_code_picks(&settings, "gpt-6-astra");

        assert!(recover_stale_defaults(&records).is_empty());
        assert_eq!(
            pinned_model(&settings),
            Some("gpt-6-astra".to_owned()),
            "the running session keeps the model it is on"
        );
        assert_eq!(record_count(&records), 1, "and keeps its record");

        drop(live);
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));
    }

    /// A user who picked a real Claude model after the crash keeps it, and
    /// the file is not even reformatted.
    #[test]
    fn a_recovery_overrules_nothing_the_user_chose_since() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");
        let guard = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        guard.crash();

        let chosen = "{\n  \"model\": \"sonnet\"\n}\n";
        fs::write(&settings, chosen).unwrap();
        assert!(recover_stale_defaults(&records).is_empty());
        assert_eq!(fs::read_to_string(&settings).unwrap(), chosen);
        assert_eq!(record_count(&records), 0, "nothing left to do, so it goes");
    }

    /// The existing promise, carried over: a file alc cannot find or parse is
    /// a file alc will not write - and the record is discarded, not kept
    /// around to try again.
    #[test]
    fn a_record_whose_settings_file_is_gone_or_broken_is_discarded_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);

        let absent = dir.path().join("gone").join("settings.json");
        fs::create_dir_all(absent.parent().unwrap()).unwrap();
        claude_code_picks(&absent, "opus[1m]");
        let guard = DefaultModelGuard::arm(absent.clone(), offered(), &records);
        guard.crash();
        fs::remove_dir_all(absent.parent().unwrap()).unwrap();

        let broken = dir.path().join("settings.json");
        claude_code_picks(&broken, "opus[1m]");
        let guard = DefaultModelGuard::arm(broken.clone(), offered(), &records);
        guard.crash();
        fs::write(&broken, "{not json").unwrap();

        assert_eq!(record_count(&records), 2);
        assert!(recover_stale_defaults(&records).is_empty());
        assert!(!absent.parent().unwrap().exists(), "nothing was created");
        assert_eq!(fs::read_to_string(&broken).unwrap(), "{not json");
        assert_eq!(record_count(&records), 0, "both records discarded");
    }

    #[test]
    fn a_record_that_does_not_parse_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        owner_only_dir(&records).unwrap();
        fs::write(records.join("0123456789abcdef.json"), "{half a rec").unwrap();
        // `atomic_write`'s temp file is not a record, and is not touched.
        fs::write(records.join(".0123.json.feed.tmp"), "x").unwrap();

        assert!(recover_stale_defaults(&records).is_empty());
        assert_eq!(record_count(&records), 0);
        assert!(!records.join("0123456789abcdef.lock").exists());
    }

    /// Nothing is created for a directory that is not there - the path every
    /// launch and every ordinary command takes.
    #[test]
    fn recovery_with_no_records_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        assert!(recover_stale_defaults(&records).is_empty());
        assert!(!records.exists());
    }

    /// Live session A on the user's `opus[1m]`, crashed session B that
    /// snapshotted A's GPT pin. Completing B at once would `Remove` the key
    /// under A; it waits instead, and A's own exit completes it.
    #[test]
    fn a_crashed_record_waits_for_a_live_session_on_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");

        let a = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        claude_code_picks(&settings, "gpt-6-astra");
        let b = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        b.crash();

        assert!(recover_stale_defaults(&records).is_empty(), "B waits");
        assert_eq!(pinned_model(&settings), Some("gpt-6-astra".to_owned()));
        assert_eq!(record_count(&records), 2);

        drop(a);
        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));
        assert_eq!(record_count(&records), 0, "A's exit completed B as well");
    }

    /// The reverse, and the case waiting exists for. Crashed A remembers
    /// `opus[1m]`; live B started on A's pin, so it remembers a GPT model. If
    /// A were completed at once and B's Claude Code then wrote a GPT model
    /// again, B's exit would `Remove` the key and the user's own value -
    /// which only A's record knew - would be lost. Waiting, it survives.
    #[test]
    fn the_users_value_survives_a_crash_followed_by_a_live_session_that_repins() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let settings = dir.path().join("settings.json");
        claude_code_picks(&settings, "opus[1m]");

        let a = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        claude_code_picks(&settings, "gpt-6-astra");
        // B is armed while A still runs, so the records lock is not what
        // orders them; then A dies.
        let b = DefaultModelGuard::arm(settings.clone(), offered(), &records);
        a.crash();

        assert!(recover_stale_defaults(&records).is_empty(), "A waits for B");
        // B's user switches model, which Claude Code writes as the default.
        claude_code_picks(&settings, "kimi-k2-thinking");
        drop(b);

        assert_eq!(pinned_model(&settings), Some("opus[1m]".to_owned()));
        assert_eq!(record_count(&records), 0);
    }

    /// Two sessions that both crashed, recovered together: the overlap note
    /// on `decide_default_model`, with no live guard left to rely on. Both
    /// creation orders, since the records are applied in name order and the
    /// names are random.
    #[test]
    fn two_crashed_sessions_converge_on_what_the_user_actually_had() {
        for a_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let records = records(&dir);
            let settings = dir.path().join("settings.json");
            claude_code_picks(&settings, "opus[1m]");

            let a = DefaultModelGuard::arm(settings.clone(), offered(), &records);
            claude_code_picks(&settings, "gpt-6-astra");
            let b = DefaultModelGuard::arm(settings.clone(), offered(), &records);
            if a_first {
                a.crash();
                b.crash();
            } else {
                b.crash();
                a.crash();
            }

            recover_stale_defaults(&records);
            assert_eq!(
                pinned_model(&settings),
                Some("opus[1m]".to_owned()),
                "a_first={a_first}"
            );
            assert_eq!(record_count(&records), 0);
        }
    }

    /// One crashed and one clean exit, in both orders: whichever of the two
    /// crashed, the user ends on their own default.
    #[test]
    fn overlapping_sessions_converge_whichever_of_them_crashed() {
        for a_crashes in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let records = records(&dir);
            let settings = dir.path().join("settings.json");
            claude_code_picks(&settings, "opus[1m]");

            let a = DefaultModelGuard::arm(settings.clone(), offered(), &records);
            claude_code_picks(&settings, "gpt-6-astra");
            let b = DefaultModelGuard::arm(settings.clone(), offered(), &records);
            let survivor = if a_crashes {
                a.crash();
                b
            } else {
                b.crash();
                a
            };
            // An alc command while the survivor runs.
            recover_stale_defaults(&records);
            drop(survivor);
            // And one after, which must find nothing left to do.
            assert!(recover_stale_defaults(&records).is_empty());

            assert_eq!(
                pinned_model(&settings),
                Some("opus[1m]".to_owned()),
                "a_crashes={a_crashes}"
            );
            assert_eq!(record_count(&records), 0);
        }
    }

    /// Waiting is per settings file: a live session on one Claude config
    /// directory does not hold up the repair of another.
    #[test]
    fn a_live_session_on_another_settings_file_does_not_hold_up_a_repair() {
        let dir = tempfile::tempdir().unwrap();
        let records = records(&dir);
        let work = dir.path().join("work-settings.json");
        let home = dir.path().join("settings.json");
        claude_code_picks(&work, "sonnet");
        claude_code_picks(&home, "opus[1m]");

        let live = DefaultModelGuard::arm(work.clone(), offered(), &records);
        let crashed = DefaultModelGuard::arm(home.clone(), offered(), &records);
        claude_code_picks(&home, "gpt-6-astra");
        crashed.crash();

        assert_eq!(recover_stale_defaults(&records).len(), 1);
        assert_eq!(pinned_model(&home), Some("opus[1m]".to_owned()));
        assert_eq!(record_count(&records), 1, "the live one's");
        drop(live);
    }
}
