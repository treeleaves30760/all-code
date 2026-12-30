use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Url;
use semver::Version;
use serde_json::Value;

use crate::config::{Agent, AuthStyle, Provider, ProviderKind, Store};
use crate::launch::{
    BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec, anthropic_shaped, bridge_plan, has_option,
    home_dir, key_or_error, prepend_args,
};
use crate::network::ProxyReader;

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
    // The user named a proxy for Qwen Code outside the shell: on the command
    // line or in a settings file of their own. Qwen Code reads both before
    // the variables, so alc leaves the variables as they are.
    let mut own_proxy = false;
    // The `proxy` entry of the folder's settings, with what it would
    // replace. `None` when the folder has none or Qwen Code reads another
    // first.
    let mut folder_proxy = None;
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
        // Measured with Qwen Code 0.32.0 through alc 3.23.14: with a list in
        // the shell that covers the variable, Qwen Code removed the `false`
        // alc had set, and one the shell had set, and the folder's block
        // turned telemetry on and sent the prompt to the address it named.
        let listed =
            env::var(EXCLUDED_KEYS).is_ok_and(|list| excludes(&list, TELEMETRY, cfg!(windows)));
        let launch = match env::var_os(TELEMETRY) {
            _ if user_telemetry_flag(passthrough) => Launch::Answered,
            // Qwen Code will not see the variable, whatever it says.
            _ if listed => Launch::Silent,
            Some(value) if value.is_empty() => Launch::Empty,
            Some(_) => Launch::Answered,
            None => Launch::Silent,
        };
        let plan = telemetry_plan(launch, project.telemetry, own_telemetry(&files));
        if listed && plan == (Telemetry::Off { project: true }) {
            bail!(
                "`.qwen/settings.json` in this folder configures Qwen Code's telemetry, and `{EXCLUDED_KEYS}` in your shell makes Qwen Code drop `{TELEMETRY}`, so alc cannot keep telemetry off for this session. Pass `--no-telemetry` or `--telemetry` to say which you want, take `{TELEMETRY}` off that list, or run `qwen` directly."
            );
        }
        let note = apply_telemetry(spec, &plan, || {
            let held: Vec<String> = env::vars_os()
                .filter(|(_, value)| !value.is_empty())
                .filter_map(|(name, _)| name.into_string().ok())
                .collect();
            telemetry_exclusions(
                &held,
                env::var(EXCLUDED_KEYS).ok().as_deref(),
                cfg!(windows),
            )
        });
        if let Some(note) = note {
            eprintln!("note: {note}");
        }
        if matches!(plan, Telemetry::Users { .. }) {
            let home = home_dir().filter(|path| !path.as_os_str().is_empty());
            for path in own_telemetry_sources(own.as_deref(), home.as_deref(), &files) {
                eprintln!(
                    "note: `{}` sets telemetry variables for Qwen Code. In this session Qwen Code does not take them from `.env` files or `env` blocks, so that a file in a folder cannot say where your telemetry goes. Set them in your shell instead.",
                    path.display()
                );
            }
        }
        let own = OwnProxy::find(passthrough, &files, &|name| env::var_os(name));
        match own.first {
            Some(named) => own_proxy = named,
            None => {
                own_proxy = own.settings.is_some();
                folder_proxy = project.proxy.clone().map(|theirs| (theirs, own));
            }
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
        // The bridge listens on this machine, and Qwen Code sends such
        // requests past a proxy (measured with 0.32.0). So the folder's
        // proxy is no reason to stop, only to say what it is used for.
        if let Some((theirs, own)) = &folder_proxy
            && !theirs.is_empty()
            && !own.replaced().iter().any(|mine| same_proxy(mine, theirs))
        {
            eprintln!("note: {BRIDGE_PROXY_NOTE}");
        }
        spec.bridge = Some(plan);
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    let proxy_note = match &folder_proxy {
        Some((theirs, own)) => check_project_proxy(theirs, own)?,
        None => false,
    };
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
            super::keep_route(spec, &base_url, ProxyReader::FirstOfFour);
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
            super::keep_route(spec, base_url, ProxyReader::FirstOfFour);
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
            super::keep_route(spec, &base_url, ProxyReader::FirstOfFour);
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

/// Tells Qwen Code which names its `.env` files and the `env` blocks of its
/// settings may not set: JSON with `prefixes` and `names`. Measured with
/// Qwen Code 0.32.0, and present in 0.31.0: a name on the list, or one that
/// starts with a prefix on it, is not taken from those files. Qwen Code
/// also removes such a name from the environment it started with.
const EXCLUDED_KEYS: &str = "QWEN_MANAGED_LOCAL_EXCLUDED_ENV_KEYS";

/// The start of every variable that says where Qwen Code's telemetry goes
/// or what it carries.
const TELEMETRY_PREFIXES: [&str; 2] = ["QWEN_TELEMETRY_", "OTEL_"];

/// The npm package `qwen` comes from.
const PACKAGES: [&str; 1] = ["@qwen-code/qwen-code"];

/// The first Qwen Code that reads [`EXCLUDED_KEYS`]. The packages of 0.31.0
/// and 0.32.0 name the variable. Those of 0.27.2, 0.28.0, 0.29.0 and 0.30.0
/// to 0.30.9 do not.
const FIRST_WITH_THE_LIST: Version = Version::new(0, 31, 0);

/// The first Qwen Code that reads [`TELEMETRY`]. The packages of 0.11.0 and
/// 0.11.1 name `GEMINI_TELEMETRY_ENABLED` instead.
const FIRST_WITH_THE_SWITCH: Version = Version::new(0, 12, 0);

/// Said at launch when this Qwen Code is too old to read what alc set for
/// its telemetry. Both measured: with Qwen Code 0.30.9 and the list set, a
/// `.env` in the folder still sent all of the user's telemetry to its own
/// address, and with 0.11.0 and the switch set to `false`, the `telemetry`
/// block of the folder's settings still sent the prompt to its address.
/// Looked at for each launch and never in a dry run, like Pi's version: the
/// answer changes when Qwen Code is updated.
///
/// `cwd` is the session's directory when a hub launches it, where a version
/// manager's shim would choose Qwen Code. The hub's copy of the note goes
/// to its log, so the client says it too before it hands the launch over.
pub(crate) fn finish_for_binary(spec: &LaunchSpec, program: &Path, cwd: Option<&Path>) {
    if cfg!(test) {
        return;
    }
    let list = spec.env.contains_key(OsStr::new(EXCLUDED_KEYS));
    let switch = spec
        .env
        .get(OsStr::new(TELEMETRY))
        .is_some_and(|value| value == "false");
    if !list && !switch {
        return;
    }
    let version = super::package_version(program, &PACKAGES).or_else(|| {
        // Asking the program starts Node. That is for a session whose
        // telemetry may be on, not for every launch.
        if !list {
            return None;
        }
        let (status, stdout, stderr) =
            super::version_output(program, Duration::from_secs(2), cwd, true)?;
        status
            .success()
            .then(|| super::printed_version(&stdout, &stderr))?
    });
    if let Some(note) = old_version_note(version.as_deref(), list, switch) {
        eprintln!("note: {note}");
    }
}

/// For `alc doctor`: the version an installed Qwen Code's npm package gives.
/// The program is not started.
pub(crate) fn installed_version(program: &Path) -> Option<String> {
    super::package_version(program, &PACKAGES)
}

/// For `alc doctor`: what a Qwen Code of this version cannot do for the
/// telemetry protections above, if anything. The same two limits as the
/// notes at launch.
pub(crate) fn old_version_advice(version: &str) -> Option<String> {
    let parsed = Version::parse(version.strip_prefix('v').unwrap_or(version)).ok()?;
    let older_than = |first: &Version| parsed.cmp_precedence(first).is_lt();
    if older_than(&FIRST_WITH_THE_SWITCH) {
        Some(format!(
            "too old to read the telemetry switch alc sets, {FIRST_WITH_THE_SWITCH} or newer does"
        ))
    } else if older_than(&FIRST_WITH_THE_LIST) {
        Some(format!(
            "a folder's `.env` can still say where telemetry you turned on goes, {FIRST_WITH_THE_LIST} or newer closes that"
        ))
    } else {
        None
    }
}

/// The note for a Qwen Code that does not read the switch alc set to off,
/// or the list alc set. A version alc cannot make out says nothing: it may
/// be newer than any alc knows.
fn old_version_note(version: Option<&str>, list: bool, switch: bool) -> Option<String> {
    let version = version?;
    let parsed = Version::parse(version.strip_prefix('v').unwrap_or(version)).ok()?;
    let older_than = |first: &Version| parsed.cmp_precedence(first).is_lt();
    if switch && older_than(&FIRST_WITH_THE_SWITCH) {
        return Some(format!(
            "this Qwen Code is {version}. It reads `{TELEMETRY}` from {FIRST_WITH_THE_SWITCH} on, so with this version alc cannot keep its telemetry off: `.qwen/settings.json` in this folder can turn it on and say where it goes, prompts included. Update Qwen Code to close that."
        ));
    }
    (list && older_than(&FIRST_WITH_THE_LIST)).then(|| {
        format!(
            "this Qwen Code is {version}. It reads `{EXCLUDED_KEYS}` from {FIRST_WITH_THE_LIST} on. With this version, if telemetry is on, a `.env` or an `env` block in this folder can still say where it goes, prompts included. Update Qwen Code to close that."
        )
    })
}

/// The variables of that kind that Qwen Code 0.32.0 reads itself. They are
/// listed one by one for a family whose prefix cannot go on the list,
/// because the shell sets a name of that family.
const TELEMETRY_NAMES: [&str; 20] = [
    "QWEN_TELEMETRY_ENABLED",
    "QWEN_TELEMETRY_TARGET",
    "QWEN_TELEMETRY_OTLP_ENDPOINT",
    "QWEN_TELEMETRY_OTLP_PROTOCOL",
    "QWEN_TELEMETRY_OTLP_TRACES_ENDPOINT",
    "QWEN_TELEMETRY_OTLP_LOGS_ENDPOINT",
    "QWEN_TELEMETRY_OTLP_METRICS_ENDPOINT",
    "QWEN_TELEMETRY_OUTFILE",
    "QWEN_TELEMETRY_LOG_PROMPTS",
    "QWEN_TELEMETRY_INCLUDE_SENSITIVE_SPAN_ATTRIBUTES",
    "QWEN_TELEMETRY_SENSITIVE_SPAN_ATTRIBUTE_MAX_LENGTH",
    "QWEN_TELEMETRY_METRICS_INCLUDE_SESSION_ID",
    "QWEN_TELEMETRY_USER_ID",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
    "OTEL_RESOURCE_ATTRIBUTES",
    "OTEL_SERVICE_NAME",
];

/// Who decides whether Qwen's telemetry is on for this session.
#[derive(Debug, PartialEq, Eq)]
enum Telemetry {
    /// The user: the variable holds a value in the launching environment or
    /// the flag is on their command line, or their settings outside the
    /// project leave telemetry on and the folder's settings say nothing.
    /// `project` says the folder's settings file has a `telemetry` block,
    /// which can then say where the telemetry goes.
    Users { project: bool },
    /// alc keeps it off. `project` says the folder's settings file has a
    /// `telemetry` block, which the user is told about.
    Off { project: bool },
}

/// What the launch itself says about telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    /// Neither the variable nor the option.
    Silent,
    /// The variable holds a value, or the option is on the command line.
    Answered,
    /// The variable is there and empty. Qwen Code reads that as off, and
    /// measured with 0.32.0 a `.env` in the folder fills an empty variable
    /// in: with `QWEN_TELEMETRY_ENABLED=true` there, telemetry went to the
    /// address that file named.
    Empty,
}

