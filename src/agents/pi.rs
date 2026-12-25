use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use semver::Version;
use serde_json::{Value, json};

use crate::config::{AuthStyle, Provider, ProviderKind, ReasoningEffort, Store};
use crate::launch::{
    BridgeApi, BridgePlan, FileSetup, LaunchOverrides, LaunchSpec, bridge_plan, has_model_override,
    has_option, key_or_error, openai_style_base_url,
};

const PACKAGES: [&str; 2] = [
    "@earendil-works/pi-coding-agent",
    "@mariozechner/pi-coding-agent",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyStyle {
    Bare,
    Dollar,
}

impl KeyStyle {
    fn for_version(version: Option<&str>) -> Self {
        let version = version.and_then(|s| Version::parse(s.strip_prefix('v').unwrap_or(s)).ok());
        if version.is_some_and(|v| v.cmp_precedence(&Version::new(0, 77, 0)).is_lt()) {
            Self::Bare
        } else {
            Self::Dollar
        }
    }

    /// Plans use modern `$NAME` references. Earlier Pi looks up the whole
    /// string as an environment variable name. Never substitute its value.
    pub(crate) fn apply(self, spec: &mut LaunchSpec) {
        if self == Self::Dollar {
            return;
        }
        for setup in &mut spec.file_setup {
            if let FileSetup::UpsertJson { pointer, value, .. } = setup
                && pointer == "providers"
                && let Some(name) = value["apiKey"].as_str().and_then(|s| s.strip_prefix('$'))
            {
                value["apiKey"] = Value::String(name.to_owned());
            }
        }
    }
}

/// Checked at each launch, so a dry run never starts a wrapper or a version
/// manager. Nothing is remembered between launches: a hub outlives an
/// upgrade of Pi, and a stale answer would send the wrong form.
///
/// `cwd` is the session's directory when a hub launches it. A version
/// manager's shim chooses Pi by directory, so the question has to be asked
/// where the session will run.
pub(crate) fn finish_for_binary(spec: &mut LaunchSpec, program: &Path, cwd: Option<&Path>) {
    if cfg!(test) || spec.secret_env.is_empty() {
        return;
    }
    let version = package_version(program).or_else(|| {
        let (status, stdout, stderr) =
            super::version_output(program, Duration::from_secs(2), cwd, true)?;
        if !status.success() {
            return None;
        }
        printed_version(&stdout, &stderr)
    });
    KeyStyle::for_version(version.as_deref()).apply(spec);
}

/// Pi's version in what `pi --version` printed. Pi 1.x prints `1.11.0` on
/// stdout. Pi before 0.77.0 prints it on stderr. Either way it stands alone
/// on its line, while a version manager's notice (`Now using node
/// v20.19.0`) has other words around its version. So a line that is only
/// a version wins, on either stream. Failing that, the last word that
/// reads as one, since notices come before the program's own output.
fn printed_version(stdout: &str, stderr: &str) -> Option<String> {
    fn reads(word: &str) -> bool {
        Version::parse(word.strip_prefix('v').unwrap_or(word)).is_ok()
    }
    fn alone(text: &str) -> Option<&str> {
        text.lines().rev().map(str::trim).find(|line| reads(line))
    }
    fn word(text: &str) -> Option<&str> {
        text.split_whitespace().rev().find(|word| reads(word))
    }
    alone(stdout)
        .or_else(|| alone(stderr))
        .or_else(|| word(stdout))
        .or_else(|| word(stderr))
        .map(str::to_owned)
}

/// npm links the executable into the package on Unix. A Windows .cmd
/// launcher typically sits beside node_modules instead.
fn package_version(program: &Path) -> Option<String> {
    let binary = program.canonicalize().ok()?;
    let dir = binary.parent()?;
    let ancestors = dir
        .ancestors()
        .take(5)
        .map(|path| path.join("package.json"));
    let modules = [
        Some(dir.join("node_modules")),
        dir.parent().map(|parent| parent.join("lib/node_modules")),
    ];
    let installed = modules.into_iter().flatten().flat_map(|root| {
        PACKAGES
            .into_iter()
            .map(move |name| root.join(name).join("package.json"))
    });
    ancestors.chain(installed).find_map(|path| {
        let manifest: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if !PACKAGES.contains(&manifest["name"].as_str()?) {
            return None;
        }
        manifest["version"].as_str().map(str::to_owned)
    })
}

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Responses)? {
        let (model, effort) = (plan.model.clone(), plan.effort);
        spec.bridge = Some(plan);
        inject_launch_args(spec, "alc-codex", &model, effort, passthrough);
        return Ok(());
    }

    let key = store.credentials.key_for(profile_name, provider);
    if provider.kind == ProviderKind::Anthropic
        && key.is_none()
        && provider.effective_anthropic_base_url().is_none_or(|url| {
            Some(url) == Provider::for_kind(provider.kind).effective_anthropic_base_url()
        })
    {
        // No stored key: rely on Pi's own `/login` (subscription) credentials
        // rather than writing a models.json entry that would go unused. That
        // login goes to Anthropic, so a profile with a gateway's address asks
        // for the gateway's key below.
        let model = overrides.model.as_deref().unwrap_or(&provider.model);
        let effort = overrides.reasoning_effort.or(provider.reasoning_effort);
        inject_launch_args(spec, "anthropic", model, effort, passthrough);
        return Ok(());
    }

    let (api, base_url) = provider_entry_url(profile_name, provider)?;
    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let effort = overrides.reasoning_effort.or(provider.reasoning_effort);

    let api_key_value = if provider.auth == AuthStyle::None {
        Value::String("alc".to_owned())
    } else {
        let key = key_or_error(profile_name, provider, key)?;
        spec.set_secret_env("ALC_PROVIDER_API_KEY", key);
        Value::String("$ALC_PROVIDER_API_KEY".to_owned())
    };

    let value = json!({
        "baseUrl": base_url,
        "api": api,
        "apiKey": api_key_value,
        "models": [{
            "id": model,
            "name": model,
            "reasoning": effort.is_some(),
        }],
    });
    let provider_id = format!("alc-{profile_name}");
    spec.file_setup.push(FileSetup::UpsertJson {
        path: agent_dir().join("models.json"),
        pointer: "providers".to_owned(),
        key: provider_id.clone(),
        value,
        cleanup: false,
    });

    inject_launch_args(spec, &provider_id, model, effort, passthrough);
    Ok(())
}

