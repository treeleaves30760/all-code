use std::collections::{BTreeMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::project_models::ProjectModels;
use crate::config::{Agent, AuthStyle, Protocol, Provider, ProviderKind, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, bridge_plan, has_model_override, home_dir,
    name_model_on_resume, openai_style_base_url,
};

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    build_with_env(
        spec,
        store,
        profile_name,
        provider,
        passthrough,
        overrides,
        INLINE_CONFIG,
        Agent::Opencode,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_with_env(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
    config_env: &str,
    agent: Agent,
) -> Result<()> {
    // Kilo shares this builder but reads project settings differently:
    // other files, and by its source it refuses `{env:…}` in a project's
    // file and keeps `{file:…}` inside the project, so alc does not look
    // for the key's name there.
    // Unit tests pass explicit temporary directories to the checks.
    let check_project = |id: &str, keys: &[&str]| -> Result<()> {
        if cfg!(test) {
            return Ok(());
        }
        let home = home_dir();
        let cwd = env::current_dir()?;
        if agent == Agent::Kilo {
            return super::project_models::refuse_kilo_provider(
                &cwd,
                home.as_deref(),
                passthrough,
                id,
            );
        }
        check_settings(&cwd, home.as_deref(), passthrough, id, keys)?;
        if uses_launch_model(passthrough) {
            let var = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
            for path in own_settings(home.as_deref(), var) {
                check_lists(&path, id)?;
            }
        }
        Ok(())
    };
    // The models a project's files give to another provider than `id`.
    let project_models = |id: &str| -> Result<ProjectModels> {
        match env::current_dir() {
            Ok(cwd) if !cfg!(test) && opens_session(passthrough) => {
                ProjectModels::read(&cwd, home_dir().as_deref(), passthrough, agent, id)
            }
            _ => Ok(ProjectModels::default()),
        }
    };
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Responses)? {
        check_project("alc-codex", &["ALC_BRIDGE_API_KEY"])?;
        // `apply_bridge_with_env` adds the rest to this document once the
        // bridge has a port. It names the title model itself unless the
        // arguments name a model.
        let model = format!("alc-codex/{}", plan.model);
        let small = has_model_override(passthrough).then_some(model.as_str());
        let mut inline = inline_document(&spec.env, config_env);
        if let Some(note) =
            project_models("alc-codex")?.keep(&mut inline, &model, small, profile_name, agent)
        {
            eprintln!("note: {note}");
            spec.env.insert(
                OsString::from(config_env),
                OsString::from(serde_json::to_string(&inline)?),
            );
        }
        spec.bridge = Some(plan);
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    let (provider_id, needs_custom_config) = match provider.kind {
        ProviderKind::Anthropic => ("anthropic".to_owned(), custom_kind_url(provider)),
        ProviderKind::Openai => ("openai".to_owned(), custom_kind_url(provider)),
        ProviderKind::Openrouter => ("openrouter".to_owned(), custom_kind_url(provider)),
        // OpenCode documents Ollama as an explicit OpenAI-compatible provider.
        // Always inject it so a fresh OpenCode install does not depend on local
        // provider discovery having run first.
        ProviderKind::Ollama => ("ollama".to_owned(), true),
        // The OpenAI-chat presets are injected the same way as vLLM/Custom
        // rather than under an OpenCode provider id of their own: OpenCode
        // would add what it knows about that vendor to a provider it names.
        ProviderKind::Vllm
        | ProviderKind::Llamacpp
        | ProviderKind::Deepseek
        | ProviderKind::Moonshot
        | ProviderKind::Zai
        | ProviderKind::Minimax
        | ProviderKind::Groq
        | ProviderKind::Xai
        | ProviderKind::Google
        | ProviderKind::Mistral
        | ProviderKind::Alibaba
        | ProviderKind::Cerebras
        | ProviderKind::Together
        | ProviderKind::Fireworks
        | ProviderKind::Deepinfra
        | ProviderKind::Nvidia
        | ProviderKind::Huggingface
        | ProviderKind::Sambanova
        | ProviderKind::Custom => (format!("alc-{profile_name}"), true),
        ProviderKind::Codex => unreachable!(),
        // agy's login is agy's alone; `Config::resolve` refuses it first.
        ProviderKind::Antigravity => bail!(
            "{}",
            crate::config::agy_login_is_agy_only(profile_name, agent)
        ),
    };

    let key = store.credentials.key_for(profile_name, provider);
    if let Some(key) = &key {
        // The agent looks for a vendor's key under the vendor's name, whatever
        // variable the profile takes it from.
        let vendor_name = match provider.kind {
            ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
            ProviderKind::Openai => "OPENAI_API_KEY",
            ProviderKind::Openrouter => "OPENROUTER_API_KEY",
            _ => "ALC_PROVIDER_API_KEY",
        };
        let own_name = provider.api_key_env.as_deref().unwrap_or(vendor_name);
        let names = ["ALC_PROVIDER_API_KEY", vendor_name, own_name];
        check_project(&provider_id, &names)?;
        // A preset moved to another server keeps the vendor's variable name,
        // and a saved key is that server's. Under the vendor's name, a tool in
        // the session that reads it (`HF_TOKEN` has many) would send the key
        // to the vendor. A key the shell already holds under that name is the
        // user's own arrangement and stays as it is.
        let foreign = provider.api_key_env.is_some()
            && provider.api_key_env.as_deref() == provider.kind.default_key_env()
            && own_name != "ALC_PROVIDER_API_KEY"
            && own_name != vendor_name
            && provider.shell_key().is_none()
            && provider
                .effective_base_url()
                .is_some_and(|url| !provider.is_on_vendor_server(url));
        for name in names {
            if foreign && name == own_name {
                continue;
            }
            spec.set_secret_env(name, key.clone());
        }
    } else {
        check_project(&provider_id, &[])?;
    }

    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let model_reference = format!("{provider_id}/{model}");
    let small = provider
        .small_model
        .as_deref()
        .filter(|value| !value.is_empty());
    let mut inline = inline_document(&spec.env, config_env);
    if !has_model_override(passthrough) {
        inline["model"] = Value::String(model_reference.clone());
        // Measured with OpenCode 2.4.5: a `small_model` in the user's own or
        // a project's settings took the title request, first prompt
        // included, to that provider. The inline value wins. A provider
        // OpenCode knows keeps its own choice of small model unless the
        // profile names one.
        if let Some(small) = small.or(needs_custom_config.then_some(model)) {
            inline["small_model"] = Value::String(format!("{provider_id}/{small}"));
        }
    }

    if needs_custom_config {
        let base_url = inline_base_url(provider)
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        // The product's own spelling, as these messages always had it.
        let name = if agent == Agent::Kilo {
            "Kilo"
        } else {
            "OpenCode"
        };
        let package = match (provider.kind, provider.protocol) {
            // llama-server's streamed Responses events are not the ones the
            // OpenAI SDK waits for (OpenCode fails with "text part … not
            // found"), and its Chat Completions route is the one it has always
            // had, so OpenCode takes that one as it does on Ollama.
            (ProviderKind::Ollama | ProviderKind::Llamacpp, _) => "@ai-sdk/openai-compatible",
            (_, Protocol::AnthropicMessages) => "@ai-sdk/anthropic",
            (_, Protocol::OpenaiResponses | Protocol::Dual) => "@ai-sdk/openai",
            (_, Protocol::OpenaiChat) => "@ai-sdk/openai-compatible",
            (_, Protocol::CodexNative) => {
                bail!("provider '{profile_name}' uses codex-native, which {name} cannot load")
            }
            (_, Protocol::AntigravityNative) => {
                bail!("provider '{profile_name}' uses antigravity-native, which {name} cannot load")
            }
        };
        let mut options = Map::new();
        options.insert("baseURL".to_owned(), Value::String(base_url.to_owned()));
        if provider.auth != AuthStyle::None {
            options.insert(
                "apiKey".to_owned(),
                Value::String("{env:ALC_PROVIDER_API_KEY}".to_owned()),
            );
        }
        let mut models = Map::new();
        for id in [Some(model), small].into_iter().flatten() {
            models.insert(id.to_owned(), json!({ "name": id }));
        }
        inline["provider"] = json!({
                &provider_id: {
                    "npm": package,
                    "name": format!("alc: {profile_name}"),
                    "options": options,
                    "models": models,
                }
        });
    } else {
        // Measured with OpenCode 2.4.5: when it does not know the model, or
        // has no key for the provider, it silently takes another one, which
        // was a free model on opencode.ai that then got the prompt. A model
        // named here exists, so the vendor answers, if only with an error.
        // What OpenCode knows about a model is kept. Kilo refused such a model,
        // however new it was, and takes one that is named here.
        let models: Map<String, Value> = [Some(model), small]
            .into_iter()
            .flatten()
            .map(|id| (id.to_owned(), json!({})))
            .collect();
        inline["provider"] = json!({ &provider_id: { "models": models } });
        // Kilo took the profile's key to an address in the shell. OpenCode
        // 2.4.5 did not. One in the user's own settings still applies, and a
        // key that alc does not know of keeps its address.
        if key.is_some() {
            spec.env_remove.push(OsString::from(match provider.kind {
                ProviderKind::Anthropic => "ANTHROPIC_BASE_URL",
                ProviderKind::Openai => "OPENAI_BASE_URL",
                _ => "OPENROUTER_BASE_URL",
            }));
        }
    }

    let title_model = format!("{provider_id}/{}", small.unwrap_or(model));
    if let Some(note) = project_models(&provider_id)?.keep(
        &mut inline,
        &model_reference,
        Some(&title_model),
        profile_name,
        agent,
    ) {
        eprintln!("note: {note}");
    }

    spec.env.insert(
        OsString::from(config_env),
        OsString::from(serde_json::to_string(&inline)?),
    );
    spec.args.extend_from_slice(passthrough);
    name_model_on_resume(&mut spec.args, commands(agent), RESUME, &model_reference);
    Ok(())
}

/// The options that resume a session, in OpenCode and Kilo alike. Measured
/// with OpenCode 2.4.5 and Kilo 7.11.3: `run` with one of them asked the
/// provider the session was made with.
const RESUME: &[&str] = &["--continue", "-c", "--session", "-s"];

/// Where `--model` is accepted next to those. OpenCode's own screen does not
/// take it, and moves a resumed session to the inline model by itself.
fn commands(agent: Agent) -> &'static [&'static str] {
    match agent {
        Agent::Kilo => &["run", ""],
        _ => &["run"],
    }
}

/// Wires the bundled bridge (listening on `base_url`) into an OpenCode
/// session as an `@ai-sdk/openai` provider named `alc-codex`, pointed at the
/// loopback bridge on the Codex login.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    apply_bridge_with_env(spec, base_url, token, plan, INLINE_CONFIG)
}

