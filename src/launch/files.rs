//! The files a launch writes before the agent starts, and removes after.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{FileSetup, LaunchSpec};
use crate::config::{Agent, atomic_write};

/// Performs every `spec.file_setup` entry, returning the guard that undoes
/// temporary files and session-specific JSON entries on exit.
///
/// Accumulates into a `CleanupFiles` guard as it goes (not just at the end):
/// if a later entry fails, the guard is still holding the `cleanup: true`
/// paths written by earlier entries in this same call, so its `Drop` removes
/// those partials instead of orphaning them.
pub(super) fn process_file_setup(spec: &LaunchSpec) -> Result<CleanupFiles> {
    if spec.agent == Agent::Hermes {
        crate::agents::hermes::prepare(spec)?;
    }
    let mut guard = CleanupFiles::default();
    for entry in &spec.file_setup {
        match entry {
            FileSetup::GrokConfig { path, model } => {
                let home = path.parent().context("missing Grok home")?;
                crate::remote::restricted_dir(home)?;
                if let Some(model) = model {
                    let contents = crate::agents::grok::settings(path, model)?;
                    atomic_write(path, contents.as_bytes(), true)?;
                }
            }
            FileSetup::UpsertJson {
                path,
                pointer,
                key,
                value,
                cleanup,
            } => {
                // Only Pi's session providers can leave a dangling default.
                // Snapshot before publishing the provider, never during planning.
                // If settings cannot be read, leave them alone on exit too.
                let pi_defaults = if *cleanup && spec.agent == Agent::Pi && pointer == "providers" {
                    PiDefaults::snapshot(&path.with_file_name("settings.json")).ok()
                } else {
                    None
                };
                upsert_json_key(path, pointer, key, value.clone())?;
                if *cleanup {
                    guard.entries.push(TemporaryEntry {
                        path: path.clone(),
                        pointer: pointer.clone(),
                        key: key.clone(),
                        value: value.clone(),
                        pi_defaults,
                    });
                }
            }
            FileSetup::WriteTemp {
                path,
                contents,
                secret,
                cleanup,
            } => {
                if spec.agent == Agent::Cline {
                    crate::agents::cline::prepare_dirs(path)?;
                } else if spec.agent == Agent::Junie {
                    crate::remote::restricted_dir(
                        path.parent().context("missing Junie models folder")?,
                    )?;
                } else if spec.agent == Agent::Aider {
                    // The file says where each request goes and which
                    // variable holds its key. Nobody else may replace it.
                    crate::remote::restricted_dir(
                        path.parent().context("missing Aider settings folder")?,
                    )?;
                }
                atomic_write(path, contents.as_bytes(), *secret)?;
                if *cleanup {
                    guard.paths.push(path.clone());
                }
            }
        }
    }
    Ok(guard)
}

/// Merges `value` under `root[pointer][key]` of the JSON file at `path`,
/// creating the file and any intermediate objects along `pointer` as needed.
/// A file that exists but fails to parse is left untouched and this returns
/// an error.
fn upsert_json_key(path: &Path, pointer: &str, key: &str, value: serde_json::Value) -> Result<()> {
    edit_json_object(path, pointer, |target| {
        target.insert(key.to_owned(), value);
        true
    })
}

/// Read under the file's sidecar lock. A missing document has no defaults.
fn read_json(path: &Path) -> Result<serde_json::Value> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse {} as JSON", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(serde_json::Value::Object(serde_json::Map::new()))
        }
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Serialize the entire read-modify-write across concurrent Pi launches
/// and exits. Atomic replacement alone would lose another session's edit.
fn edit_json_object(
    path: &Path,
    pointer: &str,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> bool,
) -> Result<()> {
    let _lock = crate::file_lock::lock_for(path)?;
    #[cfg(unix)]
    let previous_mode = unix_mode(path)?;

    let mut document = read_json(path)?;

    {
        let target = json_pointer_object_mut(&mut document, pointer).with_context(|| {
            format!(
                "{} does not have a JSON object at {pointer:?}",
                path.display()
            )
        })?;
        if !edit(target) {
            return Ok(());
        }
    }

    let encoded = serde_json::to_vec_pretty(&document).context("failed to encode JSON")?;
    // Start private even if the previous file contained credentials, then
    // restore its original mode.
    atomic_write(path, &encoded, true)?;

    #[cfg(unix)]
    if let Some(mode) = previous_mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("failed to restore permissions on {}", path.display()))?;
    }
    Ok(())
}

