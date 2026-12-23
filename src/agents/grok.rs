use std::ffi::OsString;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use toml::{Table, Value};

use crate::config::{Agent, ApiWire, AuthStyle, Provider, Store};
use crate::launch::{FileSetup, LaunchOverrides, LaunchSpec, key_or_error, openai_style_base_url};

const KEY: &str = "ALC_GROK_API_KEY";
const REMOVE: &[&str] = &[
    "XAI_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "GROK_DEFAULT_MODEL",
    "GROK_CONFIG",
    "GROK_CONFIG_PATH",
    "GROK_AUTH_PATH",
    "GROK_DEPLOYMENT_KEY",
    "GROK_WEB_SEARCH_MODEL",
];

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    let options = check_args(passthrough)?;
    if let Some(path) =
        super::system_path("/etc/grok/requirements.toml", "ALC_TEST_GROK_REQUIREMENTS")
    {
        check_requirements(&path)?;
    }

    let home = super::profile_data_dir(&store.dir, spec.agent, profile_name)?;
    let path = home.join("config.toml");
    spec.env.insert("GROK_HOME".into(), home.into_os_string());
    // Only remove these from the child. The profile itself may use XAI_API_KEY.
    spec.env_remove.extend(REMOVE.iter().map(OsString::from));

    let model = if options.maintenance {
        // A nested launch may inherit another profile's secret.
        spec.env_remove.push(KEY.into());
        None
    } else {
        let id = overrides.model.as_deref().unwrap_or(&provider.model);
        ensure!(
            !id.trim().is_empty(),
            "Grok Build needs a model for provider '{profile_name}'"
        );
        let wire = provider
            .api_wire()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        let model = model_settings(provider, wire, id)?;
        // Check the document even for a preview. Read it again at launch so
        // changes saved by Grok between planning and writing are preserved.
        settings(&path, &model)?;
        let key = if provider.auth == AuthStyle::None {
            "alc".to_owned()
        } else {
            key_or_error(
                profile_name,
                provider,
                store.credentials.key_for(profile_name, provider),
            )?
        };
        spec.set_secret_env(KEY, key);
        if !options.model {
            spec.args.extend(["-m".into(), "alc".into()]);
        }
        Some(model)
    };
    spec.file_setup.push(FileSetup::GrokConfig { path, model });
    spec.args.extend_from_slice(passthrough);
    Ok(())
}

fn check_requirements(path: &Path) -> Result<()> {
    ensure!(
        !path
            .try_exists()
            .with_context(|| format!("cannot check {}", path.display()))?,
        "Grok Build is managed by {}. An administrator's requirements can pin the model. Run `grok` directly",
        path.display()
    );
    Ok(())
}

fn model_settings(provider: &Provider, wire: ApiWire, id: &str) -> Result<Table> {
    // Grok appends just the resource path (`/chat/completions`, `/responses`,
    // `/messages`). The OpenAI helper preserves custom paths and adds `/v1`
    // for Ollama and llama.cpp. Anthropic bases often need `/v1` here too.
    let base = match wire {
        ApiWire::Chat | ApiWire::Responses => {
            openai_style_base_url(provider).context("missing OpenAI base URL")?
        }
        ApiWire::Messages => {
            let base = provider
                .effective_anthropic_base_url()
                .context("missing Anthropic base URL")?
                .trim_end_matches('/');
            if base.ends_with("/v1") {
                base.to_owned()
            } else {
                format!("{base}/v1")
            }
        }
    };
    let backend = match wire {
        ApiWire::Chat => "chat_completions",
        ApiWire::Responses => "responses",
        ApiWire::Messages => "messages",
    };
    let mut model = Table::new();
    model.insert("model".into(), id.into());
    model.insert("base_url".into(), base.into());
    model.insert("name".into(), format!("{id} (alc)").into());
    model.insert("api_backend".into(), backend.into());
    // A fresh home needs a populated env_key even when env_http_headers
    // supplies x-api-key. Otherwise Grok stops at "Not signed in".
    model.insert("env_key".into(), KEY.into());
    if wire == ApiWire::Messages {
        // env_key supplies the Bearer token. Send the same key in x-api-key
        // on the same request for the Messages API.
        let mut env_headers = Table::new();
        env_headers.insert("x-api-key".into(), KEY.into());
        model.insert("env_http_headers".into(), Value::Table(env_headers));
        let mut headers = Table::new();
        headers.insert("anthropic-version".into(), "2023-06-01".into());
        model.insert("extra_headers".into(), Value::Table(headers));
    }
    Ok(model)
}

