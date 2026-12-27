//! The launch spec: what a launch runs, with what, and on which bridge plan.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::process::{is_route_env, is_secret_env, shell_quote};
use crate::config::{Agent, ProviderKind, ReasoningEffort};
use crate::model_catalog::ModelInfo;

#[derive(Debug, Clone, Default)]
pub struct LaunchOverrides {
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub context_window: Option<u64>,
    /// Models the agent's own picker should offer for this session.
    pub model_options: Vec<ModelInfo>,
}

/// Which wire protocol the in-process bridge should serve to the launched
/// agent.
///
/// Claude Code uses `Messages` for translated API profiles. It reaches the
/// Codex login through the separate background host (`crate::bridge_host`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BridgeApi {
    Messages,
    Responses,
    Chat,
    /// Google's Code Assist, for the Antigravity CLI on the Codex login: the
    /// Codex models join agy's own, which are relayed to Google.
    #[serde(rename = "code_assist")]
    CodeAssist,
}

/// What the in-process bridge needs to serve a coding-agent session on the
/// Codex login or a translated provider API. The port and session token are
/// assigned together at startup, so neither travels with this plan.
///
/// Serialisable because a shared session's plan is carried to the hub, which
/// is the process that actually starts the bridge ([`crate::remote::hub`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgePlan {
    pub model: String,
    /// Pinned via CCP_CODEX_EFFORT for every client but a `Messages` one,
    /// which sends its own on each request.
    pub effort: Option<ReasoningEffort>,
    pub context_window: Option<u64>,
    /// Most capable first (catalog order).
    pub options: Vec<ModelInfo>,
    pub api: BridgeApi,
    /// The provider's own API, when the bridge translates for an agent that
    /// cannot speak it ([`api_bridge_plan`]); `None` on the Codex login,
    /// which the launch's provider kind names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<crate::config::ApiEndpoint>,
}

/// A file-system side effect a launch needs performed before the agent
/// starts. Dry runs can show the settings alc supplies for Grok and Junie, never
/// the existing document or other file contents.
///
/// `UpsertJson` merges Pi's provider entry. `WriteTemp` writes a new file
/// and optionally removes it on exit. Grok merges its own TOML settings.
///
/// Serialisable for the same reason as [`BridgePlan`]: a shared session is
/// performed by the hub, so the work has to travel there. `pointer` gives up
/// `&'static str` for an owned `String` rather than the enum giving up
/// `Deserialize` - the alternative was leaving the hub to launch Kimi against
/// a config file nobody ever wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FileSetup {
    /// Merge only alc's model settings at launch. Management commands need
    /// just the private home. Existing user settings never travel to the hub.
    GrokConfig {
        path: PathBuf,
        model: Option<toml::Table>,
    },
    /// Merge `value` under root[pointer][key] of a JSON file, creating it if
    /// absent; refuses to touch a file that fails to parse.
    UpsertJson {
        path: PathBuf,
        pointer: String,
        key: String,
        value: serde_json::Value,
        /// Undo just this entry on exit if it still holds our value.
        #[serde(default)]
        cleanup: bool,
    },
    /// Write a fresh file (0600 on unix when secret); removed after the run
    /// when cleanup is true.
    WriteTemp {
        path: PathBuf,
        contents: String,
        secret: bool,
        cleanup: bool,
    },
}

