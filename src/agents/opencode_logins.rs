//! The logins OpenCode and Kilo keep themselves.
//!
//! Measured with OpenCode 1.19.6, 2.4.5 and 2.6.7 and with Kilo 7.11.3, each
//! holding a login of its own for the provider that a launch names:
//!
//! - All four used a stored key, or a stored subscription login, for
//!   `anthropic` or `openai` in place of the key alc passes in the
//!   environment.
//! - OpenCode 2 used it in place of an `apiKey` in the settings as well. A
//!   profile of that kind at another address got the stored key or token,
//!   not its own. OpenCode 1 and Kilo sent a stored ChatGPT login there.
//! - With a stored ChatGPT login, made up for the test, OpenCode 2 did not
//!   use an OpenAI profile at all: the prompt went to a free model on
//!   opencode.ai, or to Anthropic when a login for that was stored too.
//!
//! OpenCode 2 has no setting and no variable that turns its store off, so
//! alc does not start a session beside such a login. A provider id of alc's
//! own (`alc-<profile>`) was left alone by all four, whatever they had
//! stored for the vendors.

use std::collections::BTreeSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use super::opencode::inline_document;
use super::project_models::plain;
use crate::config::Agent;
use crate::launch::LaunchSpec;

/// A provider of this launch that the agent must have no login of its own
/// for.
#[derive(Debug, PartialEq)]
pub(super) struct Guarded {
    id: String,
    /// alc gave the provider an address, so a login used there is sent
    /// away from its vendor.
    address: bool,
}

/// What OpenCode 2 is asked. `--standalone` keeps the answer from a
/// background service, which this must not start.
const LIST: [&str; 5] = ["--standalone", "auth", "list", "--format", "json"];

/// The variable a vendor's key is passed in, for the ids that OpenCode and
/// Kilo know by themselves.
fn vendor_key(id: &str) -> Option<&'static str> {
    match id {
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "openai" => Some("OPENAI_API_KEY"),
        "openrouter" => Some("OPENROUTER_API_KEY"),
        _ => None,
    }
}

/// Whether these arguments can send a prompt. The commands that manage the
/// agent cannot, and `auth` among them is how a login is removed.
///
/// Only names that are commands in all four measured versions are here. A
/// word that one of them does not know is the project folder to open, and
/// that is a session.
pub(super) fn can_send(args: &[OsString]) -> bool {
    const MANAGES: &[&str] = &[
        "auth",
        "upgrade",
        "uninstall",
        "completion",
        "-h",
        "--help",
        "-v",
        "--version",
    ];
    // The options that take no value and may stand before the command. Any
    // other option may take the next word as its value, so that word says
    // nothing about the command.
    const BARE: &[&str] = &["--standalone", "--print-logs"];
    args.iter()
        .map(|arg| arg.to_string_lossy())
        .find(|arg| !BARE.contains(&arg.as_ref()))
        .is_none_or(|first| !MANAGES.contains(&first.as_ref()))
}

/// The providers in alc's settings that carry the profile's key or an
/// address. A vendor's own id without a key is left to the agent's login,
/// which is then what the user asked for.
pub(super) fn guarded(spec: &LaunchSpec, config_env: &str) -> Vec<Guarded> {
    let inline = inline_document(&spec.env, config_env);
    let Some(providers) = inline.get("provider").and_then(Value::as_object) else {
        return Vec::new();
    };
    providers
        .iter()
        .filter_map(|(id, entry)| {
            let address = entry.pointer("/options/baseURL").is_some();
            let keyed =
                vendor_key(id).is_some_and(|name| spec.secret_env.contains(OsStr::new(name)));
            (address || keyed).then(|| Guarded {
                id: id.clone(),
                address,
            })
        })
        .collect()
}