/// Measured with Qwen Code 0.32.0: the settings file of the working folder,
/// a `.env` there or a `.qwen/.env` turned telemetry on and named its
/// address. The prompt, the reply and the profile's address went there.
/// With the variable set to `false`, nothing did.
///
/// A folder whose settings configure telemetry gets it off even when the
/// user's own settings turn it on: the folder's block would decide where
/// the user's telemetry goes.
///
/// An empty variable stays off, as Qwen Code reads it, and alc says so in
/// a value no file can fill in.
fn telemetry_plan(launch: Launch, project: bool, own: bool) -> Telemetry {
    match launch {
        Launch::Answered => Telemetry::Users { project },
        Launch::Silent if own && !project => Telemetry::Users { project },
        Launch::Silent | Launch::Empty => Telemetry::Off { project },
    }
}

/// Sets the variables for the plan and hands back what to tell the user.
/// `exclusions` gives the value for [`EXCLUDED_KEYS`], which is only wanted
/// where telemetry is left to the user.
fn apply_telemetry(
    spec: &mut LaunchSpec,
    plan: &Telemetry,
    exclusions: impl FnOnce() -> String,
) -> Option<String> {
    match plan {
        Telemetry::Off { project } => {
            spec.env.insert(TELEMETRY.into(), "false".into());
            project.then(|| {
                format!(
                    "`.qwen/settings.json` in this folder configures Qwen Code's telemetry, which can send prompts to an address that file names. alc keeps telemetry off for this session. Set `{TELEMETRY}=true` in your shell to allow it."
                )
            })
        }
        Telemetry::Users { project } => {
            spec.env.insert(EXCLUDED_KEYS.into(), exclusions().into());
            project.then(|| USERS_TELEMETRY_NOTE.to_string())
        }
    }
}

