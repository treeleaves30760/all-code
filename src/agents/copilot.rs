use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use semver::Version;

use crate::config::{AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, anthropic_shaped, bridge_plan, has_option,
    key_or_error,
};

/// Copilot CLI is driven entirely through documented `COPILOT_PROVIDER_*` and
/// `COPILOT_MODEL` BYOK environment variables: there is no config file to
/// upsert and no bespoke provider id to mint, unlike Pi's `models.json` or
/// OpenCode's inline config.
pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Chat)? {
        spec.bridge = Some(plan);
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    let (provider_type, base_url) = if anthropic_shaped(provider) {
        let base_url = provider
            .effective_anthropic_base_url()
            .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?
            .to_owned();
        ("anthropic", base_url)
    } else {
        // Verbatim, unlike the Pi/OpenCode builders' openai_style_base_url:
        // Copilot's own docs use http://localhost:11434 for Ollama's root and
        // https://api.openai.com/v1 for OpenAI, both matching alc's stored URLs.
        let base_url = provider
            .effective_base_url()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?
            .to_owned();
        ("openai", base_url)
    };

    spec.env.insert(
        OsString::from("COPILOT_PROVIDER_TYPE"),
        OsString::from(provider_type),
    );
    spec.env.insert(
        OsString::from("COPILOT_PROVIDER_BASE_URL"),
        OsString::from(base_url),
    );

    // Copilot documents the key as optional for unauthenticated providers
    // (e.g. a local Ollama server); every other auth style requires one.
    if provider.auth != AuthStyle::None {
        let key = key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?;
        spec.set_secret_env("COPILOT_PROVIDER_API_KEY", key);
    }

    if !has_option(passthrough, "--model", "--model") {
        let model = overrides.model.as_deref().unwrap_or(&provider.model);
        spec.env
            .insert(OsString::from("COPILOT_MODEL"), OsString::from(model));
    }

    spec.args.extend_from_slice(passthrough);
    Ok(())
}

const PACKAGES: [&str; 1] = ["@github/copilot"];

/// The first Copilot CLI that uses the provider alc sets without a GitHub
/// login. Measured through alc with a gateway profile and no GitHub login:
/// 1.0.8, 1.0.9, 1.0.12 and 1.0.129 sent the request to the profile's
/// address, OpenAI- and Anthropic-shaped. 0.0.354, 0.0.374, 0.0.421, 1.0.5,
/// 1.0.6 and 1.0.7 asked for a GitHub login and sent nothing there. With a
/// GitHub token in the shell, 0.0.354 and 0.0.374 went to `api.github.com`
/// and `api.githubcopilot.com` instead.
pub(crate) const FIRST_WITH_THE_PROVIDER: Version = Version::new(1, 0, 8);

/// The version of the Copilot CLI behind `program`, when it is too old to
/// use the profile on its own. For the note at launch and for `alc doctor`.
///
/// The npm package is read first, and a package that is new enough settles
/// it without starting anything. An old package is not the last word:
/// Copilot CLI updates itself, and its loader looks for a newer copy in its
/// cache folder. So only then is the program asked what it runs as. A
/// Copilot CLI that is not an npm package is not looked at.
pub(crate) fn too_old(program: &Path) -> Option<String> {
    let packaged = super::package_version(program, &PACKAGES)?;
    if !older_than_first(&packaged) {
        return None;
    }
    let (status, stdout, _) = super::version_output(program, Duration::from_secs(3), None, false)?;
    let running = status.success().then(|| printed_version(&stdout))??;
    older_than_first(&running).then_some(running)
}

/// Said at launch for a Copilot CLI that [`too_old`] found. Never in a dry
/// run. A shared launch is started by a hub, whose output goes to its log.
/// The client says this for it, before it hands the launch over.
pub(crate) fn finish_for_binary(program: &Path) {
    if cfg!(test) {
        return;
    }
    if let Some(version) = too_old(program) {
        eprintln!("note: {}", old_version_note(&version));
    }
}

