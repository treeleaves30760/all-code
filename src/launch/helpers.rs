//! Helpers the agent builders share: the home directory, provider URLs and
//! shapes, API keys, and reading the arguments a user passed through.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Result, bail};

use super::LaunchSpec;
use crate::config::{Protocol, Provider, ProviderKind};

pub(crate) fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let name = "USERPROFILE";
    #[cfg(not(windows))]
    let name = "HOME";
    env::var_os(name).map(PathBuf::from)
}

/// The home directory the operating system records for this account, or
/// nothing when it records none, as in some containers. A program that does
/// not read `HOME` works there, wherever the shell points. A lookup that
/// fails is an error, so that a caller does not take it for "no other home".
/// Integration tests point debug builds at an isolated directory instead.
#[cfg(unix)]
pub(crate) fn account_home() -> std::io::Result<Option<PathBuf>> {
    #[cfg(debug_assertions)]
    if let Some(path) = env::var_os("ALC_TEST_ACCOUNT_HOME") {
        return Ok(Some(path.into()));
    }
    // SAFETY: `getuid` cannot fail and has no preconditions.
    recorded_home(unsafe { libc::getuid() }, 1024)
}

/// Not looked up on Windows, where `home_dir` reads the profile folder.
#[cfg(not(unix))]
pub(crate) fn account_home() -> std::io::Result<Option<PathBuf>> {
    Ok(None)
}

/// The home an agent's own runtime works in: the one the shell names, else
/// the one the system records for the account. Node and Python fall back
/// that way when `HOME` is not set, so a check that read `HOME` alone would
/// look nowhere while the agent finds its files.
pub(crate) fn home_or_account() -> std::io::Result<Option<PathBuf>> {
    match home_dir() {
        Some(home) => Ok(Some(home)),
        None => account_home(),
    }
}

/// The home in the account entry of `uid`. `room` is the first size tried
/// for the buffer the entry's strings are written to.
#[cfg(unix)]
fn recorded_home(uid: libc::uid_t, room: usize) -> std::io::Result<Option<PathBuf>> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut buffer: Vec<libc::c_char> = vec![0; room.max(1)];
    loop {
        // SAFETY: `passwd` holds integers and pointers only, so all zeroes is
        // a valid value; the call fills it in.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call, and `buffer` is as
        // long as the length says.
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            )
        };
        match code {
            0 if found.is_null() || entry.pw_dir.is_null() => return Ok(None),
            0 => {
                // SAFETY: after a successful call `pw_dir` is a NUL-terminated
                // string inside `buffer`, which is still alive.
                let dir = unsafe { CStr::from_ptr(entry.pw_dir) }.to_bytes();
                return Ok((!dir.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(dir))));
            }
            libc::ERANGE if buffer.len() < 1 << 20 => buffer.resize(buffer.len() * 2, 0),
            libc::EINTR => {}
            // What some systems answer for an account they hold no entry for.
            libc::ENOENT | libc::ESRCH | libc::EBADF | libc::EPERM => return Ok(None),
            code => return Err(std::io::Error::from_raw_os_error(code)),
        }
    }
}

/// A provider's base URL as an OpenAI-compatible client expects it: Ollama's
/// default `/api` root does not itself serve the OpenAI-shaped routes, so an
/// `/v1` suffix is appended when the configured URL does not already end in
/// one - and for llama.cpp too, whose root is what Claude Code is given, so a
/// profile written with the root still reaches the OpenAI routes. Every other
/// provider kind is returned unchanged (trailing slash trimmed). Shared by
/// every agent builder that speaks OpenAI chat/responses.
pub(crate) fn openai_style_base_url(provider: &Provider) -> Option<String> {
    let base = provider.effective_base_url()?.trim_end_matches('/');
    if matches!(provider.kind, ProviderKind::Ollama | ProviderKind::Llamacpp)
        && !base.ends_with("/v1")
    {
        Some(format!("{base}/v1"))
    } else {
        Some(base.to_owned())
    }
}

/// Splits a chat-style provider's base URL into the root host Goose expects
/// in `OPENAI_HOST` and the request path it expects in `OPENAI_BASE_PATH`.
///
/// "https://api.z.ai/api/paas/v4" -> ("https://api.z.ai", "api/paas/v4/chat/completions")
pub(crate) fn split_chat_url(base: &str) -> (String, String) {
    let trimmed = base.trim_end_matches('/');
    let after_scheme = trimmed.find("://").map(|i| i + 3).unwrap_or(0);
    match trimmed[after_scheme..].find('/') {
        Some(slash) => {
            let origin = &trimmed[..after_scheme + slash];
            let path = &trimmed[after_scheme + slash + 1..];
            (origin.to_owned(), format!("{path}/chat/completions"))
        }
        None => (trimmed.to_owned(), "v1/chat/completions".to_owned()),
    }
}

