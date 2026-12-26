use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

use crate::config::{Agent, ApiWire, AuthStyle, Provider, Store};
use crate::launch::{
    FileSetup, LaunchOverrides, LaunchSpec, account_home, home_dir, key_or_error,
    openai_style_base_url,
};

const KEY: &str = "ALC_JUNIE_API_KEY";
const REFERENCE: &str = "${ALC_JUNIE_API_KEY}";
const REMOVE: &[&str] = &[
    "JUNIE_MODEL",
    "JUNIE_MODEL_LOCATIONS",
    "JUNIE_MODEL_DEFAULT_LOCATIONS",
    "JUNIE_MODEL_CONFIG",
    "JUNIE_LLM_PROVIDER",
    "JUNIE_PROXY_CONFIG",
    "JUNIE_SLOW_MODEL",
    "JUNIE_API_KEY",
    "JUNIE_OPENAI_API_KEY",
    "JUNIE_ANTHROPIC_API_KEY",
    "JUNIE_GOOGLE_API_KEY",
    "JUNIE_GROK_API_KEY",
    "JUNIE_META_API_KEY",
    "JUNIE_OPENROUTER_API_KEY",
    "JUNIE_LITELLM_URL",
    "JUNIE_LITELLM_API_KEY",
    "JUNIE_SERVICE_ACCOUNT_ID",
    "JUNIE_SERVICE_ACCOUNT_SECRET",
    "JUNIE_WORKSPACE_ID",
    "JUNIE_SECRETS_JSON",
    "JUNIE_STAGING",
    "JUNIE_TBE_BEDROCK_BASE_URL",
    "JUNIE_LOCAL_MODEL_TEST_MODE",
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
    // Only remove these from the child. The profile itself may use one as its key.
    spec.env_remove.extend(REMOVE.iter().map(OsString::from));
    if options.maintenance {
        spec.env_remove.push(KEY.into());
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    let id = overrides.model.as_deref().unwrap_or(&provider.model);
    ensure!(
        !id.trim().is_empty(),
        "Junie CLI needs a model for provider '{profile_name}'"
    );
    let folder = super::profile_data_dir(&store.dir, Agent::Junie, profile_name)?;
    let name = format!("alc-{}", super::profile_hash(profile_name));
    let file = format!("{name}.json");
    // Unit tests use explicit temporary homes and projects.
    let mut own_models = true;
    if !cfg!(test) {
        let homes = homes(env::var_os("JUNIE_HOME"), || {
            let account = account_home().context(
                "cannot look up the home of this account, where Junie keeps its files. Set `JUNIE_HOME` or run `junie` directly.",
            )?;
            Ok([home_dir(), account])
        })?;
        // In testing Junie took `JUNIE_SESSION_ID` like the option, and the
        // option won when both were set. `JUNIE_RESUME` showed no effect and
        // is counted all the same.
        let from_env = |name| env::var_os(name).filter(|value| !value.is_empty());
        let mut sessions = options.sessions;
        if let Some(id) = from_env("JUNIE_SESSION_ID") {
            let id = id
                .to_str()
                .context("cannot check a non-UTF-8 JUNIE_SESSION_ID")?;
            sessions.push(session_id(id).to_owned());
        }
        // Without an id, `--resume` means the session used last. A link
        // given as the task is checked too but does not stand in for an id.
        let latest = sessions.iter().all(String::is_empty)
            && (options.resume
                || from_env("JUNIE_RESUME").is_some()
                || from_env("JUNIE_FORK_SESSION").is_some());
        sessions.extend(options.links);
        let projects = std::iter::once(env::current_dir()?)
            .chain(options.projects)
            .chain(env::var_os("JUNIE_PROJECT").map(PathBuf::from))
            .chain(
                homes
                    .iter()
                    .flat_map(|home| session_projects(home, &sessions, latest)),
            );
        own_models = check_locations(&homes, projects, &file)?;
    }
    spec.file_setup.push(FileSetup::WriteTemp {
        path: folder.join(&file),
        contents: model_settings(provider, id)
            .with_context(|| format!("cannot build a Junie model for provider '{profile_name}'"))?,
        secret: true,
        cleanup: false,
    });
    if provider.auth == AuthStyle::None {
        spec.env_remove.push(KEY.into());
    } else {
        let key = key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?;
        spec.set_secret_env(KEY, key);
    }
    let mut location = OsString::from("--model-location=");
    location.push(folder);
    spec.args.push(location);
    spec.args.push(format!("--model=custom:{name}").into());
    if !own_models {
        // Nothing is lost by turning off folders that hold nothing, and a
        // file that turns up later, in a project opened from inside Junie,
        // is then not read. With files of the user's own they stay on:
        // Junie 26.12.2 does not start with them off when a config names a
        // model from one of them.
        spec.args.push("--model-default-locations=false".into());
    }
    spec.args.extend_from_slice(passthrough);
    Ok(())
}

fn model_settings(provider: &Provider, id: &str) -> Result<String> {
    // Junie uses the full endpoint verbatim, including the resource path.
    let wire = provider.api_wire().context("missing API base URL")?;
    let (api_type, url) = match wire {
        ApiWire::Chat | ApiWire::Responses => {
            let base = openai_style_base_url(provider).context("missing OpenAI base URL")?;
            if wire == ApiWire::Chat {
                ("OpenAICompletion", format!("{base}/chat/completions"))
            } else {
                ("OpenAIResponses", format!("{base}/responses"))
            }
        }
        ApiWire::Messages => {
            let base = provider
                .effective_anthropic_base_url()
                .context("missing Anthropic base URL")?;
            ("Anthropic", format!("{base}/v1/messages"))
        }
    };
    let mut model = json!({"id": id, "baseUrl": url, "apiType": api_type});
    // Even for Anthropic, Junie sends apiKey as a Bearer token.
    match (wire, provider.auth) {
        (_, AuthStyle::None) => {}
        (ApiWire::Messages, AuthStyle::ApiKey) => {
            model["extraHeaders"] = json!({"x-api-key": REFERENCE});
        }
        _ => model["apiKey"] = json!(REFERENCE),
    }
    Ok(serde_json::to_string(&model)?)
}

/// The folders Junie may keep its own files in: `JUNIE_HOME` when it is set,
/// else `.junie` under each home that `users` gives. `users` is not asked
/// when `JUNIE_HOME` settles it.
///
/// Junie 26.12.2 on macOS took the home the system records for the account
/// and did not read `HOME`. A shell can point `HOME` elsewhere, so alc looks
/// in both; which of the two Junie uses on other systems was not measured.
fn homes(
    named: Option<OsString>,
    users: impl FnOnce() -> Result<[Option<PathBuf>; 2]>,
) -> Result<Vec<PathBuf>> {
    if let Some(home) = named.filter(|path| !path.is_empty()) {
        return Ok(vec![home.into()]);
    }
    let mut homes: Vec<PathBuf> = users()?
        .into_iter()
        .flatten()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join(".junie"))
        .collect();
    homes.dedup();
    ensure!(
        !homes.is_empty(),
        "cannot check Junie's model folder without a home directory"
    );
    Ok(homes)
}