#[derive(Clone, PartialEq)]
pub struct LaunchSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub env_remove: Vec<OsString>,
    pub provider_name: String,
    pub provider_kind: ProviderKind,
    pub agent: Agent,
    pub bridge: Option<BridgePlan>,
    /// Explicitly requested endpoint-only observation; never a Codex adapter.
    pub(crate) forward: Option<crate::agents::metrics::ForwardPlan>,
    /// Claude Code's `--settings` document, when alc points Claude Code away
    /// from its own login. Built in the user's shell; finished, written and
    /// put in the arguments by `prepare`, because a Codex route needs the
    /// bridge's port, which only exists once a bridge does.
    pub settings_plan: Option<crate::agents::claude_settings::SettingsPlan>,
    /// Where this launch's Codex credentials live, resolved once here in the
    /// environment of the shell the user actually typed into.
    ///
    /// `Bridge::start` used to work this out for itself, which is right while
    /// the bridge and the shell are the same process. A shared session's
    /// bridge runs in the hub - a daemon that inherited its environment from
    /// whichever shell happened to start it first, possibly days ago - so a
    /// `CODEX_HOME` set for this project would otherwise be invisible and the
    /// session would go looking for somebody else's `auth.json`. `None` when
    /// there is no bridge, or when the path could not be resolved at all;
    /// `Bridge::start` then falls back to resolving it itself and reports the
    /// same error it always did.
    pub codex_auth_file: Option<PathBuf>,
    /// Where Claude Code's own user-level `settings.json` is, resolved here
    /// for the same reason `codex_auth_file` is: both inputs to that path
    /// (`CLAUDE_CONFIG_DIR` and `HOME`) come out of the environment, and the
    /// hub's environment is whichever shell started the daemon.
    ///
    /// Set only for a bridged Claude Code launch, which is the only launch
    /// that can leave a model in there that plain `claude` cannot reach.
    /// `None` otherwise, and when the path could not be resolved at all -
    /// a relative `CLAUDE_CONFIG_DIR`, or no home directory - in which case
    /// nothing is snapshotted and nothing is restored.
    pub claude_settings_file: Option<PathBuf>,
    pub file_setup: Vec<FileSetup>,
    /// The model this session starts on, once the builder has resolved it.
    /// Descriptive only: the agent was already told through args or env.
    pub model: Option<String>,
    /// The reasoning effort this session starts on, where the agent takes one.
    pub effort: Option<ReasoningEffort>,
    /// Environment names this launch filled with credential material.
    ///
    /// `is_secret_env` recognises the conventional spellings, but a provider
    /// profile can name any variable through `api_key_env`, so the builders
    /// mark what they actually wrote rather than leaving redaction to a
    /// pattern that a custom profile can walk straight past.
    pub secret_env: BTreeSet<OsString>,
    /// The literal credential strings this launch handled, so output that
    /// echoes one back can be masked. Never logged, and never written to a
    /// file; it does cross the hub's control socket, because the scrubber
    /// that needs it runs there.
    pub secret_values: Vec<String>,
    /// Proxy variables an adapter put in `env` to keep the route to the
    /// profile's address the one the shell gives. They are for an agent
    /// that makes the request itself. Read only before the launch leaves
    /// this process, and not sent to the hub.
    pub kept_route: Vec<OsString>,
}

// A prepared spec contains credentials in the environment, temporary file
// contents and the mirror's scrub list. Keep all three out of diagnostics.
impl std::fmt::Debug for LaunchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchSpec")
            .field("agent", &self.agent)
            .field("provider_name", &self.provider_name)
            .field("model", &self.model)
            .field("effort", &self.effort)
            .finish_non_exhaustive()
    }
}

impl LaunchSpec {
    /// Sets `name` to a credential value: writes the environment entry, marks
    /// the name for redaction, and records the value for output scrubbing.
    /// Every builder that puts a key in the environment goes through here.
    pub(crate) fn set_secret_env(&mut self, name: impl Into<OsString>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        self.secret_env.insert(name.clone());
        self.mark_secret_value(&value);
        self.env.insert(name, OsString::from(value));
    }

    /// Takes back the proxy variables an adapter set for the route to the
    /// profile's address. With a forwarder the agent talks to this machine
    /// and alc makes that request itself, by the shell's own variables: in
    /// a shared session the hub reads them from this environment.
    pub(crate) fn drop_kept_route(&mut self) {
        for name in std::mem::take(&mut self.kept_route) {
            self.env.remove(&name);
        }
    }

    /// Records a credential that reaches the agent by some route other than
    /// the environment - Kimi writes one into a temporary config file - so it
    /// can still be masked wherever it turns up.
    pub(crate) fn mark_secret_value(&mut self, value: &str) {
        // A short value would mask unrelated text; a placeholder is not a secret.
        if value.len() < 8 || value == "alc" {
            return;
        }
        if !self.secret_values.iter().any(|known| known == value) {
            self.secret_values.push(value.to_owned());
        }
    }

