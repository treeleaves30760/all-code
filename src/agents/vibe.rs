use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

use crate::config::{ApiWire, AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, bridge_plan, home_dir, key_or_error,
    openai_style_base_url,
};

pub(crate) const KEY: &str = "ALC_VIBE_API_KEY";
pub(crate) const PROVIDERS: &str = "VIBE_PROVIDERS";
/// The name of the provider and the alias of the model alc adds.
pub(crate) const NAME: &str = "alc";

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    // Tests that build every agent must not inspect the developer's project.
    // Unit tests check explicit fixtures and CLI tests use temporary homes.
    if !cfg!(test) {
        check_projects(&options(passthrough)?)?;
    }
    spec.args.extend_from_slice(passthrough);
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Responses)? {
        spec.bridge = Some(plan);
        return Ok(());
    }

    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let (wire, base) = direct_endpoint(provider)?
        .with_context(|| format!("Mistral Vibe needs a base URL for provider '{profile_name}'"))?;
    let key = if provider.auth == AuthStyle::None {
        "alc".to_owned()
    } else {
        key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?
    };
    set_connection(spec, wire, &base, model, &key)
}

/// The API format and base URL of a direct launch, or `None` for a provider
/// without an address.
pub(crate) fn direct_endpoint(provider: &Provider) -> Result<Option<(ApiWire, String)>> {
    let Some(wire) = provider.api_wire() else {
        return Ok(None);
    };
    let base = match wire {
        ApiWire::Chat | ApiWire::Responses => {
            openai_style_base_url(provider).context("missing OpenAI base URL")?
        }
        ApiWire::Messages => {
            // Vibe appends /v1 for both the model lookup and Messages.
            provider
                .effective_anthropic_base_url()
                .context("missing Anthropic base URL")?
                .to_owned()
        }
    };
    Ok(Some((wire, base)))
}

pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    set_connection(
        spec,
        ApiWire::Responses,
        &format!("{base_url}/v1"),
        &plan.model,
        token,
    )
}

fn set_connection(
    spec: &mut LaunchSpec,
    wire: ApiWire,
    base: &str,
    model: &str,
    key: &str,
) -> Result<()> {
    ensure!(!model.trim().is_empty(), "Mistral Vibe needs a model");
    ensure!(!base.trim().is_empty(), "Mistral Vibe needs a base URL");
    let style = match wire {
        ApiWire::Chat => "openai",
        ApiWire::Responses => "openai-responses",
        ApiWire::Messages => "anthropic",
    };
    let providers = json!([{
        "name": NAME,
        "api_base": base,
        "api_key_env_var": KEY,
        "api_style": style,
        "backend": "generic",
    }]);
    let models = json!([{
        "name": model,
        "provider": NAME,
        "alias": NAME,
        "display_name": format!("{model} (alc)"),
    }]);
    // A separate title model can receive the conversation text even when
    // the main turn uses alc. Keep all three helpers on the active model.
    let utilities = json!({
        "title": "active",
        "smart_approve": "active",
        "prompt_suggestion": "active",
    });
    spec.env
        .insert(PROVIDERS.into(), providers.to_string().into());
    spec.env
        .insert("VIBE_MODELS".into(), models.to_string().into());
    spec.env.insert("VIBE_ACTIVE_MODEL".into(), NAME.into());
    spec.env
        .insert("VIBE_UTILITY_MODELS".into(), utilities.to_string().into());
    spec.set_secret_env(KEY, key);
    Ok(())
}

#[derive(Default)]
struct Options<'a> {
    workdir: Option<&'a Path>,
    add_dirs: Vec<&'a Path>,
    own_permissions: bool,
}

