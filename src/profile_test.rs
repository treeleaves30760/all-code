//! `alc config test`: asks each API a profile offers for one short answer.
//!
//! An agent that gets a refusal often retries in silence, so a wrong key,
//! address or model looks like a hang. This sends the request a launch would
//! send, with the same address, key header and TLS settings, and says what
//! came back.

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use axum::http::StatusCode;

use crate::bridge::api::{ApiUpstream, ProbeFailure, listed_models, probe};
use crate::config::{ApiEndpoint, ApiWire, Protocol, Provider, ProviderKind, Store};
use crate::doctor::{INDENT, Status, Theme, Tone};
use crate::network::Network;

/// Enough for a local server that loads its model first.
const TIMEOUT: Duration = Duration::from_secs(180);
const DETAIL_LIMIT: usize = 400;
const MODELS_SHOWN: usize = 20;

/// An API to ask, and whether the profile promises it. The others are the
/// ones alc uses on the assumption that such a server has them.
struct Api {
    wire: ApiWire,
    promised: bool,
    used_by: &'static str,
}

pub fn run(store: &Store, name: &str, out: &mut impl Write) -> Result<bool> {
    let provider = store
        .config
        .providers
        .get(name)
        .with_context(|| format!("provider profile '{name}' does not exist"))?;
    store.credentials.check_shell_key(name, provider, None)?;
    // Claude Code uses its own login on an Anthropic profile without a key.
    let login = provider.kind == ProviderKind::Anthropic
        && store.credentials.key_for(name, provider).is_none();
    if login || provider.api_wire().is_none() {
        bail!(
            "'{name}' ({}) signs in with an account, so there is no API key to test; use `alc doctor`",
            provider.kind
        );
    }
    let model = provider.model.trim();
    if model.is_empty() {
        bail!("'{name}' has no model; set one with `alc config upsert {name} --model <id>`");
    }
    // A file edited by hand was not checked when it was saved.
    provider.validate_addresses(name)?;
    let network = Network::current()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let theme = Theme::detect();
    writeln!(out, "{name} ({}), model {model}", provider.kind)?;
    let mut passed = true;
    let mut dir_note = None;
    let mut models_shown = false;
    for api in apis(provider) {
        let endpoint = crate::launch::api_endpoint(store, name, provider, api.wire)?;
        let key = endpoint.key.clone();
        let url = shown_url(&endpoint);
        let upstream = ApiUpstream::with_network(endpoint, &network)?;
        let started = Instant::now();
        let answer = runtime.block_on(async {
            tokio::time::timeout(TIMEOUT, probe(&upstream, model))
                .await
                .unwrap_or_else(|_| {
                    Err(ProbeFailure {
                        status: None,
                        message: format!("no complete answer within {}s", TIMEOUT.as_secs()),
                    })
                })
        });
        let (status, detail) = match &answer {
            Ok(()) => (
                Status::Good,
                format!("answered in {}", elapsed(started.elapsed())),
            ),
            Err(error) => (
                if api.promised {
                    Status::Bad
                } else {
                    Status::Warn
                },
                shown_error(error, key.as_deref()),
            ),
        };
        writeln!(
            out,
            "{INDENT}{} {:<18} {}",
            theme.mark(status),
            label(api.wire),
            theme.paint(status.tone(), &detail)
        )?;
        writeln!(out, "{INDENT}  {}", theme.paint(Tone::Dim, &url))?;
        if let Err(error) = &answer {
            passed &= !api.promised;
            if matches!(
                error.status,
                Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
            ) {
                let source = key_source(name, provider, &key);
                writeln!(out, "{INDENT}  {source}")?;
                dir_note = crate::config::other_dir_note(&source);
            }
            if !api.promised {
                writeln!(out, "{INDENT}  {}", api.used_by)?;
            }
            // A wrong model name is refused with a 4xx, in words that differ
            // from provider to provider, so the list says what the words may not.
            let refused = error.status.is_some_and(|status| {
                status.is_client_error()
                    && status != StatusCode::UNAUTHORIZED
                    && status != StatusCode::FORBIDDEN
            });
            if refused && !models_shown {
                let listed = runtime.block_on(listed_models(&upstream));
                if let Some(line) = other_models(&listed, model) {
                    models_shown = true;
                    writeln!(out, "{INDENT}  {line}")?;
                }
            }
        }
    }
    if provider.kind == ProviderKind::Google && provider.at_vendor_address() {
        writeln!(
            out,
            "{INDENT}Gemini CLI and Qwen Code use Google's own API, which this does not test"
        )?;
    }
    if let Some(note) = dir_note {
        writeln!(out, "{INDENT}{note}")?;
    }
    Ok(passed)
}