    /// The Codex route this Claude Code launch runs on, if any.
    pub(crate) fn codex_route(&self) -> Option<&crate::bridge_host::files::RouteRecord> {
        self.settings_plan.as_ref()?.route.as_ref()
    }

    /// Whether this launch's model traffic runs through alc's Codex bridge,
    /// in-process or in the background.
    pub(crate) fn is_bridged(&self) -> bool {
        self.bridge.is_some() || self.codex_route().is_some()
    }

    /// A spec in which no field holds a value that a dropped field could
    /// also produce - no `None`, no empty collection, nothing defaulted.
    ///
    /// That is the whole point of it. `for_test` below has `bridge: None`
    /// and an empty `file_setup`, so the wire round-trip test built on it
    /// round-tripped two absences and stayed green for the entire life of the
    /// bug that dropped exactly those two fields. A fixture that is empty
    /// nowhere cannot do that.
    #[cfg(test)]
    pub(crate) fn saturated() -> Self {
        let mut spec = Self {
            program: OsString::from("claude"),
            args: vec![OsString::from("--model"), OsString::from("gpt-6-astra")],
            env: BTreeMap::from([(OsString::from("ALC_TEST"), OsString::from("1"))]),
            env_remove: vec![OsString::from("ANTHROPIC_API_KEY")],
            provider_name: "codex".to_owned(),
            provider_kind: ProviderKind::Codex,
            agent: Agent::Claude,
            bridge: Some(BridgePlan {
                model: "gpt-6-astra".to_owned(),
                effort: Some(ReasoningEffort::Max),
                context_window: Some(272_000),
                options: crate::model_catalog::ModelCatalog::built_in().models,
                api: BridgeApi::Messages,
                upstream: None,
            }),
            forward: Some(crate::agents::metrics::ForwardPlan {
                upstream: "https://example.test/v1".to_owned(),
                key_digests: vec![crate::usage::forward::key_digest("never-print-this-value")],
                patch: crate::agents::metrics::EndpointPatch::ClaudeSettings {
                    pointer: "/env/ANTHROPIC_BASE_URL".to_owned(),
                    original: "https://example.test/v1".to_owned(),
                },
                durable: true,
                coverage_reason: Some("HTTP only".to_owned()),
            }),
            settings_plan: Some(crate::agents::claude_settings::SettingsPlan {
                document: serde_json::json!({ "env": { "ANTHROPIC_MODEL": "gpt-6-astra" } }),
                subcommand: Some("agents".to_owned()),
                route: Some(crate::bridge_host::files::RouteRecord::new(
                    "codex",
                    PathBuf::from("/work/codex/auth.json"),
                    crate::bridge::tiers::ModelTiers {
                        strongest: "gpt-6-astra".to_owned(),
                        default: "gpt-6-astra".to_owned(),
                        cheapest: "gpt-5.6-luna".to_owned(),
                    },
                )),
                offered: vec!["gpt-6-astra".to_owned()],
            }),
            codex_auth_file: Some(PathBuf::from("/work/codex/auth.json")),
            claude_settings_file: Some(PathBuf::from("/work/claude/settings.json")),
            file_setup: vec![
                FileSetup::UpsertJson {
                    path: PathBuf::from("/tmp/alc-models.json"),
                    pointer: "providers".to_owned(),
                    key: "alc-codex".to_owned(),
                    value: serde_json::json!({ "baseUrl": "http://127.0.0.1:1/v1" }),
                    cleanup: false,
                },
                FileSetup::WriteTemp {
                    path: PathBuf::from("/tmp/alc-kimi.toml"),
                    contents: "api_key = \"never-print-this-value\"".to_owned(),
                    secret: true,
                    cleanup: true,
                },
            ],
            model: Some("gpt-6-astra".to_owned()),
            effort: Some(ReasoningEffort::Max),
            secret_env: BTreeSet::new(),
            secret_values: Vec::new(),
            kept_route: Vec::new(),
        };
        spec.set_secret_env("ALC_PROVIDER_API_KEY", "never-print-this-value");
        spec
    }

