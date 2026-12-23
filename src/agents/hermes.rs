use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::config::{ApiWire, AuthStyle, Provider, Store};
use crate::launch::{FileSetup, LaunchOverrides, LaunchSpec, key_or_error, openai_style_base_url};

const HOME: &str = "HERMES_HOME";
const MANAGED: &str = "HERMES_MANAGED_DIR";

pub(crate) fn build(
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    let options = check_args(passthrough)?;
    if !cfg!(test) {
        check_management(
            std::env::var_os(MANAGED).as_deref(),
            system_directory().as_deref(),
        )?;
    }

    // Hermes shares a gateway per home. The model follows the session, but
    // the address and credentials come from the gateway that started first.
    let home = super::profile_data_dir(&store.dir, spec.agent, profile_name)?;
    let managed = home.with_file_name(format!("managed-{}", super::profile_hash(profile_name)));
    spec.env.insert(HOME.into(), home.clone().into_os_string());
    spec.env
        .insert(MANAGED.into(), managed.clone().into_os_string());
    spec.args.extend_from_slice(passthrough);
    if options.maintenance {
        // In particular, gateway stop must work with the previous layer.
        return Ok(());
    }

    let model = overrides.model.as_deref().unwrap_or(&provider.model);
    ensure!(
        !model.trim().is_empty(),
        "Hermes Agent needs a model for provider '{profile_name}'"
    );
    let wire = provider
        .api_wire()
        .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
    let (base, transport) = match wire {
        ApiWire::Chat | ApiWire::Responses => (
            openai_style_base_url(provider).context("missing OpenAI base URL")?,
            if wire == ApiWire::Chat {
                "chat_completions"
            } else {
                "codex_responses"
            },
        ),
        ApiWire::Messages => (
            provider
                .effective_anthropic_base_url()
                .context("missing Anthropic base URL")?
                .trim_end_matches('/')
                .to_owned(),
            "anthropic_messages",
        ),
    };
    let mut entry = json!({"api": base, "default_model": model, "transport": transport});
    if provider.auth != AuthStyle::None {
        let key = key_or_error(
            profile_name,
            provider,
            store.credentials.key_for(profile_name, provider),
        )?;
        let name = key_variable(&base, &key);
        entry["key_env"] = json!(name);
        spec.set_secret_env(name, key);
    }
    // Managed settings merge leaf by leaf. Override both fields to keep
    // probes from using a URL or key previously saved in this home.
    //
    // By default Hermes borrows the Claude Code and Codex logins it finds on
    // the machine, sends them to their vendors to list models, and can
    // refresh them, which signs the other tool out. A session on an alc
    // profile has no use for them.
    let contents = json!({
        "auth": {"adopt_external_logins": false},
        "model": {"provider": "alc", "default": model, "base_url": base, "api_key": ""},
        "providers": {"alc": entry},
    })
    .to_string();
    let path = managed.join("config.yaml");
    check_gateway(&home, &path, &contents, profile_name)?;
    spec.file_setup.push(FileSetup::WriteTemp {
        path,
        contents,
        secret: true,
        cleanup: false,
    });
    Ok(())
}

// A surviving gateway has only its original environment. A different
// address or key must never resolve to its old credential.
fn key_variable(base: &str, key: &str) -> String {
    let digest = Sha256::new()
        .chain_update(base)
        .chain_update(b"\n")
        .chain_update(key)
        .finalize();
    let suffix: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    format!("ALC_HERMES_KEY_{suffix}")
}

fn system_directory() -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        // Integration tests run the debug binary with an isolated system directory.
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("ALC_TEST_HERMES_SYSTEM_DIR") {
            return Some(dir.into());
        }
        Some("/etc/hermes".into())
    }
    #[cfg(not(unix))]
    None
}

fn check_management(inherited: Option<&OsStr>, system: Option<&Path>) -> Result<()> {
    if inherited.is_some_and(|value| !value.is_empty()) {
        bail!(
            "Hermes is already managed through HERMES_MANAGED_DIR. alc would replace those settings. Run `hermes` directly"
        );
    }
    if let Some(dir) = system.filter(|dir| dir.is_dir()) {
        bail!(
            "Hermes is already managed at {}. alc would replace those settings. Run `hermes` directly",
            dir.display()
        );
    }
    Ok(())
}