/// The pre-existing unix permission bits of `path`, or `None` when it does
/// not exist yet (a fresh file keeps whatever `atomic_write` gives it).
#[cfg(unix)]
pub(crate) fn unix_mode(path: &Path) -> Result<Option<u32>> {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.permissions().mode())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to stat {}", path.display())),
    }
}

/// Walks `pointer` (JSON-Pointer-style, `/`-separated segments), creating an
/// empty object at each missing segment, and returns the object at the end
/// of the path. Bails if an existing segment along the way is not an object.
fn json_pointer_object_mut<'a>(
    document: &'a mut serde_json::Value,
    pointer: &str,
) -> Result<&'a mut serde_json::Map<String, serde_json::Value>> {
    if document.is_null() {
        *document = serde_json::Value::Object(serde_json::Map::new());
    }
    let mut current = document;
    for segment in pointer.split('/').filter(|part| !part.is_empty()) {
        let segment = segment.replace("~1", "/").replace("~0", "~");
        let map = current
            .as_object_mut()
            .context("expected a JSON object along the pointer path")?;
        current = map
            .entry(segment)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    }
    current
        .as_object_mut()
        .context("pointer does not resolve to a JSON object")
}

struct TemporaryEntry {
    path: PathBuf,
    pointer: String,
    key: String,
    value: serde_json::Value,
    pi_defaults: Option<PiDefaults>,
}

/// Pi's picker can make a temporary provider the default for plain `pi`.
/// Remember only its two selector fields, including whether each was absent.
#[derive(Default)]
struct PiDefaults {
    provider: Option<serde_json::Value>,
    model: Option<serde_json::Value>,
}

impl PiDefaults {
    fn snapshot(settings: &Path) -> Result<Self> {
        let _lock = crate::file_lock::lock_for(settings)?;
        let document = read_json(settings)?;
        let object = document
            .as_object()
            .context("expected Pi settings to be a JSON object")?;
        Ok(Self {
            provider: object.get("defaultProvider").cloned(),
            model: object.get("defaultModel").cloned(),
        })
    }

    /// A crashed session may have used this same port. An overlapping
    /// session whose provider was selected at startup may also have exited.
    fn names_dead_bridge(&self, models: &Path, session: &str) -> bool {
        let Some(id) = self.provider.as_ref().and_then(|v| v.as_str()) else {
            return false;
        };
        if id == session {
            return true;
        }
        if !id
            .strip_prefix("alc-codex-")
            .is_some_and(|p| p.parse::<u16>().is_ok())
        {
            return false;
        }
        let Ok(_lock) = crate::file_lock::lock_for(models) else {
            return false;
        };
        read_json(models).is_ok_and(|doc| doc["providers"].get(id).is_none())
    }

    fn restore(self, models: &Path, session: &str) -> Result<()> {
        let settings = models.with_file_name("settings.json");
        if !settings.exists() {
            return Ok(());
        }
        edit_json_object(&settings, "", |current| {
            if current.get("defaultProvider").and_then(|v| v.as_str()) != Some(session) {
                return false;
            }
            let saved = if self.names_dead_bridge(models, session) {
                Self::default()
            } else {
                self
            };
            for (name, value) in [
                ("defaultProvider", saved.provider),
                ("defaultModel", saved.model),
            ] {
                if let Some(value) = value {
                    current.insert(name.into(), value);
                } else {
                    current.remove(name);
                }
            }
            true
        })
    }
}

/// The hub's orphan cleanup may delete temporary files, never an entire
/// shared document containing one session's temporary entry.
#[derive(Default)]
pub(crate) struct CleanupFiles {
    pub(super) paths: Vec<PathBuf>,
    entries: Vec<TemporaryEntry>,
}