    /// A minimal spec for tests in this crate. Kept beside the real
    /// fields so a new one cannot be forgotten here.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self {
            program: OsString::from("true"),
            args: Vec::new(),
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            provider_name: "test".to_owned(),
            provider_kind: ProviderKind::Codex,
            agent: Agent::Codex,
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
        }
    }

    pub fn redacted_command(&self) -> String {
        let mut parts = Vec::new();
        for (name, value) in &self.env {
            let rendered = if self.secret_env.contains(name)
                || is_secret_env(name)
                || (is_route_env(name) && !value.is_empty())
            {
                "<redacted>".to_owned()
            } else {
                self.mask(&shell_quote(value))
            };
            parts.push(format!("{}={rendered}", name.to_string_lossy()));
        }
        parts.push(shell_quote(&self.program));
        parts.extend(
            self.args
                .iter()
                .map(|value| self.mask(&shell_quote(value.as_os_str()))),
        );
        parts.join(" ")
    }

    /// Replaces any recorded credential value inside `rendered`. Arguments
    /// are masked by value because an agent can take a key as an argument,
    /// where no environment name exists to recognise.
    pub(super) fn mask(&self, rendered: &str) -> String {
        let mut rendered = rendered.to_owned();
        for secret in &self.secret_values {
            if rendered.contains(secret.as_str()) {
                rendered = rendered.replace(secret.as_str(), "<redacted>");
            }
        }
        rendered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::empty_spec;

    #[test]
    fn redacted_command_masks_a_custom_api_key_env_name() {
        // A provider profile can name any variable through `api_key_env`, so
        // redaction cannot rely on the conventional spellings alone.
        let mut spec = empty_spec();
        spec.set_secret_env("MY_GATEWAY_CREDENTIAL", "never-print-this");

        let rendered = spec.redacted_command();
        assert!(
            rendered.contains("MY_GATEWAY_CREDENTIAL=<redacted>"),
            "{rendered}"
        );
        assert!(!rendered.contains("never-print-this"), "{rendered}");
    }

    #[test]
    fn redacted_command_masks_a_secret_value_that_appears_in_an_argument() {
        let mut spec = empty_spec();
        spec.mark_secret_value("never-print-this");
        spec.args.push(OsString::from("--api-key=never-print-this"));

        let rendered = spec.redacted_command();
        assert!(rendered.contains("--api-key=<redacted>"), "{rendered}");
        assert!(!rendered.contains("never-print-this"), "{rendered}");
    }

    #[test]
    fn redacted_command_leaves_an_env_name_argument_alone() {
        // The Codex builder passes the NAME of the variable holding the key
        // as an argument. A value-based mask must not mistake it for the key.
        let mut spec = empty_spec();
        spec.set_secret_env("ALC_PROVIDER_API_KEY", "never-print-this");
        spec.args.push(OsString::from(
            "model_providers.alc.env_key=\"ALC_PROVIDER_API_KEY\"",
        ));

        let rendered = spec.redacted_command();
        assert!(rendered.contains("ALC_PROVIDER_API_KEY"), "{rendered}");
        assert!(!rendered.contains("never-print-this"), "{rendered}");
    }

    #[test]
    fn mark_secret_value_ignores_placeholders_that_are_not_credentials() {
        let mut spec = empty_spec();
        // `alc` is the stand-in the builders pass to servers that want a
        // non-empty key but authenticate nothing; masking it would redact
        // unrelated text everywhere the program name appears.
        spec.mark_secret_value("alc");
        spec.mark_secret_value("short");
        assert!(spec.secret_values.is_empty());
    }

    #[test]
    fn mark_secret_value_does_not_record_the_same_key_twice() {
        let mut spec = empty_spec();
        // OpenCode writes one key under two names.
        spec.set_secret_env("ALC_PROVIDER_API_KEY", "never-print-this");
        spec.set_secret_env("OPENAI_API_KEY", "never-print-this");
        assert_eq!(spec.secret_values.len(), 1);
    }
}