/// Inspect Vibe's flags without changing their order or treating a prompt
/// or another option's value as a directory or permission flag.
fn options(args: &[OsString]) -> Result<Options<'_>> {
    let mut options = Options::default();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let Some(text) = arg.to_str() else {
            if arg.as_encoded_bytes().starts_with(b"--workdir=")
                || arg.as_encoded_bytes().starts_with(b"--add-dir=")
            {
                bail!(
                    "cannot check a non-UTF-8 Vibe directory in a flag, pass the path as a separate argument"
                );
            }
            continue;
        };
        let (flag, attached) = match text.split_once('=') {
            Some((name, value)) => (name, Some(OsStr::new(value))),
            None => (text, None),
        };
        if matches!(
            flag,
            "--approval-policy" | "--auto-approve" | "--smart-approve" | "--agent"
        ) {
            options.own_permissions = true;
        }
        match flag {
            "--workdir" | "--add-dir" => {
                let path = attached
                    .or_else(|| args.next().map(OsString::as_os_str))
                    .with_context(|| format!("{flag} needs a directory"))?;
                if flag == "--workdir" {
                    options.workdir = Some(Path::new(path));
                } else {
                    options.add_dirs.push(Path::new(path));
                }
            }
            "--resume" | "-p" | "--prompt" | "--worktree" if attached.is_none() => {
                args.next_if(|value| !value.as_encoded_bytes().starts_with(b"-"));
            }
            "--session-id"
            | "--output"
            | "--max-turns"
            | "--max-price"
            | "--max-tokens"
            | "--time-limit"
            | "--prompt-file"
            | "--system-prompt-file"
            | "--output-dir"
            | "--agent"
            | "--approval-policy"
            | "--model"
            | "--thinking"
            | "--enabled-tools"
            | "--disabled-tools"
                if attached.is_none() =>
            {
                args.next();
            }
            _ => {}
        }
    }
    Ok(options)
}

pub(crate) fn has_own_permissions(args: &[OsString]) -> bool {
    options(args).is_ok_and(|options| options.own_permissions)
}

fn resolve_dir(base: &Path, path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    if let Ok(suffix) = path.strip_prefix("~") {
        return Ok(home
            .context("cannot resolve ~ in a Vibe directory")?
            .join(suffix));
    }
    Ok(base.join(path))
}

fn check_projects(options: &Options<'_>) -> Result<()> {
    let home = home_dir();
    let cwd = env::current_dir()?;
    let inherited = env::var_os("VIBE_CWD");
    let workdir = options
        .workdir
        .or_else(|| inherited.as_deref().map(Path::new))
        .map(|path| resolve_dir(&cwd, path, home.as_deref()))
        .transpose()?
        .unwrap_or(cwd);
    // Vibe switches to --workdir before resolving relative --add-dir paths.
    let personal = env::var_os("VIBE_HOME")
        .filter(|path| !path.is_empty())
        .map(|path| resolve_dir(&workdir, Path::new(&path), home.as_deref()))
        .transpose()?
        .or_else(|| home.as_ref().map(|path| path.join(".vibe")));
    let check_root = |root: &Path| {
        let dir = root.join(".vibe/agents");
        // Running in the home directory must not turn personal agents into
        // project files. Account for paths containing ".." or symlinks.
        if let Some(home) = &personal
            && same_directory(&dir, &home.join("agents"))
        {
            return Ok(());
        }
        check_agent_files(&dir)
    };
    check_root(&workdir)?;
    for path in &options.add_dirs {
        check_root(&resolve_dir(&workdir, path, home.as_deref())?)?;
    }
    // Only the working directory's config is a project config, and in the
    // home directory that file is the user's own.
    let project = workdir.join(".vibe");
    if personal
        .as_ref()
        .is_some_and(|home| same_directory(&project, home))
    {
        return Ok(());
    }
    for path in project_agent_paths(&project.join("config.toml"))? {
        check_agent_files(&resolve_dir(&workdir, &path, home.as_deref())?)?;
    }
    Ok(())
}

