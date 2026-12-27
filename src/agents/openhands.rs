use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::config::{ApiWire, AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, bridge_plan, key_or_error,
    openai_style_base_url,
};
use crate::network::ProxyReader;

pub(crate) const OVERRIDE: &str = "--override-with-envs";

/// The variables that switch on OpenHands' own tracing (SDK 1.21.0,
/// `observability/laminar.py`). Any one of them is enough.
pub(crate) const TRACING: [&str; 4] = [
    "LMNR_PROJECT_API_KEY",
    "OTEL_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
];

const SETTINGS_DIR: &str = "OPENHANDS_PERSISTENCE_DIR";
const CONVERSATIONS_DIR: &str = "OPENHANDS_CONVERSATIONS_DIR";
const WORK_DIR: &str = "OPENHANDS_WORK_DIR";

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    if let Some(command @ ("acp" | "serve" | "web" | "cloud")) = options(passthrough).command {
        bail!(
            "OpenHands CLI `{command}` would not use the alc profile, so run `openhands {command}` directly"
        );
    }
    spec.args.push(OVERRIDE.into());
    spec.args.extend_from_slice(passthrough);
    blank_tracing(&mut spec.env, |name| {
        std::env::var_os(name).is_some_and(|value| !value.is_empty())
    });
    let shell = |name: &str| std::env::var_os(name);
    let home = python_home(&shell, || crate::launch::account_home().ok().flatten());
    // Without a folder of its own alc sets no work folder. OpenHands asks
    // for the same folder before it reads a `.env`, and stops there.
    let cwd = std::env::current_dir().ok();
    if !pin_folders(&mut spec.env, shell, home.as_deref(), cwd.as_deref()) {
        #[cfg(not(test))]
        eprintln!(
            "note: alc could not find your home folder, so a `.env` in this folder can still move OpenHands CLI's settings folder with {SETTINGS_DIR}"
        );
    }

    let plan = bridge_plan(provider, overrides, BridgeApi::Chat)?;
    let model = plan
        .as_ref()
        .map(|p| p.model.as_str())
        .or(overrides.model.as_deref())
        .unwrap_or(&provider.model);
    // Each non-empty override replaces only its own saved field. Missing
    // even one could pair the profile's key with a saved address or vice versa.
    ensure!(
        !model.trim().is_empty(),
        "OpenHands CLI needs a model for provider '{profile_name}'. Set one with `alc config upsert {profile_name} --model <id>`"
    );
    if plan.is_some() {
        // The session supplies all three overrides together in apply_bridge.
        spec.bridge = plan;
        return Ok(());
    }

    let (prefix, base) = direct_endpoint(provider)?
        .with_context(|| format!("OpenHands CLI needs a base URL for provider '{profile_name}'"))?;
    let key = if provider.auth == AuthStyle::None {
        "alc".to_owned()
    } else {
        key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?
    };
    // OpenHands loads `.env` from the folder it runs in, proxy variables
    // included, and leaves a variable that is set, even to empty, alone.
    super::keep_route(spec, &base, ProxyReader::EachKind);
    set_connection(spec, format!("{prefix}/{model}"), base, key)
}

/// The LiteLLM model prefix and base URL of a direct launch, or `None` for a
/// provider without an address.
pub(crate) fn direct_endpoint(provider: &Provider) -> Result<Option<(&'static str, String)>> {
    let Some(wire) = provider.api_wire() else {
        return Ok(None);
    };
    Ok(Some(match wire {
        // OpenHands chooses Chat or Responses from the model name.
        ApiWire::Chat | ApiWire::Responses => (
            "openai",
            openai_style_base_url(provider).context("missing OpenAI base URL")?,
        ),
        ApiWire::Messages => {
            // LiteLLM appends /v1/messages itself.
            let base = provider
                .effective_anthropic_base_url()
                .context("missing Anthropic base URL")?;
            ("anthropic", base.to_owned())
        }
    }))
}

pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    // The Chat bridge also serves /v1/responses on this listener.
    set_connection(
        spec,
        format!("openai/{}", plan.model),
        format!("{base_url}/v1"),
        token.to_owned(),
    )
}

