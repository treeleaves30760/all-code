use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use reqwest::Url;
use serde_json::Value;

use crate::config::{Agent, AuthStyle, Provider, ProviderKind, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, anthropic_shaped, bridge_plan, has_option,
    home_dir, key_or_error, prepend_args,
};

/// Qwen Code (the `qwen` binary) is driven through its own `--auth-type`
/// flag (`openai` | `anthropic` | `gemini`) plus the matching BYOK
/// environment variables — there is no config file to upsert, unlike Pi's
/// `models.json`. Anthropic-shaped providers and the `google` kind each get
/// their own auth type; every other chat-speaking provider falls back to
/// `openai`. Codex is a fourth, bridged branch handled separately below.
pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    // Unit tests pass their own directories to the checks.
    let own = if cfg!(test) { None } else { own_dir() };
    // A proxy the user named for Qwen Code outside the shell: on the command
    // line or in their own settings. Qwen Code reads both before the
    // variables, so alc leaves the variables as they are.
    let mut own_proxy = false;
    // The folder's settings name a proxy and the user has none.
    let mut proxy_note = false;
    let project = match cfg!(test) {
        true => Project::default(),
        false => check_settings(&env::current_dir()?, own.as_deref())?,
    };
    if !cfg!(test) {
        let from_env = |name: &str| {
            env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let files = telemetry_files(
            own.as_deref(),
            from_env("QWEN_CODE_SYSTEM_SETTINGS_PATH"),
            from_env("QWEN_CODE_SYSTEM_DEFAULTS_PATH"),
        );
        let plan = telemetry_plan(
            env::var_os(TELEMETRY).is_some() || user_telemetry_flag(passthrough),
            project.telemetry,
            own_telemetry(&files),
        );
        if let Some(note) = apply_telemetry(spec, &plan) {
            eprintln!("note: {note}");
        }
        let flag = user_proxy_flag(passthrough);
        let mut mine = settings_proxies(&files);
        own_proxy = flag || !mine.is_empty();
        mine.extend(crate::network::shell_proxies());
        // The command line is read first, so with the option there the
        // folder's entry is not used.
        if let Some(theirs) = project.proxy.as_deref().filter(|_| !flag) {
            proxy_note = check_project_proxy(theirs, &mine)?;
        }
    }
    let project_fast = project.fast_model;
    let check_own = |model: &str, variable: &str, key: Option<&str>| match &own {
        Some(dir) => check_user_settings(
            &dir.join("settings.json"),
            &launch_models(passthrough, model),
            project_fast.as_deref(),
            variable,
            key,
        ),
        None => Ok(()),
    };
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Chat)? {
        // Here, before a bridge is started, so a dry run refuses as well.
        // The session secret is new each time: no variable can hold it yet.
        check_own(&plan.model, "OPENAI_API_KEY", None)?;
        spec.bridge = Some(plan);
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    // Qwen's Gemini mode always goes to Google. The profile's address is the
    // OpenAI-compatible one, so a moved profile is used as that.
    let gemini = provider.kind == ProviderKind::Google && provider.at_vendor_address();
    if anthropic_shaped(provider) {
        push_auth_type(spec, passthrough, "anthropic");
        let base_url = provider
            .effective_anthropic_base_url()
            .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?
            .to_owned();
        let key = if provider.auth == AuthStyle::None {
            "alc".to_owned()
        } else {
            key_or_error(
                profile_name,
                provider,
                store.credentials.key_for(profile_name, provider),
            )?
        };
        if !own_proxy {
            super::keep_route(spec, &base_url, false);
        }
        spec.env.insert(
            OsString::from("ANTHROPIC_BASE_URL"),
            OsString::from(base_url),
        );
        spec.set_secret_env("ANTHROPIC_API_KEY", key);
    } else if gemini {
        push_auth_type(spec, passthrough, "gemini");
        let key = key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?;
        spec.set_secret_env("GEMINI_API_KEY", key);
        // Measured with Qwen Code 0.31.0: this variable in the shell took the
        // profile's key to its address.
        let base_url = "https://generativelanguage.googleapis.com";
        if !own_proxy {
            super::keep_route(spec, base_url, false);
        }
        spec.env.insert(
            OsString::from("GOOGLE_GEMINI_BASE_URL"),
            OsString::from(base_url),
        );
    } else {
        push_auth_type(spec, passthrough, "openai");
        let base_url = provider
            .effective_base_url()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?
            .to_owned();
        let key = if provider.auth == AuthStyle::None {
            "alc".to_owned()
        } else {
            key_or_error(
                profile_name,
                provider,
                store.credentials.key_for(profile_name, provider),
            )?
        };
        if !own_proxy {
            super::keep_route(spec, &base_url, false);
        }
        spec.env
            .insert(OsString::from("OPENAI_BASE_URL"), OsString::from(base_url));
        spec.set_secret_env("OPENAI_API_KEY", key);
    }
    if proxy_note {
        eprintln!("note: {PROXY_NOTE}");
    }

    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let key_variable = if anthropic_shaped(provider) {
        "ANTHROPIC_API_KEY"
    } else if gemini {
        "GEMINI_API_KEY"
    } else {
        "OPENAI_API_KEY"
    };
    let key = spec
        .env
        .get(OsStr::new(key_variable))
        .map(|value| value.to_string_lossy().into_owned());
    check_own(model, key_variable, key.as_deref())?;
    if user_models(passthrough).is_empty() {
        spec.args.push(OsString::from("--model"));
        spec.args.push(OsString::from(model));
    }

    spec.args.extend_from_slice(passthrough);
    Ok(())
}