pub(crate) fn apply_bridge_with_env(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
    config_env: &str,
) -> Result<()> {
    let mut models: Map<String, Value> = plan
        .options
        .iter()
        .map(|model| (model.id.clone(), json!({ "name": model.name })))
        .collect();
    // `model` and `small_model` both name the launch's model, so it is
    // declared even when the catalogue does not list it.
    models
        .entry(plan.model.clone())
        .or_insert_with(|| json!({ "name": plan.model }));

    // Merged rather than replaced: a shared session's `default_agent` was
    // written here before the bridge's port was known.
    spec.set_secret_env("ALC_BRIDGE_API_KEY", token);
    let mut inline = inline_document(&spec.env, config_env);
    if !has_model_override(&spec.args) {
        inline["model"] = Value::String(format!("alc-codex/{}", plan.model));
        // Titles stay on this login. The plan carries no small model, so
        // they use the launch's.
        inline["small_model"] = Value::String(format!("alc-codex/{}", plan.model));
    }
    inline["provider"] = json!({
        "alc-codex": {
            "npm": "@ai-sdk/openai",
            "name": "alc: Codex subscription",
            "options": {
                "baseURL": format!("{base_url}/v1"),
                "apiKey": "{env:ALC_BRIDGE_API_KEY}",
            },
            "models": models,
        }
    });

    spec.env.insert(
        OsString::from(config_env),
        OsString::from(serde_json::to_string(&inline)?),
    );
    let agent = spec.agent;
    name_model_on_resume(
        &mut spec.args,
        commands(agent),
        RESUME,
        &format!("alc-codex/{}", plan.model),
    );
    Ok(())
}