// Junie gives both default locations priority over --model-location.
// Check projects even before trust is granted in the interactive screen.
// The answer is whether any of these folders holds anything at all. That
// covers every project handed in, also the ones `session_projects` adds as
// a margin, so a folder Junie will not read can keep the answer at "yes".
fn check_locations(
    homes: &[PathBuf],
    projects: impl IntoIterator<Item = PathBuf>,
    file: &str,
) -> Result<bool> {
    let mut in_use = false;
    let locations = homes
        .iter()
        .cloned()
        .chain(projects.into_iter().map(|project| project.join(".junie")));
    for location in locations {
        let folder = location.join("models");
        let path = folder.join(file);
        let cannot_check = || {
            anyhow::anyhow!(
                "cannot check {}. Fix the location or run `junie` directly.",
                path.display()
            )
        };
        // A filename lookup alone can succeed even if the folder is unreadable.
        match fs::read_dir(&folder) {
            // An entry that cannot be read counts as one that is there.
            Ok(mut entries) => in_use |= entries.next().is_some(),
            Err(error) if error.kind() == ErrorKind::NotFound && !folder.is_symlink() => continue,
            Err(_) => return Err(cannot_check()),
        }
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(cannot_check()),
            Ok(_) => bail!(
                "{} would replace the model profile alc supplies. Remove it or run `junie` directly.",
                path.display()
            ),
        }
    }
    Ok(in_use)
}

