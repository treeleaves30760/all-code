//! Routing for a single session. `launch::Bridge` polls `/healthz` to decide
//! the bridge came up; it must answer 200 with no credentials and no upstream
//! contact, or a bad `auth.json` turns into "the adapter did not become ready"
//! instead of a message naming the file.

use std::sync::Arc;

use axum::Router;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};

use super::{BridgeError, BridgeState, chat, code_assist, messages, responses};
use crate::config::Agent;

/// Build the guarded routes and return the fresh credential for this child.
/// As on the hub, a failure to obtain 32 random bytes stops the launch.
pub(crate) fn router(state: Arc<BridgeState>, port: u16) -> anyhow::Result<(Router, String)> {
    let mut router = Router::new()
        .route("/v1/messages", post(messages::handle_messages))
        .route(
            "/v1/messages/count_tokens",
            post(messages::handle_count_tokens),
        );

    // Claude's translated API profiles need only the Messages routes.
    if state.config.responses_api {
        router = router
            .route("/v1/responses", post(responses::handle))
            .route("/v1/chat/completions", post(chat::handle));
    }

    // Code Assist has both /v1internal:<rpc> and /v1internal/<resource>.
    let agy = state.config.agent == Agent::Agy;
    if agy && state.config.code_assist.is_some() {
        router = router.fallback(code_assist::handle);
    }

    // A coding agent's turn carries whatever it has read: a long session with
    // several files in context passes a couple of megabytes without being
    // remarkable, and axum's 2 MiB default would refuse it outright. The
    // bridge this replaces has no such cap on these routes, so a limit here
    // would be a regression that only shows up once someone is deep into real
    // work - and it would arrive as bare text rather than an error envelope
    // the agent can parse. The upstream decides what is too large.
    let routes = router
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(state);
    guarded(routes, port, agy)
}

fn guarded(routes: Router, port: u16, agy: bool) -> anyhow::Result<(Router, String)> {
    let token = crate::remote::generate_token()?;
    let guard = Arc::new(SessionGuard {
        hosts: ["127.0.0.1", "localhost", "[::1]"].map(|host| format!("{host}:{port}")),
        token: token.clone(),
        agy,
    });
    // Axum layers run after route selection. Wrap the whole service so the
    // inner router only ever sees agy's stripped URI, even on /v1 routes.
    let app = Router::new()
        .fallback_service(routes)
        .layer(middleware::from_fn_with_state(guard, require_session))
        .route("/healthz", get(healthz));
    Ok((app, token))
}

struct SessionGuard {
    hosts: [String; 3],
    token: String,
    agy: bool,
}

impl SessionGuard {
    fn allows_headers(&self, headers: &HeaderMap) -> bool {
        // Match one exact authority, including the bound port, as on the hub.
        // CLI clients have no reason to send even a loopback Origin.
        let mut hosts = headers.get_all(header::HOST).iter();
        hosts.next().is_some_and(|host| {
            self.hosts
                .iter()
                .any(|allowed| host.as_bytes().eq_ignore_ascii_case(allowed.as_bytes()))
        }) && hosts.next().is_none()
            && !headers.contains_key(header::ORIGIN)
            && headers
                .get_all("sec-fetch-site")
                .iter()
                .all(|value| matches!(value.as_bytes(), b"none" | b"same-origin"))
    }

    fn authenticated(&self, request: &mut Request) -> bool {
        if self.agy {
            let Some(uri) = self.verified_uri(request.uri()) else {
                return false;
            };
            *request.uri_mut() = uri;
            request.extensions_mut().remove::<OriginalUri>();
            return true;
        }
        let headers = request.headers();
        // Claude can send an empty x-api-key alongside a valid bearer.
        let bearers = headers
            .get_all(header::AUTHORIZATION)
            .iter()
            .filter_map(|value| {
                let (scheme, key) = value.to_str().ok()?.split_once(' ')?;
                scheme
                    .eq_ignore_ascii_case("bearer")
                    .then(|| key.trim_start_matches(' ').as_bytes())
            });
        let keys = headers
            .get_all("x-api-key")
            .iter()
            .chain(headers.get_all("x-goog-api-key").iter())
            .map(|value| value.as_bytes());
        !self.token.is_empty()
            && bearers
                .chain(keys)
                .any(|key| crate::remote::constant_time_eq(key, self.token.as_bytes()))
    }

