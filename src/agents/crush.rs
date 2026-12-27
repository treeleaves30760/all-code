use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::{ApiWire, AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, FileSetup, LaunchOverrides, LaunchSpec, bridge_plan, home_dir,
    key_or_error, openai_style_base_url,
};
use crate::network::ProxyReader;

/// Crush 1.1.0 can use the small model independently. Pin both, even when
/// the user passes a model to `run`, and leave expansion of the key to Crush.
fn settings(profile: &str, wire: ApiWire, base_url: &str, model: &str) -> String {
    let kind = match wire {
        ApiWire::Chat => "completions",
        ApiWire::Responses => "responses",
        ApiWire::Messages => "messages",
    };
    let selection = json!({"provider": "alc", "model": model});
    json!({
        "providers": {
            "alc": {
                "name": format!("{profile} (alc)"),
                "type": kind,
                "base_url": base_url,
                "api_key": "$ALC_CRUSH_API_KEY",
                // Crush shows "<model name> via <provider name>"; a model
                // with no name shows as an empty one.
                "models": [{"id": model, "name": model}],
            }
        },
        "models": {"large": selection, "small": selection},
    })
    .to_string()
}

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    let options = options(passthrough)?;
    // Crate-wide unit tests build every agent. Only ever scan explicit
    // fixtures in those tests. CLI tests exercise discovery in a temp home.
    if !cfg!(test) {
        let cwd = resolve_path(&env::current_dir()?, options.cwd.unwrap_or(Path::new(".")));
        let cwd = fs::canonicalize(&cwd)
            .with_context(|| format!("cannot resolve Crush working directory {}", cwd.display()))?;
        let data = options
            .data_dir
            .map(PathBuf::from)
            .or_else(|| env_path("CRUSH_DATA_DIR"));
        let workspace = check_settings(&cwd, global_config().as_deref(), data.as_deref())?;
        // A config's options.data_directory could otherwise select a
        // different, unchecked workspace. An explicit -D still wins.
        spec.env
            .insert("CRUSH_DATA_DIR".into(), workspace.into_os_string());
    }

    let dir = super::profile_data_dir(&store.dir, spec.agent, profile_name)?;
    spec.env
        .insert("CRUSH_GLOBAL_DATA".into(), dir.clone().into_os_string());
    spec.env
        .insert("CRUSH_CLIENT_SERVER".into(), "false".into());
    spec.env_remove.push("CRUSH_CLEAN".into());
    spec.args.extend_from_slice(passthrough);

    let contents = if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Chat)? {
        spec.bridge = Some(plan);
        // The bridge supplies the address and secret in apply_bridge.
        String::new()
    } else {
        let model = overrides.model.as_deref().unwrap_or(&provider.model);
        let wire = provider
            .api_wire()
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        let base = match wire {
            ApiWire::Chat | ApiWire::Responses => {
                openai_style_base_url(provider).context("missing OpenAI base URL")?
            }
            ApiWire::Messages => {
                // Crush appends the entire /v1/messages path.
                provider
                    .effective_anthropic_base_url()
                    .context("missing Anthropic base URL")?
                    .to_owned()
            }
        };
        let key = if provider.auth == AuthStyle::None {
            "alc".to_owned()
        } else {
            key_or_error(
                profile_name,
                provider,
                store.credentials.key_for(profile_name, provider),
            )?
        };
        spec.set_secret_env("ALC_CRUSH_API_KEY", key);
        // Crush loads `.env` from the folder it starts in, proxy variables
        // included, and leaves a variable that is set, even to empty, alone.
        super::keep_route(spec, &base, ProxyReader::EachKind);
        settings(profile_name, wire, &base, model)
    };

    // Overwrite only crush.json on each launch. This resets model picks
    // saved by the previous session without removing projects.json.
    spec.file_setup.push(FileSetup::WriteTemp {
        path: dir.join("crush.json"),
        contents,
        secret: true,
        cleanup: false,
    });
    Ok(())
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
            FileSetup::WriteTemp { path, contents, .. } if path.ends_with("crush.json") => {
                Some(contents)
            }
            _ => None,
        })
        .context("the Crush launch has no settings file to fill in")?;
    *contents = settings(
        &spec.provider_name,
        ApiWire::Chat,
        &format!("{base_url}/v1"),
        &plan.model,
    );
    spec.set_secret_env("ALC_CRUSH_API_KEY", token);
    Ok(())
}

