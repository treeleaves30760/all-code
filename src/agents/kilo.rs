use std::collections::BTreeMap;
use std::ffi::OsString;

use anyhow::Result;

use crate::agents::opencode;
use crate::config::{Agent, Provider, Store};
use crate::launch::{BridgePlan, LaunchOverrides, LaunchSpec};

pub(crate) const INLINE_CONFIG: &str = "KILO_CONFIG_CONTENT";
const NO_DAEMON: &str = "KILO_NO_DAEMON";

/// Kilo CLI (`@kilocode/cli`) is a fork of OpenCode that reads the same inline
/// JSON document from `KILO_CONFIG_CONTENT`.
///
/// When Kilo's background daemon is running, `kilo` attaches to it and ignores
/// the launching shell's `KILO_CONFIG_CONTENT`, silently falling back to Kilo's
/// hosted default model. `KILO_NO_DAEMON=1` opts out so every alc launch uses
/// its own environment on direct, shared, and bridged paths alike.
pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    opencode::build_with_env(
        spec,
        store,
        profile_name,
        provider,
        passthrough,
        overrides,
        INLINE_CONFIG,
        Agent::Kilo,
    )?;
    spec.env
        .insert(OsString::from(NO_DAEMON), OsString::from("1"));
    Ok(())
}

/// Wires the bundled Codex bridge into Kilo CLI through `KILO_CONFIG_CONTENT`
/// and ensures `KILO_NO_DAEMON=1` stays set.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    opencode::apply_bridge_with_env(spec, base_url, token, plan, INLINE_CONFIG)?;
    spec.env
        .insert(OsString::from(NO_DAEMON), OsString::from("1"));
    Ok(())
}

/// Sets one top-level key of Kilo's inline config, keeping every other key.
pub(crate) fn set_inline_key(env: &mut BTreeMap<OsString, OsString>, key: &str, value: &str) {
    opencode::set_inline_key_in(env, INLINE_CONFIG, key, value);
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsStr;
    use std::path::PathBuf;

    use serde_json::Value;

    use crate::config::{Config, Credentials, ProviderKind, ReasoningEffort};
    use crate::launch::{self, BridgeApi};
    use crate::model_catalog::ModelCatalog;

    fn store(config: Config, credentials: Credentials) -> Store {
        Store {
            dir: PathBuf::from("test"),
            config,
            credentials,
        }
    }

    #[test]
    fn build_sets_kilo_config_content_and_no_daemon_without_opencode_env() {
        let mut config = Config::default();
        config
            .providers
            .insert("ds".into(), Provider::for_kind(ProviderKind::Deepseek));
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("ds".into(), "sk-test-secret-key".into());

        let spec = launch::build(
            &store(config, credentials),
            Agent::Kilo,
            Some("ds"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.env.get(OsStr::new("KILO_NO_DAEMON")),
            Some(&OsString::from("1"))
        );
        assert!(!spec.env.contains_key(OsStr::new("OPENCODE_CONFIG_CONTENT")));
        let inline: Value =
            serde_json::from_str(&spec.env[OsStr::new(INLINE_CONFIG)].to_string_lossy()).unwrap();
        assert_eq!(
            inline["provider"]["alc-ds"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert!(spec.secret_env.contains(OsStr::new("ALC_PROVIDER_API_KEY")));
    }

    #[test]
    fn bridge_sets_no_daemon_in_both_build_and_apply_bridge() {
        let overrides = LaunchOverrides {
            model: Some("gpt-6.1-sol".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        };
        let mut spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Kilo,
            Some("codex"),
            &[],
            &overrides,
        )
        .unwrap();
        assert_eq!(
            spec.env.get(OsStr::new("KILO_NO_DAEMON")),
            Some(&OsString::from("1"))
        );

        let plan = spec.bridge.clone().expect("codex bridge plan");
        assert_eq!(plan.api, BridgeApi::Responses);
        spec.env.remove(OsStr::new("KILO_NO_DAEMON"));
        apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();

        assert_eq!(
            spec.env.get(OsStr::new("KILO_NO_DAEMON")),
            Some(&OsString::from("1"))
        );
        let inline: Value =
            serde_json::from_str(&spec.env[OsStr::new(INLINE_CONFIG)].to_string_lossy()).unwrap();
        assert_eq!(inline["model"], "alc-codex/gpt-6.1-sol");
        assert_eq!(inline["provider"]["alc-codex"]["npm"], "@ai-sdk/openai");
        assert_eq!(
            inline["provider"]["alc-codex"]["options"]["baseURL"],
            "http://127.0.0.1:9/v1"
        );
    }

    #[test]
    fn a_default_agent_survives_the_provider_config_written_after_it() {
        let mut env = BTreeMap::new();
        set_inline_key(&mut env, "default_agent", "plan");
        let mut spec = LaunchSpec::for_test();
        spec.agent = Agent::Kilo;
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
            serde_json::from_str(&spec.env[OsStr::new(INLINE_CONFIG)].to_string_lossy()).unwrap();
        assert_eq!(inline["default_agent"], "plan");
        assert_eq!(inline["model"], "alc-codex/gpt-6.1-sol");
        assert!(inline["provider"]["alc-codex"].is_object());
        assert_eq!(
            spec.env.get(OsStr::new("KILO_NO_DAEMON")),
            Some(&OsString::from("1"))
        );
    }

    #[test]
    fn binary_override_and_aliases_match_kilo() {
        assert_eq!("kilo".parse::<Agent>().unwrap(), Agent::Kilo);
        assert_eq!("kilocode".parse::<Agent>().unwrap(), Agent::Kilo);
        assert_eq!("kilo-code".parse::<Agent>().unwrap(), Agent::Kilo);
        assert_eq!(Agent::Kilo.as_str(), "kilo");
        assert_eq!(Agent::Kilo.default_provider(), "openrouter");
        assert_eq!(
            crate::launch::agent_binary_override_name(Agent::Kilo),
            "ALC_KILO_BIN"
        );
    }
}