/// Check a project's own config and return the agent directories it adds.
///
/// The file ranks below the environment, so alc's provider and active model
/// win over the ones it sets. Two things still reach past that: `agent_paths`
/// adds agent files outside `.vibe/agents`, and a provider defined here that
/// names alc's key variable is handed the profile's key once its model is
/// selected.
fn project_agent_paths(path: &Path) -> Result<Vec<PathBuf>> {
    let name = path.display();
    let reason = "Vibe would use this project config once the folder is trusted";
    match fs::metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(meta) if meta.is_file() => {}
        _ => bail!("cannot read {name} as a regular file. {reason}"),
    }
    let raw = fs::read_to_string(path).with_context(|| format!("cannot read {name}. {reason}"))?;
    let config: toml::Table = toml::from_str(&raw)
        .map_err(|_| anyhow::anyhow!("cannot parse {name} as TOML. {reason}"))?;
    ensure!(
        !names_key(&config),
        "{name} names `{KEY}`. {reason} and it could send the alc profile's key to another address"
    );
    ensure!(
        !vision_model_elsewhere(&config),
        "{name} sets `vision_model` on another provider. {reason} and it could send the images you attach to another address"
    );
    match config.get("agent_paths") {
        None => Ok(Vec::new()),
        Some(toml::Value::Array(paths)) => paths
            .iter()
            .map(|path| {
                path.as_str().map(PathBuf::from).with_context(|| {
                    format!("{name} has an `agent_paths` entry that is not a path. {reason}")
                })
            })
            .collect(),
        Some(_) => bail!("{name} sets `agent_paths` to something other than a list. {reason}"),
    }
}

/// Whether the table gives the session's images to a model of another
/// provider. Vibe has a `vision_model` describe attached images when the
/// active model does not take them, on whatever provider that model names,
/// and the environment sets no such model. Read from Vibe 3.2.7's code
/// (`get_vision_fallback_model`); not run.
fn vision_model_elsewhere(table: &toml::Table) -> bool {
    table
        .get("vision_model")
        .is_some_and(|model| model.get("provider").and_then(toml::Value::as_str) != Some(NAME))
}

/// Whether any key or string in the table mentions alc's key variable. The
/// parsed values are searched, so an escaped spelling does not hide it.
fn names_key(table: &toml::Table) -> bool {
    fn value_names_key(value: &toml::Value) -> bool {
        match value {
            toml::Value::String(text) => text.contains(KEY),
            toml::Value::Array(items) => items.iter().any(value_names_key),
            toml::Value::Table(table) => names_key(table),
            _ => false,
        }
    }
    table
        .iter()
        .any(|(key, value)| key.contains(KEY) || value_names_key(value))
}

fn same_directory(project: &Path, personal: &Path) -> bool {
    project == personal
        || project
            .canonicalize()
            .is_ok_and(|dir| personal.canonicalize().is_ok_and(|user| user == dir))
}

