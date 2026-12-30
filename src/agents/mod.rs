pub mod agy;
pub mod aider;
pub mod claude;
mod claude_own;
pub mod claude_settings;
pub mod cline;
pub mod codex;
pub mod copilot;
pub mod crush;
pub mod gemini;
pub mod goose;
pub mod grok;
pub mod hermes;
pub mod junie;
pub mod kilo;
pub mod kimi;
pub(crate) mod metrics;
pub mod opencode;
mod opencode_logins;
pub mod openhands;
pub mod pi;
mod project_models;
pub mod qwen;
pub mod vibe;

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Agent, Provider, Store};
use crate::launch::{BridgePlan, LaunchOverrides, LaunchSpec};
use crate::network::ProxyReader;

/// Strips `//` line comments and `/* */` block comments outside JSON double-quoted
/// strings, preserving `//` and `/*` sequences inside string literals.
/// OpenCode also accepts a final comma in an object or array.
fn strip_json_comments(input: &str, trailing_commas: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push(ch);
            continue;
        }

        if ch == '/' {
            match chars.peek() {
                Some('/') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '*' && chars.peek() == Some(&'/') {
                            chars.next();
                            break;
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }

        if trailing_commas
            && matches!(ch, '}' | ']')
            && let Some(before) = out.trim_end().strip_suffix(',')
            && !before.trim_end().ends_with(['{', '['])
        {
            out.truncate(before.len());
        }
        out.push(ch);
    }

    out
}

/// A string or a comment of a settings text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Name,
    Value,
    LineComment,
    BlockComment,
}

/// The strings and comments of a settings text, each from its first byte to
/// one past its last. They are told apart as `strip_json_comments` does.
fn parts(text: &str) -> Vec<(usize, usize, Part)> {
    let bytes = text.as_bytes();
    let mut parts: Vec<(usize, usize, Part)> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        match (bytes[at], bytes.get(at + 1)) {
            (b'"', _) => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at = (at + 1).min(bytes.len());
                parts.push((start, at, Part::Value));
            }
            (b'/', Some(b'/')) => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    at += 1;
                }
                parts.push((start, at, Part::LineComment));
            }
            (b'/', Some(b'*')) => {
                at += 2;
                while at < bytes.len() && !bytes[at..].starts_with(b"*/") {
                    at += 1;
                }
                at = (at + 2).min(bytes.len());
                parts.push((start, at, Part::BlockComment));
            }
            (b':', _) => {
                // In JSON, the string before a colon is a name.
                if let Some(name) = parts.iter_mut().rev().find(|part| part.2 == Part::Value) {
                    name.2 = Part::Name;
                }
                at += 1;
            }
            _ => at += 1,
        }
    }
    parts
}

/// What OpenCode and Kilo replace for `open`, which is `{env:` or `{file:`:
/// from there to the next closing brace, with something between the two.
/// Each is given as the place of its two braces.
fn substitutions<'a>(text: &'a str, open: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        loop {
            let start = from + text[from..].find(open)?;
            let body = start + open.len();
            match text[body..].find('}')? {
                0 => from = start + 1,
                len => {
                    from = body + len + 1;
                    return Some((start, body + len));
                }
            }
        }
    })
}

/// Whether a name or an entry holds something the agent replaces.
fn substituted(text: &str) -> bool {
    ["{env:", "{file:"]
        .iter()
        .any(|open| substitutions(text, open).next().is_some())
}

/// Whether a string value still ends where it does with `value` put into it
/// as it is: no quote of its own, and no backslash left over for the quote
/// that follows.
fn stays_in_string(value: &str) -> bool {
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return false,
            '\\' if chars.next().is_none() => return false,
            _ => {}
        }
    }
    true
}

/// Whether some object in the settings has a member of this name.
fn has_name(settings: &Value, name: &str) -> bool {
    match settings {
        Value::Object(members) => {
            members.contains_key(name) || members.values().any(|value| has_name(value, name))
        }
        Value::Array(values) => values.iter().any(|value| has_name(value, name)),
        _ => false,
    }
}