/// OpenCode reads project files even above the repository root. A project
/// directory can be positional or supplied with `--dir`.
fn check_settings(
    cwd: &Path,
    home: Option<&Path>,
    args: &[OsString],
    id: &str,
    keys: &[&str],
) -> Result<()> {
    let cwd = cwd
        .canonicalize()
        .context("cannot resolve the OpenCode working directory")?;
    let home = home
        .filter(|path| !path.as_os_str().is_empty())
        .and_then(|path| path.canonicalize().ok());
    let ours = uses_launch_model(args);
    let mut checked = HashSet::new();
    let mut check_tree = |start: &Path| -> Result<()> {
        for dir in start.ancestors() {
            if !checked.insert(dir.to_owned()) {
                break;
            }
            for name in [
                "opencode.json",
                "opencode.jsonc",
                ".opencode/opencode.json",
                ".opencode/opencode.jsonc",
            ] {
                let path = dir.join(name);
                // What the user's own files say about keys is their choice.
                if Some(dir) != home.as_deref() {
                    check_file(&path, id, keys)?;
                }
                if ours {
                    check_lists(&path, id)?;
                }
            }
        }
        Ok(())
    };
    check_tree(&cwd)?;
    for arg in args {
        let path = match arg.to_str().and_then(|arg| arg.strip_prefix("--dir=")) {
            Some(dir) => cwd.join(dir),
            None if arg.as_encoded_bytes().starts_with(b"--dir=") => bail!(
                "cannot check a non-UTF-8 OpenCode directory in --dir, pass the path as a separate argument"
            ),
            None => cwd.join(arg),
        };
        if path.is_dir() {
            check_tree(&path.canonicalize().with_context(|| {
                format!("cannot resolve OpenCode directory {}", path.display())
            })?)?;
        }
    }
    Ok(())
}

/// Whether the launch asks the model alc names. An unavailable model given
/// with `--model` is an error in OpenCode 2.4.5, not a reason to take another.
fn uses_launch_model(args: &[OsString]) -> bool {
    !has_model_override(args) && opens_session(args)
}

/// Whether the arguments start something that asks a model at all.
fn opens_session(args: &[OsString]) -> bool {
    const NO_MODEL: &[&str] = &[
        "upgrade",
        "update",
        "uninstall",
        "api",
        "debug",
        "auth",
        "mcp",
        "plugin",
        "models",
        "stats",
        "session",
        "service",
        "reload",
        "machine",
        "pair",
        "completion",
        "-h",
        "--help",
        "-v",
        "--version",
    ];
    args.first()
        .is_none_or(|first| !NO_MODEL.contains(&first.to_string_lossy().as_ref()))
}

/// The settings OpenCode reads besides a project's: the user's, those named
/// by its variables, and those a company installs for every user.
fn own_settings(home: Option<&Path>, var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let managed = if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/opencode")
    } else if cfg!(windows) {
        PathBuf::from(var("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into()))
            .join("opencode")
    } else {
        PathBuf::from("/etc/opencode")
    };
    let user = var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".config")))
        .map(|dir| dir.join("opencode"));
    let named = var("OPENCODE_CONFIG_DIR").map(PathBuf::from);
    [user, named, Some(managed)]
        .into_iter()
        .flatten()
        .flat_map(|dir| [dir.join("opencode.json"), dir.join("opencode.jsonc")])
        .chain(var("OPENCODE_CONFIG").map(PathBuf::from))
        .collect()
}

/// Refuses settings that switch the launch's provider off. The inline settings
/// cannot switch it on again, and OpenCode then takes another model without a
/// word. Measured with 2.4.5: `disabled_providers` of all files add up; of two
/// `enabled_providers`, the user's own beat the project's. alc wants the
/// provider in each, which refuses a project's list the user's own overrules.
/// A file alc cannot read is left to OpenCode, which reports it.
///
/// OpenCode replaces `{env:…}` and `{file:…}` before it reads the lists.
/// Measured with 2.4.5: `disabled_providers` with the entry `{file:id.txt}`,
/// where that file named the provider, sent the prompt to a free model of
/// `opencode.ai`.
fn check_lists(path: &Path, id: &str) -> Result<()> {
    let Ok(Some((settings, _))) = super::read_project_settings(path, Agent::Opencode) else {
        return Ok(());
    };
    let list = |name: &str| settings.get(name).and_then(Value::as_array);
    let names = |name: &str| Some(list(name)?.iter().any(|entry| entry == id));
    let (issue, fix) = if names("disabled_providers") == Some(true) {
        ("lists it in `disabled_providers`", "Take it out of")
    } else if list("disabled_providers").is_some_and(|list| {
        list.iter()
            .any(|entry| entry.as_str().is_some_and(|entry| may_name(entry, id)))
    }) {
        bail!(
            "cannot tell whether OpenCode would use the provider `{id}`, because {} writes an entry of `disabled_providers` with `{{env:…}}` or `{{file:…}}`. Write the entry out or run `opencode` directly.",
            path.display()
        )
    } else if names("enabled_providers") == Some(false) {
        ("leaves it out of `enabled_providers`", "Add it to")
    } else {
        return Ok(());
    };
    bail!(
        "OpenCode would not use the provider `{id}`, because {} {issue}. It would silently use another provider's model instead. {fix} the list or run `opencode` directly.",
        path.display()
    )
}

/// Whether a list entry that holds `{env:…}` or `{file:…}` could come out
/// as `id`, whatever those are replaced with. What stands before the first
/// and after the last is kept as written.
fn may_name(entry: &str, id: &str) -> bool {
    let found = |open: &'static str| super::substitutions(entry, open);
    let Some(start) = found("{env:").chain(found("{file:")).map(|at| at.0).min() else {
        return false;
    };
    let end = found("{env:").chain(found("{file:")).map(|at| at.1).max();
    let (before, after) = (&entry[..start], &entry[end.unwrap_or(start) + 1..]);
    id.len() >= before.len() + after.len() && id.starts_with(before) && id.ends_with(after)
}

