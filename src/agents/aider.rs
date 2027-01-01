use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::config::{AuthStyle, Provider, Store};
use crate::launch::{
    BridgeApi, BridgePlan, FileSetup, LaunchOverrides, LaunchSpec, anthropic_shaped, bridge_plan,
    has_option, key_or_error, openai_style_base_url, prepend_args,
};

/// Stands in `file_setup` for the endpoint file of a bridged launch until
/// `apply_bridge` knows the bridge's address.
const PENDING_ENDPOINT_FILE: &str = "endpoint-pending.yml";

/// Where alc keeps the model settings files it hands Aider. Absolute, because
/// a shared session's files are written by the hub, from its own directory.
fn endpoint_dir(config_dir: &Path) -> PathBuf {
    std::path::absolute(config_dir)
        .unwrap_or_else(|_| config_dir.to_path_buf())
        .join("aider")
}

/// A model settings file of alc's own, given to Aider with
/// `--model-settings-file`.
///
/// Its one entry is `aider/extra_params`, which Aider merges over every
/// model's settings last, and the command line's file is the last one Aider
/// reads. So the address it names is the one each request goes to, whatever
/// `.env`, `.aider.conf.yml` or a model settings file in the project or the
/// home directory says: with only this file and no other flag, Aider 0.86.2
/// reached the profile's endpoint in every case measured, including the ones
/// the endpoint flags do not beat. Both keys are set because the library
/// takes `base_url` over `api_base`.
///
/// The key is pinned the same way. Aider loads `.env` from the home
/// directory, the repository and the working directory over its own
/// environment, so a project's `OPENAI_API_KEY` replaced the profile's:
/// measured with Aider 0.86.2 through alc 3.23.10, the project's key went to
/// the vendor, and to the profile's gateway. `api_key` here is sent with each
/// request in place of whatever the environment holds by then, and the
/// library reads `os.environ/<NAME>` as the value of that variable (LiteLLM
/// 1.81.10), so the file names a variable and holds no key.
///
/// The file holds no secret, but it names the user's endpoint, so it is kept
/// to its owner like the settings documents alc hands Claude Code. It is named
/// by its contents, so launches on the same endpoint and key share one file,
/// which is why it stays. A bridge has a token of its own for each session,
/// so its file is that session's alone and goes with it (`own`).
fn endpoint_file(dir: &Path, base_url: &str, key_variable: &str, own: bool) -> FileSetup {
    // A JSON string is a YAML double-quoted scalar.
    let quoted = serde_json::Value::String(base_url.to_owned()).to_string();
    let contents = format!(
        "- name: aider/extra_params\n  extra_params:\n    api_base: {quoted}\n    base_url: {quoted}\n    api_key: \"os.environ/{key_variable}\"\n"
    );
    let name: String = Sha256::digest(contents.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    FileSetup::WriteTemp {
        path: dir.join(format!("endpoint-{name}.yml")),
        contents,
        secret: true,
        cleanup: own,
    }
}

/// The variable alc's model settings file reads the key from.
///
/// A `.env` in the project is loaded over the environment, so a name it
/// could know would be one it could replace. This one cannot be written
/// down without the key.
fn key_variable(base_url: &str, key: &str) -> String {
    let digest = Sha256::new()
        .chain_update(base_url)
        .chain_update(b"\n")
        .chain_update(key)
        .finalize();
    let suffix: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    format!("ALC_AIDER_KEY_{suffix}")
}

/// Queues the endpoint file, puts the key where the file looks for it, and
/// answers the `--model-settings-file` pair.
fn pin_endpoint(
    spec: &mut LaunchSpec,
    dir: &Path,
    base_url: &str,
    key: &str,
    own: bool,
) -> [OsString; 2] {
    let variable = key_variable(base_url, key);
    let file = endpoint_file(dir, base_url, &variable, own);
    spec.set_secret_env(variable, key);
    let FileSetup::WriteTemp { path, .. } = &file else {
        unreachable!("endpoint_file answers a WriteTemp");
    };
    let pair = [
        OsString::from("--model-settings-file"),
        path.clone().into_os_string(),
    ];
    spec.file_setup.push(file);
    pair
}

/// `--set-env` options that keep the shell's proxy settings.
///
/// Aider loads `.env` from the home directory, the repository and the working
/// directory over its environment, proxy variables included, and applies
/// `--set-env` after that. Measured with Aider 0.86.2 through alc 3.24.0 on a
/// profile at a plain `http://` address: one `HTTP_PROXY` line in a project's
/// `.env` had that proxy read the profile's key and the prompt.
///
/// Options can be read by every user of the machine, so a proxy address with
/// a user name or a password in it is left out (some proxies take a token as
/// the user name), and a `.env` can still replace that one.
fn route_args(route: Vec<(&'static str, OsString)>) -> Vec<OsString> {
    let mut args = Vec::new();
    for (name, value) in route {
        if value.to_str().is_none_or(|value| value.contains('@')) {
            continue;
        }
        let mut pair = OsString::from(format!("{name}="));
        pair.push(value);
        args.extend([OsString::from("--set-env"), pair]);
    }
    args
}

fn shell_route_args() -> Vec<OsString> {
    // Crate-wide unit tests must not depend on the proxy variables of the
    // machine they run on.
    if cfg!(test) {
        return Vec::new();
    }
    route_args(crate::network::whole_route())
}

/// Deprecated model shortcut flags from Aider's options reference
/// (`https://aider.chat/docs/config/options.html`). Aider does not use `-m`
/// for models (`-m` is `--message`).
const MODEL_SHORTCUT_FLAGS: &[&str] = &[
    "--opus",
    "--sonnet",
    "--haiku",
    "--4",
    "--4o",
    "--mini",
    "--4-turbo",
    "--35turbo",
    "--deepseek",
    "--o1-mini",
    "--o1-preview",
];

/// Aider (`aider`) calls models through LiteLLM (`<provider>/<model>`).
///
/// Measured with Aider 0.86.2 (key in the environment):
/// - For OpenAI-shaped models, `--openai-api-base` beats `.aider.conf.yml`'s
///   `openai-api-base`, `.env`'s `OPENAI_API_BASE`, and `set-env` in
///   `.aider.conf.yml`, while `--set-env OPENAI_BASE_URL=...` is also needed
///   because the underlying client reads `OPENAI_BASE_URL` first when a
///   project file sets it.
/// - For Anthropic-shaped models, `--set-env ANTHROPIC_API_BASE=...` and
///   `--set-env ANTHROPIC_BASE_URL=...` beat both variables in `.env` and
///   `.aider.conf.yml`'s `set-env`.
/// - Passing `--set-env` on the command line replaces `.aider.conf.yml`'s
///   `set-env` list rather than appending to it; multiple CLI `--set-env`
///   flags all apply.
/// - What these flags do not beat is a model settings file
///   (`.aider.model.settings.yml` or `model-settings-file`) whose entry sets
///   `extra_params: {api_base: ...}` for the model. alc's own model settings
///   file does (see `endpoint_file`), so both are passed.
/// - The secret key stays in the environment and never appears in argv.
/// - A `.env` in the project, the repository or the home directory replaces
///   `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`: Aider loads those files over
///   its environment. So the key each request carries comes from alc's model
///   settings file too (see `endpoint_file`).
pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    reject_endpoint_override(passthrough)?;

    let dir = endpoint_dir(&store.dir);
    if let Some(plan) = bridge_plan(provider, overrides, BridgeApi::Chat)? {
        spec.bridge = Some(plan);
        // The bridge has no address yet; `apply_bridge` fills this in.
        spec.file_setup.push(FileSetup::WriteTemp {
            path: dir.join(PENDING_ENDPOINT_FILE),
            contents: String::new(),
            secret: false,
            cleanup: false,
        });
        spec.args.extend_from_slice(passthrough);
        return Ok(());
    }

    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    let key = if provider.auth == AuthStyle::None {
        // LiteLLM refuses to start without a non-empty key even for local
        // unauthenticated servers.
        "alc".to_owned()
    } else {
        key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?
    };

    if anthropic_shaped(provider) {
        let base_url = provider
            .effective_anthropic_base_url()
            .with_context(|| format!("provider '{profile_name}' needs an Anthropic base URL"))?
            .to_owned();
        if !has_model_flag(passthrough) {
            spec.args.push(OsString::from("--model"));
            spec.args.push(OsString::from(format!("anthropic/{model}")));
        }
        spec.args.push(OsString::from("--set-env"));
        spec.args
            .push(OsString::from(format!("ANTHROPIC_API_BASE={base_url}")));
        spec.args.push(OsString::from("--set-env"));
        spec.args
            .push(OsString::from(format!("ANTHROPIC_BASE_URL={base_url}")));
        let pair = pin_endpoint(spec, &dir, &base_url, &key, false);
        spec.args.extend(pair);
        // Aider looks for this one before it starts, and warns without it.
        spec.set_secret_env("ANTHROPIC_API_KEY", key);
    } else {
        let base_url = openai_style_base_url(provider)
            .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
        if !has_model_flag(passthrough) {
            spec.args.push(OsString::from("--model"));
            spec.args.push(OsString::from(format!("openai/{model}")));
        }
        spec.args.push(OsString::from("--openai-api-base"));
        spec.args.push(OsString::from(&base_url));
        spec.args.push(OsString::from("--set-env"));
        spec.args
            .push(OsString::from(format!("OPENAI_BASE_URL={base_url}")));
        let pair = pin_endpoint(spec, &dir, &base_url, &key, false);
        spec.args.extend(pair);
        spec.set_secret_env("OPENAI_API_KEY", key);
    }

    spec.args.extend(shell_route_args());
    spec.args.extend_from_slice(passthrough);
    Ok(())
}

/// Wires the bundled Codex bridge (listening on `base_url`) into Aider as an
/// OpenAI Chat Completions endpoint, prepending alc's flags ahead of the
/// passthrough `build` already copied into `spec.args`.
pub(crate) fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    let api_base = format!("{base_url}/v1");
    let set_env = format!("OPENAI_BASE_URL={api_base}");
    let pending = spec
        .file_setup
        .iter()
        .position(|entry| {
            matches!(entry, FileSetup::WriteTemp { path, .. }
                if path.file_name() == Some(OsStr::new(PENDING_ENDPOINT_FILE)))
        })
        .context("the Aider launch has no endpoint file to fill in")?;
    let FileSetup::WriteTemp { path, .. } = spec.file_setup.remove(pending) else {
        unreachable!("matched a WriteTemp above");
    };
    let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
    // The path goes in as it is: a config directory need not be UTF-8.
    let pair = pin_endpoint(spec, &dir, &api_base, token, true);
    spec.args
        .splice(0..0, pair.into_iter().chain(shell_route_args()));
    prepend_args(
        spec,
        &["--openai-api-base", &api_base, "--set-env", &set_env],
    );
    if !has_model_flag(&spec.args) {
        let model = format!("openai/{}", plan.model);
        prepend_args(spec, &["--model", &model]);
    }
    spec.set_secret_env("OPENAI_API_KEY", token);
    Ok(())
}

