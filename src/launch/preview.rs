//! What a dry run shows of the Claude Code settings a launch would write.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use anyhow::Result;

use super::LaunchSpec;
use super::process::is_secret_env;
use crate::agents::claude_settings;

/// What a dry run shows of a Claude Code settings document.
pub(crate) struct SettingsPreview {
    /// The arguments with `--settings <path>` where `prepare` would put it.
    pub args: Vec<OsString>,
    /// The document, compact.
    pub document: String,
    /// Where the bridge is, for a Codex route.
    pub bridge: Option<String>,
}

/// The settings a launch would hand Claude Code, computed without writing
/// anything or starting a bridge: a Codex route uses the remembered port, or
/// says the port is chosen when a bridge first starts.
pub(crate) fn settings_preview(
    spec: &LaunchSpec,
    config_dir: &Path,
) -> Result<Option<SettingsPreview>> {
    let Some(plan) = &spec.settings_plan else {
        return Ok(None);
    };
    let port = plan
        .route
        .as_ref()
        .and(crate::bridge_host::files::remembered_port(config_dir));
    let origin = port.map(|port| format!("http://127.0.0.1:{port}"));
    let bytes = claude_settings::finish(plan, origin.as_deref())?;
    let path = if plan.route.is_some() && origin.is_none() {
        claude_settings::settings_dir(config_dir)
            .join("settings-<named when the bridge first starts>.json")
    } else {
        claude_settings::settings_path(config_dir, &bytes)
    };
    // A remembered port is where the bridge will be, not a sign that it is
    // there now: a dry run asks nothing of it, so the line says which.
    let bridge = plan.route.as_ref().map(|route| match port {
        Some(port) => format!(
            "route {}, on 127.0.0.1:{port}, the port it keeps while nothing else takes it",
            route.id
        ),
        None => format!("route {}, on a port chosen when it first starts", route.id),
    });
    let mut args = spec.args.clone();
    let at = claude_settings::insertion_point(plan, &args);
    args.splice(
        at..at,
        [OsString::from("--settings"), path.into_os_string()],
    );
    let mut document: serde_json::Value = serde_json::from_slice(&bytes)?;
    redact_secret_env(&mut document);
    // Masked as well as redacted: a key the user pasted into their own
    // `--settings` under a name nothing recognises is still this launch's
    // provider key, and `mask` knows it by value.
    let document = spec.mask(&serde_json::to_string(&document)?);
    Ok(Some(SettingsPreview {
        args,
        document,
        bridge,
    }))
}

/// Hides the values of environment variables whose names say they carry a
/// credential. alc's own documents hold none - the credential comes from
/// `apiKeyHelper` - but a `--settings` the user passed is merged into them,
/// and a dry run prints the result.
fn redact_secret_env(document: &mut serde_json::Value) {
    let Some(env) = document
        .pointer_mut("/env")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    for (name, value) in env.iter_mut() {
        let upper = name.to_ascii_uppercase();
        // The one name alc writes itself that reads like a credential and
        // holds none: `CLAUDE_CODE_API_KEY_HELPER_TTL_MS` says how often
        // Claude Code reruns the helper, in milliseconds. Hiding it would
        // withhold a plain setting and, worse, tell the reader that alc's own
        // document carries a key - which is the one thing this preview exists
        // to let them check.
        let secret = upper != "CLAUDE_CODE_API_KEY_HELPER_TTL_MS"
            && (is_secret_env(OsStr::new(name))
                || upper.contains("SECRET")
                || upper.contains("PASSWORD")
                // Proxy URLs can carry credentials and exclusions can name private hosts.
                || matches!(upper.as_str(), "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"));
        if secret && value.as_str().is_some_and(|text| !text.is_empty()) {
            *value = serde_json::Value::String("<redacted>".to_owned());
        }
    }
}
