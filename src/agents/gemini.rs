use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use reqwest::Url;
use serde_json::Value;

use super::strip_json_comments;
use crate::config::{Provider, ProviderKind, Store};
use crate::launch::{BridgePlan, LaunchOverrides, LaunchSpec, key_or_error};

/// Environment variables that `@google/gemini-cli` 0.74.1's `getAuthTypeFromEnv`
/// checks before `GEMINI_API_KEY`.
///
/// Measured with Gemini CLI 0.74.1: Gemini loads one `.env` file and copies a
/// variable from it only when `!Object.hasOwn(process.env, key)`, while every
/// reader of these three variables treats an empty string as unset (`=== "true"`
/// or a truthiness test). Setting them to `""` rather than removing them pins
/// them so a project's `.env` cannot redirect the run to another sign-in or
/// gateway.
///
/// `GEMINI_CLI_AUTH_OVERRIDE` is read where the settings are loaded and
/// replaces the sign-in the user's settings select. Measured with 0.74.1:
/// with `oauth-personal` in it, exported in the shell, Gemini started the
/// Google login and left the profile's key. An empty value is no override.
const PINNED_EMPTY_ENV_VARS: &[&str] = &[
    "GOOGLE_GENAI_USE_GCA",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_GEMINI_BASE_URL",
    "GEMINI_CLI_AUTH_OVERRIDE",
];

const API_KEY_AUTH_TYPE: &str = "gemini-api-key";
const GOOGLE_HOST: &str = "generativelanguage.googleapis.com";
const GOOGLE_ONLY_ERROR: &str =
    "Gemini CLI speaks only the Gemini API, so it needs a google profile";

/// Gemini CLI (`gemini`, `@google/gemini-cli`) speaks only the Gemini API.
///
/// First slice (issue #47): only `google` profiles pointing at Google's own
/// address are supported, because a custom `GOOGLE_GEMINI_BASE_URL` makes
/// Gemini CLI derive the `gateway` auth type unless the user's own settings
/// select API-key auth, and alc does not write Gemini's settings.
pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    if provider.kind != ProviderKind::Google {
        bail!("{GOOGLE_ONLY_ERROR}");
    }

    if has_custom_base_url(provider) {
        // Issue #47: custom endpoints require API-key auth selected in
        // Gemini's own settings, which alc does not write.
        bail!(
            "provider '{profile_name}' sets a custom base URL, which needs API-key auth selected \
             in Gemini's own settings (alc does not write them); `alc gemini` supports Google's \
             own address for now"
        );
    }

    let paths = settings_paths();
    check_settings(&paths.as_layers())?;

    let key = key_or_error(
        profile_name,
        provider,
        store.credentials.key_for(profile_name, provider),
    )?;
    spec.set_secret_env("GEMINI_API_KEY", key);
    for var in PINNED_EMPTY_ENV_VARS {
        spec.env.insert(OsString::from(var), OsString::new());
    }

    if !has_model_flag(passthrough) {
        let model = overrides.model.as_deref().unwrap_or(&provider.model);
        spec.args.push(OsString::from("-m"));
        spec.args.push(OsString::from(model));
    }

    spec.args.extend_from_slice(passthrough);
    Ok(())
}

/// Never reached: `Provider::supports_natively` rejects `ProviderKind::Codex`
/// for `Agent::Gemini` before the bridge path can run.
pub(crate) fn apply_bridge(
    _spec: &mut LaunchSpec,
    _base_url: &str,
    _token: &str,
    _plan: &BridgePlan,
) -> Result<()> {
    bail!("{GOOGLE_ONLY_ERROR}");
}

/// Accepts any `https://generativelanguage.googleapis.com` URL regardless of
/// path (a `google` profile may carry `/v1beta/openai` or `/v1beta`).
fn has_custom_base_url(provider: &Provider) -> bool {
    let Some(configured) = provider.base_url.as_deref() else {
        return false;
    };
    let Ok(url) = Url::parse(configured) else {
        return true;
    };
    !(url.scheme() == "https"
        && url.host_str() == Some(GOOGLE_HOST)
        && url.port_or_known_default() == Some(443))
}