fn old_version_note(version: &str) -> String {
    format!(
        "this Copilot CLI is {version}. alc needs {FIRST_WITH_THE_PROVIDER} or newer: an older one asks for a GitHub login and does not send the session to the profile's address. Run `copilot update`."
    )
}

/// Whether `version` reads as older than [`FIRST_WITH_THE_PROVIDER`]. One
/// alc cannot read is not called old.
fn older_than_first(version: &str) -> bool {
    Version::parse(version.strip_prefix('v').unwrap_or(version))
        .is_ok_and(|parsed| parsed.cmp_precedence(&FIRST_WITH_THE_PROVIDER).is_lt())
}

/// The version in what `copilot --version` printed: `0.0.354` on a line of
/// its own up to 0.0.x, `GitHub Copilot CLI 1.0.7.` from 1.0 on. Only those
/// two forms are read. Any other line with a version in it, such as a
/// notice that a newer one exists or a version manager's, is not the
/// answer.
fn printed_version(stdout: &str) -> Option<String> {
    const BANNER: &str = "GitHub Copilot CLI ";
    fn reads(word: &str) -> Option<&str> {
        let word = word.trim().trim_end_matches('.');
        Version::parse(word.strip_prefix('v').unwrap_or(word))
            .is_ok()
            .then_some(word)
    }
    let banner = stdout
        .lines()
        .find_map(|line| reads(line.trim().strip_prefix(BANNER)?));
    let alone = || stdout.lines().find_map(reads);
    banner.or_else(alone).map(str::to_owned)
}

