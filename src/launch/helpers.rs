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
    bail!("provider '{profile_name}' has no API key; {hint}run `alc config` to save one")
}

pub(crate) fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

pub(crate) fn has_model_override(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        let value = arg.to_string_lossy();
        matches!(value.as_ref(), "--model" | "-m")
            || value.starts_with("--model=")
            || value.starts_with("-m=")
    })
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