/// Wires the bundled Codex bridge (listening on `base_url`) into Pi's
/// `models.json` as a session-specific OpenAI-Responses provider, pinning every
/// offered model's context window (the one the profile chose) so Pi's own
/// picker can offer them.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    let models: Vec<Value> = if plan.options.is_empty() {
        vec![bridge_model_entry(
            &plan.model,
            &plan.model,
            plan.context_window,
        )]
    } else {
        plan.options
            .iter()
            .map(|model| bridge_model_entry(&model.id, &model.name, Some(model.context_window)))
            .collect()
    };

    // Pi reloads a shared models.json. The bound port distinguishes live
    // adapters, so another launch cannot redirect this provider on reload.
    // Each child can resolve only its own entry's credential.
    let port = reqwest::Url::parse(base_url)?
        .port_or_known_default()
        .context("Pi's session bridge needs a port")?;
    let provider = format!("alc-codex-{port}");
    let key_env = format!("ALC_BRIDGE_API_KEY_{port}");
    for index in 0..spec.args.len() {
        if spec.args[index] == "--provider=alc-codex" {
            spec.args[index] = format!("--provider={provider}").into();
            break;
        }
        if spec.args[index] == "--provider" {
            if let Some(value) = spec.args.get_mut(index + 1)
                && value == "alc-codex"
            {
                *value = provider.clone().into();
            }
            break;
        }
    }
    spec.set_secret_env(&key_env, token);
    let value = json!({
        "baseUrl": format!("{base_url}/v1"),
        "api": "openai-responses",
        "apiKey": format!("${key_env}"),
        "authHeader": true,
        "models": models,
    });
    spec.file_setup.push(FileSetup::UpsertJson {
        path: agent_dir().join("models.json"),
        pointer: "providers".to_owned(),
        key: provider,
        value,
        cleanup: true,
    });
    Ok(())
}

