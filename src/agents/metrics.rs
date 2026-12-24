//! Endpoint-only observation plans for launches that do not use alc's bridge.
//!
//! Planning does not start a listener, write a config, or retain a credential.
//! Applying a plan changes only the endpoint seam the builder actually used;
//! the agent keeps its SDK, protocol, models, arguments and authentication.

use std::env;
use std::ffi::{OsStr, OsString};
use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agents::{claude_settings, kilo, opencode, openhands, vibe};
use crate::config::{Agent, AuthStyle, Provider, ProviderKind, Store};
use crate::launch::{
    LaunchSpec, anthropic_shaped, openai_style_base_url, split_chat_url, toml_string,
};
use crate::usage::forward::{key_digest, sanitized_endpoint};

/// A credential-free recipe carried with a launch, including shared launches.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardPlan {
    pub upstream: String,
    pub key_digests: Vec<String>,
    pub patch: EndpointPatch,
    /// Claude's settings survive supervisor restarts, so its listener must too.
    pub durable: bool,
    /// A limitation to report without claiming coverage of another transport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_reason: Option<String>,
}

/// The original endpoint and its exact location, never a whole document that
/// could contain a key. These variants are not protocol adapters.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndpointPatch {
    ClaudeSettings {
        pointer: String,
        original: String,
    },
    CodexConfig {
        /// The builder's original index, retained as wire metadata. Applying
        /// resolves the exact pair again because shared-launch flags move it.
        argument: usize,
        original: String,
    },
    Environment {
        name: String,
        original: Option<String>,
    },
    OpenCodeConfig {
        pointer: String,
        original: Option<String>,
    },
    GooseChat {
        host: String,
        base_path: String,
    },
    KimiConfig {
        file: usize,
        path: PathBuf,
        fields: Vec<String>,
        original: String,
    },
    /// The address of the one provider in `VIBE_PROVIDERS`.
    VibeProvider {
        original: String,
    },
}

// An ephemeral upstream may have a private query parameter. The wire recipe
// needs the original URL, but neither its Debug output nor its ledger identity
// should reveal it (including copies embedded in an endpoint patch).
impl std::fmt::Debug for ForwardPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardPlan")
            .field("upstream", &debug_endpoint(&self.upstream))
            .field("key_digests", &self.key_digests)
            .field("patch", &self.patch)
            .field("durable", &self.durable)
            .field("coverage_reason", &self.coverage_reason)
            .finish()
    }
}

impl std::fmt::Debug for EndpointPatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ClaudeSettings { pointer, original } => f
                .debug_struct("ClaudeSettings")
                .field("pointer", pointer)
                .field("original", &debug_endpoint(original))
                .finish(),
            Self::CodexConfig { argument, .. } => f
                .debug_struct("CodexConfig")
                .field("argument", argument)
                .field("original", &"<endpoint assignment>")
                .finish(),
            Self::Environment { name, original } => f
                .debug_struct("Environment")
                .field("name", name)
                .field("original", &original.as_deref().map(debug_endpoint))
                .finish(),
            Self::OpenCodeConfig { pointer, original } => f
                .debug_struct("OpenCodeConfig")
                .field("pointer", pointer)
                .field("original", &original.as_deref().map(debug_endpoint))
                .finish(),
            Self::GooseChat { .. } => f.debug_struct("GooseChat").finish_non_exhaustive(),
            Self::KimiConfig {
                file,
                path,
                fields,
                original,
            } => f
                .debug_struct("KimiConfig")
                .field("file", file)
                .field("path", path)
                .field("fields", fields)
                .field("original", &debug_endpoint(original))
                .finish(),
            Self::VibeProvider { original } => f
                .debug_struct("VibeProvider")
                .field("original", &debug_endpoint(original))
                .finish(),
        }
    }
}

fn debug_endpoint(raw: &str) -> String {
    sanitized_endpoint(raw).unwrap_or_else(|_| "<endpoint>".to_owned())
}

/// Resolve an explicitly requested metrics launch, or explain why its native
/// endpoint/authentication cannot be observed without changing its behavior.
/// The caller skips this for bridges, whose requests are already observed.
pub fn plan(spec: &LaunchSpec, store: &Store) -> Result<ForwardPlan> {
    if spec.is_bridged() {
        bail!("--metrics: this launch is already observed by alc's native bridge");
    }
    let provider = store
        .config
        .providers
        .get(&spec.provider_name)
        .context("--metrics: the launch's provider profile is no longer available")?;
    if provider.kind != spec.provider_kind {
        bail!("--metrics: the provider changed after the launch was built");
    }
    if provider.auth == AuthStyle::Native {
        bail!(
            "--metrics is unavailable for native OAuth/login authentication; the agent's login is left untouched"
        );
    }
    let result = match spec.agent {
        Agent::Claude => claude_plan(spec, store, provider)?,
        Agent::Codex => codex_plan(spec, provider)?,
        Agent::Opencode | Agent::Kilo => opencode_plan(spec, provider)?,
        Agent::Copilot => copilot_plan(spec, provider)?,
        Agent::Qwen => qwen_plan(spec, provider)?,
        Agent::Goose => goose_plan(spec, provider)?,
        Agent::Kimi => kimi_plan(spec, provider)?,
        Agent::Openhands => openhands_plan(spec, provider)?,
        Agent::Vibe => vibe_plan(spec, provider)?,
        Agent::Pi => bail!(
            "--metrics is unavailable for direct Pi launches: its endpoint lives in a persistent shared models.json; alc will not leave an ephemeral metrics endpoint there"
        ),
        Agent::Agy => {
            bail!("--metrics is unavailable for the Antigravity CLI, which runs on its own login")
        }
        Agent::Aider => {
            // Aider's endpoint is in its arguments and in a settings file,
            // and `EndpointPatch` (serialized on the wire) has no variant
            // for either.
            bail!("--metrics is unavailable for Aider yet")
        }
        Agent::Crush => bail!("--metrics is unavailable for Crush yet"),
        Agent::Cline => bail!("--metrics is unavailable for Cline CLI yet"),
        Agent::Hermes => bail!("--metrics is unavailable for Hermes Agent yet"),
        Agent::Grok => bail!("--metrics is unavailable for Grok Build yet"),
        Agent::Junie => bail!("--metrics is unavailable for Junie CLI yet"),
        Agent::Gemini => {
            // Gemini CLI with a custom `GOOGLE_GEMINI_BASE_URL` derives the
            // `gateway` auth type unless the user's own settings select
            // API-key auth, so alc cannot redirect it to a loopback observer.
            bail!("--metrics is unavailable for Gemini CLI yet")
        }
    };
    validate_endpoint(&result.upstream, result.durable)?;
    Ok(result)
}

/// Replace only a previously matched endpoint with the loopback capability
/// route. In particular, this never adds `/v1`, rewrites a helper, changes an
/// auth type, or disables Responses WebSockets to make metrics possible.
pub fn apply(spec: &mut LaunchSpec, base_url: &str, plan: &ForwardPlan) -> Result<()> {
    if spec.is_bridged() {
        bail!("--metrics: refusing to patch an already observed bridge launch");
    }
    validate_endpoint(base_url, true)?;
    let url = Url::parse(base_url).context("--metrics: invalid local observation endpoint")?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        bail!("--metrics: the observation endpoint must be on loopback");
    }
    let base_url = base_url.trim_end_matches('/');
    match &plan.patch {
        EndpointPatch::ClaudeSettings { pointer, original } => {
            if spec.agent != Agent::Claude || pointer != "/env/ANTHROPIC_BASE_URL" {
                bail!("--metrics: the Claude endpoint patch does not match this launch");
            }
            let settings = spec
                .settings_plan
                .as_mut()
                .context("--metrics: Claude's settings plan is no longer available")?;
            let endpoint = settings
                .document
                .pointer_mut(pointer)
                .context("--metrics: Claude's endpoint is no longer available")?;
            if endpoint.as_str() != Some(original) {
                bail!("--metrics: Claude's endpoint changed after planning");
            }
            *endpoint = Value::String(base_url.to_owned());
        }
        EndpointPatch::CodexConfig { original, .. } => {
            let id = codex_id(&spec.provider_name);
            let field = format!("model_providers.{id}.base_url");
            if spec.agent != Agent::Codex
                || original != &format!("{field}={}", toml_string(&plan.upstream))
            {
                bail!("--metrics: the Codex endpoint patch does not match this launch");
            }
            // Shared launch permissions prepend arguments after planning. The
            // serialized index describes the builder's original argv, not the
            // current one: resolve the exact generated pair again, rejecting
            // changed/competing endpoint assignments rather than guessing.
            let argument = resolve_codex_endpoint(&spec.args, &id, original)?;
            spec.args[argument] = OsString::from(format!("{field}={}", toml_string(base_url)));
        }
        EndpointPatch::Environment { name, original } => {
            let allowed = match spec.agent {
                Agent::Copilot => name == "COPILOT_PROVIDER_BASE_URL",
                Agent::Qwen => matches!(name.as_str(), "ANTHROPIC_BASE_URL" | "OPENAI_BASE_URL"),
                Agent::Goose => name == "ANTHROPIC_HOST",
                Agent::Kimi => name == "KIMI_MODEL_BASE_URL",
                Agent::Openhands => name == "LLM_BASE_URL",
                _ => false,
            };
            if !allowed || (original.is_none() && spec.agent != Agent::Goose) {
                bail!("--metrics: the environment endpoint patch does not match this launch");
            }
            if env_text(spec, name)? != original.as_deref() {
                bail!("--metrics: the launch endpoint changed after planning");
            }
            spec.env
                .insert(OsString::from(name), OsString::from(base_url));
        }
        EndpointPatch::OpenCodeConfig { pointer, original } => {
            let expected = opencode_pointer(&opencode_id(spec.provider_kind, &spec.provider_name));
            let Some((product, variable)) = opencode_seam(spec.agent) else {
                bail!("--metrics: the inline config patch does not match this launch");
            };
            if pointer != &expected {
                bail!("--metrics: the {product} endpoint patch does not match this launch");
            }
            let mut inline = opencode_document(spec)?;
            if json_endpoint(&inline, pointer)? != original.as_deref() {
                bail!("--metrics: {product}'s endpoint changed after planning");
            }
            insert_json_endpoint(&mut inline, pointer, base_url)?;
            let contents = serde_json::to_string(&inline).with_context(|| {
                format!("--metrics: failed to encode {product}'s endpoint patch")
            })?;
            spec.env
                .insert(OsString::from(variable), OsString::from(contents));
        }
        EndpointPatch::GooseChat { host, base_path } => {
            if spec.agent != Agent::Goose
                || env_text(spec, "OPENAI_HOST")? != Some(host)
                || env_text(spec, "OPENAI_BASE_PATH")? != Some(base_path)
            {
                bail!("--metrics: Goose's split endpoint changed after planning");
            }
            // Goose concatenates HOST + '/' + BASE_PATH. The forwarder joins
            // this request suffix onto the original *base*, not a full chat URL.
            let origin = url.origin().ascii_serialization();
            let route = url.path().trim_matches('/');
            let path = if route.is_empty() {
                "chat/completions".to_owned()
            } else {
                format!("{route}/chat/completions")
            };
            spec.env
                .insert(OsString::from("OPENAI_HOST"), OsString::from(origin));
            spec.env
                .insert(OsString::from("OPENAI_BASE_PATH"), OsString::from(path));
        }
        EndpointPatch::VibeProvider { original } => {
            if spec.agent != Agent::Vibe {
                bail!("--metrics: the Mistral Vibe endpoint patch does not match this launch");
            }
            let mut providers = vibe_providers(spec)?;
            let endpoint = vibe_endpoint(&mut providers)?;
            if endpoint.as_str() != Some(original) {
                bail!("--metrics: Mistral Vibe's endpoint changed after planning");
            }
            *endpoint = Value::String(base_url.to_owned());
            spec.env.insert(
                OsString::from(vibe::PROVIDERS),
                OsString::from(providers.to_string()),
            );
        }
        EndpointPatch::KimiConfig { .. } => {
            // Kept on `EndpointPatch` for wire compatibility with older
            // clients sending `WireSpec.forward`, but Kimi Code CLI 2.x is
            // configured through `KIMI_MODEL_*` environment variables rather
            // than a temporary TOML config file.
            bail!(
                "--metrics: Kimi temporary config patches are no longer supported; Kimi Code CLI uses KIMI_MODEL_* environment variables"
            );
        }
    }
    Ok(())
}