fn apis(provider: &Provider) -> Vec<Api> {
    let mut apis = Vec::new();
    let mut add = |wire, promised, used_by| {
        apis.push(Api {
            wire,
            promised,
            used_by,
        });
    };
    if provider.speaks_responses() {
        // A `dual` profile means Chat Completions and Messages; only Codex
        // counts on Responses there.
        add(
            ApiWire::Responses,
            provider.protocol == Protocol::OpenaiResponses,
            "Codex CLI needs this API",
        );
    }
    if provider.speaks_chat() {
        add(
            ApiWire::Chat,
            provider.protocol != Protocol::OpenaiResponses,
            "Aider, Copilot CLI, Goose, Kimi Code CLI, Pi and Qwen Code need this API",
        );
    }
    if provider.speaks_anthropic() {
        add(
            ApiWire::Messages,
            provider.protocol.supports_anthropic() || !provider.kind.is_local_server(),
            "Claude Code needs this API",
        );
    }
    apis
}

fn label(wire: ApiWire) -> &'static str {
    match wire {
        ApiWire::Responses => "Responses",
        ApiWire::Chat => "Chat Completions",
        ApiWire::Messages => "Anthropic Messages",
    }
}

/// The models to choose from, when the provider lists some and the profile's
/// is not one of them.
fn other_models(listed: &[String], model: &str) -> Option<String> {
    if listed.is_empty() || listed.iter().any(|name| name == model) {
        return None;
    }
    let mut names: Vec<&str> = listed
        .iter()
        .map(String::as_str)
        .filter(|name| !name.chars().any(char::is_control))
        .collect();
    if names.is_empty() {
        return None;
    }
    names.sort_unstable();
    names.dedup();
    let more = match names.len().saturating_sub(MODELS_SHOWN) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    names.truncate(MODELS_SHOWN);
    Some(format!(
        "{model} is not in the provider's list: {}{more}",
        names.join(", ")
    ))
}

fn elapsed(time: Duration) -> String {
    if time < Duration::from_secs(1) {
        format!("{} ms", time.as_millis())
    } else {
        format!("{:.1} s", time.as_secs_f64())
    }
}

/// The address without a login or a query, either of which can hold a key.
fn shown_url(endpoint: &ApiEndpoint) -> String {
    let Ok(mut url) = reqwest::Url::parse(&endpoint.url) else {
        return "the address is not a valid URL".to_owned();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.to_string()
}

/// The provider's own words on one line, without the key it may quote.
fn shown_error(error: &ProbeFailure, key: Option<&str>) -> String {
    let mut text = error
        .message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        text = text.replace(key, "<key>");
    }
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let text = crate::doctor::truncate(&text, DETAIL_LIMIT);
    match error.status {
        Some(status) => format!("{} {text}", status.as_u16()),
        None => text,
    }
}

