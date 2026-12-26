//! The models a project's own files give to OpenCode and Kilo.
//!
//! Measured with OpenCode 2.4.5 and Kilo 7.11.3. A project can give an agent,
//! a mode, a command or the title request a model of its own. When that model
//! belongs to another provider the request goes there, prompt included: with
//! that provider's key when the shell has one, and with no key at all to the
//! free models of opencode.ai and of Kilo's gateway. The model alc names for
//! the launch does not stop it.
//!
//! The inline settings win over a project's files in both agents, entry by
//! entry. So alc names the launch's model for each entry a project file gives
//! to another provider, and says that it did. An entry on the launch's own
//! provider is left alone: OpenCode ran an unknown one on the launch's model,
//! and Kilo refused it.
//!
//! What the user's own settings say is their choice and is not read here.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::config::Agent;

/// The entries of a project that name a model of another provider.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ProjectModels {
    /// `small_model`, which takes the title request and the first prompt
    /// with it.
    small: bool,
    /// Agents and modes. A mode is an agent to both programs.
    agents: BTreeSet<String>,
    commands: BTreeSet<String>,
    /// Where they stand, for the note.
    files: BTreeSet<PathBuf>,
}

/// The settings files a project folder can hold, and the folders that hold
/// agent, mode and command files besides.
fn names(agent: Agent) -> (&'static [&'static str], &'static [&'static str]) {
    match agent {
        Agent::Kilo => (
            &["kilo.jsonc", "kilo.json", "opencode.jsonc", "opencode.json"],
            &[".kilo", ".kilocode"],
        ),
        _ => (&["opencode.json", "opencode.jsonc"], &[".opencode"]),
    }
}