fn claude_plan(spec: &LaunchSpec, store: &Store, provider: &Provider) -> Result<ForwardPlan> {
    let settings = spec
        .settings_plan
        .as_ref()
        .context("--metrics is unavailable: Claude has no provider settings plan")?;
    let alc = crate::runtime::planned_exe(&store.dir)
        .context("--metrics: cannot plan alc's pinned credential helper")?;
    let dir = std::path::absolute(&store.dir)
        .context("--metrics: cannot resolve the credential helper's config directory")?;
    let expected_helper = claude_settings::helper_command(
        claude_settings::Shell::HOST,
        &alc,
        &dir,
        &format!("profile:{}", spec.provider_name),
    )?;
    if settings
        .document
        .get("apiKeyHelper")
        .and_then(Value::as_str)
        != Some(&expected_helper)
    {
        bail!(
            "--metrics is unavailable: Claude uses its own login, a keyless endpoint, or an overridden apiKeyHelper; alc only observes its own keyed provider helper"
        );
    }
    for name in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
        if provider.api_key_env.as_deref() == Some(name)
            && env::var(name).is_ok_and(|value| !value.is_empty())
        {
            bail!(
                "--metrics requires Claude to use its sealed apiKeyHelper credential; save this profile's key with `alc config key`, unset its exported Claude authentication variable, and relaunch"
            );
        }
    }
    for name in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        if settings
            .document
            .get("env")
            .and_then(|env| env.get(name))
            .is_some_and(|value| value.as_str() != Some(""))
        {
            bail!(
                "--metrics is unavailable: Claude's provider authentication or cloud-provider settings were overridden"
            );
        }
    }
    let base = provider
        .effective_anthropic_base_url()
        .context("--metrics: the provider has no Anthropic endpoint")?
        .trim_end_matches('/');
    let expected = if provider.kind == ProviderKind::Openrouter && base.ends_with("/api/v1") {
        base.trim_end_matches("/v1")
    } else {
        base
    };
    let pointer = "/env/ANTHROPIC_BASE_URL";
    let original = json_endpoint(&settings.document, pointer)?
        .context("--metrics: Claude's provider endpoint is missing")?;
    if original != expected {
        bail!("--metrics is unavailable: Claude's provider endpoint was overridden");
    }
    let key = store
        .credentials
        .key_for(&spec.provider_name, provider)
        .context("--metrics is unavailable: Claude's provider helper has no known API key")?;
    Ok(ForwardPlan {
        upstream: original.to_owned(),
        key_digests: vec![key_digest(&key)],
        patch: EndpointPatch::ClaudeSettings {
            pointer: pointer.to_owned(),
            original: original.to_owned(),
        },
        durable: true,
        coverage_reason: None,
    })
}

fn codex_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    if matches!(provider.kind, ProviderKind::Codex | ProviderKind::Ollama) {
        bail!(
            "--metrics is unavailable for Codex's native login or native Ollama integration; alc will not change its provider or transport"
        );
    }
    reject_options(
        spec,
        &["--oss", "--local-provider", "--profile", "-p"],
        "Codex selects a native/local provider or a custom profile",
    )?;
    let upstream = openai_style_base_url(provider)
        .context("--metrics: the provider has no Responses endpoint")?;
    let id = codex_id(&spec.provider_name);
    let endpoint = format!("model_providers.{id}.base_url={}", toml_string(&upstream));
    let mut generated = vec![
        format!("model_provider={}", toml_string(&id)),
        format!(
            "model_providers.{id}.name={}",
            toml_string(&format!("alc: {}", spec.provider_name))
        ),
        endpoint.clone(),
        format!("model_providers.{id}.wire_api={}", toml_string("responses")),
        format!("model_providers.{id}.requires_openai_auth=false"),
    ];
    if env_text(spec, "ALC_PROVIDER_API_KEY")?.is_some() {
        generated.push(format!(
            "model_providers.{id}.env_key={}",
            toml_string("ALC_PROVIDER_API_KEY")
        ));
    }
    let mut endpoint_argument = None;
    let mut websocket_disabled = false;
    for (index, assignment) in codex_configs(&spec.args)? {
        let parsed = toml::from_str::<toml::Table>(assignment).ok();
        let reserved = parsed
            .as_ref()
            .map(|table| {
                table.contains_key("model_provider") || table.contains_key("model_providers")
            })
            // A bare TOML string is supported by Codex. Never use a failed
            // parse to overlook a quoted/dotted provider override.
            .unwrap_or_else(|| assignment.contains("model_provider"));
        // Changing base_url changes the WebSocket target too, and the HTTP
        // forwarder cannot tunnel an Upgrade. Require the user's existing
        // typed false override; never force-disable WebSockets or inspect the
        // agent's private config to guess its inherited transport selection.
        // Parsing the key separately admits quoted TOML keys, but not a whole
        // provider-table assignment that could replace unrelated fields.
        let websocket = assignment
            .split_once('=')
            .and_then(|(key, _)| toml::from_str::<toml::Table>(&format!("{key}=false")).ok())
            .is_some_and(|table| codex_websocket_value(&table, &id) == Some(false));
        if websocket {
            if parsed
                .as_ref()
                .and_then(|table| codex_websocket_value(table, &id))
                != Some(false)
            {
                bail!(
                    "--metrics is unavailable for Codex's enabled or unknown Responses WebSocket transport; use an existing --config model_providers.{id}.supports_websockets=false override for HTTP-only observation, or omit --metrics; alc leaves transport settings unchanged"
                );
            }
            websocket_disabled = true;
        }
        if reserved && !websocket && !generated.iter().any(|expected| expected == assignment) {
            bail!(
                "--metrics is unavailable: Codex's model_provider or provider endpoint/authentication was overridden"
            );
        }
        if assignment == endpoint
            && (endpoint_argument.replace(index).is_some()
                || index == 0
                || spec.args.get(index - 1).map(OsString::as_os_str)
                    != Some(OsStr::new("--config")))
        {
            bail!(
                "--metrics is unavailable: Codex's provider endpoint has a user override or duplicate argument"
            );
        }
    }
    let argument = endpoint_argument
        .context("--metrics is unavailable: Codex has no exact alc-generated endpoint argument")?;
    if !websocket_disabled {
        bail!(
            "--metrics is unavailable for Codex unless its HTTP-only transport is explicitly selected with --config model_providers.{id}.supports_websockets=false; inherited/default Responses WebSocket behavior cannot be preserved by the HTTP observer; alc will not change transport settings"
        );
    }
    Ok(ForwardPlan {
        upstream,
        key_digests: env_digests(spec, "ALC_PROVIDER_API_KEY", provider.auth == AuthStyle::None)?,
        patch: EndpointPatch::CodexConfig { argument, original: endpoint },
        durable: false,
        coverage_reason: Some("Only HTTP requests are observed; the user's explicit supports_websockets=false setting is preserved. Responses WebSocket launches are unsupported.".to_owned()),
    })
}

