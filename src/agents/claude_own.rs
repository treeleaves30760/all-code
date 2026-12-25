//! A gateway that Claude Code's own setup names.
//!
//! alc's `--settings` replace the address, but a credential or header from the
//! user's or the project's settings stays in force. Each belongs to the
//! address next to it, so none may follow alc to another server.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde_json::Value;

use crate::config::{Provider, same_server};

const ADDRESS: &str = "ANTHROPIC_BASE_URL";
const HEADERS: &str = "ANTHROPIC_CUSTOM_HEADERS";
const HELPER: &str = "apiKeyHelper";
const KEYS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

pub(crate) struct OwnSetup {
    shell_address: Option<String>,
    shell_headers: bool,
    /// Whether the shell belongs to a session of alc, which has an empty token
    /// and the address of its own profile.
    in_session: bool,
    /// The settings files that Claude Code will read, highest precedence first.
    files: Vec<Value>,
}

impl OwnSetup {
    pub(crate) fn read(user: Option<&Path>, project: Option<&Path>, args: &[OsString]) -> Self {
        let sources = sources(args);
        let project = project.map(|dir| dir.join(".claude"));
        let file = |name: &str| project.as_ref().map(|dir| dir.join(name));
        let files = [
            ("local", file("settings.local.json")),
            ("project", file("settings.json")),
            ("user", user.map(PathBuf::from)),
        ]
        .into_iter()
        .filter(|(source, _)| {
            let named = |only: &Vec<String>| only.iter().any(|name| name == source);
            sources.as_ref().is_none_or(named)
        })
        // Claude Code reports a file that it cannot read, and ignores it.
        .filter_map(|(_, path)| fs::read_to_string(path?).ok())
        .filter_map(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok())
        .collect();
        let var = |name: &str| std::env::var(name).ok();
        Self {
            shell_address: var(ADDRESS).filter(|url| !url.is_empty()),
            shell_headers: var(HEADERS).is_some_and(|value| !value.is_empty()),
            in_session: var(KEYS[1]).as_deref() == Some(""),
            files,
        }
    }

    /// Keeps the setup's credential and headers away from any other server.
    ///
    /// When `document` has no credential, Claude Code uses the one in its
    /// settings. The session then goes to the address next to it, and the
    /// answer is that address.
    pub(crate) fn apply(
        &self,
        document: &mut Value,
        name: &str,
        provider: &Provider,
    ) -> Result<Option<String>> {
        let Some(mut target) = env(document, ADDRESS).map(str::to_owned) else {
            return Ok(None);
        };
        let mut followed = None;
        if has_credential(document) {
            // The profile's key is in the shell under a name that the settings
            // use for theirs, and the settings win.
            for key in KEYS.into_iter().filter(|key| !defines(document, key)) {
                if let Some(url) = self
                    .owner(key)
                    .and_then(|file| env(file, ADDRESS).or(self.address()))
                    && !same_server(url, &target)
                {
                    bail!(
                        "Claude Code's settings set {key} for {}, and it would replace the key of profile '{name}'.\n\
                         Put the profile's key in another variable and name it with `alc config upsert {name} --api-key-env <name>`",
                        host(url)
                    );
                }
            }
        } else {
            let found: Vec<(&str, bool)> = self
                .credentials(document)
                .into_iter()
                .filter_map(|file| match env(file, ADDRESS) {
                    Some(url) => Some((url, true)),
                    None => Some((self.address()?, false)),
                })
                .collect();
            if let Some((url, _)) = found.iter().find(|(url, _)| !same_server(url, &target)) {
                let one = found
                    .iter()
                    .all(|(other, beside)| *beside && same_server(other, url));
                if !one || !provider.is_on_vendor_server(&target) {
                    bail!(
                        "Claude Code's settings hold a credential for {}, but profile '{name}' would send it to {}.\n\
                         Give the profile that address with `alc config upsert {name} --base-url <address>`, or its own key with `alc config key {name}`",
                        host(url),
                        host(&target)
                    );
                }
                // Two files can name two paths there; Claude Code uses one.
                let used = self.address().filter(|used| same_server(used, url));
                target = used.unwrap_or(url).to_owned();
                set(document, ADDRESS, &target);
                followed = Some(target.clone());
            }
        }
        if !defines(document, HEADERS) {
            let address = match self.files.iter().find(|file| defines(file, HEADERS)) {
                Some(file) if env(file, HEADERS).is_none() => None,
                Some(file) => env(file, ADDRESS).or(self.address()),
                None if self.shell_headers => self.shell_address.as_deref().or(self.address()),
                None => None,
            };
            if address.is_some_and(|url| !same_server(url, &target)) {
                set(document, HEADERS, "");
            }
        }
        Ok(followed)
    }