fn check_gateway(home: &Path, path: &Path, contents: &str, profile: &str) -> Result<()> {
    let pid = home.join("gateway.pid");
    if !pid
        .try_exists()
        .with_context(|| format!("cannot check {}", pid.display()))?
    {
        return Ok(());
    }
    let previous = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    ensure!(
        previous == contents.as_bytes(),
        "The Hermes background process for profile '{profile}' still holds the previous settings. Close other `alc hermes` sessions on this profile, then run `alc --provider {profile} hermes gateway stop`"
    );
    Ok(())
}

/// Create both directories only for a real launch. Recheck immediately
/// before the write in case a gateway started after the preview or plan.
pub(crate) fn prepare(spec: &LaunchSpec) -> Result<()> {
    let home = Path::new(
        spec.env
            .get(OsStr::new(HOME))
            .context("missing HERMES_HOME")?,
    );
    let managed = Path::new(
        spec.env
            .get(OsStr::new(MANAGED))
            .context("missing HERMES_MANAGED_DIR")?,
    );
    crate::remote::restricted_dir(home)?;
    crate::remote::restricted_dir(managed)?;
    for setup in &spec.file_setup {
        if let FileSetup::WriteTemp { path, contents, .. } = setup {
            check_gateway(home, path, contents, &spec.provider_name)?;
        }
    }
    Ok(())
}

// Hermes 1.0.8's command names and aliases disambiguate the optional
// argument to -c. All other positional commands are refused by default.
const COMMANDS: &str = "acp approvals auth backup browser bundles chat checkpoints claw clipboard cloud \
    codex-runtime completion computer-use config connector-transfer connectors console cron \
    curator dashboard debug desktop doctor dump egress fallback gateway gui help hooks \
    import insights journey kanban learning login logout logs lsp machines mcp memory \
    memory-graph migrate moa model monitoring pairing pause peer pets plugins portal profile \
    project prompt-size proxy resume secrets security send serve sessions setup skills skin \
    slack status tools uninstall update usage vault verify webapp webhook whatsapp \
    whatsapp-cloud worktree";

/// Long options alc refuses.
const REFUSED: [&str; 6] = [
    "--provider",
    "--base-url",
    "--api-key",
    "--profile",
    "--ignore-user-config",
    "--safe-mode",
];

/// The other long options whose meaning alc depends on: the permission
/// switch and the ones that take a value.
const KNOWN: [&str; 18] = [
    "--yolo",
    "--continue",
    "--oneshot",
    "--usage-file",
    "--cpu-profile",
    "--model",
    "--reasoning",
    "--toolsets",
    "--resume",
    "--in",
    "--skills",
    "--query",
    "--query-file",
    "--image",
    "--format",
    "--max-turns",
    "--run-budget",
    "--source",
];

/// Hermes's parser accepts any unambiguous prefix of a long option, so
/// `--base` is `--base-url`.
fn shortens(flag: &str, name: &str) -> bool {
    flag.len() > 2 && flag.starts_with("--") && name.starts_with(flag)
}

struct Options {
    maintenance: bool,
    own_permissions: bool,
}