/// Stops the launch when the agent holds a login of its own for one of
/// `guarded`, or when alc cannot find out.
///
/// OpenCode 1 and Kilo keep their logins in a file, OpenCode 2 in its
/// database, which it lists on request. `major` is OpenCode's version when
/// alc could read it.
pub(super) fn check(
    spec: &LaunchSpec,
    program: &Path,
    major: Option<u64>,
    cwd: Option<&Path>,
    guarded: &[Guarded],
) -> Result<()> {
    if guarded.is_empty() {
        return Ok(());
    }
    let kilo = spec.agent == Agent::Kilo;
    let stored = match major {
        _ if kilo => in_file(spec, kilo, cwd)?,
        Some(1) => in_file(spec, kilo, cwd)?,
        Some(_) => in_list(spec, program, cwd)?,
        // A version alc could not read. One that answers the question is
        // one that keeps no file; one that does not is asked no more.
        None => match in_list(spec, program, cwd) {
            Ok(stored) => stored,
            Err(_) => in_file(spec, kilo, cwd)?,
        },
    };
    match guarded.iter().find(|guard| stored.ids.contains(&guard.id)) {
        Some(guard) => bail!("{}", refusal(spec, guard, stored.variable)),
        None => Ok(()),
    }
}

/// The provider ids an agent holds a login for, and the variable they came
/// from when it was not the agent's own store.
#[derive(Debug, Default, PartialEq)]
struct Stored {
    ids: BTreeSet<String>,
    variable: Option<&'static str>,
}

fn names(spec: &LaunchSpec) -> (&'static str, &'static str) {
    if spec.agent == Agent::Kilo {
        ("Kilo", "kilo")
    } else {
        ("OpenCode", "opencode")
    }
}

/// `variable` is where the login is when `auth logout` cannot remove it.
fn refusal(spec: &LaunchSpec, guard: &Guarded, variable: Option<&str>) -> String {
    let (name, command) = names(spec);
    let id = plain(&guard.id);
    let profile = &spec.provider_name;
    let (held, remove) = match variable {
        Some(variable) => (format!(" in `{variable}`"), format!("Unset `{variable}`")),
        None => (
            String::new(),
            format!("Remove it with `{command} auth logout`"),
        ),
    };
    let start = format!(
        "{name} has a login of its own for `{id}`{held} and prefers it to the key of profile '{profile}'"
    );
    if !guard.address {
        return format!("{start}. {remove}, or run `{command}` directly to use it.");
    }
    let custom = if vendor_key(&guard.id).is_some() {
        format!(
            ", or give the profile the kind `custom`, which {name} keeps apart from its own logins"
        )
    } else {
        String::new()
    };
    format!("{start}, so it could send that login to the profile's address. {remove}{custom}.")
}

/// Why alc stops when it cannot look: the same for every way of looking.
fn unchecked(spec: &LaunchSpec, what: &str) -> anyhow::Error {
    let (name, _) = names(spec);
    anyhow!(
        "{what}. {name} prefers a login of its own to the key of profile '{}', so alc does not start a session it cannot check.",
        spec.provider_name
    )
}

/// A variable as the agent will see it. Windows does not tell the case of
/// a name apart, and a shared launch carries the names as its shell wrote
/// them.
fn launch_var(spec: &LaunchSpec, name: &str) -> Option<OsString> {
    let named = |other: &OsString| {
        if cfg!(windows) {
            other.to_string_lossy().eq_ignore_ascii_case(name)
        } else {
            other == OsStr::new(name)
        }
    };
    if let Some((_, value)) = spec.env.iter().find(|(other, _)| named(other)) {
        return Some(value.clone());
    }
    if spec.env_remove.iter().any(named) {
        return None;
    }
    env::var_os(name)
}

/// The folder the agent keeps its data under: `XDG_DATA_HOME`, or
/// `.local/share` in the home folder, on every system.
fn data_dir(spec: &LaunchSpec, cwd: Option<&Path>) -> Option<PathBuf> {
    let set = |name: &str| launch_var(spec, name).filter(|value| !value.is_empty());
    let dir = match set("XDG_DATA_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            PathBuf::from(set(home)?).join(".local").join("share")
        }
    };
    if dir.is_absolute() {
        return Some(dir);
    }
    // The agent reads a relative one from the folder it runs in.
    match cwd {
        Some(cwd) => Some(cwd.join(dir)),
        None => env::current_dir().ok().map(|cwd| cwd.join(dir)),
    }
}