    /// Whether the settings hold a credential, so the login is not used.
    pub(crate) fn has_credential(&self, document: &Value) -> bool {
        !self.credentials(document).is_empty()
    }

    /// The files whose credentials Claude Code will use beside `document`.
    fn credentials(&self, document: &Value) -> Vec<&Value> {
        let helper = self
            .files
            .iter()
            .find(|file| file.get(HELPER).is_some())
            .filter(|file| document.get(HELPER).is_none() && has_helper(file));
        KEYS.into_iter()
            .filter(|key| !defines(document, key))
            .filter_map(|key| self.owner(key))
            .chain(helper)
            .collect()
    }

    /// The file that decides `name`, unless it clears it.
    fn owner(&self, name: &str) -> Option<&Value> {
        let file = self.files.iter().find(|file| defines(file, name))?;
        env(file, name).map(|_| file)
    }

    /// The address that `claude` itself would use. One of a session of alc, or
    /// of this machine, says nothing about a credential in the settings.
    fn address(&self) -> Option<&str> {
        if let Some(file) = self.files.iter().find(|file| defines(file, ADDRESS)) {
            return env(file, ADDRESS);
        }
        self.shell_address
            .as_deref()
            .filter(|url| !self.in_session && !crate::network::loopback_address(url))
    }
}

/// What `--setting-sources` leaves of the settings files.
fn sources(args: &[OsString]) -> Option<Vec<String>> {
    const FLAG: &str = "--setting-sources";
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .take_while(|arg| arg != "--")
        .collect();
    let value = args.iter().enumerate().rev().find_map(|(at, arg)| {
        if arg == FLAG {
            return args.get(at + 1).map(|next| next.to_string());
        }
        arg.strip_prefix(FLAG)?.strip_prefix('=').map(str::to_owned)
    })?;
    Some(
        value
            .split(',')
            .map(|name| name.trim().to_owned())
            .collect(),
    )
}

fn env<'a>(settings: &'a Value, name: &str) -> Option<&'a str> {
    settings
        .get("env")?
        .get(name)?
        .as_str()
        .filter(|value| !value.is_empty())
}

/// Whether `settings` decide `name`, even by clearing it.
fn defines(settings: &Value, name: &str) -> bool {
    settings
        .get("env")
        .is_some_and(|env| env.get(name).is_some())
}

fn has_helper(settings: &Value) -> bool {
    settings
        .get(HELPER)
        .and_then(Value::as_str)
        .is_some_and(|helper| !helper.is_empty())
}

fn has_credential(settings: &Value) -> bool {
    has_helper(settings) || KEYS.iter().any(|key| env(settings, key).is_some())
}

fn set(document: &mut Value, name: &str, value: &str) {
    if let Some(env) = document.get_mut("env").and_then(Value::as_object_mut) {
        env.insert(name.to_owned(), value.into());
    }
}