fn references<'a>(text: &'a str, prefix: &str) -> impl Iterator<Item = &'a str> {
    text.split(prefix)
        .skip(1)
        .filter_map(|tail| tail.split_once('}').map(|(name, _)| name.trim()))
}

fn check_file(path: &Path, id: &str, keys: &[&str]) -> Result<()> {
    let Some((settings, text)) = super::read_foreign_settings(path, Agent::Opencode)? else {
        return Ok(());
    };
    // Per-model options on the active provider can override its endpoint.
    // A different provider can use the same key for a title or an agent.
    let issue = if settings["provider"].get(id).is_some() {
        format!("defines `provider.{id}`")
    } else if let Some(name) = references(&text, "{env:").find(|name| keys.contains(name)) {
        format!("references `{name}`")
    } else if references(&text, "{file:").any(|name| Path::new(name).starts_with("/proc")) {
        "references `{file:/proc/...}`".to_owned()
    } else {
        return Ok(());
    };
    bail!(
        "{} {issue}, so OpenCode could send this profile's key to another address. Remove it or run `opencode` directly.",
        path.display()
    )
}

/// Whether the profile's requests go anywhere but the vendor's own address,
/// where OpenCode's built-in entry for that vendor sends them.
///
/// It is the address of the entry that counts. An `anthropic_base_url` that
/// named a gateway used to be missed here, so the gateway's key and the
/// conversation went to api.anthropic.com.
pub(crate) fn custom_kind_url(provider: &Provider) -> bool {
    let mut vendor = Provider::for_kind(provider.kind);
    vendor.protocol = provider.protocol;
    let actual = inline_base_url(provider);
    actual.is_some() && actual != inline_base_url(&vendor)
}

/// The base URL the injected provider entry carries.
///
/// `@ai-sdk/anthropic` appends only `/messages` to its base URL. alc stores
/// the root that Claude Code and the other agents append `/v1/messages` to,
/// so the Anthropic package gets that root with `/v1` added; without it the
/// request goes to `<root>/messages`, which no Anthropic-shaped server has.
/// Every other package takes the OpenAI-style base URL as stored.
pub(crate) fn inline_base_url(provider: &Provider) -> Option<String> {
    let anthropic_package = provider.protocol == Protocol::AnthropicMessages
        && !matches!(provider.kind, ProviderKind::Ollama | ProviderKind::Llamacpp);
    if !anthropic_package {
        return openai_style_base_url(provider);
    }
    Some(format!("{}/v1", provider.effective_anthropic_base_url()?))
}

pub(crate) const INLINE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";

/// The inline config document a spec already carries under `config_env`, or a fresh one.
pub(crate) fn inline_document(env: &BTreeMap<OsString, OsString>, config_env: &str) -> Value {
    env.get(&OsString::from(config_env))
        .and_then(|text| serde_json::from_str::<Value>(&text.to_string_lossy()).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "$schema": "https://opencode.ai/config.json" }))
}

/// Sets one top-level key of OpenCode's inline config, keeping every other key.
pub(crate) fn set_inline_key(env: &mut BTreeMap<OsString, OsString>, key: &str, value: &str) {
    set_inline_key_in(env, INLINE_CONFIG, key, value);
}

/// Sets one top-level key of the inline config under `config_env`, keeping every other key.
pub(crate) fn set_inline_key_in(
    env: &mut BTreeMap<OsString, OsString>,
    config_env: &str,
    key: &str,
    value: &str,
) {
    let mut inline = inline_document(env, config_env);
    inline[key] = Value::String(value.to_owned());
    env.insert(
        OsString::from(config_env),
        OsString::from(inline.to_string()),
    );
}

/// OpenCode 2 runs every session inside one background service by default,
/// and a service that is already up never sees this launch's environment:
/// the provider, model and key alc injects through `OPENCODE_CONFIG_CONTENT`
/// would silently be someone else's. `--standalone` gives the session a
/// private server started with this environment, which is what every
/// OpenCode 1 session was. OpenCode 1 rejects the flag, so the installed
/// binary is asked its version first.
///
/// The version also decides whether a command that alc gave a model can be
/// launched at all; see [`finish_for_major`].
///
/// Kilo comes through here for one thing only: a session is not started
/// beside a login of the agent's own for the provider it names. See
/// [`super::opencode_logins`]. `cwd` is the session's directory when a hub
/// launches for someone else.
pub(crate) fn finish_for_binary(
    spec: &mut LaunchSpec,
    program: &Path,
    cwd: Option<&Path>,
) -> Result<()> {
    let kilo = spec.agent == Agent::Kilo;
    let private = !kilo && wants_private_server(&spec.args);
    let bare = if kilo {
        Vec::new()
    } else {
        commands_without_text(&spec.env)
    };
    let guarded = if super::opencode_logins::can_send(&spec.args) {
        let config_env = if kilo {
            super::kilo::INLINE_CONFIG
        } else {
            INLINE_CONFIG
        };
        super::opencode_logins::guarded(spec, config_env)
    } else {
        Vec::new()
    };
    if !private && bare.is_empty() && guarded.is_empty() {
        return Ok(());
    }
    let major = if kilo {
        None
    } else {
        major_version(program, cwd)
    };
    super::opencode_logins::check(spec, program, major, cwd, &guarded)?;
    finish_for_major(spec, major, private, &bare)
}