/// The ids OpenCode 1 or Kilo has a login for.
fn in_file(spec: &LaunchSpec, kilo: bool, cwd: Option<&Path>) -> Result<Stored> {
    let (name, _) = names(spec);
    let (folder, variable) = if kilo {
        ("kilo", "KILO_AUTH_CONTENT")
    } else {
        ("opencode", "OPENCODE_AUTH_CONTENT")
    };
    // Measured: the agent takes this variable's text in place of the file.
    if let Some(text) = launch_var(spec, variable).filter(|text| !text.is_empty()) {
        let ids = ids_in_file(&text.to_string_lossy()).ok_or_else(|| {
            unchecked(
                spec,
                &format!("alc cannot read {name}'s stored logins in `{variable}`"),
            )
        })?;
        return Ok(Stored {
            ids,
            variable: Some(variable),
        });
    }
    let Some(dir) = data_dir(spec, cwd) else {
        return Err(unchecked(
            spec,
            &format!("alc cannot find the folder of {name}'s stored logins without a home folder"),
        ));
    };
    let path = dir.join(folder).join("auth.json");
    let ids = match std::fs::read_to_string(&path) {
        Ok(text) => ids_in_file(&text).ok_or_else(|| {
            unchecked(
                spec,
                &format!(
                    "alc cannot read {name}'s stored logins in {}",
                    plain(&path.display().to_string())
                ),
            )
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(unchecked(
            spec,
            &format!(
                "alc cannot read {name}'s stored logins in {}: {error}",
                plain(&path.display().to_string())
            ),
        )),
    }?;
    Ok(Stored {
        ids,
        variable: None,
    })
}

/// The ids in the text of a login file: its top-level names. A file with
/// nothing in it holds none.
fn ids_in_file(text: &str) -> Option<BTreeSet<String>> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Some(BTreeSet::new());
    }
    let logins: Value = serde_json::from_str(text).ok()?;
    Some(logins.as_object()?.keys().cloned().collect())
}

/// The ids OpenCode 2 has a login for, by its own account.
fn in_list(spec: &LaunchSpec, program: &Path, cwd: Option<&Path>) -> Result<Stored> {
    let mut command = Command::new(program);
    command.args(LIST).envs(&spec.env);
    for name in &spec.env_remove {
        command.env_remove(name);
    }
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let asked = format!("`opencode {}`", LIST.join(" "));
    let answer = super::command_output(command, Duration::from_secs(20), false);
    let Some((status, output, _)) = answer else {
        return Err(unchecked(
            spec,
            &format!("alc asked OpenCode for its stored logins with {asked} and got no answer"),
        ));
    };
    if !status.success() {
        return Err(unchecked(
            spec,
            &format!("alc asked OpenCode for its stored logins with {asked}, which failed"),
        ));
    }
    let ids = ids_in_list(&output).ok_or_else(|| {
        unchecked(
            spec,
            &format!(
                "alc asked OpenCode for its stored logins with {asked} and cannot read the answer"
            ),
        )
    })?;
    Ok(Stored {
        ids,
        variable: None,
    })
}