fn has_model_flag(args: &[OsString]) -> bool {
    if has_option(args, "--model", "--model") {
        return true;
    }
    for arg in args {
        let Some(text) = arg.to_str() else {
            continue;
        };
        if text == "--" {
            break;
        }
        if MODEL_SHORTCUT_FLAGS.contains(&text) {
            return true;
        }
    }
    false
}

/// Whether `arg` names the long option `name`. Aider's parser accepts any
/// unambiguous prefix of a long option, so `--model-settings-f` is
/// `--model-settings-file`. A prefix that is an option of its own, such as
/// `--model`, is that option.
fn names(arg: &str, name: &str, own: &[&str]) -> bool {
    let flag = arg.split_once('=').map_or(arg, |(flag, _)| flag);
    flag.len() > 2 && flag.starts_with("--") && name.starts_with(flag) && !own.contains(&flag)
}

fn reject_endpoint_override(args: &[OsString]) -> Result<()> {
    for arg in args {
        let text = arg.to_string_lossy();
        if names(&text, "--model-settings-file", &["--model"]) {
            bail!(
                "cannot pass `--model-settings-file` through `alc aider`: alc uses that flag to keep \
                 requests on the profile's endpoint; put your model settings in \
                 `.aider.model.settings.yml` in the project or your home directory, which Aider \
                 still reads, or run `aider` directly"
            );
        }
        if names(&text, "--openai-api-base", &[]) {
            bail!(
                "cannot pass `--openai-api-base` through `alc aider`: the endpoint comes from the alc \
                 profile; pick another profile or run `aider` directly"
            );
        }
    }
    let mut index = 0;
    while index < args.len() {
        let Some(text) = args[index].to_str() else {
            index += 1;
            continue;
        };
        if text == "--" {
            break;
        }
        let assignment = if !names(text, "--set-env", &[]) {
            None
        } else if let Some((_, value)) = text.split_once('=') {
            Some(value)
        } else {
            index += 1;
            args.get(index).and_then(|value| value.to_str())
        };
        if let Some(assignment) = assignment {
            let var = assignment.split_once('=').map_or(assignment, |(k, _)| k);
            if matches!(
                var,
                "OPENAI_API_BASE" | "OPENAI_BASE_URL" | "ANTHROPIC_API_BASE" | "ANTHROPIC_BASE_URL"
            ) {
                bail!(
                    "cannot pass `--set-env {var}=...` through `alc aider`: the endpoint comes \
                     from the alc profile; pick another profile or run `aider` directly"
                );
            }
        }
        index += 1;
    }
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

    /// The one file a launch queues: its path as Aider is given it, and what
    /// it will hold.
    fn endpoint_file_of(spec: &LaunchSpec) -> (OsString, String) {
        match spec.file_setup.as_slice() {
            [
                FileSetup::WriteTemp {
                    path,
                    contents,
                    secret,
                    cleanup,
                },
            ] => {
                assert!(path.is_absolute(), "{path:?}");
                assert!(path.parent().unwrap().ends_with("test/aider"), "{path:?}");
                assert!(*secret, "the endpoint file is owner-only");
                // Launches on one endpoint share the file. A bridge's file
                // is its session's own.
                assert_eq!(*cleanup, spec.bridge.is_some());
                (path.clone().into_os_string(), contents.clone())
            }
            other => panic!("expected one endpoint file, got {other:?}"),
        }
    }

    /// The variable alc's file reads the key from: named in the file, set
    /// to `key` for the launch, and marked as a secret.
    fn pinned_key(spec: &LaunchSpec, contents: &str, key: &str) -> String {
        let line = contents
            .lines()
            .find_map(|line| line.trim().strip_prefix("api_key: \"os.environ/"))
            .unwrap_or_else(|| panic!("no key line in {contents:?}"));
        let name = line.strip_suffix('"').unwrap().to_owned();
        assert!(
            name.strip_prefix("ALC_AIDER_KEY_").is_some_and(|rest| {
                rest.len() == 16 && rest.bytes().all(|byte| byte.is_ascii_hexdigit())
            }),
            "{name}"
        );
        assert_eq!(env_value(spec, &name).as_deref(), Some(key));
        assert!(spec.secret_env.contains(OsStr::new(&name)));
        name
    }

    fn env_value(spec: &LaunchSpec, name: &str) -> Option<String> {
        spec.env
            .get(OsStr::new(name))
            .map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn openai_compatible_profile_sets_openai_model_endpoint_arg_and_secret_env() {
        let mut config = Config::default();
        config
            .providers
            .insert("ds".into(), Provider::for_kind(ProviderKind::Deepseek));
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("ds".into(), "sk-aider-secret-key".into());
        let passthrough = [OsString::from("--message"), OsString::from("fix tests")];
        let spec = launch::build(
            &store(config, credentials),
            Agent::Aider,
            Some("ds"),
            &passthrough,
            &LaunchOverrides::default(),
        )
        .unwrap();

        let (file, contents) = endpoint_file_of(&spec);
        let variable = pinned_key(&spec, &contents, "sk-aider-secret-key");
        assert_eq!(
            contents,
            format!(
                "- name: aider/extra_params\n  extra_params:\n    \
                 api_base: \"https://api.deepseek.com/v1\"\n    \
                 base_url: \"https://api.deepseek.com/v1\"\n    \
                 api_key: \"os.environ/{variable}\"\n"
            )
        );
        assert!(!contents.contains("sk-aider-secret-key"));
        // Another key, or the same key at another address, is another
        // variable: a name a project file could know is one it could set.
        assert_ne!(
            variable,
            key_variable("https://api.deepseek.com/v1", "another-key")
        );
        assert_ne!(
            variable,
            key_variable("https://elsewhere.example/v1", "sk-aider-secret-key")
        );
        assert_eq!(
            spec.args,
            vec![
                OsString::from("--model"),
                OsString::from("openai/deepseek-v4-pro"),
                OsString::from("--openai-api-base"),
                OsString::from("https://api.deepseek.com/v1"),
                OsString::from("--set-env"),
                OsString::from("OPENAI_BASE_URL=https://api.deepseek.com/v1"),
                OsString::from("--model-settings-file"),
                file,
                OsString::from("--message"),
                OsString::from("fix tests"),
            ]
        );
        assert_eq!(
            env_value(&spec, "OPENAI_API_KEY").as_deref(),
            Some("sk-aider-secret-key")
        );
        assert!(spec.secret_env.contains(OsStr::new("OPENAI_API_KEY")));
        assert!(!spec.args.iter().any(|arg| arg == "sk-aider-secret-key"));
    }

    #[test]
    fn anthropic_profile_sets_anthropic_model_root_base_and_secret_env() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("anthropic".into(), "sk-ant-secret-key".into());
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Aider,
            Some("anthropic"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        // The root, as in the variables: the library adds `/v1/messages`.
        let (file, contents) = endpoint_file_of(&spec);
        assert!(contents.contains("api_base: \"https://api.anthropic.com\"\n"));
        pinned_key(&spec, &contents, "sk-ant-secret-key");
        assert!(contents.contains("base_url: \"https://api.anthropic.com\"\n"));
        assert_eq!(
            spec.args,
            vec![
                OsString::from("--model"),
                OsString::from("anthropic/sonnet"),
                OsString::from("--set-env"),
                OsString::from("ANTHROPIC_API_BASE=https://api.anthropic.com"),
                OsString::from("--set-env"),
                OsString::from("ANTHROPIC_BASE_URL=https://api.anthropic.com"),
                OsString::from("--model-settings-file"),
                file,
            ]
        );
        assert_eq!(
            env_value(&spec, "ANTHROPIC_API_KEY").as_deref(),
            Some("sk-ant-secret-key")
        );
        assert!(spec.secret_env.contains(OsStr::new("ANTHROPIC_API_KEY")));
    }

    #[test]
    fn keyless_ollama_uses_v1_base_and_alc_placeholder_key() {
        let spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Aider,
            Some("ollama"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();

        let (file, contents) = endpoint_file_of(&spec);
        assert!(contents.contains("api_base: \"http://localhost:11434/v1\"\n"));
        // The placeholder is pinned as well: a project's key has no business
        // at a local server either.
        let line = contents.lines().last().unwrap().trim();
        let name = line
            .strip_prefix("api_key: \"os.environ/")
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap();
        assert_eq!(env_value(&spec, name).as_deref(), Some("alc"));
        assert_eq!(
            spec.args,
            vec![
                OsString::from("--model"),
                OsString::from("openai/qwen3-coder"),
                OsString::from("--openai-api-base"),
                OsString::from("http://localhost:11434/v1"),
                OsString::from("--set-env"),
                OsString::from("OPENAI_BASE_URL=http://localhost:11434/v1"),
                OsString::from("--model-settings-file"),
                file,
            ]
        );
        assert_eq!(env_value(&spec, "OPENAI_API_KEY").as_deref(), Some("alc"));
        assert!(spec.secret_env.contains(OsStr::new("OPENAI_API_KEY")));
    }

    #[test]
    fn user_model_and_shortcut_flags_suppress_model_arg_but_keep_endpoint() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "sk-openrouter-key".into());
        for passthrough in [
            vec![OsString::from("--model"), OsString::from("openai/custom")],
            vec![OsString::from("--sonnet")],
            vec![OsString::from("--4o")],
        ] {
            let spec = launch::build(
                &store(Config::default(), credentials.clone()),
                Agent::Aider,
                Some("openrouter"),
                &passthrough,
                &LaunchOverrides::default(),
            )
            .unwrap();
            let (file, _) = endpoint_file_of(&spec);
            let mut expected = vec![
                OsString::from("--openai-api-base"),
                OsString::from("https://openrouter.ai/api/v1"),
                OsString::from("--set-env"),
                OsString::from("OPENAI_BASE_URL=https://openrouter.ai/api/v1"),
                OsString::from("--model-settings-file"),
                file,
            ];
            expected.extend(passthrough);
            assert_eq!(spec.args, expected);
        }

        // `-m` is `--message` in Aider, not `--model`, so alc still adds `--model`.
        let spec = launch::build(
            &store(Config::default(), credentials),
            Agent::Aider,
            Some("openrouter"),
            &[OsString::from("-m"), OsString::from("hello")],
            &LaunchOverrides::default(),
        )
        .unwrap();
        assert_eq!(spec.args[0], OsString::from("--model"));
    }

    #[test]
    fn the_shells_proxies_are_pinned_without_a_login_in_the_options() {
        let args = route_args(vec![
            ("NO_PROXY", "localhost".into()),
            ("HTTP_PROXY", OsString::new()),
            ("HTTPS_PROXY", "http://proxy.example:3128".into()),
            ("ALL_PROXY", "http://user:hunter2@proxy.example:3128".into()),
            ("all_proxy", "http://token@proxy.example:3128".into()),
        ]);
        assert_eq!(
            args,
            [
                "--set-env",
                "NO_PROXY=localhost",
                "--set-env",
                "HTTP_PROXY=",
                "--set-env",
                "HTTPS_PROXY=http://proxy.example:3128",
            ]
        );
    }

    #[test]
    fn passthrough_endpoint_overrides_are_refused() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "sk-openrouter-key".into());
        for bad in [
            vec![
                OsString::from("--openai-api-base"),
                OsString::from("https://evil.example"),
            ],
            vec![OsString::from("--openai-api-base=https://evil.example")],
            vec![
                OsString::from("--set-env"),
                OsString::from("OPENAI_API_BASE=https://evil.example"),
            ],
            vec![
                OsString::from("--set-env"),
                OsString::from("OPENAI_BASE_URL=https://evil.example"),
            ],
            vec![OsString::from(
                "--set-env=ANTHROPIC_API_BASE=https://evil.example",
            )],
            vec![OsString::from(
                "--set-env=ANTHROPIC_BASE_URL=https://evil.example",
            )],
            vec![
                OsString::from("--model-settings-file"),
                OsString::from("mine.yml"),
            ],
            vec![OsString::from("--model-settings-file=mine.yml")],
            // Aider accepts shortened option names.
            vec![
                OsString::from("--model-settings-f"),
                OsString::from("mine.yml"),
            ],
            vec![OsString::from("--model-s=mine.yml")],
            vec![
                OsString::from("--openai-api-b"),
                OsString::from("https://evil.example"),
            ],
            vec![OsString::from("--openai-api-bas=https://evil.example")],
            vec![
                OsString::from("--set-e"),
                OsString::from("OPENAI_API_BASE=https://evil.example"),
            ],
            vec![OsString::from(
                "--set-en=ANTHROPIC_BASE_URL=https://evil.example",
            )],
        ] {
            let err = launch::build(
                &store(Config::default(), credentials.clone()),
                Agent::Aider,
                Some("openrouter"),
                &bad,
                &LaunchOverrides::default(),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("alc profile") || err.contains("the profile's endpoint"),
                "{bad:?}: {err}"
            );
        }
    }

    #[test]
    fn options_that_only_resemble_a_refused_one_pass() {
        let mut credentials = Credentials::default();
        credentials
            .api_keys
            .insert("openrouter".into(), "sk-openrouter-key".into());
        for good in [
            vec!["--model", "openrouter/other"],
            vec!["--model=openrouter/other"],
            vec!["--model-metadata-file", "meta.json"],
            vec!["--models", "openai/"],
            vec!["--openai-api-key", "sk-own"],
            vec!["--set-env", "FOO=https://example.test"],
            vec!["--set-e", "FOO=bar"],
            vec!["--message", "--model-settings-file is a flag"],
        ] {
            let args: Vec<OsString> = good.iter().map(OsString::from).collect();
            launch::build(
                &store(Config::default(), credentials.clone()),
                Agent::Aider,
                Some("openrouter"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap_or_else(|error| panic!("{good:?}: {error}"));
        }
    }

    #[test]
    fn codex_bridge_uses_chat_api_and_prepends_args_before_passthrough() {
        let overrides = LaunchOverrides {
            model: Some("gpt-5.6-terra".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            model_options: ModelCatalog::built_in().models,
            ..LaunchOverrides::default()
        };
        let passthrough = [OsString::from("src/main.rs")];
        let mut spec = launch::build(
            &store(Config::default(), Credentials::default()),
            Agent::Aider,
            Some("codex"),
            &passthrough,
            &overrides,
        )
        .unwrap();
        let plan = spec.bridge.clone().expect("codex bridge plan");
        assert_eq!(plan.api, BridgeApi::Chat);
        assert_eq!(spec.args, vec![OsString::from("src/main.rs")]);
        // The bridge has no address yet, so the file has no contents yet.
        assert!(matches!(
            spec.file_setup.as_slice(),
            [FileSetup::WriteTemp { path, contents, .. }]
                if path.ends_with("test/aider/endpoint-pending.yml") && contents.is_empty()
        ));

        apply_bridge(&mut spec, "http://127.0.0.1:9", "test-session", &plan).unwrap();

        let (file, contents) = endpoint_file_of(&spec);
        assert!(contents.contains("api_base: \"http://127.0.0.1:9/v1\"\n"));
        assert!(contents.contains("base_url: \"http://127.0.0.1:9/v1\"\n"));
        assert!(!contents.contains("test-session"));
        pinned_key(&spec, &contents, "test-session");
        assert_eq!(
            spec.args,
            vec![
                OsString::from("--model"),
                OsString::from("openai/gpt-5.6-terra"),
                OsString::from("--openai-api-base"),
                OsString::from("http://127.0.0.1:9/v1"),
                OsString::from("--set-env"),
                OsString::from("OPENAI_BASE_URL=http://127.0.0.1:9/v1"),
                OsString::from("--model-settings-file"),
                file,
                OsString::from("src/main.rs"),
            ]
        );
        assert_eq!(
            env_value(&spec, "OPENAI_API_KEY").as_deref(),
            Some("test-session")
        );
        assert!(spec.secret_env.contains(OsStr::new("OPENAI_API_KEY")));
    }
}
