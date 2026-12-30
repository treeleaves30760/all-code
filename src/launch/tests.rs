use super::*;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::PathBuf;

use super::session::needs_an_adapter_and_has_one;
use crate::config::{Config, Credentials, Protocol, ProviderKind, ReasoningEffort};
use crate::model_catalog::ModelCatalog;

fn store(config: Config, credentials: Credentials) -> Store {
    Store {
        dir: PathBuf::from("test"),
        config,
        credentials,
    }
}

#[test]
fn codex_native_uses_profile_before_passthrough() {
    let mut config = Config::default();
    config.providers.get_mut("codex").unwrap().codex_profile = Some("work".into());
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Codex,
        Some("codex"),
        &[OsString::from("exec"), OsString::from("hello")],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        spec.args,
        ["--profile", "work", "exec", "hello"]
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
    );
}

fn vllm_store(key: Option<&str>) -> Store {
    let mut config = Config::default();
    let mut vllm = Provider::for_kind(ProviderKind::Vllm);
    vllm.base_url = Some("http://127.0.0.1:8080/v1".into());
    vllm.model = "qwen3.8-27b".into();
    config.providers.insert("brandy".into(), vllm);
    let mut credentials = Credentials::default();
    if let Some(key) = key {
        credentials.api_keys.insert("brandy".into(), key.into());
    }
    store(config, credentials)
}

fn opencode_options(spec: &LaunchSpec) -> Value {
    let inline: Value = serde_json::from_str(
        spec.env[OsStr::new("OPENCODE_CONFIG_CONTENT")]
            .to_str()
            .unwrap(),
    )
    .unwrap();
    inline["provider"]["alc-brandy"]["options"].clone()
}

fn has_arg(spec: &LaunchSpec, wanted: &str) -> bool {
    spec.args.iter().any(|arg| arg.to_string_lossy() == wanted)
}

/// A vLLM profile authenticates nothing by default, but a key saved for it
/// belongs to a server started with one. Both builders used to skip it,
/// and a llama.cpp server behind a key answered every launch with 401.
#[test]
fn a_key_saved_for_a_vllm_profile_is_sent() {
    let store = vllm_store(Some("never-print-this"));
    let overrides = LaunchOverrides::default();

    let opencode = build(&store, Agent::Opencode, Some("brandy"), &[], &overrides).unwrap();
    assert_eq!(
        opencode_options(&opencode)["apiKey"],
        json!("{env:ALC_PROVIDER_API_KEY}")
    );
    assert_eq!(
        opencode.env[OsStr::new("ALC_PROVIDER_API_KEY")],
        OsString::from("never-print-this")
    );

    let codex = build(&store, Agent::Codex, Some("brandy"), &[], &overrides).unwrap();
    assert!(
        has_arg(
            &codex,
            "model_providers.alc_brandy.env_key=\"ALC_PROVIDER_API_KEY\""
        ),
        "{:?}",
        codex.args
    );
    assert_eq!(
        codex.env[OsStr::new("ALC_PROVIDER_API_KEY")],
        OsString::from("never-print-this")
    );
}

#[test]
fn a_vllm_profile_without_a_key_still_sends_none() {
    let store = vllm_store(None);
    let overrides = LaunchOverrides::default();

    let opencode = build(&store, Agent::Opencode, Some("brandy"), &[], &overrides).unwrap();
    assert!(opencode_options(&opencode).get("apiKey").is_none());

    let codex = build(&store, Agent::Codex, Some("brandy"), &[], &overrides).unwrap();
    assert!(
        !codex
            .args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("env_key")),
        "{:?}",
        codex.args
    );
    assert!(!codex.env.contains_key(OsStr::new("ALC_PROVIDER_API_KEY")));
}

/// A keyed vLLM profile is bearer auth before any builder sees it. On
/// Claude Code that has to mean the keyed settings document - the key
/// fetched through the helper - and never the `alc` placeholder token a
/// keyless endpoint is given: a server started with a key refuses the
/// placeholder, and a background session has nothing but the document.
#[test]
fn a_key_saved_for_a_vllm_profile_reaches_claude_code_through_the_helper() {
    for key in [Some("never-print-this"), None] {
        let mut store = vllm_store(key);
        store
            .config
            .providers
            .get_mut("brandy")
            .unwrap()
            .anthropic_base_url = Some("http://127.0.0.1:8080".into());
        let spec = build(
            &store,
            Agent::Claude,
            Some("brandy"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();
        let document = &plan_of(&spec).document;
        let env = document_env(&spec);
        let helper = document.get("apiKeyHelper").and_then(Value::as_str);
        if key.is_some() {
            assert!(
                helper
                    .is_some_and(|line| line.contains("claude-credential")
                        && line.contains("profile:brandy")),
                "{document}"
            );
            assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "", "the helper answers");
            assert!(
                !document.to_string().contains("never-print-this"),
                "the document never holds the key"
            );
        } else {
            assert!(helper.is_none(), "{document}");
            assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "alc");
        }
    }
}

fn llamacpp_store(key: Option<&str>) -> Store {
    let mut config = Config::default();
    let mut llamacpp = Provider::for_kind(ProviderKind::Llamacpp);
    llamacpp.base_url = Some("http://127.0.0.1:8080/v1".into());
    llamacpp.model = "qwen3.8-27b".into();
    // Nothing in the test's environment may stand in for the saved key.
    llamacpp.api_key_env = None;
    config.providers.insert("brandy".into(), llamacpp);
    let mut credentials = Credentials::default();
    if let Some(key) = key {
        credentials.api_keys.insert("brandy".into(), key.into());
    }
    store(config, credentials)
}

/// The whole Claude Code setup a llama-server needs, keyed or not: its
/// root rather than `/v1`, every alias on its one model, the capability
/// switches its chat template needs, and timeouts that outlast a long
/// prompt read.
#[test]
fn a_llama_cpp_profile_runs_claude_code_on_its_one_model() {
    for key in [Some("never-print-this"), None] {
        let spec = build(
            &llamacpp_store(key),
            Agent::Claude,
            Some("brandy"),
            &[],
            &LaunchOverrides {
                context_window: Some(262_144),
                ..LaunchOverrides::default()
            },
        )
        .unwrap();
        let document = &plan_of(&spec).document;
        let env = document_env(&spec);
        assert_eq!(env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:8080");
        for name in [
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_MODEL",
            "ANTHROPIC_DEFAULT_FABLE_MODEL",
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "ANTHROPIC_SMALL_FAST_MODEL",
        ] {
            assert_eq!(env[name], "qwen3.8-27b", "{name} with key {key:?}");
        }
        assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "262144");
        assert_eq!(env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
        if std::env::var_os("CLAUDE_CODE_MODEL_CAPABILITIES").is_none() {
            assert_eq!(
                env["CLAUDE_CODE_MODEL_CAPABILITIES"],
                "-mid_conv_system,-mid_conv_tool_change"
            );
        }
        if std::env::var_os("CLAUDE_STREAM_IDLE_TIMEOUT_MS").is_none() {
            assert_eq!(env["CLAUDE_STREAM_IDLE_TIMEOUT_MS"], "1800000");
        }
        match key {
            Some(_) => {
                assert!(
                    document["apiKeyHelper"]
                        .as_str()
                        .is_some_and(|line| line.contains("profile:brandy")),
                    "{document}"
                );
                assert!(!document.to_string().contains("never-print-this"));
            }
            None => assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "alc"),
        }
    }
}