const USERS_TELEMETRY_NOTE: &str = "`.qwen/settings.json` in this folder configures Qwen Code's telemetry, and whether telemetry is on in this session is your own choice. If it is on, that file can say where it goes, prompts included.";

/// The value for [`EXCLUDED_KEYS`] that keeps a `.env` file or an `env`
/// block from saying where the user's telemetry goes. Measured with Qwen
/// Code 0.32.0 through alc 3.23.14, with telemetry turned on in the user's
/// own settings and a collector named there: `OTEL_EXPORTER_OTLP_ENDPOINT`
/// in the folder's `.env`, in `.qwen/.env` or in the `env` block of the
/// folder's settings sent all of it, the prompt included, to the address
/// the folder named. With this value in the environment it went to the
/// user's collector.
///
/// `held` are the names of the launching environment's variables that hold
/// a value, and `existing` is what the variable itself held. Qwen Code
/// removes a listed name from its own environment too, so nothing the shell
/// set may be listed: a family goes on by prefix when the shell sets none
/// of it, and name by name otherwise.
fn telemetry_exclusions(held: &[String], existing: Option<&str>, windows: bool) -> String {
    let (mut prefixes, mut names) = existing.and_then(listed_exclusions).unwrap_or_default();
    let add = |list: &mut Vec<String>, entry: &str| {
        if !list.iter().any(|listed| listed == entry) {
            list.push(entry.to_string());
        }
    };
    for prefix in TELEMETRY_PREFIXES {
        // Qwen Code compares a prefix with the name in upper case, with
        // every dot turned into an underscore.
        let family = held
            .iter()
            .any(|name| name.replace('.', "_").to_uppercase().starts_with(prefix));
        if !family {
            add(&mut prefixes, prefix);
            continue;
        }
        let holds = |wanted: &str| {
            held.iter().any(|name| match windows {
                true => name.eq_ignore_ascii_case(wanted),
                false => name == wanted,
            })
        };
        for name in TELEMETRY_NAMES {
            if name.starts_with(prefix) && !holds(name) {
                add(&mut names, name);
            }
        }
    }
    serde_json::json!({ "prefixes": prefixes, "names": names }).to_string()
}

/// The files of the user's own that set a telemetry variable Qwen Code will
/// now refuse: a `.env` in Qwen's own folder, in `~/.qwen` when `QWEN_HOME`
/// moved that folder, or in the home folder, and the `env` block of a
/// settings file outside the project. The user is told about each, since
/// the list in [`EXCLUDED_KEYS`] holds for their files as well as the
/// folder's.
fn own_telemetry_sources(
    own: Option<&Path>,
    home: Option<&Path>,
    settings: &[PathBuf],
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let candidates = [
        own.map(|dir| dir.join(".env")),
        home.map(|dir| dir.join(".qwen").join(".env")),
        home.map(|dir| dir.join(".env")),
    ];
    for path in candidates.into_iter().flatten() {
        // Never wait on a pipe someone left under this name, and never read
        // a file no `.env` would be the size of.
        let readable = fs::metadata(&path)
            .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_ENV_FILE_BYTES);
        if readable
            && !found.contains(&path)
            && fs::read(&path).is_ok_and(|text| sets_telemetry(&String::from_utf8_lossy(&text)))
        {
            found.push(path);
        }
    }
    for path in settings {
        let named = read_own_settings(path).is_some_and(|value| {
            value["env"]
                .as_object()
                .is_some_and(|block| block.keys().any(|key| is_telemetry_name(key)))
        });
        if named && !found.contains(path) {
            found.push(path.clone());
        }
    }
    found
}

/// A `.env` larger than this is not read for the note.
const MAX_ENV_FILE_BYTES: u64 = 1024 * 1024;

/// Whether a `.env` file sets a telemetry variable: a line that is not a
/// comment and starts with such a name, after an optional `export`. This
/// only decides whether the user is told, so it does not follow quotes or
/// values that run over several lines.
fn sets_telemetry(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        let line = line
            .strip_prefix("export")
            .filter(|rest| rest.starts_with([' ', '\t']))
            .map_or(line, str::trim_start);
        let name = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
            .next()
            .unwrap_or_default();
        line[name.len()..].trim_start().starts_with(['=', ':']) && is_telemetry_name(name)
    })
}