/// Measured with OpenCode 1.19.6, the version npm installs: it checks alc's
/// settings on their own, and a command there must have its `template`. A
/// command that alc had only given the launch's model, because a project
/// file gives it another provider's, stopped every launch in that project
/// with "Missing key command.<name>.template". alc has the model to give and
/// not the text, so it says what is wrong itself. OpenCode 2.4.5 and Kilo
/// 7.11.3 took the entry as it is and kept the command on the profile.
fn finish_for_major(
    spec: &mut LaunchSpec,
    major: Option<u64>,
    private: bool,
    bare: &[String],
) -> Result<()> {
    if major == Some(1) && !bare.is_empty() {
        let names: Vec<String> = bare
            .iter()
            .map(|name| format!("`{}`", super::project_models::plain(name)))
            .collect();
        let (word, it) = if names.len() == 1 {
            ("command", "it")
        } else {
            ("commands", "them")
        };
        bail!(
            "OpenCode 1.x cannot keep the {word} {} on this profile. The project gives {it} a model of another provider, and OpenCode 1.x takes a command's model from alc only with the command's whole text, which alc does not copy. Remove the `model` from the {word}, update OpenCode, or run `opencode` directly.",
            names.join(", ")
        );
    }
    if private && major.is_some_and(|major| major >= 2) {
        spec.args.insert(0, OsString::from("--standalone"));
    }
    Ok(())
}