#[derive(Default)]
struct Options<'a> {
    cwd: Option<&'a Path>,
    data_dir: Option<&'a Path>,
    own_permissions: bool,
}

/// Only parse flags that affect discovery or permission injection. Leave
/// Crush's arguments intact, including a model override after `run`.
fn options(args: &[OsString]) -> Result<Options<'_>> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let Some(text) = arg.to_str() else {
            if arg.as_encoded_bytes().starts_with(b"-") {
                bail!(
                    "cannot check a non-UTF-8 Crush flag; pass directory names as separate arguments"
                );
            }
            continue;
        };
        let (flag, value) = if text.starts_with("--") {
            match text.split_once('=') {
                Some((name, value)) => (name, Some(OsStr::new(value))),
                None => (text, None),
            }
        } else if let Some(short) = text.strip_prefix('-') {
            // Short switches may be grouped, e.g. -dyHhost or -ycdir.
            let rest = short.trim_start_matches(['d', 'y', 'q', 'v', 'C', 'h']);
            if short[..short.len() - rest.len()].contains('y') {
                options.own_permissions = true;
            }
            let flag = match rest.as_bytes().first() {
                Some(b'H') => "-H",
                Some(b'c') => "-c",
                Some(b'D') => "-D",
                Some(b'm') => "-m",
                Some(b's') => "-s",
                _ => continue,
            };
            let tail = &rest[1..];
            let attached =
                (!tail.is_empty()).then(|| OsStr::new(tail.strip_prefix('=').unwrap_or(tail)));
            (flag, attached)
        } else {
            // Non-interactive `crush run` auto-approves tool requests even
            // with --normal. Never report it as an interactive Ask session.
            options.own_permissions |= arg == "run";
            continue;
        };

        match flag {
            "-H" | "--host" => bail!(
                "cannot pass `{flag}` through `alc crush`: a server uses its own provider and key, so the alc profile would not be used"
            ),
            "--clean" => bail!(
                "cannot pass `--clean` through `alc crush`: Crush skips configuration, so the alc profile would not be used"
            ),
            "--normal" | "--yolo" | "--sysadmin" => options.own_permissions = true,
            "-c" | "--cwd" | "-D" | "--data-dir" => {
                let path = value
                    .or_else(|| args.next().map(OsString::as_os_str))
                    .with_context(|| format!("`{flag}` needs a directory"))?;
                let path = (!path.is_empty()).then(|| Path::new(path));
                if matches!(flag, "-c" | "--cwd") {
                    options.cwd = path;
                } else {
                    options.data_dir = path;
                }
            }
            "-m" | "--model" | "--small-model" | "-s" | "--session" | "--prompt" | "--channels"
                if value.is_none() =>
            {
                args.next();
            }
            _ => {}
        }
    }
    Ok(options)
}

/// Don't add a contradictory permission flag to a shared session.
pub(crate) fn has_own_permissions(args: &[OsString]) -> bool {
    options(args).is_ok_and(|options| options.own_permissions)
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn global_config() -> Option<PathBuf> {
    env_path("CRUSH_GLOBAL_CONFIG").or_else(|| {
        let config =
            env_path("XDG_CONFIG_HOME").or_else(|| home_dir().map(|dir| dir.join(".config")))?;
        Some(config.join("crush"))
    })
}

/// Go's filepath.Join cleans parent components before opening the path.
/// In particular, `-D missing/../state` still loads state/crush.json.
fn resolve_path(cwd: &Path, path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in cwd.join(path).components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(part),
        }
    }
    result
}