fn key_source(name: &str, provider: &Provider, key: &Option<String>) -> String {
    if key.is_none() {
        return format!("no key was sent; save one with `alc config key {name}`");
    }
    match provider
        .api_key_env
        .as_deref()
        .filter(|_| provider.shell_key().is_some())
    {
        Some(variable) => format!("the key came from the environment variable {variable}"),
        None => format!("the key is the one saved in alc; replace it with `alc config key {name}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AuthStyle;
    use axum::extract::Request;
    use axum::response::{IntoResponse, Response};

    const KEY: &str = "sk-profile-test-secret";
    const CHAT: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"OK\"},\
                        \"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    /// A provider that serves only Chat Completions, under several prefixes
    /// that each fail in their own way.
    async fn provider(request: Request) -> Response {
        let stream = [("content-type", "text/event-stream")];
        let bearer = request.headers().get("authorization").cloned();
        let signed = bearer
            .as_ref()
            .is_some_and(|value| value == format!("Bearer {KEY}").as_str());
        match request.uri().path() {
            "/v1/chat/completions" if signed => (stream, CHAT).into_response(),
            "/key/chat/completions" => (
                StatusCode::UNAUTHORIZED,
                format!("{{\"error\":{{\"message\":\"bad key\\n{KEY}\"}}}}"),
            )
                .into_response(),
            "/page/chat/completions" => ([("content-type", "text/html")], "<html>").into_response(),
            "/late/chat/completions" => (
                stream,
                "data: {\"error\":{\"message\":\"model is overloaded\"}}\n\n",
            )
                .into_response(),
            "/empty/chat/completions" => (stream, "").into_response(),
            "/other/chat/completions" => (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"message":"no such model"}}"#,
            )
                .into_response(),
            "/other/models" => {
                assert_eq!(bearer.unwrap(), format!("Bearer {KEY}").as_str());
                r#"{"data":[{"id":"b-model"},{"id":"a-model"}]}"#.into_response()
            }
            _ => (StatusCode::NOT_FOUND, "").into_response(),
        }
    }

    fn serve() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    let app = axum::Router::new().fallback(provider);
                    axum::serve(listener, app).await.unwrap();
                });
        });
        address
    }

    fn check(protocol: Protocol, base_url: &str) -> (bool, String) {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::load(Some(temp.path().to_path_buf())).unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Custom);
        provider.protocol = protocol;
        provider.base_url = Some(base_url.to_owned());
        provider.model = "m".to_owned();
        provider.auth = AuthStyle::Bearer;
        provider.api_key_env = None;
        store.config.providers.insert("work".into(), provider);
        store.credentials.api_keys.insert("work".into(), KEY.into());
        let mut out = Vec::new();
        let passed = run(&store, "work", &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains(KEY), "{out}");
        (passed, out)
    }

    #[test]
    fn it_reports_what_the_provider_answered_without_the_key() {
        let server = serve();
        for (prefix, passed, expected) in [
            ("v1", true, "answered in"),
            ("key", false, "401 bad key <key>"),
            ("page", false, "web page"),
            ("late", false, "model is overloaded"),
            ("empty", false, ""),
            ("nowhere", false, "404"),
            ("other", false, "400 no such model"),
            (
                "other",
                false,
                "m is not in the provider's list: a-model, b-model",
            ),
        ] {
            let result = check(Protocol::OpenaiChat, &format!("{server}/{prefix}"));
            assert_eq!(result.0, passed, "{prefix}: {}", result.1);
            assert!(result.1.contains(expected), "{prefix}: {}", result.1);
            assert_eq!(result.1.contains("alc config key work"), prefix == "key");
        }
    }

    #[test]
    fn only_a_promised_api_decides_the_result() {
        // Responses is what the profile promises, and this server lacks it.
        let server = serve();
        let (passed, out) = check(Protocol::OpenaiResponses, &format!("{server}/v1"));
        assert!(!passed && out.contains("answered in"), "{out}");

        let mut provider = Provider::for_kind(ProviderKind::Custom);
        provider.base_url = Some("https://gw.example/v1".into());
        let promised = |provider: &Provider| {
            apis(provider)
                .iter()
                .map(|api| (api.wire, api.promised))
                .collect::<Vec<_>>()
        };
        provider.protocol = Protocol::OpenaiResponses;
        assert_eq!(
            promised(&provider),
            [(ApiWire::Responses, true), (ApiWire::Chat, false)]
        );
        provider.protocol = Protocol::AnthropicMessages;
        assert_eq!(promised(&provider), [(ApiWire::Messages, true)]);
        provider.protocol = Protocol::Dual;
        assert_eq!(
            promised(&provider),
            [
                (ApiWire::Responses, false),
                (ApiWire::Chat, true),
                (ApiWire::Messages, true)
            ]
        );
        provider.kind = ProviderKind::Llamacpp;
        provider.protocol = Protocol::Dual;
        assert!(promised(&provider).contains(&(ApiWire::Messages, true)));
        provider.kind = ProviderKind::Vllm;
        provider.protocol = Protocol::OpenaiChat;
        assert_eq!(
            promised(&provider),
            [(ApiWire::Chat, true), (ApiWire::Messages, false)]
        );
    }

    #[test]
    fn the_model_list_is_short_and_only_shown_when_it_helps() {
        let listed: Vec<String> = (0..23).map(|n| format!("m{n:02}")).collect();
        assert_eq!(other_models(&[], "x"), None);
        assert_eq!(other_models(&listed, "m07"), None);
        let line = other_models(&listed, "x").unwrap();
        assert!(
            line.contains("m00, m01") && line.ends_with("m19 and 3 more"),
            "{line}"
        );
        let line = other_models(&["ok".into(), "bad\u{1b}[2J".into()], "x").unwrap();
        assert!(line.ends_with("list: ok"), "{line}");
    }

    #[test]
    fn a_profile_that_signs_in_is_not_asked() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::load(Some(temp.path().to_path_buf())).unwrap();
        for kind in [ProviderKind::Codex, ProviderKind::Anthropic] {
            let mut provider = Provider::for_kind(kind);
            provider.api_key_env = None;
            store.config.providers.insert("work".into(), provider);
            let mut out = Vec::new();
            let error = run(&store, "work", &mut out).unwrap_err().to_string();
            assert!(error.contains("signs in with an account"), "{error}");
            assert!(out.is_empty());
        }
    }

    #[test]
    fn the_shown_address_has_no_login_and_no_query() {
        let endpoint = ApiEndpoint {
            kind: ProviderKind::Custom,
            wire: ApiWire::Chat,
            url: "https://me:pw@gw.example/v1/chat/completions?token=t".into(),
            auth: AuthStyle::Bearer,
            key: None,
        };
        assert_eq!(
            shown_url(&endpoint),
            "https://gw.example/v1/chat/completions"
        );
    }
}