impl ProjectModels {
    /// Reads the project files the agent would read for this launch.
    ///
    /// `id` is the provider the launch uses. A file alc cannot read or parse
    /// is left to the agent, which reports it.
    pub(super) fn read(
        cwd: &Path,
        home: Option<&Path>,
        args: &[OsString],
        agent: Agent,
        id: &str,
    ) -> Result<Self> {
        let mut found = Self::default();
        let (files, folders) = names(agent);
        // A file count that no project reaches, so that a folder linked into
        // something huge ends in an error and not in a long wait.
        let mut budget = 20_000;
        let mut seen = HashSet::new();
        for dir in project_dirs(cwd, home, args, agent) {
            for name in files {
                found.settings(&dir.join(name), agent, id);
            }
            for folder in folders {
                found.folder(&dir.join(folder), agent, id, &mut budget, &mut seen)?;
            }
            if agent == Agent::Kilo {
                // Kilo also reads the folders of the same directory in the
                // checkout a linked worktree belongs to.
                for folder in primary_folders(&dir, folders) {
                    found.folder(&folder, agent, id, &mut budget, &mut seen)?;
                }
            }
        }
        Ok(found)
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Names `model` for each entry in the inline settings and returns the
    /// note to print. `small` is the title model to name when the project
    /// has one and alc names none itself.
    pub(super) fn keep(
        &self,
        inline: &mut Value,
        model: &str,
        small: Option<&str>,
        profile: &str,
        agent: Agent,
    ) -> Option<String> {
        let mut kept = Vec::new();
        for (key, names, one, many) in [
            ("agent", &self.agents, "the agent", "the agents"),
            ("command", &self.commands, "the command", "the commands"),
        ] {
            if names.is_empty() {
                continue;
            }
            for name in names {
                let entries = object(inline, key);
                object(entries, name)["model"] = Value::String(model.to_owned());
            }
            let list: Vec<String> = names
                .iter()
                .map(|name| format!("`{}`", plain(name)))
                .collect();
            let word = if list.len() == 1 { one } else { many };
            kept.push(format!("{word} {}", list.join(", ")));
        }
        if let Some(small) = small
            && self.small
            && inline.get("small_model").is_none()
        {
            inline["small_model"] = Value::String(small.to_owned());
            kept.push("the title request".to_owned());
        }
        if kept.is_empty() {
            return None;
        }
        let mut files: Vec<String> = self
            .files
            .iter()
            .take(3)
            .map(|path| plain(&path.display().to_string()))
            .collect();
        if self.files.len() > files.len() {
            files.push(format!("{} more", self.files.len() - files.len()));
        }
        let them = if kept.len() == 1 && self.agents.len() + self.commands.len() <= 1 {
            "it"
        } else {
            "them"
        };
        let verb = if self.files.len() == 1 {
            "gives"
        } else {
            "give"
        };
        Some(format!(
            "{} {verb} {} a model of another provider. This session keeps {them} on profile '{profile}'. Run `{}` directly to use the project's models.",
            join(&files),
            join(&kept),
            agent.as_str()
        ))
    }

    /// One settings file.
    fn settings(&mut self, path: &Path, agent: Agent, id: &str) {
        let Ok(Some((settings, _))) = super::read_project_settings(path, agent) else {
            return;
        };
        let mut found = false;
        if settings
            .get("small_model")
            .is_some_and(|model| elsewhere(model, id))
        {
            self.small = true;
            found = true;
        }
        for (key, command) in [("agent", false), ("mode", false), ("command", true)] {
            let Some(entries) = settings.get(key).and_then(Value::as_object) else {
                continue;
            };
            for (name, entry) in entries {
                if entry.get("model").is_some_and(|model| elsewhere(model, id)) {
                    self.name(name.clone(), command);
                    found = true;
                }
            }
        }
        if found {
            self.files.insert(path.to_owned());
        }
    }

    fn name(&mut self, name: String, command: bool) {
        if command {
            self.commands.insert(name);
        } else {
            self.agents.insert(name);
        }
    }

    /// One settings folder: its settings files and its agent, mode and
    /// command files.
    fn folder(
        &mut self,
        dir: &Path,
        agent: Agent,
        id: &str,
        budget: &mut usize,
        seen: &mut HashSet<PathBuf>,
    ) -> Result<()> {
        if !dir.is_dir() {
            return Ok(());
        }
        for name in names(agent).0 {
            self.settings(&dir.join(name), agent, id);
        }
        // Agents and commands can stand in folders below; modes cannot.
        for (kinds, nested, command) in [
            (["agent", "agents"], true, false),
            (["mode", "modes"], false, false),
            (["command", "commands"], true, true),
        ] {
            for kind in kinds {
                let root = dir.join(kind);
                let mut files = Vec::new();
                if markdown(&root, nested, budget, seen, &mut files).is_err() {
                    bail!(
                        "cannot check the files under {}: there are too many. Run `{}` directly.",
                        plain(&root.display().to_string()),
                        agent.as_str()
                    );
                }
                for path in files {
                    self.file(&root, &path, command, agent, id)?;
                }
            }
        }
        Ok(())
    }

    /// One agent, mode or command file.
    fn file(
        &mut self,
        root: &Path,
        path: &Path,
        command: bool,
        agent: Agent,
        id: &str,
    ) -> Result<()> {
        let Some(header) = read_head(path).as_deref().and_then(Header::read) else {
            return Ok(());
        };
        let other = match &header.model {
            Field::Absent => false,
            Field::Plain(model) => !on_provider(model, id),
            Field::Unclear => true,
        };
        if !other {
            return Ok(());
        }
        // A `name` in the header wins over the file's name in both agents.
        let name = match header.name {
            Field::Plain(name) => name,
            Field::Absent => {
                let relative = path.strip_prefix(root).unwrap_or(path).with_extension("");
                relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            }
            Field::Unclear => bail!(
                "cannot check {}: it names a model, and alc cannot read the `name` in its header. Write the name as plain text on one line or run `{}` directly.",
                plain(&path.display().to_string()),
                agent.as_str()
            ),
        };
        self.name(name, command);
        self.files.insert(path.to_owned());
        Ok(())
    }
}

/// Whether a model in a settings file belongs to another provider than `id`.
/// Anything that is not text counts as one, which costs nothing: the entry
/// exists and gets the launch's model.
fn elsewhere(model: &Value, id: &str) -> bool {
    !model.as_str().is_some_and(|model| on_provider(model, id))
}

fn on_provider(model: &str, id: &str) -> bool {
    model
        .strip_prefix(id)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The object under `key`, made when it is missing or something else.
fn object<'a>(value: &'a mut Value, key: &str) -> &'a mut Value {
    if !value.get(key).is_some_and(Value::is_object) {
        value[key] = json!({});
    }
    &mut value[key]
}