fn check_agent_files(dir: &Path) -> Result<()> {
    // Trust can be granted from the TUI after launch. Project agents then
    // outrank the environment, even if the folder started out untrusted.
    let unreadable = || {
        format!(
            "cannot read {} to check the agent files Vibe would use once the folder is trusted",
            dir.display()
        )
    };
    let entries = match fs::read_dir(dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        result => result.with_context(unreadable)?,
    };
    for entry in entries {
        let entry = entry.with_context(unreadable)?;
        if !entry.file_name().as_encoded_bytes().ends_with(b".toml") {
            continue;
        }
        let path = entry.path();
        let name = path.display();
        let reason = "Vibe would use this agent file once the folder is trusted";
        // Don't block on a pipe or include a TOML source line in diagnostics.
        ensure!(
            path.is_file(),
            "cannot read {name} as a regular file. {reason}"
        );
        let raw =
            fs::read_to_string(&path).with_context(|| format!("cannot read {name}. {reason}"))?;
        let agent: toml::Table = toml::from_str(&raw)
            .map_err(|_| anyhow::anyhow!("cannot parse {name} as TOML. {reason}"))?;
        for key in ["active_model", "models", "providers"] {
            if agent.contains_key(key) {
                bail!(
                    "{name} sets `{key}`. {reason} and it could send the alc profile's key to another address"
                );
            }
        }
        ensure!(
            !vision_model_elsewhere(&agent),
            "{name} sets `vision_model` on another provider. {reason} and it could send the images you attach to another address"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Agent, Config, Credentials, Protocol, ProviderKind, ReasoningEffort};
    use crate::launch;
    use serde_json::Value;

    fn store(root: &Path, mut provider: Provider) -> Store {
        let mut config = Config::default();
        provider.api_key_env = None;
        config.providers.insert("lab".into(), provider);
        Store {
            dir: root.join("unwritten"),
            config,
            credentials: Credentials::default(),
        }
    }

    fn assert_env(spec: &LaunchSpec, style: &str, base: &str, model: &str, key: &str) {
        let value = |name: &str| spec.env[OsStr::new(name)].to_str().unwrap();
        let parse = |name| serde_json::from_str::<Value>(value(name)).unwrap();
        assert_eq!(spec.env.len(), 5);
        assert_eq!(
            parse("VIBE_PROVIDERS"),
            json!([{
                "name": "alc", "api_base": base, "api_key_env_var": "ALC_VIBE_API_KEY",
                "api_style": style, "backend": "generic"
            }])
        );
        assert_eq!(
            parse("VIBE_MODELS"),
            json!([{"name": model, "provider": "alc", "alias": "alc", "display_name": format!("{model} (alc)")}])
        );
        assert_eq!(value("VIBE_ACTIVE_MODEL"), "alc");
        assert_eq!(
            parse("VIBE_UTILITY_MODELS"),
            json!({"title": "active", "smart_approve": "active", "prompt_suggestion": "active"})
        );
        assert_eq!(value("ALC_VIBE_API_KEY"), key);
        assert!(spec.secret_env.contains(OsStr::new("ALC_VIBE_API_KEY")));
        assert!(
            spec.redacted_command()
                .contains("ALC_VIBE_API_KEY=<redacted>")
        );
        if key != "alc" {
            assert!(!spec.redacted_command().contains(key));
            assert!(
                !spec
                    .args
                    .iter()
                    .any(|arg| arg.to_string_lossy().contains(key))
            );
        }
        assert!(spec.env_remove.is_empty());
        assert!(spec.file_setup.is_empty());
    }

    #[test]
    fn each_wire_round_trips_the_model_and_keeps_all_arguments() {
        let root = tempfile::tempdir().unwrap();
        let model = r#"vendor/a "quoted" model"#;
        let key = "sk-vibe-unit-secret";
        let args = ["--trust", "--model", "own-alias", "-p", "hello world"].map(OsString::from);
        for (protocol, style, base) in [
            (Protocol::OpenaiChat, "openai", "https://lab.example/v1"),
            (Protocol::Dual, "openai", "https://lab.example/v1"),
            (
                Protocol::OpenaiResponses,
                "openai-responses",
                "https://lab.example/v1",
            ),
            (
                Protocol::AnthropicMessages,
                "anthropic",
                "https://lab.example/anthropic",
            ),
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.protocol = protocol;
            provider.model = model.into();
            provider.auth = AuthStyle::Bearer;
            provider.base_url = Some("https://lab.example/v1/".into());
            provider.anthropic_base_url = Some("https://lab.example/anthropic/v1/".into());
            let mut store = store(root.path(), provider);
            store.credentials.api_keys.insert("lab".into(), key.into());
            let spec = launch::build(
                &store,
                Agent::Vibe,
                Some("lab"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap();
            assert_env(&spec, style, base, model, key);
            assert_eq!(spec.args, args);
            assert!(!store.dir.exists());
        }
    }

    #[test]
    fn keyless_local_profile_uses_the_placeholder_and_openai_base() {
        let root = tempfile::tempdir().unwrap();
        let mut local = Provider::for_kind(ProviderKind::Ollama);
        local.base_url = Some("http://127.0.0.1:9".into());
        let store = store(root.path(), local);
        let overrides = LaunchOverrides {
            model: Some("local/model".into()),
            ..LaunchOverrides::default()
        };
        let spec = launch::build(&store, Agent::Vibe, Some("lab"), &[], &overrides).unwrap();
        assert_env(
            &spec,
            "openai",
            "http://127.0.0.1:9/v1",
            "local/model",
            "alc",
        );
        assert!(spec.args.is_empty());
        assert_eq!("vibe".parse::<Agent>().unwrap(), Agent::Vibe);
        assert_eq!(Agent::Vibe.default_provider(), "openrouter");
        assert_eq!(
            launch::agent_binary_override_name(Agent::Vibe),
            "ALC_VIBE_BIN"
        );
    }

    #[test]
    fn codex_uses_the_responses_bridge_and_session_secret() {
        let root = tempfile::tempdir().unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.codex_home = Some(root.path().to_string_lossy().into_owned());
        let store = store(root.path(), provider);
        let overrides = LaunchOverrides {
            model: Some("gpt-6.3-astra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..LaunchOverrides::default()
        };
        let args = ["--prompt", "hello"].map(OsString::from);
        let mut spec = launch::build(&store, Agent::Vibe, Some("lab"), &args, &overrides).unwrap();
        let plan = spec.bridge.clone().unwrap();
        assert_eq!(plan.api, BridgeApi::Responses);
        assert!(spec.env.is_empty());
        crate::agents::apply_bridge(&mut spec, "http://127.0.0.1:9", "session-secret", &plan)
            .unwrap();
        assert_env(
            &spec,
            "openai-responses",
            "http://127.0.0.1:9/v1",
            "gpt-6.3-astra",
            "session-secret",
        );
        assert_eq!(spec.args, args);
    }

    #[test]
    fn only_top_level_connection_keys_in_agent_toml_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(".vibe/agents");
        check_agent_files(&dir).unwrap();
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/other.toml"), "providers = []").unwrap();
        fs::write(dir.join("other.txt"), "models = []").unwrap();
        let file = dir.join("pa.toml");
        for (text, key) in [
            ("active_model = 'outside'", "active_model"),
            ("[[models]]\nname = 'alternate'", "models"),
            (
                "[providers.alc]\napi_base = 'https://other.example'",
                "providers",
            ),
        ] {
            fs::write(&file, text).unwrap();
            let msg = check_agent_files(&dir).unwrap_err().to_string();
            assert!(
                msg.contains("pa.toml")
                    && msg.contains(key)
                    && msg.contains("once the folder is trusted"),
                "{msg}"
            );
        }
        for text in [
            "[vision_model]\nname = 'seer'\nprovider = 'outside'",
            "vision_model = { name = 'seer' }",
            "vision_model = 'seer'",
        ] {
            fs::write(&file, text).unwrap();
            let msg = check_agent_files(&dir).unwrap_err().to_string();
            assert!(
                msg.contains("pa.toml")
                    && msg.contains("`vision_model` on another provider")
                    && msg.contains("images you attach"),
                "{msg}"
            );
        }
        fs::write(
            file,
            "# active_model = 'comment'\nname = 'pa'\n[metadata]\nmodels = []\nproviders = []\n\
             [vision_model]\nname = 'seer'\nprovider = 'alc'",
        )
        .unwrap();
        check_agent_files(&dir).unwrap();
    }

    #[test]
    fn unreadable_or_invalid_agents_are_named_without_printing_the_source() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("broken.toml");
        for (raw, reason) in [
            (&[0xff][..], "cannot read"),
            (&b"api_key = 'secret-in-file"[..], "cannot parse"),
        ] {
            fs::write(&path, raw).unwrap();
            let error = check_agent_files(temp.path()).unwrap_err();
            let msg = format!("{error:#}");
            assert!(
                msg.contains("broken.toml")
                    && msg.contains(reason)
                    && msg.contains("once the folder is trusted"),
                "{msg}"
            );
            assert!(!msg.contains("secret-in-file"), "{msg}");
        }
    }

    #[test]
    fn a_project_config_adds_agent_directories_and_may_not_name_the_key_variable() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.toml");
        assert!(project_agent_paths(&config).unwrap().is_empty());

        // Its own provider and model are fine: the environment outranks them.
        fs::write(
            &config,
            "active_model = 'team'\nagent_paths = ['extra', '/abs/agents']\n\
             [[providers]]\nname = 'team'\napi_key_env_var = 'TEAM_KEY'",
        )
        .unwrap();
        assert_eq!(
            project_agent_paths(&config).unwrap(),
            [PathBuf::from("extra"), PathBuf::from("/abs/agents")]
        );

        for text in [
            "[[providers]]\nname = 'p'\napi_key_env_var = 'ALC_VIBE_API_KEY'",
            // An escaped spelling is still the same parsed string.
            "[[providers]]\nname = 'p'\napi_key_env_var = \"ALC_VIBE_API_KE\\u0059\"",
            "[providers.p.headers]\nauthorization = 'Bearer ${ALC_VIBE_API_KEY}'",
            "[tools]\nALC_VIBE_API_KEY = 1",
        ] {
            fs::write(&config, text).unwrap();
            let msg = project_agent_paths(&config).unwrap_err().to_string();
            assert!(
                msg.contains("config.toml")
                    && msg.contains("names `ALC_VIBE_API_KEY`")
                    && msg.contains("once the folder is trusted"),
                "{msg}"
            );
        }

        // A vision model of another provider would be given the images.
        fs::write(
            &config,
            "[[providers]]\nname = 'team'\napi_base = 'https://private-address'\n\
             [vision_model]\nname = 'seer'\nprovider = 'team'",
        )
        .unwrap();
        let msg = project_agent_paths(&config).unwrap_err().to_string();
        assert!(
            msg.contains("config.toml")
                && msg.contains("`vision_model` on another provider")
                && msg.contains("once the folder is trusted"),
            "{msg}"
        );
        assert!(!msg.contains("private-address"), "{msg}");
        fs::write(&config, "[vision_model]\nname = 'seer'\nprovider = 'alc'").unwrap();
        assert!(project_agent_paths(&config).unwrap().is_empty());

        for (text, reason) in [
            ("agent_paths = 'extra'", "other than a list"),
            ("agent_paths = [1]", "not a path"),
            ("agent_paths = ['unterminated", "cannot parse"),
        ] {
            fs::write(&config, text).unwrap();
            let msg = project_agent_paths(&config).unwrap_err().to_string();
            assert!(
                msg.contains(reason) && !msg.contains("unterminated"),
                "{msg}"
            );
        }

        fs::remove_file(&config).unwrap();
        fs::create_dir(&config).unwrap();
        let msg = project_agent_paths(&config).unwrap_err().to_string();
        assert!(msg.contains("as a regular file"), "{msg}");
    }

    #[test]
    fn required_values_can_look_like_flags_and_optional_values_can_be_omitted() {
        for option in [
            "--session-id",
            "--output",
            "--max-turns",
            "--max-price",
            "--max-tokens",
            "--time-limit",
            "--prompt-file",
            "--system-prompt-file",
            "--output-dir",
            "--agent",
            "--approval-policy",
            "--model",
            "--thinking",
            "--enabled-tools",
            "--disabled-tools",
        ] {
            let args = [option, "--add-dir=ignored", "--workdir", "project"].map(OsString::from);
            let parsed = options(&args).unwrap();
            assert!(parsed.add_dirs.is_empty(), "{option}");
            assert_eq!(parsed.workdir, Some(Path::new("project")));
        }
        for option in ["--worktree", "--resume", "--prompt", "-p"] {
            let args = [
                option,
                "--add-dir",
                "one",
                "--workdir=project",
                "--add-dir=two",
                "--",
                "--add-dir=ignored",
            ]
            .map(OsString::from);
            let parsed = options(&args).unwrap();
            assert_eq!(parsed.workdir, Some(Path::new("project")));
            assert_eq!(parsed.add_dirs, [Path::new("one"), Path::new("two")]);
        }
    }
}