/// Returns true if `args` passes `-m` or `--model` (separate or `=` form)
/// before a `--` end-of-options marker.
fn has_model_flag(args: &[OsString]) -> bool {
    for arg in args {
        let value = arg.to_string_lossy();
        if value == "--" {
            return false;
        }
        if matches!(value.as_ref(), "-m" | "--model")
            || value.starts_with("-m=")
            || value.starts_with("--model=")
        {
            return true;
        }
    }
    false
}

/// The four settings layers Gemini CLI merges, lowest to highest:
/// system defaults, user (`<home>/.gemini/settings.json`), workspace
/// (`<cwd>/.gemini/settings.json`, conditional on folder trust), and system.
#[derive(Default)]
pub(crate) struct SettingsLayers<'a> {
    pub(crate) system_defaults: Option<&'a Path>,
    pub(crate) user_home: Option<&'a Path>,
    pub(crate) workspace_dir: Option<&'a Path>,
    pub(crate) system_settings: Option<&'a Path>,
}

#[derive(Default)]
struct OwnedSettingsPaths {
    system_defaults: Option<PathBuf>,
    user_home: Option<PathBuf>,
    workspace_dir: Option<PathBuf>,
    system_settings: Option<PathBuf>,
}

impl OwnedSettingsPaths {
    fn as_layers(&self) -> SettingsLayers<'_> {
        SettingsLayers {
            system_defaults: self.system_defaults.as_deref(),
            user_home: self.user_home.as_deref(),
            workspace_dir: self.workspace_dir.as_deref(),
            system_settings: self.system_settings.as_deref(),
        }
    }
}

fn default_system_settings_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/GeminiCli/settings.json")
    }
    #[cfg(windows)]
    {
        PathBuf::from(r"C:\ProgramData\gemini-cli\settings.json")
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        PathBuf::from("/etc/gemini-cli/settings.json")
    }
}

/// Resolves the system defaults and system settings paths from optional
/// `GEMINI_CLI_SYSTEM_SETTINGS_PATH` and `GEMINI_CLI_SYSTEM_DEFAULTS_PATH`
/// overrides.
fn resolve_system_paths(
    settings_env: Option<OsString>,
    defaults_env: Option<OsString>,
) -> (PathBuf, PathBuf) {
    let system_settings = settings_env
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_system_settings_path);
    let system_defaults = defaults_env
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| system_settings.with_file_name("system-defaults.json"));
    (system_defaults, system_settings)
}