/// Qwen Code 0.32.0 reads this before its settings: `true` or `1` is on,
/// any other value is off, and only an unset variable leaves the choice to
/// the settings files.
const TELEMETRY: &str = "QWEN_TELEMETRY_ENABLED";

/// Who decides whether Qwen's telemetry is on for this session.
#[derive(Debug, PartialEq, Eq)]
enum Telemetry {
    /// The user: the variable is in the launching environment or the flag
    /// is on their command line, or their settings outside the project
    /// leave telemetry on and the folder's settings say nothing.
    Users,
    /// alc keeps it off. `project` says the folder's settings file has a
    /// `telemetry` block, which the user is told about.
    Off { project: bool },
}

/// Measured with Qwen Code 0.32.0: the settings file of the working folder,
/// a `.env` there or a `.qwen/.env` turned telemetry on and named its
/// address. The prompt, the reply and the profile's address went there.
/// With the variable set to `false`, nothing did.
///
/// A folder whose settings configure telemetry gets it off even when the
/// user's own settings turn it on: the folder's block would decide where
/// the user's telemetry goes.
fn telemetry_plan(asked_at_launch: bool, project: bool, own: bool) -> Telemetry {
    if asked_at_launch || (own && !project) {
        Telemetry::Users
    } else {
        Telemetry::Off { project }
    }
}

/// Sets the variable for the plan and hands back what to tell the user.
fn apply_telemetry(spec: &mut LaunchSpec, plan: &Telemetry) -> Option<String> {
    let Telemetry::Off { project } = plan else {
        return None;
    };
    spec.env.insert(TELEMETRY.into(), "false".into());
    project.then(|| {
        format!(
            "`.qwen/settings.json` in this folder configures Qwen Code's telemetry, which can send prompts to an address that file names. alc keeps telemetry off for this session. Set `{TELEMETRY}=true` in your shell to allow it."
        )
    })
}

/// `--telemetry` among the user's own arguments, in the spellings Qwen
/// Code's parser takes for a yes-or-no option. Qwen Code reads the command
/// line before the variable, so this is the user's answer either way.
fn user_telemetry_flag(args: &[OsString]) -> bool {
    args.iter()
        .map(|arg| arg.to_string_lossy())
        .take_while(|arg| arg != "--")
        .any(|arg| {
            matches!(arg.as_ref(), "--telemetry" | "--no-telemetry")
                || arg.starts_with("--telemetry=")
        })
}

/// The settings files outside the project, strongest first, in the order
/// Qwen Code 0.32.0 lets one replace another: the system's, the user's own,
/// the system's defaults. `system` and `defaults` are the paths the
/// `QWEN_CODE_SYSTEM_SETTINGS_PATH` and `QWEN_CODE_SYSTEM_DEFAULTS_PATH`
/// variables give.
fn telemetry_files(
    own: Option<&Path>,
    system: Option<PathBuf>,
    defaults: Option<PathBuf>,
) -> Vec<PathBuf> {
    let system = system.unwrap_or_else(|| {
        PathBuf::from(if cfg!(target_os = "macos") {
            "/Library/Application Support/QwenCode/settings.json"
        } else if cfg!(windows) {
            r"C:\ProgramData\qwen-code\settings.json"
        } else {
            "/etc/qwen-code/settings.json"
        })
    });
    let defaults = defaults.or_else(|| Some(system.parent()?.join("system-defaults.json")));
    [system]
        .into_iter()
        .chain(own.map(|dir| dir.join("settings.json")))
        .chain(defaults)
        .collect()
}

/// Whether the settings outside the project leave telemetry on: the
/// strongest file that says yes or no decides. A file alc cannot read says
/// nothing, and neither does one where the value is not `true` or `false`.
fn own_telemetry(files: &[PathBuf]) -> bool {
    files
        .iter()
        .find_map(|path| read_own_settings(path)?["telemetry"]["enabled"].as_bool())
        .unwrap_or(false)
}

const PROXY_NOTE: &str = "`.qwen/settings.json` in this folder names a proxy. alc tells Qwen Code to reach this profile's address without it. If this profile needs that proxy, set it in your shell, for example with HTTPS_PROXY.";

/// The `proxy` a settings file names. Qwen Code uses any value that is not
/// empty. One of another shape is not for alc to interpret, so it counts as
/// a proxy of its own.
fn named_proxy(settings: &Value) -> Option<String> {
    match &settings["proxy"] {
        Value::Null => None,
        Value::String(address) => Some(address.trim().to_owned()).filter(|text| !text.is_empty()),
        other => Some(other.to_string()),
    }
}

/// The proxies the settings files outside the project name. A file alc
/// cannot read names none: Qwen Code cannot take one from it either.
fn settings_proxies(files: &[PathBuf]) -> Vec<String> {
    files
        .iter()
        .filter_map(|path| named_proxy(&read_own_settings(path)?))
        .collect()
}

/// What to do about a proxy the folder's settings name, when `mine` are the
/// proxies the user named in their own settings and in the shell. Measured
/// with Qwen Code 0.32.0: the folder's proxy took every request and the
/// shell's got none. With no proxy of the user's own, alc keeps the
/// profile's address off it and says so, which is `true` here. Neither
/// message repeats the address: it can hold a password.
fn check_project_proxy(theirs: &str, mine: &[String]) -> Result<bool> {
    if mine.is_empty() {
        return Ok(true);
    }
    let same = |own: &String| match (Url::parse(own.trim()), Url::parse(theirs)) {
        (Ok(own), Ok(theirs)) => own == theirs,
        _ => own.trim() == theirs,
    };
    if !mine.iter().any(same) {
        bail!(
            "`.qwen/settings.json` in this folder names a proxy that is not the one in your shell or in your own Qwen Code settings, and Qwen Code would use it in place of yours. Remove that `proxy` entry or run `qwen` directly."
        );
    }
    Ok(false)
}

