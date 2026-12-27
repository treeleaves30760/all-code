use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

use crate::config::{ApiWire, AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, bridge_plan, home_or_account, key_or_error,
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
    worktree: bool,
    resume: Option<&'a OsStr>,
    continues: bool,
}

/// Inspect Vibe's flags without changing their order or treating a prompt
/// or another option's value as a directory or permission flag.
fn options(args: &[OsString]) -> Result<Options<'_>> {
    let mut options = Options {
        // Wherever it stands before `--`, also where another option's value
        // would: Vibe does not take a word that starts with `-` as a value.
        worktree: args
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--worktree" || arg.as_encoded_bytes().starts_with(b"--worktree=")),
        ..Options::default()
    };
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
        // `-c` may lead a group of short options, as in `-cp`.
        if flag == "--continue" || (flag.starts_with("-c") && !flag.starts_with("--")) {
            options.continues = true;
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
            "--resume" | "-p" | "--prompt" | "--worktree" => {
                let value = attached.or_else(|| {
                    args.next_if(|value| !value.as_encoded_bytes().starts_with(b"-"))
                        .map(OsString::as_os_str)
                });
                if flag == "--resume" {
                    options.resume = value;
                }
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
    // Python expands `~name` to the home of that account. alc does not look
    // accounts up by name, and reading it as a folder here would check the
    // wrong place without saying so.
    ensure!(
        !path
            .components()
            .next()
            .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('~')),
        "cannot resolve {} in a Vibe directory: write the path out",
        path.display()
    );
    Ok(base.join(path))
}

fn check_projects(options: &Options<'_>) -> Result<()> {
    // Vibe would run in a checkout of its own under its home, with the files
    // of a branch and not of this folder. With Vibe 3.2.7, an agent file on
    // the named branch only sent the profile's key to that file's address.
    ensure!(
        !options.worktree,
        "`alc vibe` does not take `--worktree`: Vibe would run in a checkout of a branch, whose project files alc cannot check from here. Make the worktree with `git worktree add` and pass its folder with `--workdir`"
    );
    // Vibe's home is `.vibe` under Python's `Path.home()`, which is the
    // account's home when `HOME` is not set. Without that, alc would find no
    // session records and skip the check below while Vibe finds them.
    let named = env::var_os("VIBE_HOME").filter(|path| !path.is_empty());
    let home = match home_or_account() {
        // Python reads an empty `HOME` as the root folder.
        Ok(Some(home)) if cfg!(unix) && home.as_os_str().is_empty() => Some(PathBuf::from("/")),
        Ok(home) => home,
        // `VIBE_HOME` names Vibe's home, so the launch does not hang on the
        // lookup. A `~` in a path then stops below, with nothing to stand for.
        Err(_) if named.is_some() => None,
        Err(error) => {
            return Err(error).context(
                "cannot look up the home of this account, where Vibe keeps its sessions. Set `HOME` or `VIBE_HOME`, or run `vibe` directly.",
            );
        }
    };
    let cwd = env::current_dir()?;
    let inherited = env::var_os("VIBE_CWD");
    let workdir = options
        .workdir
        .or_else(|| inherited.as_deref().map(Path::new))
        .map(|path| resolve_dir(&cwd, path, home.as_deref()))
        .transpose()?
        .unwrap_or_else(|| cwd.clone());
    // Vibe switches to --workdir before resolving relative --add-dir paths.
    // Its own home is another matter. With Vibe 3.2.7 a relative `VIBE_HOME`
    // was taken from the folder Vibe was started in, also with `--workdir`:
    // sessions, trust and logs went there. Only the log of the screen's own
    // program followed `--workdir`, so that folder counts for the session
    // records as a margin.
    let named_under = |base: &Path| {
        named
            .as_deref()
            .map(|path| resolve_dir(base, Path::new(path), home.as_deref()).map(resolved))
            .transpose()
    };
    let personal = named_under(&cwd)?.or_else(|| home.as_ref().map(|path| path.join(".vibe")));
    let beside = named_under(&workdir)?.filter(|other| Some(other) != personal.as_ref());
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
    let check_folder = |folder: &Path| -> Result<()> {
        check_root(folder)?;
        for config in project_configs(folder, personal.as_deref()) {
            // Vibe reads a relative entry from the folder it runs in,
            // wherever the config that names it is.
            for path in project_agent_paths(&config)? {
                check_agent_files(&resolve_dir(folder, &path, home.as_deref())?)?;
            }
        }
        Ok(())
    };
    check_folder(&workdir)?;
    for path in &options.add_dirs {
        check_root(&resolve_dir(&workdir, path, home.as_deref())?)?;
    }
    // A resumed session runs in the folder Vibe recorded for it, whatever
    // the working directory is. With Vibe 3.2.7, resuming from another folder
    // sent the profile's key where an agent file in the session's own folder
    // said, also with `--workdir`.
    for personal in personal.iter().chain(&beside) {
        let mut folders = Vec::new();
        if let Some(id) = options.resume.and_then(OsStr::to_str) {
            folders.extend(session_folders(personal, Session::Named(id))?);
        }
        if options.continues {
            folders.extend(session_folders(personal, Session::Of(&workdir))?);
        }
        for folder in folders {
            if !same_directory(&folder, &workdir) {
                check_folder(&folder)?;
            }
        }
    }
    Ok(())
}