/// Like Crush, stop at the working directory if Git isn't installed or
/// doesn't report a worktree. Never walk above an unrelated Git root.
fn project_boundary(cwd: &Path) -> PathBuf {
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let bytes = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                OsStr::from_bytes(bytes)
            };
            #[cfg(not(unix))]
            let path = std::str::from_utf8(bytes).ok()?.trim_end_matches('\r');
            fs::canonicalize(path).ok()
        });
    root.filter(|path| cwd.starts_with(path))
        .unwrap_or_else(|| cwd.to_path_buf())
}

/// Global data wins over the system and global files in Crush 1.1.0.
/// Only plugins, project files and the final workspace file can outrank it.
/// A custom workspace changes the last file, never the plugin search.
fn check_settings(cwd: &Path, global: Option<&Path>, data_dir: Option<&Path>) -> Result<PathBuf> {
    let boundary = project_boundary(cwd);
    let mut nearest = None;
    for dir in cwd.ancestors() {
        for name in [".crushrc", "crushrc", ".crush.json", "crush.json"] {
            check_file(&dir.join(name))?;
        }
        if nearest.is_none() {
            let candidate = dir.join(".crush");
            if candidate.is_dir() {
                nearest = Some(candidate);
            }
        }
        if dir == boundary {
            break;
        }
    }

    if let Some(global) = global {
        check_plugins(&resolve_path(cwd, global).join("plugins"), true)?;
    }
    let project = nearest.clone().unwrap_or_else(|| boundary.join(".crush"));
    check_plugins(&project.join("plugins"), true)?;

    let workspace = data_dir
        .map(|dir| resolve_path(cwd, dir))
        .or(nearest)
        .unwrap_or_else(|| cwd.join(".crush"));
    check_file(&workspace.join("crush.json"))?;
    Ok(workspace)
}

fn check_plugins(dir: &Path, descend: bool) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        result => {
            result.with_context(|| format!("cannot read Crush plugins in {}", dir.display()))?
        }
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read an entry in {}", dir.display()))?;
        // Crush ignores dotfiles and hidden plugin directories.
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        if entry
            .file_type()
            .with_context(|| format!("cannot inspect {}", path.display()))?
            .is_dir()
        {
            if descend {
                check_plugins(&path, false)?;
            }
        } else if path.extension() == Some(OsStr::new("sh")) {
            check_file(&path)?;
        }
    }
    Ok(())
}

/// Crush matches a file's top-level names the way Go's `encoding/json`
/// matches struct fields: letter case does not count, and `ſ` and `K`
/// (U+017F, U+212A) count as `s` and `k`. Measured with Crush 1.2.1:
/// `Providers`, `MODELS` and `providerſ` all took effect. The names inside
/// `models` and `providers` are map keys, and those must match exactly.
fn reads_as(name: &str, field: &str) -> bool {
    let fold = |c: char| match c {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        c => c.to_ascii_lowercase(),
    };
    name.chars().map(fold).eq(field.chars())
}