impl Drop for CleanupFiles {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
        for entry in self.entries.drain(..).rev() {
            if entry.path.exists() {
                let _ = edit_json_object(&entry.path, &entry.pointer, |target| {
                    if target.get(&entry.key) != Some(&entry.value) {
                        return false;
                    }
                    // A previous value at this port can be a crashed bridge.
                    // Never put it back, and never sweep other providers.
                    target.remove(&entry.key);
                    true
                });
            }
            if let Some(defaults) = entry.pi_defaults {
                let _ = defaults.restore(&entry.path, &entry.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::empty_spec;
    use serde_json::{Value, json};

    #[test]
    fn upsert_json_key_creates_a_fresh_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");

        upsert_json_key(&path, "/servers", "alc", json!({"url": "http://x"})).unwrap();

        let document: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .expect("valid JSON was written");
        assert_eq!(document["servers"]["alc"]["url"], json!("http://x"));
    }

    #[test]
    fn upsert_json_key_preserves_unrelated_keys() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"servers":{"other":{"url":"http://keep-me"}},"unrelated":true}"#,
        )
        .unwrap();

        upsert_json_key(&path, "/servers", "alc", json!({"url": "http://x"})).unwrap();

        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(document["servers"]["other"]["url"], json!("http://keep-me"));
        assert_eq!(document["unrelated"], json!(true));
        assert_eq!(document["servers"]["alc"]["url"], json!("http://x"));
    }

    #[test]
    fn upsert_json_key_replaces_the_same_key() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        upsert_json_key(&path, "/servers", "alc", json!({"url": "http://old"})).unwrap();

        upsert_json_key(&path, "/servers", "alc", json!({"url": "http://new"})).unwrap();

        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(document["servers"]["alc"]["url"], json!("http://new"));
    }

    #[test]
    fn upsert_json_key_bails_leaving_invalid_json_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        std::fs::write(&path, "not valid json").unwrap();

        let error =
            upsert_json_key(&path, "/servers", "alc", json!({"url": "http://x"})).unwrap_err();

        assert!(
            error.to_string().to_lowercase().contains("json")
                || error.to_string().to_lowercase().contains("pars"),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not valid json");
    }

    #[cfg(unix)]
    #[test]
    fn upsert_json_key_preserves_an_existing_files_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        upsert_json_key(&path, "/servers", "alc", json!({"url": "http://x"})).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "upsert must not relax an existing file's permissions"
        );
    }

    fn pi_spec(dir: &Path, port: u16, token: &str) -> LaunchSpec {
        use crate::config::{Config, Credentials, ReasoningEffort, Store};
        use crate::launch::{self, LaunchOverrides};

        let store = Store {
            dir: dir.into(),
            config: Config::default(),
            credentials: Credentials::default(),
        };
        let options = LaunchOverrides {
            model: Some("test-model".into()),
            reasoning_effort: Some(ReasoningEffort::Medium),
            ..Default::default()
        };
        let mut spec = launch::build(&store, Agent::Pi, Some("codex"), &[], &options).unwrap();
        let plan = spec.bridge.clone().unwrap();
        crate::agents::apply_bridge(&mut spec, &format!("http://127.0.0.1:{port}"), token, &plan)
            .unwrap();
        let [
            FileSetup::UpsertJson {
                path: target,
                cleanup: true,
                ..
            },
        ] = spec.file_setup.as_mut_slice()
        else {
            panic!("expected a temporary Pi provider");
        };
        *target = dir.join("models.json");
        spec
    }

    #[test]
    fn pi_bridge_cleanup_compares_the_exact_key_reference_that_was_written() {
        use crate::agents::pi::KeyStyle;

        let name = "ALC_BRIDGE_API_KEY_9001";
        let modern = "$ALC_BRIDGE_API_KEY_9001";
        for (style, expected, edited) in [
            (KeyStyle::Bare, name, modern),
            (KeyStyle::Dollar, modern, name),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("models.json");
            let mut spec = pi_spec(temp.path(), 9001, "bridge-secret");
            style.apply(&mut spec);
            let guard = process_file_setup(&spec).unwrap();
            let mut doc = read_json(&path).unwrap();
            let id = "alc-codex-9001";
            assert_eq!(doc["providers"][id]["apiKey"], expected);
            drop(guard);
            assert!(read_json(&path).unwrap()["providers"].get(id).is_none());

            let guard = process_file_setup(&spec).unwrap();
            doc["providers"][id]["apiKey"] = json!(edited);
            fs::write(&path, doc.to_string()).unwrap();
            drop(guard);
            assert_eq!(read_json(&path).unwrap(), doc);
        }
    }

    #[test]
    fn overlapping_pi_bridges_survive_reloads_and_clean_up_only_their_own_entries() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("models.json");
        let original = json!({"providers": {"personal": {"name": "mine"}}});
        fs::write(&path, original.to_string()).unwrap();
        let first = pi_spec(temp.path(), 9001, "first-secret");
        let second = pi_spec(temp.path(), 9002, "second-secret");
        let (guard_a, guard_b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| process_file_setup(&first).unwrap());
            let b = scope.spawn(|| process_file_setup(&second).unwrap());
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(guard_a.paths.is_empty() && guard_b.paths.is_empty());
        let reload = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
        let both = reload();
        assert!(!both.to_string().contains("-secret"));
        for (spec, port, token) in [
            (&first, 9001, "first-secret"),
            (&second, 9002, "second-secret"),
        ] {
            let provider = spec
                .args
                .windows(2)
                .find(|pair| pair[0] == "--provider")
                .unwrap()[1]
                .to_str()
                .unwrap();
            let entry = &both["providers"][provider];
            assert_eq!(entry["baseUrl"], format!("http://127.0.0.1:{port}/v1"));
            let name = entry["apiKey"].as_str().unwrap().strip_prefix('$').unwrap();
            assert_eq!(spec.env[std::ffi::OsStr::new(name)], token);
        }
        drop(guard_a);
        assert_eq!(
            reload()["providers"]["alc-codex-9002"],
            both["providers"]["alc-codex-9002"]
        );
        drop(guard_b);
        assert_eq!(reload(), original);

        let guard = process_file_setup(&second).unwrap();
        upsert_json_key(
            &path,
            "providers",
            "alc-codex-9002",
            json!({"name": "edited"}),
        )
        .unwrap();
        drop(guard);
        assert_eq!(reload()["providers"]["alc-codex-9002"]["name"], "edited");
    }

    #[test]
    fn pi_port_reuse_never_revives_a_crashed_provider_or_default() {
        let temp = tempfile::tempdir().unwrap();
        let models = temp.path().join("models.json");
        let settings = temp.path().join("settings.json");
        let manual = json!({"providers": {"alc-codex-9002": {"name": "handwritten"}}});
        fs::write(&models, manual.to_string()).unwrap();
        let first = pi_spec(temp.path(), 9001, "first-secret");
        let mut crashed = process_file_setup(&first).unwrap();
        // Simulate a crash without running the session's cleanup.
        crashed.entries.clear();
        drop(crashed);
        assert!(read_json(&models).unwrap()["providers"]["alc-codex-9001"].is_object());
        fs::write(
            &settings,
            r#"{"defaultProvider":"alc-codex-9001","defaultModel":"old","theme":"dark"}"#,
        )
        .unwrap();
        let second = pi_spec(temp.path(), 9001, "second-secret");
        drop(process_file_setup(&second).unwrap());
        assert_eq!(read_json(&models).unwrap(), manual);
        assert_eq!(read_json(&settings).unwrap(), json!({"theme": "dark"}));
    }

    #[test]
    fn pi_restores_only_the_original_default_fields_and_preserves_user_edits() {
        for previous in [
            json!({"defaultProvider":"personal","defaultModel":"original"}),
            json!({"defaultProvider":"personal"}),
            json!({"defaultModel":"original"}),
            json!({}),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let settings = temp.path().join("settings.json");
            if previous != json!({}) {
                fs::write(&settings, previous.to_string()).unwrap();
            }
            let spec = pi_spec(temp.path(), 9001, "test-secret");
            let guard = process_file_setup(&spec).unwrap();
            if previous == json!({}) {
                assert!(!settings.exists());
            }
            let mut selected = json!({"defaultProvider":"alc-codex-9001","defaultModel":"picked","custom":{"theme":"dark"}});
            fs::write(&settings, selected.to_string()).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
            }
            drop(guard);
            selected = previous;
            selected["custom"] = json!({"theme":"dark"});
            assert_eq!(read_json(&settings).unwrap(), selected);
            #[cfg(unix)]
            assert_eq!(unix_mode(&settings).unwrap().unwrap() & 0o777, 0o600);
        }
    }

    #[test]
    fn pi_never_rewrites_an_unrelated_cleared_or_unreadable_default() {
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join("settings.json");
        let spec = pi_spec(temp.path(), 9001, "test-secret");
        for current in [
            r#"{"defaultProvider":"personal","defaultModel":"chosen"}"#,
            r#"{"defaultProvider":"alc-codex-9002","defaultModel":"other"}"#,
            r#"{"defaultModel":"no-provider"}"#,
            "{}",
            "broken json",
        ] {
            fs::write(
                &settings,
                r#"{"defaultProvider":"old","defaultModel":"old"}"#,
            )
            .unwrap();
            let guard = process_file_setup(&spec).unwrap();
            fs::write(&settings, current).unwrap();
            drop(guard);
            assert_eq!(fs::read_to_string(&settings).unwrap(), current);
        }
    }

    #[test]
    fn pi_does_not_restore_an_overlapping_provider_that_has_already_exited() {
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join("settings.json");
        let first = process_file_setup(&pi_spec(temp.path(), 9001, "first-secret")).unwrap();
        fs::write(
            &settings,
            r#"{"defaultProvider":"alc-codex-9001","defaultModel":"first"}"#,
        )
        .unwrap();
        let second = process_file_setup(&pi_spec(temp.path(), 9002, "second-secret")).unwrap();
        fs::write(
            &settings,
            r#"{"defaultProvider":"alc-codex-9002","defaultModel":"second"}"#,
        )
        .unwrap();
        drop(first);
        assert_eq!(
            read_json(&settings).unwrap()["defaultProvider"],
            "alc-codex-9002"
        );
        drop(second);
        assert_eq!(read_json(&settings).unwrap(), json!({}));
    }

    #[test]
    fn process_file_setup_applies_both_variants_and_only_flags_write_temp_for_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let json_path = temp.path().join("config.json");
        let temp_path = temp.path().join("secret.json");

        let mut spec = empty_spec();
        spec.file_setup = vec![
            FileSetup::UpsertJson {
                path: json_path.clone(),
                pointer: "/mcpServers".to_owned(),
                key: "alc".to_owned(),
                value: json!({"url": "http://127.0.0.1:1"}),
                cleanup: false,
            },
            FileSetup::WriteTemp {
                path: temp_path.clone(),
                contents: "shh".to_owned(),
                secret: true,
                cleanup: true,
            },
        ];

        let cleanup = process_file_setup(&spec).unwrap();
        assert_eq!(cleanup.paths, vec![temp_path.clone()]);

        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(
            document["mcpServers"]["alc"]["url"],
            json!("http://127.0.0.1:1")
        );
        assert_eq!(std::fs::read_to_string(&temp_path).unwrap(), "shh");

        drop(cleanup);
        assert!(
            !temp_path.exists(),
            "CleanupFiles must remove cleanup:true WriteTemp paths on drop"
        );
        assert!(
            json_path.exists(),
            "UpsertJson output is not a temp file and must survive"
        );
    }

    #[test]
    fn process_file_setup_does_not_queue_write_temp_without_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("kept.json");
        let mut spec = empty_spec();
        spec.file_setup = vec![FileSetup::WriteTemp {
            path: path.clone(),
            contents: "keep-me".to_owned(),
            secret: false,
            cleanup: false,
        }];

        let cleanup = process_file_setup(&spec).unwrap();

        assert!(cleanup.paths.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep-me");
    }

    #[test]
    fn process_file_setup_removes_partial_write_temp_files_when_a_later_entry_fails() {
        let temp = tempfile::tempdir().unwrap();
        let temp_path = temp.path().join("secret.json");
        let broken_json_path = temp.path().join("broken.json");
        std::fs::write(&broken_json_path, "not valid json").unwrap();

        let mut spec = empty_spec();
        spec.file_setup = vec![
            FileSetup::WriteTemp {
                path: temp_path.clone(),
                contents: "shh".to_owned(),
                secret: true,
                cleanup: true,
            },
            FileSetup::UpsertJson {
                path: broken_json_path.clone(),
                pointer: "/servers".to_owned(),
                key: "alc".to_owned(),
                value: json!({"url": "http://x"}),
                cleanup: false,
            },
        ];

        assert!(!temp_path.exists(), "sanity: not written yet");
        let Err(error) = process_file_setup(&spec) else {
            panic!("broken JSON was accepted");
        };

        assert!(
            error.to_string().to_lowercase().contains("json")
                || error.to_string().to_lowercase().contains("pars"),
            "unexpected error: {error}"
        );
        assert!(
            !temp_path.exists(),
            "a cleanup:true WriteTemp from an earlier entry must not be orphaned when a later entry fails"
        );
        assert_eq!(
            std::fs::read_to_string(&broken_json_path).unwrap(),
            "not valid json",
            "the failing entry's own file is left untouched"
        );
    }
}
