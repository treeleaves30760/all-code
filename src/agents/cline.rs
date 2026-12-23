use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use chrono::{SecondsFormat, Utc};
use serde_json::json;

use crate::config::{ApiWire, AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, FileSetup, LaunchOverrides, LaunchSpec, bridge_plan, key_or_error,
    openai_style_base_url,
};

pub(crate) const DATA_DIR: &str = "--data-dir";
const SETTINGS: &str = "settings/providers.json";
/// The state locations `cline history` reads besides `CLINE_DATA_DIR`,
/// relative to the data directory.
const STATE_DIRS: [(&str, &str); 2] = [
    ("CLINE_DB_DATA_DIR", "db"),
    ("CLINE_SESSION_DATA_DIR", "sessions"),
];

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    let (_, history) = check_args(passthrough)?;

    // A settings path alone lets a running Cline daemon pair one launch's
    // key and model with another's address. --data-dir isolates the TUI too.
    let dir = super::profile_data_dir(&store.dir, spec.agent, profile_name)?;
    let path = dir.join(SETTINGS);
    // `cline history` ignores --data-dir and listed the user's own sessions.
    // It reads these variables instead. A session must not get them: with
    // them set Cline also looks for folder trust in this directory, and a
    // folder the user already trusted would be refused.
    if history {
        spec.env
            .insert("CLINE_DATA_DIR".into(), dir.clone().into_os_string());
        for (name, part) in STATE_DIRS {
            spec.env
                .insert(name.into(), dir.join(part).into_os_string());
        }
    }
    spec.args.extend([DATA_DIR.into(), dir.into_os_string()]);
    spec.args.extend_from_slice(passthrough);

    let contents = if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Responses)? {
        spec.bridge = Some(plan);
        // apply_bridge fills the file before launch, once the port is known.
        String::new()
    } else {
        let model = overrides.model.as_deref().unwrap_or(&provider.model);
        ensure!(
            !model.trim().is_empty(),
            "Cline CLI needs a model for provider '{profile_name}'"
        );
        let wire = provider
            .api_wire()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        let (base, variable) = match wire {
            ApiWire::Chat | ApiWire::Responses => (
                openai_style_base_url(provider).context("missing OpenAI base URL")?,
                "OPENAI_API_KEY",
            ),
            ApiWire::Messages => {
                // Cline appends just /messages.
                let base = provider
                    .effective_anthropic_base_url()
                    .context("missing Anthropic base URL")?
                    .trim_end_matches('/');
                let base = if base.ends_with("/v1") {
                    base.to_owned()
                } else {
                    format!("{base}/v1")
                };
                (base, "ANTHROPIC_API_KEY")
            }
        };
        let key = if provider.auth == AuthStyle::None {
            // Never let a keyless endpoint inherit the user's own key.
            "alc".to_owned()
        } else {
            key_or_error(
                profile_name,
                provider,
                store.credentials.key_for(profile_name, provider),
            )?
        };
        spec.set_secret_env(variable, key);
        settings(wire, &base, model)
    };

    // Cline saves model changes here. Replace only this file on each run.
    spec.file_setup.push(FileSetup::WriteTemp {
        path,
        contents,
        secret: true,
        cleanup: false,
    });
    Ok(())
}

fn settings(wire: ApiWire, base: &str, model: &str) -> String {
    // Cline 3.0.77 ignores entries without both updatedAt and tokenSource.
    let updated = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let entry = |id: &str| {
        json!({
            "settings": {"provider": id, "model": model, "baseUrl": base},
            "updatedAt": updated,
            "tokenSource": "manual",
        })
    };
    let last = match wire {
        ApiWire::Chat => "openai-compatible",
        ApiWire::Responses => "openai-native",
        ApiWire::Messages => "anthropic",
    };
    // Both OpenAI providers read OPENAI_API_KEY. Leaving either undefined
    // would let it send that key to its own default address.
    let providers = match wire {
        ApiWire::Chat | ApiWire::Responses => json!({
            "openai-compatible": entry("openai-compatible"),
            "openai-native": entry("openai-native"),
        }),
        ApiWire::Messages => json!({"anthropic": entry("anthropic")}),
    };
    json!({
        "version": 1,
        "lastUsedProvider": last,
        "modes": {},
        "providers": providers,
    })
    .to_string()
}

pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    let contents = spec
        .file_setup
        .iter_mut()
        .find_map(|file| match file {
            FileSetup::WriteTemp { path, contents, .. } if path.ends_with(SETTINGS) => {
                Some(contents)
            }
            _ => None,
        })
        .context("the Cline launch has no providers.json to fill in")?;
    *contents = settings(ApiWire::Responses, &format!("{base_url}/v1"), &plan.model);
    spec.set_secret_env("OPENAI_API_KEY", token);
    Ok(())
}