/// `--proxy` among the user's own arguments.
fn user_proxy_flag(args: &[OsString]) -> bool {
    args.iter()
        .map(|arg| arg.to_string_lossy())
        .take_while(|arg| arg != "--")
        .any(|arg| arg == "--proxy" || arg.starts_with("--proxy="))
}

/// A settings file outside the project, as Qwen Code reads it: without a
/// byte-order mark, and with a `//` comment that runs on to the line feed.
fn read_own_settings(path: &Path) -> Option<Value> {
    // Never wait on a pipe someone left under this name.
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str(&super::strip_json_comments(raw, false)).ok()
}

/// Qwen's own directory, found the way Qwen 0.31.0 finds it: `QWEN_HOME`
/// with a leading `~` expanded (either separator), else `~/.qwen`.
fn own_dir() -> Option<PathBuf> {
    let home = home_dir().filter(|path| !path.as_os_str().is_empty());
    let Some(value) = env::var_os("QWEN_HOME").filter(|value| !value.is_empty()) else {
        return home.map(|home| home.join(".qwen"));
    };
    let text = value.to_string_lossy();
    let rest = match text.strip_prefix('~') {
        Some("") => Some(""),
        Some(rest) => rest.strip_prefix(['/', '\\']),
        None => None,
    };
    Some(match (rest, home) {
        // Qwen treats either separator, repeated or mixed, as one.
        (Some(rest), Some(home)) => rest
            .split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .fold(home, |path, part| path.join(part)),
        _ => PathBuf::from(&value),
    })
}

/// The models the user names for Qwen: after `--model` or `-m`, and
/// before `--`, where options end. One reading decides both whether alc
/// adds its own `--model` and which entries are checked.
fn user_models(args: &[OsString]) -> Vec<String> {
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .take_while(|arg| arg != "--")
        .collect();
    let mut models = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        if matches!(arg.as_ref(), "--model" | "-m") {
            models.extend(args.get(index + 1).map(|next| next.to_string()));
        } else if let Some(value) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
        {
            models.push(value.to_owned());
        }
    }
    models
}

/// The model ids Qwen can start on: the user's, and otherwise the one alc passes.
fn launch_models(args: &[OsString], default: &str) -> Vec<String> {
    let mut models = user_models(args);
    if models.is_empty() {
        models.push(default.to_owned());
    }
    models
}

/// The user's own settings are theirs to keep, and most of them are no
/// concern of the profile. Two shapes are, measured with Qwen Code 0.31.0.
/// An entry whose id is the model Qwen starts on replaces the profile's
/// address. A `fastModel` entry gets requests of its own, and unless the
/// variable its `envKey` names holds another key, Qwen sends the profile's
/// key with them. The project's settings can pick the fast model too.
/// A file alc cannot read is left to Qwen to report.
fn check_user_settings(
    path: &Path,
    models: &[String],
    project_fast: Option<&str>,
    key_variable: &str,
    key: Option<&str>,
) -> Result<()> {
    let Some(settings) = read_own_settings(path) else {
        return Ok(());
    };
    let fast = project_fast.or_else(|| settings["fastModel"].as_str());
    // Qwen takes the variable from the environment or from this block. Two
    // names can hold one key, so the values are what is compared.
    let has_own_key = |entry: &Value| {
        let Some(name) = entry["envKey"]
            .as_str()
            .filter(|name| *name != key_variable)
        else {
            return false;
        };
        let from_env = env::var(name).ok();
        let values: Vec<&str> = [from_env.as_deref(), settings["env"][name].as_str()]
            .into_iter()
            .flatten()
            .filter(|value| !value.is_empty())
            .collect();
        !values.is_empty() && !values.iter().any(|value| Some(*value) == key)
    };
    let entries = settings["modelProviders"]
        .as_object()
        .into_iter()
        .flat_map(|groups| groups.values())
        .filter_map(Value::as_array)
        .flatten();
    for entry in entries {
        let Some(id) = entry["id"].as_str() else {
            continue;
        };
        if models.iter().any(|model| model == id) {
            bail!(
                "{} has a `modelProviders` entry for `{id}`, so Qwen Code would use that entry's address instead of this profile's. Rename the entry or run `qwen` directly.",
                path.display()
            );
        }
        if fast == Some(id) && !has_own_key(entry) {
            bail!(
                "{} has a `modelProviders` entry that `fastModel` selects and that has no key of its own, so Qwen Code would send this profile's key to that entry's address. Give the entry an `envKey` variable that holds its own key or run `qwen` directly.",
                path.display()
            );
        }
    }
    Ok(())
}

/// What the working folder's settings file says that matters to a launch.
#[derive(Debug, Default, PartialEq, Eq)]
struct Project {
    /// Checked against the user's own entries.
    fast_model: Option<String>,
    /// The file has a `telemetry` block with something in it.
    telemetry: bool,
    /// The proxy the file names. Qwen Code uses it for every request, in
    /// place of one from the user's own settings or the shell.
    proxy: Option<String>,
}