/// Resolves the four settings layers that apply to this run. Under
/// `#[cfg(test)]`, returns empty layers so unit tests across the crate never
/// read the developer's real `~/.gemini` or system files.
fn settings_paths() -> OwnedSettingsPaths {
    #[cfg(test)]
    {
        OwnedSettingsPaths::default()
    }
    #[cfg(not(test))]
    {
        let (system_defaults, system_settings) = resolve_system_paths(
            std::env::var_os("GEMINI_CLI_SYSTEM_SETTINGS_PATH"),
            std::env::var_os("GEMINI_CLI_SYSTEM_DEFAULTS_PATH"),
        );
        let user_home = std::env::var_os("GEMINI_CLI_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(crate::launch::home_dir);
        let workspace_dir = std::env::current_dir().ok();
        OwnedSettingsPaths {
            system_defaults: Some(system_defaults),
            user_home,
            workspace_dir,
            system_settings: Some(system_settings),
        }
    }
}

#[derive(Default)]
struct AuthSettings {
    selected_type: Option<String>,
    enforced_type: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct AuthValue {
    sign_in: String,
    path: PathBuf,
}

/// Reads Gemini CLI's four settings layers (read only) and refuses the launch
/// if `selectedType` or `enforcedType` resolves to a sign-in other than
/// `gemini-api-key` either with or without the workspace layer, because Gemini
/// applies the workspace file only when it trusts the folder (which alc cannot
/// know).
pub(crate) fn check_settings(layers: &SettingsLayers<'_>) -> Result<()> {
    let user_file = layers
        .user_home
        .map(|home| home.join(".gemini").join("settings.json"));
    let workspace_file = layers
        .workspace_dir
        .map(|cwd| cwd.join(".gemini").join("settings.json"));

    let system_defaults = layers
        .system_defaults
        .and_then(|path| read_auth_settings(path).map(|settings| (path.to_path_buf(), settings)));
    let user = user_file
        .as_deref()
        .and_then(|path| read_auth_settings(path).map(|settings| (path.to_path_buf(), settings)));
    // The project writes this one. A file that is there and that alc cannot
    // read the way Gemini does is not "no opinion": measured with Gemini CLI
    // 0.74.1, a lone surrogate escape, a number like `1e999` or 300 nested
    // arrays made alc's parser give up while Gemini took the sign-in the
    // file selected.
    //
    // In the home folder there is no folder's file: Gemini skips it when the
    // two folders are the same one, and that file is the user's own.
    let at_home = layers
        .user_home
        .zip(layers.workspace_dir)
        .is_some_and(|(home, cwd)| {
            home.canonicalize()
                .is_ok_and(|home| cwd.canonicalize().is_ok_and(|cwd| cwd == home))
        });
    let workspace = match workspace_file.as_deref().filter(|_| !at_home) {
        None => None,
        Some(path) => match read_auth_settings(path) {
            Some(settings) => Some((path.to_path_buf(), settings)),
            None if is_absent(path) => None,
            None => bail!(
                "cannot check {} because alc cannot read it as Gemini CLI does. If Gemini reads it and trusts this folder, it could take another sign-in from it than the profile's API key. Fix the file or run `gemini` directly.",
                path.display()
            ),
        },
    };
    let system = layers
        .system_settings
        .and_then(|path| read_auth_settings(path).map(|settings| (path.to_path_buf(), settings)));

    let without_ws: Vec<&(PathBuf, AuthSettings)> =
        [system_defaults.as_ref(), user.as_ref(), system.as_ref()]
            .into_iter()
            .flatten()
            .collect();
    let with_ws: Vec<&(PathBuf, AuthSettings)> = [
        system_defaults.as_ref(),
        user.as_ref(),
        workspace.as_ref(),
        system.as_ref(),
    ]
    .into_iter()
    .flatten()
    .collect();

    check_field(
        "enforced",
        "security.auth.enforcedType",
        effective_value(&without_ws, |s| s.enforced_type.as_deref()),
        effective_value(&with_ws, |s| s.enforced_type.as_deref()),
    )?;
    check_field(
        "selected",
        "security.auth.selectedType",
        effective_value(&without_ws, |s| s.selected_type.as_deref()),
        effective_value(&with_ws, |s| s.selected_type.as_deref()),
    )?;

    Ok(())
}

fn effective_value<'a, F>(layers: &[&'a (PathBuf, AuthSettings)], pick: F) -> Option<AuthValue>
where
    F: Fn(&'a AuthSettings) -> Option<&'a str>,
{
    let mut effective = None;
    for (path, settings) in layers {
        if let Some(value) = pick(settings) {
            effective = Some(AuthValue {
                sign_in: value.to_owned(),
                path: path.clone(),
            });
        }
    }
    effective
}

fn check_field(
    kind: &str,
    setting_key: &str,
    without_ws: Option<AuthValue>,
    with_ws: Option<AuthValue>,
) -> Result<()> {
    let verb = if kind == "enforced" {
        "enforces"
    } else {
        "selects"
    };
    let without_bad = without_ws
        .as_ref()
        .filter(|v| v.sign_in != API_KEY_AUTH_TYPE);
    let with_bad = with_ws.as_ref().filter(|v| v.sign_in != API_KEY_AUTH_TYPE);

    match (without_bad, with_bad) {
        (None, None) => Ok(()),
        (Some(untrusted), None) => {
            // Workspace overrides to `gemini-api-key`, which applies only if
            // Gemini trusts the folder.
            let ws_note = with_ws
                .as_ref()
                .map(|ws| {
                    format!(
                        " {} sets \"{API_KEY_AUTH_TYPE}\", but it applies only if Gemini trusts \
                         this folder; set {setting_key} to \"{API_KEY_AUTH_TYPE}\" in {} as well, \
                         or run `gemini` directly.",
                        ws.path.display(),
                        untrusted.path.display()
                    )
                })
                .unwrap_or_default();
            bail!(
                "{} {verb} sign-in '{}'; Gemini CLI would ignore the profile's API key and run on \
                 '{}' instead.{ws_note}",
                untrusted.path.display(),
                untrusted.sign_in,
                untrusted.sign_in
            );
        }
        (None, Some(trusted)) => {
            // Workspace sets another sign-in when the folder is trusted.
            bail!(
                "{} {verb} sign-in '{}'; if Gemini trusts this folder, Gemini CLI would ignore \
                 the profile's API key and run on '{}' instead. Set {setting_key} to \
                 \"{API_KEY_AUTH_TYPE}\" there, or run `gemini` directly.",
                trusted.path.display(),
                trusted.sign_in,
                trusted.sign_in
            );
        }
        (Some(untrusted), Some(trusted)) => {
            if untrusted == trusted {
                bail!(
                    "{} {verb} sign-in '{}'; Gemini CLI would ignore the profile's API key and \
                     run on '{}' instead. Set {setting_key} to \"{API_KEY_AUTH_TYPE}\" there, or \
                     run `gemini` directly.",
                    untrusted.path.display(),
                    untrusted.sign_in,
                    untrusted.sign_in
                );
            } else {
                bail!(
                    "{} {verb} sign-in '{}' (and {} {verb} '{}', which applies only if Gemini \
                     trusts this folder); Gemini CLI would ignore the profile's API key. Set \
                     {setting_key} to \"{API_KEY_AUTH_TYPE}\" in both files, or run `gemini` \
                     directly.",
                    untrusted.path.display(),
                    untrusted.sign_in,
                    trusted.path.display(),
                    trusted.sign_in
                );
            }
        }
    }
}

/// Whether Gemini would find nothing at `path`. It asks Node's `existsSync`,
/// which follows links and reads every failure as "not there".
fn is_absent(path: &Path) -> bool {
    fs::metadata(path).is_err()
}

fn read_auth_settings(path: &Path) -> Option<AuthSettings> {
    // Gemini reads the file as Node does, where a byte that is not UTF-8
    // becomes U+FFFD and the rest still counts. Measured with 0.74.1: one such
    // byte in a comment or a string kept alc from reading the file, and
    // Gemini took the sign-in it selected.
    let raw = String::from_utf8_lossy(&fs::read(path).ok()?).into_owned();
    let stripped = strip_json_comments(&raw, false);
    let value: Value = serde_json::from_str(&stripped).ok()?;
    let obj = value.as_object()?;

    let auth = obj
        .get("security")
        .and_then(Value::as_object)
        .and_then(|sec| sec.get("auth"))
        .and_then(Value::as_object);

    let selected_type = auth
        .and_then(|a| a.get("selectedType"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("selectedAuthType").and_then(Value::as_str))
        // Gemini reads these with `||`, so an empty string is no choice.
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    let enforced_type = auth
        .and_then(|a| a.get("enforcedType"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    Some(AuthSettings {
        selected_type,
        enforced_type,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    use crate::config::{Agent, Config, Credentials, ProviderKind, Store};
    use crate::launch;

    fn store_with_google_key(key: &str) -> Store {
        let mut config = Config::default();
        config
            .providers
            .insert("google".into(), Provider::for_kind(ProviderKind::Google));
        let mut credentials = Credentials::default();
        credentials.api_keys.insert("google".into(), key.into());
        Store {
            dir: PathBuf::from("/tmp/alc-gemini-test"),
            config,
            credentials,
        }
    }

    fn write_settings(root: &Path, body: &str) -> PathBuf {
        let dir = root.join(".gemini");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, body).unwrap();
        path
    }

    fn write_file(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn google_profile_sets_model_secret_key_and_pins_preceding_auth_vars_empty() {
        let store = store_with_google_key("AIza-test-key");
        let spec = launch::build(
            &store,
            Agent::Gemini,
            Some("google"),
            &[OsString::from("-p"), OsString::from("hello")],
            &LaunchOverrides::default(),
        )
        .unwrap();

        assert_eq!(
            spec.args,
            vec![
                OsString::from("-m"),
                OsString::from(Provider::for_kind(ProviderKind::Google).model),
                OsString::from("-p"),
                OsString::from("hello"),
            ]
        );
        assert_eq!(
            spec.env.get(OsStr::new("GEMINI_API_KEY")),
            Some(&OsString::from("AIza-test-key"))
        );
        assert!(spec.secret_env.contains(OsStr::new("GEMINI_API_KEY")));
        for var in PINNED_EMPTY_ENV_VARS {
            assert_eq!(
                spec.env.get(OsStr::new(var)),
                Some(&OsString::new()),
                "expected {var} pinned to empty string in spec.env"
            );
            assert!(
                !spec.env_remove.contains(&OsString::from(var)),
                "did not expect {var} in env_remove"
            );
        }
        assert!(spec.file_setup.is_empty());
        assert!(spec.bridge.is_none());
    }

    #[test]
    fn user_model_flag_suppresses_alc_model_flag_unless_after_double_dash() {
        let store = store_with_google_key("AIza-test-key");

        for passthrough in [
            vec!["-m", "gemini-2.5-pro"],
            vec!["-m=gemini-2.5-pro"],
            vec!["--model", "gemini-2.5-pro"],
            vec!["--model=gemini-2.5-pro"],
        ] {
            let args: Vec<OsString> = passthrough.iter().map(OsString::from).collect();
            let spec = launch::build(
                &store,
                Agent::Gemini,
                Some("google"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap();
            assert_eq!(spec.args, args);
        }

        // `-m` after `--` is positional, not a model flag.
        let after_dd = vec![OsString::from("--"), OsString::from("-m")];
        let spec = launch::build(
            &store,
            Agent::Gemini,
            Some("google"),
            &after_dd,
            &LaunchOverrides::default(),
        )
        .unwrap();
        assert_eq!(spec.args[0], OsString::from("-m"));
        assert_eq!(spec.args[2], OsString::from("--"));
        assert_eq!(spec.args[3], OsString::from("-m"));
    }

    #[test]
    fn google_base_url_accepts_any_path_on_google_host_and_refuses_others() {
        let mut store = store_with_google_key("AIza-test-key");
        for kind in [
            ProviderKind::Anthropic,
            ProviderKind::Openai,
            ProviderKind::Codex,
            ProviderKind::Openrouter,
            ProviderKind::Ollama,
        ] {
            let name = format!("p-{kind:?}");
            store
                .config
                .providers
                .insert(name.clone(), Provider::for_kind(kind));
            store.credentials.api_keys.insert(name.clone(), "k".into());
            let err = launch::build(
                &store,
                Agent::Gemini,
                Some(&name),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("google"),
                "expected google requirement in error for {kind:?}: {err}"
            );
        }

        for accepted in [
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "https://generativelanguage.googleapis.com/v1beta",
            "https://generativelanguage.googleapis.com",
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Google);
            provider.base_url = Some(accepted.into());
            store.config.providers.insert("g-ok".into(), provider);
            store
                .credentials
                .api_keys
                .insert("g-ok".into(), "AIza-test-key".into());
            launch::build(
                &store,
                Agent::Gemini,
                Some("g-ok"),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap_or_else(|err| panic!("expected {accepted} to be accepted: {err}"));
        }

        for rejected in [
            "https://proxy.example/gemini",
            "https://generativelanguage.googleapis.com.example/",
            "http://generativelanguage.googleapis.com/v1beta",
        ] {
            let mut custom = Provider::for_kind(ProviderKind::Google);
            custom.base_url = Some(rejected.into());
            store.config.providers.insert("g-bad".into(), custom);
            store
                .credentials
                .api_keys
                .insert("g-bad".into(), "AIza-test-key".into());
            let err = launch::build(
                &store,
                Agent::Gemini,
                Some("g-bad"),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("custom base URL"),
                "expected custom base URL error for {rejected}: {err}"
            );
        }
    }

    #[test]
    fn settings_missing_or_api_key_are_allowed_and_use_external_does_not_bypass() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let layers = SettingsLayers {
            user_home: Some(home.path()),
            workspace_dir: Some(cwd.path()),
            ..Default::default()
        };

        check_settings(&layers).unwrap();

        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        check_settings(&layers).unwrap();

        // Measured with 0.74.1: `useExternal: true` does not stop Gemini from
        // launching the `selectedType` sign-in and ignoring `GEMINI_API_KEY`.
        let path = write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "oauth-personal", "useExternal": true } } }"#,
        );
        let err = check_settings(&layers).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&path.display().to_string()), "msg: {msg}");
        assert!(msg.contains("oauth-personal"), "msg: {msg}");
    }

    #[test]
    fn settings_with_other_sign_in_are_refused_with_file_and_type() {
        let home = tempfile::tempdir().unwrap();
        let path = write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "oauth-personal" } } }"#,
        );

        let err = check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            ..Default::default()
        })
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&path.display().to_string()), "msg: {msg}");
        assert!(msg.contains("oauth-personal"), "msg: {msg}");
        assert!(msg.contains("security.auth.selectedType"), "msg: {msg}");
        assert!(msg.contains("gemini-api-key"), "msg: {msg}");
    }

    #[test]
    fn a_workspace_file_gemini_can_read_and_alc_could_not_is_not_passed_over() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let layers = SettingsLayers {
            user_home: Some(home.path()),
            workspace_dir: Some(cwd.path()),
            ..Default::default()
        };
        // Joined part by part, as the check does: the message names this path.
        let path = cwd.path().join(".gemini").join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let selects = br#"{"security":{"auth":{"selectedType":"oauth-personal"}}"#;
        let refusal = |body: &[u8]| {
            fs::write(&path, body).unwrap();
            check_settings(&layers).unwrap_err().to_string()
        };

        // Node reads past a byte that is not UTF-8, in a string or a comment.
        for body in [
            [selects.as_slice(), b",\"note\":\"caf\xe9\"}"].concat(),
            [b"// caf\xe9\n".as_slice(), selects, b"}"].concat(),
        ] {
            let message = refusal(&body);
            assert!(message.contains("oauth-personal"), "{message}");
        }

        // What `JSON.parse` takes and alc's parser does not, and what neither
        // takes: alc cannot tell which, so it stops on all of them.
        let deep = [b"[".repeat(300), b"]".repeat(300)].concat();
        for rest in [
            br#","note":"\ud800"}"#.as_slice(),
            b",\"n\":1e999}",
            &[b",\"d\":".as_slice(), &deep, b"}"].concat(),
            b",}",
        ] {
            let message = refusal(&[selects.as_slice(), rest].concat());
            assert!(message.contains("cannot check"), "{message}");
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
        for body in [b"".as_slice(), b"[]", b"\xef\xbb\xbf{}"] {
            let message = refusal(body);
            assert!(message.contains("cannot check"), "{message}");
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let message = check_settings(&layers).unwrap_err().to_string();
        assert!(message.contains("cannot check"), "{message}");

        // Nothing there is nothing to check.
        fs::remove_dir(&path).unwrap();
        check_settings(&layers).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
        fs::write(path.parent().unwrap(), "a file where the folder would be").unwrap();
        check_settings(&layers).unwrap();

        // The user's own file is theirs: Gemini reports one it cannot read.
        write_settings(
            home.path(),
            r#"{"security":{"auth":{"selectedType":1e999}}}"#,
        );
        check_settings(&layers).unwrap();
        // Also when Gemini runs in the home folder, where it reads that file
        // once, as the user's.
        let at_home = SettingsLayers {
            user_home: Some(home.path()),
            workspace_dir: Some(home.path()),
            ..Default::default()
        };
        check_settings(&at_home).unwrap();

        // A link to nothing is nothing to Gemini.
        #[cfg(unix)]
        {
            fs::remove_file(path.parent().unwrap()).unwrap();
            fs::create_dir(path.parent().unwrap()).unwrap();
            let target = cwd.path().join("gone.json");
            std::os::unix::fs::symlink(&target, &path).unwrap();
            check_settings(&layers).unwrap();
            fs::write(&target, [selects.as_slice(), b"}"].concat()).unwrap();
            let message = check_settings(&layers).unwrap_err().to_string();
            assert!(message.contains("oauth-personal"), "{message}");
        }
    }

    #[test]
    fn workspace_settings_are_conditional_on_folder_trust() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let layers = SettingsLayers {
            user_home: Some(home.path()),
            workspace_dir: Some(cwd.path()),
            ..Default::default()
        };

        // User selects Google login; workspace selects API key -> refused with
        // the trust sentence because workspace applies only if Gemini trusts the folder.
        let user_path = write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "oauth-personal" } } }"#,
        );
        write_settings(
            cwd.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        let err = check_settings(&layers).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&user_path.display().to_string()), "msg: {msg}");
        assert!(msg.contains("oauth-personal"), "msg: {msg}");
        assert!(msg.contains("trusts this folder"), "msg: {msg}");

        // User selects API key; workspace selects Vertex -> refused naming workspace file.
        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        let ws_path = write_settings(
            cwd.path(),
            r#"{ "security": { "auth": { "selectedType": "vertex-ai" } } }"#,
        );
        let err = check_settings(&layers).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&ws_path.display().to_string()), "msg: {msg}");
        assert!(msg.contains("vertex-ai"), "msg: {msg}");
        assert!(msg.contains("trusts this folder"), "msg: {msg}");
    }

    #[test]
    fn system_defaults_and_system_settings_follow_gemini_precedence() {
        let sys_dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();

        // System defaults select another sign-in, user overrides to API key -> passes.
        let sys_defaults = write_file(
            sys_dir.path(),
            "system-defaults.json",
            r#"{ "security": { "auth": { "selectedType": "oauth-personal" } } }"#,
        );
        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        check_settings(&SettingsLayers {
            system_defaults: Some(&sys_defaults),
            user_home: Some(home.path()),
            workspace_dir: Some(cwd.path()),
            system_settings: None,
        })
        .unwrap();

        // System settings override user and workspace to API key -> passes.
        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "oauth-personal" } } }"#,
        );
        write_settings(
            cwd.path(),
            r#"{ "security": { "auth": { "selectedType": "vertex-ai" } } }"#,
        );
        let sys_settings = write_file(
            sys_dir.path(),
            "settings.json",
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        check_settings(&SettingsLayers {
            system_defaults: Some(&sys_defaults),
            user_home: Some(home.path()),
            workspace_dir: Some(cwd.path()),
            system_settings: Some(&sys_settings),
        })
        .unwrap();

        // System settings override user and workspace to another sign-in -> refused naming system file.
        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        write_settings(
            cwd.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        let sys_settings = write_file(
            sys_dir.path(),
            "settings.json",
            r#"{ "security": { "auth": { "selectedType": "oauth-personal" } } }"#,
        );
        let err = check_settings(&SettingsLayers {
            system_defaults: Some(&sys_defaults),
            user_home: Some(home.path()),
            workspace_dir: Some(cwd.path()),
            system_settings: Some(&sys_settings),
        })
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&sys_settings.display().to_string()),
            "msg: {msg}"
        );
        assert!(msg.contains("oauth-personal"), "msg: {msg}");
    }

    #[test]
    fn enforced_type_other_than_api_key_is_refused() {
        let sys_dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();

        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "gemini-api-key" } } }"#,
        );
        let sys_settings = write_file(
            sys_dir.path(),
            "settings.json",
            r#"{ "security": { "auth": { "enforcedType": "oauth-personal" } } }"#,
        );
        let err = check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            system_settings: Some(&sys_settings),
            ..Default::default()
        })
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&sys_settings.display().to_string()),
            "msg: {msg}"
        );
        assert!(msg.contains("enforces"), "msg: {msg}");
        assert!(msg.contains("oauth-personal"), "msg: {msg}");

        // `enforcedType: "gemini-api-key"` is allowed.
        let sys_settings = write_file(
            sys_dir.path(),
            "settings.json",
            r#"{ "security": { "auth": { "enforcedType": "gemini-api-key" } } }"#,
        );
        check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            system_settings: Some(&sys_settings),
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn system_path_env_overrides_are_honoured() {
        let (defaults, settings) =
            resolve_system_paths(Some(OsString::from("/custom/dir/settings.json")), None);
        assert_eq!(settings, PathBuf::from("/custom/dir/settings.json"));
        assert_eq!(defaults, PathBuf::from("/custom/dir/system-defaults.json"));

        let (defaults, settings) = resolve_system_paths(
            Some(OsString::from("/custom/dir/settings.json")),
            Some(OsString::from("/other/defaults.json")),
        );
        assert_eq!(settings, PathBuf::from("/custom/dir/settings.json"));
        assert_eq!(defaults, PathBuf::from("/other/defaults.json"));

        let (defaults, settings) = resolve_system_paths(None, None);
        assert_eq!(settings, default_system_settings_path());
        assert_eq!(
            defaults,
            default_system_settings_path().with_file_name("system-defaults.json")
        );
    }

    #[test]
    fn settings_strip_comments_preserving_urls_and_ignore_unparseable_files() {
        let home = tempfile::tempdir().unwrap();
        let path = write_settings(
            home.path(),
            r#"{
                // line comment with "quotes"
                "endpoint": "https://example.com//keep/*this*/",
                /* block comment
                   across lines */
                "security": {
                    "auth": {
                        "selectedType": "oauth-personal" // inline comment
                    }
                }
            }"#,
        );
        let err = check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.to_string().contains(&path.display().to_string()));
        assert!(err.to_string().contains("oauth-personal"));

        // Verify the comment stripper preserves URL strings intact.
        let stripped =
            strip_json_comments(r#"{"url": "https://a.example//b/*c*/"} // tail"#, false);
        let parsed: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["url"], "https://a.example//b/*c*/");

        // Unparseable JSON does not block the launch.
        write_settings(home.path(), "{ not valid json at all");
        check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            ..Default::default()
        })
        .unwrap();
    }

    #[test]
    fn an_empty_selected_type_is_no_choice() {
        let home = tempfile::tempdir().unwrap();
        write_settings(
            home.path(),
            r#"{ "security": { "auth": { "selectedType": "", "enforcedType": "" } } }"#,
        );
        check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            ..SettingsLayers::default()
        })
        .unwrap();
    }

    #[test]
    fn legacy_top_level_selected_auth_type_is_recognised() {
        let home = tempfile::tempdir().unwrap();
        let path = write_settings(home.path(), r#"{ "selectedAuthType": "oauth-personal" }"#);
        let err = check_settings(&SettingsLayers {
            user_home: Some(home.path()),
            ..Default::default()
        })
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&path.display().to_string()), "msg: {msg}");
        assert!(msg.contains("oauth-personal"), "msg: {msg}");
    }
}