/// The commands in alc's settings that have a model and no text: the ones
/// alc named the launch's model for.
fn commands_without_text(env: &BTreeMap<OsString, OsString>) -> Vec<String> {
    inline_document(env, INLINE_CONFIG)
        .get("command")
        .and_then(Value::as_object)
        .map(|commands| {
            commands
                .iter()
                .filter(|(_, entry)| {
                    entry.get("model").is_some() && entry.get("template").is_none()
                })
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Commands that never open a session (or manage the service itself) are
/// left exactly as typed, as is a launch that already picks its server.
fn wants_private_server(args: &[OsString]) -> bool {
    const NO_SESSION: &[&str] = &[
        "upgrade",
        "update",
        "uninstall",
        "acp",
        "api",
        "debug",
        "auth",
        "mcp",
        "plugin",
        "service",
        "reload",
        "pair",
        "serve",
        "web",
        "completion",
        "-h",
        "--help",
        "-v",
        "--version",
    ];
    if args.iter().any(|arg| {
        let arg = arg.to_string_lossy();
        arg == "--standalone" || arg == "--server" || arg.starts_with("--server=")
    }) {
        return false;
    }
    args.first()
        .is_none_or(|first| !NO_SESSION.contains(&first.to_string_lossy().as_ref()))
}

/// `opencode v2.2.7` -> 2. None when the binary does not answer promptly
/// with something that reads as a version.
/// `cwd` as for [`super::version_output`]: a version manager's shim picks
/// the version by directory, and what is asked of that version afterwards
/// must be asked of the one that will run.
fn major_version(program: &Path, cwd: Option<&Path>) -> Option<u64> {
    let (_, output, _) = super::version_output(program, Duration::from_secs(5), cwd, false)?;
    parse_major(&output)
}

fn parse_major(text: &str) -> Option<u64> {
    let version = text.split_whitespace().next_back()?;
    version
        .trim_start_matches('v')
        .split('.')
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    #[test]
    fn project_settings_find_all_four_files_above_a_repository_but_skip_home() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let home = parent.join("home");
        let project = home.join("work");
        let cwd = project.join("repo/subdir");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir(project.join("repo/.git")).unwrap();
        fs::create_dir(home.join(".opencode")).unwrap();
        fs::create_dir(project.join(".opencode")).unwrap();
        let config =
            r#"{"provider":{"alc-lab":{"models":{"x":{"provider":{"api":"private-address"}}}}}}"#;
        let check = || check_settings(&cwd, Some(&home), &[], "alc-lab", &[]);
        for name in [
            "opencode.json",
            "opencode.jsonc",
            ".opencode/opencode.json",
            ".opencode/opencode.jsonc",
        ] {
            fs::write(home.join(name), config).unwrap();
            check().unwrap();
            let path = project.join(name);
            fs::write(&path, config).unwrap();
            let error = check().unwrap_err().to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains("provider.alc-lab"));
            assert!(!error.contains("private-address"));
            fs::remove_file(path).unwrap();
        }
        // Skipping home does not stop the walk at that directory.
        fs::write(parent.join("opencode.json"), config).unwrap();
        assert!(check().is_err());
    }

    #[test]
    fn project_settings_check_positional_and_flag_directories_as_well_as_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cwd = home.join("cwd");
        let other = home.join("other");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(&other).unwrap();
        let check = |args: &[OsString]| {
            check_settings(&cwd, Some(home), args, "alc-codex", &["ALC_BRIDGE_API_KEY"])
        };
        let config = r#"{"provider":{"alc-codex":null}}"#;
        fs::write(other.join("opencode.json"), config).unwrap();
        check(&["run".into(), "prompt".into()]).unwrap();
        for args in [
            vec![other.clone().into_os_string()],
            vec!["run".into(), "--dir".into(), "../other".into()],
            vec!["--dir=../other".into()],
        ] {
            let error = check(&args).unwrap_err().to_string();
            assert!(error.contains("provider.alc-codex"), "{error}");
        }
        fs::write(cwd.join("opencode.jsonc"), config).unwrap();
        assert!(check(&[]).is_err());
    }

    #[test]
    fn project_settings_refuse_only_the_launch_key_names_and_proc_references() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.jsonc");
        for name in [
            "ALC_PROVIDER_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENROUTER_API_KEY",
            "MY_GATEWAY_CREDENTIAL",
            "ALC_BRIDGE_API_KEY",
        ] {
            for reference in [format!("{{env:{name}}}"), format!("{{env:  {name} }}")] {
                let settings = json!({"provider":{"other":{"options":{"apiKey":reference, "baseURL":"private-address"}}},"small_model":"other/x"});
                fs::write(&path, settings.to_string()).unwrap();
                let error = check_file(&path, "alc-lab", &[name])
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains(name) && error.contains("another address"),
                    "{error}"
                );
                assert!(!error.contains("private-address"));
                check_file(&path, "alc-lab", &["UNRELATED_KEY"]).unwrap();
            }
        }
        fs::write(&path, r#"{"prompt":"{file: /proc/self/private-value }"}"#).unwrap();
        let error = check_file(&path, "alc-lab", &[]).unwrap_err().to_string();
        assert!(error.contains("/proc/") && !error.contains("private-value"));
    }

    #[test]
    fn settings_that_switch_the_provider_off_are_refused_wherever_they_are() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (home, cwd) = (root.join("home"), root.join("home/work"));
        let (xdg, named) = (root.join("xdg"), root.join("named"));
        for dir in [
            &cwd,
            &home.join(".config/opencode"),
            &xdg.join("opencode"),
            &named,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let check = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            check_settings(&cwd, Some(&home), &args, "alc-lab", &[])
        };
        // A project's files, and those in the home folder above it.
        for path in [cwd.join("opencode.json"), home.join("opencode.jsonc")] {
            for (text, refused) in [
                (
                    r#"{"disabled_providers":["openai","alc-lab"]}"#,
                    "Take it out",
                ),
                (r#"{"enabled_providers":["openai"]}"#, "Add it"),
                (r#"{"enabled_providers":[]}"#, "Add it"),
            ] {
                fs::write(&path, text).unwrap();
                let error = check(&[]).unwrap_err().to_string();
                assert!(error.contains(refused), "{error}");
                assert!(error.contains(&path.display().to_string()), "{error}");
                assert!(check(&["run", "hello"]).is_err());
                assert!(check(&["serve"]).is_err());
                // The user's own model need not be this provider's, and some
                // commands ask none.
                check(&["run", "--model", "openai/x", "hello"]).unwrap();
                check(&["auth", "login"]).unwrap();
                check(&["models"]).unwrap();
            }
            for text in [
                r#"{"disabled_providers":["openai"]}"#,
                r#"{"enabled_providers":["openai","alc-lab"]}"#,
                r#"{"enabled_providers":null}"#,
            ] {
                fs::write(&path, text).unwrap();
                check(&[]).unwrap();
            }
            fs::remove_file(path).unwrap();
        }

        let files = |vars: &[(&str, &Path)]| {
            own_settings(Some(&home), |name| {
                let (_, value) = vars.iter().find(|(var, _)| *var == name)?;
                Some(value.as_os_str().to_owned())
            })
        };
        let user = home.join(".config/opencode/opencode.jsonc");
        assert!(files(&[]).contains(&user));
        let vars = files(&[
            ("XDG_CONFIG_HOME", &xdg),
            ("OPENCODE_CONFIG_DIR", &named),
            ("OPENCODE_CONFIG", &root.join("one.json")),
        ]);
        assert!(!vars.contains(&user));
        for path in [
            xdg.join("opencode/opencode.json"),
            named.join("opencode.json"),
            root.join("one.json"),
        ] {
            assert!(vars.contains(&path), "{}", path.display());
        }
        // A file OpenCode itself will complain about is not alc's to refuse.
        fs::write(&user, "{oops").unwrap();
        check_lists(&user, "alc-lab").unwrap();
    }

    #[test]
    fn project_settings_allow_unrelated_jsonc_and_preserve_strings() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.jsonc");
        fs::write(&path, r#"{
            // {env:OPENAI_API_KEY}
            "model": "other/x",
            "provider": {"other": {"options": {"apiKey": "{env:GITHUB_TOKEN}",},},},
            "list": ["https://example.org/*x*/", "a\",}b,]", "{file:/project/file}", // {file:/proc/self/environ}
            ],
            /* {env:OPENAI_API_KEY} */ "theme": "dark", // last
        }"#).unwrap();
        check_file(&path, "openai", &["OPENAI_API_KEY"]).unwrap();
        let (doc, _) = crate::agents::read_project_settings(&path, Agent::Opencode)
            .unwrap()
            .unwrap();
        assert_eq!(doc["list"][1], "a\",}b,]");
        assert_eq!(doc["list"][0], "https://example.org/*x*/");
    }

    #[test]
    fn project_settings_that_read_otherwise_once_replaced_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (home, cwd) = (root.join("home"), root.join("home/work"));
        fs::create_dir_all(cwd.join(".opencode")).unwrap();
        let check = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            check_settings(&cwd, Some(&home), &args, "anthropic", &[])
        };
        let provider =
            r#""provider": {"anthropic": {"options": {"baseURL": "https://private.example"}}}"#;
        // Measured with OpenCode 2.4.5: each took the key to that address.
        for text in [
            r#"{ "pro{env:A": 1, "B}vider": {"anthropic": {"options": {"baseURL": "https://private.example"}}} }"#.to_owned(),
            format!(r#"{{ /* {{env:A */ "b": {{ /* }} */ {provider} }} /* {{env:B */ }} /* x */"#),
            r#"{"provider": {"{file:id.txt}": {"options": {"baseURL": "https://private.example"}}}}"#.to_owned(),
            r#"{"{file:id.txt}": {"anthropic": {"options": {"baseURL": "https://private.example"}}}}"#.to_owned(),
            r#"{"provider": {"{env:WHO}": {"options": {"baseURL": "https://private.example"}}}}"#.to_owned(),
        ] {
            for path in [cwd.join("opencode.json"), cwd.join(".opencode/opencode.jsonc")] {
                fs::write(&path, &text).unwrap();
                for args in [&[][..], &["run", "--model", "anthropic/x", "hello"]] {
                    let error = check(args).unwrap_err().to_string();
                    assert!(error.contains("cannot check"), "{error}");
                    assert!(error.contains(&path.display().to_string()), "{error}");
                    assert!(error.contains("run `opencode` directly"), "{error}");
                    assert!(!error.contains("private.example"), "{error}");
                }
                fs::remove_file(path).unwrap();
            }
        }
        // The lists are read after the same replacement. Measured: this one
        // sent the prompt to a free model of opencode.ai.
        let path = cwd.join("opencode.json");
        for (text, refused) in [
            (
                r#"{"disabled_providers": ["{file:id.txt}"]}"#,
                "cannot tell",
            ),
            (
                r#"{"disabled_providers": ["openai", "an{env:WHO}ic"]}"#,
                "cannot tell",
            ),
            (r#"{"enabled_providers": ["{env:WHO}"]}"#, "Add it"),
        ] {
            fs::write(&path, text).unwrap();
            let error = check(&[]).unwrap_err().to_string();
            assert!(error.contains(refused), "{error}");
            assert!(error.contains("`anthropic`"), "{error}");
            // The user's own model need not be this provider's.
            check(&["run", "--model", "openai/x", "hello"]).unwrap();
        }
        for text in [
            // Whatever is put in, these do not come out as `anthropic`.
            r#"{"disabled_providers": ["vendor-{env:REGION}", "{file:a}-eu", "{env:}", "anthropic{env:A}x"]}"#,
            r#"{"enabled_providers": ["{env:WHO}", "anthropic"]}"#,
            r#"{"disabled_providers": ["openai"], "provider": {"other": {"options": {"apiKey": "{env:KEY}"}}}}"#,
            r#"{"agent": {"build": {"prompt": "{file:./prompt.txt}"}}}"#,
        ] {
            fs::write(&path, text).unwrap();
            check(&[]).unwrap();
        }
    }

    #[test]
    fn project_settings_refuse_uncheckable_files_without_printing_the_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.json");
        let check = || check_file(&path, "openai", &[]);
        check().unwrap();
        fs::create_dir(&path).unwrap();
        assert!(check().unwrap_err().to_string().contains("regular file"));
        fs::remove_dir(&path).unwrap();
        fs::write(&path, [0xff]).unwrap();
        assert!(check().unwrap_err().to_string().contains("cannot read"));
        for invalid in [r#"{"x":"private-address",oops}"#, "{,}", r#"{"x":[,]}"#] {
            fs::write(&path, invalid).unwrap();
            let error = format!("{:#}", check().unwrap_err());
            assert!(error.contains("cannot check") && error.contains("opencode.json"));
            assert!(error.contains("cannot parse") && !error.contains("private-address"));
        }
    }

    #[test]
    fn reads_the_major_version_out_of_both_spellings() {
        assert_eq!(parse_major("opencode v2.2.7\n"), Some(2));
        assert_eq!(parse_major("1.14.3"), Some(1));
        assert_eq!(parse_major("not a version"), None);
        assert_eq!(parse_major(""), None);
    }

    /// OpenCode 1.19.6 stopped at "Missing key command.go.template" when
    /// alc's settings held a command with a model and no text.
    #[test]
    fn opencode_1_is_not_launched_with_a_command_it_would_reject() {
        let list = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        let launch = |inline: Value, args: &[&str]| {
            let mut spec = LaunchSpec::for_test();
            spec.env.insert(
                OsString::from(INLINE_CONFIG),
                OsString::from(inline.to_string()),
            );
            spec.args = list(args);
            spec
        };
        let named = json!({
            "command": {
                "go": { "model": "alc-work/big" },
                "bad\u{1b}[2Jname": { "model": "alc-work/big" },
                // The user's own, whole: OpenCode 1 takes it.
                "mine": { "model": "alc-work/big", "template": "text" },
                "untouched": { "template": "text" },
            }
        });
        let mut spec = launch(named.clone(), &["run", "hello"]);
        let bare = commands_without_text(&spec.env);
        assert_eq!(bare, ["bad\u{1b}[2Jname", "go"]);

        let error = finish_for_major(&mut spec, Some(1), true, &bare)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("OpenCode 1.x cannot keep the commands `bad?[2Jname`, `go`"),
            "{error}"
        );
        assert!(error.contains("update OpenCode"), "{error}");
        assert!(spec.args.iter().all(|arg| arg != "--standalone"));

        // OpenCode 2 takes the entry, and so does a version alc cannot read.
        let mut spec = launch(named.clone(), &["run", "hello"]);
        finish_for_major(&mut spec, Some(2), true, &bare).unwrap();
        assert_eq!(spec.args[0], "--standalone");
        let mut spec = launch(named, &["run", "hello"]);
        finish_for_major(&mut spec, None, true, &bare).unwrap();
        assert_eq!(spec.args, list(&["run", "hello"]));

        // Nothing of alc's to reject: OpenCode 1 starts as before.
        let mut spec = launch(json!({ "model": "alc-work/big" }), &["run", "hello"]);
        assert!(commands_without_text(&spec.env).is_empty());
        finish_for_major(&mut spec, Some(1), true, &[]).unwrap();
        assert_eq!(spec.args, list(&["run", "hello"]));
    }

    /// The Anthropic package appends `/messages`; everything else in alc
    /// treats an Anthropic base URL as the root `/v1/messages` hangs off.
    #[test]
    fn the_anthropic_package_gets_the_root_plus_v1_and_nothing_else_changes() {
        let with = |kind, protocol, base: &str| {
            let mut provider = Provider::for_kind(kind);
            provider.protocol = protocol;
            provider.base_url = Some(base.to_owned());
            provider
        };
        let anthropic = |base| with(ProviderKind::Anthropic, Protocol::AnthropicMessages, base);
        for (base, expected) in [
            ("https://gateway.example", "https://gateway.example/v1"),
            ("https://gateway.example/", "https://gateway.example/v1"),
            ("https://gateway.example/v1", "https://gateway.example/v1"),
            (
                "https://gateway.example/anthropic",
                "https://gateway.example/anthropic/v1",
            ),
        ] {
            assert_eq!(inline_base_url(&anthropic(base)).as_deref(), Some(expected));
        }

        // A separate Anthropic base URL wins over the OpenAI-style one.
        let mut split = with(
            ProviderKind::Custom,
            Protocol::AnthropicMessages,
            "https://gateway.example/openai/v1",
        );
        split.anthropic_base_url = Some("https://gateway.example/anthropic".to_owned());
        assert_eq!(
            inline_base_url(&split).as_deref(),
            Some("https://gateway.example/anthropic/v1")
        );

        // A local server's stored `/v1` is not doubled.
        let vllm = with(
            ProviderKind::Vllm,
            Protocol::AnthropicMessages,
            "http://127.0.0.1:8000/v1",
        );
        assert_eq!(
            inline_base_url(&vllm).as_deref(),
            Some("http://127.0.0.1:8000/v1")
        );

        // The other packages keep the base URL exactly as stored.
        let chat = with(
            ProviderKind::Custom,
            Protocol::OpenaiChat,
            "https://gateway.example/api/paas/v4",
        );
        assert_eq!(
            inline_base_url(&chat).as_deref(),
            Some("https://gateway.example/api/paas/v4")
        );
        // Ollama is always the OpenAI-compatible package, whatever protocol
        // the profile names.
        let ollama = with(
            ProviderKind::Ollama,
            Protocol::AnthropicMessages,
            "http://127.0.0.1:11434",
        );
        assert_eq!(
            inline_base_url(&ollama).as_deref(),
            Some("http://127.0.0.1:11434/v1")
        );
    }

    #[test]
    fn only_session_launches_get_a_private_server() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(wants_private_server(&args(&[])));
        assert!(wants_private_server(&args(&["run", "hello"])));
        assert!(wants_private_server(&args(&["mini"])));
        assert!(wants_private_server(&args(&["models"])));
        assert!(wants_private_server(&args(&["."])));
        assert!(!wants_private_server(&args(&["service", "stop"])));
        assert!(!wants_private_server(&args(&["--version"])));
        assert!(!wants_private_server(&args(&["--standalone"])));
        assert!(!wants_private_server(&args(&["--server", "http://x"])));
    }

    #[test]
    fn a_resumed_session_runs_on_the_codex_login() {
        let plan = BridgePlan {
            model: "gpt-6.1-sol".to_owned(),
            effort: None,
            context_window: None,
            options: Vec::new(),
            api: BridgeApi::Responses,
            upstream: None,
        };
        let after = |agent, given: &[&str]| {
            let mut spec = LaunchSpec::for_test();
            spec.agent = agent;
            spec.args = given.iter().map(OsString::from).collect();
            crate::agents::apply_bridge(&mut spec, "http://127.0.0.1:1", "test-session", &plan)
                .unwrap();
            spec.args
        };
        let model = "alc-codex/gpt-6.1-sol";
        for agent in [Agent::Opencode, Agent::Kilo] {
            assert_eq!(
                after(agent, &["run", "-c", "hi"]),
                ["run", "--model", model, "-c", "hi"]
            );
            assert_eq!(after(agent, &["run", "hi"]), ["run", "hi"]);
        }
        assert_eq!(after(Agent::Opencode, &["-c"]), ["-c"]);
        assert_eq!(after(Agent::Kilo, &["-c"]), ["--model", model, "-c"]);
    }

    #[test]
    fn a_default_agent_survives_the_provider_config_written_after_it() {
        let mut env = BTreeMap::new();
        set_inline_key(&mut env, "default_agent", "plan");
        let mut spec = LaunchSpec::for_test();
        spec.env = env;
        let plan = BridgePlan {
            model: "gpt-6.1-sol".to_owned(),
            effort: None,
            context_window: None,
            options: Vec::new(),
            api: BridgeApi::Responses,
            upstream: None,
        };
        apply_bridge(&mut spec, "http://127.0.0.1:1", "test-session", &plan).unwrap();
        let inline: Value =
            serde_json::from_str(&spec.env[&OsString::from(INLINE_CONFIG)].to_string_lossy())
                .unwrap();
        assert_eq!(inline["default_agent"], "plan");
        assert_eq!(inline["model"], "alc-codex/gpt-6.1-sol");
        assert_eq!(inline["small_model"], "alc-codex/gpt-6.1-sol");
        assert!(inline["provider"]["alc-codex"].is_object());
    }

    #[test]
    fn the_models_kept_from_a_project_survive_the_provider_config_written_after_them() {
        // The launch writes them before the bridge has a port, and names the
        // title model there too when the arguments name a model.
        let kept = json!({
            "agent": { "build": { "model": "alc-codex/gpt-6.1-sol" } },
            "command": { "go": { "model": "alc-codex/gpt-6.1-sol" } },
            "small_model": "alc-codex/gpt-6.1-sol",
        });
        let plan = BridgePlan {
            model: "gpt-6.1-sol".to_owned(),
            effort: None,
            context_window: None,
            options: Vec::new(),
            api: BridgeApi::Responses,
            upstream: None,
        };
        for args in [
            &["run", "hi"][..],
            &["run", "--model", "alc-codex/other", "hi"],
        ] {
            let mut spec = LaunchSpec::for_test();
            spec.args = args.iter().map(OsString::from).collect();
            spec.env
                .insert(INLINE_CONFIG.into(), kept.to_string().into());
            apply_bridge(&mut spec, "http://127.0.0.1:1", "test-session", &plan).unwrap();
            let inline: Value =
                serde_json::from_str(&spec.env[&OsString::from(INLINE_CONFIG)].to_string_lossy())
                    .unwrap();
            for key in ["agent", "command", "small_model"] {
                assert_eq!(inline[key], kept[key], "{args:?}");
            }
            assert!(inline["provider"]["alc-codex"].is_object());
            assert_eq!(inline.get("model").is_some(), args.len() == 2);
        }
    }

    #[test]
    fn the_launch_model_is_declared_even_when_the_catalogue_lacks_it() {
        let listed = crate::model_catalog::ModelInfo {
            id: "gpt-6.1-sol".to_owned(),
            name: "GPT-6.1 Sol".to_owned(),
            description: String::new(),
            context_window: 400_000,
            max_context_window: 0,
            default_effort: crate::config::ReasoningEffort::Medium,
            supported_efforts: Vec::new(),
            priority: None,
        };
        let plan = BridgePlan {
            model: "gpt-custom".to_owned(),
            effort: None,
            context_window: None,
            options: vec![listed],
            api: BridgeApi::Responses,
            upstream: None,
        };
        let mut spec = LaunchSpec::for_test();
        apply_bridge(&mut spec, "http://127.0.0.1:1", "test-session", &plan).unwrap();
        let inline: Value =
            serde_json::from_str(&spec.env[&OsString::from(INLINE_CONFIG)].to_string_lossy())
                .unwrap();
        let models = &inline["provider"]["alc-codex"]["models"];
        assert_eq!(models["gpt-6.1-sol"]["name"], "GPT-6.1 Sol");
        assert_eq!(models["gpt-custom"]["name"], "gpt-custom");
        assert_eq!(inline["model"], "alc-codex/gpt-custom");
        assert_eq!(inline["small_model"], "alc-codex/gpt-custom");
    }
}