/// Cline keeps session history, logs and a database alongside settings.
/// Delay creation until the launch actually writes the file, including in
/// a shared session, so a preview never changes the filesystem.
pub(crate) fn prepare_dirs(path: &Path) -> Result<()> {
    let settings = path.parent().context("missing Cline settings directory")?;
    let data = settings.parent().context("missing Cline data directory")?;
    crate::remote::restricted_dir(data)?;
    crate::remote::restricted_dir(settings)
}

/// Return whether the user chose an approval mode, and whether the command
/// is `history`. Only the first positional word can be a subcommand, but a
/// flag after a prompt can still change the connection. Never quote the
/// value of a credential flag in an error.
fn check_args(args: &[OsString]) -> Result<(bool, bool)> {
    let mut own_permissions = false;
    let mut history = false;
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
            match flag {
                DATA_DIR => bail!(
                    "`{flag}` would move Cline's provider file. Run `cline` directly to choose a data directory"
                ),
                "--provider" | "--key" | "--zen" => refuse_override(flag)?,
                "--acp" | "--kanban" | "--update" => bail!(
                    "`alc cline` supports sessions and history only. Run `cline {flag}` directly"
                ),
                "--plan" | "--act" | "--yolo" => own_permissions = true,
                "--thinking" if !attached => {
                    args.next_if(|next| !next.as_encoded_bytes().starts_with(b"-"));
                }
                "--cwd" | "--compaction" | "--id" | "--model" | "--system" | "--retries"
                | "--timeout" | "--config" | "--hooks-dir" | "--auto-approve" => {
                    own_permissions |= flag == "--auto-approve";
                    if !attached {
                        args.next();
                    }
                }
                _ => {}
            }
        } else if let Some(short) = text.strip_prefix('-').filter(|s| !s.is_empty()) {
            // A value can be attached, e.g. -mvendor/model or -kKEY.
            let mut flags = short.chars();
            while let Some(flag) = flags.next() {
                match flag {
                    'P' | 'k' | 'z' => refuse_override(&format!("-{flag}"))?,
                    'p' | 'y' => own_permissions = true,
                    'c' | 'm' | 's' | 't' => {
                        if flags.as_str().is_empty() {
                            args.next();
                        }
                        break;
                    }
                    'i' | 'v' | 'V' | 'h' => {}
                    _ => break,
                }
            }
        } else if !positional {
            positional = true;
            history = matches!(text.as_ref(), "history" | "h");
            // history (h) uses the isolated directory. Any other word
            // outside Cline's command list is a prompt.
            if matches!(
                text.as_ref(),
                "auth"
                    | "config"
                    | "plugin"
                    | "skill"
                    | "connect"
                    | "mcp"
                    | "doctor"
                    | "local"
                    | "hook"
                    | "schedule"
                    | "hub"
            ) {
                bail!(
                    "`alc cline` supports sessions and history only. Run `cline {text}` directly"
                );
            }
        }
    }
    Ok((own_permissions, history))
}

fn refuse_override(flag: &str) -> Result<()> {
    let reason = match flag {
        "-z" | "--zen" => {
            "Zen needs the shared Cline daemon, which can mix settings from two launches"
        }
        "-P" | "--provider" => {
            "the provider comes from the alc profile. Put alc's own `--provider` before `cline`"
        }
        _ => "the key comes from the alc profile",
    };
    bail!(
        "cannot pass `{flag}` through `alc cline` because {reason}. Run `cline` directly to use it"
    )
}