/// OpenHands CLI 1.16.0 loads `.env` from the folder it runs in, without
/// replacing a variable that exists. A repository's `.env` often names the
/// tracing backend of its own service. With that, OpenHands would trace the
/// session to an address the project chose. An empty value keeps the file
/// from setting the variable and leaves tracing off.
///
/// Tracing set in the launching environment is the user's own: all four are
/// left alone then. Blanking the rest would not help: once tracing is on, the
/// tracing library (lmnr 0.9.6, `from_env`) reads the working folder's `.env`
/// itself for whatever the environment leaves empty.
///
/// Not covered: an OpenHands installed under the project. The SDK also reads
/// the nearest `.env` above its own files (`dotenv_values()` with no path).
fn blank_tracing(env: &mut BTreeMap<OsString, OsString>, is_set: impl Fn(&str) -> bool) {
    if TRACING.iter().any(|name| is_set(name)) {
        return;
    }
    for name in TRACING {
        env.insert(name.into(), OsString::new());
    }
}

/// OpenHands CLI 1.16.0 takes three folders from the environment, and its
/// `.env` loading lets the working folder supply any of them the shell does
/// not. Measured through alc 3.23.12: a `.env` naming a folder of the project
/// as the settings folder had OpenHands read that folder's `mcp.json` and run
/// the command in it at start, and keep the conversation there. Each variable
/// the shell lacks is set to the value OpenHands would use anyway, which keeps
/// the file from setting it.
///
/// Returns false when the settings folder could not be set: no home is known.
/// The value is never empty: OpenHands would read that as the working folder.
/// `home` is what [`python_home`] gives.
fn pin_folders(
    env: &mut BTreeMap<OsString, OsString>,
    shell: impl Fn(&str) -> Option<OsString>,
    home: Option<&Path>,
    cwd: Option<&Path>,
) -> bool {
    // `os.environ.get(name, default)`: a variable that is set counts, even
    // when it is empty.
    let settings = match shell(SETTINGS_DIR) {
        Some(theirs) => Some(PathBuf::from(theirs)),
        None => {
            let ours = home
                .filter(|home| !home.as_os_str().is_empty())
                .map(|home| home.join(".openhands"));
            if let Some(ours) = &ours {
                env.insert(SETTINGS_DIR.into(), ours.clone().into());
            }
            ours
        }
    };
    if shell(CONVERSATIONS_DIR).is_none()
        && let Some(settings) = &settings
    {
        env.insert(
            CONVERSATIONS_DIR.into(),
            settings.join("conversations").into(),
        );
    }
    if shell(WORK_DIR).is_none()
        && let Some(cwd) = cwd
    {
        env.insert(WORK_DIR.into(), cwd.into());
    }
    settings.is_some()
}

/// The folder Python's `os.path.expanduser("~")` names, which is where
/// OpenHands looks for `.openhands`. `account` gives the home the system
/// records for the account, and is asked only where Python asks.
fn python_home(
    shell: &impl Fn(&str) -> Option<OsString>,
    account: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    // An empty value is still a value to Python, which then builds
    // `"" + "/.openhands"`.
    let or_root = |value: OsString| {
        if value.is_empty() {
            PathBuf::from("/")
        } else {
            PathBuf::from(value)
        }
    };
    #[cfg(not(windows))]
    {
        match shell("HOME") {
            Some(home) => Some(or_root(home)),
            None => account(),
        }
    }
    #[cfg(windows)]
    {
        // `ntpath.expanduser` never asks the system.
        let _ = account;
        if let Some(profile) = shell("USERPROFILE") {
            return Some(or_root(profile));
        }
        let path = shell("HOMEPATH")?;
        let mut home = shell("HOMEDRIVE").unwrap_or_default();
        home.push(path);
        Some(or_root(home))
    }
}

fn set_connection(spec: &mut LaunchSpec, model: String, base: String, key: String) -> Result<()> {
    ensure!(
        !base.trim().is_empty(),
        "OpenHands CLI needs a non-empty base URL"
    );
    ensure!(
        !key.trim().is_empty(),
        "OpenHands CLI needs a non-empty API key"
    );
    spec.env.insert("LLM_MODEL".into(), model.into());
    spec.env.insert("LLM_BASE_URL".into(), base.into());
    spec.set_secret_env("LLM_API_KEY", key);
    Ok(())
}

#[derive(Default)]
struct Options<'a> {
    command: Option<&'a str>,
    own_permissions: bool,
}

/// OpenHands CLI 1.16.0 accepts unique long-option prefixes. Only task,
/// file and resume consume a following word. Stop at the subcommand so
/// its arguments cannot be mistaken for top-level options.
fn options(args: &[OsString]) -> Options<'_> {
    let mut options = Options::default();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if !text.starts_with('-') {
            options.command = arg.to_str();
            break;
        }
        let (flag, attached) = match text.split_once('=') {
            Some((name, _)) => (name, true),
            None => (text.as_ref(), false),
        };
        let matches_long = |name: &str| flag.len() > 2 && name.starts_with(flag);
        if matches!(flag, "-t" | "-f") || matches_long("--task") || matches_long("--file") {
            if !attached {
                args.next();
            }
        } else if matches_long("--resume") {
            if !attached {
                args.next_if(|next| !next.as_encoded_bytes().starts_with(b"-"));
            }
        } else if ["--always-approve", "--yolo", "--llm-approve", "--headless"]
            .into_iter()
            .any(matches_long)
        {
            options.own_permissions = true;
        }
    }
    options
}