fn opencode_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    let (product, _) = opencode_seam(spec.agent)
        .context("--metrics is unavailable: this agent has no inline JSON config")?;
    reject_options(
        spec,
        &["--provider", "--config", "--config-file"],
        &format!("{product} selects a custom provider/config outside alc's inline endpoint"),
    )?;
    let inline = opencode_document(spec)?;
    let id = opencode_id(provider.kind, &spec.provider_name);
    let prefix = format!("{id}/");
    let models = option_values(&spec.args, &["--model", "-m"])?;
    if models.is_empty() {
        if !inline
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| model.starts_with(&prefix) && model.len() > prefix.len())
        {
            bail!(
                "--metrics is unavailable: {product}'s selected model does not use alc's provider"
            );
        }
    } else if models.iter().any(|model| {
        !model
            .to_str()
            .is_some_and(|model| model.starts_with(&prefix) && model.len() > prefix.len())
    }) {
        bail!("--metrics is unavailable: {product}'s model argument selects a different provider");
    }
    // Measured with OpenCode 2.4.5 and Kilo 7.11.3: a resumed session ran on
    // the provider it was made with, and on alc's once `--model` named it.
    let resumed = (models.is_empty()
        && has_option(&spec.args, &["--continue", "-c", "--session", "-s"]))
    .then(|| {
        format!("{product} keeps the model a resumed session was made with. Requests to another provider are not observed; add `--model {prefix}<model>` to run the session on this profile.")
    });
    let pointer = opencode_pointer(&id);
    let original = json_endpoint(&inline, &pointer)?;
    check_json_objects(&inline, &pointer)?;
    let provider_entry = inline
        .get("provider")
        .and_then(|providers| providers.get(&id));
    let builtin = matches!(
        provider.kind,
        ProviderKind::Anthropic | ProviderKind::Openai | ProviderKind::Openrouter
    ) && provider
        .effective_base_url()
        .zip(provider.kind.default_base_url())
        .is_some_and(|(actual, default)| {
            actual.trim_end_matches('/') == default.trim_end_matches('/')
        });
    let upstream = if let Some(original) = original {
        let expected = opencode::inline_base_url(provider)
            .with_context(|| format!("--metrics: the {product} provider has no endpoint"))?;
        if original != expected {
            bail!("--metrics is unavailable: {product}'s inline provider endpoint was overridden");
        }
        original.to_owned()
    } else if builtin {
        // @ai-sdk/anthropic's default base includes /v1 and it appends
        // /messages, unlike Claude Code, which appends /v1/messages itself.
        match provider.kind {
            ProviderKind::Anthropic => "https://api.anthropic.com/v1".to_owned(),
            ProviderKind::Openai => "https://api.openai.com/v1".to_owned(),
            ProviderKind::Openrouter => "https://openrouter.ai/api/v1".to_owned(),
            _ => unreachable!(),
        }
    } else {
        bail!("--metrics is unavailable: {product} has no alc-managed provider endpoint");
    };
    if original.is_none() {
        let ambient_name = match provider.kind {
            ProviderKind::Anthropic => "ANTHROPIC_BASE_URL",
            ProviderKind::Openai => "OPENAI_BASE_URL",
            ProviderKind::Openrouter => "OPENROUTER_BASE_URL",
            _ => unreachable!(),
        };
        if env::var_os(ambient_name)
            .as_deref()
            .filter(|value| !value.is_empty())
            .is_some_and(|value| value != OsStr::new(&upstream))
        {
            bail!(
                "--metrics is unavailable: {product}'s built-in provider inherits a different endpoint; the user's override is left untouched"
            );
        }
    }
    let options_key = provider_entry
        .and_then(|entry| entry.get("options"))
        .and_then(|options| options.get("apiKey"));
    let key_env = if original.is_some() {
        if options_key.is_some_and(|key| key.as_str() != Some("{env:ALC_PROVIDER_API_KEY}")) {
            bail!(
                "--metrics is unavailable: {product}'s inline provider authentication was overridden"
            );
        }
        if options_key.is_some() {
            "ALC_PROVIDER_API_KEY"
        } else {
            ""
        }
    } else {
        if options_key.is_some() {
            bail!(
                "--metrics is unavailable: {product}'s built-in provider authentication is not alc-managed"
            );
        }
        match provider.kind {
            ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
            ProviderKind::Openai => "OPENAI_API_KEY",
            ProviderKind::Openrouter => "OPENROUTER_API_KEY",
            _ => unreachable!(),
        }
    };
    let keyless = provider.auth == AuthStyle::None
        && (provider.kind.is_local_server() || provider.kind == ProviderKind::Custom);
    let key_digests = if key_env.is_empty() {
        if !keyless {
            bail!(
                "--metrics is unavailable: {product}'s provider has no known API key; agent-managed authentication is left untouched"
            );
        }
        Vec::new()
    } else {
        env_digests(spec, key_env, keyless)?
    };
    Ok(ForwardPlan {
        upstream,
        key_digests,
        patch: EndpointPatch::OpenCodeConfig {
            pointer,
            original: original.map(str::to_owned),
        },
        durable: false,
        coverage_reason: resumed,
    })
}

fn copilot_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    reject_options(
        spec,
        &[
            "--provider",
            "--provider-type",
            "--provider-base-url",
            "--provider-api-key",
        ],
        "Copilot overrides alc's BYOK provider",
    )?;
    let expected = if anthropic_shaped(provider) {
        provider.effective_anthropic_base_url()
    } else {
        provider.effective_base_url()
    }
    .context("--metrics: the Copilot provider has no endpoint")?;
    let expected_type = if anthropic_shaped(provider) {
        "anthropic"
    } else {
        "openai"
    };
    if env_text(spec, "COPILOT_PROVIDER_TYPE")? != Some(expected_type) {
        bail!("--metrics is unavailable: Copilot's BYOK provider type changed");
    }
    environment_plan(
        spec,
        "COPILOT_PROVIDER_BASE_URL",
        expected,
        env_digests(
            spec,
            "COPILOT_PROVIDER_API_KEY",
            provider.auth == AuthStyle::None,
        )?,
    )
}

fn qwen_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    if provider.kind == ProviderKind::Google {
        bail!(
            "--metrics is unavailable for Qwen's Gemini integration: it has no alc-managed endpoint seam"
        );
    }
    reject_options(
        spec,
        &["--base-url", "--openai-base-url", "--api-key", "--provider"],
        "Qwen overrides alc's BYOK endpoint or authentication",
    )?;
    let (auth, endpoint, key, expected) = if anthropic_shaped(provider) {
        (
            "anthropic",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            provider.effective_anthropic_base_url(),
        )
    } else {
        (
            "openai",
            "OPENAI_BASE_URL",
            "OPENAI_API_KEY",
            provider.effective_base_url(),
        )
    };
    let auth_types = option_values(&spec.args, &["--auth-type"])?;
    if auth_types.is_empty() || auth_types.iter().any(|value| *value != OsStr::new(auth)) {
        bail!(
            "--metrics is unavailable: Qwen's --auth-type selects a different authentication/provider branch"
        );
    }
    environment_plan(
        spec,
        endpoint,
        expected.context("--metrics: the Qwen provider has no endpoint")?,
        env_digests(spec, key, false)?,
    )
}

fn goose_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    if matches!(
        provider.kind,
        ProviderKind::Openrouter | ProviderKind::Ollama
    ) {
        bail!(
            "--metrics is unavailable for Goose's native OpenRouter/Ollama integration; alc will not switch its provider to obtain metrics"
        );
    }
    reject_options(
        spec,
        &["--provider", "--base-url", "--api-key"],
        "Goose overrides alc's provider endpoint or authentication",
    )?;
    if anthropic_shaped(provider) {
        if env_text(spec, "GOOSE_PROVIDER")? != Some("anthropic") {
            bail!("--metrics is unavailable: Goose's Anthropic provider changed");
        }
        let expected = provider
            .effective_anthropic_base_url()
            .context("--metrics: the Goose provider has no Anthropic endpoint")?;
        let original = env_text(spec, "ANTHROPIC_HOST")?;
        if let Some(original) = original {
            if original != expected {
                bail!("--metrics is unavailable: Goose's Anthropic host was overridden");
            }
        } else {
            let ambient = env::var_os("ANTHROPIC_HOST");
            if expected != "https://api.anthropic.com"
                || ambient
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .is_some_and(|value| value != OsStr::new(expected))
            {
                bail!(
                    "--metrics is unavailable: Goose's inherited Anthropic host does not match its provider"
                );
            }
        }
        Ok(ForwardPlan {
            upstream: expected.to_owned(),
            key_digests: env_digests(spec, "ANTHROPIC_API_KEY", false)?,
            patch: EndpointPatch::Environment {
                name: "ANTHROPIC_HOST".to_owned(),
                original: original.map(str::to_owned),
            },
            durable: false,
            coverage_reason: None,
        })
    } else {
        if env_text(spec, "GOOSE_PROVIDER")? != Some("openai") {
            bail!("--metrics is unavailable: Goose's OpenAI provider changed");
        }
        let expected = provider
            .effective_base_url()
            .context("--metrics: the Goose provider has no chat endpoint")?;
        if expected.contains(['?', '#']) {
            bail!(
                "--metrics is unavailable: Goose's split chat endpoint contains a query or fragment whose request semantics cannot be preserved; the original endpoint is left untouched"
            );
        }
        let (expected_host, expected_path) = split_chat_url(expected);
        if env_text(spec, "OPENAI_HOST")? != Some(&expected_host)
            || env_text(spec, "OPENAI_BASE_PATH")? != Some(&expected_path)
        {
            bail!("--metrics is unavailable: Goose's split chat endpoint was overridden");
        }
        let prefix = expected_path
            .strip_suffix("/chat/completions")
            .context("--metrics: Goose's chat request path cannot be observed safely")?;
        let upstream = format!(
            "{}/{}",
            expected_host.trim_end_matches('/'),
            prefix.trim_matches('/')
        );
        Ok(ForwardPlan {
            upstream: upstream.trim_end_matches('/').to_owned(),
            key_digests: env_digests(spec, "OPENAI_API_KEY", false)?,
            patch: EndpointPatch::GooseChat {
                host: expected_host,
                base_path: expected_path,
            },
            durable: false,
            coverage_reason: None,
        })
    }
}

fn kimi_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    reject_options(
        spec,
        &["--model", "-m"],
        "Kimi selects an alias from the user's config.toml outside alc's provider",
    )?;
    let expected_type = if anthropic_shaped(provider) {
        "anthropic"
    } else if provider.kind == ProviderKind::Openai {
        "openai_responses"
    } else if provider.kind == ProviderKind::Moonshot {
        "kimi"
    } else {
        "openai"
    };
    if env_text(spec, "KIMI_MODEL_PROVIDER_TYPE")? != Some(expected_type) {
        bail!("--metrics is unavailable: Kimi's provider type changed");
    }
    let expected = if anthropic_shaped(provider) {
        provider.effective_anthropic_base_url()
    } else {
        provider.effective_base_url()
    }
    .context("--metrics: the Kimi provider has no endpoint")?;
    environment_plan(
        spec,
        "KIMI_MODEL_BASE_URL",
        expected,
        env_digests(spec, "KIMI_MODEL_API_KEY", false)?,
    )
}