/// Ollama renders its own templates, which take a system message
/// anywhere, so its sessions keep the request shape they always had.
#[test]
fn only_a_server_that_renders_the_models_chat_template_turns_capabilities_off() {
    use crate::agents::claude::local_server_env;
    let names = |kind| {
        local_server_env(kind, |_| false)
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    for kind in [ProviderKind::Llamacpp, ProviderKind::Vllm] {
        assert!(
            names(kind).contains(&"CLAUDE_CODE_MODEL_CAPABILITIES"),
            "{kind}"
        );
    }
    assert!(!names(ProviderKind::Ollama).contains(&"CLAUDE_CODE_MODEL_CAPABILITIES"));
    assert!(
        local_server_env(ProviderKind::Llamacpp, |name| {
            name == "CLAUDE_CODE_MODEL_CAPABILITIES"
        })
        .iter()
        .all(|(name, _)| *name != "CLAUDE_CODE_MODEL_CAPABILITIES"),
        "a value the user set is theirs"
    );
}

/// Measured with OpenCode 2.4.5: left unset, a `small_model` in the user's
/// own settings took the title request to that provider.
#[test]
fn opencode_and_kilo_keep_the_title_model_on_the_profile() {
    let inline = |store: &Store, agent, profile: &str, args: &[&str]| -> Value {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let spec = build(
            store,
            agent,
            Some(profile),
            &args,
            &LaunchOverrides::default(),
        )
        .unwrap();
        let variable = match agent {
            Agent::Kilo => "KILO_CONFIG_CONTENT",
            _ => "OPENCODE_CONFIG_CONTENT",
        };
        serde_json::from_str(spec.env[OsStr::new(variable)].to_str().unwrap()).unwrap()
    };

    // A provider alc defines has nothing smaller to offer: the launch's model.
    for agent in [Agent::Opencode, Agent::Kilo] {
        let inline = inline(&vllm_store(Some("k")), agent, "brandy", &[]);
        assert_eq!(inline["model"], json!("alc-brandy/qwen3.8-27b"));
        assert_eq!(inline["small_model"], json!("alc-brandy/qwen3.8-27b"));
    }

    // On a vendor they know, the models are declared and nothing else is:
    // OpenCode would answer an unknown one with another provider's model, and
    // Kilo would refuse it.
    for (kind, id) in [
        (ProviderKind::Anthropic, "anthropic"),
        (ProviderKind::Openai, "openai"),
        (ProviderKind::Openrouter, "openrouter"),
    ] {
        let mut config = Config::default();
        let mut vendor = Provider::for_kind(kind);
        vendor.model = "a/new-model".into();
        vendor.small_model = Some("a-small-one".into());
        vendor.api_key_env = Some("ALC_TEST_UNSET_TEAM_KEY".into());
        config.providers.insert("brandy".into(), vendor);
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("brandy".into(), "k".into());
        let store = store(config, credentials);
        for agent in [Agent::Opencode, Agent::Kilo] {
            assert_eq!(
                inline(&store, agent, "brandy", &[])["provider"],
                json!({ id: { "models": { "a/new-model": {}, "a-small-one": {} } } })
            );
            // The key is where the vendor's package looks, whatever variable
            // the profile names, and no address of the shell goes with it.
            let overrides = LaunchOverrides::default();
            let spec = build(&store, agent, Some("brandy"), &[], &overrides).unwrap();
            let vendor = id.to_uppercase();
            let key = OsString::from(format!("{vendor}_API_KEY"));
            assert_eq!(spec.env[&key], "k", "{agent}");
            assert_eq!(spec.env_remove, [format!("{vendor}_BASE_URL").as_str()]);
        }
    }

    // The profile's own small model is used, and declared so it can load.
    let mut config = Config::default();
    let mut vllm = Provider::for_kind(ProviderKind::Vllm);
    vllm.base_url = Some("http://127.0.0.1:8080/v1".into());
    vllm.model = "qwen3.8-27b".into();
    vllm.small_model = Some("qwen3.8-4b".into());
    config.providers.insert("brandy".into(), vllm);
    let named = inline(
        &store(config, Credentials::default()),
        Agent::Opencode,
        "brandy",
        &[],
    );
    assert_eq!(named["small_model"], json!("alc-brandy/qwen3.8-4b"));
    let models = &named["provider"]["alc-brandy"]["models"];
    assert_eq!(models["qwen3.8-27b"]["name"], json!("qwen3.8-27b"));
    assert_eq!(models["qwen3.8-4b"]["name"], json!("qwen3.8-4b"));

    // The user's own model: alc sets neither, so both stay the user's.
    let own = inline(
        &vllm_store(Some("k")),
        Agent::Opencode,
        "brandy",
        &["--model", "other/x"],
    );
    assert!(own.get("model").is_none());
    assert!(own.get("small_model").is_none());

    // A provider OpenCode knows, on its own address, keeps OpenCode's choice
    // of small model unless the profile names one.
    let mut credentials = Credentials::default();
    credentials.api_keys.insert("anthropic".into(), "k".into());
    let mut config = Config::default();
    let anthropic = config.providers.get_mut("anthropic").unwrap();
    anthropic.api_key_env = None;
    anthropic.small_model = None;
    let known = inline(
        &store(config.clone(), credentials.clone()),
        Agent::Opencode,
        "anthropic",
        &[],
    );
    assert!(known["model"].as_str().unwrap().starts_with("anthropic/"));
    assert!(known.get("small_model").is_none());
    config.providers.get_mut("anthropic").unwrap().small_model = Some("claude-haiku-5".into());
    let known = inline(
        &store(config, credentials),
        Agent::Opencode,
        "anthropic",
        &[],
    );
    assert_eq!(known["small_model"], json!("anthropic/claude-haiku-5"));
}

#[test]
fn opencode_reads_llama_cpp_through_chat_completions() {
    let spec = build(
        &llamacpp_store(Some("k")),
        Agent::Opencode,
        Some("brandy"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let inline: Value = serde_json::from_str(
        spec.env[OsStr::new("OPENCODE_CONFIG_CONTENT")]
            .to_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        inline["provider"]["alc-brandy"]["npm"],
        json!("@ai-sdk/openai-compatible")
    );
    assert_eq!(
        inline["provider"]["alc-brandy"]["options"]["baseURL"],
        json!("http://127.0.0.1:8080/v1")
    );
}

#[test]
fn a_llama_cpp_root_url_still_reaches_the_openai_routes() {
    let mut store = llamacpp_store(None);
    store.config.providers.get_mut("brandy").unwrap().base_url =
        Some("http://127.0.0.1:8080/".into());
    let codex = build(
        &store,
        Agent::Codex,
        Some("brandy"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert!(
        has_arg(
            &codex,
            "model_providers.alc_brandy.base_url=\"http://127.0.0.1:8080/v1\""
        ),
        "{:?}",
        codex.args
    );
    let claude = build(
        &store,
        Agent::Claude,
        Some("brandy"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        document_env(&claude)["ANTHROPIC_BASE_URL"],
        "http://127.0.0.1:8080"
    );
}

fn option_value(args: &[OsString], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg.to_string_lossy() == name)?;
    args.get(index + 1)
        .map(|value| value.to_string_lossy().into_owned())
}

fn plan_of(spec: &LaunchSpec) -> &crate::agents::claude_settings::SettingsPlan {
    spec.settings_plan.as_ref().expect("a settings plan")
}

fn document_env(spec: &LaunchSpec) -> serde_json::Map<String, Value> {
    plan_of(spec).document["env"]
        .as_object()
        .expect("an env block")
        .clone()
}

#[test]
fn codex_to_claude_lists_every_model_in_the_claude_picker() {
    let catalog = ModelCatalog::built_in();
    let overrides = LaunchOverrides {
        model: Some("gpt-5.6-terra".into()),
        reasoning_effort: Some(ReasoningEffort::Medium),
        model_options: catalog.models.clone(),
        ..LaunchOverrides::default()
    };
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Claude,
        Some("codex"),
        &[],
        &overrides,
    )
    .unwrap();

    let picker = &plan_of(&spec).document["modelPicker"];
    let ids: Vec<_> = picker["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["model"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "gpt-6.3-astra",
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.1-terra",
            "gpt-6.1-sol",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-5.6-luna",
            "gpt-6-luna"
        ]
    );
    assert_eq!(picker["replaceBuiltInOptions"], json!(true));
    assert!(
        !spec.args.iter().any(|arg| arg == "--settings"),
        "prepare puts it in"
    );
}

#[test]
fn codex_to_claude_starts_claude_on_the_configured_default() {
    let overrides = LaunchOverrides {
        model: Some("gpt-5.6-sol".into()),
        reasoning_effort: Some(ReasoningEffort::Max),
        model_options: ModelCatalog::built_in().models,
        ..LaunchOverrides::default()
    };
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Claude,
        Some("codex"),
        &[],
        &overrides,
    )
    .unwrap();

    assert_eq!(
        option_value(&spec.args, "--model").as_deref(),
        Some("gpt-5.6-sol")
    );
    assert_eq!(option_value(&spec.args, "--effort").as_deref(), Some("max"));
}

#[test]
fn explicit_claude_arguments_win_over_the_injected_defaults() {
    let overrides = LaunchOverrides {
        model: Some("gpt-5.6-sol".into()),
        reasoning_effort: Some(ReasoningEffort::Max),
        model_options: ModelCatalog::built_in().models,
        ..LaunchOverrides::default()
    };
    let passthrough = [
        "--model",
        "gpt-5.6-luna",
        "--effort",
        "low",
        "--settings",
        r#"{"theme":"dark"}"#,
    ]
    .map(OsString::from);
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Claude,
        Some("codex"),
        &passthrough,
        &overrides,
    )
    .unwrap();

    let rendered = spec
        .args
        .iter()
        .map(|value| value.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        rendered, "--model gpt-5.6-luna --effort low",
        "their flags win; their --settings is merged, not forwarded"
    );
    assert_eq!(plan_of(&spec).document["theme"], "dark");
}

#[test]
fn codex_to_claude_runs_on_a_route_and_never_pins_an_effort() {
    let overrides = LaunchOverrides {
        model: Some("gpt-5.6-sol".into()),
        reasoning_effort: Some(ReasoningEffort::Max),
        context_window: Some(272_000),
        model_options: ModelCatalog::built_in().models,
    };
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Claude,
        Some("codex"),
        &[],
        &overrides,
    )
    .unwrap();

    assert!(
        spec.bridge.is_none(),
        "Claude Code never gets an in-process adapter now"
    );
    let route = spec.codex_route().expect("a Codex route");
    assert!(crate::bridge_host::files::valid_route_id(&route.id));
    assert_eq!(route.tiers.default, "gpt-5.6-sol");
    assert_eq!(
        spec.codex_auth_file.as_deref(),
        Some(route.auth_file.as_path())
    );
    assert!(spec.is_bridged());
    assert!(
        !document_env(&spec)
            .keys()
            .any(|name| name.contains("EFFORT"))
    );
    assert!(
        spec.env
            .keys()
            .all(|name| !name.to_string_lossy().starts_with("ANTHROPIC_")),
        "nothing exported"
    );
}