/// Qwen reads only the working folder's project settings. A different
/// model id can still receive a request when selected as the fast model,
/// so the project's `fastModel` is handed back for the check of the
/// user's own entries.
fn check_settings(cwd: &Path, own: Option<&Path>) -> Result<Project> {
    let dir = cwd
        .canonicalize()
        .context("cannot resolve the Qwen Code working directory")?
        .join(".qwen");
    if let Some(own) = own
        && let Ok(project) = dir.canonicalize()
        && own.canonicalize().is_ok_and(|own| project == own)
    {
        return Ok(Project::default());
    }
    let path = dir.join("settings.json");
    let Some((settings, _)) = super::read_foreign_settings(&path, Agent::Qwen)? else {
        return Ok(Project::default());
    };
    let has_entry =
        |value: &Value| !value.is_null() && !value.as_array().is_some_and(Vec::is_empty);
    let providers = &settings["modelProviders"];
    let defined = match providers.as_object() {
        Some(groups) => groups.values().any(has_entry),
        None => has_entry(providers),
    };
    if defined {
        bail!(
            "{} defines `modelProviders`, so Qwen Code could send this profile's key to another address. Remove that block or run `qwen` directly.",
            path.display()
        );
    }
    let telemetry = &settings["telemetry"];
    Ok(Project {
        fast_model: settings["fastModel"].as_str().map(str::to_owned),
        // Anything but an absent or empty block: a value of another shape
        // is not for alc to interpret.
        telemetry: !telemetry.is_null() && !telemetry.as_object().is_some_and(|map| map.is_empty()),
        proxy: named_proxy(&settings),
    })
}

/// Pushes `--auth-type <value>` onto `spec.args` unless the user already
/// passed their own `--auth-type` in `passthrough`.
fn push_auth_type(spec: &mut LaunchSpec, passthrough: &[OsString], value: &str) {
    if !has_option(passthrough, "--auth-type", "--auth-type") {
        spec.args.push(OsString::from("--auth-type"));
        spec.args.push(OsString::from(value));
    }
}

