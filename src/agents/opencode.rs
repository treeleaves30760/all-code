use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::config::{Agent, AuthStyle, Protocol, Provider, ProviderKind, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, bridge_plan, has_model_override,
    openai_style_base_url,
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
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Responses)? {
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
        // The seven OpenAI-chat presets have no bespoke OpenCode provider id
        // of their own, so they are injected the same way as vLLM/Custom.
        ProviderKind::Vllm
        | ProviderKind::Llamacpp
        | ProviderKind::Deepseek
        | ProviderKind::Moonshot
        | ProviderKind::Zai
        | ProviderKind::Minimax
        | ProviderKind::Groq
        | ProviderKind::Xai
        | ProviderKind::Google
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
        let env_name = provider
            .api_key_env
            .as_deref()
            .unwrap_or(match provider.kind {
                ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
                ProviderKind::Openai => "OPENAI_API_KEY",
                ProviderKind::Openrouter => "OPENROUTER_API_KEY",
                _ => "ALC_PROVIDER_API_KEY",
            });
        spec.set_secret_env(env_name, key.clone());
        spec.set_secret_env("ALC_PROVIDER_API_KEY", key.clone());
    }

    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let model_reference = format!("{provider_id}/{model}");
    let mut inline = inline_document(&spec.env, config_env);
    if !has_model_override(passthrough) {
        inline["model"] = Value::String(model_reference);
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
        inline["provider"] = json!({
                &provider_id: {
                    "npm": package,
                    "name": format!("alc: {profile_name}"),
                    "options": options,
                    "models": {
                        (model): { "name": model }
                    }
                }
        });
    }

    spec.env.insert(
        OsString::from(config_env),
        OsString::from(serde_json::to_string(&inline)?),
    );
    spec.args.extend_from_slice(passthrough);
    Ok(())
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
    let models: Map<String, Value> = if plan.options.is_empty() {
        let mut fallback = Map::new();
        fallback.insert(plan.model.clone(), json!({ "name": plan.model }));
        fallback
    } else {
        plan.options
            .iter()
            .map(|model| (model.id.clone(), json!({ "name": model.name })))
            .collect()
    };

    // Merged rather than replaced: a shared session's `default_agent` was
    // written here before the bridge's port was known.
    spec.set_secret_env("ALC_BRIDGE_API_KEY", token);
    let mut inline = inline_document(&spec.env, config_env);
    if !has_model_override(&spec.args) {
        inline["model"] = Value::String(format!("alc-codex/{}", plan.model));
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
    Ok(())
}

fn custom_kind_url(provider: &Provider) -> bool {
    match (
        provider.effective_base_url(),
        provider.kind.default_base_url(),
    ) {
        (Some(actual), Some(default)) => {
            actual.trim_end_matches('/') != default.trim_end_matches('/')
        }
        (Some(_), None) => true,
        _ => false,
    }
}

/// The base URL the injected provider entry carries.
///
/// `@ai-sdk/anthropic` appends only `/messages` to its base URL. alc stores
/// the root that Claude Code and the other agents append `/v1/messages` to,
/// so the Anthropic package gets that root with `/v1` added; without it the
/// request goes to `<root>/messages`, which no Anthropic-shaped server has.
/// A root already ending in `/v1` is left alone. Every other package takes
/// the OpenAI-style base URL as stored.
pub(crate) fn inline_base_url(provider: &Provider) -> Option<String> {
    let anthropic_package = provider.protocol == Protocol::AnthropicMessages
        && !matches!(provider.kind, ProviderKind::Ollama | ProviderKind::Llamacpp);
    if !anthropic_package {
        return openai_style_base_url(provider);
    }
    let root = provider
        .effective_anthropic_base_url()?
        .trim_end_matches('/');
    Some(if root.ends_with("/v1") {
        root.to_owned()
    } else {
        format!("{root}/v1")
    })
}

const INLINE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";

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
pub(crate) fn finish_for_binary(spec: &mut LaunchSpec, program: &Path) {
    if !wants_private_server(&spec.args) {
        return;
    }
    if major_version(program).is_some_and(|major| major >= 2) {
        spec.args.insert(0, OsString::from("--standalone"));
    }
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
fn major_version(program: &Path) -> Option<u64> {
    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    parse_major(&String::from_utf8_lossy(&output.stdout))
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

    #[test]
    fn reads_the_major_version_out_of_both_spellings() {
        assert_eq!(parse_major("opencode v2.2.7\n"), Some(2));
        assert_eq!(parse_major("1.14.3"), Some(1));
        assert_eq!(parse_major("not a version"), None);
        assert_eq!(parse_major(""), None);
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
        assert!(inline["provider"]["alc-codex"].is_object());
    }
}