#[test]
fn claude_agents_takes_alcs_defaults_after_the_subcommand() {
    let overrides = LaunchOverrides {
        model: Some("gpt-5.6-sol".into()),
        reasoning_effort: Some(ReasoningEffort::High),
        model_options: ModelCatalog::built_in().models,
        ..LaunchOverrides::default()
    };
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Claude,
        Some("codex"),
        &[OsString::from("agents")],
        &overrides,
    )
    .unwrap();

    let rendered = spec
        .args
        .iter()
        .map(|value| value.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(rendered, "agents --model gpt-5.6-sol --effort high");
    assert_eq!(plan_of(&spec).subcommand.as_deref(), Some("agents"));
}

#[test]
fn claude_aliases_map_onto_the_codex_model_tiers() {
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Claude,
        Some("codex"),
        &[],
        &LaunchOverrides {
            model: Some("gpt-5.6-terra".into()),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        },
    )
    .unwrap();

    let env = document_env(&spec);
    let value = |name: &str| env[name].as_str().unwrap().to_owned();
    assert_eq!(value("ANTHROPIC_MODEL"), "gpt-5.6-terra");
    // The picker's Default row would otherwise resolve to a Claude model
    // that the Codex adapter cannot serve.
    assert_eq!(value("ANTHROPIC_DEFAULT_MODEL"), "gpt-5.6-terra");
    // `haiku` and Claude Code's background work land on the cheapest
    // model Codex serves, which is the newest Luna, not the older one.
    assert_eq!(value("ANTHROPIC_DEFAULT_HAIKU_MODEL"), "gpt-6-luna");
    assert_eq!(value("ANTHROPIC_DEFAULT_SONNET_MODEL"), "gpt-5.6-terra");
    // `opus` and `fable` follow the catalog's most capable model, so a new
    // generation reaches the alias without another mapping to maintain.
    assert_eq!(value("ANTHROPIC_DEFAULT_OPUS_MODEL"), "gpt-6.3-astra");
    assert_eq!(value("ANTHROPIC_DEFAULT_FABLE_MODEL"), "gpt-6.3-astra");
    let route = spec.codex_route().expect("a Codex route");
    for (asked, served) in [
        ("opus", "gpt-6.3-astra"),
        ("claude-opus-5", "gpt-6.3-astra"),
        ("fable", "gpt-6.3-astra"),
        ("sonnet", "gpt-5.6-terra"),
        ("claude-sonnet-5", "gpt-5.6-terra"),
        ("haiku", "gpt-6-luna"),
        ("claude-haiku-4-5", "gpt-6-luna"),
    ] {
        assert_eq!(route.tiers.serve_as(asked), Some(served), "{asked}");
    }
    assert_eq!(route.tiers.serve_as("gpt-6-sol"), None);
    assert_eq!(route.tiers.serve_as("gpt-6.1-sol"), None);
    assert!(
        !env.contains_key("CLAUDE_CODE_SUBAGENT_MODEL"),
        "subagents follow the model chosen in the session"
    );
    assert!(
        !env.contains_key("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"),
        "gateway discovery drops non-Claude model IDs, so alc lists them itself"
    );
}