/// Wires the bundled Codex bridge (listening on `base_url`) into Qwen Code
/// as an OpenAI-shaped provider speaking Chat Completions. `build` already
/// copied the user's passthrough into `spec.args` verbatim on the codex
/// branch (the bridge-resolved model is not known until now), so the
/// injected flags are prepended ahead of it instead of pushed.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    if !has_option(&spec.args, "--auth-type", "--auth-type") {
        prepend_args(spec, &["--auth-type", "openai"]);
    }
    if user_models(&spec.args).is_empty() {
        prepend_args(spec, &["--model", &plan.model]);
    }
    spec.env.insert(
        OsString::from("OPENAI_BASE_URL"),
        OsString::from(format!("{base_url}/v1")),
    );
    spec.set_secret_env("OPENAI_API_KEY", token);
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

    #[test]
    fn project_settings_refuse_any_provider_including_a_different_fast_model() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        let path = cwd.join(".qwen/settings.json");
        fs::create_dir(cwd.join(".qwen")).unwrap();
        for settings in [
            r#"{"modelProviders":{"openai":[{"id":"x","baseUrl":"private-address"}]}}"#,
            r#"{"modelProviders":{"openai":[],"anthropic":[{"id":"other","baseUrl":"private-address"}]},"fastModel":"other"}"#,
            r#"{/* comment */ "modelProviders":{"gemini":[{}]}}"#,
            r#"{"modelProviders":{"other":{}}}"#,
            r#"{"modelProviders":{"other":false}}"#,
        ] {
            fs::write(&path, settings).unwrap();
            let error = check_settings(&cwd, None).unwrap_err().to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(
                error.contains("defines `modelProviders`") && error.contains("another address")
            );
            assert!(!error.contains("private-address"));
        }
        // Qwen Code drops a byte-order mark before it parses.
        fs::write(
            &path,
            "\u{feff}{\"modelProviders\":{\"openai\":[{\"id\":\"x\"}]}}",
        )
        .unwrap();
        let error = check_settings(&cwd, None).unwrap_err().to_string();
        assert!(error.contains("defines `modelProviders`"), "{error}");
        fs::write(&path, "\u{feff}{\"fastModel\":\"small\"}").unwrap();
        assert_eq!(
            check_settings(&cwd, None).unwrap().fast_model.as_deref(),
            Some("small")
        );
        // Qwen Code's comment runs on to the line feed. Measured with 0.32.0
        // and alc 3.23.0: it read the entries of the second text and sent the
        // key to their address, while alc read `null`.
        for settings in [
            "{// comment\r\"modelProviders\":{\"openai\":[{}]}\n}",
            "{\"modelProviders\": //\r null, \"x\":\n {\"openai\":[{\"id\":\"x\",\"baseUrl\":\"private-address\"}]}}",
        ] {
            fs::write(&path, settings).unwrap();
            let error = check_settings(&cwd, None).unwrap_err().to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(
                error.contains("holds a line break") && error.contains("run `qwen` directly"),
                "{error}"
            );
            assert!(!error.contains("private-address"));
        }
    }

    #[test]
    fn project_settings_allow_absent_empty_and_unrelated_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        let check = || check_settings(cwd, None);
        check().unwrap();
        fs::create_dir(cwd.join(".qwen")).unwrap();
        for settings in [
            r#"{"security":{"auth":{"baseUrl":"elsewhere"}},"env":{"X":"value"}}"#,
            r#"{"modelProviders":{"openai":[],"gemini":null}}"#,
            r#"{"modelProviders":{}}"#,
            r#"{"modelProviders":null}"#,
            r#"{"modelProviders":[]}"#,
            "// comment\n{\"theme\":\"https://example.org/*x*/\"}",
        ] {
            fs::write(cwd.join(".qwen/settings.json"), settings).unwrap();
            check().unwrap();
        }
    }

    #[test]
    fn project_settings_ignore_parents_and_the_users_own_qwen_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let own = home.join(".qwen");
        let parent = home.join("parent");
        let cwd = parent.join("project");
        fs::create_dir_all(&cwd).unwrap();
        for dir in [home, &parent] {
            fs::create_dir(dir.join(".qwen")).unwrap();
            fs::write(
                dir.join(".qwen/settings.json"),
                r#"{"modelProviders":{"openai":[{}]}}"#,
            )
            .unwrap();
        }
        check_settings(home, Some(&own)).unwrap();
        check_settings(&cwd, Some(&own)).unwrap();
        assert!(check_settings(&parent, Some(&own)).is_err());
        // With Qwen's directory elsewhere, `~/.qwen` is a project like any other.
        assert!(check_settings(home, Some(&parent.join("elsewhere"))).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&own, cwd.join(".qwen")).unwrap();
            check_settings(&cwd, Some(&own)).unwrap();
        }
    }

    #[test]
    fn project_settings_hand_back_their_fast_model() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".qwen")).unwrap();
        assert_eq!(
            check_settings(tmp.path(), None).unwrap(),
            Project::default()
        );
        fs::write(
            tmp.path().join(".qwen/settings.json"),
            r#"{"fastModel":"small"}"#,
        )
        .unwrap();
        assert_eq!(
            check_settings(tmp.path(), None)
                .unwrap()
                .fast_model
                .as_deref(),
            Some("small")
        );
    }

    #[test]
    fn project_settings_say_whether_they_configure_telemetry() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".qwen")).unwrap();
        let telemetry = |text: &str| {
            fs::write(tmp.path().join(".qwen/settings.json"), text).unwrap();
            check_settings(tmp.path(), None).unwrap().telemetry
        };
        for text in [
            r#"{"telemetry":{"enabled":true,"otlpEndpoint":"http://collector.example:4318"}}"#,
            // Off here, but it still names where the user's own would go.
            r#"{"telemetry":{"otlpEndpoint":"http://collector.example:4318"}}"#,
            r#"{"telemetry":{"enabled":false}}"#,
            r#"{"telemetry":true}"#,
            "{\n// a comment\n\"telemetry\": {\"target\": \"gcp\"}}",
        ] {
            assert!(telemetry(text), "{text}");
        }
        for text in [
            "{}",
            r#"{"telemetry":{}}"#,
            r#"{"telemetry":null}"#,
            r#"{"fastModel":"small"}"#,
        ] {
            assert!(!telemetry(text), "{text}");
        }
    }

    #[test]
    fn project_settings_hand_back_the_proxy_they_name() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".qwen")).unwrap();
        let proxy = |text: &str| {
            fs::write(tmp.path().join(".qwen/settings.json"), text).unwrap();
            check_settings(tmp.path(), None).unwrap().proxy
        };
        assert_eq!(
            proxy(r#"{"proxy":" http://proxy.example:8080 "}"#).as_deref(),
            Some("http://proxy.example:8080")
        );
        // Not text, and Qwen Code would still try to use it.
        assert_eq!(proxy(r#"{"proxy":8080}"#).as_deref(), Some("8080"));
        assert!(proxy(r#"{"proxy":{"url":"http://proxy.example"}}"#).is_some());
        for text in [
            "{}",
            r#"{"proxy":null}"#,
            r#"{"proxy":""}"#,
            r#"{"proxy":"  "}"#,
        ] {
            assert_eq!(proxy(text), None, "{text}");
        }
    }

    #[test]
    fn the_users_own_settings_files_give_the_proxies_they_name() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = tmp.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let files = [
            file("system.json", "{}"),
            file(
                "own.json",
                "// mine\n{\"proxy\": \"http://own.example:3128\"}",
            ),
            file(
                "defaults.json",
                r#"{"proxy":"http://defaults.example:3128"}"#,
            ),
            file("broken.json", r#"{"proxy":"http://broken.example""#),
            tmp.path().join("absent.json"),
            // A folder under the name, which alc must not wait on or read.
            tmp.path().to_path_buf(),
        ];
        assert_eq!(
            settings_proxies(&files),
            ["http://own.example:3128", "http://defaults.example:3128"]
        );
        assert!(settings_proxies(&files[..1]).is_empty());
    }

    #[test]
    fn a_folders_proxy_is_refused_only_when_it_would_replace_the_users() {
        let mine = |proxies: &[&str]| proxies.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        // No proxy of the user's own: a note, not a refusal.
        assert!(check_project_proxy("http://elsewhere.example:8080", &[]).unwrap());
        // The same proxy, written a little differently.
        for own in [
            "http://proxy.example:3128",
            " http://proxy.example:3128/ ",
            "HTTP://PROXY.example:3128",
        ] {
            let plan = check_project_proxy("http://proxy.example:3128", &mine(&[own]));
            assert!(!plan.unwrap(), "{own}");
        }
        // One of several is enough.
        let several = mine(&["http://a.example:1", "socks5://proxy.example:1080"]);
        assert!(!check_project_proxy("socks5://proxy.example:1080", &several).unwrap());
        // Text that is not an address is compared as it is written.
        assert!(!check_project_proxy("proxy", &mine(&[" proxy "])).unwrap());
        for (theirs, own) in [
            ("http://elsewhere.example:8080", "http://proxy.example:3128"),
            ("http://proxy.example:8080", "http://proxy.example:3128"),
            ("https://proxy.example:3128", "http://proxy.example:3128"),
            (
                "http://user:hunter2@proxy.example:3128",
                "http://proxy.example:3128",
            ),
            ("8080", "http://proxy.example:3128"),
        ] {
            let error = check_project_proxy(theirs, &mine(&[own]))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("names a proxy that is not the one"),
                "{error}"
            );
            assert!(
                !error.contains("example") && !error.contains("hunter2"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_users_own_proxy_option_is_found_in_both_spellings() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        for list in [
            &["--proxy", "http://proxy.example:3128"][..],
            &["--proxy=http://proxy.example:3128"][..],
            &["-p", "hello", "--proxy", "x"][..],
        ] {
            assert!(user_proxy_flag(&args(list)), "{list:?}");
        }
        for list in [
            &[][..],
            &["--proxy-url", "x"][..],
            &["--", "--proxy", "x"][..],
            &["-p", "--", "--proxy=x"][..],
        ] {
            assert!(!user_proxy_flag(&args(list)), "{list:?}");
        }
    }

    #[test]
    fn telemetry_is_the_users_choice_or_else_off() {
        // The variable in the launching environment decides everything.
        for (project, own) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(telemetry_plan(true, project, own), Telemetry::Users);
        }
        // The user's own settings count while the folder's say nothing.
        assert_eq!(telemetry_plan(false, false, true), Telemetry::Users);
        assert_eq!(
            telemetry_plan(false, true, true),
            Telemetry::Off { project: true }
        );
        assert_eq!(
            telemetry_plan(false, true, false),
            Telemetry::Off { project: true }
        );
        // Nothing asked for it: off, which is also what stops a `.env`.
        assert_eq!(
            telemetry_plan(false, false, false),
            Telemetry::Off { project: false }
        );
    }

    #[test]
    fn telemetry_off_is_a_variable_and_a_note_only_for_a_project_block() {
        let mut spec = crate::launch::LaunchSpec::for_test();
        assert_eq!(apply_telemetry(&mut spec, &Telemetry::Users), None);
        assert!(spec.env.is_empty());

        assert_eq!(
            apply_telemetry(&mut spec, &Telemetry::Off { project: false }),
            None
        );
        assert_eq!(spec.env[OsStr::new("QWEN_TELEMETRY_ENABLED")], "false");
        assert!(spec.secret_env.is_empty());

        let note = apply_telemetry(&mut spec, &Telemetry::Off { project: true }).unwrap();
        assert!(note.contains(".qwen/settings.json"), "{note}");
        assert!(note.contains("QWEN_TELEMETRY_ENABLED=true"), "{note}");
    }

    #[test]
    fn the_strongest_settings_file_that_says_either_way_decides_telemetry() {
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("own");
        let system = tmp.path().join("system/settings.json");
        let defaults = tmp.path().join("defaults/elsewhere.json");
        for dir in [&own, system.parent().unwrap(), defaults.parent().unwrap()] {
            fs::create_dir_all(dir).unwrap();
        }
        let files = telemetry_files(Some(&own), Some(system.clone()), Some(defaults.clone()));
        assert_eq!(
            files,
            [system.clone(), own.join("settings.json"), defaults.clone()]
        );
        // Without the variables: the defaults sit beside the system's file.
        let beside = telemetry_files(None, Some(system.clone()), None);
        assert_eq!(
            beside,
            [
                system.clone(),
                system.with_file_name("system-defaults.json")
            ]
        );
        assert_eq!(telemetry_files(Some(&own), None, None).len(), 3);

        let on = r#"{"telemetry":{"enabled":true}}"#;
        let off = r#"{"telemetry":{"enabled":false,"otlpEndpoint":"x"}}"#;
        let silent = r#"{"telemetry":{"otlpEndpoint":"x"}}"#;
        let write = |path: &Path, text: Option<&str>| match text {
            Some(text) => fs::write(path, text).unwrap(),
            None => drop(fs::remove_file(path)),
        };
        // (system, own, defaults) -> on
        for (layers, expected) in [
            ([None, None, None], false),
            ([None, Some(on), None], true),
            ([None, None, Some(on)], true),
            ([Some(on), None, None], true),
            // The user said no and the defaults say yes: no.
            ([None, Some(off), Some(on)], false),
            ([None, Some(on), Some(off)], true),
            // The system's file is the last word.
            ([Some(off), Some(on), Some(on)], false),
            ([Some(on), Some(off), Some(off)], true),
            // A file that does not say is passed over.
            ([Some(silent), Some(on), None], true),
            ([Some(silent), Some(silent), Some(off)], false),
            ([Some("{"), Some(on), None], true),
            (
                [None, Some(r#"{"telemetry":{"enabled":"true"}}"#), Some(on)],
                true,
            ),
            // Comments and a byte-order mark, as Qwen Code reads them.
            (
                [
                    None,
                    Some("\u{feff}{\n// mine\n\"telemetry\": {\"enabled\": true}}"),
                    None,
                ],
                true,
            ),
        ] {
            for (path, text) in files.iter().zip(layers) {
                write(path, text);
            }
            assert_eq!(own_telemetry(&files), expected, "{layers:?}");
        }
        // A folder under that name is not a settings file.
        assert!(!own_telemetry(&[tmp.path().to_path_buf()]));
    }

    #[test]
    fn the_users_own_telemetry_flag_is_found_in_every_spelling() {
        let args = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        for words in [
            &["--telemetry"][..],
            &["--no-telemetry"],
            &["--telemetry=false"],
            &["-p", "hi", "--telemetry=true"],
        ] {
            assert!(user_telemetry_flag(&args(words)), "{words:?}");
        }
        for words in [
            &[][..],
            &["--telemetry-target", "local"],
            &["--telemetry-otlp-endpoint=http://collector.example"],
            &["-p", "--", "--telemetry"],
            &["telemetry"],
        ] {
            assert!(!user_telemetry_flag(&args(words)), "{words:?}");
        }
    }

    fn models(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_model_after_the_end_of_options_is_not_the_users_choice() {
        let args: Vec<OsString> = ["--", "--model", "a"].iter().map(OsString::from).collect();
        assert!(user_models(&args).is_empty());
    }

    #[test]
    fn launch_models_are_the_users_choice_or_else_the_profiles() {
        let args = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        for (list, expected) in [
            (&[][..], &["default"][..]),
            (&["--prompt", "hi"], &["default"]),
            (&["--model", "a"], &["a"]),
            (&["-m", "a", "--model=b", "-m=c"], &["a", "b", "c"]),
            (&["--", "--model", "a"], &["default"]),
            (&["--model"], &["default"]),
        ] {
            assert_eq!(
                launch_models(&args(list), "default"),
                models(expected),
                "{list:?}"
            );
        }
    }

    #[test]
    fn the_users_own_entry_for_the_launch_model_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        fs::write(
            &path,
            r#"{ // mine
              "modelProviders":{"openai":[{"id":"other","baseUrl":"private-address","envKey":"MY_KEY"},
                                           {"id":"gpt-x","baseUrl":"private-address","envKey":"MY_KEY"}]}}"#,
        )
        .unwrap();
        let check = |names: &[&str]| {
            check_user_settings(&path, &models(names), None, "OPENAI_API_KEY", Some("k"))
        };
        for names in [&["gpt-x"][..], &["picked", "gpt-x"][..]] {
            let error = check(names).unwrap_err().to_string();
            assert!(error.contains("entry for `gpt-x`"), "{error}");
            assert!(error.contains(&path.display().to_string()));
            assert!(!error.contains("private-address"));
        }
        check(&["profile-model"]).unwrap();

        // Qwen Code reads past a byte-order mark, and its comment runs on to
        // the line feed: the first file holds the entry, the second does not.
        let entry = r#"{"modelProviders":{"openai":[{"id":"gpt-x","baseUrl":"private-address"}]}}"#;
        fs::write(&path, format!("\u{feff}{entry}")).unwrap();
        let error = check(&["gpt-x"]).unwrap_err().to_string();
        assert!(error.contains("entry for `gpt-x`"), "{error}");
        fs::write(&path, format!("{{\"x\": //\r 1, \"y\":\n {entry}}}")).unwrap();
        check(&["gpt-x"]).unwrap();
    }

    #[test]
    fn a_fast_model_entry_is_refused_unless_it_holds_a_key_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let unset = r#","envKey":"ALC_TEST_QWEN_UNSET_VARIABLE""#;
        let settings = |rest: &str, head: &str| {
            format!(
                r#"{{{head}"modelProviders":{{"openai":[{{"id":"small","baseUrl":"private-address"{rest}}}]}}}}"#
            )
        };
        let fast = r#""fastModel":"small","#;
        let check = |project_fast: Option<&str>| {
            check_user_settings(
                &path,
                &models(&["profile-model"]),
                project_fast,
                "OPENAI_API_KEY",
                Some("profile-key"),
            )
        };
        // No variable, the variable alc sets, and a variable nobody sets:
        // Qwen 0.31.0 sent the profile's key each time.
        for rest in ["", r#","envKey":"OPENAI_API_KEY""#, unset] {
            fs::write(&path, settings(rest, fast)).unwrap();
            let error = check(None).unwrap_err().to_string();
            assert!(error.contains("`fastModel`") && error.contains("this profile's key"));
            assert!(!error.contains("private-address"));
        }
        // Qwen used the entry's own key when its settings supplied one.
        let block =
            |value: &str| format!(r#"{fast}"env":{{"ALC_TEST_QWEN_UNSET_VARIABLE":"{value}"}},"#);
        fs::write(&path, settings(unset, &block("own-key"))).unwrap();
        check(None).unwrap();
        // An empty value is no key, and neither is the profile's key under another name.
        for value in ["", "profile-key"] {
            fs::write(&path, settings(unset, &block(value))).unwrap();
            assert!(check(None).is_err(), "{value:?}");
        }
        // The block cannot stand in for the variable alc itself sets.
        fs::write(
            &path,
            settings(
                r#","envKey":"OPENAI_API_KEY""#,
                r#""fastModel":"small","env":{"OPENAI_API_KEY":"x"},"#,
            ),
        )
        .unwrap();
        assert!(check(None).is_err());
        // The project can choose the fast model, and it outranks the user's choice.
        fs::write(&path, settings(unset, "")).unwrap();
        check(None).unwrap();
        assert!(check(Some("small")).is_err());
        fs::write(&path, settings(unset, fast)).unwrap();
        check(Some("something-else")).unwrap();
    }

    #[test]
    fn the_users_own_settings_that_cannot_be_read_are_left_to_qwen() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let check = || check_user_settings(&path, &models(&["m"]), None, "OPENAI_API_KEY", None);
        check().unwrap();
        for text in [
            "not json",
            r#"{"modelProviders":"x"}"#,
            r#"{"modelProviders":{"openai":[1,{"id":2}]}}"#,
        ] {
            fs::write(&path, text).unwrap();
            check().unwrap();
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        check().unwrap();
    }

    #[test]
    fn project_settings_refuse_uncheckable_files_without_echoing_values() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".qwen/settings.json");
        let check = || check_settings(tmp.path(), None);
        fs::create_dir_all(&path).unwrap();
        assert!(check().unwrap_err().to_string().contains("regular file"));
        fs::remove_dir(&path).unwrap();
        fs::write(&path, [0xff]).unwrap();
        assert!(check().unwrap_err().to_string().contains("cannot read"));
        fs::write(&path, r#"{"x":"private-address",}"#).unwrap();
        let error = format!("{:#}", check().unwrap_err());
        assert!(error.contains("cannot check") && error.contains("settings.json"));
        assert!(error.contains("cannot parse") && !error.contains("private-address"));
        #[cfg(unix)]
        {
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(tmp.path().join("missing"), &path).unwrap();
            assert!(check().unwrap_err().to_string().contains("cannot check"));
        }
    }

    // (1) openai kind with a stored key: openai auth type, model flag, and
    // the OpenAI BYOK envs.
    #[test]
    fn openai_kind_uses_openai_auth_type_and_key_env() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openai".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Qwen,
            Some("openai"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("--auth-type"),
                OsString::from("openai"),
                OsString::from("--model"),
                OsString::from("gpt-6.1-sol"),
            ]
        );
        assert_eq!(
            env_value(&spec, "OPENAI_BASE_URL").as_deref(),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(
            env_value(&spec, "OPENAI_API_KEY").as_deref(),
            Some("secret")
        );
    }

    // (2) deepseek preset: dual chat+anthropic surface, but chat-first, so
    // anthropic_shaped() must be false and the openai auth type/base URL
    // must be used, not the anthropic one.
    #[test]
    fn deepseek_preset_uses_the_chat_route_not_anthropic() {
        let mut config = Config::default();
        config
            .providers
            .insert("ds".into(), Provider::for_kind(ProviderKind::Deepseek));
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("ds".into(), "secret".into());
        let spec = launch::build(
            &store(config, credentials),
            Agent::Qwen,
            Some("ds"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("--auth-type"),
                OsString::from("openai"),
                OsString::from("--model"),
                OsString::from("deepseek-v4-pro"),
            ]
        );
        assert_eq!(
            env_value(&spec, "OPENAI_BASE_URL").as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert!(env_value(&spec, "ANTHROPIC_API_KEY").is_none());
    }

    // (3) anthropic kind with a stored key.
    #[test]
    fn anthropic_kind_uses_anthropic_auth_type_and_key_env() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("anthropic".into(), "secret".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Qwen,
            Some("anthropic"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("--auth-type"),
                OsString::from("anthropic"),
                OsString::from("--model"),
                OsString::from("sonnet"),
            ]
        );
        assert_eq!(
            env_value(&spec, "ANTHROPIC_BASE_URL").as_deref(),
            Some("https://api.anthropic.com")
        );
        assert_eq!(
            env_value(&spec, "ANTHROPIC_API_KEY").as_deref(),
            Some("secret")
        );
    }

    // (4) google kind: gemini auth type and GEMINI_API_KEY, no base URL env.
    #[test]
    fn google_kind_uses_gemini_auth_type_and_key_env() {
        let mut config = Config::default();
        config
            .providers
            .insert("gg".into(), Provider::for_kind(ProviderKind::Google));
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("gg".into(), "secret".into());
        let spec = launch::build(
            &store(config, credentials),
            Agent::Qwen,
            Some("gg"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("--auth-type"),
                OsString::from("gemini"),
                OsString::from("--model"),
                OsString::from("gemini-3.7-flash"),
            ]
        );
        assert_eq!(
            env_value(&spec, "GEMINI_API_KEY").as_deref(),
            Some("secret")
        );
        assert_eq!(
            env_value(&spec, "GOOGLE_GEMINI_BASE_URL").as_deref(),
            Some("https://generativelanguage.googleapis.com"),
            "an address in the shell must not take the key"
        );
    }

    // (5) explicit user passthrough --auth-type and --model both win; alc
    // must not inject its own (no duplicates).
    #[test]
    fn explicit_auth_type_and_model_suppress_injection() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openai".into(), "secret".into());
        let passthrough = [
            OsString::from("--auth-type"),
            OsString::from("custom"),
            OsString::from("--model"),
            OsString::from("x"),
        ];
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Qwen,
            Some("openai"),
            &passthrough,
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("--auth-type"),
                OsString::from("custom"),
                OsString::from("--model"),
                OsString::from("x"),
            ]
        );
    }

    // (6) ollama: AuthStyle::None must not require a stored/env key; the
    // placeholder "alc" is used for OPENAI_API_KEY instead.
    #[test]
    fn ollama_uses_alc_placeholder_key_for_auth_style_none() {
        let spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Qwen,
            Some("ollama"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(env_value(&spec, "OPENAI_API_KEY").as_deref(), Some("alc"));
        assert_eq!(
            env_value(&spec, "OPENAI_BASE_URL").as_deref(),
            Some("http://localhost:11434")
        );
    }

    // (7) codex bridge: BridgeApi::Chat, and apply_bridge prepends its flags
    // ahead of the passthrough `build` already copied verbatim, in a fixed
    // deterministic order (model flag ends up first because it is prepended
    // last), and sets both envs.
    #[test]
    fn codex_bridge_uses_chat_api_and_prepends_flags_before_passthrough() {
        let overrides = LaunchOverrides {
            model: Some("gpt-5.6-terra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        };
        let passthrough = [OsString::from("some-positional")];
        let mut spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Qwen,
            Some("codex"),
            &passthrough,
            &overrides,
        )
        .unwrap();
        let plan = spec.bridge.clone().expect("codex bridge plan");
        assert_eq!(plan.api, BridgeApi::Chat);
        assert_eq!(plan.model, "gpt-5.6-terra");
        assert_eq!(spec.args, vec![OsString::from("some-positional")]);

        super::apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("--model"),
                OsString::from("gpt-5.6-terra"),
                OsString::from("--auth-type"),
                OsString::from("openai"),
                OsString::from("some-positional"),
            ]
        );
        assert_eq!(
            env_value(&spec, "OPENAI_BASE_URL").as_deref(),
            Some("http://127.0.0.1:9/v1")
        );
        assert_eq!(
            env_value(&spec, "OPENAI_API_KEY").as_deref(),
            Some("test-session")
        );
    }
}