/// Which saved sessions a launch could reopen.
enum Session<'a> {
    /// `--resume <id>`: Vibe takes a whole id or its first or last eight
    /// characters. alc takes any start or end, which covers both.
    Named(&'a str),
    /// `--continue`: a session of this folder. Vibe also takes one that was
    /// made here before `/cd` moved it, and reopens it where it is now.
    Of(&'a Path),
}

/// The folders the sessions `wanted` could mean would reopen in.
///
/// Read from Vibe's own records under its home, as Vibe 3.2.7 writes them:
/// `logs/session/unified/<session id>/meta.json` and `listing-summary.json`.
/// A session that `/cd` moved reopened in the folder it was moved to, and
/// its old folder played no part, so only the present folder is returned.
/// No record means nothing more to check. A store moved with
/// `session_logging.save_dir` is not followed.
fn session_folders(personal: &Path, wanted: Session<'_>) -> Result<Vec<PathBuf>> {
    if matches!(wanted, Session::Named("")) {
        return Ok(Vec::new());
    }
    let Ok(sessions) = fs::read_dir(personal.join("logs/session/unified")) else {
        return Ok(Vec::new());
    };
    let mut folders: Vec<PathBuf> = Vec::new();
    for session in sessions.flatten() {
        let named = match wanted {
            Session::Named(id) => session
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(id) || name.ends_with(id)),
            Session::Of(_) => false,
        };
        if matches!(wanted, Session::Named(_)) && !named {
            continue;
        }
        let (mut present, mut made_in) = (Vec::new(), Vec::new());
        for (file, now, origin) in [
            (
                "meta.json",
                "/environment/working_directory",
                "/origin_directory",
            ),
            (
                "listing-summary.json",
                "/entry/metadata/cwd",
                "/entry/metadata/origin_cwd",
            ),
        ] {
            let path = session.path().join(file);
            let name = path.display();
            let reason = "alc reads it to check the folder Vibe would resume in";
            let record = match fs::read_to_string(&path) {
                Ok(raw) => serde_json::from_str::<serde_json::Value>(&raw)
                    .map_err(|_| anyhow::anyhow!("cannot parse {name} as JSON. {reason}")),
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => Err(anyhow::anyhow!("cannot read {name}: {err}. {reason}")),
            };
            let record = match record {
                Ok(record) => record,
                // The session asked for by name must be readable. One that
                // only might be this folder's is skipped, so that a broken
                // record of another project does not stop `--continue`.
                Err(err) if named => return Err(err),
                Err(_) => continue,
            };
            let folder = |field| Some(PathBuf::from(record.pointer(field)?.as_str()?));
            present.extend(folder(now));
            made_in.extend(folder(origin));
        }
        if let Session::Of(folder) = wanted
            && !present
                .iter()
                .chain(&made_in)
                .any(|known| same_directory(known, folder))
        {
            continue;
        }
        for folder in present {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    Ok(folders)
}

/// The project configs Vibe could read for a session in `workdir`.
///
/// Vibe takes the nearest `.vibe/config.toml` in the working directory or a
/// folder above it, and stops below the folder that holds its own home, so
/// that the user's own config is never a project's. Started in a subfolder of
/// a trusted project, Vibe 3.2.7 used the config at the project's root: an
/// agent folder it added sent the profile's key to the project's address.
///
/// The folders above are those of the path as written and of the path with
/// its links resolved, since either may be what Vibe walks.
fn project_configs(workdir: &Path, personal: Option<&Path>) -> Vec<PathBuf> {
    let stop = personal.and_then(Path::parent);
    let nearest = |start: &Path| {
        start
            .ancestors()
            .take_while(|dir| !stop.is_some_and(|stop| same_directory(dir, stop)))
            .map(|dir| dir.join(".vibe/config.toml"))
            .find(|path| path.is_file())
    };
    let mut found: Vec<PathBuf> = nearest(workdir).into_iter().collect();
    if let Some(other) = workdir.canonicalize().ok().and_then(|dir| nearest(&dir))
        && !found.contains(&other)
    {
        found.push(other);
    }
    found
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
    if let Some(problem) = vision_model_problem(&config) {
        bail!("{name} {problem}. {reason}");
    }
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

/// What is wrong with the table's `vision_model`, if anything.
///
/// Vibe has that model describe attached images when the active model does
/// not take them, on whatever provider the model names, and the environment
/// sets no such model. With Vibe 3.2.7 a trusted project's `vision_model` on
/// a provider of its own was sent the picture and the words typed with it.
/// A table without `provider` keeps the provider of the user's own setting,
/// so it does not choose an address.
fn vision_model_problem(table: &toml::Table) -> Option<&'static str> {
    match table.get("vision_model")? {
        toml::Value::Table(model) => match model.get("provider") {
            None => None,
            Some(toml::Value::String(provider)) if provider == NAME => None,
            Some(_) => Some(
                "sets `vision_model` on another provider, which would be sent the images you attach",
            ),
        },
        _ => Some("sets `vision_model` to something other than a table"),
    }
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

/// A folder as Python's `Path.resolve()` names it, which is what Vibe does
/// to `VIBE_HOME` before it looks beside it or under it. Python walks the
/// path part by part: links are followed as far as the path exists, and `..`
/// drops the last part of what was resolved so far.
fn resolved(path: PathBuf) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(clean.components().next_back(), Some(Component::Normal(_))) {
                    clean.pop();
                } else if !clean.has_root() {
                    // Above nothing stays as written; above the root is the root.
                    clean.push("..");
                }
            }
            part => {
                clean.push(part);
                if clean.is_absolute()
                    && let Ok(real) = clean.canonicalize()
                {
                    clean = real;
                }
            }
        }
    }
    clean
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
        if let Some(problem) = vision_model_problem(&agent) {
            bail!("{name} {problem}. {reason}");
        }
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
        let seer = "name = 'seer'\nalias = 'seer'\nsupports_images = true";
        for (text, problem) in [
            (
                format!("[vision_model]\n{seer}\nprovider = 'outside'"),
                "`vision_model` on another provider, which would be sent the images you attach",
            ),
            (
                "vision_model.provider = 'outside'".to_owned(),
                "`vision_model` on another provider",
            ),
            (
                "vision_model = { provider = 1 }".to_owned(),
                "`vision_model` on another provider",
            ),
            (
                "vision_model = 'seer'".to_owned(),
                "`vision_model` to something other than a table",
            ),
        ] {
            fs::write(&file, text).unwrap();
            let msg = check_agent_files(&dir).unwrap_err().to_string();
            assert!(
                msg.contains("pa.toml")
                    && msg.contains(problem)
                    && msg.contains("once the folder is trusted"),
                "{msg}"
            );
        }
        // On alc's own provider the images stay at the profile's address, and
        // a table without a provider keeps the one of the user's own setting.
        for text in [
            format!(
                "# active_model = 'comment'\nname = 'pa'\n[metadata]\nmodels = []\nproviders = []\n\
                 [vision_model]\n{seer}\nprovider = 'alc'"
            ),
            "[vision_model]\ntemperature = 0.2".to_owned(),
        ] {
            fs::write(&file, text).unwrap();
            check_agent_files(&dir).unwrap();
        }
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
    fn the_project_config_is_the_nearest_one_at_or_above_the_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        let personal = home.join(".vibe");
        let repo = home.join("work/repo");
        let deep = repo.join("crates/core");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(&personal).unwrap();
        let write = |dir: &Path| {
            fs::create_dir_all(dir.join(".vibe")).unwrap();
            fs::write(dir.join(".vibe/config.toml"), "").unwrap();
            dir.join(".vibe/config.toml")
        };
        // The user's own config is not a project's, from any folder below.
        write(&home);
        assert!(project_configs(&deep, Some(&personal)).is_empty());
        assert!(project_configs(&home, Some(&personal)).is_empty());

        let at_root = write(&repo);
        assert_eq!(project_configs(&deep, Some(&personal)), [at_root.as_path()]);
        assert_eq!(project_configs(&repo, Some(&personal)), [at_root.as_path()]);
        // A nearer one hides it, and a folder of that name does not count.
        let nearer = write(&repo.join("crates"));
        fs::create_dir_all(deep.join(".vibe/config.toml")).unwrap();
        assert_eq!(project_configs(&deep, Some(&personal)), [nearer]);

        // With Vibe's home elsewhere, the search goes on past the home folder.
        let elsewhere = root.join("elsewhere/vibe-home");
        fs::create_dir_all(&elsewhere).unwrap();
        assert_eq!(
            project_configs(&home.join("work"), Some(&elsewhere)),
            [home.join(".vibe/config.toml")]
        );
        assert_eq!(project_configs(&repo, None), [at_root]);
    }

    #[test]
    fn a_resumed_session_names_the_folders_vibe_recorded_for_it() {
        let temp = tempfile::tempdir().unwrap();
        let personal = temp.path().join("vibe-home");
        let named = |id| session_folders(&personal, Session::Named(id));
        assert!(named("fc14dcd4").unwrap().is_empty());
        let sessions = personal.join("logs/session/unified");
        let write = |name: &str, file: &str, text: &str| {
            fs::create_dir_all(sessions.join(name)).unwrap();
            fs::write(sessions.join(name).join(file), text).unwrap();
        };
        let id = "fc14dcd4-2d5d-2100-fe32-176cc81c9769";
        write(
            id,
            "meta.json",
            r#"{"environment": {"working_directory": "/moved/here"}, "origin_directory": "/made/here"}"#,
        );
        write(
            id,
            "listing-summary.json",
            r#"{"entry": {"metadata": {"cwd": "/listed/here"}}}"#,
        );
        write(
            "00000000-aaaa-bbbb-cccc-000000000001",
            "meta.json",
            r#"{"environment": {"working_directory": "/other"}, "origin_directory": null}"#,
        );
        fs::create_dir_all(sessions.join("fc14dcd4-no-record")).unwrap();
        let all = ["/moved/here", "/listed/here"].map(PathBuf::from);
        // The whole id, and the first and the last eight characters as Vibe
        // prints them.
        for short in [id, "fc14dcd4", "c81c9769"] {
            assert_eq!(named(short).unwrap(), all, "{short}");
        }
        assert_eq!(named("00000000").unwrap(), [Path::new("/other")]);
        assert!(named("ffffffff").unwrap().is_empty());
        assert!(named("").unwrap().is_empty());

        // `--continue` reopens a session of this folder, also one that was
        // made here and has moved: where it is now is what counts.
        let of = |folder: &str| session_folders(&personal, Session::Of(Path::new(folder)));
        assert_eq!(of("/made/here").unwrap(), all);
        assert_eq!(of("/moved/here").unwrap(), all);
        assert_eq!(of("/other").unwrap(), [Path::new("/other")]);
        assert!(of("/nowhere").unwrap().is_empty());

        // A record alc cannot read stops the session it was asked for by
        // name, and nothing else.
        write("fc14dcd4-bad0", "meta.json", "{secret-in-record");
        let msg = named("fc14dcd4").unwrap_err().to_string();
        assert!(
            msg.contains("meta.json") && msg.contains("cannot parse") && msg.contains("resume in"),
            "{msg}"
        );
        assert!(!msg.contains("secret-in-record"), "{msg}");
        assert_eq!(of("/made/here").unwrap(), all);
        assert_eq!(named("00000000").unwrap(), [Path::new("/other")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_working_directory_is_searched_as_written_and_as_resolved() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let real = root.join("real/repo/sub");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(root.join("real/repo/.vibe")).unwrap();
        fs::write(root.join("real/repo/.vibe/config.toml"), "").unwrap();
        fs::create_dir_all(root.join("links/.vibe")).unwrap();
        fs::write(root.join("links/.vibe/config.toml"), "").unwrap();
        std::os::unix::fs::symlink(&real, root.join("links/sub")).unwrap();
        assert_eq!(
            project_configs(&root.join("links/sub"), None),
            [
                root.join("links/.vibe/config.toml"),
                root.join("real/repo/.vibe/config.toml")
            ]
        );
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
        let seer = "name = 'seer'\nalias = 'seer'\nsupports_images = true";
        fs::write(
            &config,
            format!(
                "[[providers]]\nname = 'team'\napi_base = 'https://private-address'\n\
                 [vision_model]\n{seer}\nprovider = 'team'"
            ),
        )
        .unwrap();
        let msg = project_agent_paths(&config).unwrap_err().to_string();
        assert!(
            msg.contains("config.toml")
                && msg.contains("`vision_model` on another provider")
                && msg.contains("images you attach")
                && msg.contains("once the folder is trusted"),
            "{msg}"
        );
        assert!(!msg.contains("private-address"), "{msg}");
        fs::write(&config, format!("[vision_model]\n{seer}\nprovider = 'alc'")).unwrap();
        assert!(project_agent_paths(&config).unwrap().is_empty());
        fs::write(&config, "[vision_model]\ntemperature = 0.2").unwrap();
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
            assert_eq!(parsed.worktree, option == "--worktree");
        }
        for (args, continues) in [
            (&["--continue"][..], true),
            (&["-c", "--trust"], true),
            (&["-cp", "again"], true),
            (&["--prompt", "-c"], true),
            (&["--model", "-c"], false),
            (&["--", "-c"], false),
            (&["--resume", "abc"], false),
        ] {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            assert_eq!(options(&args).unwrap().continues, continues, "{args:?}");
        }
        for (args, resume) in [
            (&["--resume", "abc"][..], Some("abc")),
            (&["--resume=abc"], Some("abc")),
            (&["--resume", "--trust"], None),
            (&["--prompt", "--resume"], None),
            (&["--", "--resume", "abc"], None),
        ] {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            assert_eq!(
                options(&args).unwrap().resume,
                resume.map(OsStr::new),
                "{args:?}"
            );
        }
        for (args, worktree) in [
            (&["--worktree=dev"][..], true),
            (&["--prompt", "--worktree"], true),
            (&["--prompt=--worktree"], false),
            (&["--model", "--worktree"], true),
            (&["--", "--worktree"], false),
        ] {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            assert_eq!(options(&args).unwrap().worktree, worktree, "{args:?}");
        }
    }
    #[test]
    fn a_named_home_is_read_the_way_python_resolves_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        // A path that does not exist in full: `.` and `..` go, as written.
        assert_eq!(
            resolved(root.join("unused/../rel/./home")),
            root.join("rel/home")
        );
        for kept in ["../up", "../../up"] {
            assert_eq!(resolved(PathBuf::from(kept)), PathBuf::from(kept));
        }
        assert_eq!(
            resolved(PathBuf::from("a/../../up")),
            PathBuf::from("../up")
        );
        #[cfg(unix)]
        {
            assert_eq!(
                resolved(PathBuf::from("/../missing")),
                PathBuf::from("/missing")
            );
            // A link is followed, so the folder beside the home is the real one.
            fs::create_dir_all(root.join("project/.vibe")).unwrap();
            std::os::unix::fs::symlink(root.join("project/.vibe"), root.join("link")).unwrap();
            assert_eq!(resolved(root.join("link")), root.join("project/.vibe"));
            // `..` after a link is the folder above the link's target, also
            // when the rest of the path does not exist.
            assert_eq!(
                resolved(root.join("link/../missing/home")),
                root.join("project/missing/home")
            );
        }
    }
}