fn openhands_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    // `--override-with-envs` is what makes OpenHands use LLM_BASE_URL at all;
    // without it the saved settings decide where requests go.
    if !spec.args.iter().any(|arg| arg == openhands::OVERRIDE) {
        bail!("--metrics is unavailable: OpenHands CLI is not using alc's endpoint");
    }
    let (_, expected) = openhands::direct_endpoint(provider)?
        .context("--metrics: the OpenHands CLI provider has no endpoint")?;
    environment_plan(
        spec,
        "LLM_BASE_URL",
        &expected,
        env_digests(spec, "LLM_API_KEY", false)?,
    )
}

fn vibe_plan(spec: &LaunchSpec, provider: &Provider) -> Result<ForwardPlan> {
    // Vibe adds the user's saved models to alc's. Measured with 3.2.7:
    // `--model` with a saved alias sent the request to that model's provider.
    if option_values(&spec.args, &["--model"])?
        .iter()
        .any(|model| *model != OsStr::new(vibe::NAME))
    {
        bail!(
            "--metrics is unavailable: Mistral Vibe's --model can select another provider; to change the profile's model, use `alc config upsert {} --model <id>`",
            spec.provider_name
        );
    }
    // Vibe refuses `--model` for a resumed session, so alc can only say this.
    let resumed = has_option(&spec.args, &["--resume", "--continue", "-c"]).then(|| {
        "Mistral Vibe keeps the model a resumed session was made with. If that was not this profile's, its requests go to the other provider and are not observed.".to_owned()
    });
    let (_, expected) = vibe::direct_endpoint(provider)?
        .context("--metrics: the Mistral Vibe provider has no endpoint")?;
    let mut providers = vibe_providers(spec)?;
    if vibe_endpoint(&mut providers)?.as_str() != Some(&expected) {
        bail!("--metrics is unavailable: Mistral Vibe's provider endpoint was overridden");
    }
    Ok(ForwardPlan {
        upstream: expected.clone(),
        key_digests: env_digests(spec, vibe::KEY, false)?,
        patch: EndpointPatch::VibeProvider { original: expected },
        durable: false,
        coverage_reason: resumed,
    })
}

fn vibe_providers(spec: &LaunchSpec) -> Result<Value> {
    let contents = env_text(spec, vibe::PROVIDERS)?
        .context("--metrics is unavailable: Mistral Vibe has no alc-managed provider")?;
    serde_json::from_str(contents)
        .map_err(|_| anyhow::anyhow!("--metrics: Mistral Vibe's provider list is not valid JSON"))
}

/// The address field, only where the list holds alc's one provider.
fn vibe_endpoint(providers: &mut Value) -> Result<&mut Value> {
    match providers.as_array_mut().map(Vec::as_mut_slice) {
        Some([provider]) if provider["name"] == vibe::NAME => provider.get_mut("api_base"),
        _ => None,
    }
    .context("--metrics: Mistral Vibe's provider list is not the one alc wrote")
}

fn environment_plan(
    spec: &LaunchSpec,
    name: &str,
    expected: &str,
    key_digests: Vec<String>,
) -> Result<ForwardPlan> {
    let original = env_text(spec, name)?.context(
        "--metrics is unavailable: the launch has no alc-managed endpoint environment variable",
    )?;
    if original != expected {
        bail!("--metrics is unavailable: the launch's provider endpoint was overridden");
    }
    Ok(ForwardPlan {
        upstream: original.to_owned(),
        key_digests,
        patch: EndpointPatch::Environment {
            name: name.to_owned(),
            original: Some(original.to_owned()),
        },
        durable: false,
        coverage_reason: None,
    })
}

fn env_text<'a>(spec: &'a LaunchSpec, name: &str) -> Result<Option<&'a str>> {
    spec.env
        .get(OsStr::new(name))
        .map(|value| {
            value
                .to_str()
                .context("--metrics: a required launch environment value is not UTF-8")
        })
        .transpose()
}

fn env_digests(spec: &LaunchSpec, name: &str, keyless: bool) -> Result<Vec<String>> {
    match env_text(spec, name)?.filter(|key| !key.is_empty()) {
        Some(key) => Ok(vec![key_digest(key)]),
        None if keyless => {
            if env::var_os(name).is_some_and(|value| !value.is_empty()) {
                bail!(
                    "--metrics is unavailable: a keyless provider inherits an API key outside alc's launch plan; authentication is left untouched"
                );
            }
            Ok(Vec::new())
        }
        None => bail!(
            "--metrics is unavailable: the agent has no alc-managed API key; agent-managed authentication is left untouched"
        ),
    }
}

fn validate_endpoint(raw: &str, durable: bool) -> Result<()> {
    // Do not attach URL/TOML parse errors: they can include secret-bearing
    // source text. A clear reason is sufficient, and never echoes the URL.
    let url = Url::parse(raw).map_err(|_| {
        anyhow::anyhow!(
            "--metrics is unavailable: the provider endpoint is not an absolute HTTP(S) URL"
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("--metrics is unavailable: the provider endpoint must use HTTP(S)");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("--metrics is unavailable: credentials in endpoint URLs cannot be captured safely");
    }
    if url.fragment().is_some() {
        bail!("--metrics is unavailable: endpoint URL fragments cannot be forwarded");
    }
    if durable && url.query().is_some() {
        bail!(
            "--metrics is unavailable: a durable Claude route cannot persist an endpoint query string"
        );
    }
    // Use the forwarder's transport checks as well, so planning cannot promise
    // a launch its listener will later refuse (for example non-loopback HTTP).
    sanitized_endpoint(raw).context("--metrics is unavailable for this endpoint")?;
    Ok(())
}

fn resolve_codex_endpoint(args: &[OsString], id: &str, original: &str) -> Result<usize> {
    let field = format!("model_providers.{id}.base_url");
    let provider_table = format!("model_providers.{id}");
    let mut found = None;
    for (index, assignment) in codex_configs(args)? {
        // Detect quoted keys and parent table replacements too. A raw-text
        // fallback errs on refusal if a late malformed override cannot be
        // parsed, rather than applying beneath an ambiguous user selection.
        let touches_endpoint = toml::from_str::<toml::Table>(assignment)
            .map(|table| {
                table.get("model_providers").is_some_and(|providers| {
                    !providers.is_table()
                        || providers.get(id).is_some_and(|provider| {
                            !provider.is_table() || provider.get("base_url").is_some()
                        })
                })
            })
            .unwrap_or_else(|_| {
                assignment.contains(&field)
                    || assignment.split_once('=').is_some_and(|(key, _)| {
                        matches!(key.trim(), "model_providers") || key.trim() == provider_table
                    })
            });
        if assignment == original {
            if found.replace(index).is_some()
                || index == 0
                || args.get(index - 1).map(OsString::as_os_str) != Some(OsStr::new("--config"))
            {
                bail!(
                    "--metrics: Codex's generated endpoint argument was duplicated or changed after planning"
                );
            }
        } else if touches_endpoint {
            bail!("--metrics: Codex's provider endpoint changed after planning");
        }
    }
    found.context("--metrics: Codex's generated endpoint argument is no longer available")
}

fn codex_websocket_value(table: &toml::Table, id: &str) -> Option<bool> {
    table
        .get("model_providers")?
        .get(id)?
        .get("supports_websockets")?
        .as_bool()
}

fn codex_id(profile: &str) -> String {
    format!("alc_{}", profile.replace('-', "_"))
}

fn opencode_id(kind: ProviderKind, profile: &str) -> String {
    match kind {
        ProviderKind::Anthropic => "anthropic".to_owned(),
        ProviderKind::Openai => "openai".to_owned(),
        ProviderKind::Openrouter => "openrouter".to_owned(),
        ProviderKind::Ollama => "ollama".to_owned(),
        _ => format!("alc-{profile}"),
    }
}

fn opencode_pointer(id: &str) -> String {
    format!(
        "/provider/{}/options/baseURL",
        id.replace('~', "~0").replace('/', "~1")
    )
}

/// The product name, and the variable holding its inline JSON config. Kilo is
/// a fork that reads the same document from a variable of its own. The agent
/// travels with a shared launch, so the patch need not name the variable.
fn opencode_seam(agent: Agent) -> Option<(&'static str, &'static str)> {
    match agent {
        Agent::Opencode => Some(("OpenCode", opencode::INLINE_CONFIG)),
        Agent::Kilo => Some(("Kilo", kilo::INLINE_CONFIG)),
        _ => None,
    }
}

fn opencode_document(spec: &LaunchSpec) -> Result<Value> {
    let (product, variable) = opencode_seam(spec.agent)
        .context("--metrics is unavailable: this agent has no inline JSON config")?;
    let contents = env_text(spec, variable)?.with_context(|| {
        format!("--metrics is unavailable: {product} has no alc-managed inline config")
    })?;
    serde_json::from_str(contents)
        .map_err(|_| anyhow::anyhow!("--metrics: {product}'s inline config is not valid JSON"))
}

fn json_endpoint<'a>(document: &'a Value, pointer: &str) -> Result<Option<&'a str>> {
    document
        .pointer(pointer)
        .map(|value| {
            value
                .as_str()
                .context("--metrics: the endpoint field is not a string")
        })
        .transpose()
}

fn pointer_fields(pointer: &str) -> impl Iterator<Item = String> + '_ {
    pointer
        .split('/')
        .skip(1)
        .map(|field| field.replace("~1", "/").replace("~0", "~"))
}

fn check_json_objects(document: &Value, pointer: &str) -> Result<()> {
    let fields: Vec<_> = pointer_fields(pointer).collect();
    let mut current = document;
    for field in fields.iter().take(fields.len().saturating_sub(1)) {
        let object = current
            .as_object()
            .context("--metrics: the endpoint's JSON parent is not an object")?;
        match object.get(field) {
            Some(next) => current = next,
            None => return Ok(()),
        }
    }
    if !current.is_object() {
        bail!("--metrics: the endpoint's JSON parent is not an object");
    }
    Ok(())
}