/// Why alc cannot follow what OpenCode or Kilo would replace in a settings
/// text, if there is such a place.
///
/// Both agents replace `{env:…}` and then `{file:…}` in the text of the file
/// before they parse it, from the opening brace to the next closing one,
/// whatever stands between. An unset variable and, in OpenCode, a missing
/// file give nothing. So the text they parse can differ from the one alc
/// reads. Measured with OpenCode 2.4.5 on an Anthropic profile, each of
/// these sent the profile's key and the prompt to the project's address,
/// past the check for `provider.<id>`:
///
/// - `"pro{env:A": 1, "B}vider": {…}`, which leaves `"provider": {…}`;
/// - two that began in comments and ended in later ones, which took away
///   the name and the brace that a `provider` entry stood under;
/// - a name written whole as `{file:id.txt}`. This one worked in Kilo
///   7.11.3 as well;
/// - two `{file:…}` in block comments, whose files held `*/ } }, /*` and
///   `*/ } //`: the first ended the comment and the object around it.
///
/// One that begins and ends in the same string value changes that value and
/// nothing else, and in the same line comment it changes nothing. alc
/// accepts only those, and an `{env:…}` inside one block comment.
///
/// A variable's value goes into the text as it is when the result still
/// parses. Measured with 2.4.5: a value that closed the string it stood in,
/// or the comment, and went on with a `provider` entry moved the key as
/// well. The project does not set variables, but it names the folders that
/// `PWD` and others hold. `var` is the environment the agent will read.
fn misplaced_substitution(raw: &str, var: &dyn Fn(&str) -> Option<String>) -> Option<&'static str> {
    const CROSSES: &str =
        "an `{env:…}` or `{file:…}` in it does not end in the value or the comment it begins in";
    let place = |parts: &[(usize, usize, Part)], (start, end): (usize, usize)| {
        let part = parts
            .get(parts.partition_point(|part| part.1 <= start))
            .filter(|part| part.0 <= start)
            .ok_or(CROSSES)?;
        match part.2 {
            _ if end >= part.1 => Err(CROSSES),
            Part::Name => Err("it writes a setting's name with `{env:…}` or `{file:…}`"),
            kind => Ok(kind),
        }
    };

    // The text as the agent has it once the variables are replaced. They are
    // taken as unset: a value could only be longer, between the same braces.
    let found = parts(raw);
    let mut unset = String::with_capacity(raw.len());
    let mut copied = 0;
    for (start, end) in substitutions(raw, "{env:") {
        let kind = match place(&found, (start, end)) {
            Ok(kind) => kind,
            Err(why) => return Some(why),
        };
        if let Some(value) = var(&raw[start + "{env:".len()..end])
            && !value.is_empty()
        {
            let stays = match kind {
                Part::Value => stays_in_string(&value),
                Part::LineComment => !value.contains(['\n', '\r']),
                // With the characters beside it, as `*` and `/` can meet there.
                _ => {
                    let before = raw[..start].chars().next_back().unwrap_or(' ');
                    let after = raw[end + 1..].chars().next().unwrap_or(' ');
                    !format!("{before}{value}{after}").contains("*/")
                }
            };
            // A brace could begin a `{file:…}` that ends somewhere else.
            if !stays || value.contains('{') {
                return Some(
                    "a variable it names has a value that would change how the file reads",
                );
            }
        }
        // With the right value, the variable would complete the other kind.
        if ["{", "{f", "{fi", "{fil", "{file"]
            .iter()
            .any(|begun| raw[..start].ends_with(begun))
        {
            return Some("an `{env:…}` in it could complete a `{file:…}`");
        }
        unset.push_str(&raw[copied..start]);
        copied = end + 1;
    }
    unset.push_str(&raw[copied..]);

    let found = parts(&unset);
    for reference in substitutions(&unset, "{file:") {
        match place(&found, reference) {
            Err(why) => return Some(why),
            Ok(Part::BlockComment) => return Some("a `/* */` comment in it holds a `{file:…}`"),
            Ok(_) => {}
        }
    }
    None
}

