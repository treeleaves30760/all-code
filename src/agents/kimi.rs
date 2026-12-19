use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context, Result};

use crate::config::{AuthStyle, Provider, ProviderKind, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, anthropic_shaped, bridge_plan, key_or_error,
};

/// Kimi Code CLI 2.x (the `kimi` binary from `@moonshot-ai/kimi-code`) creates
/// an in-memory provider for the current run when `KIMI_MODEL_NAME`,
/// `KIMI_MODEL_PROVIDER_TYPE`, `KIMI_MODEL_BASE_URL`, and `KIMI_MODEL_API_KEY`
/// are set, without writing any file and while leaving `~/.kimi-code/config.toml`
/// untouched for every other setting.
///
/// alc deliberately does not pass `--model`: in Kimi Code CLI, `-m`/`--model`
/// selects a named alias from the user's `config.toml` rather than a raw model
/// ID, and wins over `KIMI_MODEL_*`. Any user-supplied `-m`/`--model` in
/// `passthrough` is forwarded verbatim so Kimi's own precedence rule applies.
pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Responses)? {
        spec.bridge = Some(plan);
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    let (provider_type, base_url) = provider_entry(profile_name, provider)?;
    let api_key = if provider.auth == AuthStyle::None {
        "alc".to_owned()
    } else {
        key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?
    };
    let model = overrides.model.as_deref().unwrap_or(&provider.model);

    set_kimi_env(spec, provider_type, &base_url, &api_key, model);
    spec.args.extend_from_slice(passthrough);
    Ok(())
}

/// Wires the bundled Codex bridge (listening on `base_url`) into Kimi Code CLI
/// as an `openai_responses` provider through `KIMI_MODEL_*`.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    set_kimi_env(
        spec,
        "openai_responses",
        &format!("{base_url}/v1"),
        token,
        &plan.model,
    );
    Ok(())
}

fn set_kimi_env(
    spec: &mut LaunchSpec,
    provider_type: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
) {
    spec.env
        .insert(OsString::from("KIMI_MODEL_NAME"), OsString::from(model));
    spec.env.insert(
        OsString::from("KIMI_MODEL_PROVIDER_TYPE"),
        OsString::from(provider_type),
    );
    spec.env.insert(
        OsString::from("KIMI_MODEL_BASE_URL"),
        OsString::from(base_url),
    );
    spec.set_secret_env("KIMI_MODEL_API_KEY", api_key);
}

/// Provider wire type and base URL for Kimi Code CLI 2.x: Anthropic-shaped
/// profiles use `anthropic` over the Anthropic base URL; OpenAI uses
/// `openai_responses`; Moonshot uses `kimi`; every other chat-speaking profile
/// uses `openai`.
fn provider_entry(profile_name: &str, provider: &Provider) -> Result<(&'static str, String)> {
    if anthropic_shaped(provider) {
        let base_url = provider
            .effective_anthropic_base_url()
            .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?
            .to_owned();
        Ok(("anthropic", base_url))
    } else if provider.kind == ProviderKind::Openai {
        let base_url = provider
            .effective_base_url()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?
            .to_owned();
        Ok(("openai_responses", base_url))
    } else if provider.kind == ProviderKind::Moonshot {
        let base_url = provider
            .effective_base_url()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?
            .to_owned();
        Ok(("kimi", base_url))
    } else {
        let base_url = provider
            .effective_base_url()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?
            .to_owned();
        Ok(("openai", base_url))
    }
}

/// How much of a resolved `kimi` executable is read to tell which CLI it is.
/// A console script written by pip, uv or pipx is a few hundred bytes.
#[cfg_attr(not(unix), allow(dead_code))]
const LAUNCHER_HEAD: u64 = 1024;

/// Whether the first bytes of a resolved `kimi` executable are the archived
/// Python CLI's launcher.
///
/// The archived `kimi-cli` ignores `KIMI_MODEL_*` and starts on its own
/// configured provider, which would send the user's code to a different
/// endpoint than the one alc selected. Its launcher is a script that imports
/// the `kimi_cli` module. The interpreter line cannot be relied on alone: uv
/// and pip write `#!/bin/sh` followed by a line that execs Python when the
/// interpreter's path is long or has a space in it, which is what a uv tool
/// install produces. A script whose interpreter line names Python is refused
/// too: Kimi Code CLI is a Node program or a native binary, never that.
#[cfg_attr(not(unix), allow(dead_code))]
fn is_archived_python_script(head: &[u8]) -> bool {
    let Some(rest) = head.strip_prefix(b"#!") else {
        return false;
    };
    let text = String::from_utf8_lossy(rest);
    if text.contains("kimi_cli") {
        return true;
    }
    text.lines()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .contains("python")
}