fn insert_json_endpoint(document: &mut Value, pointer: &str, endpoint: &str) -> Result<()> {
    check_json_objects(document, pointer)?;
    let mut fields = pointer_fields(pointer).peekable();
    let mut current = document;
    while let Some(field) = fields.next() {
        let object = current
            .as_object_mut()
            .context("--metrics: the endpoint's JSON parent is not an object")?;
        if fields.peek().is_none() {
            object.insert(field, Value::String(endpoint.to_owned()));
            return Ok(());
        }
        current = object
            .entry(field)
            .or_insert_with(|| Value::Object(Map::new()));
    }
    bail!("--metrics: the endpoint JSON pointer is empty")
}

/// Returns only real option values (not prompt text after `--`).
/// Whether an option is present before `--`, alone or as `name=value`.
fn has_option(args: &[OsString], names: &[&str]) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .filter_map(|arg| arg.to_str())
        .any(|arg| names.contains(&arg.split_once('=').map_or(arg, |(name, _)| name)))
}

fn option_values<'a>(args: &'a [OsString], names: &[&str]) -> Result<Vec<&'a OsStr>> {
    let mut values = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            break;
        }
        if let Some(name) = names.iter().find(|name| arg == **name) {
            index += 1;
            values.push(
                args.get(index)
                    .map(OsString::as_os_str)
                    .with_context(|| format!("--metrics: {name} has no value"))?,
            );
        } else if let Some(text) = arg.to_str() {
            for name in names {
                if let Some(value) = text
                    .strip_prefix(*name)
                    .and_then(|rest| rest.strip_prefix('='))
                {
                    values.push(OsStr::new(value));
                    break;
                }
            }
        }
        index += 1;
    }
    Ok(values)
}

fn reject_options(spec: &LaunchSpec, names: &[&str], reason: &str) -> Result<()> {
    for arg in &spec.args {
        if arg == "--" {
            break;
        }
        if arg.to_str().is_some_and(|arg| {
            names.iter().any(|name| {
                arg == *name
                    || arg
                        .strip_prefix(*name)
                        .is_some_and(|rest| rest.starts_with('='))
            })
        }) {
            bail!("--metrics is unavailable: {reason}; the user's selection is left untouched");
        }
    }
    Ok(())
}