#[test]
fn codex_passthrough_effort_takes_precedence() {
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Codex,
        Some("codex"),
        &[
            OsString::from("--config"),
            OsString::from("model_reasoning_effort=\"high\""),
        ],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let occurrences = spec
        .args
        .iter()
        .filter(|value| {
            value
                .to_string_lossy()
                .starts_with("model_reasoning_effort=")
        })
        .count();
    assert_eq!(occurrences, 1);
}

/// Native Codex runs `persistent` itself (its instructions and renewed
/// deadline), so alc's only job is to hand the word over unchanged - neither
/// clamped like a bridged session nor dropped.
#[test]
fn native_codex_is_handed_persistent_unchanged() {
    let mut config = Config::default();
    let codex = config.providers.get_mut("codex").unwrap();
    codex.model = "gpt-6.3-astra".into();
    codex.reasoning_effort = Some(ReasoningEffort::Persistent);
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Codex,
        Some("codex"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert!(
        spec.args
            .iter()
            .any(|value| value == "model_reasoning_effort=\"persistent\""),
        "{:?}",
        spec.args
    );
    assert_eq!(spec.effort, Some(ReasoningEffort::Persistent));
}

#[test]
fn openrouter_claude_uses_anthropic_skin() {
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("openrouter".into(), "secret-openrouter-key".into());
    let spec = build(
        &store(Config::default(), credentials),
        Agent::Claude,
        Some("openrouter"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let env = document_env(&spec);
    assert_eq!(env["ANTHROPIC_BASE_URL"], "https://openrouter.ai/api");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "");
    let helper = plan_of(&spec).document["apiKeyHelper"].as_str().unwrap();
    assert!(
        helper.contains("claude-credential") && helper.contains("profile:openrouter"),
        "{helper}"
    );
    assert!(
        !serde_json::to_string(&plan_of(&spec).document)
            .unwrap()
            .contains("secret-openrouter-key")
    );
    assert!(
        !spec
            .env
            .values()
            .any(|value| value == "secret-openrouter-key")
    );
    // Still recorded, so a shared session can scrub it from the screen.
    assert!(
        spec.secret_values
            .iter()
            .any(|value| value == "secret-openrouter-key")
    );
}

/// Auto mode's classifier pin follows the provider: a hosted gateway gets
/// it on the profile's model, while an API key on the anthropic kind still
/// reaches Anthropic, whose server classifier and aliases stay in charge -
/// pinning `sonnet` there would send the literal id `sonnet`.
#[test]
fn only_a_non_anthropic_keyed_profile_pins_auto_modes_classifier() {
    let mut credentials = Credentials::default();
    for profile in ["openrouter", "anthropic"] {
        credentials
            .api_keys
            .insert(profile.into(), format!("secret-{profile}-key"));
    }
    let store = store(Config::default(), credentials);
    let launch = |profile: &str| {
        let spec = build(
            &store,
            Agent::Claude,
            Some(profile),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();
        assert!(
            plan_of(&spec).document.get("apiKeyHelper").is_some(),
            "{profile} is a keyed launch"
        );
        document_env(&spec)
    };

    let openrouter = launch("openrouter");
    assert_eq!(
        openrouter["ANTHROPIC_DEFAULT_SONNET_MODEL"],
        openrouter["ANTHROPIC_MODEL"]
    );
    assert_eq!(openrouter["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");

    let anthropic = launch("anthropic");
    assert!(!anthropic.contains_key("ANTHROPIC_DEFAULT_SONNET_MODEL"));
    assert!(!anthropic.contains_key("CLAUDE_CODE_AUTO_MODE_SERVER"));
}

fn ollama_claude_env(
    config: Config,
    overrides: &LaunchOverrides,
) -> serde_json::Map<String, Value> {
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Claude,
        Some("ollama"),
        &[],
        overrides,
    )
    .unwrap();
    document_env(&spec)
}

#[test]
fn ollama_claude_pins_every_alias_to_the_local_model() {
    let env = ollama_claude_env(Config::default(), &LaunchOverrides::default());
    assert_eq!(env["ANTHROPIC_BASE_URL"], "http://localhost:11434");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "ollama");
    assert_eq!(env["ANTHROPIC_API_KEY"], "");
    // Ollama serves only pulled models, so none of Claude Code's own
    // aliases may reach it as a Claude model id.
    for name in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
    ] {
        assert_eq!(env[name], "qwen3-coder", "{name}");
    }
    assert_eq!(env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1");
    assert!(!env.contains_key("CLAUDE_CODE_MAX_CONTEXT_TOKENS"));
}

#[test]
fn ollama_claude_uses_the_small_model_for_the_haiku_tier() {
    let mut config = Config::default();
    config.providers.get_mut("ollama").unwrap().small_model = Some("qwen3:4b".into());
    let env = ollama_claude_env(config, &LaunchOverrides::default());
    assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "qwen3-coder");
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "qwen3-coder");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "qwen3:4b");
    assert_eq!(env["ANTHROPIC_SMALL_FAST_MODEL"], "qwen3:4b");
}

#[test]
fn ollama_claude_passes_the_probed_context_window() {
    let overrides = LaunchOverrides {
        context_window: Some(65_536),
        ..LaunchOverrides::default()
    };
    let env = ollama_claude_env(Config::default(), &overrides);
    assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "65536");
}