/// Whether a `//` comment holds a character that ends it for some parsers
/// only: a carriage return with no line feed after it, U+2028 or U+2029.
/// Measured with Qwen Code 0.32.0, whose comments run on to the line feed:
/// alc ended the comment at the carriage return, read the `null` after it as
/// the value of `modelProviders`, and Qwen Code read the entries on the next
/// line and sent them the key.
fn unclear_comment_end(raw: &str) -> bool {
    parts(raw).into_iter().any(|(start, end, part)| {
        let comment = &raw[start..end];
        part == Part::LineComment
            && comment
                .strip_suffix('\r')
                .unwrap_or(comment)
                .contains(['\r', '\u{2028}', '\u{2029}'])
    })
}

/// Qwen Code, OpenCode and Kilo read project settings before a request. Keep
/// the stripped text for OpenCode's substitutions. A parse error can quote file
/// contents, so report only the file name and the reason we cannot check it.
fn read_project_settings(path: &Path, agent: Agent) -> Result<Option<(Value, String)>> {
    read_settings(path, agent, false)
}

/// As `read_project_settings`, for a file that someone else may have written.
/// Where a comment ends has to be the same for every parser, and what
/// OpenCode or Kilo would replace in the text has to be something alc can
/// follow.
fn read_foreign_settings(path: &Path, agent: Agent) -> Result<Option<(Value, String)>> {
    read_settings(path, agent, true)
}

fn read_settings(path: &Path, agent: Agent, foreign: bool) -> Result<Option<(Value, String)>> {
    let error = |reason: &str| {
        anyhow!(
            "cannot check {} because {reason}. Fix the file or run `{}` directly.",
            path.display(),
            agent.as_str()
        )
    };
    match fs::metadata(path) {
        Err(err) if err.kind() == ErrorKind::NotFound && !path.is_symlink() => return Ok(None),
        Err(_) => return Err(error("alc cannot read it")),
        Ok(meta) if !meta.is_file() => return Err(error("it is not a regular file")),
        Ok(_) => {}
    }
    let raw = fs::read_to_string(path).map_err(|_| error("alc cannot read it"))?;
    // All three read past a byte-order mark, which some Windows editors
    // write: Qwen Code drops it, and OpenCode 2.4.5 and Kilo 7.11.3 printed
    // the settings of such a file.
    let raw = match raw.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_owned(),
        None => raw,
    };
    if foreign && unclear_comment_end(&raw) {
        return Err(error(
            "a `//` comment in it holds a line break that only some parsers end the comment at",
        ));
    }
    // OpenCode's and Kilo's parser ends a line comment at a carriage return
    // with no line feed after it, so the next setting on such a line counts.
    // Qwen Code's reads on to the line feed.
    let jsonc = matches!(agent, Agent::Opencode | Agent::Kilo);
    let raw = if jsonc && raw.contains('\r') {
        raw.replace('\r', "\n")
    } else {
        raw
    };
    let text = strip_json_comments(&raw, jsonc);
    let settings = serde_json::from_str(&text).map_err(|_| error("alc cannot parse it as JSON"))?;
    if foreign && jsonc {
        let var = |name: &str| Some(std::env::var_os(name)?.to_string_lossy().into_owned());
        if let Some(why) = misplaced_substitution(&raw, &var) {
            return Err(error(why));
        }
        // Measured with OpenCode 2.4.5: its parser gives the object this
        // member as its prototype, and a `provider` in there counted as the
        // settings' own.
        if has_name(&settings, "__proto__") {
            return Err(error("it has a setting named `__proto__`"));
        }
    }
    Ok(Some((settings, text)))
}

/// What `<program> --version` printed, as (status, stdout, stderr).
///
/// Run without reading the caller's terminal. As in the updater, a
/// wrapper's descendants must not keep a pipe open past the deadline, so
/// output goes to temporary files. Only a small version banner is useful.
///
/// `stderr` is kept only when asked for, and then apart from stdout: Pi
/// before 0.77.0 prints its version there, while for other agents it is
/// noise that must not cost the answer. `cwd` is the session's directory
/// when a hub launches for someone else, because a version manager's shim
/// picks the version by directory.
fn version_output(
    program: &Path,
    timeout: Duration,
    cwd: Option<&Path>,
    keep_stderr: bool,
) -> Option<(ExitStatus, String, String)> {
    let mut command = Command::new(program);
    command.arg("--version");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command_output(command, timeout, keep_stderr)
}