/// Whether a provider should be driven through its Anthropic-compatible
/// surface rather than an OpenAI-style one.
pub(crate) fn anthropic_shaped(provider: &Provider) -> bool {
    provider.kind == ProviderKind::Anthropic
        || provider.protocol == Protocol::AnthropicMessages
        || (!provider.speaks_chat() && provider.speaks_anthropic())
}

pub(crate) fn key_or_error(
    profile_name: &str,
    provider: &Provider,
    key: Option<String>,
) -> Result<String> {
    if let Some(key) = key.filter(|value| !value.is_empty()) {
        return Ok(key);
    }
    missing_key(profile_name, provider)?;
    unreachable!()
}

pub(crate) fn missing_key(profile_name: &str, provider: &Provider) -> Result<()> {
    let hint = provider
        .api_key_env
        .as_deref()
        .map(|name| format!("set {name} or "))
        .unwrap_or_default();
    bail!(
        "provider '{profile_name}' has no API key; {hint}save one with `alc config key {profile_name}`"
    )
}

pub(crate) fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

pub(crate) fn has_model_override(args: &[OsString]) -> bool {
    // After `--` stands a prompt, whatever it looks like.
    args.iter().take_while(|arg| *arg != "--").any(|arg| {
        let value = arg.to_string_lossy();
        matches!(value.as_ref(), "--model" | "-m")
            || value.starts_with("--model=")
            || value.starts_with("-m=")
    })
}

/// Names the launch's model where a session is resumed and the user named none.
///
/// Some agents run a resumed session on the model it was made with, which can
/// belong to another provider than the profile this launch is for. `commands`
/// are the subcommands that take both options; an empty one stands for the
/// agent's own screen.
pub(crate) fn name_model_on_resume(
    args: &mut Vec<OsString>,
    commands: &[&str],
    resume: &[&str],
    model: &str,
) {
    if !resumes(args, resume) || has_model_override(args) {
        return;
    }
    // A command stands first, or after options that may take values. The
    // agent's own screen may be given a folder; another word is a command
    // this list does not name.
    let starts_with = |prefix: &[u8]| args[0].as_encoded_bytes().starts_with(prefix);
    let command = args
        .iter()
        .take(if starts_with(b"-") { args.len() } else { 1 })
        .take_while(|arg| *arg != "--")
        .position(|arg| commands.iter().any(|command| arg == command));
    let at = match command {
        Some(index) => index + 1,
        None if commands.contains(&"")
            && [&b"-"[..], b".", b"/"].iter().any(|p| starts_with(p)) =>
        {
            0
        }
        None => return,
    };
    args.splice(at..at, ["--model".into(), model.into()]);
}

/// Whether one of the options stands before `--`, alone or as `name=value`.
pub(crate) fn resumes(args: &[OsString], names: &[&str]) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .filter_map(|arg| arg.to_str())
        .any(|arg| names.contains(&arg.split_once('=').map_or(arg, |(name, _)| name)))
}

pub(crate) fn has_effort_override(args: &[OsString]) -> bool {
    args.iter().enumerate().any(|(index, arg)| {
        let value = arg.to_string_lossy();
        value.starts_with("--config=model_reasoning_effort=")
            || value.starts_with("-c=model_reasoning_effort=")
            || (matches!(value.as_ref(), "--config" | "-c")
                && args.get(index + 1).is_some_and(|next| {
                    next.to_string_lossy()
                        .starts_with("model_reasoning_effort=")
                }))
    })
}

pub(crate) fn has_option(args: &[OsString], long: &str, short: &str) -> bool {
    args.iter().any(|arg| {
        let value = arg.to_string_lossy();
        value == long || value == short || value.starts_with(&format!("{long}="))
    })
}