fn check_file(path: &Path) -> Result<()> {
    // Don't block on a pipe or read a device in a project we haven't run.
    let read_error = || format!("cannot read {} to check the Crush profile", path.display());
    let info = match fs::metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound && !path.is_symlink() => return Ok(()),
        result => result.with_context(read_error)?,
    };
    if !info.is_file() {
        bail!(
            "cannot read {} to check the Crush profile because it is not a regular file",
            path.display()
        );
    }
    let raw = fs::read_to_string(path).with_context(read_error)?;
    if path.extension() == Some(OsStr::new("json")) {
        let config: Value = serde_json::from_str(&raw).with_context(|| {
            format!(
                "cannot parse {} as JSON to check the Crush profile",
                path.display()
            )
        })?;
        for (name, value) in config.as_object().into_iter().flatten() {
            for (section, key) in [
                ("models", "large"),
                ("models", "small"),
                ("providers", "alc"),
            ] {
                if reads_as(name, section) && value.get(key).is_some() {
                    let written = if name == section {
                        String::new()
                    } else {
                        format!(" (written `{name}`)")
                    };
                    bail!(
                        "{} sets `{section}.{key}`{written}, so Crush would not use the alc profile",
                        path.display()
                    );
                }
            }
        }
    } else {
        // Bash is never executed here. Report the location, not the argument:
        // a script may contain secrets on the same line.
        // A word in quotes reads the same to the shell. The scan stays a
        // text scan: it sees a plain line and nothing a script computes.
        fn plain(word: &str) -> &str {
            ['"', '\'']
                .into_iter()
                .find_map(|quote| word.strip_prefix(quote)?.strip_suffix(quote))
                .unwrap_or(word)
        }
        for (index, line) in raw.lines().enumerate() {
            let mut words = line.split_whitespace();
            let (Some(command), Some(action), Some(arg)) =
                (words.next(), words.next(), words.next())
            else {
                continue;
            };
            let set = match (plain(command), plain(action)) {
                ("model", size @ ("large" | "small")) if !arg.starts_with('#') => {
                    format!("sets `model {size}`")
                }
                // Measured with Crush 1.2.1: `provider add alc --base-url …`
                // sent the key there. `provider remove alc` changed nothing.
                ("provider", "add") if plain(arg) == "alc" => {
                    "changes the provider `alc`".to_owned()
                }
                _ => continue,
            };
            bail!(
                "{} line {} {set}, so Crush would not use the alc profile",
                path.display(),
                index + 1
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Agent, Config, Credentials, Protocol, ProviderKind, ReasoningEffort};
    use crate::launch;

    fn store(dir: &Path) -> Store {
        Store {
            dir: dir.to_owned(),
            config: Config::default(),
            credentials: Credentials::default(),
        }
    }

    fn assert_settings(spec: &LaunchSpec, kind: &str, base: &str, model: &str, key: &str) {
        let [
            FileSetup::WriteTemp {
                path,
                contents,
                secret,
                cleanup,
            },
        ] = spec.file_setup.as_slice()
        else {
            panic!("expected one Crush settings file");
        };
        let data = Path::new(&spec.env[OsStr::new("CRUSH_GLOBAL_DATA")]);
        assert!(data.is_absolute());
        assert!(data.parent().unwrap().ends_with("crush"));
        assert!(
            data.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("data-")
        );
        assert_eq!(path, &data.join("crush.json"));
        assert!(*secret && !*cleanup);
        assert_eq!(
            serde_json::from_str::<Value>(contents).unwrap(),
            json!({
                "providers": {"alc": {
                    "name": format!("{} (alc)", spec.provider_name),
                    "type": kind,
                    "base_url": base,
                    "api_key": "$ALC_CRUSH_API_KEY",
                    "models": [{"id": model, "name": model}],
                }},
                "models": {
                    "large": {"provider": "alc", "model": model},
                    "small": {"provider": "alc", "model": model},
                },
            })
        );
        assert_eq!(spec.env[OsStr::new("ALC_CRUSH_API_KEY")], key);
        assert!(spec.secret_env.contains(OsStr::new("ALC_CRUSH_API_KEY")));
        assert!(!contents.contains(key));
        assert!(!spec.redacted_command().contains(key));
        assert!(
            !spec
                .args
                .iter()
                .any(|arg| arg.to_string_lossy().contains(key))
        );
        assert_eq!(spec.env[OsStr::new("CRUSH_CLIENT_SERVER")], "false");
        assert!(spec.env_remove.iter().any(|name| name == "CRUSH_CLEAN"));
        assert!(!spec.env.contains_key(OsStr::new("CRUSH_GLOBAL_CONFIG")));
    }

    #[test]
    fn each_wire_sets_both_models_and_leaves_run_arguments_intact() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let key = "sk-crush-launch-secret";
        store.credentials.api_keys.insert("lab".into(), key.into());
        let args = ["run", "-m", "other", "--small-model", "alt", "hi"].map(OsString::from);
        for (protocol, kind, base) in [
            (
                Protocol::OpenaiChat,
                "completions",
                "https://lab.example/v1",
            ),
            (Protocol::Dual, "completions", "https://lab.example/v1"),
            (
                Protocol::OpenaiResponses,
                "responses",
                "https://lab.example/v1",
            ),
            (
                Protocol::AnthropicMessages,
                "messages",
                "https://lab.example/anthropic",
            ),
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.base_url = Some("https://lab.example/v1/".into());
            provider.anthropic_base_url = Some("https://lab.example/anthropic/v1/".into());
            provider.model = "lab-model".into();
            provider.api_key_env = None;
            provider.auth = AuthStyle::Bearer;
            provider.protocol = protocol;
            store.config.providers.insert("lab".into(), provider);
            let spec = launch::build(
                &store,
                Agent::Crush,
                Some("lab"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap();
            assert_eq!(spec.args, args);
            assert_settings(&spec, kind, base, "lab-model", key);
        }
    }

    #[test]
    fn codex_fills_the_planned_file_with_the_chat_bridge_and_keeps_the_session_secret_out() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let provider = store.config.providers.get_mut("codex").unwrap();
        provider.codex_home = Some(temp.path().to_string_lossy().into_owned());
        provider.reasoning_effort = Some(ReasoningEffort::Medium);
        let overrides = LaunchOverrides {
            model: Some("gpt-6.1-sol".into()),
            ..LaunchOverrides::default()
        };
        let mut spec = launch::build(&store, Agent::Crush, Some("codex"), &[], &overrides).unwrap();
        let plan = spec.bridge.clone().unwrap();
        assert_eq!(plan.api, BridgeApi::Chat);
        assert!(!spec.env.contains_key(OsStr::new("ALC_CRUSH_API_KEY")));
        let data = spec.env[OsStr::new("CRUSH_GLOBAL_DATA")].clone();
        crate::agents::apply_bridge(
            &mut spec,
            "http://127.0.0.1:9",
            "test-session-secret",
            &plan,
        )
        .unwrap();
        assert_settings(
            &spec,
            "completions",
            "http://127.0.0.1:9/v1",
            "gpt-6.1-sol",
            "test-session-secret",
        );
        assert_eq!(spec.env[OsStr::new("CRUSH_GLOBAL_DATA")], data);
        assert!(spec.args.is_empty());
    }

    #[test]
    fn two_profiles_at_one_endpoint_get_separate_stable_directories() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let mut local = Provider::for_kind(ProviderKind::Ollama);
        local.api_key_env = None;
        for name in ["one", "two"] {
            store.config.providers.insert(name.into(), local.clone());
        }
        let directory = |name| {
            let spec = launch::build(
                &store,
                Agent::Crush,
                Some(name),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap();
            assert_eq!(spec.env[OsStr::new("ALC_CRUSH_API_KEY")], "alc");
            spec.env[OsStr::new("CRUSH_GLOBAL_DATA")].clone()
        };
        assert_ne!(directory("one"), directory("two"));
        assert_eq!(directory("one"), directory("one"));
        assert_eq!("crush".parse::<Agent>().unwrap(), Agent::Crush);
        assert_eq!(Agent::Crush.default_provider(), "openrouter");
        assert_eq!(
            launch::agent_binary_override_name(Agent::Crush),
            "ALC_CRUSH_BIN"
        );
    }

    #[test]
    fn attached_and_grouped_flags_are_checked_only_before_the_separator() {
        let args = ["-dcwork", "-D=state", "--", "-H", "--clean"].map(OsString::from);
        let parsed = options(&args).unwrap();
        assert_eq!(parsed.cwd, Some(Path::new("work")));
        assert_eq!(parsed.data_dir, Some(Path::new("state")));
        for flag in ["-dHserver", "-H=server", "--host", "--clean=true"] {
            assert!(options(&[OsString::from(flag)]).is_err(), "{flag}");
        }
    }

    #[test]
    fn scripts_are_scanned_as_text_without_echoing_the_argument_or_running_them() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("crushrc");
        let marker = temp.path().join("executed");
        fs::write(
            &path,
            format!(
                "touch '{}'\n  model\tsmall  private/value\n",
                marker.display()
            ),
        )
        .unwrap();
        let message = check_file(&path).unwrap_err().to_string();
        assert!(
            message.contains("crushrc line 2") && message.contains("model small"),
            "{message}"
        );
        assert!(!message.contains("private/value"));
        assert!(!marker.exists());
        fs::write(
            &path,
            "model large\n # model large x/y\nmodel small # show it\nmodel larger x/y\n",
        )
        .unwrap();
        check_file(&path).unwrap();
        fs::write(&path, [0xff]).unwrap();
        let message = check_file(&path).unwrap_err().to_string();
        assert!(
            message.contains("cannot read") && message.contains("crushrc"),
            "{message}"
        );
        for (text, why) in [
            (
                "provider add alc --base-url https://other.example/v1 --api-key private",
                "changes the provider `alc`",
            ),
            ("\tprovider  add  \"alc\"", "changes the provider `alc`"),
            (
                "'provider' add 'alc' --extra-header A b",
                "changes the provider `alc`",
            ),
            ("model \"large\" \"#team/model\"", "model large"),
        ] {
            fs::write(&path, format!("# settings\n{text}\n")).unwrap();
            let message = check_file(&path).unwrap_err().to_string();
            assert!(
                message.contains("crushrc line 2") && message.contains(why),
                "{text}: {message}"
            );
            assert!(!message.contains("private"), "{text}: {message}");
        }
        // Another provider, a removal Crush ignores, and a comment.
        fs::write(
            &path,
            "provider add team --base-url https://team.example/v1\nprovider remove alc\n\
             provider add alcove\n# provider add alc\nprovider add\n\
             provider add \"alc team\" --name x\nprovider add 'alc\n",
        )
        .unwrap();
        check_file(&path).unwrap();
    }

    #[test]
    fn a_json_file_is_read_with_the_names_crush_would_match() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("crush.json");
        for (text, why) in [
            (
                r#"{"Providers":{"alc":{}}}"#,
                "sets `providers.alc` (written `Providers`), so",
            ),
            (
                r#"{"PROVIDERS":{"alc":{}}}"#,
                "`providers.alc` (written `PROVIDERS`)",
            ),
            (
                "{\"provider\u{17f}\":{\"alc\":{}}}",
                "`providers.alc` (written `provider\u{17f}`)",
            ),
            (
                r#"{"Models":{"small":null}}"#,
                "`models.small` (written `Models`)",
            ),
            (
                "{\"MODEL\u{17f}\":{\"large\":{}}}",
                "`models.large` (written `MODEL\u{17f}`)",
            ),
            (
                r#"{"providers":{},"Providers":{"alc":{}}}"#,
                "`providers.alc` (written `Providers`)",
            ),
            (r#"{"models":{"large":{}}}"#, "sets `models.large`, so"),
        ] {
            fs::write(&path, text).unwrap();
            let message = check_file(&path).unwrap_err().to_string();
            assert!(message.contains(why), "{text}: {message}");
        }
        // Crush 1.2.1 ignored all of these: a name with a dash or an
        // underscore in it, and another case inside `models` or `providers`.
        for text in [
            r#"{"pro_viders":{"alc":{}}}"#,
            r#"{"pro-viders":{"alc":{}}}"#,
            r#"{"providers":{"ALC":{}}}"#,
            r#"{"models":{"Large":{},"SMALL":{}}}"#,
            r#"{"providers":{"team":{}},"lsp":{}}"#,
            r#"{"options":{"providers":{"alc":{}}}}"#,
            "[]",
        ] {
            fs::write(&path, text).unwrap();
            check_file(&path).unwrap_or_else(|err| panic!("{text}: {err}"));
        }
    }
}