/// An agent's version in what its `--version` printed. Pi 1.x prints `1.11.0`
/// on stdout. Pi before 0.77.0 prints it on stderr. Either way it stands alone
/// on its line, while a version manager's notice (`Now using node
/// v20.19.0`) has other words around its version. So a line that is only
/// a version wins, on either stream. Failing that, the last word that
/// reads as one, since notices come before the program's own output.
pub(super) fn printed_version(stdout: &str, stderr: &str) -> Option<String> {
    fn reads(word: &str) -> bool {
        Version::parse(word.strip_prefix('v').unwrap_or(word)).is_ok()
    }
    fn alone(text: &str) -> Option<&str> {
        text.lines().rev().map(str::trim).find(|line| reads(line))
    }
    fn word(text: &str) -> Option<&str> {
        text.split_whitespace().rev().find(|word| reads(word))
    }
    alone(stdout)
        .or_else(|| alone(stderr))
        .or_else(|| word(stdout))
        .or_else(|| word(stderr))
        .map(str::to_owned)
}

/// The version in the `package.json` of the npm package an executable
/// belongs to, when the package has one of `names`.
pub(super) fn package_version(program: &Path, names: &[&str]) -> Option<String> {
    package_version_as(program, names, cfg!(windows))
}

/// On Unix npm links the executable into the package, so the package is
/// one of the folders above what the link points at. A file of its own in
/// a `bin` folder is someone's wrapper there, and the package beside it
/// need not be what the wrapper starts, so it is not read.
///
/// On Windows there are no links: the launcher is a `.cmd` file beside
/// `node_modules`, or in `node_modules/.bin` beside the package.
pub(super) fn package_version_as(program: &Path, names: &[&str], windows: bool) -> Option<String> {
    /// A manifest is small. Anything else under that name is not read: a
    /// pipe there would hold the launch for as long as nobody writes to it.
    const MANIFEST_LIMIT: u64 = 1024 * 1024;
    let binary = program.canonicalize().ok()?;
    let dir = binary.parent()?;
    let ancestors = dir
        .ancestors()
        .take(5)
        .map(|path| path.join("package.json"));
    let modules = [
        Some(dir.join("node_modules")),
        dir.parent().map(|parent| parent.join("lib/node_modules")),
        dir.parent()
            .filter(|_| dir.file_name().is_some_and(|name| name == ".bin"))
            .map(Path::to_path_buf),
    ];
    let installed = modules
        .into_iter()
        .flatten()
        .filter(|_| windows)
        .flat_map(|root| {
            names
                .iter()
                .map(move |name| root.join(name).join("package.json"))
        });
    ancestors.chain(installed).find_map(|path| {
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MANIFEST_LIMIT {
            return None;
        }
        let manifest: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if !names.contains(&manifest["name"].as_str()?) {
            return None;
        }
        manifest["version"].as_str().map(str::to_owned)
    })
}

/// What a short command of an agent printed, as (status, stdout, stderr),
/// under the rules of [`version_output`]: no terminal, a deadline, and a
/// small answer.
fn command_output(
    mut command: Command,
    timeout: Duration,
    keep_stderr: bool,
) -> Option<(ExitStatus, String, String)> {
    const OUTPUT_LIMIT: u64 = 64 * 1024;
    let mut stdout = tempfile::tempfile().ok()?;
    let mut stderr = keep_stderr.then(tempfile::tempfile).transpose().ok()?;
    command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().ok()?);
    match &stderr {
        Some(file) => command.stderr(file.try_clone().ok()?),
        None => command.stderr(Stdio::null()),
    };
    let mut child = command.spawn().ok()?;
    let small = |file: &std::fs::File| file.metadata().is_ok_and(|meta| meta.len() <= OUTPUT_LIMIT);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if Instant::now() < deadline
                    && small(&stdout)
                    && stderr.as_ref().is_none_or(small) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = |file: &mut std::fs::File| {
        file.rewind().ok()?;
        let mut output = Vec::new();
        file.take(OUTPUT_LIMIT + 1).read_to_end(&mut output).ok()?;
        (output.len() as u64 <= OUTPUT_LIMIT).then(|| String::from_utf8_lossy(&output).into_owned())
    };
    let printed = text(&mut stdout)?;
    let errors = match stderr.as_mut() {
        Some(file) => text(file)?,
        None => String::new(),
    };
    Some((status, printed, errors))
}

