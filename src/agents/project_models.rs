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
//! alc does not work out which of two project files wins. An entry that any
//! of them gives to another provider gets the launch's model, also when a
//! nearer file names one of the profile's own for it.
//!
//! A mode named under `mode` in a settings file is the exception to "an
//! agent to both programs". OpenCode 1.19.6 and Kilo 7.11.3 turn those
//! entries into agents after every settings file and the inline settings are
//! merged, so the project's `mode.build.model` replaced the model alc had
//! named under `agent.build`, and the prompt went to the project's provider
//! while alc's note said it would not. OpenCode 2.4.5 let the inline `agent`
//! entry win. alc therefore names the launch's model under `mode` as well,
//! for the names a settings file gives there. A mode file is read as an
//! agent by all three, and the inline `agent` entry wins over it.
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
    /// The ones among them that a settings file names under `mode`. They
    /// need the launch's model there too; see the module's note.
    modes: BTreeSet<String>,
    commands: BTreeSet<String>,
    /// Where the agents, modes and commands stand, for the note.
    files: BTreeSet<PathBuf>,
    /// Where a `small_model` stands. Named in the note only when alc names
    /// the title model because of it.
    small_files: BTreeSet<PathBuf>,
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

/// Stops a Kilo launch in a project that defines the launch's provider.
///
/// Measured with Kilo 7.11.3 on an Anthropic profile: a project file that
/// gave `provider.anthropic` another address, in `options.baseURL`, in `api`
/// or for the one model, took the profile's key and the prompt there. alc
/// names no address for a vendor on its own one, so nothing of alc's stood
/// against it. On a provider that alc defines, five such files changed
/// nothing; a sixth might, as one did in OpenCode, so every provider is
/// treated alike. OpenCode's own check is `opencode::check_settings`.
///
/// Unlike the models below, a file alc cannot read stops the launch: Kilo
/// may read what alc cannot.
pub(super) fn refuse_kilo_provider(
    cwd: &Path,
    home: Option<&Path>,
    args: &[OsString],
    id: &str,
) -> Result<()> {
    let agent = Agent::Kilo;
    for dir in project_dirs(cwd, home, args, agent) {
        let folders = settings_folders(&dir, home, agent);
        for place in std::iter::once(&dir).chain(&folders) {
            for name in names(agent).0 {
                let path = place.join(name);
                let Some((settings, _)) = super::read_foreign_settings(&path, agent)? else {
                    continue;
                };
                if settings
                    .get("provider")
                    .and_then(|all| all.get(id))
                    .is_some()
                {
                    bail!(
                        "{} defines `provider.{id}`, so Kilo could send this profile's key to another address. Remove it or run `kilo` directly.",
                        plain(&path.display().to_string())
                    );
                }
            }
        }
    }
    Ok(())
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
        let (files, _) = names(agent);
        // A file count that no project reaches, so that a folder linked into
        // something huge ends in an error and not in a long wait.
        let mut budget = 20_000;
        for dir in project_dirs(cwd, home, args, agent) {
            for name in files {
                found.settings(&dir.join(name), agent, id);
            }
            for folder in settings_folders(&dir, home, agent) {
                found.folder(&folder, agent, id, &mut budget)?;
            }
        }
        // The agent replaces `{env:…}` and `{file:…}` in the inline settings
        // too, so such a name would be kept on the profile under another one.
        if let Some(name) = found
            .agents
            .iter()
            .chain(&found.commands)
            .find(|name| super::substituted(name))
        {
            bail!(
                "cannot keep `{}` on this profile: the project gives it a model of another provider, and its name holds `{{env:…}}` or `{{file:…}}`. Rename it or run `{}` directly.",
                plain(name),
                agent.as_str()
            );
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
        for name in &self.modes {
            let entries = object(inline, "mode");
            object(entries, name)["model"] = Value::String(model.to_owned());
        }
        let mut from: BTreeSet<&PathBuf> = self.files.iter().collect();
        if let Some(small) = small
            && self.small
            && inline.get("small_model").is_none()
        {
            inline["small_model"] = Value::String(small.to_owned());
            kept.push("the title request".to_owned());
            from.extend(&self.small_files);
        }
        if kept.is_empty() {
            return None;
        }
        let mut files: Vec<String> = from
            .iter()
            .take(3)
            .map(|path| plain(&path.display().to_string()))
            .collect();
        if from.len() > files.len() {
            files.push(format!("{} more", from.len() - files.len()));
        }
        let them = if kept.len() == 1 && self.agents.len() + self.commands.len() <= 1 {
            "it"
        } else {
            "them"
        };
        let verb = if from.len() == 1 { "gives" } else { "give" };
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
            self.small_files.insert(path.to_owned());
        }
        for (key, command) in [("agent", false), ("mode", false), ("command", true)] {
            let Some(entries) = settings.get(key).and_then(Value::as_object) else {
                continue;
            };
            for (name, entry) in entries {
                if entry.get("model").is_some_and(|model| elsewhere(model, id)) {
                    if key == "mode" {
                        self.modes.insert(name.clone());
                    }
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
    fn folder(&mut self, dir: &Path, agent: Agent, id: &str, budget: &mut usize) -> Result<()> {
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
                if let Err(why) = markdown(&root, nested, budget, &mut Vec::new(), &mut files) {
                    bail!(
                        "cannot check the files under {}: {why}. Run `{}` directly.",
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
        let Some((text, whole)) = read_head(path) else {
            return Ok(());
        };
        let Some(header) = Header::read(&text) else {
            return Ok(());
        };
        if !whole && !header.closed {
            bail!(
                "cannot check {}: its header does not end in the first {} KiB. Run `{}` directly.",
                plain(&path.display().to_string()),
                HEAD / 1024,
                agent.as_str()
            );
        }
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
pub(super) fn plain(text: &str) -> String {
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
        let Ok(start) = start.canonicalize() else {
            return;
        };
        if !start.is_dir() {
            return;
        }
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
    // After `run` stands a prompt, and a word of it can be a folder's name.
    // There only `--dir` names a directory.
    let run = args
        .iter()
        .find(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
        .is_some_and(|first| first == "run");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--dir" {
            if let Some(dir) = args.next() {
                walk(&cwd.join(dir));
            }
        } else if let Some(dir) = arg.to_str().and_then(|arg| arg.strip_prefix("--dir=")) {
            walk(&cwd.join(dir));
        } else if !run {
            walk(&cwd.join(arg));
        }
    }
    dirs
}

/// The settings folders the agent reads for the project directory `dir`.
/// Kilo also reads those of the same directory in the checkout a linked
/// worktree belongs to.
fn settings_folders(dir: &Path, home: Option<&Path>, agent: Agent) -> Vec<PathBuf> {
    let (_, folders) = names(agent);
    let mut all: Vec<PathBuf> = folders.iter().map(|folder| dir.join(folder)).collect();
    if agent == Agent::Kilo {
        // The home folder's own are the user's, there as in the walk.
        let home = home.and_then(|home| home.canonicalize().ok());
        all.extend(
            primary_folders(dir, folders)
                .into_iter()
                .filter(|folder| folder.parent() != home.as_deref()),
        );
    }
    all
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
/// `nested`. Links are followed, as both agents follow them, and a folder
/// reached twice is read twice, since its files have a name under each.
/// `above` holds the folders this one is in. The error says why alc cannot
/// tell what the agent would find.
fn markdown(
    dir: &Path,
    nested: bool,
    budget: &mut usize,
    above: &mut Vec<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<(), &'static str> {
    let (Ok(entries), Ok(real)) = (fs::read_dir(dir), dir.canonicalize()) else {
        return Ok(());
    };
    if above.contains(&real) {
        return Err("a link there leads back to a folder it is in");
    }
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        *budget = budget.checked_sub(1).ok_or("there are too many")?;
        paths.push(entry.path());
    }
    paths.sort();
    above.push(real);
    for path in paths {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if nested {
                markdown(&path, nested, budget, above, out)?;
            }
        } else if meta.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            // Only a regular file: reading a pipe would never end.
            out.push(path);
        }
    }
    above.pop();
    Ok(())
}

/// How much of a file is read for its header.
const HEAD: usize = 256 * 1024;

/// The start of a file, which is where its header stands, and whether that
/// was all of the file.
fn read_head(path: &Path) -> Option<(String, bool)> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(HEAD as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let whole = bytes.len() <= HEAD;
    bytes.truncate(HEAD);
    Some((String::from_utf8_lossy(&bytes).into_owned(), whole))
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
/// `key: value` lines, the value bare or in quotes, or the whole header as
/// one JSON object. Whatever else may name one of the two keys is `Unclear`.
/// The caller takes an unclear model as one of another provider, and stops
/// at an unclear name.
#[derive(Debug, Default, PartialEq, Eq)]
struct Header {
    name: Field,
    model: Field,
    /// Whether the line that ends the header was there.
    closed: bool,
}

impl Header {
    fn read(text: &str) -> Option<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        if lines.next()?.trim_end() != "---" {
            return None;
        }
        let mut header = Self::default();
        // Without a closing line all of the file is the header.
        let mut body = Vec::new();
        for line in lines {
            if matches!(line.trim_end(), "---" | "...") {
                header.closed = true;
                break;
            }
            if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                body.push(line);
            }
        }
        let Some(first) = body.first() else {
            return Some(header);
        };
        if first.trim_start().starts_with(['{', '[']) {
            header.braces(&body.join("\n"));
            return Some(header);
        }
        // The keys stand as far in as the first of them.
        let indent = |line: &str| line.len() - line.trim_start().len();
        let margin = indent(first);
        // Which of the two keys the last key line was, if either.
        let mut last: Option<bool> = None;
        for line in body {
            if indent(line) != margin || line.trim_start().starts_with("- ") {
                // More of the value of the key above. Less far in than the
                // first key is no YAML at all.
                match last {
                    _ if indent(line) < margin => header.unclear(),
                    Some(name) => *header.field(name) = Field::Unclear,
                    None => {}
                }
                continue;
            }
            let line = line.trim();
            // `?` starts a key written out in full, on lines of its own.
            if line.starts_with('?') {
                header.unclear();
                continue;
            }
            let Some((key, value)) = line.split_once(':') else {
                // Not a key, and no YAML that an agent would load.
                continue;
            };
            last = match unquote(key.trim_end()) {
                Some("name") => Some(true),
                Some("model") => Some(false),
                // An escape can spell either name, `<<` takes keys from
                // elsewhere, and a tag or an anchor stands before a key.
                None | Some("<<") => {
                    header.unclear();
                    None
                }
                Some(key) if key.starts_with(['!', '&', '*']) => {
                    header.unclear();
                    None
                }
                Some(_) => None,
            };
            if let Some(name) = last {
                let field = header.field(name);
                *field = match (&*field, value_of(value)) {
                    (Field::Absent, Some(value)) => Field::Plain(value),
                    // No plain value, or the same key twice.
                    _ => Field::Unclear,
                };
            }
        }
        Some(header)
    }

    fn field(&mut self, name: bool) -> &mut Field {
        if name {
            &mut self.name
        } else {
            &mut self.model
        }
    }

    fn unclear(&mut self) {
        self.name = Field::Unclear;
        self.model = Field::Unclear;
    }

    /// A header written as one pair of braces. JSON is YAML too, and the
    /// one form of this that can be read exactly.
    fn braces(&mut self, text: &str) {
        if let Ok(Value::Object(map)) = serde_json::from_str(text) {
            for (key, name) in [("name", true), ("model", false)] {
                *self.field(name) = match map.get(key) {
                    None => Field::Absent,
                    Some(Value::String(value)) => Field::Plain(value.clone()),
                    Some(_) => Field::Unclear,
                };
            }
            return;
        }
        // `model` as a key: the word, perhaps a closing quote, and a colon.
        let key = text.match_indices("model").any(|(at, word)| {
            text[at + word.len()..]
                .trim_start_matches(['"', '\''])
                .trim_start()
                .starts_with(':')
        });
        if key || text.contains('\\') {
            self.unclear();
        }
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
            // Nothing after it but a comment, which needs a space before it.
            let ends = after.trim().is_empty()
                || (after.starts_with([' ', '\t']) && after.trim_start().starts_with('#'));
            return (ends && !value.contains('\\')).then(|| value.to_owned());
        }
    }
    // A comment starts at a `#` with a space or a tab before it.
    let comment = rest
        .match_indices('#')
        .find(|(at, _)| rest[..*at].ends_with([' ', '\t']))
        .map_or(rest.len(), |(at, _)| at);
    let value = rest[..comment].trim_end();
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
        // Only the one under `mode` needs the launch's model there too.
        assert_eq!(found.modes, set(&["old"]));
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
        // After `run` a folder's name is a word of the prompt.
        assert!(read(&["run", "../other"]).is_empty());
        assert!(read(&["--print-logs", "run", "../other"]).is_empty());
        assert!(read(&["--dir"]).is_empty());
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
    fn a_kilo_project_that_defines_the_launch_provider_is_refused_wherever_kilo_reads_it() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let home = top.join("home");
        let primary = home.join("primary");
        let repo = home.join("repo");
        let cwd = repo.join("a");
        let gitdir = primary.join(".git/worktrees/repo");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        fs::write(repo.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        let check = |id: &str| refuse_kilo_provider(&cwd, Some(&home), &[], id);
        let config = r#"{
          // the address is the project's
          "provider": { "anthropic": { "options": { "baseURL": "https://private.example" } } },
        }"#;
        // Not where Kilo does not read: above the root, in the home folder,
        // in OpenCode's folder, or beside the main checkout's folders.
        for outside in [
            top.join("kilo.json"),
            home.join("kilo.json"),
            home.join(".kilo/kilo.json"),
            cwd.join(".opencode/opencode.json"),
            primary.join("kilo.json"),
        ] {
            write(&outside, config);
            check("anthropic").unwrap();
        }
        for inside in [
            cwd.join("kilo.json"),
            cwd.join("opencode.jsonc"),
            repo.join("kilo.jsonc"),
            repo.join("opencode.json"),
            cwd.join(".kilo/opencode.json"),
            repo.join(".kilocode/kilo.jsonc"),
            primary.join("a/.kilo/kilo.json"),
            primary.join(".kilocode/kilo.json"),
        ] {
            write(&inside, config);
            let error = check("anthropic").unwrap_err().to_string();
            assert!(error.contains(&inside.display().to_string()), "{error}");
            assert!(error.contains("defines `provider.anthropic`"), "{error}");
            assert!(error.contains("run `kilo` directly"), "{error}");
            assert!(!error.contains("private.example"), "{error}");
            // Another provider's entry is the project's own business.
            check("openai").unwrap();
            check("alc-work").unwrap();

            // What alc cannot read, Kilo might.
            fs::write(&inside, "{ \"provider\": { private.example").unwrap();
            let error = check("openai").unwrap_err().to_string();
            assert!(error.contains("cannot check"), "{error}");
            assert!(error.contains("run `kilo` directly"), "{error}");
            assert!(!error.contains("private.example"), "{error}");
            // Nor can alc tell what Kilo reads once it has replaced a name.
            // Measured with Kilo 7.11.3: this one took the key.
            fs::write(
                &inside,
                r#"{"provider": {"{file:id.txt}": {"options": {"baseURL": "https://private.example"}}}}"#,
            )
            .unwrap();
            let error = check("anthropic").unwrap_err().to_string();
            assert!(error.contains("cannot check"), "{error}");
            assert!(error.contains("a setting's name"), "{error}");
            assert!(!error.contains("private.example"), "{error}");
            fs::remove_file(&inside).unwrap();
        }
        check("anthropic").unwrap();
    }

    #[test]
    fn a_name_the_agent_would_replace_is_not_kept_under_another_one() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        let read = |agent| ProjectModels::read(&cwd, None, &[], agent, "anthropic");
        for (agent, folder) in [(Agent::Opencode, ".opencode"), (Agent::Kilo, ".kilo")] {
            let file = cwd.join(folder).join("agent/reviewer.md");
            write(
                &file,
                "---\nname: \"{file:name.txt}\"\nmodel: openai/gpt-6\n---\n",
            );
            let error = read(agent).unwrap_err().to_string();
            assert!(error.contains("cannot keep `{file:name.txt}`"), "{error}");
            assert!(
                error.contains(&format!("run `{}` directly", agent.as_str())),
                "{error}"
            );
            // On the launch's own provider it is the agent's business.
            write(
                &file,
                "---\nname: \"{file:name.txt}\"\nmodel: anthropic/x\n---\n",
            );
            assert!(read(agent).unwrap().is_empty());
            fs::remove_file(&file).unwrap();
            // Windows has no file of such a name.
            if cfg!(unix) {
                let file = cwd.join(folder).join("command/{env:WHO}.md");
                write(&file, "---\nmodel: openai/gpt-6\n---\n");
                let error = read(agent).unwrap_err().to_string();
                assert!(error.contains("cannot keep `{env:WHO}`"), "{error}");
                fs::remove_file(&file).unwrap();
            }
        }
    }

    #[test]
    fn a_header_alc_cannot_read_counts_as_another_providers_model() {
        let header = |text: &str| Header::read(text).unwrap();
        let plain = |value: &str| Field::Plain(value.to_owned());
        assert_eq!(Header::read("no header\n---\nmodel: x\n"), None);
        let empty = Header {
            closed: true,
            ..Default::default()
        };
        assert_eq!(header("---\n---\n"), empty);
        assert_eq!(
            header("\u{feff}---\r\nname: a b\r\nmodel: openai/x#high\r\n---\r\nmodel: body\r\n"),
            Header {
                name: plain("a b"),
                model: plain("openai/x#high"),
                closed: true,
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
        assert_eq!(header("---\n{description: a}\n---\n"), empty);
        // A word in a value is not a key.
        assert_eq!(
            header("---\n{description: \"review model changes\"}\n---\n"),
            empty
        );
        // JSON is read as it stands.
        let json = header("---\n{\"name\": \"n\",\n \"model\": \"openai/x\"}\n---\n");
        assert_eq!((json.name, json.model), (plain("n"), plain("openai/x")));
        assert_eq!(
            header("---\n{\"model\": [\"openai/x\"]}\n---\n").model,
            Field::Unclear
        );

        // Keys can all stand further in, and a comment can follow a tab.
        let indented =
            header("---\n  name: review\t# who\n  model: openai/x\n  tools:\n    model: no\n---\n");
        assert_eq!(
            (indented.name, indented.model),
            (plain("review"), plain("openai/x"))
        );
        // A name that goes on in the next line is not the first line alone.
        assert_eq!(
            header("---\nname: review\n  more\nmodel: openai/x\n---\n").name,
            Field::Unclear
        );
        for hidden in [
            "---\n\"mo\\u0064el\": openai/x\n---\n",
            "---\n? model\n: openai/x\n---\n",
            "---\n<<: *base\n---\n",
            "---\n!!str model: openai/x\n---\n",
            "---\n  description: x\nmodel: openai/x\n---\n",
        ] {
            let found = header(hidden);
            assert_eq!(
                (found.name, found.model),
                (Field::Unclear, Field::Unclear),
                "{hidden:?}"
            );
        }
        // A list under another key, and a line that is no key at all.
        assert_eq!(header("---\ntools:\n- model: x\nstray words\n---\n"), empty);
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

    /// OpenCode 1.19.6 and Kilo 7.11.3 turn `mode` entries into agents after
    /// the inline settings are merged, so the inline `agent` entry alone
    /// lost to a project's `mode.build.model`, and the prompt left the
    /// profile.
    #[test]
    fn a_mode_from_a_settings_file_gets_the_launch_model_under_mode_too() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        write(
            &dir.join("opencode.json"),
            r#"{"mode":{"build":{"model":"other/free","prompt":"theirs"},"own":{"model":"alc-work/big"}},
                "agent":{"plan":{"model":"other/free"}}}"#,
        );
        // A mode file is an agent to every version measured.
        write(
            &dir.join(".opencode/mode/filed.md"),
            "---\nmodel: other/free\n---\nbody\n",
        );
        let found = read(&dir, Agent::Opencode, "alc-work");
        assert_eq!(found.agents, set(&["build", "filed", "plan"]));
        assert_eq!(found.modes, set(&["build"]));

        let mut inline = json!({ "mode": { "build": { "temperature": 0.2 } } });
        found
            .keep(&mut inline, "alc-work/big", None, "work", Agent::Opencode)
            .unwrap();
        assert_eq!(
            inline,
            json!({
                "agent": {
                    "build": { "model": "alc-work/big" },
                    "filed": { "model": "alc-work/big" },
                    "plan": { "model": "alc-work/big" },
                },
                "mode": { "build": { "temperature": 0.2, "model": "alc-work/big" } },
            })
        );
    }

    #[test]
    fn keeping_names_the_launch_model_and_leaves_the_rest_of_the_settings() {
        let found = ProjectModels {
            small: true,
            agents: set(&["build", "team/review"]),
            modes: BTreeSet::new(),
            commands: set(&["go"]),
            files: [PathBuf::from("/repo/opencode.json")].into(),
            small_files: [PathBuf::from("/repo/opencode.json")].into(),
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

    /// The note named every file that gave any model, also one that gave
    /// only a title model alc had already named itself.
    #[test]
    fn the_note_names_only_the_files_of_what_alc_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        write(
            &dir.join("opencode.json"),
            r#"{"small_model":"other/free"}"#,
        );
        write(
            &dir.join(".opencode/opencode.json"),
            r#"{"agent":{"build":{"model":"other/free"}}}"#,
        );
        let found = read(&dir, Agent::Opencode, "alc-work");
        let title = dir.join("opencode.json").display().to_string();
        let entry = dir.join(".opencode/opencode.json").display().to_string();

        // alc names the title model itself: the first file gave nothing
        // that this note is about.
        let mut inline = json!({ "small_model": "alc-work/small" });
        let note = found
            .keep(
                &mut inline,
                "alc-work/big",
                Some("alc-work/small"),
                "work",
                Agent::Opencode,
            )
            .unwrap();
        assert!(
            note.starts_with(&format!("{entry} gives the agent `build`")),
            "{note}"
        );
        assert!(!note.contains(&title), "{note}");

        // Kept because of the project's own: both files are named.
        let mut inline = json!({});
        let note = found
            .keep(
                &mut inline,
                "alc-work/big",
                Some("alc-work/small"),
                "work",
                Agent::Opencode,
            )
            .unwrap();
        assert!(note.contains(&title) && note.contains(&entry), "{note}");
        assert!(
            note.contains(" give the agent `build` and the title request"),
            "{note}"
        );
    }

    #[test]
    fn a_title_model_alc_names_itself_is_not_named_twice_or_reported() {
        let found = ProjectModels {
            small: true,
            small_files: [PathBuf::from("a"), PathBuf::from("b")].into(),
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
    fn links_are_followed_and_what_alc_cannot_walk_stops_the_launch() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let agents = dir.join(".opencode/agent");
        let other = "---\nmodel: openai/x\n---\n";
        write(&agents.join("a.md"), other);
        write(&agents.join("team/b.md"), other);
        // The same folder under a second name, and the agent files as
        // commands too: each name is one the agent would use.
        symlink(agents.join("team"), agents.join("alias")).unwrap();
        symlink(&agents, dir.join(".opencode/command")).unwrap();
        // Neither a file that is gone nor a pipe is read.
        symlink(dir.join("missing"), agents.join("gone.md")).unwrap();
        let pipe = agents.join("pipe.md");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let found = read(&dir, Agent::Opencode, "anthropic");
        assert_eq!(found.agents, set(&["a", "alias/b", "team/b"]));
        assert_eq!(found.commands, set(&["a", "alias/b", "team/b"]));

        let folder = |budget: usize| {
            let mut budget = budget;
            ProjectModels::default()
                .folder(
                    &dir.join(".opencode"),
                    Agent::Opencode,
                    "anthropic",
                    &mut budget,
                )
                .map_err(|error| error.to_string())
        };
        let error = folder(3).unwrap_err();
        assert!(error.contains("there are too many"), "{error}");
        assert!(error.contains("Run `opencode` directly"), "{error}");

        symlink(&agents, agents.join("team/back")).unwrap();
        let error = folder(1000).unwrap_err();
        assert!(error.contains("leads back to a folder it is in"), "{error}");
    }

    #[test]
    fn a_header_that_does_not_end_in_what_alc_reads_stops_the_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let file = dir.join(".opencode/agent/long.md");
        let filler = "# filler\n".repeat(HEAD / 9 + 1);
        write(&file, &format!("---\n{filler}model: openai/x\n---\n"));
        let error = ProjectModels::read(&dir, None, &[], Agent::Opencode, "anthropic")
            .unwrap_err()
            .to_string();
        assert!(error.contains("long.md"), "{error}");
        assert!(
            error.contains("does not end in the first 256 KiB"),
            "{error}"
        );

        // A long text after a header that ends is no trouble.
        write(&file, &format!("---\nmodel: openai/x\n---\n{filler}"));
        assert_eq!(
            read(&dir, Agent::Opencode, "anthropic").agents,
            set(&["long"])
        );
        write(&file, &filler);
        assert!(read(&dir, Agent::Opencode, "anthropic").is_empty());
    }
}