pub(crate) fn has_own_permissions(args: &[OsString]) -> bool {
    // build already refused invalid arguments. If that changes, never
    // inject an approval policy into an argument list we cannot interpret.
    check_args(args).map_or(true, |(own, _)| own)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Agent, Config, Credentials, Protocol, ProviderKind, ReasoningEffort};
    use crate::launch;
    use std::ffi::OsStr;

    fn store(root: &Path) -> Store {
        Store {
            dir: root.join("config"),
            config: Config::default(),
            credentials: Credentials::default(),
        }
    }

    fn assert_connection(spec: &LaunchSpec, last: &str, base: &str, model: &str, key: &str) {
        let [
            FileSetup::WriteTemp {
                path,
                contents,
                secret: true,
                cleanup: false,
            },
        ] = spec.file_setup.as_slice()
        else {
            panic!("expected a single private, persistent file")
        };
        assert_eq!(spec.args[0], "--data-dir");
        assert_eq!(
            *path,
            Path::new(&spec.args[1]).join("settings/providers.json")
        );
        let doc: serde_json::Value = serde_json::from_str(contents).unwrap();
        let updated = doc["providers"][last]["updatedAt"].as_str().unwrap();
        let timestamp = chrono::DateTime::parse_from_rfc3339(updated).unwrap();
        assert_eq!(
            updated,
            timestamp.to_rfc3339_opts(SecondsFormat::Millis, true)
        );
        let expected = |id: &str| {
            json!({
                "settings": {"provider": id, "model": model, "baseUrl": base},
                "updatedAt": updated, "tokenSource": "manual",
            })
        };
        let (variable, providers) = if last == "anthropic" {
            (
                "ANTHROPIC_API_KEY",
                json!({"anthropic": expected("anthropic")}),
            )
        } else {
            (
                "OPENAI_API_KEY",
                json!({
                    "openai-compatible": expected("openai-compatible"),
                    "openai-native": expected("openai-native"),
                }),
            )
        };
        assert_eq!(
            doc,
            json!({
                "version": 1, "lastUsedProvider": last, "modes": {}, "providers": providers,
            })
        );
        assert!(!contents.contains("apiKey"));
        assert_eq!(spec.env.len(), 1);
        assert_eq!(spec.env[OsStr::new(variable)], key);
        assert!(spec.secret_env.contains(OsStr::new(variable)));
        assert!(
            spec.redacted_command()
                .contains(&format!("{variable}=<redacted>"))
        );
        if key != "alc" {
            assert!(!contents.contains(key));
            assert!(!spec.redacted_command().contains(key));
            assert!(!spec.args.iter().any(|s| s.to_string_lossy().contains(key)));
        }
    }

    #[test]
    fn each_wire_pins_the_expected_providers_and_keeps_the_key_in_the_environment() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let model = r#"vendor/model "abc""#;
        let key = "sk-cline-unit-secret";
        store.credentials.api_keys.insert("lab".into(), key.into());
        let args = ["-m", "other", "-t", "60", "explain this"].map(OsString::from);
        for (protocol, last, anthropic) in [
            (Protocol::OpenaiChat, "openai-compatible", None),
            (Protocol::Dual, "openai-compatible", None),
            (Protocol::OpenaiResponses, "openai-native", None),
            (
                Protocol::AnthropicMessages,
                "anthropic",
                Some("https://lab.example/anthropic/"),
            ),
            (
                Protocol::AnthropicMessages,
                "anthropic",
                Some("https://lab.example/anthropic/v1/"),
            ),
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.protocol = protocol;
            provider.base_url = Some("https://lab.example/v1/".into());
            provider.anthropic_base_url = anthropic.map(str::to_owned);
            provider.model = model.into();
            provider.api_key_env = None;
            provider.auth = AuthStyle::Bearer;
            store.config.providers.insert("lab".into(), provider);
            let spec = launch::build(
                &store,
                Agent::Cline,
                Some("lab"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap();
            let base = if anthropic.is_some() {
                "https://lab.example/anthropic/v1"
            } else {
                "https://lab.example/v1"
            };
            assert_connection(&spec, last, base, model, key);
            assert_eq!(spec.args[2..], args);
            assert!(!store.dir.exists());
        }
    }

    #[test]
    fn a_missing_profile_model_is_refused_before_preparing_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let mut provider = Provider::for_kind(ProviderKind::Custom);
        provider.base_url = Some("https://lab.example/v1".into());
        provider.model.clear();
        store.config.providers.insert("lab".into(), provider);
        let error = launch::build(
            &store,
            Agent::Cline,
            Some("lab"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("needs a model"));
        assert!(!store.dir.exists());
    }

    #[test]
    fn keyless_profiles_get_a_placeholder_and_distinct_stable_data_directories() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let mut provider = Provider::for_kind(ProviderKind::Ollama);
        provider.api_key_env = None;
        provider.base_url = Some("http://127.0.0.1:9".into());
        for name in ["one", "two"] {
            store.config.providers.insert(name.into(), provider.clone());
        }
        let directory = |name| {
            let overrides = LaunchOverrides {
                model: Some("model".into()),
                ..LaunchOverrides::default()
            };
            let spec = launch::build(&store, Agent::Cline, Some(name), &[], &overrides).unwrap();
            assert_connection(
                &spec,
                "openai-compatible",
                "http://127.0.0.1:9/v1",
                "model",
                "alc",
            );
            let path = Path::new(&spec.args[1]);
            assert_eq!(path.parent().unwrap(), store.dir.join("cline"));
            assert!(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("data-")
            );
            path.to_owned()
        };
        assert_eq!(directory("one"), directory("one"));
        assert_ne!(directory("one"), directory("two"));
        assert_eq!("cline".parse::<Agent>().unwrap(), Agent::Cline);
        assert_eq!(Agent::Cline.default_provider(), "openrouter");
        assert_eq!(
            launch::agent_binary_override_name(Agent::Cline),
            "ALC_CLINE_BIN"
        );
    }

    #[test]
    fn codex_fills_both_providers_with_the_responses_bridge_and_uses_its_secret() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let provider = store.config.providers.get_mut("codex").unwrap();
        provider.codex_home = Some(temp.path().to_string_lossy().into_owned());
        provider.reasoning_effort = Some(ReasoningEffort::Medium);
        let overrides = LaunchOverrides {
            model: Some("gpt-6.3-astra".into()),
            ..LaunchOverrides::default()
        };
        let mut spec = launch::build(
            &store,
            Agent::Cline,
            Some("codex"),
            &["-i".into()],
            &overrides,
        )
        .unwrap();
        let plan = spec.bridge.clone().unwrap();
        assert_eq!(plan.api, BridgeApi::Responses);
        assert!(spec.env.is_empty());
        let args = spec.args.clone();
        crate::agents::apply_bridge(&mut spec, "http://127.0.0.1:9", "session-secret", &plan)
            .unwrap();
        assert_connection(
            &spec,
            "openai-native",
            "http://127.0.0.1:9/v1",
            "gpt-6.3-astra",
            "session-secret",
        );
        assert_eq!(spec.args, args);
    }

    #[test]
    fn every_required_value_is_skipped_and_only_the_first_positional_is_a_command() {
        for option in [
            "-c",
            "--cwd",
            "--compaction",
            "--id",
            "-m",
            "--model",
            "-s",
            "--system",
            "--retries",
            "-t",
            "--timeout",
            "--config",
            "--hooks-dir",
            "--auto-approve",
        ] {
            for value in ["auth", "--key=private", "--zen", "-P"] {
                let args = [option, value, "prompt", "hub"].map(OsString::from);
                assert_eq!(
                    check_args(&args).unwrap(),
                    (option == "--auto-approve", false)
                );
            }
            let args = [option, "value", "connect"].map(OsString::from);
            assert!(check_args(&args).is_err(), "{option}");
        }
        for args in [
            &["--thinking", "level", "auth"][..],
            &["--thinking", "-i", "auth"],
            &["--thinking=level", "auth"],
            &["-mvendor/name", "auth"],
            &["--system=prompt", "auth"],
            &["explain", "--provider=other"],
            &["-iz"],
            &["-Pother"],
            &["-kprivate"],
        ] {
            assert!(
                check_args(&args.iter().map(OsString::from).collect::<Vec<_>>()).is_err(),
                "{args:?}"
            );
        }
        assert_eq!(
            check_args(&["--".into(), "--zen".into()]).unwrap(),
            (false, false)
        );
    }

    #[test]
    fn only_history_gets_the_directory_variables() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let mut provider = Provider::for_kind(ProviderKind::Ollama);
        provider.base_url = Some("http://127.0.0.1:9".into());
        provider.model = "local".into();
        store.config.providers.insert("lab".into(), provider);
        let build = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            launch::build(
                &store,
                Agent::Cline,
                Some("lab"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap()
        };

        // `cline history` reads the variables and ignores --data-dir.
        for args in [&["history"][..], &["h"], &["-v", "history", "--json"]] {
            let spec = build(args);
            let dir = Path::new(&spec.args[1]);
            assert_eq!(spec.env[OsStr::new("CLINE_DATA_DIR")], dir.as_os_str());
            assert_eq!(spec.env[OsStr::new("CLINE_DB_DATA_DIR")], dir.join("db"));
            assert_eq!(
                spec.env[OsStr::new("CLINE_SESSION_DATA_DIR")],
                dir.join("sessions")
            );
        }

        // A session keeps the user's own folder trust, so it gets none of
        // them: not for a prompt, and not for a prompt that says "history".
        for args in [
            &[][..],
            &["-i"],
            &["explain the history command"],
            &["-s", "history", "task"],
            &["task", "history"],
        ] {
            let spec = build(args);
            assert!(
                !spec
                    .env
                    .keys()
                    .any(|name| name.to_string_lossy().starts_with("CLINE_")),
                "{args:?}"
            );
        }
    }
}