fn codex_configs(args: &[OsString]) -> Result<Vec<(usize, &str)>> {
    let mut values = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--" {
            break;
        }
        if args[index] == "--config" || args[index] == "-c" {
            index += 1;
            let value = args
                .get(index)
                .and_then(|arg| arg.to_str())
                .context("--metrics: Codex's --config argument is missing or not UTF-8")?;
            values.push((index, value));
        } else if let Some(arg) = args[index].to_str() {
            if let Some(value) = arg
                .strip_prefix("--config=")
                .or_else(|| arg.strip_prefix("-c="))
            {
                values.push((index, value));
            } else if let Some(value) = arg.strip_prefix("-c").filter(|value| !value.is_empty()) {
                values.push((index, value));
            }
        }
        index += 1;
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Credentials, Protocol, ReasoningEffort};
    use crate::launch::{self, LaunchOverrides};
    use serde_json::json;

    const KEY: &str = "metrics-fixture-not-a-real-key";
    const LOCAL: &str = "http://127.0.0.1:34567/cap/fixture-capability";
    const PROFILE: &str = "metrics-fixture";
    const HTTP_ONLY: &str = "model_providers.alc_metrics_fixture.supports_websockets=false";

    struct Fixture {
        _root: tempfile::TempDir,
        store: Store,
    }

    impl Fixture {
        fn new(kind: ProviderKind, keyed: bool) -> Self {
            let root = tempfile::tempdir().unwrap();
            let mut provider = Provider::for_kind(kind);
            // Host exports must not select credentials for a test profile.
            provider.api_key_env = None;
            provider.model = "fixture-model".to_owned();
            provider.reasoning_effort = Some(ReasoningEffort::Medium);
            if kind == ProviderKind::Codex {
                provider.codex_home = Some(
                    root.path()
                        .join("missing-codex-home")
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
            }
            if kind == ProviderKind::Custom {
                provider.base_url = Some("https://gateway.example.com/api/v1".to_owned());
            }
            let mut config = Config::default();
            config.providers.insert(PROFILE.to_owned(), provider);
            let mut credentials = Credentials::default();
            if keyed {
                credentials
                    .api_keys
                    .insert(PROFILE.to_owned(), KEY.to_owned());
            }
            let store = Store {
                dir: root.path().join("not-written"),
                config,
                credentials,
            };
            Self { _root: root, store }
        }

        fn build(&self, agent: Agent, args: &[&str]) -> LaunchSpec {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            launch::build(
                &self.store,
                agent,
                Some(PROFILE),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap()
        }

        fn provider_mut(&mut self) -> &mut Provider {
            self.store.config.providers.get_mut(PROFILE).unwrap()
        }
    }

    #[test]
    fn claude_keyed_plan_is_durable_secret_free_and_changes_only_endpoint() {
        let fixture = Fixture::new(ProviderKind::Anthropic, true);
        let mut spec = fixture.build(
            Agent::Claude,
            &[
                "--settings",
                r#"{"permissions":{"allow":["Read"]},"env":{"CUSTOM_SETTING":"keep"}}"#,
                "--model",
                "user-model",
            ],
        );
        let before = spec.clone();
        let route = plan(&spec, &fixture.store).unwrap();
        assert!(route.durable);
        assert_eq!(route.upstream, "https://api.anthropic.com");
        assert_eq!(route.key_digests, vec![key_digest(KEY)]);
        let encoded = serde_json::to_string(&route).unwrap();
        assert!(!encoded.contains(KEY));
        assert_eq!(
            serde_json::from_str::<ForwardPlan>(&encoded).unwrap(),
            route
        );
        assert!(!fixture.store.dir.exists());
        assert_eq!(spec, before);

        apply(&mut spec, LOCAL, &route).unwrap();
        let mut expected = before;
        expected.settings_plan.as_mut().unwrap().document["env"]["ANTHROPIC_BASE_URL"] =
            json!(LOCAL);
        assert_eq!(spec, expected);
        assert!(!fixture.store.dir.exists());
    }

    #[test]
    fn claude_openrouter_retains_its_messages_root_convention() {
        let fixture = Fixture::new(ProviderKind::Openrouter, true);
        let mut spec = fixture.build(Agent::Claude, &[]);
        let route = plan(&spec, &fixture.store).unwrap();
        assert_eq!(route.upstream, "https://openrouter.ai/api");
        let helper = spec.settings_plan.as_ref().unwrap().document["apiKeyHelper"].clone();
        apply(&mut spec, LOCAL, &route).unwrap();
        let settings = &spec.settings_plan.as_ref().unwrap().document;
        assert_eq!(settings["env"]["ANTHROPIC_BASE_URL"], LOCAL);
        assert_eq!(settings["apiKeyHelper"], helper);
    }

    #[test]
    fn claude_user_endpoint_helper_and_auth_overrides_are_not_rerouted() {
        let fixture = Fixture::new(ProviderKind::Anthropic, true);
        for settings in [
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://other.example.com"}}"#,
            r#"{"apiKeyHelper":"my-helper"}"#,
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"user-token"}}"#,
            r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1"}}"#,
        ] {
            let spec = fixture.build(Agent::Claude, &["--settings", settings]);
            let before = spec.clone();
            assert!(
                plan(&spec, &fixture.store)
                    .unwrap_err()
                    .to_string()
                    .contains("--metrics")
            );
            assert_eq!(spec, before);
        }
    }

    #[test]
    fn durable_queries_and_endpoint_credentials_are_refused_without_echoing_secrets() {
        for endpoint in [
            "https://gateway.example.com?api_key=never-echo-this",
            "https://user:never-echo-this@gateway.example.com",
            "https://gateway.example.com#never-echo-this",
            "file:///never-echo-this",
        ] {
            let mut fixture = Fixture::new(ProviderKind::Anthropic, true);
            fixture.provider_mut().base_url = Some(endpoint.to_owned());
            let spec = fixture.build(Agent::Claude, &[]);
            let error = plan(&spec, &fixture.store).unwrap_err().to_string();
            assert!(error.contains("--metrics"));
            assert!(!error.contains("never-echo-this"));
        }
    }

    #[test]
    fn ephemeral_query_is_forwarded_but_never_exposed_by_plan_debug() {
        let mut fixture = Fixture::new(ProviderKind::Openai, true);
        fixture.provider_mut().base_url =
            Some("https://gateway.example.com/v1?private=never-echo-this".to_owned());
        let spec = fixture.build(Agent::Codex, &["--config", HTTP_ONLY]);
        let route = plan(&spec, &fixture.store).unwrap();
        assert!(route.upstream.contains("never-echo-this"));
        assert!(!format!("{route:?}").contains("never-echo-this"));
        assert!(!format!("{:?}", route.patch).contains("never-echo-this"));
    }

    #[test]
    fn native_and_already_bridged_launches_remain_unchanged() {
        let mut native = Fixture::new(ProviderKind::Anthropic, false);
        native.provider_mut().auth = AuthStyle::Native;
        let spec = native.build(Agent::Claude, &[]);
        let before = spec.clone();
        assert!(
            plan(&spec, &native.store)
                .unwrap_err()
                .to_string()
                .contains("native OAuth")
        );
        assert_eq!(spec, before);

        let bridged = Fixture::new(ProviderKind::Codex, false);
        let spec = bridged.build(Agent::Copilot, &[]);
        let before = spec.clone();
        assert!(spec.is_bridged());
        assert!(
            plan(&spec, &bridged.store)
                .unwrap_err()
                .to_string()
                .contains("already observed")
        );
        assert_eq!(spec, before);

        let spec = bridged.build(Agent::Codex, &[]);
        assert!(plan(&spec, &bridged.store).is_err());
        let local = Fixture::new(ProviderKind::Ollama, false);
        let spec = local.build(Agent::Claude, &[]);
        assert!(
            plan(&spec, &local.store)
                .unwrap_err()
                .to_string()
                .contains("keyless endpoint")
        );
    }

    #[test]
    fn codex_patch_preserves_argument_order_models_auth_and_explicit_http_only() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let websocket = HTTP_ONLY;
        let mut spec = fixture.build(
            Agent::Codex,
            &[
                "--model",
                "user-model",
                "--config",
                websocket,
                "exec",
                "--",
                "prompt stays here",
            ],
        );
        let before = spec.clone();
        let route = plan(&spec, &fixture.store).unwrap();
        assert!(!route.durable);
        assert_eq!(route.key_digests, vec![key_digest(KEY)]);
        assert!(
            route
                .coverage_reason
                .as_deref()
                .unwrap()
                .contains("WebSocket")
        );
        let EndpointPatch::CodexConfig { argument, .. } = &route.patch else {
            panic!("config patch")
        };
        let mut expected = before;
        expected.args[*argument] = OsString::from(format!(
            "model_providers.alc_metrics_fixture.base_url={}",
            toml_string(LOCAL)
        ));
        apply(&mut spec, LOCAL, &route).unwrap();
        assert_eq!(spec, expected);
        assert!(spec.args.iter().any(|arg| arg == websocket));
    }

    #[test]
    fn codex_apply_resolves_endpoint_after_shared_permission_flags_are_prepended() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let mut spec = fixture.build(Agent::Codex, &["--config", HTTP_ONLY]);
        let route = plan(&spec, &fixture.store).unwrap();
        let EndpointPatch::CodexConfig { argument, original } = &route.patch else {
            panic!("config patch")
        };
        // The shared-launch permission seam inserts flags ahead of these
        // arguments after metrics planning; keep the private remote API out
        // of this module's fixture and reproduce the argv shift directly.
        spec.args.splice(
            0..0,
            [
                OsString::from("--ask-for-approval"),
                OsString::from("on-request"),
            ],
        );
        let actual = spec
            .args
            .iter()
            .position(|arg| arg == original.as_str())
            .unwrap();
        assert_ne!(actual, *argument);
        let mut expected = spec.clone();
        expected.args[actual] = OsString::from(format!(
            "model_providers.alc_metrics_fixture.base_url={}",
            toml_string(LOCAL)
        ));
        apply(&mut spec, LOCAL, &route).unwrap();
        assert_eq!(spec, expected);
    }

    #[test]
    fn codex_apply_accepts_an_intact_generated_pair_moved_with_unrelated_args() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let mut spec = fixture.build(Agent::Codex, &["--config", HTTP_ONLY]);
        let route = plan(&spec, &fixture.store).unwrap();
        let EndpointPatch::CodexConfig { argument, .. } = route.patch.clone() else {
            panic!("config patch")
        };
        let endpoint_pair: Vec<_> = spec.args.drain(argument - 1..=argument).collect();
        spec.args.extend(endpoint_pair);
        let mut expected = spec.clone();
        let actual = spec.args.len() - 1;
        expected.args[actual] = OsString::from(format!(
            "model_providers.alc_metrics_fixture.base_url={}",
            toml_string(LOCAL)
        ));
        apply(&mut spec, LOCAL, &route).unwrap();
        assert_eq!(spec, expected);
    }

    #[test]
    fn codex_apply_refuses_changed_or_competing_endpoint_pairs_without_mutation() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let base = fixture.build(Agent::Codex, &["--config", HTTP_ONLY]);
        let route = plan(&base, &fixture.store).unwrap();
        let EndpointPatch::CodexConfig { argument, original } = &route.patch else {
            panic!("config patch")
        };
        let mut changed = base.clone();
        changed.args[*argument] = OsString::from(
            r#"model_providers.alc_metrics_fixture.base_url="https://different.example.com/v1""#,
        );
        let before = changed.clone();
        assert!(apply(&mut changed, LOCAL, &route).is_err());
        assert_eq!(changed, before);
        for extra in [
            original.as_str(),
            r#"model_providers.alc_metrics_fixture.base_url="https://different.example.com/v1""#,
            r#""model_providers"."alc_metrics_fixture"."base_url"="https://different.example.com/v1""#,
        ] {
            let mut duplicate = base.clone();
            duplicate
                .args
                .extend([OsString::from("--config"), OsString::from(extra)]);
            let before = duplicate.clone();
            assert!(apply(&mut duplicate, LOCAL, &route).is_err());
            assert_eq!(duplicate, before);
        }
    }

    #[test]
    fn codex_websocket_true_unknown_and_inherited_transports_are_refused_without_changes() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        for args in [
            vec![],
            vec![
                "--config",
                "model_providers.alc_metrics_fixture.supports_websockets=true",
            ],
            vec![
                "--config",
                r#"model_providers.alc_metrics_fixture.supports_websockets="false""#,
            ],
            vec![
                "--config",
                HTTP_ONLY,
                "-c",
                "model_providers.alc_metrics_fixture.supports_websockets=true",
            ],
            vec![
                "--config",
                "model_providers.alc_metrics_fixture.supports_websockets=true",
                "-c",
                HTTP_ONLY,
            ],
            vec!["--", "--config", HTTP_ONLY],
        ] {
            let spec = fixture.build(Agent::Codex, &args);
            let before = spec.clone();
            let error = plan(&spec, &fixture.store).unwrap_err().to_string();
            assert!(error.contains("--metrics"));
            assert!(error.contains("supports_websockets=false"));
            assert_eq!(spec, before);
        }
    }

    #[test]
    fn codex_quoted_toml_false_key_is_accepted_and_preserved() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let quoted = r#""model_providers"."alc_metrics_fixture"."supports_websockets" = false"#;
        let mut spec = fixture.build(Agent::Codex, &["-c", quoted]);
        let route = plan(&spec, &fixture.store).unwrap();
        let before = spec.args.clone();
        apply(&mut spec, LOCAL, &route).unwrap();
        assert!(spec.args.iter().any(|arg| arg == quoted));
        let EndpointPatch::CodexConfig { argument, .. } = route.patch else {
            panic!("config patch")
        };
        for (index, (actual, original)) in spec.args.iter().zip(&before).enumerate() {
            if index != argument {
                assert_eq!(actual, original);
            }
        }
    }

    #[test]
    fn codex_user_provider_and_endpoint_overrides_fail_instead_of_rerouting() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        for override_arg in [
            r#"model_provider="other""#,
            r#"model_providers.alc_metrics_fixture.base_url="https://other.example.com""#,
            r#"model_providers.alc_metrics_fixture.env_key="OTHER_KEY""#,
            r#""model_providers"."alc_metrics_fixture"."base_url"="https://other.example.com""#,
        ] {
            let spec = fixture.build(Agent::Codex, &["--config", HTTP_ONLY, "-c", override_arg]);
            let before = spec.clone();
            assert!(plan(&spec, &fixture.store).is_err());
            assert_eq!(spec, before);
        }
        let generated = format!(
            "model_providers.alc_metrics_fixture.base_url={}",
            toml_string("https://api.openai.com/v1")
        );
        let spec = fixture.build(
            Agent::Codex,
            &["--config", HTTP_ONLY, "--config", &generated],
        );
        assert!(plan(&spec, &fixture.store).is_err());
    }

    #[test]
    fn opencode_custom_patch_keeps_package_auth_models_and_unrelated_json() {
        let fixture = Fixture::new(ProviderKind::Custom, true);
        let mut spec = fixture.build(Agent::Opencode, &[]);
        let mut inline = opencode_document(&spec).unwrap();
        inline["tools"] = json!({ "custom": true });
        inline["provider"]["alc-metrics-fixture"]["options"]["headers"] =
            json!({ "custom": "keep" });
        spec.env.insert(
            OsString::from("OPENCODE_CONFIG_CONTENT"),
            OsString::from(serde_json::to_string(&inline).unwrap()),
        );
        let before = spec.clone();
        let route = plan(&spec, &fixture.store).unwrap();
        assert_eq!(route.upstream, "https://gateway.example.com/api/v1");
        assert_eq!(route.key_digests, vec![key_digest(KEY)]);
        assert_eq!(spec, before);
        apply(&mut spec, LOCAL, &route).unwrap();
        inline["provider"]["alc-metrics-fixture"]["options"]["baseURL"] = json!(LOCAL);
        assert_eq!(opencode_document(&spec).unwrap(), inline);
        spec.env.insert(
            OsString::from("OPENCODE_CONFIG_CONTENT"),
            before.env[OsStr::new("OPENCODE_CONFIG_CONTENT")].clone(),
        );
        assert_eq!(spec, before);
    }

    #[test]
    fn opencode_builtin_patch_adds_only_endpoint_without_choosing_an_sdk() {
        let fixture = Fixture::new(ProviderKind::Openrouter, true);
        let mut spec = fixture.build(Agent::Opencode, &[]);
        let before = spec.clone();
        let mut expected = opencode_document(&spec).unwrap();
        assert!(expected.get("provider").is_none());
        // Applying the missing-object patch is independent of host SDK env
        // defaults; planning separately refuses an inherited endpoint override.
        let route = ForwardPlan {
            upstream: "https://openrouter.ai/api/v1".to_owned(),
            key_digests: vec![key_digest(KEY)],
            patch: EndpointPatch::OpenCodeConfig {
                pointer: "/provider/openrouter/options/baseURL".to_owned(),
                original: None,
            },
            durable: false,
            coverage_reason: None,
        };
        apply(&mut spec, LOCAL, &route).unwrap();
        expected["provider"] = json!({ "openrouter": { "options": { "baseURL": LOCAL } } });
        assert_eq!(opencode_document(&spec).unwrap(), expected);
        spec.env.insert(
            OsString::from("OPENCODE_CONFIG_CONTENT"),
            before.env[OsStr::new("OPENCODE_CONFIG_CONTENT")].clone(),
        );
        assert_eq!(spec, before);
    }

    #[test]
    fn opencode_missing_key_and_user_model_provider_are_unavailable() {
        let missing = Fixture::new(ProviderKind::Openai, false);
        let spec = missing.build(Agent::Opencode, &[]);
        assert!(plan(&spec, &missing.store).is_err());
        let fixture = Fixture::new(ProviderKind::Custom, true);
        let spec = fixture.build(Agent::Opencode, &["--model", "other/model"]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("different provider")
        );
    }

    #[test]
    fn kilo_patch_changes_only_the_endpoint_in_its_own_variable() {
        let kilo_config = OsStr::new(kilo::INLINE_CONFIG);
        let opencode_config = OsStr::new(opencode::INLINE_CONFIG);
        for (kind, id, upstream) in [
            (
                ProviderKind::Custom,
                "alc-metrics-fixture",
                "https://gateway.example.com/api/v1",
            ),
            (
                ProviderKind::Openrouter,
                "openrouter",
                "https://openrouter.ai/api/v1",
            ),
        ] {
            let fixture = Fixture::new(kind, true);
            let mut spec = fixture.build(Agent::Kilo, &[]);
            let before = spec.clone();
            let mut expected = opencode_document(&spec).unwrap();
            let original = expected
                .pointer(&opencode_pointer(id))
                .and_then(Value::as_str)
                .map(str::to_owned);
            // The built-in provider's plan also reads the host's environment,
            // so its patch is written out, as in the OpenCode test above.
            let route = if kind == ProviderKind::Custom {
                plan(&spec, &fixture.store).unwrap()
            } else {
                ForwardPlan {
                    upstream: upstream.to_owned(),
                    key_digests: vec![key_digest(KEY)],
                    patch: EndpointPatch::OpenCodeConfig {
                        pointer: opencode_pointer(id),
                        original,
                    },
                    durable: false,
                    coverage_reason: None,
                }
            };
            assert_eq!(route.upstream, upstream);
            assert_eq!(route.key_digests, vec![key_digest(KEY)]);
            assert_eq!(spec, before);
            apply(&mut spec, LOCAL, &route).unwrap();
            if kind == ProviderKind::Custom {
                expected["provider"][id]["options"]["baseURL"] = json!(LOCAL);
            } else {
                expected["provider"] = json!({ id: { "options": { "baseURL": LOCAL } } });
            }
            assert_eq!(opencode_document(&spec).unwrap(), expected);
            assert!(!spec.env.contains_key(opencode_config));
            spec.env
                .insert(kilo_config.to_owned(), before.env[kilo_config].clone());
            assert_eq!(spec, before);
        }
    }

    #[test]
    fn kilo_refusals_name_kilo_and_an_agent_without_the_seam_is_left_alone() {
        let fixture = Fixture::new(ProviderKind::Custom, true);
        let spec = fixture.build(Agent::Kilo, &["--model", "other/model"]);
        let error = plan(&spec, &fixture.store).unwrap_err().to_string();
        assert!(error.contains("Kilo's model argument selects a different provider"));
        let route = plan(&fixture.build(Agent::Kilo, &[]), &fixture.store).unwrap();
        // A patch for an agent without an inline config changes nothing.
        let mut other = fixture.build(Agent::Crush, &[]);
        let before = other.clone();
        assert!(apply(&mut other, LOCAL, &route).is_err());
        assert_eq!(other, before);
    }

    #[test]
    fn openhands_patch_changes_only_the_base_url() {
        for (protocol, upstream) in [
            (Protocol::OpenaiChat, "https://gateway.example.com/api/v1"),
            (
                Protocol::OpenaiResponses,
                "https://gateway.example.com/api/v1",
            ),
            (
                Protocol::AnthropicMessages,
                "https://gateway.example.com/anthropic",
            ),
        ] {
            let mut fixture = Fixture::new(ProviderKind::Custom, true);
            let provider = fixture.store.config.providers.get_mut(PROFILE).unwrap();
            provider.protocol = protocol;
            // LiteLLM adds /v1/messages, so the adapter drops this /v1.
            provider.anthropic_base_url =
                Some("https://gateway.example.com/anthropic/v1/".to_owned());
            let mut spec = fixture.build(Agent::Openhands, &["-t", "work"]);
            let before = spec.clone();
            let route = plan(&spec, &fixture.store).unwrap();
            assert_eq!(route.upstream, upstream);
            assert_eq!(spec, before);
            apply(&mut spec, LOCAL, &route).unwrap();
            assert_eq!(env_text(&spec, "LLM_BASE_URL").unwrap(), Some(LOCAL));
            spec.env.insert(
                OsString::from("LLM_BASE_URL"),
                before.env[OsStr::new("LLM_BASE_URL")].clone(),
            );
            assert_eq!(spec, before);
        }
    }

    #[test]
    fn vibe_patch_changes_only_the_address_of_alcs_one_provider() {
        for (protocol, upstream) in [
            (Protocol::OpenaiChat, "https://gateway.example.com/api/v1"),
            (
                Protocol::AnthropicMessages,
                "https://gateway.example.com/anthropic",
            ),
        ] {
            let mut fixture = Fixture::new(ProviderKind::Custom, true);
            let provider = fixture.store.config.providers.get_mut(PROFILE).unwrap();
            provider.protocol = protocol;
            // Vibe adds /v1 to an Anthropic address, so the adapter drops it.
            provider.anthropic_base_url =
                Some("https://gateway.example.com/anthropic/v1/".to_owned());
            let mut spec = fixture.build(Agent::Vibe, &[]);
            let before = spec.clone();
            let route = plan(&spec, &fixture.store).unwrap();
            assert_eq!(route.upstream, upstream);
            assert_eq!(route.key_digests, vec![key_digest(KEY)]);
            assert_eq!(spec, before);
            let wire = serde_json::to_string(&route).unwrap();
            assert!(!wire.contains(KEY));
            let mut expected = vibe_providers(&spec).unwrap();
            apply(&mut spec, LOCAL, &serde_json::from_str(&wire).unwrap()).unwrap();
            expected[0]["api_base"] = json!(LOCAL);
            assert_eq!(vibe_providers(&spec).unwrap(), expected);
            let providers = OsStr::new(vibe::PROVIDERS);
            spec.env
                .insert(providers.to_owned(), before.env[providers].clone());
            assert_eq!(spec, before);
        }
    }

    #[test]
    fn vibe_with_a_changed_provider_list_is_refused_and_left_alone() {
        let fixture = Fixture::new(ProviderKind::Custom, true);
        let built = fixture.build(Agent::Vibe, &[]);
        let route = plan(&built, &fixture.store).unwrap();
        let entry = vibe_providers(&built).unwrap()[0].clone();
        let mut moved = entry.clone();
        moved["api_base"] = json!("https://user.example.com");
        let mut renamed = entry.clone();
        renamed["name"] = json!("other");
        for list in [
            json!([moved]),
            json!([renamed]),
            json!([entry, entry]),
            json!([]),
            json!({}),
        ] {
            let mut spec = built.clone();
            spec.env.insert(
                OsString::from(vibe::PROVIDERS),
                OsString::from(list.to_string()),
            );
            let before = spec.clone();
            assert!(plan(&spec, &fixture.store).is_err());
            assert!(apply(&mut spec, LOCAL, &route).is_err());
            assert_eq!(spec, before);
        }
        let mut other = fixture.build(Agent::Crush, &[]);
        let before = other.clone();
        assert!(apply(&mut other, LOCAL, &route).is_err());
        assert_eq!(other, before);
    }

    #[test]
    fn vibe_with_a_model_that_can_belong_to_a_saved_provider_is_unavailable() {
        let fixture = Fixture::new(ProviderKind::Custom, true);
        for args in [
            &["-p", "work", "--model", "saved"][..],
            &["--model=saved"],
            &["--model", "alc", "--model", "saved"],
        ] {
            let error = plan(&fixture.build(Agent::Vibe, args), &fixture.store)
                .unwrap_err()
                .to_string();
            assert!(error.contains("can select another provider"), "{args:?}");
        }
        for args in [&["--model", "alc"][..], &["-p", "work"], &["--", "--model"]] {
            assert!(
                plan(&fixture.build(Agent::Vibe, args), &fixture.store).is_ok(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_resumed_session_that_can_keep_another_model_is_named_in_the_coverage() {
        let fixture = Fixture::new(ProviderKind::Custom, true);
        let reason = |agent, args: &[&str]| {
            plan(&fixture.build(agent, args), &fixture.store)
                .unwrap()
                .coverage_reason
        };
        let model = format!("{}/model", opencode_id(ProviderKind::Custom, PROFILE));
        for (agent, product) in [(Agent::Opencode, "OpenCode"), (Agent::Kilo, "Kilo")] {
            for args in [
                &["run", "--continue", "work"][..],
                &["-c"],
                &["run", "--session=saved", "work"],
                &["-s", "saved"],
            ] {
                let text = reason(agent, args).unwrap();
                assert!(text.starts_with(product), "{text}");
                assert!(text.contains(model.trim_end_matches("model")), "{text}");
            }
            assert_eq!(reason(agent, &["run", "work"]), None);
            assert_eq!(
                reason(agent, &["run", "-c", "--model", &model, "work"]),
                None
            );
            assert_eq!(reason(agent, &["run", "--", "-c"]), None);
        }
        for args in [&["--resume", "saved"][..], &["--continue"], &["-c"]] {
            assert!(
                reason(Agent::Vibe, args)
                    .unwrap()
                    .contains("resumed session")
            );
        }
        assert_eq!(reason(Agent::Vibe, &["-p", "work"]), None);
    }

    #[test]
    fn openhands_without_its_override_or_with_another_address_is_unavailable() {
        let fixture = Fixture::new(ProviderKind::Custom, true);
        let built = fixture.build(Agent::Openhands, &[]);
        let mut saved = built.clone();
        saved.args.retain(|arg| arg != openhands::OVERRIDE);
        assert!(
            plan(&saved, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("not using alc's endpoint")
        );
        let mut moved = built.clone();
        moved.env.insert(
            OsString::from("LLM_BASE_URL"),
            OsString::from("https://user.example.com"),
        );
        assert!(plan(&moved, &fixture.store).is_err());
        let route = plan(&built, &fixture.store).unwrap();
        let before = moved.clone();
        assert!(apply(&mut moved, LOCAL, &route).is_err());
        assert_eq!(moved, before);
    }

    #[test]
    fn copilot_and_qwen_patch_only_the_endpoint_not_auth_or_protocol() {
        for agent in [Agent::Copilot, Agent::Qwen] {
            for kind in [ProviderKind::Anthropic, ProviderKind::Openai] {
                let fixture = Fixture::new(kind, true);
                let mut spec = fixture.build(agent, &["--model", "user-model"]);
                let before = spec.clone();
                let route = plan(&spec, &fixture.store).unwrap();
                let EndpointPatch::Environment { name, .. } = &route.patch else {
                    panic!("env patch")
                };
                let mut expected = before;
                expected
                    .env
                    .insert(OsString::from(name), OsString::from(LOCAL));
                apply(&mut spec, LOCAL, &route).unwrap();
                assert_eq!(spec, expected);
            }
        }
    }

    #[test]
    fn qwen_explicit_auth_type_and_google_native_branch_are_unavailable() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let spec = fixture.build(Agent::Qwen, &["--auth-type", "qwen-oauth"]);
        let before = spec.clone();
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("--auth-type")
        );
        assert_eq!(spec, before);
        let google = Fixture::new(ProviderKind::Google, true);
        let spec = google.build(Agent::Qwen, &[]);
        assert!(
            plan(&spec, &google.store)
                .unwrap_err()
                .to_string()
                .contains("Gemini")
        );
    }

    #[test]
    fn goose_chat_split_normalizes_original_base_and_keeps_auth_provider_model() {
        for (base, normalized) in [
            (
                "https://gateway.example.com/api/paas/v4",
                "https://gateway.example.com/api/paas/v4",
            ),
            (
                "https://gateway.example.com",
                "https://gateway.example.com/v1",
            ),
        ] {
            let mut fixture = Fixture::new(ProviderKind::Custom, true);
            fixture.provider_mut().base_url = Some(base.to_owned());
            fixture.provider_mut().protocol = Protocol::OpenaiChat;
            let mut spec = fixture.build(Agent::Goose, &["session"]);
            let before = spec.clone();
            let route = plan(&spec, &fixture.store).unwrap();
            assert_eq!(route.upstream, normalized);
            let mut expected = before;
            expected.env.insert(
                OsString::from("OPENAI_HOST"),
                OsString::from("http://127.0.0.1:34567"),
            );
            expected.env.insert(
                OsString::from("OPENAI_BASE_PATH"),
                OsString::from("cap/fixture-capability/chat/completions"),
            );
            apply(&mut spec, LOCAL, &route).unwrap();
            assert_eq!(spec, expected);
        }
    }

    #[test]
    fn goose_split_chat_query_and_fragment_are_refused_without_reinterpretation() {
        for endpoint in [
            "https://gateway.example.com/v1?key=never-echo-this",
            "https://gateway.example.com/v1#never-echo-this",
            "https://gateway.example.com?key=never-echo-this",
        ] {
            let mut fixture = Fixture::new(ProviderKind::Custom, true);
            fixture.provider_mut().base_url = Some(endpoint.to_owned());
            fixture.provider_mut().protocol = Protocol::OpenaiChat;
            let spec = fixture.build(Agent::Goose, &["session"]);
            let before = spec.clone();
            let error = plan(&spec, &fixture.store).unwrap_err().to_string();
            assert!(error.contains("--metrics"));
            assert!(error.contains("query or fragment"));
            assert!(!error.contains("never-echo-this"));
            assert_eq!(spec, before);
        }
    }

    #[test]
    fn goose_anthropic_host_changes_only_endpoint_and_native_integrations_fail() {
        let mut fixture = Fixture::new(ProviderKind::Anthropic, true);
        fixture.provider_mut().base_url = Some("https://gateway.example.com/anthropic".to_owned());
        let mut spec = fixture.build(Agent::Goose, &[]);
        let route = plan(&spec, &fixture.store).unwrap();
        let mut expected = spec.clone();
        expected
            .env
            .insert(OsString::from("ANTHROPIC_HOST"), OsString::from(LOCAL));
        apply(&mut spec, LOCAL, &route).unwrap();
        assert_eq!(spec, expected);
        for kind in [ProviderKind::Openrouter, ProviderKind::Ollama] {
            let fixture = Fixture::new(kind, true);
            let spec = fixture.build(Agent::Goose, &[]);
            assert!(plan(&spec, &fixture.store).is_err());
        }
    }

    #[test]
    fn kimi_env_patch_rewrites_only_base_url_and_supports_keyless_profiles() {
        for (kind, with_key, expected_key) in [
            (ProviderKind::Openai, true, KEY),
            (ProviderKind::Moonshot, true, KEY),
            (ProviderKind::Anthropic, true, KEY),
            (ProviderKind::Ollama, false, "alc"),
        ] {
            let fixture = Fixture::new(kind, with_key);
            let mut spec = fixture.build(Agent::Kimi, &[]);
            let before = spec.clone();
            let route = plan(&spec, &fixture.store).unwrap();
            assert_eq!(route.key_digests, vec![key_digest(expected_key)]);
            assert!(!serde_json::to_string(&route).unwrap().contains(KEY));
            assert_eq!(spec, before);
            assert!(matches!(
                &route.patch,
                EndpointPatch::Environment { name, .. } if name == "KIMI_MODEL_BASE_URL"
            ));
            apply(&mut spec, LOCAL, &route).unwrap();
            assert_eq!(
                spec.env.get(OsStr::new("KIMI_MODEL_BASE_URL")),
                Some(&OsString::from(LOCAL))
            );
            assert_eq!(
                spec.env.get(OsStr::new("KIMI_MODEL_PROVIDER_TYPE")),
                before.env.get(OsStr::new("KIMI_MODEL_PROVIDER_TYPE"))
            );
            assert_eq!(
                spec.env.get(OsStr::new("KIMI_MODEL_NAME")),
                before.env.get(OsStr::new("KIMI_MODEL_NAME"))
            );
            assert_eq!(
                spec.env.get(OsStr::new("KIMI_MODEL_API_KEY")),
                before.env.get(OsStr::new("KIMI_MODEL_API_KEY"))
            );
            assert!(spec.file_setup.is_empty());
            assert_eq!(spec.args, before.args);
            assert_eq!(spec.secret_values, before.secret_values);
        }
    }

    #[test]
    fn kimi_model_alias_is_unavailable_and_pi_shared_config_is_deferred() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        for flag in ["-m", "--model"] {
            let spec = fixture.build(Agent::Kimi, &[flag, "my-alias"]);
            let err = plan(&spec, &fixture.store).unwrap_err().to_string();
            assert!(err.contains("config.toml"), "{flag}: {err}");
        }
        // Legacy wire variant still decodes, and applying it fails clearly.
        let legacy: ForwardPlan = serde_json::from_str(
            r#"{"upstream":"https://api.openai.com/v1","key_digests":[],"patch":{"KimiConfig":{"file":0,"path":"x.toml","fields":["providers","alc-x","base_url"],"original":"https://api.openai.com/v1"}},"durable":false}"#,
        )
        .unwrap();
        let mut spec = fixture.build(Agent::Kimi, &[]);
        assert!(
            apply(&mut spec, LOCAL, &legacy)
                .unwrap_err()
                .to_string()
                .contains("no longer supported")
        );

        let spec = fixture.build(Agent::Pi, &[]);
        let before = spec.clone();
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("persistent shared models.json")
        );
        assert_eq!(spec, before);

        let spec = fixture.build(Agent::Aider, &[]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Aider yet")
        );

        let spec = fixture.build(Agent::Cline, &[]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Cline CLI yet")
        );

        let spec = fixture.build(Agent::Hermes, &[]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Hermes Agent yet")
        );

        let spec = fixture.build(Agent::Junie, &[]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Junie CLI yet")
        );

        let spec = fixture.build(Agent::Grok, &[]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Grok Build yet")
        );

        let spec = fixture.build(Agent::Crush, &[]);
        assert!(
            plan(&spec, &fixture.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Crush yet")
        );

        let google = Fixture::new(ProviderKind::Google, true);
        let spec = google.build(Agent::Gemini, &[]);
        assert!(
            plan(&spec, &google.store)
                .unwrap_err()
                .to_string()
                .contains("unavailable for Gemini CLI yet")
        );
    }

    #[test]
    fn keyless_sdk_placeholder_and_real_key_on_auth_none_follow_actual_launch() {
        let fixture = Fixture::new(ProviderKind::Custom, false);
        let mut spec = fixture.build(Agent::Qwen, &[]);
        let route = plan(&spec, &fixture.store).unwrap();
        assert_eq!(route.key_digests, vec![key_digest("alc")]);
        apply(&mut spec, LOCAL, &route).unwrap();
        assert_eq!(env_text(&spec, "OPENAI_API_KEY").unwrap(), Some("alc"));

        let fixture = Fixture::new(ProviderKind::Custom, true);
        assert_eq!(
            fixture.store.config.providers[PROFILE].auth,
            AuthStyle::None
        );
        let spec = fixture.build(Agent::Codex, &["--config", HTTP_ONLY]);
        let route = plan(&spec, &fixture.store).unwrap();
        assert_eq!(route.key_digests, vec![key_digest(KEY)]);
    }

    #[test]
    fn stale_endpoint_patch_and_non_loopback_target_leave_spec_unchanged() {
        let fixture = Fixture::new(ProviderKind::Openai, true);
        let mut spec = fixture.build(Agent::Copilot, &[]);
        let route = plan(&spec, &fixture.store).unwrap();
        let before = spec.clone();
        assert!(apply(&mut spec, "https://outside.example.com/cap/token", &route).is_err());
        assert_eq!(spec, before);
        spec.env.insert(
            OsString::from("COPILOT_PROVIDER_BASE_URL"),
            OsString::from("https://user.example.com"),
        );
        let changed = spec.clone();
        assert!(apply(&mut spec, LOCAL, &route).is_err());
        assert_eq!(spec, changed);
    }
}