/// Show just alc's changes. The rest of a saved file may contain secrets.
pub(crate) fn preview(model: &Table) -> Result<String> {
    merge(Table::new(), model)
}

pub(crate) fn settings(path: &Path, model: &Table) -> Result<String> {
    let existing = match fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Table>(&text).map_err(|_| {
            anyhow::anyhow!("cannot parse Grok Build settings at {}", path.display())
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Table::new(),
        Err(err) => return Err(err).with_context(|| format!("cannot read {}", path.display())),
    };
    merge(existing, model)
        .with_context(|| format!("cannot update Grok Build settings at {}", path.display()))
}

fn merge(mut config: Table, model: &Table) -> Result<String> {
    // Replace the entire entry so a saved key, header or backend cannot
    // carry over to a different connection. Keep the rest of the catalogue.
    config
        .entry("model")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .context("expected [model] to be a table")?
        .insert("alc".into(), Value::Table(model.clone()));
    let models = config
        .entry("models")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .context("expected [models] to be a table")?;
    models.insert("default".into(), "alc".into());
    // Titles include prompt text. Grok otherwise uses its own model for them.
    models.insert("session_summary".into(), "alc".into());
    // Grok 1.0.116 sends this setting verbatim as a model ID.
    if models.get("prompt_suggestion").and_then(Value::as_str) == Some("alc") {
        models.remove("prompt_suggestion");
    }
    Ok(toml::to_string(&config)?)
}

#[derive(Default)]
struct Options {
    model: bool,
    maintenance: bool,
    own_permissions: bool,
}

fn check_args(args: &[OsString]) -> Result<Options> {
    // Check the whole argument list, including tokens a preceding option
    // could otherwise consume. Never include an attached value in an error.
    for arg in args {
        let text = arg.to_string_lossy();
        let flag = text.split('=').next().unwrap_or_default();
        match flag {
            "--leader" | "--leader-socket" => super::refuse_flag(
                Agent::Grok,
                flag,
                "leader sessions were not tested on an alc profile",
            )?,
            "--oauth" => {
                super::refuse_flag(Agent::Grok, flag, "the alc profile supplies the connection")?
            }
            _ => {}
        }
    }
    let mut options = Options::default();
    let mut positional = false;
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if text == "--" {
            break;
        }
        if text.starts_with("--") {
            let (flag, attached) = match text.split_once('=') {
                Some((name, _)) => (name, true),
                None => (text.as_ref(), false),
            };
            options.model |= flag == "--model";
            options.own_permissions |= matches!(
                flag,
                "--permission-mode" | "--always-approve" | "--yolo" | "--no-plan"
            );
            if attached {
                continue;
            }
            match flag {
                "--single" | "--resume" | "--fork" | "--worktree" => {
                    args.next_if(|next| !next.as_encoded_bytes().starts_with(b"-"));
                }
                "--add-dir"
                | "--agent"
                | "--agents"
                | "--allow"
                | "--allowedTools"
                | "--allowed-tools"
                | "--cwd"
                | "--debug-file"
                | "--deny"
                | "--disallowedTools"
                | "--disallowed-tools"
                | "--json-schema"
                | "--model"
                | "--max-turns"
                | "--output-format"
                | "--permission-mode"
                | "--prompt-file"
                | "--prompt-json"
                | "--reasoning-effort"
                | "--effort"
                | "--rules"
                | "--session-id"
                | "--sandbox"
                | "--system-prompt"
                | "--system-prompt-file"
                | "--system-prompt-override"
                | "--tools"
                | "--worktree-ref"
                | "--ref" => {
                    args.next();
                }
                _ => {}
            }
        } else if let Some(short) = text.strip_prefix('-').filter(|s| !s.is_empty()) {
            let mut flags = short.chars();
            while let Some(flag) = flags.next() {
                match flag {
                    'm' | 's' => {
                        options.model |= flag == 'm';
                        if flags.as_str().is_empty() {
                            args.next();
                        }
                        break;
                    }
                    'p' | 'r' | 'w' => {
                        if flags.as_str().is_empty() {
                            args.next_if(|next| !next.as_encoded_bytes().starts_with(b"-"));
                        }
                        break;
                    }
                    'c' | 'h' | 'v' => {}
                    _ => break,
                }
            }
        } else if !positional {
            // Only the first positional word can be a command. Other
            // positional words form a prompt, even if one says "login".
            positional = true;
            match text.as_ref() {
                "login" | "logout" | "setup" | "update" | "agent" | "leader" | "worker"
                | "trace" | "dashboard" | "clone" | "wrap" => {
                    bail!(
                        "`alc grok` does not support this command on a profile. Run `grok {text}` directly"
                    )
                }
                "sessions" | "export" | "usage" | "inspect" | "mcp" | "memory" | "models"
                | "plugin" | "doctor" | "du" | "disk-usage" | "version" | "v" | "completions"
                | "worktree" | "help" => options.maintenance = true,
                _ => {}
            }
        }
    }
    Ok(options)
}