    /// Check the raw first segment before decoding or normalizing anything.
    /// Slice the path and query together so Google's parameters survive.
    fn verified_uri(&self, uri: &Uri) -> Option<Uri> {
        let (key, _) = uri.path().strip_prefix('/')?.split_once('/')?;
        if key.is_empty() || !crate::remote::constant_time_eq(key.as_bytes(), self.token.as_bytes())
        {
            return None;
        }
        uri.path_and_query()?
            .as_str()
            .get(1 + key.len()..)?
            .parse()
            .ok()
    }
}

async fn require_session(
    State(guard): State<Arc<SessionGuard>>,
    mut request: Request,
    next: Next,
) -> Response {
    let error = if !guard.allows_headers(request.headers()) {
        BridgeError::new(
            StatusCode::FORBIDDEN,
            "permission_error",
            "alc's session bridge refused the Host, Origin or Sec-Fetch-Site header",
        )
    } else if !guard.authenticated(&mut request) {
        BridgeError::auth(
            "alc's session bridge requires a valid credential. Check whether the agent's \
             configuration or environment replaced the credential alc set for this session.",
        )
    } else {
        return next.run(request).await;
    };
    if guard.agy {
        code_assist::google_error(&error)
    } else if request.uri().path().starts_with("/v1/messages") {
        error.anthropic()
    } else {
        error.openai()
    }
}