/// Inserts `args` at the very front of `spec.args`, preserving their given
/// order, ahead of anything already there. Unlike every other builder (which
/// injects its own flags before extending with the user's passthrough inside
/// `build`), a bridged agent copies passthrough into `spec.args` verbatim at
/// build time because the bridge-resolved model is not known until
/// `apply_bridge` runs later against the started bridge. `prepend_args` lets
/// `apply_bridge` still land its flags ahead of that already-copied
/// passthrough instead of after it.
pub(crate) fn prepend_args(spec: &mut LaunchSpec, args: &[&str]) {
    for (offset, arg) in args.iter().enumerate() {
        spec.args.insert(offset, OsString::from(*arg));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_account_home_is_read_from_the_entry_whatever_room_it_first_gets() {
        // SAFETY: `getuid` cannot fail and has no preconditions.
        let uid = unsafe { libc::getuid() };
        // One byte cannot hold an entry, so the buffer has to grow.
        let home = recorded_home(uid, 1).unwrap();
        assert_eq!(home, recorded_home(uid, 1024).unwrap());
        // A machine may hold no entry for the account, as some containers do.
        if let Some(home) = home {
            assert!(home.is_absolute(), "{}", home.display());
        }
        // No entry is an answer, not a failure.
        assert_eq!(recorded_home(0x7fff_fff1, 64).unwrap(), None);
    }

    #[test]
    fn a_resumed_session_gets_the_launch_model_only_where_both_options_are_taken() {
        let named = |args: &[&str], commands: &[&str]| {
            let mut args: Vec<OsString> = args.iter().map(OsString::from).collect();
            name_model_on_resume(&mut args, commands, &["--continue", "-s"], "alc/m");
            args.into_iter()
                .map(|arg| arg.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        let run = ["run", "--model", "alc/m"];
        assert_eq!(
            named(&["run", "--continue", "hi"], &["run"]),
            [&run[..], &["--continue", "hi"]].concat()
        );
        assert_eq!(
            named(&["run", "-s=id", "--", "hi"], &["run"]),
            [&run[..], &["-s=id", "--", "hi"]].concat()
        );
        assert_eq!(
            named(&["--continue"], &["run", ""]),
            ["--model", "alc/m", "--continue"]
        );
        assert_eq!(
            named(&["--print-logs", "run", "-s", "id"], &["run", ""]),
            ["--print-logs", "run", "--model", "alc/m", "-s", "id"]
        );
        assert_eq!(
            named(&["--log-level", "DEBUG", "run", "--continue"], &["run"]),
            [
                "--log-level",
                "DEBUG",
                "run",
                "--model",
                "alc/m",
                "--continue"
            ]
        );
        assert_eq!(
            named(&["./project", "--continue"], &["run", ""]),
            ["--model", "alc/m", "./project", "--continue"]
        );
        // `--model` in a prompt is not the user's choice of a model.
        assert_eq!(
            named(&["run", "--continue", "--", "explain", "--model"], &["run"]),
            [&run[..], &["--continue", "--", "explain", "--model"]].concat()
        );
        for (args, commands) in [
            (&["--continue"][..], &["run"][..]),
            (&["export", "-s", "id"], &["run", ""]),
            (&["run", "hi"], &["run", ""]),
            (&["run", "--", "--continue"], &["run", ""]),
            (&["run", "--continue", "--model", "other/m"], &["run", ""]),
            (&["run", "-m=other/m", "--continue"], &["run", ""]),
            (&[], &["run", ""]),
        ] {
            assert_eq!(named(args, commands), args, "{commands:?}");
        }
    }

    #[test]
    fn anthropic_shaped_is_true_for_anthropic_kind() {
        assert!(anthropic_shaped(&Provider::for_kind(
            ProviderKind::Anthropic
        )));
    }

    #[test]
    fn anthropic_shaped_is_false_for_a_dual_surface_chat_preset() {
        // Deepseek speaks both chat and an Anthropic-compatible surface, but
        // it is chat-first, so it must not be routed through the Anthropic skin.
        assert!(!anthropic_shaped(&Provider::for_kind(
            ProviderKind::Deepseek
        )));
    }

    #[test]
    fn anthropic_shaped_is_true_for_an_explicit_anthropic_messages_protocol() {
        let mut provider = Provider::for_kind(ProviderKind::Custom);
        provider.protocol = Protocol::AnthropicMessages;
        assert!(anthropic_shaped(&provider));
    }

    #[test]
    fn anthropic_shaped_is_false_for_openai_kind() {
        assert!(!anthropic_shaped(&Provider::for_kind(ProviderKind::Openai)));
    }

    // Goose's chat-style provider needs a host and a request path split out
    // of alc's single base URL; this is the case that motivated the helper.
    #[test]
    fn split_chat_url_splits_zai_style_paths() {
        assert_eq!(
            split_chat_url("https://api.z.ai/api/paas/v4"),
            (
                "https://api.z.ai".to_owned(),
                "api/paas/v4/chat/completions".to_owned()
            )
        );
    }

    #[test]
    fn split_chat_url_defaults_v1_for_a_bare_origin() {
        assert_eq!(
            split_chat_url("https://api.openai.com"),
            (
                "https://api.openai.com".to_owned(),
                "v1/chat/completions".to_owned()
            )
        );
    }

    #[test]
    fn split_chat_url_splits_the_standard_v1_suffix() {
        assert_eq!(
            split_chat_url("https://api.openai.com/v1"),
            (
                "https://api.openai.com".to_owned(),
                "v1/chat/completions".to_owned()
            )
        );
    }
}