pub(crate) fn has_own_permissions(args: &[OsString]) -> bool {
    check_args(args).map_or(true, |options| {
        options.own_permissions || options.maintenance
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Credentials, Protocol, ProviderKind};
    use crate::launch;
    use std::ffi::OsStr;

    fn store(root: &Path) -> Store {
        Store {
            dir: root.join("alc"),
            config: Config::default(),
            credentials: Credentials::default(),
        }
    }

    fn plan(store: &Store, profile: &str, args: &[&str]) -> Result<LaunchSpec> {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        launch::build(
            store,
            Agent::Grok,
            Some(profile),
            &args,
            &LaunchOverrides::default(),
        )
    }

    fn planned_model(spec: &LaunchSpec) -> &Table {
        let [
            FileSetup::GrokConfig {
                path,
                model: Some(model),
            },
        ] = spec.file_setup.as_slice()
        else {
            panic!("expected a Grok model")
        };
        assert_eq!(
            *path,
            Path::new(&spec.env[OsStr::new("GROK_HOME")]).join("config.toml")
        );
        model
    }

    #[test]
    fn grok_sets_the_backend_headers_and_summary_without_storing_the_key() {
        let root = tempfile::tempdir().unwrap();
        let mut store = store(root.path());
        let key = "sk-grok-test-key";
        let id = r#"vendor/model "quoted""#;
        store.credentials.api_keys.insert("lab".into(), key.into());
        for (protocol, backend, anthropic) in [
            (Protocol::OpenaiChat, "chat_completions", None),
            (Protocol::Dual, "chat_completions", None),
            (Protocol::OpenaiResponses, "responses", None),
            (
                Protocol::AnthropicMessages,
                "messages",
                Some("https://lab.example/anthropic/"),
            ),
            (
                Protocol::AnthropicMessages,
                "messages",
                Some("https://lab.example/anthropic/v1/"),
            ),
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.protocol = protocol;
            provider.model = id.into();
            provider.auth = AuthStyle::Bearer;
            provider.api_key_env = None;
            provider.base_url = Some("https://lab.example/".into());
            provider.anthropic_base_url = anthropic.map(str::to_owned);
            store.config.providers.insert("lab".into(), provider);
            let spec = plan(&store, "lab", &["-p", "how do I login"]).unwrap();
            assert_eq!(spec.args, ["-m", "alc", "-p", "how do I login"]);
            assert_eq!(spec.env[OsStr::new(KEY)], key);
            assert_eq!(spec.env.len(), 2);
            assert!(spec.secret_env.contains(OsStr::new(KEY)));
            assert!(
                spec.redacted_command()
                    .contains("ALC_GROK_API_KEY=<redacted>")
            );
            assert!(!spec.redacted_command().contains(key));
            // The hub receives the planned entry, never the profile key in the setup.
            let setup = serde_json::to_string(&spec.file_setup).unwrap();
            assert!(!setup.contains(key));
            assert_eq!(
                serde_json::from_str::<Vec<FileSetup>>(&setup).unwrap(),
                spec.file_setup
            );
            let text = preview(planned_model(&spec)).unwrap();
            assert!(!text.contains(key));
            let config: Table = toml::from_str(&text).unwrap();
            assert_eq!(config["models"]["default"].as_str(), Some("alc"));
            assert_eq!(config["models"]["session_summary"].as_str(), Some("alc"));
            assert!(config["models"].get("prompt_suggestion").is_none());
            let model = &config["model"]["alc"];
            assert_eq!(model["model"].as_str(), Some(id));
            assert_eq!(model["api_backend"].as_str(), Some(backend));
            assert!(model.get("api_key").is_none());
            if anthropic.is_some() {
                assert_eq!(
                    model["base_url"].as_str(),
                    Some("https://lab.example/anthropic/v1")
                );
                assert_eq!(model["env_key"].as_str(), Some(KEY));
                assert_eq!(model["env_http_headers"]["x-api-key"].as_str(), Some(KEY));
                assert_eq!(
                    model["extra_headers"]["anthropic-version"].as_str(),
                    Some("2023-06-01")
                );
                assert_eq!(spec.env_remove, REMOVE);
            } else {
                assert_eq!(model["base_url"].as_str(), Some("https://lab.example"));
                assert_eq!(model["env_key"].as_str(), Some(KEY));
                assert!(model.get("env_http_headers").is_none());
                assert!(model.get("extra_headers").is_none());
            }
            assert!(!store.dir.exists());
        }
    }

    #[test]
    fn grok_uses_the_profiles_openai_address_as_it_is() {
        let mut custom = Provider::for_kind(ProviderKind::Custom);
        custom.protocol = Protocol::OpenaiChat;
        custom.base_url = Some("https://gateway.example/api/v3/".into());
        let model = model_settings(&custom, custom.api_wire().unwrap(), "test").unwrap();
        assert_eq!(
            model["base_url"].as_str(),
            Some("https://gateway.example/api/v3")
        );
        for (kind, expected) in [
            (
                ProviderKind::Google,
                "https://generativelanguage.googleapis.com/v1beta/openai",
            ),
            (ProviderKind::Zai, "https://api.z.ai/api/paas/v4"),
            (ProviderKind::Xai, "https://api.x.ai/v1"),
            (ProviderKind::Ollama, "http://localhost:11434/v1"),
        ] {
            let provider = Provider::for_kind(kind);
            let model = model_settings(&provider, provider.api_wire().unwrap(), "test").unwrap();
            assert_eq!(model["base_url"].as_str(), Some(expected));
        }
    }

    #[test]
    fn grok_keyless_homes_are_stable_and_separate_and_models_are_not_duplicated() {
        let root = tempfile::tempdir().unwrap();
        let mut store = store(root.path());
        let mut provider = Provider::for_kind(ProviderKind::Ollama);
        provider.api_key_env = None;
        for name in ["one", "two"] {
            store.config.providers.insert(name.into(), provider.clone());
        }
        let home = |name| {
            let spec = plan(&store, name, &[]).unwrap();
            assert_eq!(spec.args, ["-m", "alc"]);
            assert_eq!(spec.env[OsStr::new(KEY)], "alc");
            assert_eq!(spec.env_remove, REMOVE);
            Path::new(&spec.env[OsStr::new("GROK_HOME")]).to_owned()
        };
        assert_eq!(home("one"), home("one"));
        assert_ne!(home("one"), home("two"));
        assert_eq!(home("one").parent().unwrap(), store.dir.join("grok"));
        for args in [
            &["-m", "other"][..],
            &["--model", "other"],
            &["--model=other"],
            &["-mother"],
            &["-cmother"],
        ] {
            assert_eq!(plan(&store, "one", args).unwrap().args, args);
        }
        assert_eq!("grok".parse::<Agent>().unwrap(), Agent::Grok);
        assert_eq!(Agent::Grok.default_provider(), "openrouter");
        assert_eq!(
            launch::agent_binary_override_name(Agent::Grok),
            "ALC_GROK_BIN"
        );
        assert!(!store.dir.exists());
    }

    #[test]
    fn grok_refuses_codex_by_kind_including_a_renamed_login() {
        let root = tempfile::tempdir().unwrap();
        let mut store = store(root.path());
        let login = store.config.providers.remove("codex").unwrap();
        store.config.providers.insert("work".into(), login);
        for name in ["codex", "work"] {
            let error = plan(&store, name, &[]).unwrap_err().to_string();
            assert!(
                error.contains("per-session address") && error.contains("shared config.toml"),
                "{error}"
            );
        }
    }

    #[test]
    fn grok_skips_option_values_and_only_the_first_positional_word_can_be_a_command() {
        let parse =
            |args: &[&str]| check_args(&args.iter().map(OsString::from).collect::<Vec<_>>());
        for option in [
            "--cwd",
            "--agent",
            "--prompt-file",
            "--prompt-json",
            "--model",
            "-m",
            "-s",
            "--ref",
            "--allowedTools",
            "--disallowedTools",
            "--allowed-tools",
            "--effort",
            "--permission-mode",
            "--session-id",
            "--system-prompt",
            "--single",
            "-p",
            "-w",
            "--worktree",
            "--fork",
            "--resume",
            "-r",
        ] {
            assert!(parse(&[option, "login"]).is_ok(), "{option}");
            assert!(parse(&[option, "value", "setup"]).is_err(), "{option}");
        }
        for args in [
            &["--cwd=project", "login"][..],
            &["--fork", "--debug", "leader"],
            &["-r", "--oauth"],
            &["-p", "--leader-socket=/private/path"],
            &["--", "--leader"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        for args in [
            &["how", "do", "I", "login"][..],
            &["-p", "how do I login"],
            &["--", "login"],
            &["-plogin"],
            &["--single=setup"],
        ] {
            assert!(parse(args).is_ok(), "{args:?}");
        }
    }

    #[test]
    fn grok_management_commands_only_need_the_private_home() {
        let root = tempfile::tempdir().unwrap();
        let store = store(root.path());
        for command in [
            "sessions",
            "export",
            "usage",
            "inspect",
            "mcp",
            "memory",
            "models",
            "plugin",
            "doctor",
            "du",
            "version",
            "completions",
            "worktree",
            "help",
            "v",
            "disk-usage",
        ] {
            let spec = plan(&store, "openrouter", &[command]).unwrap();
            assert_eq!(spec.args, [command]);
            assert_eq!(spec.env.len(), 1);
            assert!(spec.env.contains_key(OsStr::new("GROK_HOME")));
            assert!(spec.env_remove.contains(&KEY.into()));
            assert!(matches!(
                spec.file_setup.as_slice(),
                [FileSetup::GrokConfig { model: None, .. }]
            ));
        }
        assert!(!store.dir.exists());
    }

    #[test]
    fn grok_refuses_an_existing_requirements_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("requirements.toml");
        check_requirements(&path).unwrap();
        fs::write(&path, "").unwrap();
        let error = check_requirements(&path).unwrap_err().to_string();
        assert!(error.contains(path.to_str().unwrap()));
        assert!(error.contains("pin the model"));
    }
}