/// Liveness only. Deliberately says nothing about credentials: a 200 here
/// means the port is serving, and every other question is answered by the
/// request that asks it.
async fn healthz() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::BridgeConfig;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    const HOST: (&str, &str) = ("host", "127.0.0.1:12345");
    const COUNT: &str = "/v1/messages/count_tokens";

    fn app(agent: Agent) -> (Router, String) {
        configured(agent, (agent == Agent::Agy).then_some("invalid"))
    }

    fn configured(agent: Agent, google_base: Option<&str>) -> (Router, String) {
        let mut state = BridgeState::new(BridgeConfig {
            auth_file: std::path::PathBuf::from("/nonexistent/auth.json"),
            effort: None,
            responses_api: agent != Agent::Claude,
            agent,
            provider: "codex".to_owned(),
            ledger: None,
            code_assist: google_base.map(|base| {
                let mut model = crate::model_catalog::ModelCatalog::built_in()
                    .models
                    .remove(0);
                model.id = "test-model".into();
                code_assist::CodeAssistConfig {
                    models: vec![model],
                    google_base: base.into(),
                    served_by: "Codex".into(),
                }
            }),
            claude_tiers: None,
            upstream: crate::bridge::UpstreamKind::Codex,
        })
        .expect("the state builds without touching the auth file");
        // The relay test must reach only its local mock even on a proxy host.
        state.http = reqwest::Client::builder().no_proxy().build().unwrap();
        router(Arc::new(state), 12345).unwrap()
    }

    async fn post(app: &Router, path: &str, headers: &[(&str, &str)]) -> Response {
        send(app, Method::POST, path, headers).await
    }

    async fn send(app: &Router, method: Method, path: &str, headers: &[(&str, &str)]) -> Response {
        let mut request = Request::builder().method(method).uri(path);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        let body = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
        app.clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn healthz_answers_before_any_credential_is_read() {
        for agent in [Agent::Claude, Agent::Agy] {
            let (app, _) = app(agent);
            for headers in [vec![], vec![("host", "127.0.0.1")]] {
                assert_eq!(
                    send(&app, Method::GET, "/healthz", &headers).await.status(),
                    StatusCode::OK
                );
                assert_eq!(
                    post(&app, "/healthz", &headers).await.status(),
                    StatusCode::METHOD_NOT_ALLOWED
                );
            }
        }
    }

    #[tokio::test]
    async fn guard_runs_before_method_and_path_routing() {
        let (app, token) = app(Agent::Opencode);
        for path in [
            COUNT,
            "/v1/messages",
            "/v1/responses",
            "/v1/chat/completions",
        ] {
            for method in [Method::GET, Method::OPTIONS, Method::HEAD, Method::PUT] {
                assert_eq!(
                    send(&app, method.clone(), path, &[]).await.status(),
                    StatusCode::FORBIDDEN
                );
                assert_eq!(
                    send(&app, method.clone(), path, &[HOST]).await.status(),
                    StatusCode::UNAUTHORIZED
                );
                assert_eq!(
                    send(&app, method, path, &[HOST, ("x-api-key", &token)])
                        .await
                        .status(),
                    StatusCode::METHOD_NOT_ALLOWED
                );
            }
        }
        for path in [
            "//v1/messages",
            "/%761internal:countTokens",
            "/v1internal:../v1/messages",
        ] {
            assert_eq!(
                post(&app, path, &[HOST]).await.status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                post(&app, path, &[HOST, ("x-api-key", &token)])
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn the_openai_surfaces_are_absent_unless_the_plan_asked_for_them() {
        let (app, token) = app(Agent::Claude);
        for path in ["/v1/responses", "/v1/chat/completions"] {
            assert_eq!(
                post(&app, path, &[HOST, ("x-api-key", &token)])
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn refuses_untrusted_hosts_and_browser_requests_even_with_the_key() {
        let (app, token) = app(Agent::Claude);
        let key = ("x-api-key", token.as_str());
        for headers in [
            vec![key],
            vec![key, ("host", "127.0.0.1")],
            vec![key, ("host", "localhost:12346")],
            vec![key, ("host", "rebound.example:12345")],
            vec![key, HOST, ("host", "rebound.example:12345")],
            vec![key, HOST, ("origin", "http://127.0.0.1:12345")],
            vec![key, HOST, ("origin", "")],
            vec![key, HOST, ("sec-fetch-site", "same-site")],
            vec![key, HOST, ("sec-fetch-site", "cross-site")],
            vec![
                key,
                HOST,
                ("sec-fetch-site", "none"),
                ("sec-fetch-site", "cross-site"),
            ],
        ] {
            assert_eq!(
                post(&app, COUNT, &headers).await.status(),
                StatusCode::FORBIDDEN
            );
        }
    }

    #[tokio::test]
    async fn requires_the_session_key_on_every_model_route_before_reading_the_body() {
        let (app, token) = app(Agent::Opencode);
        let wrong_scheme = format!("Basic {token}");
        for path in [
            COUNT,
            "/v1/messages",
            "/v1/responses",
            "/v1/chat/completions",
        ] {
            for headers in [
                vec![HOST],
                vec![HOST, ("authorization", "Bearer best-session")],
                vec![HOST, ("authorization", wrong_scheme.as_str())],
                vec![HOST, ("authorization", "Bearer ")],
                vec![HOST, ("authorization", "Bearer   ")],
                vec![HOST, ("x-api-key", "test-sessioN")],
                vec![HOST, ("x-goog-api-key", "test-sessioN")],
            ] {
                let response = post(&app, path, &headers).await;
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
                let body = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["error"]["type"], "authentication_error");
                assert_eq!(body["type"] == "error", path.starts_with("/v1/messages"));
                assert!(
                    body["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("configuration or environment")
                );
                assert!(!body.to_string().contains("-session"));
                assert!(!body.to_string().contains(&token));
            }
        }
    }

    #[tokio::test]
    async fn accepts_only_the_bound_loopback_authorities_with_a_valid_credential() {
        let (app, token) = app(Agent::Claude);
        let bearer = format!("Bearer {token}");
        let lower = format!("bearer {token}");
        for headers in [
            vec![HOST, ("authorization", lower.as_str())],
            vec![HOST, ("x-api-key", token.as_str())],
            vec![
                ("host", "LOCALHOST:12345"),
                ("sec-fetch-site", "none"),
                ("x-api-key", ""),
                ("authorization", bearer.as_str()),
            ],
            vec![
                ("host", "[::1]:12345"),
                ("sec-fetch-site", "same-origin"),
                ("x-goog-api-key", token.as_str()),
            ],
        ] {
            assert_eq!(post(&app, COUNT, &headers).await.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn reusing_a_port_does_not_reuse_its_session_credential() {
        let (_, previous) = app(Agent::Claude);
        let (app, current) = app(Agent::Claude);
        assert_eq!(current.len(), 43); // 256 bits in unpadded base64url.
        for (key, status) in [
            (previous, StatusCode::UNAUTHORIZED),
            (current, StatusCode::OK),
        ] {
            let bearer = format!("Bearer {key}");
            assert_eq!(
                post(&app, COUNT, &[HOST, ("authorization", &bearer)])
                    .await
                    .status(),
                status
            );
        }
    }

    #[tokio::test]
    async fn code_assist_config_alone_does_not_enable_agys_routes_or_credentials() {
        let (app, token) = configured(Agent::Opencode, Some("invalid"));
        let rpc = "/v1internal:countTokens";
        assert_eq!(
            post(&app, rpc, &[HOST]).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(&app, &format!("/{token}{rpc}"), &[HOST])
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(&app, rpc, &[HOST, ("x-api-key", &token)])
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }

    async fn google_refusal(response: Response, expected: StatusCode, status: &str, token: &str) {
        assert_eq!(response.status(), expected);
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], expected.as_u16());
        assert_eq!(body["error"]["status"], status);
        assert!(body["error"]["message"].is_string());
        assert!(!body.to_string().contains(token));
    }

    #[tokio::test]
    async fn agy_needs_the_raw_secret_segment_even_with_valid_credential_headers() {
        let (app, token) = app(Agent::Agy);
        let bearer = format!("Bearer {token}");
        let encoded = format!("%{:02X}{}", token.as_bytes()[0], &token[1..]);
        for key in [
            ("authorization", bearer.as_str()),
            ("x-api-key", token.as_str()),
            ("x-goog-api-key", token.as_str()),
        ] {
            for path in [
                "/v1internal:countTokens",
                COUNT,
                &format!("//{token}/v1internal:countTokens"),
                &format!("/{token}"),
            ] {
                let response = post(&app, path, &[HOST, key]).await;
                google_refusal(
                    response,
                    StatusCode::UNAUTHORIZED,
                    "UNAUTHENTICATED",
                    &token,
                )
                .await;
            }
        }
        for path in [
            "/v1internal:countTokens",
            COUNT,
            "/v1internal/cascadeNuxes?page_size=1000",
            "/v1/messages",
            "/v1/responses",
            "/v1/chat/completions",
            "/unknown",
        ] {
            for prefix in [
                "",
                "/wrong",
                &format!("/{encoded}"),
                &format!("/../{token}"),
            ] {
                let response = post(
                    &app,
                    &format!("{prefix}{path}"),
                    &[HOST, ("authorization", &bearer)],
                )
                .await;
                google_refusal(
                    response,
                    StatusCode::UNAUTHORIZED,
                    "UNAUTHENTICATED",
                    &token,
                )
                .await;
            }
        }
        for path in ["/v1internal:countTokens", COUNT] {
            let path = format!("/{token}{path}");
            assert_eq!(
                post(&app, &path, &[HOST, ("authorization", "Bearer google")])
                    .await
                    .status(),
                StatusCode::OK
            );
            for headers in [
                vec![("host", "evil.test:12345")],
                vec![HOST, ("origin", "null")],
                vec![HOST, ("sec-fetch-site", "cross-site")],
            ] {
                google_refusal(
                    post(&app, &path, &headers).await,
                    StatusCode::FORBIDDEN,
                    "PERMISSION_DENIED",
                    &token,
                )
                .await;
            }
        }
    }

    #[tokio::test]
    async fn agy_relay_receives_only_the_original_google_path_query_and_authorization() {
        let routes = Router::new().fallback(
            |uri: Uri, OriginalUri(original): OriginalUri, headers: HeaderMap| async move {
                assert_eq!(uri, original);
                assert_eq!(headers[header::AUTHORIZATION], "Bearer google");
                uri.to_string()
            },
        );
        let (app, token) = guarded(routes, 12345, true).unwrap();
        for (method, path) in [
            (Method::POST, "/v1internal:loadCodeAssist"),
            (Method::POST, "/v1internal:listExperiments"),
            (
                Method::GET,
                "/v1internal/cascadeNuxes?page_size=1000&page_token=a%2Fb",
            ),
        ] {
            let response = send(
                &app,
                method,
                &format!("/{token}{path}"),
                &[HOST, ("authorization", "Bearer google")],
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert_eq!(bytes, path);
        }
    }

    #[tokio::test]
    async fn agy_relay_strips_the_session_path_and_referer_before_contacting_google() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/mock", listener.local_addr().unwrap());
        let mock =
            Router::new().fallback(|method: Method, uri: Uri, headers: HeaderMap| async move {
                axum::Json(serde_json::json!({
                    "method": method.as_str(),
                    "target": uri.to_string(),
                    "referer": headers.contains_key(header::REFERER),
                    "authorization": headers[header::AUTHORIZATION].to_str().unwrap(),
                }))
            });
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let (app, token) = configured(Agent::Agy, Some(&base));
        let referer = format!("http://127.0.0.1:12345/{token}/v1internal:loadCodeAssist");
        for (method, path) in [
            (Method::POST, "/v1internal:loadCodeAssist"),
            (
                Method::GET,
                "/v1internal/operations/onboard-1?token=a%2Fb&page_size=1000",
            ),
            (Method::POST, "/v1internal/notifications/ab.cd:dismiss"),
        ] {
            let response = send(
                &app,
                method.clone(),
                &format!("/{token}{path}"),
                &[
                    HOST,
                    ("authorization", "Bearer google"),
                    ("referer", &referer),
                ],
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 2048)
                .await
                .unwrap();
            let seen: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(!seen.to_string().contains(&token));
            assert_eq!(seen["target"], format!("/mock{path}"));
            assert_eq!(seen["method"], method.as_str());
            assert_eq!(seen["authorization"], "Bearer google");
            assert_eq!(seen["referer"], false);
        }
        server.abort();
    }

    #[tokio::test]
    async fn agy_rejects_bad_methods_and_paths_after_authentication() {
        let (app, token) = app(Agent::Agy);
        for (method, path) in [
            (Method::GET, "/v1internal:countTokens"),
            (Method::DELETE, "/v1internal:loadCodeAssist"),
            (Method::DELETE, "/v1internal/cascadeNuxes?page_size=1000"),
        ] {
            let response = send(&app, method, &format!("/{token}{path}"), &[HOST]).await;
            google_refusal(
                response,
                StatusCode::METHOD_NOT_ALLOWED,
                "INVALID_ARGUMENT",
                &token,
            )
            .await;
        }
        for path in [
            "//v1/messages",
            "/%761internal:countTokens",
            "/v1internal/cascadeNuxes/../x",
        ] {
            assert_eq!(
                post(&app, &format!("/{token}{path}"), &[HOST])
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
        for rpc in [
            "",
            "../v1/messages",
            "x..y",
            "foo/bar",
            "%2e%2e",
            "foo%2Fbar",
            "foo%5cbar",
        ] {
            let response = post(&app, &format!("/{token}/v1internal:{rpc}"), &[HOST]).await;
            google_refusal(
                response,
                StatusCode::BAD_REQUEST,
                "INVALID_ARGUMENT",
                &token,
            )
            .await;
        }
    }
}