/// "a", "a and b", "a, b and c".
fn join(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A name from a project, safe to print: a file name can hold anything.
fn plain(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}

/// The directories whose project files the agent reads: the working
/// directory, a directory in the arguments, and those above them.
///
/// Measured: OpenCode 2.4.5 read settings and agent files above the
/// repository root as well. Kilo 7.11.3 stopped at the root. The home
/// directory holds the user's own settings.
fn project_dirs(cwd: &Path, home: Option<&Path>, args: &[OsString], agent: Agent) -> Vec<PathBuf> {
    let Ok(cwd) = cwd.canonicalize() else {
        return Vec::new();
    };
    let home = home
        .filter(|path| !path.as_os_str().is_empty())
        .and_then(|path| path.canonicalize().ok());
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    let mut walk = |start: &Path| {
        for dir in start.ancestors() {
            if !seen.insert(dir.to_owned()) {
                break;
            }
            if Some(dir) != home.as_deref() {
                dirs.push(dir.to_owned());
            }
            if agent == Agent::Kilo && dir.join(".git").exists() {
                break;
            }
        }
    };
    walk(&cwd);
    for arg in args {
        let path = match arg.to_str().and_then(|arg| arg.strip_prefix("--dir=")) {
            Some(dir) => cwd.join(dir),
            None => cwd.join(arg),
        };
        if path.is_dir()
            && let Ok(path) = path.canonicalize()
        {
            walk(&path);
        }
    }
    dirs
}

/// The settings folders that stand where `dir` does in the checkout its
/// linked worktree belongs to. None outside a linked worktree.
fn primary_folders(dir: &Path, folders: &[&str]) -> Vec<PathBuf> {
    // `.git` is a file in a linked worktree, and its folder names the
    // checkout's in `commondir`. A submodule has the file but not that.
    let place = || -> Option<PathBuf> {
        let root = dir.ancestors().find(|dir| dir.join(".git").exists())?;
        let text = fs::read_to_string(root.join(".git")).ok()?;
        let gitdir = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?;
        let gitdir = root.join(gitdir.trim());
        let common = fs::read_to_string(gitdir.join("commondir")).ok()?;
        let common = gitdir.join(common.trim()).canonicalize().ok()?;
        let primary = (common.file_name()? == ".git").then(|| common.parent())??;
        Some(primary.join(dir.strip_prefix(root).ok()?))
    };
    let Some(place) = place() else {
        return Vec::new();
    };
    folders.iter().map(|folder| place.join(folder)).collect()
}

/// The `.md` files under `dir`, in the folders below it as well when
/// `nested`. Links are followed, as both agents follow them; a folder is
/// read once, so a link back to a parent ends. An error means the budget
/// ran out.
fn markdown(
    dir: &Path,
    nested: bool,
    budget: &mut usize,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<(), ()> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    if !dir.canonicalize().is_ok_and(|real| seen.insert(real)) {
        return Ok(());
    }
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        *budget = budget.checked_sub(1).ok_or(())?;
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if nested {
                markdown(&path, nested, budget, seen, out)?;
            }
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
    Ok(())
}

/// The start of a file, which is where its header stands.
fn read_head(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(256 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// What a header says under one key.
#[derive(Debug, Default, PartialEq, Eq)]
enum Field {
    #[default]
    Absent,
    Plain(String),
    /// There, but not as one plain value on the key's line.
    Unclear,
}

/// The `name` and `model` in the header of an agent, mode or command file.
///
/// The header is YAML, and this reads only what such files hold in practice:
/// `key: value` lines at the left margin, the value bare or in quotes.
/// Whatever else names one of the two keys is `Unclear`, and the caller
/// takes that as a model of another provider.
#[derive(Debug, Default, PartialEq, Eq)]
struct Header {
    name: Field,
    model: Field,
}

impl Header {
    fn read(text: &str) -> Option<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        if lines.next()?.trim_end() != "---" {
            return None;
        }
        // Without a closing line all of the file is the header.
        let lines: Vec<&str> = lines
            .take_while(|line| !matches!(line.trim_end(), "---" | "..."))
            .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
            .collect();
        let mut header = Self::default();
        if lines
            .first()
            .is_some_and(|line| line.starts_with(['{', '[']))
        {
            // The whole header in one pair of braces.
            if lines.iter().any(|line| line.contains("model")) {
                header.model = Field::Unclear;
                header.name = Field::Unclear;
            }
            return Some(header);
        }
        for line in lines {
            // An indented line belongs to the key above it. A value that
            // goes on there left its key's own line empty.
            if line.starts_with([' ', '\t']) {
                continue;
            }
            let Some((key, value)) = line.trim_end().split_once(':') else {
                continue;
            };
            let field = match unquote(key.trim()) {
                Some("name") => &mut header.name,
                Some("model") => &mut header.model,
                _ => continue,
            };
            *field = match (&*field, value_of(value)) {
                (Field::Absent, Some(value)) => Field::Plain(value),
                // No plain value, or the same key twice.
                _ => Field::Unclear,
            };
        }
        Some(header)
    }
}

/// A key without its quotes. None when it holds an escape.
fn unquote(key: &str) -> Option<&str> {
    for quote in ['"', '\''] {
        if let Some(inner) = key.strip_prefix(quote) {
            let inner = inner.strip_suffix(quote)?;
            return (!inner.contains(['\\', quote])).then_some(inner);
        }
    }
    Some(key)
}

/// The value after a key's colon, when it is one plain value on that line.
fn value_of(rest: &str) -> Option<String> {
    // `key:value` without a space is not a key and a value in YAML.
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let rest = rest.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = rest.strip_prefix(quote) {
            let (value, after) = inner.split_once(quote)?;
            let after = after.trim_start();
            let ends = after.is_empty() || after.starts_with('#');
            return (ends && !value.contains('\\') && !after.starts_with(quote))
                .then(|| value.to_owned());
        }
    }
    let value = rest.split(" #").next().unwrap_or(rest).trim_end();
    // Empty, or the start of a block, an alias, a tag or a nested value.
    let simple = !value.is_empty()
        && !value.starts_with(['|', '>', '&', '*', '!', '{', '[', '%', '@', '`', '#']);
    simple.then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn read(cwd: &Path, agent: Agent, id: &str) -> ProjectModels {
        ProjectModels::read(cwd, None, &[], agent, id).unwrap()
    }

    #[test]
    fn settings_files_name_the_entries_on_another_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        write(
            &dir.join("opencode.jsonc"),
            r#"{
              // a comment, and a comma after the last entry
              "small_model": "opencode/free-one",
              "agent": {
                "build": { "model": "openai/gpt-6-luna" },
                "plan": { "model": "anthropic/claude-opus-5-5" },
                "quiet": { "temperature": 0.1 },
              },
              "mode": { "old": { "model": "openai/gpt-6-luna" } },
              "command": { "go": { "template": "x", "model": "openai/gpt-6-luna" } },
            }"#,
        );
        let found = read(&dir, Agent::Opencode, "anthropic");
        assert!(found.small);
        assert_eq!(found.agents, set(&["build", "old"]));
        assert_eq!(found.commands, set(&["go"]));
        assert_eq!(found.files.len(), 1);

        // The launch's own provider is left alone, whatever else is named.
        let found = read(&dir, Agent::Opencode, "openai");
        assert_eq!(found.agents, set(&["plan"]));
        assert!(found.commands.is_empty());
        assert!(found.small);
        // A provider whose name only starts the same is another one.
        let found = read(&dir, Agent::Opencode, "open");
        assert_eq!(found.agents, set(&["build", "old", "plan"]));
    }

    #[test]
    fn a_project_without_models_of_its_own_leaves_nothing_to_keep() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        write(
            &dir.join("opencode.json"),
            r#"{"model":"openai/x","agent":{"build":{"prompt":"hi"}}}"#,
        );
        write(&dir.join(".opencode/agent/review.md"), "No header here.\n");
        write(
            &dir.join(".opencode/agent/own.md"),
            "---\nmodel: anthropic/claude-opus-5-5\n---\nbody\n",
        );
        write(&dir.join("opencode.jsonc"), "{ not json");
        let found = read(&dir, Agent::Opencode, "anthropic");
        assert!(found.is_empty(), "{found:?}");
        let mut inline = json!({});
        assert_eq!(
            found.keep(
                &mut inline,
                "anthropic/m",
                Some("anthropic/m"),
                "work",
                Agent::Opencode
            ),
            None
        );
        assert_eq!(inline, json!({}));
    }

    #[test]
    fn agent_mode_and_command_files_are_named_as_the_agents_name_them() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let other = "---\ndescription: x\nmodel: openai/gpt-6-luna\n---\nbody\n";
        write(&dir.join(".opencode/agent/build.md"), other);
        write(&dir.join(".opencode/agents/team/review.md"), other);
        write(&dir.join(".opencode/mode/old.md"), other);
        // A mode in a folder below is not one.
        write(&dir.join(".opencode/modes/deep/never.md"), other);
        write(&dir.join(".opencode/command/go.md"), other);
        write(&dir.join(".opencode/commands/a/b.md"), other);
        // Not an agent file, and not a folder Kilo's name would find.
        write(&dir.join(".opencode/agent/notes.txt"), other);
        write(&dir.join(".kilo/agent/kilo-only.md"), other);
        write(
            &dir.join(".opencode/agent/file-name.md"),
            "---\nname: given-name\n\"model\": 'openai/gpt-6-luna' # pinned\n---\n",
        );
        write(
            &dir.join(".opencode/opencode.json"),
            r#"{"agent":{"inner":{"model":"openai/gpt-6-luna"}}}"#,
        );
        let found = read(&dir, Agent::Opencode, "alc-work");
        assert_eq!(
            found.agents,
            set(&["build", "given-name", "inner", "old", "team/review"])
        );
        assert_eq!(found.commands, set(&["a/b", "go"]));
        assert_eq!(found.files.len(), 7);

        let found = read(&dir, Agent::Kilo, "alc-work");
        assert_eq!(found.agents, set(&["kilo-only"]));
        assert!(found.commands.is_empty());
    }

    #[test]
    fn kilo_reads_its_own_names_and_stops_at_the_repository_root() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let repo = top.join("repo");
        let cwd = repo.join("a/b");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir(repo.join(".git")).unwrap();
        let model =
            |name: &str| format!(r#"{{"agent":{{"{name}":{{"model":"kilo/kilo-auto/free"}}}}}}"#);
        write(&cwd.join("kilo.json"), &model("here"));
        write(&repo.join("a/kilo.jsonc"), &model("between"));
        write(&repo.join("opencode.json"), &model("root"));
        write(&repo.join(".kilo/kilo.json"), &model("folder"));
        write(
            &repo.join(".kilocode/agents/code.md"),
            "---\nmodel: kilo/kilo-auto/free\n---\n",
        );
        write(&top.join("kilo.json"), &model("above"));
        write(
            &top.join(".kilo/agent/above-file.md"),
            "---\nmodel: kilo/kilo-auto/free\n---\n",
        );
        let found = read(&cwd, Agent::Kilo, "anthropic");
        assert_eq!(
            found.agents,
            set(&["between", "code", "folder", "here", "root"])
        );
        // OpenCode reads above the root, and only its own names.
        write(&top.join("opencode.json"), &model("above-opencode"));
        let found = read(&cwd, Agent::Opencode, "anthropic");
        assert_eq!(found.agents, set(&["above-opencode", "root"]));
    }

    #[test]
    fn the_home_directory_is_the_users_own_and_a_directory_in_the_arguments_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let cwd = home.join("work");
        let other = home.join("other");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&other).unwrap();
        let model = |name: &str| format!(r#"{{"agent":{{"{name}":{{"model":"openai/x"}}}}}}"#);
        write(&home.join("opencode.json"), &model("mine"));
        write(
            &home.join(".opencode/agent/mine-too.md"),
            "---\nmodel: openai/x\n---\n",
        );
        write(&other.join("opencode.json"), &model("there"));
        let read = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            ProjectModels::read(&cwd, Some(&home), &args, Agent::Opencode, "anthropic").unwrap()
        };
        assert!(read(&[]).is_empty());
        assert!(read(&["run", "a prompt"]).is_empty());
        for args in [
            &["../other"][..],
            &["run", "--dir", "../other"],
            &["--dir=../other"],
        ] {
            assert_eq!(read(args).agents, set(&["there"]), "{args:?}");
        }
    }

    #[test]
    fn kilo_reads_the_folders_of_the_checkout_a_worktree_belongs_to() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let primary = top.join("primary");
        let linked = top.join("linked");
        let gitdir = primary.join(".git/worktrees/linked");
        fs::create_dir_all(&gitdir).unwrap();
        fs::create_dir_all(&linked).unwrap();
        fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(
            linked.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .unwrap();
        write(
            &primary.join(".kilo/agent/shared.md"),
            "---\nmodel: openai/x\n---\n",
        );
        write(
            &primary.join("kilo.json"),
            r#"{"agent":{"not-read":{"model":"openai/x"}}}"#,
        );
        write(
            &primary.join("sub/.kilocode/agent/below.md"),
            "---\nmodel: openai/x\n---\n",
        );
        let found = read(&linked, Agent::Kilo, "anthropic");
        assert_eq!(found.agents, set(&["shared"]));
        fs::create_dir(linked.join("sub")).unwrap();
        let found = read(&linked.join("sub"), Agent::Kilo, "anthropic");
        assert_eq!(found.agents, set(&["below", "shared"]));

        // A submodule has the file, and no checkout of its own to read.
        let module = top.join("module");
        fs::create_dir_all(top.join("modules/m")).unwrap();
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join(".git"), "gitdir: ../modules/m\n").unwrap();
        assert!(read(&module, Agent::Kilo, "anthropic").is_empty());
    }

    #[test]
    fn a_header_alc_cannot_read_counts_as_another_providers_model() {
        let header = |text: &str| Header::read(text).unwrap();
        let plain = |value: &str| Field::Plain(value.to_owned());
        assert_eq!(Header::read("no header\n---\nmodel: x\n"), None);
        assert_eq!(header("---\n---\n"), Header::default());
        assert_eq!(
            header("\u{feff}---\r\nname: a b\r\nmodel: openai/x#high\r\n---\r\nmodel: body\r\n"),
            Header {
                name: plain("a b"),
                model: plain("openai/x#high"),
            }
        );
        // No closing line: all of it is the header.
        assert_eq!(
            header("---\nmodel: \"openai/x\"\n").model,
            plain("openai/x")
        );
        // Below another key it is not the entry's model.
        assert_eq!(
            header("---\noptions:\n  model: openai/x\n# model: y\n---\n").model,
            Field::Absent
        );
        for unclear in [
            "---\nmodel:\n  openai/x\n---\n",
            "---\nmodel: |\n  openai/x\n---\n",
            "---\nmodel: &m openai/x\n---\n",
            "---\nmodel: \"openai\\u002fx\"\n---\n",
            "---\nmodel: 'a''b'\n---\n",
            "---\nmodel: a\nmodel: b\n---\n",
            "---\nmodel:openai/x\nmodel: b\n---\n",
            "---\n{model: openai/x}\n---\n",
        ] {
            assert_eq!(header(unclear).model, Field::Unclear, "{unclear:?}");
        }
        assert_eq!(
            header("---\n{name: a, model: b}\n---\n").name,
            Field::Unclear
        );
        assert_eq!(header("---\n{description: a}\n---\n"), Header::default());
    }

    #[test]
    fn an_unreadable_model_is_kept_and_an_unreadable_name_stops_the_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let file = dir.join(".opencode/agent/odd.md");
        write(&file, "---\nmodel:\n  openai/x\n---\n");
        assert_eq!(
            read(&dir, Agent::Opencode, "anthropic").agents,
            set(&["odd"])
        );

        write(&file, "---\nname: |\n  other\nmodel: openai/x\n---\n");
        let error = ProjectModels::read(&dir, None, &[], Agent::Opencode, "anthropic")
            .unwrap_err()
            .to_string();
        assert!(error.contains("odd.md"), "{error}");
        assert!(error.contains("`name`"), "{error}");
        assert!(error.contains("run `opencode` directly"), "{error}");

        // The same name is no trouble when the model stays on the provider.
        write(&file, "---\nname: |\n  other\nmodel: anthropic/x\n---\n");
        assert!(read(&dir, Agent::Opencode, "anthropic").is_empty());
    }

    #[test]
    fn keeping_names_the_launch_model_and_leaves_the_rest_of_the_settings() {
        let found = ProjectModels {
            small: true,
            agents: set(&["build", "team/review"]),
            commands: set(&["go"]),
            files: [PathBuf::from("/repo/opencode.json")].into(),
        };
        let mut inline = json!({
            "default_agent": "plan",
            "agent": { "build": { "prompt": "kept" }, "plan": { "model": "x/y" } },
            "command": "not an object",
        });
        let note = found
            .keep(
                &mut inline,
                "alc-work/big",
                Some("alc-work/small"),
                "work",
                Agent::Kilo,
            )
            .unwrap();
        assert_eq!(
            inline,
            json!({
                "default_agent": "plan",
                "agent": {
                    "build": { "prompt": "kept", "model": "alc-work/big" },
                    "plan": { "model": "x/y" },
                    "team/review": { "model": "alc-work/big" },
                },
                "command": { "go": { "model": "alc-work/big" } },
                "small_model": "alc-work/small",
            })
        );
        assert_eq!(
            note,
            "/repo/opencode.json gives the agents `build`, `team/review`, the command `go` and the title request a model of another provider. This session keeps them on profile 'work'. Run `kilo` directly to use the project's models."
        );
    }

    #[test]
    fn a_title_model_alc_names_itself_is_not_named_twice_or_reported() {
        let found = ProjectModels {
            small: true,
            files: [PathBuf::from("a"), PathBuf::from("b")].into(),
            ..Default::default()
        };
        let mut inline = json!({ "small_model": "alc-work/small" });
        for small in [Some("alc-work/other"), None] {
            assert_eq!(
                found.keep(&mut inline, "alc-work/big", small, "work", Agent::Opencode),
                None
            );
        }
        let mut inline = json!({});
        assert_eq!(
            found.keep(&mut inline, "alc-work/big", None, "work", Agent::Opencode),
            None
        );
        assert_eq!(inline, json!({}));
        let note = found
            .keep(
                &mut inline,
                "alc-work/big",
                Some("alc-work/big"),
                "work",
                Agent::Opencode,
            )
            .unwrap();
        assert_eq!(
            note,
            "a and b give the title request a model of another provider. This session keeps it on profile 'work'. Run `opencode` directly to use the project's models."
        );
    }

    #[test]
    fn a_name_from_a_project_cannot_write_to_the_terminal() {
        let found = ProjectModels {
            agents: set(&["bad\u{1b}[2Jname"]),
            files: [PathBuf::from("x\ny")].into(),
            ..Default::default()
        };
        let note = found
            .keep(&mut json!({}), "a/b", None, "work", Agent::Opencode)
            .unwrap();
        assert!(
            note.starts_with("x?y gives the agent `bad?[2Jname`"),
            "{note}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_a_parent_folder_ends_and_too_many_files_are_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let agents = dir.join(".opencode/agent");
        write(&agents.join("a.md"), "---\nmodel: openai/x\n---\n");
        std::os::unix::fs::symlink(&agents, agents.join("again")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), agents.join("gone.md")).unwrap();
        assert_eq!(read(&dir, Agent::Opencode, "anthropic").agents, set(&["a"]));

        let mut found = ProjectModels::default();
        let error = found
            .folder(
                &dir.join(".opencode"),
                Agent::Opencode,
                "anthropic",
                &mut 1,
                &mut HashSet::new(),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("too many"), "{error}");
        assert!(error.contains("Run `opencode` directly"), "{error}");
    }
}