/// The projects of the sessions Junie is asked to reopen: those in `named`
/// and, with `latest`, the one used last.
///
/// Junie 26.12.2 runs a reopened session in the project recorded for it in
/// `sessions/index.jsonl` under its home, whatever the current folder and
/// `--project` say, and reads that project's `.junie` folder once the project
/// is trusted. With `--resume` and no id it takes the session with the newest
/// `updatedAt`. A session without a record ran in the current folder, so no
/// record means nothing more to check.
///
/// `sessions/<id>/summary.json` and `lastPromptAt` are read as well, although
/// Junie did not follow them in testing. Only a file with the name alc gives
/// its own model file stops a launch, so the wider search costs little.
fn session_projects(home: &Path, named: &[String], latest: bool) -> Vec<PathBuf> {
    if named.is_empty() && !latest {
        return Vec::new();
    }
    let sessions = home.join("sessions");
    let index: Vec<serde_json::Value> = fs::read_to_string(sessions.join("index.jsonl"))
        .map(|raw| {
            raw.lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        })
        .unwrap_or_default();
    let mut projects: Vec<PathBuf> = Vec::new();
    let mut add = |record: &serde_json::Value| {
        let project = record["projectDir"].as_str().filter(|dir| !dir.is_empty());
        if let Some(project) = project.map(PathBuf::from)
            && !projects.contains(&project)
        {
            projects.push(project);
        }
    };
    for id in named {
        index
            .iter()
            .filter(|entry| entry["sessionId"].as_str() == Some(id))
            .for_each(&mut add);
        // Only an id that is one plain name is also a folder of the store.
        let mut parts = Path::new(id).components();
        if let (Some(Component::Normal(_)), None) = (parts.next(), parts.next())
            && let Ok(raw) = fs::read_to_string(sessions.join(id).join("summary.json"))
            && let Ok(summary) = serde_json::from_str(&raw)
        {
            add(&summary);
        }
    }
    if latest {
        for field in ["updatedAt", "lastPromptAt"] {
            let newest = index.iter().filter_map(|entry| entry[field].as_f64());
            let Some(newest) = newest.reduce(f64::max) else {
                continue;
            };
            index
                .iter()
                .filter(|entry| entry[field].as_f64() == Some(newest))
                .for_each(&mut add);
        }
    }
    projects
}

/// The session a `--session-id` value or a task names: an id, or a
/// `junie://sessions/<id>` link.
fn session_id(value: &str) -> &str {
    let id = value.strip_prefix(SESSION_LINK).unwrap_or(value);
    id.split(['/', '?', '#']).next().unwrap_or(id)
}

const SESSION_LINK: &str = "junie://sessions/";

#[derive(Default, Debug)]
struct Options {
    maintenance: bool,
    projects: Vec<PathBuf>,
    /// The values of `--session-id`. Junie runs a session in its own project.
    sessions: Vec<String>,
    /// Sessions named by a `junie://sessions/<id>` link given as the task.
    links: Vec<String>,
    /// `--resume` or `--fork-session`: without an id, the last session used.
    resume: bool,
}