fn check_args(args: &[OsString]) -> Result<Options> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Command {
        TopLevel,
        Chat,
        Sessions,
        Gateway,
        GatewayControl,
    }

    // Walking the arguments as a parser would is not enough for the options
    // alc refuses. Hermes finds its profile flag by scanning the raw
    // arguments before it parses them, skipping what it takes for option
    // values, so both `chat -q -p work` and `chat --oneshot -- -p work`
    // select a profile. Its parser also accepts shortened long options.
    // Refuse these wherever they appear, before a value next to them can be
    // taken for a command and echoed.
    for arg in args {
        let text = arg.to_string_lossy();
        if text == "-p" {
            refuse_flag("-p")?;
        }
        let flag = text.split_once('=').map_or(text.as_ref(), |(name, _)| name);
        if let Some(full) = REFUSED.iter().find(|name| shortens(flag, name)) {
            refuse_flag(full)?;
        }
    }

    let mut own_permissions = false;
    let mut command = Command::TopLevel;
    let mut flags = true;
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if flags && text == "--" {
            flags = false;
            continue;
        }
        let (flag, attached) = match text.split_once('=') {
            Some((name, _)) => (name, true),
            None => (text.as_ref(), false),
        };
        if flags && text.starts_with('-') {
            // alc must know which option this is to tell a value from a
            // command and to see the permission switch.
            ensure!(
                KNOWN.contains(&flag) || !KNOWN.iter().any(|name| shortens(flag, name)),
                "cannot pass `{flag}` through `alc hermes` because Hermes accepts shortened option names and alc cannot tell which option it means. Write the option name in full, or run `hermes` directly"
            );
            match flag {
                "--yolo" => own_permissions = true,
                "--continue" if !attached => {
                    args.next_if(|word| is_continue_value(word));
                }
                // At top level --oneshot takes the prompt. Under chat it is a switch.
                "--oneshot" if command == Command::Chat => {}
                "--oneshot" | "--usage-file" | "--cpu-profile" | "--model" | "--reasoning"
                | "--toolsets" | "--resume" | "--in" | "--skills" | "--query" | "--query-file"
                | "--image" | "--format" | "--max-turns" | "--run-budget" | "--source"
                    if !attached =>
                {
                    args.next();
                }
                _ if !text.starts_with("--") => {
                    let mut short = text[1..].chars();
                    while let Some(letter) = short.next() {
                        match letter {
                            'p' => refuse_flag("-p")?,
                            'c' => {
                                if short.as_str().is_empty() {
                                    args.next_if(|word| is_continue_value(word));
                                }
                                break;
                            }
                            'z' | 'm' | 't' | 'r' | 's' | 'q' => {
                                if short.as_str().is_empty() {
                                    args.next();
                                }
                                break;
                            }
                            'w' | 'Q' | 'v' | 'V' | 'h' => {}
                            _ => break,
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        command = match (command, text.as_ref()) {
            (Command::TopLevel, "chat") => Command::Chat,
            (Command::TopLevel, "sessions") => Command::Sessions,
            (Command::TopLevel, "gateway") => Command::Gateway,
            (Command::Gateway, "stop" | "status") => Command::GatewayControl,
            (Command::Gateway, _) => bail!(
                "`alc hermes` supports only `gateway stop` and `gateway status`. Run `hermes gateway {text}` directly"
            ),
            (Command::TopLevel, _) => bail!(
                "`alc hermes` supports chat, sessions, gateway stop and gateway status only. Run `hermes {text}` directly"
            ),
            _ => command,
        };
    }
    ensure!(
        command != Command::Gateway,
        "Specify `gateway stop` or `gateway status`. Run `hermes gateway` directly for other actions"
    );
    Ok(Options {
        maintenance: matches!(command, Command::Sessions | Command::GatewayControl),
        own_permissions,
    })
}

fn is_continue_value(word: &OsStr) -> bool {
    !word.as_encoded_bytes().starts_with(b"-")
        && !COMMANDS.split_ascii_whitespace().any(|name| name == word)
}

// Report only the option name, even for --api-key=VALUE.
fn refuse_flag(flag: &str) -> Result<()> {
    let reason = match flag {
        "-p" | "--profile" => {
            "Hermes's `-p` (`--profile`) selects another home and background process. Put alc's `-p` (`--provider`) before `hermes`"
        }
        "--provider" => {
            "the address and key come from the alc profile. Put alc's own `--provider` before `hermes`"
        }
        "--ignore-user-config" | "--safe-mode" => {
            "this option was not tested with managed settings"
        }
        _ => "the address and key come from the alc profile",
    };
    bail!(
        "cannot pass `{flag}` through `alc hermes` because {reason}. Run `hermes` directly to use it"
    )
}

pub(crate) fn has_own_permissions(args: &[OsString]) -> bool {
    check_args(args).map_or(true, |options| options.own_permissions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Agent, Config, Credentials, Protocol, ProviderKind};
    use crate::launch;

    fn store(root: &Path) -> Store {
        Store {
            dir: root.join("config"),
            config: Config::default(),
            credentials: Credentials::default(),
        }
    }

    fn layer(spec: &LaunchSpec) -> serde_json::Value {
        let [
            FileSetup::WriteTemp {
                path,
                contents,
                secret: true,
                cleanup: false,
            },
        ] = spec.file_setup.as_slice()
        else {
            panic!("expected one private managed file kept after exit")
        };
        assert_eq!(
            *path,
            Path::new(&spec.env[OsStr::new(MANAGED)]).join("config.yaml")
        );
        serde_json::from_str(contents).unwrap()
    }

    #[test]
    fn hermes_sets_the_transport_and_keeps_the_key_only_in_the_environment() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let model = r#"vendor/model "abc""#;
        let key = "sk-hermes-unit-secret";
        store.credentials.api_keys.insert("lab".into(), key.into());
        let args = ["chat", "-m", "other", "-q", "explain this"].map(OsString::from);
        for (protocol, transport, base) in [
            (
                Protocol::OpenaiChat,
                "chat_completions",
                "https://lab.example/v1",
            ),
            (Protocol::Dual, "chat_completions", "https://lab.example/v1"),
            (
                Protocol::OpenaiResponses,
                "codex_responses",
                "https://lab.example/v1",
            ),
            (
                Protocol::AnthropicMessages,
                "anthropic_messages",
                "https://lab.example/anthropic",
            ),
            (
                Protocol::AnthropicMessages,
                "anthropic_messages",
                "https://lab.example/anthropic/v1",
            ),
        ] {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.protocol = protocol;
            provider.base_url = Some("https://lab.example/v1/".into());
            provider.anthropic_base_url = Some(format!("{base}/"));
            provider.model = model.into();
            provider.api_key_env = None;
            provider.auth = AuthStyle::Bearer;
            store.config.providers.insert("lab".into(), provider);
            let spec = launch::build(
                &store,
                Agent::Hermes,
                Some("lab"),
                &args,
                &LaunchOverrides::default(),
            )
            .unwrap();
            let name = key_variable(base, key);
            let doc = layer(&spec);
            assert_eq!(
                doc,
                json!({
                    "auth": {"adopt_external_logins": false},
                    "model": {"provider": "alc", "default": model, "base_url": base, "api_key": ""},
                    "providers": {"alc": {"api": base, "default_model": model, "transport": transport, "key_env": name}}
                })
            );
            assert_eq!(spec.args, args);
            assert_eq!(spec.env.len(), 3);
            assert_eq!(spec.env[OsStr::new(&name)], key);
            assert!(spec.secret_env.contains(OsStr::new(&name)));
            assert!(
                spec.redacted_command()
                    .contains(&format!("{name}=<redacted>"))
            );
            assert!(!spec.redacted_command().contains(key));
            assert!(!doc.to_string().contains(key));
            assert!(!store.dir.exists());
        }
    }

    #[test]
    fn hermes_key_variable_is_bound_to_the_address_and_secret() {
        let base = "https://lab.example/v1";
        let key = "sk-hermes-unit-secret";
        let name = key_variable(base, key);
        assert_eq!(name, "ALC_HERMES_KEY_EDC30E7D21C7D42F");
        assert_eq!(name, key_variable(base, key));
        assert_ne!(name, key_variable(base, "another-key"));
        assert_ne!(name, key_variable("https://other.example/v1", key));
    }

    #[test]
    fn keyless_hermes_profiles_share_neither_home_nor_layer() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let mut provider = Provider::for_kind(ProviderKind::Ollama);
        provider.api_key_env = None;
        provider.base_url = Some("http://127.0.0.1:9".into());
        provider.model.clear();
        for name in ["one", "two"] {
            store.config.providers.insert(name.into(), provider.clone());
        }
        let build = |name, model| {
            let overrides = LaunchOverrides {
                model,
                ..LaunchOverrides::default()
            };
            launch::build(&store, Agent::Hermes, Some(name), &[], &overrides)
        };
        assert!(
            build("one", None)
                .unwrap_err()
                .to_string()
                .contains("needs a model")
        );
        let paths = |name| {
            let spec = build(name, Some("chosen".into())).unwrap();
            let base = "http://127.0.0.1:9/v1";
            assert_eq!(
                layer(&spec),
                json!({
                    "auth": {"adopt_external_logins": false},
                    "model": {"provider": "alc", "default": "chosen", "base_url": base, "api_key": ""},
                    "providers": {"alc": {"api": base, "default_model": "chosen", "transport": "chat_completions"}}
                })
            );
            assert_eq!(spec.env.len(), 2);
            assert!(spec.secret_env.is_empty());
            let home = Path::new(&spec.env[OsStr::new(HOME)]);
            let managed = Path::new(&spec.env[OsStr::new(MANAGED)]);
            let hash = home
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("data-")
                .unwrap();
            assert_eq!(hash.len(), 16);
            assert_eq!(home.parent().unwrap(), store.dir.join("hermes"));
            assert_eq!(managed, home.with_file_name(format!("managed-{hash}")));
            (home.to_owned(), managed.to_owned())
        };
        let first = paths("one");
        assert_eq!(first, paths("one"));
        let second = paths("two");
        assert_ne!(first.0, second.0);
        assert_ne!(first.1, second.1);
        assert!(!store.dir.exists());
        assert_eq!("hermes".parse::<Agent>().unwrap(), Agent::Hermes);
        assert_eq!(Agent::Hermes.default_provider(), "openrouter");
        assert_eq!(
            launch::agent_binary_override_name(Agent::Hermes),
            "ALC_HERMES_BIN"
        );
    }

    #[test]
    fn hermes_refuses_even_a_renamed_codex_login() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let login = store.config.providers.remove("codex").unwrap();
        store.config.providers.insert("work".into(), login);
        for name in ["work", "codex"] {
            let error = launch::build(
                &store,
                Agent::Hermes,
                Some(name),
                &[],
                &LaunchOverrides::default(),
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("outlives the Codex bridge") && error.contains("its own address"),
                "{error}"
            );
        }
        assert!(!store.dir.exists());
    }

    fn parse(text: &str) -> Result<Options> {
        let args = text
            .split_whitespace()
            .map(OsString::from)
            .collect::<Vec<_>>();
        check_args(&args)
    }

    #[test]
    fn hermes_distinguishes_option_values_from_commands_and_permissions() {
        for flag in [
            "-z",
            "--oneshot",
            "--usage-file",
            "--cpu-profile",
            "-m",
            "--model",
            "--reasoning",
            "-t",
            "--toolsets",
            "-r",
            "--resume",
            "--in",
            "-s",
            "--skills",
        ] {
            let session = parse(&format!("{flag} setup chat -Q")).unwrap();
            assert!(!session.maintenance);
            assert!(parse(&format!("{flag}=chat model")).is_err());
        }
        for flag in [
            "-q",
            "--query",
            "--query-file",
            "--image",
            "--format",
            "--max-turns",
            "--run-budget",
            "--source",
        ] {
            assert!(
                !parse(&format!("chat {flag} --yolo"))
                    .unwrap()
                    .own_permissions
            );
        }
        for args in [
            "",
            "-c",
            "-c chat",
            "--continue label chat",
            "--continue=setup chat",
            "-c -t setup chat",
            "-zmodel",
            "chat --oneshot -Qqsetup",
        ] {
            assert!(!parse(args).unwrap().maintenance, "{args}");
        }
        assert!(parse("chat --oneshot --yolo").unwrap().own_permissions);
        for args in [
            "sessions",
            "sessions export 42",
            "-c sessions list",
            "--continue myname gateway status",
            "gateway stop",
            "-c gateway status",
        ] {
            assert!(parse(args).unwrap().maintenance, "{args}");
        }
        for args in [
            "setup",
            "model",
            "unknown",
            "gateway",
            "gateway run",
            "-c gateway restart",
            "-c model",
            "--continue auth",
            "-c label setup",
            "-- gateway run",
        ] {
            let error = parse(args).err().unwrap().to_string();
            assert!(error.contains("directly"), "{args}: {error}");
        }
        // Hermes scans the raw arguments for its profile flag, so the token
        // is refused even where another option would take it as a value.
        for args in [
            "chat -q -p work",
            "-m -p",
            "chat --query --profile work",
            "-z --profile=work",
            // Hermes skips `--` as the value of `--oneshot` and scans on.
            "chat --oneshot -- -p work",
            "chat -q hi -- --profile work",
        ] {
            let error = parse(args).err().unwrap().to_string();
            assert!(error.contains("--profile"), "{args}: {error}");
        }
        // Shortened names reach the same options in Hermes's parser, and an
        // option hidden in a value position must not let a key be echoed.
        for (args, expected) in [
            ("chat --base https://other.example -q hi", "--base-url"),
            ("chat --base-u=https://other.example", "--base-url"),
            ("chat --prov custom", "--provider"),
            ("chat --api=VALUE", "--api-key"),
            ("chat --api VALUE", "--api-key"),
            ("--sa", "--safe-mode"),
            ("chat --ignore-u", "--ignore-user-config"),
            ("--prof work", "--provider"),
            ("-z --api-key VALUE", "--api-key"),
            ("chat -q --api-key=VALUE", "--api-key"),
            ("chat -q hi -- --base-url VALUE", "--base-url"),
        ] {
            let error = parse(args).err().unwrap().to_string();
            assert!(error.contains(expected), "{args}: {error}");
            assert!(!error.contains("VALUE"), "{args}: {error}");
        }
        for args in ["--yol", "chat --que hi", "--mod x chat", "--c", "--res id"] {
            let error = parse(args).err().unwrap().to_string();
            assert!(error.contains("in full"), "{args}: {error}");
        }
        for args in [
            "chat --query hi --query-file notes.txt",
            "sessions list --limit 5 --source cli",
            "--tui --worktree --verbose",
            "chat -q --",
        ] {
            assert!(parse(args).is_ok(), "{args}");
        }
        for command in COMMANDS
            .split_ascii_whitespace()
            .filter(|name| !matches!(*name, "chat" | "sessions"))
        {
            assert!(parse(&format!("-c {command}")).is_err(), "{command}");
        }
    }

    #[test]
    fn hermes_preserves_existing_management() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("etc/hermes");
        check_management(Some(OsStr::new("")), Some(&system)).unwrap();
        let err = check_management(Some(OsStr::new("managed")), None).unwrap_err();
        assert!(err.to_string().contains(MANAGED));
        fs::create_dir_all(&system).unwrap();
        let err = check_management(None, Some(&system)).unwrap_err();
        assert!(err.to_string().contains(system.to_str().unwrap()));
    }

    #[test]
    fn hermes_rechecks_the_gateway_before_writing_even_if_it_started_after_planning() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = store(temp.path());
        let mut provider = Provider::for_kind(ProviderKind::Ollama);
        provider.api_key_env = None;
        store.config.providers.insert("lab".into(), provider);
        let spec = launch::build(
            &store,
            Agent::Hermes,
            Some("lab"),
            &[],
            &LaunchOverrides::default(),
        )
        .unwrap();
        prepare(&spec).unwrap();
        let home = Path::new(&spec.env[OsStr::new(HOME)]);
        let config = Path::new(&spec.env[OsStr::new(MANAGED)]).join("config.yaml");
        fs::write(home.join("gateway.pid"), "stale").unwrap();
        prepare(&spec).unwrap();
        fs::write(&config, "previous").unwrap();
        assert!(
            prepare(&spec)
                .unwrap_err()
                .to_string()
                .contains("alc --provider lab hermes gateway stop")
        );
        assert_eq!(fs::read_to_string(config).unwrap(), "previous");
    }
}