/// The ids in OpenCode 2's list that have more than a key in the
/// environment. That one is where alc puts the profile's key. Any other
/// kind of connection is OpenCode's own, also one this code does not know.
fn ids_in_list(text: &str) -> Option<BTreeSet<String>> {
    let text = text.trim();
    let list: Value = serde_json::from_str(text).ok().or_else(|| {
        // Lines before or after the list, such as a notice of an update.
        let (start, end) = (text.find('[')?, text.rfind(']')?);
        serde_json::from_str(text.get(start..=end)?).ok()
    })?;
    let mut ids = BTreeSet::new();
    for entry in list.as_array()? {
        let id = entry.get("id")?.as_str()?;
        let connections = entry.get("connections")?.as_array()?;
        let own =
            |connection: &Value| connection.get("type").and_then(Value::as_str) != Some("env");
        if connections.iter().any(own) {
            ids.insert(id.to_owned());
        }
    }
    Some(ids)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agents::{kilo, opencode};

    /// A launch as the builders leave it: alc's settings in the agent's
    /// variable, the key under the names in `secrets`, and a data folder of
    /// its own.
    fn launch(agent: Agent, inline: Value, secrets: &[&str], data: &Path) -> LaunchSpec {
        let mut spec = LaunchSpec::for_test();
        spec.agent = agent;
        spec.provider_name = "work".to_owned();
        let variable = if agent == Agent::Kilo {
            kilo::INLINE_CONFIG
        } else {
            opencode::INLINE_CONFIG
        };
        spec.env
            .insert(OsString::from(variable), OsString::from(inline.to_string()));
        spec.env
            .insert(OsString::from("XDG_DATA_HOME"), data.as_os_str().to_owned());
        // Whatever the shell running the tests holds.
        for name in ["OPENCODE_AUTH_CONTENT", "KILO_AUTH_CONTENT"] {
            spec.env_remove.push(OsString::from(name));
        }
        for name in secrets {
            spec.set_secret_env(*name, "a-secret-value");
        }
        spec
    }

    fn vendor() -> Value {
        json!({ "provider": { "anthropic": { "models": { "big": {} } } } })
    }

    fn gateway() -> Value {
        json!({ "provider": { "openai": {
            "npm": "@ai-sdk/openai",
            "options": { "baseURL": "https://gateway.example/v1", "apiKey": "{env:ALC_PROVIDER_API_KEY}" },
            "models": { "big": {} },
        } } })
    }

    #[test]
    fn a_provider_with_the_profiles_key_or_an_address_is_guarded() {
        let data = Path::new("/nowhere");
        let keyed = launch(Agent::Opencode, vendor(), &["ANTHROPIC_API_KEY"], data);
        assert_eq!(
            guarded(&keyed, opencode::INLINE_CONFIG),
            [Guarded {
                id: "anthropic".to_owned(),
                address: false
            }]
        );
        // No key from the profile: the agent's own login is the one meant.
        let keyless = launch(Agent::Opencode, vendor(), &[], data);
        assert!(guarded(&keyless, opencode::INLINE_CONFIG).is_empty());
        // A key under another vendor's name does not make this one keyed.
        let other = launch(Agent::Opencode, vendor(), &["OPENAI_API_KEY"], data);
        assert!(guarded(&other, opencode::INLINE_CONFIG).is_empty());

        for secrets in [&["ALC_PROVIDER_API_KEY"][..], &[]] {
            let moved = launch(Agent::Kilo, gateway(), secrets, data);
            assert_eq!(
                guarded(&moved, kilo::INLINE_CONFIG),
                [Guarded {
                    id: "openai".to_owned(),
                    address: true
                }]
            );
        }
        let mut none = LaunchSpec::for_test();
        none.agent = Agent::Opencode;
        assert!(guarded(&none, opencode::INLINE_CONFIG).is_empty());
    }

    #[test]
    fn the_commands_that_manage_the_agent_are_not_sessions() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        for sends in [
            &[][..],
            &["run", "hello"],
            &["."],
            &["serve"],
            &["acp"],
            &["web"],
            &["--model", "a/b"],
            &["--standalone"],
            // Not a command in OpenCode 1.19.6 or Kilo 7.11.3, where an
            // unknown word is the folder to open.
            &["update"],
            &["providers"],
            // The value of an option, whatever it says.
            &["--agent", "auth"],
            &["--prompt", "upgrade"],
            &["--log-level", "DEBUG", "auth", "logout"],
        ] {
            assert!(can_send(&args(sends)), "{sends:?}");
        }
        for manages in [
            &["auth", "logout"][..],
            &["auth", "list"],
            &["--standalone", "auth", "logout"],
            &["--print-logs", "--standalone", "auth", "list"],
            &["upgrade"],
            &["--version"],
            &["--help"],
        ] {
            assert!(!can_send(&args(manages)), "{manages:?}");
        }
    }

    /// What OpenCode 2.4.5 and 2.6.7 printed, with a stored key, a stored
    /// subscription login and a key in the environment.
    #[test]
    fn the_list_of_opencode_2_names_what_it_stored_itself() {
        let printed = r#"[
          { "id": "anthropic", "name": "Anthropic", "connections": [
            { "type": "credential", "id": "cred_1", "label": "API key", "method": "key" },
            { "type": "env", "name": "ANTHROPIC_API_KEY" } ] },
          { "id": "openai", "name": "OpenAI", "connections": [
            { "type": "credential", "id": "cred_2", "label": "OAuth", "method": "oauth" } ] },
          { "id": "openrouter", "name": "OpenRouter", "connections": [
            { "type": "env", "name": "OPENROUTER_API_KEY" } ] },
          { "id": "later", "name": "Later", "connections": [ { "type": "something-new" } ] },
          { "id": "empty", "name": "Empty", "connections": [] }
        ]"#;
        let ids = ids_in_list(printed).unwrap();
        assert_eq!(
            ids.iter().map(String::as_str).collect::<Vec<_>>(),
            ["anthropic", "later", "openai"]
        );
        assert_eq!(ids_in_list("[]").unwrap(), BTreeSet::new());
        assert_eq!(
            ids_in_list(&format!("update available\n{printed}\n")).unwrap(),
            ids
        );
        // Not understood is not the same as nothing stored.
        for unread in [
            "",
            "{}",
            "Anthropic  API key  stored",
            r#"[{"id":"anthropic"}]"#,
            r#"[{"name":"Anthropic","connections":[]}]"#,
            r#"[{"id":"anthropic","connections":{}}]"#,
        ] {
            assert_eq!(ids_in_list(unread), None, "{unread}");
        }
    }

    #[test]
    fn a_login_file_names_its_providers() {
        let ids = ids_in_file(
            "\u{feff}{\"anthropic\":{\"type\":\"api\",\"key\":\"k\"},\"openai\":{\"type\":\"oauth\"}}\n",
        )
        .unwrap();
        assert_eq!(
            ids.iter().map(String::as_str).collect::<Vec<_>>(),
            ["anthropic", "openai"]
        );
        assert_eq!(ids_in_file("{}").unwrap(), BTreeSet::new());
        assert_eq!(ids_in_file(" \n").unwrap(), BTreeSet::new());
        for unread in ["[]", "{", "null", "\"anthropic\""] {
            assert_eq!(ids_in_file(unread), None, "{unread}");
        }
    }

    /// OpenCode 1 and Kilo: the file under the data folder, or the text of
    /// the variable that stands in for it.
    #[test]
    fn a_stored_login_for_a_guarded_provider_stops_the_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let program = Path::new("opencode");
        for (agent, folder, name, command, variable) in [
            (
                Agent::Opencode,
                "opencode",
                "OpenCode",
                "opencode",
                "OPENCODE_AUTH_CONTENT",
            ),
            (Agent::Kilo, "kilo", "Kilo", "kilo", "KILO_AUTH_CONTENT"),
        ] {
            let major = (agent == Agent::Opencode).then_some(1);
            let run = |spec: &LaunchSpec, config: &str| {
                check(spec, program, major, None, &guarded(spec, config))
            };
            let config = if agent == Agent::Kilo {
                kilo::INLINE_CONFIG
            } else {
                opencode::INLINE_CONFIG
            };
            let keyed = launch(agent, vendor(), &["ANTHROPIC_API_KEY"], data);
            let moved = launch(agent, gateway(), &["ALC_PROVIDER_API_KEY"], data);

            // No file: nothing stored.
            run(&keyed, config).unwrap();
            let file = data.join(folder).join("auth.json");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            // A login for another provider is not this launch's.
            std::fs::write(&file, r#"{"github-copilot":{"type":"oauth"}}"#).unwrap();
            run(&keyed, config).unwrap();
            run(&moved, config).unwrap();

            std::fs::write(
                &file,
                r#"{"anthropic":{"type":"api","key":"stored"},"openai":{"type":"oauth"}}"#,
            )
            .unwrap();
            assert_eq!(
                run(&keyed, config).unwrap_err().to_string(),
                format!(
                    "{name} has a login of its own for `anthropic` and prefers it to the key of profile 'work'. Remove it with `{command} auth logout`, or run `{command}` directly to use it."
                )
            );
            assert_eq!(
                run(&moved, config).unwrap_err().to_string(),
                format!(
                    "{name} has a login of its own for `openai` and prefers it to the key of profile 'work', so it could send that login to the profile's address. Remove it with `{command} auth logout`, or give the profile the kind `custom`, which {name} keeps apart from its own logins."
                )
            );
            // Without a key from the profile, the agent's login is the
            // user's choice.
            let keyless = launch(agent, vendor(), &[], data);
            run(&keyless, config).unwrap();

            // The variable stands in for the file, both ways.
            let mut emptied = launch(agent, vendor(), &["ANTHROPIC_API_KEY"], data);
            emptied
                .env
                .insert(OsString::from(variable), OsString::from("{}"));
            run(&emptied, config).unwrap();
            std::fs::write(&file, "{}").unwrap();
            run(&keyed, config).unwrap();
            let mut carried = launch(agent, vendor(), &["ANTHROPIC_API_KEY"], data);
            carried.env.insert(
                OsString::from(variable),
                OsString::from(r#"{"anthropic":{"type":"api","key":"stored"}}"#),
            );
            // `auth logout` does not reach a login the shell hands over.
            assert_eq!(
                run(&carried, config).unwrap_err().to_string(),
                format!(
                    "{name} has a login of its own for `anthropic` in `{variable}` and prefers it to the key of profile 'work'. Unset `{variable}`, or run `{command}` directly to use it."
                )
            );

            // A file alc cannot read is not an empty one.
            std::fs::write(&file, "{ not json").unwrap();
            let error = run(&keyed, config).unwrap_err().to_string();
            assert!(
                error.starts_with(&format!("alc cannot read {name}'s stored logins in "))
                    && error.ends_with("so alc does not start a session it cannot check."),
                "{error}"
            );
            std::fs::remove_file(&file).unwrap();
        }
    }

    /// A version alc could not read: the program is asked, and the file is
    /// read when it gives no answer.
    #[test]
    fn an_unread_version_falls_back_to_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("opencode").join("auth.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"anthropic":{"type":"api","key":"stored"}}"#).unwrap();
        let spec = launch(
            Agent::Opencode,
            vendor(),
            &["ANTHROPIC_API_KEY"],
            tmp.path(),
        );
        let nothing = tmp.path().join("no-such-program");
        let error = check(
            &spec,
            &nothing,
            None,
            None,
            &guarded(&spec, opencode::INLINE_CONFIG),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("OpenCode has a login of its own for `anthropic` and prefers"),
            "{error}"
        );
        // A version that keeps no file is not asked about one: OpenCode 2
        // must answer.
        let error = check(
            &spec,
            &nothing,
            Some(2),
            None,
            &guarded(&spec, opencode::INLINE_CONFIG),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("alc asked OpenCode for its stored logins with `opencode --standalone auth list --format json` and got no answer."),
            "{error}"
        );
    }

    #[test]
    fn a_variable_is_read_as_the_agent_will_see_it() {
        let mut spec = LaunchSpec::for_test();
        spec.env
            .insert(OsString::from("Alc_Test_Login_Name"), OsString::from("a"));
        assert_eq!(
            launch_var(&spec, "Alc_Test_Login_Name"),
            Some(OsString::from("a"))
        );
        // Windows does not tell the case of a name apart.
        assert_eq!(
            launch_var(&spec, "ALC_TEST_LOGIN_NAME"),
            cfg!(windows).then(|| OsString::from("a"))
        );
        // Removed for the launch: whatever this process holds does not count.
        spec.env_remove.push(OsString::from("PATH"));
        assert_eq!(launch_var(&spec, "PATH"), None);
    }

    #[test]
    fn the_data_folder_follows_the_launch() {
        let mut spec = LaunchSpec::for_test();
        spec.env
            .insert(OsString::from("XDG_DATA_HOME"), OsString::from("data"));
        assert_eq!(
            data_dir(&spec, Some(Path::new("/work"))),
            Some(Path::new("/work").join("data"))
        );
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let root = std::env::temp_dir();
        let mut spec = LaunchSpec::for_test();
        spec.env_remove.push(OsString::from("XDG_DATA_HOME"));
        spec.env
            .insert(OsString::from(home), root.as_os_str().to_owned());
        assert_eq!(
            data_dir(&spec, None),
            Some(root.join(".local").join("share"))
        );
        // An empty variable is no variable, as for the agent.
        spec.env
            .insert(OsString::from("XDG_DATA_HOME"), OsString::new());
        assert_eq!(
            data_dir(&spec, None),
            Some(root.join(".local").join("share"))
        );
    }

    #[test]
    fn a_name_alc_did_not_choose_is_printed_plain() {
        let mut spec = LaunchSpec::for_test();
        spec.agent = Agent::Opencode;
        spec.provider_name = "work".to_owned();
        let text = refusal(
            &spec,
            &Guarded {
                id: "alc-x\u{1b}[2J".to_owned(),
                address: true,
            },
            None,
        );
        assert_eq!(
            text,
            "OpenCode has a login of its own for `alc-x?[2J` and prefers it to the key of profile 'work', so it could send that login to the profile's address. Remove it with `opencode auth logout`."
        );
    }
}