/// The pins follow the kind, as they always have: an Ollama behind an
/// authenticating proxy still serves only what it has pulled.
#[test]
fn an_ollama_profile_with_a_key_keeps_its_pins_and_gets_a_helper() {
    let mut config = Config::default();
    let ollama = config.providers.get_mut("ollama").unwrap();
    ollama.auth = crate::config::AuthStyle::Bearer;
    ollama.api_key_env = None;
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("ollama".into(), "proxy-key-12345678".into());
    let spec = build(
        &store(config, credentials),
        Agent::Claude,
        Some("ollama"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let env = document_env(&spec);
    assert_eq!(env["ANTHROPIC_DEFAULT_FABLE_MODEL"], "qwen3-coder");
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "qwen3-coder");
    assert_eq!(env["CLAUDE_CODE_DISABLE_FAST_MODE"], "1");
    assert_eq!(
        env["ANTHROPIC_AUTH_TOKEN"], "",
        "the helper supplies the key, not a placeholder"
    );
    assert!(
        plan_of(&spec).document["apiKeyHelper"]
            .as_str()
            .unwrap()
            .contains("profile:ollama")
    );
}

/// A local server ignores the Authorization header and serves only what it
/// has pulled, so there is no Claude login behind it to fall back to - and
/// the pins follow the kind whatever the profile says its auth is.
#[test]
fn an_ollama_profile_never_runs_on_claude_codes_own_login() {
    let mut config = Config::default();
    let ollama = config.providers.get_mut("ollama").unwrap();
    ollama.auth = crate::config::AuthStyle::Native;
    ollama.api_key_env = None;
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Claude,
        Some("ollama"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let env = document_env(&spec);
    assert_eq!(env["ANTHROPIC_DEFAULT_FABLE_MODEL"], "qwen3-coder");
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "qwen3-coder");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "ollama");
    assert!(
        plan_of(&spec).document.get("apiKeyHelper").is_none(),
        "a local server has no credential to fetch"
    );
}

#[test]
fn hosted_anthropic_compatible_providers_keep_claudes_own_aliases() {
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("openrouter".into(), "secret".into());
    let spec = build(
        &store(Config::default(), credentials),
        Agent::Claude,
        Some("openrouter"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let env = document_env(&spec);
    for name in [
        "ANTHROPIC_DEFAULT_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_SMALL_FAST_MODEL",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "CLAUDE_CODE_DISABLE_FAST_MODE",
        "API_FORCE_IDLE_TIMEOUT",
        "API_TIMEOUT_MS",
    ] {
        assert!(!env.contains_key(name), "{name}");
    }
}

/// The default `alc claude` - Claude Code on its own login - was the one
/// launch still carried in the environment, so a session sent to the
/// background came back on Claude Code's default model instead of the one
/// it was launched with. The model, the small model and the context
/// window are alc's to keep; the login is Claude Code's to answer.
#[test]
fn claude_on_its_own_login_keeps_its_model_in_a_settings_document() {
    let mut config = Config::default();
    let anthropic = config.providers.get_mut("anthropic").unwrap();
    // No key variable to read, so an ANTHROPIC_API_KEY in the developer's
    // own shell cannot turn this into a key-based launch.
    anthropic.api_key_env = None;
    anthropic.small_model = Some("claude-haiku-4-5".to_owned());
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Claude,
        Some("anthropic"),
        &[],
        &LaunchOverrides {
            model: Some("claude-opus-5".to_owned()),
            context_window: Some(200_000),
            ..LaunchOverrides::default()
        },
    )
    .unwrap();
    let env = document_env(&spec);
    assert_eq!(env["ANTHROPIC_MODEL"], "claude-opus-5");
    assert_eq!(env["ANTHROPIC_SMALL_FAST_MODEL"], "claude-haiku-4-5");
    assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "200000");
    assert!(env.contains_key("ANTHROPIC_BASE_URL"));
    for name in [
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_USE_MANTLE",
        "CLAUDE_CODE_USE_ANTHROPIC_AWS",
        "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    ] {
        // Empty in the document, which wins over a project's settings, and
        // gone from the environment the shell handed down.
        assert_eq!(env[name], "", "{name}");
        assert!(
            spec.env_remove.iter().any(|removed| removed == name),
            "{name}"
        );
    }

    // Claude Code's own login answers, so there is no helper, and the key
    // variables are neither set nor blanked in the document: with no
    // helper behind it, an empty key is no stand-in for the login. A
    // stray one is still kept out of the process alc starts.
    assert!(plan_of(&spec).document.get("apiKeyHelper").is_none());
    for name in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
        assert!(!env.contains_key(name), "{name}");
        assert!(
            spec.env_remove.iter().any(|removed| removed == name),
            "{name}"
        );
    }
    // And nothing is exported any more; the document carries it all.
    for name in ["ANTHROPIC_MODEL", "ANTHROPIC_BASE_URL"] {
        assert!(!spec.env.contains_key(OsStr::new(name)), "{name}");
    }
}

