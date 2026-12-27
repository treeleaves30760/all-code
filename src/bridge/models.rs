//! What chatgpt.com says this account may drive.
//!
//! alc's bridge posts every turn to [`upstream::CODEX_RESPONSES_URL`]. The
//! model list has to come from the same party, or the two can disagree about
//! what exists - and they did: a model chatgpt.com streamed happily on
//! request was missing from every picker alc built, because the list came
//! from a locally installed Codex that alc does not route a single byte
//! through.
//!
//! This is a source, not an authority. [`crate::model_catalog`] puts the
//! models alc ships back over whatever comes out of here, so a refused
//! request, an expired token or a captive portal costs freshness and never
//! completeness - which is what lets this sit in front of a launch at all.

use std::time::Duration;

use crate::network::{Network, Redirects};
use crate::usage::accounts::CodexLogin;

use super::upstream;

pub(crate) const CODEX_MODELS_URL: &str = "https://chatgpt.com/backend-api/codex/models";

/// Measured at just under 400 KiB: most of the payload is per-model prompt
/// text alc parses past and throws away. `usage::quota` caps its bodies at
/// 256 KiB because a quota answer larger than that is not the endpoint it
/// thinks it is; that reasoning does not carry over, and reusing the number
/// would truncate every single response and make the fetch fail on every
/// machine while looking like a network fault.
const CATALOG_BODY_LIMIT: u64 = 4 * 1024 * 1024;

/// Split rather than one global budget: this runs in front of a launch, so a
/// machine with no route has to give up in seconds, while a slow link
/// carrying four hundred kilobytes needs longer than that to finish.
const CATALOG_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(12);

/// The catalog body, as JSON text for the caller to parse.
///
/// `client_version` is the caller's problem on purpose: chatgpt.com gates
/// each model on a `minimal_client_version` and compares it against whatever
/// the caller declares, so the number decides the answer, and deciding it
/// belongs next to the code that knows which Codex is installed.
///
/// The expiry is checked here and the token is never rotated. A Codex refresh
/// token is single-use and its rotation is single-flighted behind the
/// bridge's tokio mutex; a blocking caller cannot join that, so refreshing
/// from here could retire a token a live session is about to sign with.
pub(crate) fn fetch_account_models(
    login: &CodexLogin,
    client_version: &str,
    now_ms: u64,
) -> Result<String, String> {
    login.check_expiry(now_ms)?;

    let url = format!("{}?client_version={client_version}", endpoint());
    let bearer = format!("Bearer {}", login.access_token);
    let agent = Network::current()
        .and_then(|network| {
            network.blocking(
                CATALOG_TIMEOUT,
                Some(CATALOG_CONNECT_TIMEOUT),
                Redirects::Never,
            )
        })
        .map_err(|error| error.to_string())?;
    let mut request = agent
        .get(&url)
        .header("authorization", &bearer)
        .header("accept", "application/json")
        // Both carry the Codex user agent, like every other authenticated
        // call alc makes to chatgpt.com. A different string would put alc in
        // a rate-limit bucket nobody has measured, for no gain.
        .header("user-agent", upstream::USER_AGENT)
        .header("originator", upstream::USER_AGENT);
    // Unlike the usage endpoint this one does not need the account id, so a
    // login that carries none must not be turned away before it is asked.
    if let Some(account) = login.account_id.as_deref() {
        request = request.header("chatgpt-account-id", account);
    }

    let response = crate::network::send(request)
        .map_err(|error| format!("could not reach chatgpt.com: {error}"))?;
    check_status(response.status().as_u16(), login, client_version)?;
    crate::network::read_text(response, CATALOG_BODY_LIMIT)
        .map_err(|error| format!("could not read chatgpt.com's model catalog: {error}"))
}

fn check_status(status: u16, login: &CodexLogin, client_version: &str) -> Result<(), String> {
    match status {
        200..=299 => Ok(()),
        400 => Err(format!(
            "chatgpt.com rejected client_version {client_version}"
        )),
        401 | 403 => Err(format!(
            "chatgpt.com refused the Codex login; run {}",
            login.login_command
        )),
        429 => Err("chatgpt.com is rate limiting alc; try again later".to_owned()),
        other => Err(format!("chatgpt.com answered {other}")),
    }
}

/// The real endpoint, or the same path on `ALC_CODEX_API_BASE` in a debug
/// build.
///
/// Compiled out of release builds for the same reason `usage::quota` compiles
/// its override out: a shipped binary must not be pointable at a host that
/// did not issue the token it is about to send.
fn endpoint() -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("ALC_CODEX_API_BASE")
        && !base.is_empty()
    {
        return format!("{}/backend-api/codex/models", base.trim_end_matches('/'));
    }
    CODEX_MODELS_URL.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_errors_name_the_codex_login_for_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(&path, r#"{"tokens":{"access_token":"expired"}}"#).unwrap();
        let login = crate::usage::accounts::read_codex_login(&path, None).unwrap();
        let command = format!(
            "`codex login` with CODEX_HOME set to {}",
            dir.path().display()
        );
        assert_eq!(
            fetch_account_models(&login, "1.0.0", 0).unwrap_err(),
            format!(
                "the Codex token has expired; run {command}, or start a bridged session once so the adapter refreshes it"
            )
        );
        for status in [401, 403] {
            assert_eq!(
                check_status(status, &login, "1.0.0").unwrap_err(),
                format!("chatgpt.com refused the Codex login; run {command}")
            );
        }
    }
}