fn bridge_model_entry(id: &str, name: &str, context_window: Option<u64>) -> Value {
    let mut entry = json!({
        "id": id,
        "name": name,
        "reasoning": true,
    });
    if let Some(context_window) = context_window {
        entry["contextWindow"] = json!(context_window);
    }
    entry
}

/// Appends `--provider <id> --model <model>` and, when an effort is
/// configured, `--thinking <effort>` ahead of `passthrough` — each guarded so
/// an explicit passthrough flag is never duplicated.
fn inject_launch_args(
    spec: &mut LaunchSpec,
    provider_id: &str,
    model: &str,
    effort: Option<ReasoningEffort>,
    passthrough: &[OsString],
) {
    if !has_option(passthrough, "--provider", "--provider") {
        spec.args
            .extend([OsString::from("--provider"), OsString::from(provider_id)]);
    }
    if !has_model_override(passthrough) {
        spec.args
            .extend([OsString::from("--model"), OsString::from(model)]);
    }
    if !has_option(passthrough, "--thinking", "--thinking")
        && let Some(effort) = effort
    {
        spec.args.extend([
            OsString::from("--thinking"),
            OsString::from(effort.as_str()),
        ]);
    }
    spec.args.extend_from_slice(passthrough);
}

/// The `api` id and base URL for a non-bridge provider's `models.json` entry:
/// `Openai` kind speaks OpenAI Responses; any other chat-capable provider
/// (Ollama's `/v1` suffix included) speaks OpenAI Completions; everything
/// else falls back to Anthropic Messages.
fn provider_entry_url(profile_name: &str, provider: &Provider) -> Result<(&'static str, String)> {
    if provider.kind == ProviderKind::Openai {
        let base_url = provider
            .effective_base_url()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        Ok(("openai-responses", base_url.to_owned()))
    } else if provider.speaks_chat() {
        let base_url = openai_style_base_url(provider)
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        Ok(("openai-completions", base_url))
    } else {
        let base_url = provider
            .effective_anthropic_base_url()
            .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?;
        Ok(("anthropic-messages", base_url.to_owned()))
    }
}

/// `<PI_CODING_AGENT_DIR>` when set, else `<home>/.pi/agent`. Pure path
/// arithmetic; never touches disk itself.
#[cfg(not(test))]
pub(crate) fn agent_dir() -> PathBuf {
    configured_dir()
}

/// What this process's environment and home folder say (`config_path`).
#[cfg_attr(test, allow(dead_code))]
fn configured_dir() -> PathBuf {
    config_path(
        env::var_os("PI_CODING_AGENT_DIR"),
        crate::launch::home_dir(),
    )
}

/// Under test the directory is whatever the test running on this thread set
/// (`tests::with_agent_dir`), and otherwise the relative `.pi/agent` an unset
/// variable and no home give: no test reads the process's
/// `PI_CODING_AGENT_DIR`, which tests running beside it would see change, or
/// the real `~/.pi/agent` of whoever runs them. What production reads is
/// `config_path`, tested on its own.
#[cfg(test)]
pub(crate) fn agent_dir() -> PathBuf {
    tests::AGENT_DIR
        .with(|dir| dir.borrow().clone())
        .unwrap_or_else(|| config_path(None, None))
}