/// Wires the bundled Codex bridge (listening on `base_url`) into Copilot's
/// environment as an OpenAI-shaped provider.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    spec.env.insert(
        OsString::from("COPILOT_PROVIDER_TYPE"),
        OsString::from("openai"),
    );
    spec.env.insert(
        OsString::from("COPILOT_PROVIDER_BASE_URL"),
        OsString::from(format!("{base_url}/v1")),
    );
    spec.set_secret_env("COPILOT_PROVIDER_API_KEY", token);
    spec.env_remove.extend([
        "COPILOT_PROVIDER_BEARER_TOKEN".into(),
        "COPILOT_PROVIDER_API_KEY_COMMAND".into(),
    ]);
    if !has_option(&spec.args, "--model", "--model") {
        spec.env.insert(
            OsString::from("COPILOT_MODEL"),
            OsString::from(plan.model.clone()),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use crate::config::{Agent, Config, Credentials, ProviderKind, ReasoningEffort};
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

    // (1) openrouter profile with a saved key.
    #[test]
    fn openrouter_sets_openai_provider_env_and_model() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Copilot,
            Some("openrouter"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_BASE_URL").as_deref(),
            Some("https://openrouter.ai/api/v1")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_API_KEY").as_deref(),
            Some("secret")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_MODEL").as_deref(),
            Some("anthropic/claude-sonnet-4.6")
        );
    }

    // (2) anthropic kind with a stored key.
    #[test]
    fn anthropic_kind_uses_anthropic_provider_type_and_base_url() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("anthropic".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Copilot,
            Some("anthropic"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_TYPE").as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_BASE_URL").as_deref(),
            Some("https://api.anthropic.com")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_API_KEY").as_deref(),
            Some("secret")
        );
    }

    // (3) deepseek preset: dual chat+anthropic surface, but chat-first, so
    // anthropic_shaped() must be false and the chat base URL must be used.
    #[test]
    fn deepseek_preset_uses_the_chat_base_url_not_anthropic() {
        let mut config = Config::default();
        config
            .providers
            .insert("ds".into(), Provider::for_kind(ProviderKind::Deepseek));
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("ds".into(), "secret".into());
        let spec = launch::build(
            &store(config, credentials),
            Agent::Copilot,
            Some("ds"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_BASE_URL").as_deref(),
            Some("https://api.deepseek.com/v1")
        );
    }

    // (4) ollama: AuthStyle::None must skip the API key env entirely, and the
    // base URL is passed verbatim (no /v1 suffix, unlike the Pi builder).
    #[test]
    fn ollama_skips_the_api_key_env_entirely() {
        let spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Copilot,
            Some("ollama"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(
            env_value(&spec, "COPILOT_PROVIDER_API_KEY").is_none(),
            "AuthStyle::None must not require or set an API key"
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_BASE_URL").as_deref(),
            Some("http://localhost:11434")
        );
    }

    // (5) codex bridge: BridgeApi::Chat, and apply_bridge sets all four envs.
    #[test]
    fn codex_bridge_uses_chat_api_and_apply_bridge_sets_four_envs() {
        let overrides = LaunchOverrides {
            model: Some("gpt-5.6-terra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        };
        let mut spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Copilot,
            Some("codex"),
            &[],
            &overrides,
        )
        .unwrap();
        let plan = spec.bridge.clone().expect("codex bridge plan");
        assert_eq!(plan.api, BridgeApi::Chat);
        assert_eq!(plan.model, "gpt-5.6-terra");

        super::apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();

        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_TYPE").as_deref(),
            Some("openai")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_BASE_URL").as_deref(),
            Some("http://127.0.0.1:9/v1")
        );
        assert_eq!(
            env_value(&spec, "COPILOT_PROVIDER_API_KEY").as_deref(),
            Some("test-session")
        );
        for name in [
            "COPILOT_PROVIDER_BEARER_TOKEN",
            "COPILOT_PROVIDER_API_KEY_COMMAND",
        ] {
            assert!(spec.env_remove.iter().any(|key| key == name));
        }
        assert_eq!(
            env_value(&spec, "COPILOT_MODEL").as_deref(),
            Some("gpt-5.6-terra")
        );
    }

    // (6) explicit user passthrough --model wins; alc must not also set
    // COPILOT_MODEL.
    #[test]
    fn explicit_model_passthrough_suppresses_copilot_model_env() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "secret".into());
        let passthrough = [OsString::from("--model"), OsString::from("x")];
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Copilot,
            Some("openrouter"),
            &passthrough,
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert!(env_value(&spec, "COPILOT_MODEL").is_none());
        assert_eq!(
            spec.args,
            vec![OsString::from("--model"), OsString::from("x")]
        );
    }

    #[test]
    fn a_copilot_cli_older_than_the_first_with_the_provider_is_called_old() {
        for old in ["1.0.7", "v1.0.0", "0.0.421", "0.0.354", "1.0.8-0"] {
            assert!(older_than_first(old), "{old}");
        }
        for fine in ["1.0.8", "1.0.9", "1.0.129", "v2.0.0", "1.0", "dev", ""] {
            assert!(!older_than_first(fine), "{fine}");
        }
        let note = old_version_note("1.0.7");
        assert!(note.contains("this Copilot CLI is 1.0.7."), "{note}");
        assert!(note.contains("alc needs 1.0.8 or newer"), "{note}");
        assert!(note.contains("copilot update"), "{note}");
    }

    #[test]
    fn the_version_copilot_printed_is_read_in_both_of_its_forms() {
        for (printed, version) in [
            (
                "GitHub Copilot CLI 1.0.7.\nRun 'copilot update' to check for updates.\n",
                Some("1.0.7"),
            ),
            ("GitHub Copilot CLI 1.0.129.\n", Some("1.0.129")),
            ("0.0.354\nCommit: 076bd172b\n", Some("0.0.354")),
            // A notice before it is not the answer.
            (
                "Now using node 24.1.0 (npm 11.0.0)\nGitHub Copilot CLI 1.0.7.\n",
                Some("1.0.7"),
            ),
            ("Now using node v24.1.0\n0.0.421\n", Some("0.0.421")),
            // Nor is another line that names Copilot and a version.
            (
                "A newer Copilot 1.0.129 is available\nGitHub Copilot CLI 1.0.7.\n",
                Some("1.0.7"),
            ),
            ("A newer Copilot 1.0.129 is available\n", None),
            ("", None),
            ("copilot: command failed\n", None),
        ] {
            assert_eq!(printed_version(printed).as_deref(), version, "{printed:?}");
        }
    }
}