/// The host alone: an address may hold a password.
pub(crate) fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "another server".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderKind;
    use serde_json::json;

    const VENDOR: &str = "https://api.anthropic.com";
    const GATEWAY: &str = "https://user:password@gw.example/anthropic";

    fn own(files: &[Value]) -> OwnSetup {
        OwnSetup {
            shell_address: None,
            shell_headers: false,
            in_session: false,
            files: files.to_vec(),
        }
    }

    fn login(address: &str) -> Value {
        json!({ "env": { ADDRESS: address } })
    }

    fn keyed(address: &str) -> Value {
        json!({ "apiKeyHelper": "alc", "env": { ADDRESS: address, KEYS[0]: "", KEYS[1]: "" } })
    }

    fn apply(own: &OwnSetup, document: &mut Value) -> Result<Option<String>> {
        own.apply(document, "x", &Provider::for_kind(ProviderKind::Anthropic))
    }

    #[test]
    fn a_login_session_follows_the_credential_in_the_settings_to_its_address() {
        for file in [
            json!({ "env": { ADDRESS: GATEWAY, KEYS[0]: "t" } }),
            json!({ "env": { ADDRESS: GATEWAY, KEYS[1]: "t" } }),
            json!({ "env": { ADDRESS: GATEWAY }, "apiKeyHelper": "t" }),
        ] {
            let mut document = login(VENDOR);
            let host = apply(&own(&[json!({}), file]), &mut document).unwrap();
            assert_eq!(host.as_deref(), Some(GATEWAY));
            assert_eq!(document, login(GATEWAY));
        }
        // An address without a credential must not take the login along, a
        // credential without an address is the vendor's, and a file above can
        // clear one below it.
        let pair = json!({ "env": { ADDRESS: GATEWAY, KEYS[0]: "t" } });
        for files in [
            vec![login(GATEWAY)],
            vec![json!({ "env": { KEYS[0]: "t" } })],
            vec![json!({ "env": { ADDRESS: VENDOR, KEYS[0]: "t" } })],
            vec![json!({ "env": { KEYS[0]: "" } }), pair.clone()],
        ] {
            let mut document = login(VENDOR);
            assert_eq!(apply(&own(&files), &mut document).unwrap(), None);
            assert_eq!(document, login(VENDOR));
        }
        // So can `--settings`, which are part of the document.
        let mut document = json!({ "env": { ADDRESS: VENDOR, KEYS[0]: "" } });
        assert_eq!(apply(&own(&[pair]), &mut document).unwrap(), None);
    }

    #[test]
    fn of_two_paths_on_one_gateway_the_higher_file_decides() {
        let above = json!({ "env": { ADDRESS: "https://gw.example/b", KEYS[1]: "t" } });
        let below = json!({ "env": { ADDRESS: "https://gw.example/a", KEYS[0]: "t" } });
        let followed = apply(&own(&[above, below]), &mut login(VENDOR)).unwrap();
        assert_eq!(followed.as_deref(), Some("https://gw.example/b"));
    }

    #[test]
    fn a_credential_that_cannot_be_followed_stops_the_launch() {
        let pair = json!({ "env": { ADDRESS: GATEWAY, KEYS[1]: "t" } });
        let error = apply(
            &own(std::slice::from_ref(&pair)),
            &mut login("https://other.example"),
        )
        .unwrap_err();
        let error = error.to_string();
        assert!(error.contains("gw.example"), "{error}");
        assert!(!error.contains("password"), "{error}");
        assert!(apply(&own(&[pair]), &mut login("https://gw.example/other")).is_ok());

        // The address of another file, such as the project's, or of the shell.
        let token = json!({ "env": { KEYS[1]: "t" } });
        let split = own(&[login(GATEWAY), token.clone()]);
        assert!(apply(&split, &mut login(VENDOR)).is_err());
        let mut shell = OwnSetup {
            shell_address: Some(GATEWAY.into()),
            ..own(&[token])
        };
        assert!(apply(&shell, &mut login(VENDOR)).is_err());
        shell.in_session = true;
        assert!(apply(&shell, &mut login(VENDOR)).is_ok());

        // Two credentials for two servers would both be sent. So would a key
        // that names no server, such as the user's own beside a project's pair.
        let project = json!({ "env": { ADDRESS: "https://other.example" }, "apiKeyHelper": "t" });
        let user = json!({ "env": { ADDRESS: GATEWAY, KEYS[0]: "t" } });
        let alone = json!({ "env": { KEYS[0]: "t" } });
        for other in [user, alone] {
            assert!(apply(&own(&[project.clone(), other]), &mut login(VENDOR)).is_err());
        }
    }

    #[test]
    fn a_profile_with_a_key_keeps_the_settings_credential_and_headers_out() {
        let file = json!({ "env": { ADDRESS: GATEWAY, KEYS[1]: "t", HEADERS: "a: b" } });
        let mut document = keyed("https://openrouter.ai/api");
        assert_eq!(
            apply(&own(std::slice::from_ref(&file)), &mut document).unwrap(),
            None
        );
        assert_eq!(document["env"][KEYS[1]], "");
        assert_eq!(document["env"][HEADERS], "");
        assert_eq!(document["env"][ADDRESS], "https://openrouter.ai/api");

        // A key from the shell, which alc leaves in place for Claude Code.
        let shared = |address: &str| {
            let mut document = keyed(address);
            document["env"] = json!({ ADDRESS: address, KEYS[0]: "" });
            apply(&own(std::slice::from_ref(&file)), &mut document).map(|_| document)
        };
        let error = shared("https://openrouter.ai/api").unwrap_err().to_string();
        assert!(
            error.contains("ANTHROPIC_AUTH_TOKEN for gw.example"),
            "{error}"
        );
        assert_eq!(shared(GATEWAY).unwrap()["env"].get(KEYS[1]), None);
        let split = own(&[json!({ "env": { KEYS[1]: "t" } }), login(GATEWAY)]);
        let mut document = json!({ "apiKeyHelper": "alc", "env": { ADDRESS: VENDOR } });
        assert!(apply(&split, &mut document).is_err());

        // Headers stay with their own server, and without another address.
        let headers = json!({ "env": { HEADERS: "a: b" } });
        for (file, address) in [(&file, GATEWAY), (&headers, VENDOR)] {
            let mut document = keyed(address);
            apply(&own(std::slice::from_ref(file)), &mut document).unwrap();
            assert_eq!(document["env"].get(HEADERS), None);
        }
        // Each file's headers are for its own address, also where the session
        // follows another file.
        let project = json!({ "env": { ADDRESS: "https://other.example", KEYS[0]: "t" } });
        let mut document = login(VENDOR);
        let files = [project.clone(), file.clone()];
        assert!(apply(&own(&files), &mut document).is_err());
        let files = [
            project,
            json!({ "env": { ADDRESS: GATEWAY, HEADERS: "a: b" } }),
        ];
        let followed = apply(&own(&files), &mut document).unwrap();
        assert_eq!(followed.as_deref(), Some("https://other.example"));
        assert_eq!(document["env"][HEADERS], "");
        let mut document = keyed("https://other.example");
        let files = [login("https://other.example"), files[1].clone()];
        apply(&own(&files), &mut document).unwrap();
        assert_eq!(document["env"][HEADERS], "");
        let shell = OwnSetup {
            shell_address: Some(GATEWAY.into()),
            shell_headers: true,
            // The headers of the session around this one are for its address.
            in_session: true,
            files: Vec::new(),
        };
        let mut document = keyed(VENDOR);
        apply(&shell, &mut document).unwrap();
        assert_eq!(document["env"][HEADERS], "");
    }

    #[test]
    fn only_the_settings_files_that_claude_code_reads_count() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user.json");
        fs::write(&user, r#"{"env":{"A":"user"}}"#).unwrap();
        fs::create_dir(dir.path().join(".claude")).unwrap();
        for (file, text) in [
            ("settings.json", "\u{feff}{\"env\":{\"A\":\"project\"}}"),
            ("settings.local.json", "{ not json"),
        ] {
            fs::write(dir.path().join(".claude").join(file), text).unwrap();
        }
        let found = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let own = OwnSetup::read(Some(&user), Some(dir.path()), &args);
            let values = own.files.iter().filter_map(|file| env(file, "A"));
            values.map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(found(&[]), ["project", "user"]);
        assert_eq!(found(&["--setting-sources", "user, local"]), ["user"]);
        assert_eq!(found(&["--setting-sources=project"]), ["project"]);
        // After `--` it is a prompt.
        assert_eq!(
            found(&["--", "--setting-sources=user"]),
            ["project", "user"]
        );
    }
}