fn check_args(args: &[OsString]) -> Result<Options> {
    let mut options = Options::default();
    let mut positional = false;
    let mut expecting_value = false;
    for (index, arg) in args.iter().enumerate() {
        if arg == "--" {
            // What follows is the task, which may be a link to a session.
            if let (false, Some(task)) = (positional, args.get(index + 1))
                && let Some(link) = task.to_string_lossy().strip_prefix(SESSION_LINK)
            {
                options.links.push(session_id(link).to_owned());
            }
            break;
        }
        // Even in an option's value position, check for connection overrides
        // and argument files. Never include the value in an error.
        let text = arg.to_string_lossy();
        if text.starts_with('@') {
            bail!(
                "cannot pass `@file` through `alc junie` because Junie reads more options from that file. \
                 Put a task starting with `@` after `--` or in `--task=`."
            );
        }
        let (mut flag, mut attached) = match text.split_once('=') {
            Some((name, rest)) => (name, Some(rest)),
            None => (text.as_ref(), None),
        };
        // In a cluster, -h takes no value. Everything after -p or -c
        // belongs to its argument, even if it starts with an 'a'.
        if let Some(short) = text.strip_prefix('-').filter(|s| !s.starts_with('-')) {
            let rest = short.trim_start_matches('h');
            if !expecting_value && rest.len() < short.len() {
                options.maintenance = true;
            }
            if let Some(option @ ('p' | 'c' | 'a')) = rest.chars().next() {
                flag = match option {
                    'p' => "--project",
                    'c' => "--cache-dir",
                    _ => "-a",
                };
                // Junie keeps an `=` here: `-p=dir` names the folder `=dir`.
                attached = (rest.len() > 1).then(|| &rest[1..]);
            }
        }
        match flag {
            "--model" | "--provider" | "--model-location" | "--model-default-locations" => {
                super::refuse_flag(Agent::Junie, flag, "the alc profile supplies the model")?
            }
            "--auth"
            | "-a"
            | "--service-account-id"
            | "--service-account-secret"
            | "--workspace-id"
            | "--openai-api-key"
            | "--anthropic-api-key"
            | "--grok-api-key"
            | "--meta-api-key"
            | "--openrouter-api-key"
            | "--google-api-key"
            | "--litellm-url"
            | "--litellm-api-key" => super::refuse_flag(
                Agent::Junie,
                flag,
                "the alc profile supplies the connection",
            )?,
            "--acp" | "--ship" | "--demo" | "--demo-host" => {
                super::refuse_flag(Agent::Junie, flag, "it was not tested on an alc profile")?
            }
            _ => {}
        }
        if expecting_value {
            expecting_value = false;
            continue;
        }
        if flag == "--project" {
            if let Some(path) = attached {
                ensure!(
                    arg.to_str().is_some(),
                    "cannot check a non-UTF-8 Junie project argument"
                );
                options.projects.push(path.into());
            } else if let Some(path) = args.get(index + 1) {
                options.projects.push(path.into());
            }
        }
        if flag == "--session-id" {
            let next = args.get(index + 1).filter(|_| attached.is_none());
            ensure!(
                arg.to_str().is_some() && next.is_none_or(|next| next.to_str().is_some()),
                "cannot check a non-UTF-8 Junie session argument"
            );
            let value = attached.or_else(|| next.and_then(|next| next.to_str()));
            options
                .sessions
                .extend(value.map(|value| session_id(value).to_owned()));
        }
        options.resume |= matches!(flag, "--resume" | "--fork-session");
        if text.starts_with('-') && text != "-" {
            options.maintenance |= matches!(flag, "--help" | "--version");
            expecting_value = attached.is_none() && takes_value(flag);
        } else if !positional {
            positional = true;
            // As the task, a link opens that session. `--task=<link>` was
            // read as plain words in testing.
            if let Some(link) = text.strip_prefix(SESSION_LINK) {
                options.links.push(session_id(link).to_owned());
            }
            match text.as_ref() {
                "update" | "continue-session" => bail!(
                    "`alc junie` does not support this command on a profile. Run `junie {text}` directly"
                ),
                "help" | "list-models" | "cache" | "teleport-session" => options.maintenance = true,
                _ => {}
            }
        }
    }
    Ok(options)
}

fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--task"
            | "--prompt"
            | "--system-prompt"
            | "--session-id"
            | "--share-anonymous-statistics"
            | "--max-steps"
            | "--allowed-tools"
            | "--project"
            | "--input-format"
            | "--output-format"
            | "--json-output-file"
            | "--cache-dir"
            | "--agent-mode"
            | "--guidelines-filename"
            | "--ide-guidelines"
            | "--max-rounds"
            | "--config-location"
            | "--config-default-locations"
            | "--effort"
            | "--mcp-default-locations"
            | "--mcp-location"
            | "--extensions-default-location"
            | "--skill-default-locations"
            | "--skill-location"
            | "--command-default-location"
            | "--command-location"
            | "--agent"
            | "--agent-default-location"
            | "--agent-location"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Credentials, ProviderKind};
    use crate::launch;
    use std::ffi::OsStr;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn junie_writes_full_endpoints_and_the_header_for_each_auth_style() {
        let temp = tempfile::tempdir().unwrap();
        for (kind, api, endpoint) in [
            (
                ProviderKind::Openrouter,
                "OpenAICompletion",
                "https://openrouter.ai/api/v1/chat/completions",
            ),
            (
                ProviderKind::Openai,
                "OpenAIResponses",
                "https://api.openai.com/v1/responses",
            ),
            (
                ProviderKind::Anthropic,
                "Anthropic",
                "https://api.anthropic.com/v1/messages",
            ),
        ] {
            for auth in AuthStyle::ALL {
                let mut provider = Provider::for_kind(kind);
                provider.auth = auth;
                provider.api_key_env = None;
                let mut store = Store {
                    dir: temp.path().to_owned(),
                    config: Config::default(),
                    credentials: Credentials::default(),
                };
                store.config.providers.insert("lab".into(), provider);
                if auth != AuthStyle::None {
                    store
                        .credentials
                        .api_keys
                        .insert("lab".into(), "sk-junie-test".into());
                }
                let user = args(&["-p", "a project", "--skip-update-check", "my task"]);
                let overrides = LaunchOverrides {
                    model: Some("lab/\"model\"".into()),
                    ..Default::default()
                };
                let spec =
                    launch::build(&store, Agent::Junie, Some("lab"), &user, &overrides).unwrap();
                let [
                    FileSetup::WriteTemp {
                        path,
                        contents,
                        secret: true,
                        cleanup: false,
                    },
                ] = spec.file_setup.as_slice()
                else {
                    panic!("expected a private Junie model file")
                };
                let hash = super::super::profile_hash("lab");
                let folder = temp.path().join("junie").join(format!("data-{hash}"));
                assert_eq!(path, &folder.join(format!("alc-{hash}.json")));
                assert_eq!(
                    spec.args[0],
                    OsString::from(format!("--model-location={}", folder.display()))
                );
                assert_eq!(
                    spec.args[1],
                    OsString::from(format!("--model=custom:alc-{hash}"))
                );
                assert_eq!(spec.args[2..], user);
                let mut expected =
                    json!({"id": "lab/\"model\"", "baseUrl":endpoint, "apiType":api});
                if auth == AuthStyle::None {
                    assert!(spec.env.is_empty());
                    assert!(spec.env_remove.contains(&KEY.into()));
                } else {
                    assert_eq!(spec.env[OsStr::new(KEY)], "sk-junie-test");
                    assert!(
                        spec.redacted_command()
                            .contains("ALC_JUNIE_API_KEY=<redacted>")
                    );
                    assert!(!spec.env_remove.contains(&KEY.into()));
                    if kind == ProviderKind::Anthropic && auth == AuthStyle::ApiKey {
                        expected["extraHeaders"] = json!({"x-api-key":"${ALC_JUNIE_API_KEY}"});
                    } else {
                        expected["apiKey"] = json!("${ALC_JUNIE_API_KEY}");
                    }
                }
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(contents).unwrap(),
                    expected
                );
                assert!(!contents.contains("sk-junie-test"));
                assert!(!spec.redacted_command().contains("sk-junie-test"));
                assert!(!folder.exists());
            }
        }
        let mut provider = Provider::for_kind(ProviderKind::Anthropic);
        provider.anthropic_base_url = Some("https://gateway.test/custom/v1/".into());
        let json: serde_json::Value =
            serde_json::from_str(&model_settings(&provider, "m").unwrap()).unwrap();
        assert_eq!(json["baseUrl"], "https://gateway.test/custom/v1/messages");
    }

    #[test]
    fn junie_requires_a_nonempty_model_before_looking_up_the_key() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store {
            dir: temp.path().to_owned(),
            config: Config::default(),
            credentials: Credentials::default(),
        };
        let overrides = LaunchOverrides {
            model: Some("  ".into()),
            ..Default::default()
        };
        let error = launch::build(&store, Agent::Junie, None, &[], &overrides)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Junie CLI needs a model for provider 'openrouter'"),
            "{error}"
        );
    }

    #[test]
    fn junie_refuses_overrides_even_in_value_positions_without_quoting_values() {
        for flag in [
            "--model",
            "--provider",
            "--model-location",
            "--model-default-locations",
            "--auth",
            "-a",
            "--service-account-id",
            "--service-account-secret",
            "--workspace-id",
            "--openai-api-key",
            "--anthropic-api-key",
            "--grok-api-key",
            "--meta-api-key",
            "--openrouter-api-key",
            "--google-api-key",
            "--litellm-url",
            "--litellm-api-key",
            "--acp",
            "--ship",
            "--demo",
            "--demo-host",
        ] {
            for words in [
                args(&[flag, "hidden"]),
                args(&["task", &format!("{flag}=hidden")]),
                args(&["--prompt", flag, "hidden"]),
            ] {
                let error = check_args(&words).unwrap_err().to_string();
                assert!(error.contains(flag) && !error.contains("hidden"), "{error}");
            }
        }
        for option in ["-ahidden", "-ha", "-hahidden", "-hha=hidden", "@hidden"] {
            let error = check_args(&args(&[option])).unwrap_err().to_string();
            assert!(!error.contains("hidden"), "{error}");
            assert!(
                error.contains(if option.starts_with('@') {
                    "--task="
                } else {
                    "-a"
                }),
                "{error}"
            );
        }
        assert!(check_args(&args(&["--system-prompt", "@file"])).is_err());
        assert!(check_args(&args(&["--task=@file", "--mod"])).is_ok());
        let after = check_args(&args(&[
            "--", "update", "@file", "-a", "--help", "--model", "-pdir",
        ]))
        .unwrap();
        assert!(!after.maintenance && after.projects.is_empty());
    }

    #[test]
    fn junie_recognizes_only_the_first_positional_and_keeps_all_project_paths() {
        let opts = check_args(&args(&[
            "--project",
            "update",
            "--project=two",
            "-pthree",
            "-p",
            "a",
            "-p=five",
            "-cache",
            "--task",
            "help",
            "task",
            "update",
        ]))
        .unwrap();
        assert!(!opts.maintenance);
        assert_eq!(
            opts.projects,
            ["update", "two", "three", "a", "=five"].map(PathBuf::from)
        );
        for command in ["update", "continue-session"] {
            let err = check_args(&args(&["--task", "anything", "-c", "cache", command]))
                .unwrap_err()
                .to_string();
            assert!(err.contains(&format!("junie {command}")), "{err}");
        }
        for option in [
            "--task",
            "--prompt",
            "--system-prompt",
            "--session-id",
            "--share-anonymous-statistics",
            "--max-steps",
            "--allowed-tools",
            "--project",
            "--input-format",
            "--output-format",
            "--json-output-file",
            "--cache-dir",
            "--agent-mode",
            "--guidelines-filename",
            "--ide-guidelines",
            "--max-rounds",
            "--config-location",
            "--config-default-locations",
            "--effort",
            "--mcp-default-locations",
            "--mcp-location",
            "--extensions-default-location",
            "--skill-default-locations",
            "--skill-location",
            "--command-default-location",
            "--command-location",
            "--agent",
            "--agent-default-location",
            "--agent-location",
            "-p",
            "-c",
        ] {
            assert!(
                check_args(&args(&[option, "update", "help"]))
                    .unwrap()
                    .maintenance,
                "{option}"
            );
        }
    }

    #[test]
    fn junie_notes_the_sessions_the_arguments_reopen() {
        let named = |words: &[&str]| {
            let options = check_args(&args(words)).unwrap();
            (options.sessions, options.links, options.resume)
        };
        let one = vec!["session-1".to_owned()];
        assert_eq!(
            named(&["--session-id=session-1"]),
            (one.clone(), vec![], false)
        );
        assert_eq!(
            named(&["--session-id", "session-1", "--resume"]),
            (one.clone(), vec![], true)
        );
        assert_eq!(
            named(&["--session-id=junie://sessions/session-1", "--fork-session"]),
            (one.clone(), vec![], true)
        );
        // Junie takes the last of several ids. All of them are kept.
        assert_eq!(
            named(&["--session-id=session-1", "--session-id", "", "--resume"]).0,
            ["session-1", ""]
        );
        // A link given as the task opens that session.
        for words in [
            &["junie://sessions/session-1"][..],
            &["--", "junie://sessions/session-1"],
            &["--resume", "junie://sessions/session-1/"],
        ] {
            let resume = words[0] == "--resume";
            assert_eq!(named(words), (vec![], one.clone(), resume), "{words:?}");
        }
        // Other tasks and option values name no session.
        for words in [
            &["session-1"][..],
            &["--task", "junie://sessions/session-1"],
            &["--task=junie://sessions/session-1"],
            &["--prompt", "--session-id=session-1"],
            &["a task", "junie://sessions/session-1"],
            &["--", "--session-id=session-1", "--resume"],
        ] {
            assert_eq!(named(words), (vec![], vec![], false), "{words:?}");
        }
    }

    #[test]
    fn junie_finds_the_project_of_a_session_in_the_records_junie_keeps() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let sessions = home.join("sessions");
        fs::create_dir_all(sessions.join("session-b")).unwrap();
        let index = |lines: &[&str]| {
            fs::write(sessions.join("index.jsonl"), lines.join("\n")).unwrap();
        };
        index(&[
            r#"{"sessionId":"session-a","projectDir":"/project/a","updatedAt":30,"lastPromptAt":10}"#,
            "not a record",
            r#"{"sessionId":"session-b","projectDir":"/project/b","updatedAt":20,"lastPromptAt":40}"#,
            r#"{"sessionId":"session-c","projectDir":"/project/c","updatedAt":10,"lastPromptAt":5}"#,
            r#"{"sessionId":"session-c","projectDir":"/project/c-again","updatedAt":1}"#,
            r#"{"sessionId":"session-d","projectDir":"","updatedAt":2}"#,
            r#"{"sessionId":"session-e","updatedAt":3}"#,
        ]);
        fs::write(
            sessions.join("session-b/summary.json"),
            r#"{"sessionId":"session-b","projectDir":"/project/b-summary"}"#,
        )
        .unwrap();
        let found = |named: &[&str], latest| {
            let named: Vec<String> = named.iter().map(|id| (*id).to_owned()).collect();
            session_projects(home, &named, latest)
        };
        let paths = |dirs: &[&str]| dirs.iter().map(PathBuf::from).collect::<Vec<_>>();

        assert_eq!(found(&["session-a"], false), paths(&["/project/a"]));
        // The summary of a session is read beside the index.
        assert_eq!(
            found(&["session-b"], false),
            paths(&["/project/b", "/project/b-summary"])
        );
        // Every record of an id counts, and every id that was given.
        assert_eq!(
            found(&["session-c", "session-a"], false),
            paths(&["/project/c", "/project/c-again", "/project/a"])
        );
        // An id is matched whole. One without a project adds nothing.
        for id in ["session", "", "../session-b", "session-d", "session-e"] {
            assert!(found(&[id], false).is_empty(), "{id}");
        }
        // The session used last: the newest by either time Junie records.
        assert_eq!(found(&[], true), paths(&["/project/a", "/project/b"]));
        assert_eq!(
            found(&["session-c"], true),
            paths(&["/project/c", "/project/c-again", "/project/a", "/project/b"])
        );
        assert!(found(&[], false).is_empty());
        assert!(session_projects(&home.join("missing"), &[], true).is_empty());

        // Sessions that share the newest time are all checked.
        index(&[
            r#"{"sessionId":"session-a","projectDir":"/project/a","updatedAt":30}"#,
            r#"{"sessionId":"session-b","projectDir":"/project/b","updatedAt":30.0}"#,
            r#"{"sessionId":"session-c","projectDir":"/project/c","updatedAt":29}"#,
        ]);
        assert_eq!(found(&[], true), paths(&["/project/a", "/project/b"]));
    }

    #[test]
    fn junie_checks_exact_names_and_reports_unreadable_locations() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let project = temp.path().join("project");
        let check = || {
            check_locations(
                std::slice::from_ref(&home),
                [project.clone()],
                "alc-test.json",
            )
        };
        // Missing and empty folders hold no model of the user's own.
        assert!(!check().unwrap());
        // Build the path the way the check does: Windows prints `\`, not `/`.
        for folder in [home.join("models"), project.join(".junie").join("models")] {
            fs::create_dir_all(&folder).unwrap();
            assert!(!check().unwrap());
            fs::write(folder.join("other.json"), "other").unwrap();
            assert!(check().unwrap());
            let file = folder.join("alc-test.json");
            fs::write(&file, "shadow-file-body").unwrap();
            let err = check().unwrap_err().to_string();
            assert!(
                err.contains(&file.display().to_string()) && !err.contains("shadow-file-body"),
                "{err}"
            );
            fs::remove_file(file).unwrap();
            fs::remove_file(folder.join("other.json")).unwrap();
        }
        // A file of the user's own in one folder does not end the search.
        fs::write(home.join("models/other.json"), "other").unwrap();
        let later = project.join(".junie/models/alc-test.json");
        fs::write(&later, "shadow-file-body").unwrap();
        assert!(check().is_err());
        fs::remove_file(later).unwrap();
        // Anything in a folder counts, not only model files.
        fs::remove_file(home.join("models/other.json")).unwrap();
        fs::create_dir(home.join("models/.kept")).unwrap();
        assert!(check().unwrap());
        let bad = temp.path().join("unreadable");
        fs::create_dir(&bad).unwrap();
        fs::write(bad.join("models"), "file in place of directory").unwrap();
        let err = check_locations(std::slice::from_ref(&bad), [], "alc-test.json")
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot check"), "{err}");
    }

    #[test]
    fn junie_checks_the_home_of_the_account_beside_the_one_the_shell_names() {
        let path = |name: &str| Some(PathBuf::from(name));
        let both = |shell: Option<PathBuf>, account: Option<PathBuf>| {
            homes(None, || Ok([shell, account])).map_err(|error| error.to_string())
        };
        let under = |name: &str| Path::new(name).join(".junie");
        // `JUNIE_HOME` is the folder itself and stands alone: the homes are
        // not even looked up.
        assert_eq!(
            homes(Some("named".into()), || panic!("not needed")).unwrap(),
            [PathBuf::from("named")]
        );
        assert_eq!(
            homes(Some(OsString::new()), || Ok([path("shell"), None])).unwrap(),
            [under("shell")]
        );
        assert_eq!(
            both(path("shell"), path("account")).unwrap(),
            [under("shell"), under("account")]
        );
        // The usual case: both are the same folder.
        assert_eq!(both(path("same"), path("same")).unwrap(), [under("same")]);
        assert_eq!(both(None, path("account")).unwrap(), [under("account")]);
        for none in [both(Some(PathBuf::new()), None), both(None, None)] {
            assert!(none.unwrap_err().contains("without a home directory"));
        }
        // A lookup that failed stops the launch: it is not "no other home".
        let failed = homes(None, || bail!("lookup failed")).unwrap_err();
        assert_eq!(failed.to_string(), "lookup failed");

        // A file in the second home stops the launch and counts as in use.
        let temp = tempfile::tempdir().unwrap();
        let found = both(
            Some(temp.path().join("shell")),
            Some(temp.path().join("account")),
        )
        .unwrap();
        let check = || check_locations(&found, [], "alc-test.json");
        assert!(!check().unwrap());
        let models = found[1].join("models");
        fs::create_dir_all(&models).unwrap();
        fs::write(models.join("other.json"), "other").unwrap();
        assert!(check().unwrap());
        fs::write(models.join("alc-test.json"), "shadow-file-body").unwrap();
        let err = check().unwrap_err().to_string();
        assert!(err.contains("would replace the model profile"), "{err}");
    }
}