/// Claude Code reads one `--settings`, so on its own login too a user's
/// own is merged into alc's rather than passed beside it.
#[test]
fn claude_on_its_own_login_merges_a_users_own_settings() {
    let mut config = Config::default();
    config.providers.get_mut("anthropic").unwrap().api_key_env = None;
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Claude,
        Some("anthropic"),
        &[
            OsString::from("--settings"),
            OsString::from(r#"{"theme":"dark"}"#),
        ],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert_eq!(plan_of(&spec).document["theme"], "dark");
    assert!(
        !spec.args.iter().any(|arg| arg == "--settings"),
        "{:?}",
        spec.args
    );
}

#[test]
fn session_commands_are_recognised_by_their_first_word() {
    use crate::agents::claude::runs_directly;
    for word in ["attach", "logs", "stop", "kill", "respawn", "rm", "daemon"] {
        assert_eq!(
            runs_directly(&[OsString::from(word), OsString::from("7c5d")]),
            Some("manages an existing background session"),
            "{word}"
        );
    }
    assert_eq!(runs_directly(&[OsString::from("agents")]), None);
    assert_eq!(
        runs_directly(&[OsString::from("--bg"), OsString::from("stop the build")]),
        None
    );
    assert_eq!(runs_directly(&[]), None);
}

/// `claude mcp list` or `claude --version` on the full launch path wrote a
/// route, started the hour-lived bridge and counted a session in the usage
/// ledger, for a command that never opens a model connection. Only the
/// first word decides, so a prompt that happens to start with one of
/// these words is still a prompt.
#[test]
fn commands_that_reach_no_model_run_directly() {
    use crate::agents::claude::runs_directly;
    for word in [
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
    ] {
        assert_eq!(
            runs_directly(&[OsString::from(word), OsString::from("list")]),
            Some("never reaches a model"),
            "{word}"
        );
    }
    // Agent view dispatches real work, and a prompt is a prompt.
    for first in ["agents", "-p", "--bg", "update the changelog"] {
        assert_eq!(runs_directly(&[OsString::from(first)]), None, "{first}");
    }
}

#[test]
fn codex_api_provider_uses_responses_config() {
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("openai".into(), "secret".into());
    let spec = build(
        &store(Config::default(), credentials),
        Agent::Codex,
        Some("openai"),
        &[OsString::from("--version")],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let joined = spec
        .args
        .iter()
        .map(|value| value.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains("model_providers.alc_openai.wire_api=\"responses\""));
    assert!(!joined.contains("secret"));
    assert!(spec.redacted_command().contains("<redacted>"));
}

#[test]
fn openai_reaches_claude_through_the_bridges_responses_translation() {
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("openai".into(), "secret-openai-key".into());
    let mut spec = build(
        &store(Config::default(), credentials),
        Agent::Claude,
        Some("openai"),
        &[
            "--settings".into(),
            r#"{"theme":"dark","apiKeyHelper":"other-helper","env":{"ANTHROPIC_BASE_URL":"https://elsewhere.invalid","ANTHROPIC_AUTH_TOKEN":"other-token","ANTHROPIC_API_KEY":"other-key","ALC_CLAUDE_BRIDGE_TOKEN":"other-override"}}"#.into(),
        ],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let plan = spec
        .bridge
        .as_ref()
        .expect("Claude Code on OpenAI is bridged");
    assert_eq!(plan.api, BridgeApi::Messages);
    let endpoint = plan.upstream.as_ref().unwrap();
    assert_eq!(endpoint.wire, crate::config::ApiWire::Responses);
    assert_eq!(endpoint.url, "https://api.openai.com/v1/responses");
    assert_eq!(endpoint.key.as_deref(), Some("secret-openai-key"));
    assert!(spec.codex_auth_file.is_none(), "no Codex login is read");
    assert!(!format!("{plan:?}").contains("secret-openai-key"));
    let document = &spec.settings_plan.as_ref().unwrap().document;
    assert_eq!(document["env"]["ANTHROPIC_MODEL"], "gpt-6.2-sol");
    assert_eq!(document["theme"], "dark");
    let helper = document["apiKeyHelper"].as_str().unwrap();
    assert!(helper.contains("claude-credential") && helper.contains("session"));
    assert!(!document.to_string().contains("other-"));
    assert!(!document.to_string().contains("elsewhere.invalid"));
    assert!(!document.to_string().contains("secret-openai-key"));

    let plan = plan.clone();
    agents::apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();
    let env = document_env(&spec);
    assert_eq!(env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:9");
    assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "");
    assert_eq!(env["ANTHROPIC_API_KEY"], "");
    assert_eq!(
        spec.env[OsStr::new("ALC_CLAUDE_BRIDGE_TOKEN")],
        "test-session"
    );
    assert!(!spec.env.contains_key(OsStr::new("ANTHROPIC_AUTH_TOKEN")));
    assert!(!plan_of(&spec).document.to_string().contains("test-session"));
}

#[test]
fn a_chat_only_provider_reaches_codex_and_agy_through_the_bridge() {
    let mut config = Config::default();
    config
        .providers
        .insert("groq".into(), Provider::for_kind(ProviderKind::Groq));
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("groq".into(), "secret-groq-key".into());
    let store = store(config, credentials);
    for (agent, api) in [
        (Agent::Codex, BridgeApi::Responses),
        (Agent::Agy, BridgeApi::CodeAssist),
    ] {
        let spec = build(
            &store,
            agent,
            Some("groq"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();
        let plan = spec.bridge.as_ref().unwrap();
        assert_eq!(plan.api, api, "{agent}");
        let endpoint = plan.upstream.as_ref().unwrap();
        assert_eq!(endpoint.wire, crate::config::ApiWire::Chat);
        assert_eq!(
            endpoint.url,
            "https://api.groq.com/openai/v1/chat/completions"
        );
    }
}

#[test]
fn a_bridged_provider_without_a_key_is_refused_before_launch() {
    let mut config = Config::default();
    config
        .providers
        .insert("groq".into(), Provider::for_kind(ProviderKind::Groq));
    let error = build(
        &store(config, Credentials::default()),
        Agent::Codex,
        Some("groq"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("has no API key"), "{error}");
}

#[test]
fn ollama_opencode_injects_documented_compatible_provider() {
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Opencode,
        Some("ollama"),
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    let inline = spec
        .env
        .get(OsStr::new("OPENCODE_CONFIG_CONTENT"))
        .expect("inline OpenCode provider")
        .to_string_lossy();
    assert!(inline.contains("@ai-sdk/openai-compatible"));
    assert!(inline.contains("http://localhost:11434/v1"));
    assert!(inline.contains("\"model\":\"ollama/qwen3-coder\""));
    assert!(spec.args.is_empty());
}

#[test]
fn opencode_management_subcommands_are_forwarded_without_model_flags() {
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Opencode,
        Some("ollama"),
        &[OsString::from("models"), OsString::from("ollama")],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert_eq!(spec.args, ["models", "ollama"].map(OsString::from));
}

#[test]
fn codex_to_opencode_uses_the_bridge_with_the_full_catalog() {
    let overrides = LaunchOverrides {
        model: Some("gpt-5.6-terra".into()),
        reasoning_effort: Some(ReasoningEffort::Medium),
        model_options: ModelCatalog::built_in().models,
        ..LaunchOverrides::default()
    };
    let mut spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Opencode,
        Some("codex"),
        &[],
        &overrides,
    )
    .unwrap();
    let plan = spec.bridge.clone().expect("bridge plan");
    assert_eq!(plan.api, BridgeApi::Responses);
    assert_eq!(plan.model, "gpt-5.6-terra");

    agents::apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();
    let inline = spec.env[OsStr::new("OPENCODE_CONFIG_CONTENT")]
        .to_string_lossy()
        .into_owned();
    let parsed: Value = serde_json::from_str(&inline).unwrap();
    assert_eq!(spec.env[OsStr::new("ALC_BRIDGE_API_KEY")], "test-session");
    assert_eq!(
        parsed["provider"]["alc-codex"]["options"]["apiKey"],
        "{env:ALC_BRIDGE_API_KEY}"
    );
    assert!(!inline.contains("test-session"));
    assert_eq!(parsed["model"], json!("alc-codex/gpt-5.6-terra"));
    assert_eq!(
        parsed["provider"]["alc-codex"]["npm"],
        json!("@ai-sdk/openai")
    );
    assert_eq!(
        parsed["provider"]["alc-codex"]["options"]["baseURL"],
        json!("http://127.0.0.1:9/v1")
    );
    assert!(parsed["provider"]["alc-codex"]["models"]["gpt-6.2-astra"].is_object());
}

#[test]
fn build_records_the_resolved_model_for_every_agent_that_takes_one() {
    // The remote session card names the model, and it reads it from the
    // spec rather than re-deriving what each builder already resolved.
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("openrouter".into(), "secret".into());
    let store = store(Config::default(), credentials);
    let expected = Provider::for_kind(ProviderKind::Openrouter).model;

    let mut checked = 0;
    for agent in Agent::ALL {
        if !store.config.providers["openrouter"].supports(agent) {
            continue;
        }
        let spec = build(
            &store,
            agent,
            Some("openrouter"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();
        assert_eq!(spec.model.as_deref(), Some(expected.as_str()), "{agent}");
        checked += 1;
    }
    assert!(
        checked >= 6,
        "expected most agents to support openrouter, got {checked}"
    );
}

#[test]
fn a_hosted_presets_model_reaches_every_agent_whole() {
    // Their ids carry an owner or a whole path (`moonshotai/Kimi-K3.1-Pro`,
    // `accounts/fireworks/models/...`), and an adapter that cut one at a
    // slash, or changed its case, would ask the platform for another model.
    let mut checked = 0;
    for kind in [
        ProviderKind::Mistral,
        ProviderKind::Alibaba,
        ProviderKind::Cerebras,
        ProviderKind::Together,
        ProviderKind::Fireworks,
        ProviderKind::Deepinfra,
        ProviderKind::Nvidia,
        ProviderKind::Huggingface,
        ProviderKind::Sambanova,
    ] {
        let provider = Provider {
            // Nothing in the test's environment may stand in for the saved key.
            api_key_env: None,
            ..Provider::for_kind(kind)
        };
        let mut config = Config::default();
        config.providers.insert("hosted".into(), provider.clone());
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("hosted".into(), "secret".into());
        let store = store(config, credentials);
        for agent in Agent::ALL {
            if !provider.supports(agent) {
                continue;
            }
            let spec = build(
                &store,
                agent,
                Some("hosted"),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap_or_else(|error| panic!("{kind} on {agent}: {error:#}"));
            assert_eq!(
                spec.model.as_deref(),
                Some(provider.model.as_str()),
                "{kind} on {agent}"
            );
            let all = all_of(&spec);
            assert!(all.contains(&provider.model), "{kind} on {agent}: {all}");
            checked += 1;
        }
    }
    assert!(checked > 60, "{checked}");
}

#[test]
fn build_records_the_bridge_model_for_a_codex_backed_session() {
    // A bridged launch runs on the plan's model, not the profile's.
    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Opencode,
        Some("codex"),
        &[],
        &LaunchOverrides {
            model: Some("gpt-5.6-luna".to_owned()),
            reasoning_effort: Some(ReasoningEffort::High),
            ..LaunchOverrides::default()
        },
    )
    .unwrap();

    assert_eq!(
        spec.bridge.as_ref().map(|plan| plan.model.as_str()),
        Some("gpt-5.6-luna")
    );
    assert_eq!(spec.model.as_deref(), Some("gpt-5.6-luna"));
    assert_eq!(spec.effort, Some(ReasoningEffort::High));
}

#[test]
fn build_records_the_effort_agy_runs_at_rather_than_the_profiles_ultra() {
    // agy has no `ultra` and runs at `max`; a shared session card that
    // said `ultra` would describe a session that is not happening.
    let mut config = Config::default();
    config
        .providers
        .get_mut("antigravity")
        .unwrap()
        .reasoning_effort = Some(ReasoningEffort::Ultra);
    let spec = build(
        &store(config, Credentials::default()),
        Agent::Agy,
        None,
        &[],
        &LaunchOverrides::default(),
    )
    .unwrap();
    assert_eq!(spec.effort, Some(ReasoningEffort::Max));

    let spec = build(
        &store(Config::default(), Credentials::default()),
        Agent::Agy,
        None,
        &[],
        &LaunchOverrides {
            reasoning_effort: Some(ReasoningEffort::Ultra),
            ..LaunchOverrides::default()
        },
    )
    .unwrap();
    assert_eq!(spec.effort, Some(ReasoningEffort::Max));
}

#[test]
fn the_matrix_and_the_builders_agree() {
    // Every combination the matrix approves must build, and every one it
    // rejects must fail to build, for providers with credentials in place.
    let mut config = Config::default();
    if let Some(vllm) = config.providers.get_mut("vllm") {
        vllm.enabled = true;
        vllm.model = "test-model".into();
    }
    let mut llamacpp = Provider::for_kind(ProviderKind::Llamacpp);
    llamacpp.model = "test-model".into();
    config.providers.insert("llamacpp".into(), llamacpp.clone());
    llamacpp.protocol = Protocol::OpenaiChat;
    config.providers.insert("llamacpp-chat".into(), llamacpp);
    for kind in [
        ProviderKind::Deepseek,
        ProviderKind::Moonshot,
        ProviderKind::Zai,
        ProviderKind::Minimax,
        ProviderKind::Groq,
        ProviderKind::Xai,
        ProviderKind::Google,
        ProviderKind::Mistral,
        ProviderKind::Alibaba,
        ProviderKind::Cerebras,
        ProviderKind::Together,
        ProviderKind::Fireworks,
        ProviderKind::Deepinfra,
        ProviderKind::Nvidia,
        ProviderKind::Huggingface,
        ProviderKind::Sambanova,
    ] {
        config
            .providers
            .insert(kind.as_str().to_owned(), Provider::for_kind(kind));
    }
    let mut fake_native = Provider::for_kind(ProviderKind::Custom);
    fake_native.base_url = Some("https://example.test/v1".into());
    fake_native.model = "m".into();
    fake_native.protocol = Protocol::CodexNative;
    config.providers.insert("fake-native".into(), fake_native);

    let mut credentials = Credentials::default();
    for name in config.providers.keys() {
        credentials.api_keys.insert(name.clone(), "k".into());
    }
    let store = store(config, credentials);

    for (name, provider) in &store.config.providers {
        for agent in Agent::ALL {
            let supported = provider.supports(agent);
            let built = build(&store, agent, Some(name), &[], &LaunchOverrides::default()).is_ok();
            assert_eq!(
                supported, built,
                "matrix vs builder disagree for {name} × {agent}"
            );
        }
    }
}

/// Everything a launch hands to the agent, or to the bridge that stands in
/// for the provider: `LaunchSpec`'s own `Debug` leaves it out.
fn all_of(spec: &LaunchSpec) -> String {
    let files = spec.file_setup.iter().map(|file| match file {
        FileSetup::GrokConfig { model, .. } => format!("{model:?}"),
        FileSetup::UpsertJson { value, .. } => value.to_string(),
        FileSetup::WriteTemp { contents, .. } => contents.clone(),
    });
    let upstream = spec.bridge.as_ref().and_then(|plan| plan.upstream.as_ref());
    format!(
        "{:?} {:?} {:?} {:?} {:?}",
        spec.args,
        spec.env,
        spec.settings_plan.as_ref().map(|plan| &plan.document),
        files.collect::<Vec<_>>(),
        upstream.map(|endpoint| &endpoint.url),
    )
}

/// A company gateway goes into `anthropic_base_url`, and the profile's key is
/// then the gateway's. No agent may send it, or the conversation, to the
/// vendor instead.
#[test]
fn a_gateway_for_the_anthropic_profile_is_the_only_address_an_agent_gets() {
    for key in [Some("gateway-key"), None] {
        let mut config = Config::default();
        let anthropic = config.providers.get_mut("anthropic").unwrap();
        anthropic.anthropic_base_url = Some("https://gateway.example/anthropic".into());
        // Nothing in the test's environment may stand in for the saved key.
        anthropic.api_key_env = None;
        let mut credentials = Credentials::default();
        if let Some(key) = key {
            credentials
                .api_keys
                .insert("anthropic".into(), key.to_owned());
        }
        let store = store(config, credentials);
        let mut launched = 0;
        for agent in Agent::ALL {
            if !store.config.providers["anthropic"].supports(agent) {
                continue;
            }
            let built = build(
                &store,
                agent,
                Some("anthropic"),
                &[],
                &LaunchOverrides::default(),
            );
            let spec = match (built, key) {
                (Ok(spec), _) => all_of(&spec),
                // Asking for the gateway's key is an answer, too.
                (Err(error), None) => {
                    let error = format!("{error:#}");
                    assert!(error.contains("alc config key"), "{agent}: {error}");
                    continue;
                }
                (Err(error), Some(_)) => panic!("{agent}: {error:#}"),
            };
            assert!(
                spec.contains("gateway.example/anthropic"),
                "{agent} (key: {key:?}): {spec}"
            );
            assert!(
                !spec.contains("api.anthropic.com"),
                "{agent} (key: {key:?}): {spec}"
            );
            launched += 1;
        }
        assert!(launched > 0);
    }
}

/// agy's Google login is agy's alone: every other agent is refused
/// before anything is resolved, with the way to reach agy instead, and
/// no bridge is planned for it.
#[test]
fn no_agent_but_agy_launches_on_the_antigravity_login() {
    let store = store(Config::default(), Credentials::default());
    for agent in Agent::ALL.into_iter().filter(|agent| *agent != Agent::Agy) {
        let error = match build(
            &store,
            agent,
            Some("antigravity"),
            &[],
            &LaunchOverrides::default(),
        ) {
            Ok(_) => panic!("{agent} launched on agy's login"),
            Err(error) => format!("{error:#}"),
        };
        assert!(
            error.contains("only the Antigravity CLI may use"),
            "{agent}: {error}"
        );
        assert!(error.contains("alc agy"), "{agent}: {error}");
    }
    let claude = build(
        &store,
        Agent::Claude,
        Some("antigravity"),
        &[],
        &LaunchOverrides::default(),
    )
    .err()
    .unwrap()
    .to_string();
    assert!(claude.contains("alc claude --with-agy"), "{claude}");
    assert!(
        bridge_plan(
            &Provider::for_kind(ProviderKind::Antigravity),
            &LaunchOverrides::default(),
            BridgeApi::Chat
        )
        .unwrap()
        .is_none()
    );
    let mut native = LaunchSpec::for_test();
    native.provider_kind = ProviderKind::Antigravity;
    native.agent = Agent::Agy;
    assert!(needs_an_adapter_and_has_one(&native).is_ok());
}

#[test]
fn a_missing_codex_login_names_the_home_to_sign_in_to() {
    let temp = tempfile::tempdir().unwrap();
    let message =
        |file: &str| super::process::codex_login_missing(&temp.path().join(file)).to_string();
    let pinned = message("auth.json");
    assert!(
        pinned.ends_with(&format!(
            "run `codex login` with CODEX_HOME set to {} and retry",
            temp.path().display()
        )),
        "{pinned}"
    );
    // CODEX_HOME cannot name another file.
    assert!(message("other.json").ends_with("run `codex login` and retry"));
}

/// The same for every vendor alc knows. An agent with an entry of its own for
/// a vendor, or a preset's second address, must not take the gateway's key to
/// that vendor.
#[test]
fn a_profile_moved_from_another_region_leaves_that_region_too() {
    // Model Studio's Beijing region, set as the documentation says, then
    // `--base-url` alone to a gateway.
    let provider = Provider {
        base_url: Some("https://gateway.example/v1".into()),
        anthropic_base_url: Some("https://dashscope.aliyuncs.com/apps/anthropic".into()),
        // Nothing in the test's environment may stand in for the saved key.
        api_key_env: None,
        ..Provider::for_kind(ProviderKind::Alibaba)
    };
    let mut config = Config::default();
    config.providers.insert("moved".into(), provider.clone());
    let mut credentials = Credentials::default();
    credentials
        .api_keys
        .insert("moved".into(), "gateway-key".into());
    let store = store(config, credentials);
    let mut built = 0;
    for agent in Agent::ALL {
        if !provider.supports(agent) || agent == Agent::Gemini {
            continue;
        }
        let spec = build(
            &store,
            agent,
            Some("moved"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap_or_else(|error| panic!("{agent}: {error:#}"));
        let all = all_of(&spec).to_lowercase();
        assert!(all.contains("gateway.example"), "{agent}: {all}");
        assert!(!all.contains("aliyuncs.com"), "{agent}: {all}");
        built += 1;
    }
    assert!(built > 5, "{built}");
}

#[test]
fn a_moved_profile_goes_nowhere_but_its_new_address() {
    const GATEWAY: &str = "https://gateway.example/v1";
    for kind in ProviderKind::ALL {
        let Some(vendor) = kind.default_base_url() else {
            continue;
        };
        let vendor = reqwest::Url::parse(vendor).unwrap();
        let preset = Provider::for_kind(kind);
        // `alc config upsert <name> --base-url`, then the preset's second
        // address in other spellings.
        let mut moves = vec![Provider {
            base_url: Some(GATEWAY.into()),
            ..preset.clone()
        }];
        if let Some(second) = kind.default_anthropic_base_url() {
            let host = vendor.host_str().unwrap();
            for spelling in [
                format!("{second}/v1/"),
                second.replace(host, &format!("{host}:443")),
                second.replace(host, &host.to_uppercase()),
            ] {
                assert_ne!(spelling, second);
                moves.push(Provider {
                    base_url: Some(GATEWAY.into()),
                    anthropic_base_url: Some(spelling),
                    ..preset.clone()
                });
            }
        }
        // Only the Anthropic API, at the gateway. The local servers' own
        // entries use the main address on every protocol.
        if !kind.is_local_server() {
            moves.push(Provider {
                protocol: Protocol::AnthropicMessages,
                anthropic_base_url: Some(GATEWAY.into()),
                ..preset.clone()
            });
        }
        for mut provider in moves {
            provider.model = "m".into();
            // Nothing in the test's environment may stand in for the saved key.
            provider.api_key_env = None;
            let mut config = Config::default();
            config.providers.insert("moved".into(), provider.clone());
            let mut credentials = Credentials::default();
            credentials
                .api_keys
                .insert("moved".into(), "gateway-key".into());
            let store = store(config, credentials);
            for agent in Agent::ALL {
                // Gemini CLI has its own check of the address, and tests for it.
                if !provider.supports(agent) || agent == Agent::Gemini {
                    continue;
                }
                let at = format!(
                    "{kind} on {agent} ({:?}, {:?}, {})",
                    provider.base_url,
                    provider.anthropic_base_url,
                    provider.protocol.as_str()
                );
                let spec = build(
                    &store,
                    agent,
                    Some("moved"),
                    &[],
                    &LaunchOverrides::default(),
                )
                .unwrap_or_else(|error| panic!("{at}: {error:#}"));
                let all = all_of(&spec);
                assert!(all.contains("gateway.example"), "{at}: {all}");
                assert!(
                    !all.to_lowercase().contains(vendor.host_str().unwrap()),
                    "{at}: {all}"
                );
            }
        }
    }
}