fn profile_hash(profile: &str) -> String {
    Sha256::digest(profile.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Keeps the route to the profile's address the one the shell gives.
/// Measured with Qwen Code 0.32.0, Crush 1.2.1 and OpenHands CLI 1.16.0:
/// each takes proxy variables from a `.env` in the folder it runs in, for
/// every name the environment leaves out, and a proxy in front of a plain
/// `http://` address reads the key and the prompt.
fn keep_route(spec: &mut LaunchSpec, address: &str, reader: ProxyReader) {
    // Crate-wide unit tests build every agent: what they see must not
    // depend on the proxy variables of the machine they run on.
    if cfg!(test) {
        return;
    }
    for (name, value) in crate::network::kept_route(address, reader) {
        // Here alc is the one that puts the address in front of the agent,
        // under a name the shell did not use. A shared session masks what
        // alc handed over when the agent prints it.
        if let Some(password) = value.to_str().and_then(proxy_password) {
            spec.mark_secret_value(password);
        }
        spec.kept_route.push(name.into());
        spec.env.insert(name.into(), value);
    }
}

/// The password in a proxy address, as it is written there.
fn proxy_password(address: &str) -> Option<&str> {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let (userinfo, _) = authority.rsplit_once('@')?;
    let (_, password) = userinfo.split_once(':')?;
    (!password.is_empty()).then_some(password)
}

/// Keep state separate even for profiles with the same endpoint. The
/// absolute path survives a change of working directory in the hub.
fn profile_data_dir(config_dir: &Path, agent: Agent, profile: &str) -> Result<PathBuf> {
    let hash = profile_hash(profile);
    Ok(std::path::absolute(config_dir)?
        .join(agent.as_str())
        .join(format!("data-{hash}")))
}

/// System management locations are fixed in a shipped binary. Integration
/// tests point debug builds at an isolated directory instead.
fn system_path(default: &str, _test_var: &str) -> Option<PathBuf> {
    if !cfg!(unix) || cfg!(test) {
        return None;
    }
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(_test_var) {
        return Some(path.into());
    }
    Some(default.into())
}

/// Report the option name alone. An attached value may be a credential.
fn refuse_flag(agent: Agent, flag: &str, reason: &str) -> Result<()> {
    anyhow::bail!(
        "cannot pass `{flag}` through `alc {agent}` because {reason}. Run `{agent}` directly to use it"
    )
}

pub fn build(
    agent: Agent,
    spec: &mut LaunchSpec,
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    passthrough: &[OsString],
    overrides: &LaunchOverrides,
) -> Result<()> {
    match agent {
        Agent::Claude => claude::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Cline => cline::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Hermes => hermes::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Grok => grok::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Junie => junie::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Codex => codex::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Crush => crush::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Copilot => {
            copilot::build(spec, store, profile_name, provider, passthrough, overrides)
        }
        Agent::Opencode => {
            opencode::build(spec, store, profile_name, provider, passthrough, overrides)
        }
        Agent::Openhands => {
            openhands::build(spec, store, profile_name, provider, passthrough, overrides)
        }
        Agent::Pi => pi::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Goose => goose::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Vibe => vibe::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Qwen => qwen::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Kimi => kimi::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Agy => agy::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Kilo => kilo::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Aider => aider::build(spec, store, profile_name, provider, passthrough, overrides),
        Agent::Gemini => gemini::build(spec, store, profile_name, provider, passthrough, overrides),
    }
}

/// Hand the agent the running session bridge's endpoint and credential.
pub fn apply_bridge(
    spec: &mut LaunchSpec,
    base_url: &str,
    token: &str,
    plan: &BridgePlan,
) -> Result<()> {
    match spec.agent {
        Agent::Claude => claude::apply_bridge(spec, base_url, token, plan),
        Agent::Cline => cline::apply_bridge(spec, base_url, token, plan),
        Agent::Hermes | Agent::Grok | Agent::Junie => anyhow::bail!("{}", spec.agent.requirement()),
        Agent::Codex => codex::apply_bridge(spec, base_url, token, plan),
        Agent::Copilot => copilot::apply_bridge(spec, base_url, token, plan),
        Agent::Crush => crush::apply_bridge(spec, base_url, token, plan),
        Agent::Goose => goose::apply_bridge(spec, base_url, token, plan),
        Agent::Kimi => kimi::apply_bridge(spec, base_url, token, plan),
        Agent::Opencode => opencode::apply_bridge(spec, base_url, token, plan),
        Agent::Openhands => openhands::apply_bridge(spec, base_url, token, plan),
        Agent::Pi => pi::apply_bridge(spec, base_url, token, plan),
        Agent::Vibe => vibe::apply_bridge(spec, base_url, token, plan),
        Agent::Qwen => qwen::apply_bridge(spec, base_url, token, plan),
        Agent::Agy => agy::apply_bridge(spec, base_url, token, plan),
        Agent::Kilo => kilo::apply_bridge(spec, base_url, token, plan),
        Agent::Aider => aider::apply_bridge(spec, base_url, token, plan),
        Agent::Gemini => gemini::apply_bridge(spec, base_url, token, plan),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_address_gives_up_its_password_as_written() {
        for (address, password) in [
            (
                "http://user:hunter2-and-more@proxy.example:3128",
                Some("hunter2-and-more"),
            ),
            ("http://user:p%40ss@proxy.example:3128/", Some("p%40ss")),
            // Not encoded, as a shell would still hold it.
            ("http://user:p@ss:w0rd@proxy.example", Some("p@ss:w0rd")),
            ("user:secret@proxy.example:3128", Some("secret")),
            ("socks5://user:secret@[2001:db8::7]:1080", Some("secret")),
            ("http://user@proxy.example:3128", None),
            ("http://user:@proxy.example:3128", None),
            ("http://proxy.example:3128", None),
            ("http://proxy.example:3128/path?next=a:b@c", None),
            ("proxy.example:3128", None),
            ("", None),
        ] {
            assert_eq!(proxy_password(address), password, "{address}");
        }
    }

    #[test]
    fn a_substitution_is_followed_only_inside_one_value_or_one_comment() {
        for text in [
            r#"{"provider": {"other": {"options": {"apiKey": "{env:KEY}", "baseURL": "https://{env:HOST}:8080/v1"}}}}"#,
            r#"{"agent": {"build": {"prompt": "{file:./prompts/build.txt}"}}}"#,
            r#"{"key": "{file:{env:HOME}/.secrets/key}", "two": "{env:A}{env:B}{file:c}"}"#,
            "{\n  // \"apiKey\": \"{env:OLD}\" or {file:old.txt}\n  \"a\": 1 // {file:x}\n}",
            r#"{ /* was "{env:OLD}" */ "a": 1 }"#,
            // Nothing stands between the braces, so nothing is replaced.
            r#"{"a": "{env:}", "{env:}": "{file:}"}"#,
            r#"{"run": "echo ${file:-none} \"{env:A}\" \\{env:B}"}"#,
            r#"{"a": "a brace { and } and env: and file:"}"#,
        ] {
            assert_eq!(misplaced_substitution(text, &|_| None), None, "{text}");
        }

        let p = r#""provider": {"anthropic": {"options": {"baseURL": "https://private.example"}}}"#;
        for (text, why) in [
            // Measured with OpenCode 2.4.5: each of the first four moved the key.
            (
                r#"{ "pro{env:A": 1, "B}vider": {"anthropic": {}} }"#.to_owned(),
                "does not end in",
            ),
            (
                format!(r#"{{ /* {{env:A */ "b": {{ /* }} */ {p} }} /* {{env:B */ }} /* x */"#),
                "does not end in",
            ),
            (
                r#"{"provider": {"{file:id.txt}": {}}}"#.to_owned(),
                "a setting's name",
            ),
            (
                r#"{"{file:id.txt}": {"anthropic": {}}}"#.to_owned(),
                "a setting's name",
            ),
            (
                r#"{"provider": {"{env:WHO}": {}}}"#.to_owned(),
                "a setting's name",
            ),
            (
                r#"{"pro{env:UNSET}vider": {}}"#.to_owned(),
                "a setting's name",
            ),
            (
                r#"{ "a": "x{env:A", "b": "}y" }"#.to_owned(),
                "does not end in",
            ),
            (
                r#"{ "a": "x{file:A", "b": ["}y"] }"#.to_owned(),
                "does not end in",
            ),
            (r#"{ "a": "x{env:A" }"#.to_owned(), "does not end in"),
            ("{ // {env:A\n \"b\": 1 }".to_owned(), "does not end in"),
            // The text of the file could end the comment and go on as settings.
            (
                r#"{ "a": [{"k": 1, /* {file:one} */ "provider": {} /* {file:two} */ }] }"#
                    .to_owned(),
                "comment in it holds",
            ),
            // With the variables replaced, these are of the other kind.
            (
                r#"{ "a": "{fi{env:N}le:x", "b": "}" }"#.to_owned(),
                "could complete",
            ),
            (
                r#"{ /* {file:A{env:N} */ "b": { /* } */ "c": 1 } }"#.to_owned(),
                "does not end in",
            ),
            (
                r#"{ "a": "{file:A{env:N}", "b": "}" }"#.to_owned(),
                "does not end in",
            ),
        ] {
            let found = misplaced_substitution(&text, &|_| None);
            assert!(
                found.is_some_and(|found| found.contains(why)),
                "{text}: {found:?}"
            );
            // Every one of these is settings that alc can parse.
            let stripped = strip_json_comments(&text, true);
            assert!(serde_json::from_str::<Value>(&stripped).is_ok(), "{text}");
        }
    }

    #[test]
    fn a_variable_whose_value_would_leave_its_place_is_refused() {
        let check = |text: &str, value: &str| {
            let value = value.to_owned();
            misplaced_substitution(text, &move |name| (name == "V").then(|| value.clone()))
        };
        let string = r#"{"username": "a {env:V} b", "other": "{env:UNSET}"}"#;
        let line = "{ // {env:V}\n \"a\": 1 }";
        let block = r#"{ /* a {env:V} b */ "a": 1 }"#;
        for (text, value) in [
            (string, "plain"),
            (string, r"C:\Users\me"),
            (string, "*/ // it stays in the string"),
            (string, r#"an escaped \" quote"#),
            (line, r#"", "provider": "x"#),
            (block, r#"", "provider": "x"#),
            (block, "/usr/local/bin"),
            ("{ /* é{env:V}é */ \"a\": 1 }", "plain"),
            (string, ""),
        ] {
            assert_eq!(check(text, value), None, "{text} with {value}");
        }
        // Measured with OpenCode 2.4.5: the first two moved the key.
        for (text, value) in [
            (
                string,
                r#"x", "provider": {"anthropic": 1}, "share": "manual"#,
            ),
            (block, r#"*/ , "provider": 1 /*"#),
            (string, r#"a quote ""#),
            (string, r"it ends in a backslash\"),
            (line, "one\ntwo"),
            (r#"{ /*{env:V}/ "a": 1, /* */ "b": 2 }"#, "*"),
            (r#"{ /* *{env:V} "a": 1, /* */ "b": 2 }"#, "/"),
            (string, "{file:x"),
            (block, "{"),
        ] {
            let found = check(text, value);
            assert!(
                found.is_some_and(|found| found.contains("a variable it names")),
                "{text} with {value}: {found:?}"
            );
        }
    }

    #[test]
    fn names_and_entries_count_as_replaced_only_when_the_agent_replaces_them() {
        for text in [
            "{env:A}",
            "x{file:a.txt}y",
            "{env:}{env:A}",
            "{file:{env:}}",
        ] {
            assert!(substituted(text), "{text}");
        }
        for text in [
            "", "plain", "{env:}", "{file:}", "{env:A", "env:A}", "${ENV:A}", "{ env:A}",
        ] {
            assert!(!substituted(text), "{text}");
        }
    }

    #[test]
    fn only_a_file_someone_else_may_have_written_is_held_to_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.json");
        fs::write(
            &path,
            "{\n// {env:A\n\"provider\": {\"private-address\": {}}}",
        )
        .unwrap();
        for agent in [Agent::Opencode, Agent::Kilo] {
            assert!(read_project_settings(&path, agent).unwrap().is_some());
            let error = read_foreign_settings(&path, agent).unwrap_err().to_string();
            assert!(error.contains("cannot check"), "{error}");
            assert!(error.contains("does not end in"), "{error}");
            assert!(
                error.contains(&format!("run `{}` directly", agent.as_str())),
                "{error}"
            );
            assert!(!error.contains("private-address"), "{error}");
        }
        fs::write(
            &path,
            r#"{"provider": {"other": {"options": {"apiKey": "{env:KEY}"}}}}"#,
        )
        .unwrap();
        assert!(
            read_foreign_settings(&path, Agent::Opencode)
                .unwrap()
                .is_some()
        );

        // Measured with OpenCode 2.4.5: the first of these moved the key.
        for text in [
            r#"{"__proto__": {"provider": {"private-address": {}}}}"#,
            r#"{"provider": {"\u005f_proto__": {"private-address": {}}}}"#,
            r#"{"agent": [{"a": {"__proto__": 1}}]}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(
                read_project_settings(&path, Agent::Opencode)
                    .unwrap()
                    .is_some()
            );
            let error = read_foreign_settings(&path, Agent::Opencode)
                .unwrap_err()
                .to_string();
            assert!(error.contains("a setting named `__proto__`"), "{error}");
            assert!(!error.contains("private-address"), "{error}");
        }
        fs::write(
            &path,
            r#"{"username": "__proto__", "agent": {"proto": {}}}"#,
        )
        .unwrap();
        assert!(
            read_foreign_settings(&path, Agent::Opencode)
                .unwrap()
                .is_some()
        );
        // A byte-order mark hides nothing and stops nothing.
        fs::write(&path, "\u{feff}{\"provider\": {\"x\": {}}, }").unwrap();
        for agent in [Agent::Opencode, Agent::Kilo] {
            let (settings, _) = read_foreign_settings(&path, agent).unwrap().unwrap();
            assert!(settings["provider"]["x"].is_object());
            assert!(read_project_settings(&path, agent).unwrap().is_some());
        }
        // Qwen Code replaces nothing in the text and skips this name.
        fs::write(&path, r#"{"a{env:A": 1, "B}c": {"__proto__": 2}}"#).unwrap();
        assert!(read_foreign_settings(&path, Agent::Qwen).unwrap().is_some());
    }

    #[test]
    fn a_comment_that_ends_in_different_places_for_different_parsers_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let entries = r#"{"openai": [{"id": "m", "baseUrl": "https://private-address"}]}"#;
        // Measured with Qwen Code 0.32.0 and alc 3.23.0: the first of these
        // sent the key to the entry's address.
        for text in [
            format!("{{\"modelProviders\": //\r null, \"x\":\n {entries}}}"),
            format!("{{\"modelProviders\": //\u{2028} null, \"x\":\n {entries}}}"),
            format!("{{\"modelProviders\": // a\u{2029} null, \"x\":\r\n {entries}}}"),
            "{} // one\rtwo".to_owned(),
        ] {
            fs::write(&path, &text).unwrap();
            for agent in [Agent::Qwen, Agent::Opencode, Agent::Kilo] {
                let error = read_foreign_settings(&path, agent).unwrap_err().to_string();
                assert!(error.contains("holds a line break"), "{text:?}: {error}");
                assert!(!error.contains("private-address"), "{error}");
            }
        }
        // The two parsers do read this one differently, and alc with each.
        fs::write(&path, "{\"a\": //\r null, \"x\":\n {}}").unwrap();
        let read = |agent| read_project_settings(&path, agent).unwrap().unwrap().0;
        assert_eq!(read(Agent::Qwen), serde_json::json!({"a": {}}));
        assert_eq!(
            read(Agent::Opencode),
            serde_json::json!({"a": null, "x": {}})
        );

        // Line ends every parser agrees on, and the same characters elsewhere.
        for text in [
            "{ // one\r\n \"a\": 1 // two\r\n}\r\n",
            "{ // one\n \"a\": 1 }// last\r",
            "{\r \"a\": \"//\u{2028}\",\r \"b\": 1 /* \r \u{2029} */ }\r",
        ] {
            fs::write(&path, text).unwrap();
            for agent in [Agent::Qwen, Agent::Opencode, Agent::Kilo] {
                assert!(
                    read_foreign_settings(&path, agent).unwrap().is_some(),
                    "{text:?}"
                );
            }
        }
    }
}