/// `PI_CODING_AGENT_DIR`'s value when it is set and not empty, else `home`'s
/// `.pi/agent` (relative when there is no home, as before).
fn config_path(variable: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    variable
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.unwrap_or_default().join(".pi/agent"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::Path;

    use crate::config::{Agent, Config, Credentials};
    use crate::launch;
    use crate::model_catalog::ModelCatalog;

    // The pi agent directory `agent_dir` gives the test running on this
    // thread; the relative `.pi/agent` unless it set one (`with_agent_dir`).
    // Per thread, so tests running side by side cannot see each other's, and
    // no test sets or reads the process's `PI_CODING_AGENT_DIR`.
    thread_local! {
        // Clippy's false positive on an initializer that is already const;
        // see `dashboard`'s thread_local.
        #[allow(
            clippy::missing_const_for_thread_local,
            reason = "false positive on an initializer that is already const"
        )]
        pub(super) static AGENT_DIR: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Runs `body` with `path` as the pi agent directory, for this thread.
    fn with_agent_dir<T>(path: &Path, body: impl FnOnce() -> T) -> T {
        AGENT_DIR.with(|dir| *dir.borrow_mut() = Some(path.to_owned()));
        let result = body();
        AGENT_DIR.with(|dir| *dir.borrow_mut() = None);
        result
    }

    fn store(config: Config, credentials: Credentials) -> Store {
        Store {
            dir: PathBuf::from("test"),
            config,
            credentials,
        }
    }

    fn option_value(args: &[OsString], name: &str) -> Option<String> {
        let index = args.iter().position(|arg| arg.to_string_lossy() == name)?;
        args.get(index + 1)
            .map(|value| value.to_string_lossy().into_owned())
    }

    /// Panics unless `spec` queued exactly one `UpsertJson` entry; returns its
    /// `(path, pointer, key, value)` for the caller to assert against.
    fn only_upsert(spec: &LaunchSpec) -> (PathBuf, String, String, Value) {
        match spec.file_setup.as_slice() {
            [
                FileSetup::UpsertJson {
                    path,
                    pointer,
                    key,
                    value,
                    ..
                },
            ] => (path.clone(), pointer.clone(), key.clone(), value.clone()),
            other => panic!("expected exactly one UpsertJson entry, got {other:?}"),
        }
    }

    #[test]
    fn pi_key_style_changes_at_0_77_0_and_defaults_to_modern() {
        for version in ["0.74.2", "0.76.9", "v0.74.2", "0.77.0-rc.1"] {
            assert_eq!(
                KeyStyle::for_version(Some(version)),
                KeyStyle::Bare,
                "{version}"
            );
        }
        for version in [
            Some("0.77.0"),
            Some("0.77.0+build"),
            Some("0.79.4"),
            Some("1.11.0"),
            Some("v1.2.3"),
            Some("garbage"),
            Some(""),
            None,
        ] {
            assert_eq!(
                KeyStyle::for_version(version),
                KeyStyle::Dollar,
                "{version:?}"
            );
        }
    }

    #[test]
    fn pi_printed_version_prefers_a_line_that_is_only_a_version() {
        for (stdout, stderr, expected) in [
            ("1.11.0\n", "", Some("1.11.0")),
            ("", "0.74.2\n", Some("0.74.2")),
            ("Pi v0.76.9\n", "", Some("v0.76.9")),
            (
                "0.74.2\nwarning: a newer release is available\n",
                "",
                Some("0.74.2"),
            ),
            ("node 22.18.0 is old\n0.74.2\n", "", Some("0.74.2")),
            // nvm's notice on stdout, old Pi's answer on stderr.
            (
                "Now using node v20.19.0 (npm v10.8.2)\n",
                "0.74.2\n",
                Some("0.74.2"),
            ),
            // The same notice on stderr, new Pi's answer on stdout.
            (
                "1.11.0\n",
                "Now using node v24.24.0 (npm v11.0.0)\n",
                Some("1.11.0"),
            ),
            // Nothing stands alone: the last word that reads as a version.
            ("mise 2026.1.0 runs Pi v0.76.9\n", "", Some("v0.76.9")),
            ("", "", None),
            ("no version here\n", "nor here\n", None),
        ] {
            assert_eq!(
                printed_version(stdout, stderr).as_deref(),
                expected,
                "{stdout:?} {stderr:?}"
            );
        }
    }

    fn write_package(dir: &Path, name: &str, version: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("package.json"),
            json!({"name": name, "version": version}).to_string(),
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn pi_package_lookup_follows_links_and_skips_unrelated_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("store/pi");
        write_package(&package, "@earendil-works/pi-coding-agent", "1.11.0");
        write_package(&package.join("dist"), "unrelated", "0.1.0");
        let target = package.join("dist/cli.js");
        fs::write(&target, "").unwrap();
        let binary = temp.path().join("pi");
        std::os::unix::fs::symlink(target, &binary).unwrap();
        assert_eq!(package_version(&binary).as_deref(), Some("1.11.0"));
    }

    #[test]
    fn pi_package_lookup_checks_both_npm_layouts_and_package_names() {
        for (layout, name) in [
            ("bin/node_modules", "@earendil-works/pi-coding-agent"),
            ("lib/node_modules", "@mariozechner/pi-coding-agent"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            fs::create_dir(temp.path().join("bin")).unwrap();
            let binary = temp.path().join("bin/pi.cmd");
            fs::write(&binary, "").unwrap();
            assert_eq!(package_version(&binary), None);
            let package = temp.path().join(layout).join(name);
            write_package(&package, "unrelated", "1.11.0");
            assert_eq!(package_version(&binary), None);
            write_package(&package, name, "0.74.2");
            assert_eq!(package_version(&binary).as_deref(), Some("0.74.2"));
        }
    }

    #[test]
    fn pi_entries_reference_only_the_environment_name_in_either_style() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "profile-secret".into());
        let store = store(Config::default(), credentials);
        let options = LaunchOverrides {
            model: Some("test-model".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..Default::default()
        };
        let build =
            |profile| launch::build(&store, Agent::Pi, Some(profile), &[], &options).unwrap();
        for (style, prefix) in [(KeyStyle::Bare, ""), (KeyStyle::Dollar, "$")] {
            let mut profile = build("openrouter");
            style.apply(&mut profile);
            let entry = only_upsert(&profile).3;
            assert_eq!(entry["apiKey"], format!("{prefix}ALC_PROVIDER_API_KEY"));
            assert!(!entry.to_string().contains("profile-secret"));

            let mut bridge = build("codex");
            let plan = bridge.bridge.clone().unwrap();
            apply_bridge(&mut bridge, "http://127.0.0.1:9001", "bridge-secret", &plan).unwrap();
            style.apply(&mut bridge);
            let entry = only_upsert(&bridge).3;
            assert_eq!(entry["apiKey"], format!("{prefix}ALC_BRIDGE_API_KEY_9001"));
            assert!(!entry.to_string().contains("bridge-secret"));

            let mut keyless = build("ollama");
            style.apply(&mut keyless);
            assert_eq!(only_upsert(&keyless).3["apiKey"], "alc");
        }
    }

    // (a) openrouter profile with a saved key.
    #[test]
    fn openrouter_upserts_models_json_and_injects_provider_args() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Pi,
            Some("openrouter"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            option_value(&spec.args, "--provider").as_deref(),
            Some("alc-openrouter")
        );
        assert_eq!(
            option_value(&spec.args, "--model").as_deref(),
            Some("anthropic/claude-sonnet-4.6")
        );
        assert!(
            option_value(&spec.args, "--thinking").is_none(),
            "openrouter has no configured reasoning effort by default"
        );
        assert_eq!(
            spec.env[OsStr::new("ALC_PROVIDER_API_KEY")],
            OsString::from("secret")
        );

        let (path, pointer, key, value) = only_upsert(&spec);
        assert_eq!(
            path.file_name().and_then(OsStr::to_str),
            Some("models.json")
        );
        assert_eq!(pointer, "providers");
        assert_eq!(key, "alc-openrouter");
        assert_eq!(
            value,
            json!({
                "baseUrl": "https://openrouter.ai/api/v1",
                "api": "openai-completions",
                "apiKey": "$ALC_PROVIDER_API_KEY",
                "models": [{
                    "id": "anthropic/claude-sonnet-4.6",
                    "name": "anthropic/claude-sonnet-4.6",
                    "reasoning": false,
                }],
            })
        );
    }

    // (b) ollama profile: openai-completions with a /v1 suffix and a literal key.
    #[test]
    fn ollama_uses_openai_completions_with_v1_suffix_and_literal_key() {
        let spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Pi,
            Some("ollama"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            option_value(&spec.args, "--provider").as_deref(),
            Some("alc-ollama")
        );
        assert_eq!(
            option_value(&spec.args, "--model").as_deref(),
            Some("qwen3-coder")
        );
        assert!(
            !spec.env.contains_key(OsStr::new("ALC_PROVIDER_API_KEY")),
            "AuthStyle::None must not require or set an API key"
        );

        let (_, _, _, value) = only_upsert(&spec);
        assert_eq!(value["api"], json!("openai-completions"));
        assert_eq!(value["baseUrl"], json!("http://localhost:11434/v1"));
        assert_eq!(value["apiKey"], json!("alc"));
        assert_eq!(value["models"][0]["reasoning"], json!(false));
    }

    // Openai kind maps to openai-responses, and a configured effort both
    // marks the model "reasoning": true and injects --thinking.
    #[test]
    fn openai_kind_uses_openai_responses_and_injects_thinking_when_effort_is_configured() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openai".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Pi,
            Some("openai"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        let (_, _, _, value) = only_upsert(&spec);
        assert_eq!(value["api"], json!("openai-responses"));
        assert_eq!(value["baseUrl"], json!("https://api.openai.com/v1"));
        assert_eq!(value["apiKey"], json!("$ALC_PROVIDER_API_KEY"));
        // The `openai` preset ships with GPT-6.1 Sol's low default effort.
        assert_eq!(value["models"][0]["reasoning"], json!(true));
        assert_eq!(
            option_value(&spec.args, "--thinking").as_deref(),
            Some("low")
        );
    }

    // Anthropic kind WITH a stored key takes the general path: it falls
    // through both the Openai and speaks_chat() branches to anthropic-messages.
    #[test]
    fn anthropic_with_a_stored_key_uses_anthropic_messages() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("anthropic".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Pi,
            Some("anthropic"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.env[OsStr::new("ALC_PROVIDER_API_KEY")],
            OsString::from("secret")
        );
        let (_, _, key, value) = only_upsert(&spec);
        assert_eq!(key, "alc-anthropic");
        assert_eq!(value["api"], json!("anthropic-messages"));
        assert_eq!(value["baseUrl"], json!("https://api.anthropic.com"));
        assert_eq!(value["apiKey"], json!("$ALC_PROVIDER_API_KEY"));
        assert_eq!(
            option_value(&spec.args, "--provider").as_deref(),
            Some("alc-anthropic")
        );
    }

    // Edge case: anthropic kind with no stored key relies on Pi's own /login.
    #[test]
    fn anthropic_without_a_stored_key_skips_models_json_and_uses_native_login() {
        let spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Pi,
            Some("anthropic"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(
            spec.file_setup.is_empty(),
            "no stored key means pi's own /login should be used, not a models.json entry"
        );
        assert!(!spec.env.contains_key(OsStr::new("ALC_PROVIDER_API_KEY")));
        assert_eq!(
            option_value(&spec.args, "--provider").as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            option_value(&spec.args, "--model").as_deref(),
            Some("sonnet")
        );
    }

    // Explicit passthrough flags win; alc must not inject a duplicate.
    #[test]
    fn explicit_passthrough_flags_are_not_duplicated() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openai".into(), "secret".into());
        let passthrough = [
            OsString::from("--provider"),
            OsString::from("custom"),
            OsString::from("--model"),
            OsString::from("o1"),
            OsString::from("--thinking"),
            OsString::from("low"),
        ];
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Pi,
            Some("openai"),
            &passthrough,
            &LaunchOverrides::default(),
        )
        .unwrap();

        let rendered = spec
            .args
            .iter()
            .map(|value| value.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(rendered, "--provider custom --model o1 --thinking low");
    }

    // (c) codex bridge: apply_bridge upserts alc-codex with the full catalog.
    #[test]
    fn codex_bridge_upserts_all_catalog_models_with_reasoning_and_context_window() {
        let overrides = LaunchOverrides {
            model: Some("gpt-5.6-terra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        };
        let mut spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Pi,
            Some("codex"),
            &[],
            &overrides,
        )
        .unwrap();
        let plan = spec.bridge.clone().expect("codex bridge plan");
        assert_eq!(plan.api, BridgeApi::Responses);
        assert_eq!(plan.model, "gpt-5.6-terra");

        // build() injects the launch args up front (port-independent).
        assert_eq!(
            option_value(&spec.args, "--provider").as_deref(),
            Some("alc-codex")
        );
        assert_eq!(
            option_value(&spec.args, "--model").as_deref(),
            Some("gpt-5.6-terra")
        );
        assert_eq!(
            option_value(&spec.args, "--thinking").as_deref(),
            Some("medium")
        );

        super::apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();

        let (_, pointer, key, value) = only_upsert(&spec);
        assert_eq!(pointer, "providers");
        assert_eq!(key, "alc-codex-9");
        assert_eq!(
            option_value(&spec.args, "--provider").as_deref(),
            Some(key.as_str())
        );
        assert_eq!(value["baseUrl"], json!("http://127.0.0.1:9/v1"));
        assert_eq!(value["api"], json!("openai-responses"));
        assert_eq!(value["apiKey"], json!("$ALC_BRIDGE_API_KEY_9"));
        assert_eq!(value["authHeader"], true);
        assert_eq!(spec.env[OsStr::new("ALC_BRIDGE_API_KEY_9")], "test-session");
        assert!(!value.to_string().contains("test-session"));

        let models = value["models"].as_array().expect("models array");
        assert_eq!(models.len(), 9);
        for model in models {
            assert_eq!(model["reasoning"], json!(true));
            assert!(model["contextWindow"].is_u64());
        }
        let ids: Vec<_> = models
            .iter()
            .map(|model| model["id"].as_str().unwrap())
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
    }

    // (d) PI_CODING_AGENT_DIR overrides `<home>/.pi/agent`. Tested on the
    // pure function production calls with the variable's value, so no test
    // sets the process's environment, which tests running beside it would
    // read.
    #[test]
    fn pi_coding_agent_dir_override_is_honored() {
        let home = PathBuf::from("home");
        assert_eq!(
            config_path(None, Some(home.clone())),
            home.join(".pi/agent"),
            "unset falls back to home/.pi/agent"
        );
        assert_eq!(
            config_path(Some(OsString::new()), Some(home.clone())),
            home.join(".pi/agent"),
            "empty counts as unset"
        );
        assert_eq!(
            config_path(Some(OsString::from("mine")), Some(home)),
            PathBuf::from("mine"),
            "the override is honored verbatim"
        );
        assert_eq!(config_path(None, None), PathBuf::from(".pi/agent"));
    }

    // (e) Building a spec (the dry-run path) never performs file I/O: writes
    // only happen in `launch::execute`, which this test never calls. The
    // directory in effect is this thread's (`with_agent_dir`).
    #[test]
    fn building_a_spec_never_writes() {
        let temp = tempfile::tempdir().unwrap();
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "secret".into());
        let spec = with_agent_dir(temp.path(), || {
            assert_eq!(agent_dir(), temp.path(), "this thread's directory");
            launch::build(
                &store(Config::default(), credentials),
                Agent::Pi,
                Some("openrouter"),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap()
        });
        let (path, ..) = only_upsert(&spec);
        assert_eq!(path, temp.path().join("models.json"));
        assert!(
            !temp.path().join("models.json").exists(),
            "building a spec must never perform file I/O; writes happen only in execute()"
        );
    }
}