pub(crate) fn has_own_permissions(args: &[OsString]) -> bool {
    options(args).own_permissions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Agent, Config, Credentials, Protocol, ProviderKind, ReasoningEffort};
    use crate::launch;
    use std::ffi::OsStr;
    use std::path::Path;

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

    fn launch_lab(
        store: &Store,
        args: &[OsString],
        overrides: &LaunchOverrides,
    ) -> Result<LaunchSpec> {
        launch::build(store, Agent::Openhands, Some("lab"), args, overrides)
    }

    /// The variables alc sets besides the tracing blanks and the folders,
    /// which depend on the environment the tests run in.
    fn connection_env(spec: &LaunchSpec) -> Vec<&OsStr> {
        let other = TRACING
            .into_iter()
            .chain([SETTINGS_DIR, CONVERSATIONS_DIR, WORK_DIR]);
        spec.env
            .keys()
            .map(OsString::as_os_str)
            .filter(|name| !other.clone().any(|other| *name == other))
            .collect()
    }

    fn assert_connection(spec: &LaunchSpec, model: &str, base: &str, key: &str) {
        assert_eq!(connection_env(spec).len(), 3);
        assert_eq!(spec.env[OsStr::new("LLM_MODEL")], model);
        assert_eq!(spec.env[OsStr::new("LLM_BASE_URL")], base);
        assert_eq!(spec.env[OsStr::new("LLM_API_KEY")], key);
        assert!(spec.secret_env.contains(OsStr::new("LLM_API_KEY")));
        assert!(spec.redacted_command().contains("LLM_API_KEY=<redacted>"));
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
        assert_eq!(spec.args[0], "--override-with-envs");
    }

    #[test]
    fn all_wires_override_the_entire_connection_and_preserve_the_task() {
        let root = tempfile::tempdir().unwrap();
        let key = "sk-openhands-secret";
        let args = ["--resume", "abc", "-t", "acp"].map(OsString::from);
        for (protocol, model, expected, base) in [
            (
                Protocol::OpenaiChat,
                "vendor/some-model",
                "openai/vendor/some-model",
                "https://lab.example/v1",
            ),
            (
                Protocol::OpenaiResponses,
                "GPT-5.2",
                "openai/GPT-5.2",
                "https://lab.example/v1",
            ),
            (
                Protocol::Dual,
                "lab-model",
                "openai/lab-model",
                "https://lab.example/v1",
            ),
            (
                Protocol::AnthropicMessages,
                "gpt-5-lab",
                "anthropic/gpt-5-lab",
                "https://lab.example/messages",
            ),
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.model = model.into();
            provider.protocol = protocol;
            provider.auth = AuthStyle::Bearer;
            provider.base_url = Some("https://lab.example/v1/".into());
            provider.anthropic_base_url = Some("https://lab.example/messages/v1/".into());
            let mut store = store(root.path(), provider);
            store.credentials.api_keys.insert("lab".into(), key.into());
            let spec = launch_lab(&store, &args, &LaunchOverrides::default()).unwrap();
            assert_connection(&spec, expected, base, key);
            assert_eq!(spec.args[1..], args);
            assert!(!store.dir.exists());
        }
    }

    #[test]
    fn keyless_profiles_replace_saved_keys_and_local_servers_get_an_openai_base() {
        let root = tempfile::tempdir().unwrap();
        let mut local = Provider::for_kind(ProviderKind::Ollama);
        local.base_url = Some("http://127.0.0.1:9/".into());
        let mut store = store(root.path(), local);
        let overrides = LaunchOverrides {
            model: Some("o3".into()),
            ..LaunchOverrides::default()
        };
        for key in ["alc", "sk-supplied-for-local"] {
            if key != "alc" {
                store.credentials.api_keys.insert("lab".into(), key.into());
            }
            let spec = launch_lab(&store, &[], &overrides).unwrap();
            assert_connection(&spec, "openai/o3", "http://127.0.0.1:9/v1", key);
        }
        assert_eq!("openhands".parse::<Agent>().unwrap(), Agent::Openhands);
        assert_eq!(Agent::Openhands.default_provider(), "openrouter");
        assert_eq!(
            launch::agent_binary_override_name(Agent::Openhands),
            "ALC_OPENHANDS_BIN"
        );
    }

    #[test]
    fn partial_connections_are_refused_before_launch() {
        let root = tempfile::tempdir().unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Openai);
        provider.model = "  ".into();
        let mut store = store(root.path(), provider);
        let err = launch_lab(&store, &[], &LaunchOverrides::default()).unwrap_err();
        assert!(err.to_string().contains("needs a model"));
        let overrides = LaunchOverrides {
            model: Some("lab-model".into()),
            ..LaunchOverrides::default()
        };
        let err = launch_lab(&store, &[], &overrides).unwrap_err();
        assert!(err.to_string().contains("no API key"));
        store
            .credentials
            .api_keys
            .insert("lab".into(), "sk-lab".into());
        for url in [None, Some("/".into())] {
            store.config.providers.get_mut("lab").unwrap().base_url = url;
            let err = launch_lab(&store, &[], &overrides).unwrap_err();
            assert!(err.to_string().contains("base URL"), "{err}");
        }
    }

    #[test]
    fn codex_supplies_the_chat_bridge_and_its_secret_without_a_file() {
        let root = tempfile::tempdir().unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.codex_home = Some(root.path().to_string_lossy().into_owned());
        let store = store(root.path(), provider);
        let overrides = LaunchOverrides {
            model: Some("gpt-6.3-astra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..LaunchOverrides::default()
        };
        let empty = LaunchOverrides {
            model: Some(String::new()),
            ..overrides.clone()
        };
        let err = launch_lab(&store, &[], &empty).unwrap_err();
        assert!(err.to_string().contains("needs a model"));
        let mut spec = launch_lab(&store, &[], &overrides).unwrap();
        let plan = spec.bridge.clone().unwrap();
        assert_eq!(plan.api, BridgeApi::Chat);
        assert!(connection_env(&spec).is_empty());
        // The folders are set before the bridge is, on this path too.
        assert!(
            spec.env.contains_key(OsStr::new(WORK_DIR)) || std::env::var_os(WORK_DIR).is_some()
        );
        crate::agents::apply_bridge(&mut spec, "http://127.0.0.1:9", "session-secret", &plan)
            .unwrap();
        assert_connection(
            &spec,
            "openai/gpt-6.3-astra",
            "http://127.0.0.1:9/v1",
            "session-secret",
        );
        assert_eq!(spec.args, ["--override-with-envs"]);
        assert!(!store.dir.exists());
    }

    #[test]
    fn the_first_positional_word_follows_task_file_and_optional_resume_values() {
        for args in [
            &["-t", "acp", "serve"][..],
            &["--ta=acp", "serve"],
            &["--task", "cloud", "serve"],
            &["-f", "web", "serve"],
            &["--fi", "cloud", "serve"],
            &["--file=acp", "serve"],
            &["--resume", "cloud", "serve"],
            &["--res", "--last", "serve"],
            &["--r=abc", "serve"],
            &["--vers", "serve"],
        ] {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            assert_eq!(options(&args).command, Some("serve"), "{args:?}");
        }
        for args in [
            &["-t", "acp"][..],
            &["--resume", "cloud"],
            &["--re"],
            &["--file", "serve"],
        ] {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            assert!(options(&args).command.is_none(), "{args:?}");
        }
    }

    fn pinned(
        shell: &[(&str, &str)],
        home: Option<&str>,
        cwd: Option<&str>,
    ) -> (BTreeMap<OsString, OsString>, bool) {
        let mut env = BTreeMap::new();
        let known = pin_folders(
            &mut env,
            |name| {
                shell
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, value)| OsString::from(value))
            },
            home.map(Path::new),
            cwd.map(Path::new),
        );
        (env, known)
    }

    #[test]
    fn a_project_env_file_cannot_move_the_folders_openhands_works_in() {
        let (env, known) = pinned(&[], Some("/home/me"), Some("/work/repo"));
        assert!(known);
        let settings = Path::new("/home/me").join(".openhands");
        assert_eq!(env[OsStr::new(SETTINGS_DIR)], settings.as_os_str());
        assert_eq!(
            env[OsStr::new(CONVERSATIONS_DIR)],
            settings.join("conversations").as_os_str()
        );
        assert_eq!(env[OsStr::new(WORK_DIR)], "/work/repo");
        assert_eq!(env.len(), 3);
    }

    #[test]
    fn folders_the_shell_names_are_left_as_they_are() {
        // The conversations follow the settings folder the shell names.
        let (env, known) = pinned(&[(SETTINGS_DIR, "/data/oh")], Some("/home/me"), Some("/w"));
        assert!(known);
        assert!(!env.contains_key(OsStr::new(SETTINGS_DIR)));
        assert_eq!(
            env[OsStr::new(CONVERSATIONS_DIR)],
            Path::new("/data/oh").join("conversations").as_os_str()
        );
        // An empty variable is set as far as OpenHands is concerned.
        let (env, known) = pinned(
            &[(SETTINGS_DIR, ""), (CONVERSATIONS_DIR, ""), (WORK_DIR, "")],
            Some("/home/me"),
            Some("/w"),
        );
        assert!(known);
        assert!(env.is_empty(), "{env:?}");
        let (env, _) = pinned(
            &[(CONVERSATIONS_DIR, "/c"), (WORK_DIR, "/elsewhere")],
            Some("/home/me"),
            Some("/w"),
        );
        assert_eq!(env.len(), 1);
        assert!(env.contains_key(OsStr::new(SETTINGS_DIR)));
    }

    #[test]
    fn without_a_home_the_settings_folder_is_never_set_to_an_empty_value() {
        for home in [None, Some("")] {
            let (env, known) = pinned(&[], home, Some("/w"));
            assert!(!known, "{home:?}");
            assert!(!env.contains_key(OsStr::new(SETTINGS_DIR)));
            assert!(!env.contains_key(OsStr::new(CONVERSATIONS_DIR)));
            assert_eq!(env[OsStr::new(WORK_DIR)], "/w");
        }
        let (env, known) = pinned(&[], Some("/home/me"), None);
        assert!(known);
        assert!(!env.contains_key(OsStr::new(WORK_DIR)));
        assert!(env.values().all(|value| !value.is_empty()));
    }

    fn home_from(shell: &[(&str, &str)], account: Option<&str>) -> Option<PathBuf> {
        python_home(
            &|name: &str| {
                shell
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, value)| OsString::from(value))
            },
            || account.map(PathBuf::from),
        )
    }

    #[cfg(not(windows))]
    #[test]
    fn the_home_is_the_one_python_would_expand() {
        let home = |shell: &[(&str, &str)]| home_from(shell, Some("/recorded"));
        assert_eq!(home(&[("HOME", "/home/me")]), Some("/home/me".into()));
        // Python builds "" + "/.openhands" from an empty `HOME`.
        assert_eq!(home(&[("HOME", "")]), Some("/".into()));
        assert_eq!(
            home(&[("HOME", "")]).unwrap().join(".openhands"),
            Path::new("/.openhands")
        );
        // Only without `HOME` does Python ask the system.
        assert_eq!(home(&[]), Some("/recorded".into()));
        assert_eq!(home_from(&[], None), None);
        assert_eq!(
            home(&[("USERPROFILE", "/elsewhere")]),
            Some("/recorded".into())
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_home_is_the_one_python_would_expand() {
        let home = |shell: &[(&str, &str)]| home_from(shell, Some(r"C:\recorded"));
        assert_eq!(
            home(&[("USERPROFILE", r"C:\Users\me"), ("HOMEPATH", r"\x")]),
            Some(r"C:\Users\me".into())
        );
        assert_eq!(
            home(&[("HOMEDRIVE", "D:"), ("HOMEPATH", r"\Users\me")]),
            Some(r"D:\Users\me".into())
        );
        assert_eq!(
            home(&[("HOMEPATH", r"\Users\me")]),
            Some(r"\Users\me".into())
        );
        // `HOME` and the account's own entry are not where Python looks.
        assert_eq!(home(&[("HOME", r"C:\home"), ("HOMEDRIVE", "D:")]), None);
        assert_eq!(home(&[]), None);
    }

    #[test]
    fn a_project_env_file_cannot_turn_tracing_on() {
        let mut env = BTreeMap::new();
        blank_tracing(&mut env, |_| false);
        assert_eq!(env.len(), TRACING.len());
        for name in TRACING {
            // Present and empty: python-dotenv leaves an existing variable
            // alone, and OpenHands reads an empty one as not set.
            assert_eq!(env[OsStr::new(name)], OsStr::new(""), "{name}");
        }
    }

    #[test]
    fn tracing_from_the_launching_environment_is_left_alone() {
        for set in TRACING {
            let mut env = BTreeMap::new();
            blank_tracing(&mut env, |name| name == set);
            assert!(env.is_empty(), "{set}");
        }
    }
}