/// Refuses the archived Python `kimi-cli` before launching Kimi on Unix.
///
/// Windows has no cheap equivalent to inspecting a shebang without executing
/// the binary, so no check is performed there.
#[cfg(unix)]
pub(crate) fn reject_archived_cli(program: &Path) -> Result<()> {
    use std::io::Read;

    let target = std::fs::canonicalize(program).unwrap_or_else(|_| program.to_path_buf());
    let Ok(file) = std::fs::File::open(&target) else {
        return Ok(());
    };
    let mut head = Vec::with_capacity(LAUNCHER_HEAD as usize);
    if file.take(LAUNCHER_HEAD).read_to_end(&mut head).is_err() {
        return Ok(());
    }
    if is_archived_python_script(&head) {
        anyhow::bail!(
            "{} is the archived Kimi CLI (kimi-cli), which does not read the endpoint alc \
             selects and would start on its own configured provider; install Kimi Code CLI \
             with `npm i -g @moonshot-ai/kimi-code`, or set ALC_KIMI_BIN to another `kimi`",
            program.display()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn reject_archived_cli(_program: &Path) -> Result<()> {
    // Windows has no cheap equivalent to inspecting a shebang without executing
    // the binary.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsStr;
    use std::path::PathBuf;

    use crate::config::{Agent, Config, Credentials, ReasoningEffort};
    use crate::launch::{self, BridgeApi};
    use crate::model_catalog::ModelCatalog;

    fn store(config: Config, credentials: Credentials) -> Store {
        Store {
            dir: PathBuf::from("test"),
            config,
            credentials,
        }
    }

    fn env_value(spec: &LaunchSpec, name: &str) -> Option<String> {
        spec.env
            .get(OsStr::new(name))
            .map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn openai_kind_sets_openai_responses_env_and_secret_key() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openai".into(), "sk-test-secret-key".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Kimi,
            Some("openai"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(spec.file_setup.is_empty());
        assert!(spec.args.is_empty());
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_PROVIDER_TYPE").as_deref(),
            Some("openai_responses")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_BASE_URL").as_deref(),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_NAME").as_deref(),
            Some("gpt-6.1-sol")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_API_KEY").as_deref(),
            Some("sk-test-secret-key")
        );
        assert!(spec.secret_env.contains(OsStr::new("KIMI_MODEL_API_KEY")));
        assert!(
            spec.secret_values
                .iter()
                .any(|value| value == "sk-test-secret-key")
        );
    }

    #[test]
    fn anthropic_kind_uses_anthropic_type_and_base_url() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("anthropic".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Kimi,
            Some("anthropic"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(spec.file_setup.is_empty());
        assert!(spec.args.is_empty());
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_PROVIDER_TYPE").as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_BASE_URL").as_deref(),
            Some("https://api.anthropic.com")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_NAME").as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_API_KEY").as_deref(),
            Some("secret")
        );
    }

    #[test]
    fn moonshot_kind_uses_kimi_type_and_base_url() {
        let mut config = Config::default();
        config
            .providers
            .insert("ms".into(), Provider::for_kind(ProviderKind::Moonshot));
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("ms".into(), "secret".into());
        let spec = launch::build(
            &store(config, credentials),
            Agent::Kimi,
            Some("ms"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(spec.file_setup.is_empty());
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_PROVIDER_TYPE").as_deref(),
            Some("kimi")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_BASE_URL").as_deref(),
            Some("https://api.moonshot.ai/v1")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_API_KEY").as_deref(),
            Some("secret")
        );
    }

    #[test]
    fn other_chat_providers_use_openai_type_and_chat_base_url() {
        let mut config = Config::default();
        config
            .providers
            .insert("ds".into(), Provider::for_kind(ProviderKind::Deepseek));
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("ds".into(), "secret".into());
        let spec = launch::build(
            &store(config, credentials),
            Agent::Kimi,
            Some("ds"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(spec.file_setup.is_empty());
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_BASE_URL").as_deref(),
            Some("https://api.deepseek.com/v1")
        );
    }

    #[test]
    fn keyless_provider_uses_alc_placeholder_key() {
        let spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Kimi,
            Some("ollama"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(spec.file_setup.is_empty());
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_API_KEY").as_deref(),
            Some("alc")
        );
        assert!(spec.secret_env.contains(OsStr::new("KIMI_MODEL_API_KEY")));
    }

    #[test]
    fn model_override_wins_and_passthrough_including_dash_m_is_preserved_verbatim() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openai".into(), "secret".into());
        let passthrough = [
            OsString::from("-m"),
            OsString::from("my-alias"),
            OsString::from("-p"),
            OsString::from("hi"),
        ];
        let overrides = LaunchOverrides {
            model: Some("custom-model".into()),
            ..LaunchOverrides::default()
        };
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Kimi,
            Some("openai"),
            &passthrough,
            &overrides,
        )
        .unwrap();

        assert_eq!(
            env_value(&spec, "KIMI_MODEL_NAME").as_deref(),
            Some("custom-model")
        );
        assert_eq!(spec.args, passthrough);
        assert!(!spec.args.iter().any(|arg| arg == "secret"));
    }

    #[test]
    fn codex_bridge_sets_nothing_in_build_and_four_env_vars_in_apply_bridge() {
        let overrides = LaunchOverrides {
            model: Some("gpt-5.6-terra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        };
        let passthrough = [OsString::from("some-positional")];
        let mut spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Kimi,
            Some("codex"),
            &passthrough,
            &overrides,
        )
        .unwrap();
        let plan = spec.bridge.clone().expect("codex bridge plan");
        assert_eq!(plan.api, BridgeApi::Responses);
        assert_eq!(plan.model, "gpt-5.6-terra");
        assert!(spec.file_setup.is_empty());
        assert_eq!(spec.args, vec![OsString::from("some-positional")]);
        for name in [
            "KIMI_MODEL_NAME",
            "KIMI_MODEL_PROVIDER_TYPE",
            "KIMI_MODEL_BASE_URL",
            "KIMI_MODEL_API_KEY",
        ] {
            assert!(
                env_value(&spec, name).is_none(),
                "{name} must not be set in build() for a bridged launch"
            );
        }

        super::apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();

        assert!(spec.file_setup.is_empty());
        assert_eq!(spec.args, vec![OsString::from("some-positional")]);
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_PROVIDER_TYPE").as_deref(),
            Some("openai_responses")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_BASE_URL").as_deref(),
            Some("http://127.0.0.1:9/v1")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_NAME").as_deref(),
            Some("gpt-5.6-terra")
        );
        assert_eq!(
            env_value(&spec, "KIMI_MODEL_API_KEY").as_deref(),
            Some("test-session")
        );
        assert!(spec.secret_env.contains(OsStr::new("KIMI_MODEL_API_KEY")));
    }

    #[test]
    fn archived_python_script_detection_refuses_the_python_launchers_only() {
        assert!(is_archived_python_script(
            b"#!/usr/bin/env python3\nimport sys\n"
        ));
        assert!(is_archived_python_script(
            b"#!/opt/homebrew/bin/python3.12\n"
        ));
        // What `uv tool install kimi-cli` writes: the interpreter line is
        // /bin/sh, and the second line execs Python.
        assert!(is_archived_python_script(
            b"#!/bin/sh\n'''exec' \"$(dirname -- \"$(realpath -- \"$0\")\")\"/'python' \"$0\" \"$@\"\n' '''\n\
              # -*- coding: utf-8 -*-\nimport sys\nfrom kimi_cli.__main__ import main\n"
        ));
        assert!(!is_archived_python_script(
            b"#!/usr/bin/env node\n// python"
        ));
        assert!(!is_archived_python_script(
            b"#!/bin/sh\nexec node \"$(dirname \"$0\")/../lib/kimi-code/main.mjs\" \"$@\"\n"
        ));
        assert!(!is_archived_python_script(b"\x7fELF\x02\x01\x01\x00"));
        assert!(!is_archived_python_script(b"\xcf\xfa\xed\xfe"));
        assert!(!is_archived_python_script(b""));
    }

    #[cfg(unix)]
    #[test]
    fn reject_archived_cli_checks_files_and_symlinks_and_allows_missing_or_node() {
        let dir = tempfile::tempdir().unwrap();
        let py = dir.path().join("kimi-py");
        std::fs::write(&py, "#!/usr/bin/env python3\nprint('old')\n").unwrap();
        let err = reject_archived_cli(&py).unwrap_err().to_string();
        assert!(
            err.contains("kimi-cli")
                && err.contains("@moonshot-ai/kimi-code")
                && err.contains("ALC_KIMI_BIN"),
            "{err}"
        );

        let link = dir.path().join("kimi-link");
        std::os::unix::fs::symlink(&py, &link).unwrap();
        assert!(reject_archived_cli(&link).is_err());

        let node = dir.path().join("kimi-node");
        std::fs::write(&node, "#!/usr/bin/env node\nconsole.log('ok')\n").unwrap();
        assert!(reject_archived_cli(&node).is_ok());

        let empty = dir.path().join("kimi-empty");
        std::fs::write(&empty, "").unwrap();
        assert!(reject_archived_cli(&empty).is_ok());

        assert!(reject_archived_cli(&dir.path().join("does-not-exist")).is_ok());
    }
}