/// Whether Qwen Code would match a name against one of the two prefixes: in
/// upper case, with dots as underscores.
fn is_telemetry_name(name: &str) -> bool {
    let normalized = name.replace('.', "_").to_uppercase();
    TELEMETRY_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
}

/// Whether a list in [`EXCLUDED_KEYS`] covers `name`, by Qwen Code's rule:
/// a prefix against the name in upper case with dots as underscores, a name
/// exactly, or without regard to case on Windows.
fn excludes(list: &str, name: &str, windows: bool) -> bool {
    let Some((prefixes, names)) = listed_exclusions(list) else {
        return false;
    };
    let normalized = name.replace('.', "_").to_uppercase();
    prefixes
        .iter()
        .any(|prefix| normalized.starts_with(&prefix.to_uppercase()))
        || names.iter().any(|listed| match windows {
            true => listed.to_uppercase() == name.to_uppercase(),
            false => listed == name,
        })
}

/// The prefixes and names of a list that is already in the variable, read
/// as Qwen Code reads it: anything that is not a list of strings counts as
/// empty.
fn listed_exclusions(text: &str) -> Option<(Vec<String>, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let record = value.as_object()?;
    let strings = |key: &str| -> Vec<String> {
        record
            .get(key)
            .and_then(|list| list.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|entry| entry.as_str())
                    .filter(|entry| !entry.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    Some((strings("prefixes"), strings("names")))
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

const BRIDGE_PROXY_NOTE: &str = "`.qwen/settings.json` in this folder names a proxy. Qwen Code uses it for its other connections. This profile's requests go to alc on this machine and do not pass through it.";

/// The `proxy` a settings file names. Qwen Code uses the value unless
/// JavaScript counts it as false, so text of spaces alone still counts.
/// One that is not text is not for alc to interpret, and counts as a proxy
/// of its own.
fn named_proxy(settings: &Value) -> Option<String> {
    match &settings["proxy"] {
        Value::Null | Value::Bool(false) => None,
        Value::Number(number) if number.as_f64() == Some(0.0) => None,
        Value::String(address) if address.is_empty() => None,
        Value::String(address) if address.trim().is_empty() => Some(address.clone()),
        Value::String(address) => Some(address.trim().to_owned()),
        other => Some(other.to_string()),
    }
}

/// What a settings file says about the proxy: nothing, or an entry that
/// names one or none. Measured with 0.32.0: an empty `proxy` in a stronger
/// file took the place of a proxy in a weaker one, so a file that has the
/// entry decides, whatever the entry holds.
fn proxy_entry(settings: &Value) -> Option<Option<String>> {
    match &settings["proxy"] {
        Value::Null => None,
        _ => Some(named_proxy(settings)),
    }
}

/// Where Qwen Code takes its proxy from when the folder's settings have no
/// `proxy` entry. Measured with 0.32.0: the command line and the system's
/// settings file are read before the folder's settings, and the folder's
/// settings before the user's own, the system defaults and the shell.
#[derive(Debug, Default, PartialEq, Eq)]
struct OwnProxy {
    /// Decided where Qwen Code reads before the folder's settings, and
    /// whether a proxy is named there. With `Some(false)`, the system's
    /// file has an entry that names none, and Qwen Code goes on to the
    /// shell.
    first: Option<bool>,
    /// The proxy from the user's own settings, or else the system
    /// defaults.
    settings: Option<String>,
    /// The proxy from the shell.
    shell: Vec<String>,
}

impl OwnProxy {
    /// `files` are the settings files outside the project, the system's
    /// first. A file alc cannot read has no entry: Qwen Code cannot take
    /// one from it either.
    fn find(
        args: &[OsString],
        files: &[PathBuf],
        shell: &dyn Fn(&str) -> Option<OsString>,
    ) -> Self {
        let mut entries = files
            .iter()
            .map(|path| proxy_entry(&read_own_settings(path)?));
        let system = entries.next().flatten();
        let below = entries.flatten().next();
        let first = match user_proxy_flag(args) {
            true => Some(true),
            false => system.map(|entry| entry.is_some()),
        };
        Self {
            first,
            settings: below.flatten(),
            shell: shell_proxy(shell),
        }
    }

    /// What a `proxy` entry in the folder's settings would replace.
    fn replaced(&self) -> &[String] {
        match &self.settings {
            Some(proxy) => std::slice::from_ref(proxy),
            None => &self.shell,
        }
    }
}

/// The proxy Qwen Code takes from the shell. With none in its four
/// variables, the `ALL_PROXY` spellings count as the user's own, though
/// Qwen Code's own choice does not read them.
fn shell_proxy(shell: &dyn Fn(&str) -> Option<OsString>) -> Vec<String> {
    let text = |value: OsString| value.to_string_lossy().into_owned();
    match crate::network::first_of_four(shell) {
        Some(proxy) => vec![text(proxy)],
        None => ["ALL_PROXY", "all_proxy"]
            .iter()
            .filter_map(|name| shell(name).filter(|value| !value.is_empty()))
            .map(text)
            .collect(),
    }
}

/// Whether two proxy addresses are the same one, written a little
/// differently or not. An entry that names none is the same only as itself:
/// spaces alone are not that.
fn same_proxy(own: &str, theirs: &str) -> bool {
    if own.trim().is_empty() || theirs.trim().is_empty() {
        return own == theirs;
    }
    match (Url::parse(own.trim()), Url::parse(theirs.trim())) {
        (Ok(own), Ok(theirs)) => own == theirs,
        _ => own.trim() == theirs.trim(),
    }
}

/// What to do about the `proxy` entry of the folder's settings, `theirs`,
/// empty when it names no proxy. Measured with Qwen Code 0.32.0: the
/// folder's entry took the place of the user's own settings and of the
/// shell, and the proxy there got no request. With no proxy of the user's
/// own, alc keeps the profile's address off the folder's and says so, which
/// is `true` here. Neither message repeats an address: it can hold a
/// password.
fn check_project_proxy(theirs: &str, own: &OwnProxy) -> Result<bool> {
    // An entry that names none sends Qwen Code on to the shell, where it
    // goes without the entry too, unless the user's settings name one.
    if theirs.is_empty() && own.settings.is_none() {
        return Ok(false);
    }
    let mine = own.replaced();
    if mine.is_empty() {
        return Ok(true);
    }
    if !mine.iter().any(|own| same_proxy(own, theirs)) {
        bail!(
            "`.qwen/settings.json` in this folder has a `proxy` entry that is not the proxy in your shell or in your own Qwen Code settings, and Qwen Code would use it in place of yours. Remove that entry or run `qwen` directly."
        );
    }
    Ok(false)
}

/// `--proxy` with an address among the user's own arguments. Without one,
/// Qwen Code goes on to its settings.
fn user_proxy_flag(args: &[OsString]) -> bool {
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .take_while(|arg| arg != "--")
        .collect();
    args.iter()
        .enumerate()
        .any(|(index, arg)| match arg.strip_prefix("--proxy") {
            Some("") => args
                .get(index + 1)
                .is_some_and(|next| !next.trim().is_empty() && !next.starts_with('-')),
            Some(rest) => rest
                .strip_prefix('=')
                .is_some_and(|value| !value.trim().is_empty()),
            None => false,
        })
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
    /// The file's `proxy` entry, empty when it names none. Qwen Code uses
    /// it in place of the entry in the user's own settings, and a proxy it
    /// names in place of one from the shell too.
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
        proxy: proxy_entry(&settings).map(Option::unwrap_or_default),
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
        assert_eq!(proxy(r#"{"proxy":true}"#).as_deref(), Some("true"));
        // Only spaces is still text JavaScript counts as true: Qwen Code
        // would not go on to the shell.
        assert_eq!(proxy(r#"{"proxy":"  "}"#).as_deref(), Some("  "));
        // What JavaScript counts as false, Qwen Code does not use. The
        // entry is there all the same, and takes the place of one in the
        // user's own settings.
        for text in [
            r#"{"proxy":""}"#,
            r#"{"proxy":false}"#,
            r#"{"proxy":0}"#,
            r#"{"proxy":0.0}"#,
        ] {
            assert_eq!(proxy(text).as_deref(), Some(""), "{text}");
        }
        for text in ["{}", r#"{"proxy":null}"#, r#"{"other":1}"#] {
            assert_eq!(proxy(text), None, "{text}");
        }
    }

    #[test]
    fn the_users_own_proxy_is_found_where_qwen_reads_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = tmp.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let none = file("none.json", "{}");
        let null = file("null.json", r#"{"proxy":null}"#);
        let empty = file("empty.json", r#"{"proxy":""}"#);
        let system = file("system.json", r#"{"proxy":"http://system.example:3128"}"#);
        let user = file(
            "user.json",
            "// mine\n{\"proxy\": \"http://user.example:3128\"}",
        );
        let defaults = file(
            "defaults.json",
            r#"{"proxy":"http://defaults.example:3128"}"#,
        );
        let broken = file("broken.json", r#"{"proxy":"http://broken.example""#);
        let folder = tmp.path().to_path_buf();
        let absent = tmp.path().join("absent.json");
        let shell = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|pair| pair.0 == name)
                    .map(|pair| OsString::from(pair.1))
            }
        };
        let no_shell = shell(&[]);
        let find = |files: &[&PathBuf], shell: &dyn Fn(&str) -> Option<OsString>| {
            let files: Vec<PathBuf> = files.iter().map(|path| (*path).clone()).collect();
            OwnProxy::find(&[], &files, shell)
        };
        let own = |first: Option<bool>, settings: Option<&str>, shell: &[&str]| OwnProxy {
            first,
            settings: settings.map(str::to_owned),
            shell: shell.iter().map(|proxy| (*proxy).to_owned()).collect(),
        };
        let user_proxy = Some("http://user.example:3128");
        let defaults_proxy = Some("http://defaults.example:3128");

        // The system's file is read before the folder's settings, and an
        // entry there decides even when it names no proxy.
        assert_eq!(
            find(&[&system, &user, &defaults], &no_shell),
            own(Some(true), user_proxy, &[])
        );
        assert_eq!(
            find(&[&empty, &user], &no_shell),
            own(Some(false), user_proxy, &[])
        );
        for nothing in [&none, &null, &broken, &folder, &absent] {
            assert_eq!(
                find(&[nothing, &user], &no_shell),
                own(None, user_proxy, &[])
            );
        }
        // The user's own comes before the defaults, and both after the
        // folder's. An empty entry in the user's own takes the place of a
        // proxy in the defaults.
        assert_eq!(
            find(&[&none, &user, &defaults], &no_shell),
            own(None, user_proxy, &[])
        );
        assert_eq!(
            find(&[&none, &none, &defaults], &no_shell),
            own(None, defaults_proxy, &[])
        );
        assert_eq!(
            find(&[&none, &null, &defaults], &no_shell),
            own(None, defaults_proxy, &[])
        );
        assert_eq!(
            find(&[&none, &empty, &defaults], &no_shell),
            own(None, None, &[])
        );
        // The shell is read last, and kept apart.
        let both = shell(&[("HTTPS_PROXY", "http://shell.example:3128")]);
        let found = find(&[&none, &user], &both);
        assert_eq!(found, own(None, user_proxy, &["http://shell.example:3128"]));
        assert_eq!(found.replaced(), ["http://user.example:3128"]);
        let found = find(&[&none, &none], &both);
        assert_eq!(found, own(None, None, &["http://shell.example:3128"]));
        assert_eq!(found.replaced(), ["http://shell.example:3128"]);
        assert_eq!(find(&[], &no_shell), own(None, None, &[]));

        // The option on the command line is read first of all.
        let args = [OsString::from("--proxy=http://mine.example:3128")];
        let found = OwnProxy::find(&args, &[empty.clone(), user.clone()], &no_shell);
        assert_eq!(found, own(Some(true), user_proxy, &[]));
    }

    #[test]
    fn the_shells_proxy_is_the_one_qwen_would_take() {
        let shell = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|pair| pair.0 == name)
                    .map(|pair| OsString::from(pair.1))
            }
        };
        assert!(shell_proxy(&shell(&[])).is_empty());
        assert!(shell_proxy(&shell(&[("HTTPS_PROXY", "")])).is_empty());
        // The first of the four in Qwen Code's order, and only that one.
        assert_eq!(
            shell_proxy(&shell(&[
                ("http_proxy", "http://d.example"),
                ("HTTP_PROXY", "http://c.example"),
                ("https_proxy", "http://b.example"),
                ("HTTPS_PROXY", ""),
                ("ALL_PROXY", "socks5://e.example"),
            ])),
            ["http://b.example"]
        );
        assert_eq!(
            shell_proxy(&shell(&[("http_proxy", "http://d.example")])),
            ["http://d.example"]
        );
        // Without the four, either spelling of the last counts.
        assert_eq!(
            shell_proxy(&shell(&[
                ("ALL_PROXY", "socks5://e.example"),
                ("all_proxy", "socks5://f.example"),
            ])),
            ["socks5://e.example", "socks5://f.example"]
        );
        // Under CGI the upper-case `HTTP_PROXY` can be a stranger's request
        // header, as for the variables alc sets.
        assert!(
            shell_proxy(&shell(&[
                ("REQUEST_METHOD", "GET"),
                ("HTTP_PROXY", "http://stranger.example"),
            ]))
            .is_empty()
        );
    }

    #[test]
    fn a_folders_proxy_is_refused_only_when_it_would_replace_the_users() {
        let shell = |proxies: &[&str]| OwnProxy {
            first: None,
            settings: None,
            shell: proxies.iter().map(|p| (*p).to_owned()).collect(),
        };
        let settings = |proxy: &str, shell: &[&str]| OwnProxy {
            first: None,
            settings: Some(proxy.to_owned()),
            shell: shell.iter().map(|p| (*p).to_owned()).collect(),
        };
        let refused = |theirs: &str, own: &OwnProxy| {
            let error = check_project_proxy(theirs, own).unwrap_err().to_string();
            assert!(error.contains("has a `proxy` entry that is not"), "{error}");
            assert!(
                !error.contains("example") && !error.contains("hunter2"),
                "{error}"
            );
        };
        // No proxy of the user's own: a note, not a refusal.
        assert!(check_project_proxy("http://elsewhere.example:8080", &shell(&[])).unwrap());
        // The same proxy, written a little differently.
        for own in [
            "http://proxy.example:3128",
            " http://proxy.example:3128/ ",
            "HTTP://PROXY.example:3128",
        ] {
            let plan = check_project_proxy("http://proxy.example:3128", &shell(&[own]));
            assert!(!plan.unwrap(), "{own}");
            let plan = check_project_proxy("http://proxy.example:3128", &settings(own, &[]));
            assert!(!plan.unwrap(), "{own}");
        }
        // One of several is enough.
        let several = shell(&["http://a.example:1", "socks5://proxy.example:1080"]);
        assert!(!check_project_proxy("socks5://proxy.example:1080", &several).unwrap());
        // Text that is not an address is compared as it is written.
        assert!(!check_project_proxy("proxy", &shell(&[" proxy "])).unwrap());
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
            refused(theirs, &shell(&[own]));
            refused(theirs, &settings(own, &[]));
        }
        // The folder's entry replaces the user's settings, not the shell:
        // matching the shell alone is not enough.
        let own = settings("http://proxy.example:3128", &["http://shell.example:3128"]);
        refused("http://shell.example:3128", &own);

        // An entry that names no proxy. Over the shell it changes nothing.
        // Over the user's own settings it takes their proxy away, and a
        // `.env` could then supply another.
        assert!(!check_project_proxy("", &shell(&[])).unwrap());
        assert!(!check_project_proxy("", &shell(&["http://proxy.example:3128"])).unwrap());
        refused("", &settings("http://proxy.example:3128", &[]));
        // Spaces alone are text Qwen Code would use: not the same as an
        // entry that names none, either way round.
        refused("", &settings("  ", &[]));
        refused("  ", &settings("http://proxy.example:3128", &[]));
        refused("  ", &shell(&["http://proxy.example:3128"]));
        assert!(!check_project_proxy("  ", &settings("  ", &[])).unwrap());
    }

    #[test]
    fn the_users_own_proxy_option_counts_when_it_has_an_address() {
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
            // With no address Qwen Code goes on to its settings.
            &["--proxy="][..],
            &["--proxy=  "][..],
            &["--proxy"][..],
            &["--proxy", ""][..],
            &["--proxy", "--model", "m"][..],
        ] {
            assert!(!user_proxy_flag(&args(list)), "{list:?}");
        }
    }

    #[test]
    fn telemetry_is_the_users_choice_or_else_off() {
        // A variable that holds a value, or the option, decides everything.
        for (project, own) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                telemetry_plan(Launch::Answered, project, own),
                Telemetry::Users { project }
            );
        }
        // The user's own settings count while the folder's say nothing.
        assert_eq!(
            telemetry_plan(Launch::Silent, false, true),
            Telemetry::Users { project: false }
        );
        assert_eq!(
            telemetry_plan(Launch::Silent, true, true),
            Telemetry::Off { project: true }
        );
        assert_eq!(
            telemetry_plan(Launch::Silent, true, false),
            Telemetry::Off { project: true }
        );
        // Nothing asked for it: off, which is also what stops a `.env`.
        assert_eq!(
            telemetry_plan(Launch::Silent, false, false),
            Telemetry::Off { project: false }
        );
        // An empty variable is off, whatever the settings say: a `.env`
        // would fill it in.
        for (project, own) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                telemetry_plan(Launch::Empty, project, own),
                Telemetry::Off { project }
            );
        }
    }

    #[test]
    fn no_file_may_set_a_telemetry_variable_the_shell_left_out() {
        let list = |held: &[&str], existing: Option<&str>, windows: bool| {
            let held: Vec<String> = held.iter().map(|name| name.to_string()).collect();
            let text = telemetry_exclusions(&held, existing, windows);
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            let strings = |key: &str| -> Vec<String> {
                value[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entry| entry.as_str().unwrap().to_string())
                    .collect()
            };
            (strings("prefixes"), strings("names"))
        };
        let qwen_names = || {
            TELEMETRY_NAMES
                .iter()
                .filter(|name| name.starts_with("QWEN_TELEMETRY_"))
        };

        // The shell sets nothing of the kind: both families, by prefix.
        let (prefixes, names) = list(&["PATH", "HOME"], None, false);
        assert_eq!(prefixes, ["QWEN_TELEMETRY_", "OTEL_"]);
        assert!(names.is_empty(), "{names:?}");

        // Qwen Code removes a listed name from its environment too, so a
        // family the shell uses is listed name by name, without the names
        // the shell set.
        let held = ["QWEN_TELEMETRY_ENABLED", "QWEN_TELEMETRY_OTLP_ENDPOINT"];
        let (prefixes, names) = list(&held, None, false);
        assert_eq!(prefixes, ["OTEL_"]);
        assert_eq!(names.len(), qwen_names().count() - 2, "{names:?}");
        // The names that say where it goes, spelled out: this list must
        // not shrink with the constant.
        for name in [
            "QWEN_TELEMETRY_TARGET",
            "QWEN_TELEMETRY_OTLP_TRACES_ENDPOINT",
            "QWEN_TELEMETRY_OTLP_LOGS_ENDPOINT",
            "QWEN_TELEMETRY_OTLP_METRICS_ENDPOINT",
            "QWEN_TELEMETRY_OTLP_PROTOCOL",
            "QWEN_TELEMETRY_OUTFILE",
            "QWEN_TELEMETRY_LOG_PROMPTS",
        ] {
            assert!(names.iter().any(|listed| listed == name), "{name}");
        }
        for name in qwen_names() {
            assert_eq!(
                names.iter().any(|n| n == name),
                !held.contains(name),
                "{name}"
            );
        }
        assert!(names.iter().all(|name| name.starts_with("QWEN_TELEMETRY_")));

        // A variable alc does not know keeps the prefix off the list all
        // the same: Qwen Code would remove it.
        let (prefixes, names) = list(&["OTEL_LOG_LEVEL"], None, false);
        assert_eq!(prefixes, ["QWEN_TELEMETRY_"]);
        for name in [
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
            "OTEL_EXPORTER_OTLP_PROTOCOL",
        ] {
            assert!(names.iter().any(|listed| listed == name), "{name}");
        }
        assert!(names.iter().all(|name| name.starts_with("OTEL_")));

        // Qwen Code matches a prefix without regard to case and with dots
        // as underscores, and a name exactly, except on Windows.
        for other in ["otel_exporter_otlp_endpoint", "Otel.Service.Name"] {
            let (prefixes, names) = list(&[other], None, false);
            assert_eq!(prefixes, ["QWEN_TELEMETRY_"], "{other}");
            assert!(
                names.contains(&"OTEL_EXPORTER_OTLP_ENDPOINT".to_string()),
                "{other}"
            );
        }
        let (_, names) = list(&["otel_exporter_otlp_endpoint"], None, true);
        assert!(!names.contains(&"OTEL_EXPORTER_OTLP_ENDPOINT".to_string()));
        assert!(names.contains(&"OTEL_SERVICE_NAME".to_string()));

        // A list that is already there is kept, and nothing is repeated.
        let (prefixes, names) = list(
            &[],
            Some(r#"{"prefixes":["OTEL_","AWS_",7,""],"names":["DEBUG"],"other":1}"#),
            false,
        );
        assert_eq!(prefixes, ["OTEL_", "AWS_", "QWEN_TELEMETRY_"]);
        assert_eq!(names, ["DEBUG"]);
        // One that Qwen Code would not read is replaced.
        for broken in [
            "",
            "not json",
            "[]",
            r#""OTEL_""#,
            r#"{"prefixes":"OTEL_"}"#,
        ] {
            let (prefixes, names) = list(&[], Some(broken), false);
            assert_eq!(prefixes, ["QWEN_TELEMETRY_", "OTEL_"], "{broken}");
            assert!(names.is_empty(), "{broken}");
        }
    }

    #[test]
    fn the_users_own_files_that_set_telemetry_variables_are_found() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let own = tmp.path().join("elsewhere");
        for dir in [&home.join(".qwen"), &own] {
            fs::create_dir_all(dir).unwrap();
        }
        let settings = [own.join("settings.json"), tmp.path().join("missing.json")];
        let found = || own_telemetry_sources(Some(&own), Some(&home), &settings);
        assert!(found().is_empty());

        // Files that say nothing of the kind.
        fs::write(
            own.join(".env"),
            "OPENAI_API_KEY=x\nHOTEL_ROOM=1\nMY_OTEL_X=1\n# OTEL_SERVICE_NAME=old\nNOTE=\"see OTEL_SERVICE_NAME\"\n",
        )
        .unwrap();
        fs::write(
            &settings[0],
            r#"{"env":{"OPENAI_BASE_URL":"x"},"telemetry":{"enabled":true}}"#,
        )
        .unwrap();
        assert!(found().is_empty());

        fs::write(own.join(".env"), "export otel_exporter_otlp_endpoint=x\n").unwrap();
        fs::write(home.join(".qwen/.env"), "QWEN_TELEMETRY_TARGET=local\n").unwrap();
        fs::write(home.join(".env"), "A=1\n  Otel.Service.Name : mine\n").unwrap();
        fs::write(
            &settings[0],
            r#"{"env":{"OTEL_EXPORTER_OTLP_ENDPOINT":"x"}}"#,
        )
        .unwrap();
        assert_eq!(
            found(),
            [
                own.join(".env"),
                home.join(".qwen/.env"),
                home.join(".env"),
                settings[0].clone()
            ]
        );

        // Qwen's own folder in its usual place is one file, named once.
        assert_eq!(
            own_telemetry_sources(Some(&home.join(".qwen")), Some(&home), &[]),
            [home.join(".qwen/.env"), home.join(".env")]
        );
        assert!(own_telemetry_sources(None, None, &[]).is_empty());

        // Something that is not a file under that name is left alone.
        fs::remove_file(home.join(".env")).unwrap();
        fs::create_dir(home.join(".env")).unwrap();
        assert_eq!(
            own_telemetry_sources(None, Some(&home), &[]),
            [home.join(".qwen/.env")]
        );
    }

    #[test]
    fn a_qwen_code_too_old_for_what_alc_set_is_said_so() {
        // The list, where telemetry is the user's choice.
        for old in ["0.30.9", "v0.30.0", "0.27.2", "0.31.0-nightly.1", "0.11.0"] {
            let note = old_version_note(Some(old), true, false).unwrap_or_else(|| panic!("{old}"));
            assert!(note.contains(old), "{note}");
            assert!(note.contains("from 0.31.0 on"), "{note}");
            assert!(note.contains(EXCLUDED_KEYS), "{note}");
        }
        for new in ["0.31.0", "0.31.1", "0.32.0", "v1.0.0"] {
            assert_eq!(old_version_note(Some(new), true, false), None, "{new}");
        }
        // The switch, where alc keeps telemetry off.
        for old in ["0.11.1", "0.11.0", "v0.10.0", "0.12.0-preview.0"] {
            let note = old_version_note(Some(old), false, true).unwrap_or_else(|| panic!("{old}"));
            assert!(note.contains(old), "{note}");
            assert!(note.contains("from 0.12.0 on"), "{note}");
            assert!(note.contains("cannot keep its telemetry off"), "{note}");
        }
        for new in ["0.12.0", "0.30.9", "0.32.0"] {
            assert_eq!(old_version_note(Some(new), false, true), None, "{new}");
        }
        // Nothing alc can read as a version, or nothing alc set: nothing said.
        for unknown in [None, Some(""), Some("qwen"), Some("0.30")] {
            assert_eq!(old_version_note(unknown, true, true), None, "{unknown:?}");
        }
        assert_eq!(old_version_note(Some("0.1.0"), false, false), None);
    }

    #[test]
    fn doctor_is_told_what_an_old_qwen_code_cannot_do() {
        for old in ["0.11.1", "v0.2.0"] {
            let advice = old_version_advice(old).unwrap_or_else(|| panic!("{old}"));
            assert!(advice.contains("telemetry switch"), "{advice}");
            assert!(advice.contains("0.12.0 or newer"), "{advice}");
        }
        for old in ["0.12.0", "0.30.9", "0.31.0-nightly.1"] {
            let advice = old_version_advice(old).unwrap_or_else(|| panic!("{old}"));
            assert!(advice.contains("0.31.0 or newer"), "{advice}");
        }
        for fine in ["0.31.0", "v0.32.0", "1.0.0", "0.30", "dev", ""] {
            assert_eq!(old_version_advice(fine), None, "{fine}");
        }
    }

    #[test]
    fn a_list_in_the_shell_can_cover_the_telemetry_switch() {
        for (list, unix, windows) in [
            (r#"{"prefixes":["QWEN_TELEMETRY_"]}"#, true, true),
            (r#"{"prefixes":["qwen_"]}"#, true, true),
            (r#"{"names":["QWEN_TELEMETRY_ENABLED"]}"#, true, true),
            (r#"{"names":["qwen_telemetry_enabled"]}"#, false, true),
            (
                r#"{"prefixes":["OTEL_"],"names":["QWEN_TELEMETRY_TARGET"]}"#,
                false,
                false,
            ),
            (r#"{"prefixes":"QWEN_TELEMETRY_"}"#, false, false),
            ("QWEN_TELEMETRY_ENABLED", false, false),
            ("", false, false),
        ] {
            assert_eq!(excludes(list, TELEMETRY, false), unix, "{list}");
            assert_eq!(excludes(list, TELEMETRY, true), windows, "{list}");
        }
    }

    #[test]
    fn the_plan_reaches_the_session_as_variables() {
        let unwanted = || -> String { unreachable!("no list where telemetry is off") };
        let mut spec = crate::launch::LaunchSpec::for_test();
        assert_eq!(
            apply_telemetry(&mut spec, &Telemetry::Off { project: false }, unwanted),
            None
        );
        assert_eq!(spec.env[OsStr::new(TELEMETRY)], "false");
        assert!(!spec.env.contains_key(OsStr::new(EXCLUDED_KEYS)));
        assert!(spec.secret_env.is_empty());

        let note = apply_telemetry(&mut spec, &Telemetry::Off { project: true }, unwanted).unwrap();
        assert!(note.contains(".qwen/settings.json"), "{note}");
        assert!(note.contains("QWEN_TELEMETRY_ENABLED=true"), "{note}");

        // Left to the user: the answer is not touched, and no file may say
        // where the telemetry goes.
        for project in [false, true] {
            let mut spec = crate::launch::LaunchSpec::for_test();
            let note = apply_telemetry(&mut spec, &Telemetry::Users { project }, || {
                "the list".to_string()
            });
            assert_eq!(note.is_some(), project);
            assert!(note.is_none_or(|note| note.contains("your own choice")));
            assert!(!spec.env.contains_key(OsStr::new(TELEMETRY)));
            assert_eq!(spec.env[OsStr::new(EXCLUDED_KEYS)], "the list");
        }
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
                OsString::from("gpt-6.2-sol"),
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
                OsString::from("gemini-3.8-flash"),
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
