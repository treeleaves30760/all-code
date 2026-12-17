//! The in-process bridge: planning it for a launch, and starting and
//! stopping it around the agent.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::codex::{resolve_codex_effort, resolve_codex_model};
use super::helpers::{key_or_error, openai_style_base_url};
use super::{BridgeApi, BridgePlan, LaunchOverrides, LaunchSpec};
use crate::agents;
use crate::bridge::BridgeConfig;
use crate::config::{Agent, AuthStyle, Provider, ProviderKind, ReasoningEffort, Store};
use crate::model_catalog::ModelInfo;

/// The in-process bridge plan for a kind reached through alc's bridge - the
/// Codex login - or `None` for a kind an agent reaches directly.
pub(crate) fn bridge_plan(
    provider: &Provider,
    overrides: &LaunchOverrides,
    api: BridgeApi,
) -> Result<Option<BridgePlan>> {
    match provider.kind {
        ProviderKind::Codex => Ok(Some(BridgePlan {
            model: overrides
                .model
                .clone()
                .map_or_else(|| resolve_codex_model(provider), Ok)?,
            effort: overrides
                .reasoning_effort
                .or(provider.reasoning_effort)
                .or(resolve_codex_effort(provider)?),
            context_window: overrides.context_window,
            options: overrides.model_options.clone(),
            api,
            upstream: None,
        })),
        _ => Ok(None),
    }
}

/// The in-process bridge plan for an agent that cannot speak `provider`'s
/// wire itself, or `None` when it can ([`Provider::bridge_wire`]). The
/// bridge translates each turn and signs it with the profile's key, which is
/// recorded as a secret so a shared session scrubs it.
pub(crate) fn api_bridge_plan(
    spec: &mut LaunchSpec,
    store: &crate::config::Store,
    profile_name: &str,
    provider: &Provider,
    overrides: &LaunchOverrides,
    api: BridgeApi,
) -> Result<Option<BridgePlan>> {
    let Some(wire) = provider.bridge_wire(spec.agent) else {
        return Ok(None);
    };
    let model = overrides
        .model
        .clone()
        .unwrap_or_else(|| provider.model.clone());
    let model = model.trim().to_owned();
    if model.is_empty() {
        bail!(
            "provider '{profile_name}' names no model; set one with `alc config upsert \
             {profile_name} --model <id>` or pass --model"
        );
    }
    let endpoint = api_endpoint(store, profile_name, provider, wire)?;
    if let Some(key) = &endpoint.key {
        spec.mark_secret_value(key);
    }
    let effort = overrides.reasoning_effort.or(provider.reasoning_effort);
    let options = if overrides.model_options.is_empty() {
        vec![ModelInfo {
            id: model.clone(),
            name: model.clone(),
            description: format!("{model} through '{profile_name}' ({})", wire.as_str()),
            context_window: overrides.context_window.unwrap_or(128_000),
            max_context_window: 0,
            default_effort: effort.unwrap_or(ReasoningEffort::Medium),
            supported_efforts: vec![effort.unwrap_or(ReasoningEffort::Medium)],
            priority: None,
        }]
    } else {
        overrides.model_options.clone()
    };
    Ok(Some(BridgePlan {
        model,
        effort,
        context_window: overrides.context_window,
        options,
        api,
        upstream: Some(endpoint),
    }))
}

/// Where the bridge sends `profile_name`'s turns over `wire`, and the key it
/// signs them with, read the way this profile's key is always read. Shared by
/// a launch's own plan and by a fallback's (`bridge::failover`), so a profile
/// reached as a fallback is reached exactly as it would be launched.
pub(crate) fn api_endpoint(
    store: &Store,
    profile_name: &str,
    provider: &Provider,
    wire: crate::config::ApiWire,
) -> Result<crate::config::ApiEndpoint> {
    let url = match wire {
        crate::config::ApiWire::Responses | crate::config::ApiWire::Chat => {
            let base = openai_style_base_url(provider)
                .with_context(|| format!("provider '{profile_name}' needs a base URL"))?;
            let path = if wire == crate::config::ApiWire::Responses {
                "responses"
            } else {
                "chat/completions"
            };
            format!("{}/{path}", base.trim_end_matches('/'))
        }
        crate::config::ApiWire::Messages => {
            let base = agents::claude::claude_base_url(provider).with_context(|| {
                format!("provider '{profile_name}' needs an Anthropic base URL")
            })?;
            format!("{}/v1/messages", base.trim_end_matches('/'))
        }
    };
    let saved = store.credentials.key_for(profile_name, provider);
    let key = match provider.auth {
        AuthStyle::Native => None,
        // A keyless profile still sends a key it has: a server started with
        // `--api-key` refuses even its model list without one.
        AuthStyle::None => saved.filter(|key| !key.is_empty()),
        // A local server answers without one; a hosted API is refused.
        AuthStyle::ApiKey | AuthStyle::Bearer if provider.kind.is_local_server() => {
            saved.filter(|key| !key.is_empty())
        }
        AuthStyle::ApiKey | AuthStyle::Bearer => Some(key_or_error(profile_name, provider, saved)?),
    };
    Ok(crate::config::ApiEndpoint {
        kind: provider.kind,
        wire,
        url,
        auth: provider.auth,
        key,
    })
}

/// What the bridge needs to serve this one plan.
///
/// Claude Code on a translated API uses Messages and sends its own model
/// and effort on every request. Its Codex login uses the background host.
fn bridge_config(
    auth_file: PathBuf,
    plan: &BridgePlan,
    agent: Agent,
    provider: String,
    ledger: Option<PathBuf>,
    upstream: crate::bridge::UpstreamKind,
) -> BridgeConfig {
    let per_request = plan.api == BridgeApi::Messages;
    let code_assist = (plan.api == BridgeApi::CodeAssist).then(|| {
        if plan.upstream.is_some() {
            crate::bridge::code_assist::CodeAssistConfig::serving(plan.options.clone(), &provider)
        } else {
            crate::bridge::code_assist::CodeAssistConfig::new(plan.options.clone())
        }
    });
    BridgeConfig {
        auth_file,
        effort: (!per_request).then_some(plan.effort).flatten(),
        responses_api: !per_request,
        agent,
        provider,
        ledger,
        claude_tiers: None,
        upstream,
        code_assist,
    }
}

pub(crate) struct Bridge {
    port: u16,
    pub(super) token: String,
    /// Dropped to tell the server to stop; the runtime thread ends with it.
    shutdown: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Bridge {
    /// The login path is the one the launch resolved in the user's own shell
    /// (`codex_auth_file`). Resolving it here instead
    /// would read the environment of whichever process is starting the
    /// bridge, which on the shared path is the hub.
    pub(super) fn start(plan: &BridgePlan, spec: &LaunchSpec, config_dir: &Path) -> Result<Self> {
        let ledger = Some(config_dir.join(crate::usage::ledger::LEDGER_FILE));
        // No model allowlist, on purpose: a stale one is the whole reason
        // this code exists. Upstream decides what it will serve, and says so
        // in terms the agent can show the user.
        let (native, adapter, thread_name) = if let Some(endpoint) = &plan.upstream {
            let config = bridge_config(
                PathBuf::new(),
                plan,
                spec.agent,
                spec.provider_name.clone(),
                ledger,
                crate::bridge::UpstreamKind::Api(endpoint.clone()),
            );
            (config, "API adapter", "api-bridge")
        } else {
            // No fallback to resolving it here. `build` resolves it in the
            // user's shell, and a launch that arrives without one has lost it
            // somewhere - re-deriving it from whatever process this happens
            // to be would answer with the hub's environment and quietly read,
            // and rotate, a different `auth.json` than the user meant.
            let auth_file = spec.codex_auth_file.clone().context(
                "this launch reached the Codex adapter without a credential path; \
                 it was resolved when the launch was built and has been lost since. \
                 This is an alc bug - please report it",
            )?;
            if !auth_file.is_file() {
                bail!(
                    "Codex credentials were not found at {}; run `codex login` and retry",
                    auth_file.display()
                );
            }
            let config = bridge_config(
                auth_file,
                plan,
                spec.agent,
                spec.provider_name.clone(),
                ledger,
                crate::bridge::UpstreamKind::Codex,
            );
            (config, "Codex adapter", "codex-bridge")
        };

        // Built here, on the calling thread and before any runtime exists,
        // rather than inside `block_on`: blocking I/O does not belong on an
        // async worker. A failure is reported as itself, before a port is
        // even reserved.
        // The profile's fallbacks, read where this bridge runs: a shared
        // session's hub reads keys and logins from its own environment.
        let failover = crate::bridge::failover::for_bridge(
            crate::bridge::failover::Setup {
                config_dir,
                primary: &spec.provider_name,
                agent: spec.agent,
                primary_login: plan
                    .upstream
                    .is_none()
                    .then_some(native.auth_file.as_path()),
                primary_cooldown: std::sync::Arc::default(),
                ledger: native.ledger.clone(),
            },
            &|auth_file| {
                std::sync::Arc::new(crate::bridge::auth::AuthManager::new(auth_file.to_owned()))
            },
        );
        let state = crate::bridge::BridgeState::new(native)
            .map(|state| match failover {
                Some(failover) => state.with_failover(failover),
                None => state,
            })
            .map(std::sync::Arc::new)
            .map_err(|error| anyhow::anyhow!("the {adapter} could not start: {error:#}"))?;

        // Bound with the standard library, so the port is known before the
        // runtime exists and `base_url` can be handed to the agent builders
        // without waiting for anything to start.
        let listener = TcpListener::bind("127.0.0.1:0")
            .with_context(|| format!("failed to reserve a loopback port for the {adapter}"))?;
        let port = listener.local_addr()?.port();
        // Mint the credential where the listener lives, after planning and
        // any handoff to the hub. It never enters a preview or a BridgePlan.
        let (router, token) = crate::bridge::server::router(state, port)?;
        listener
            .set_nonblocking(true)
            .with_context(|| format!("failed to prepare the {adapter}'s listener"))?;

        let (shutdown, stop) = std::sync::mpsc::channel::<()>();
        let (ready, started) = std::sync::mpsc::channel::<Result<(), String>>();

        let thread = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let listener = match tokio::net::TcpListener::from_std(listener) {
                        Ok(listener) => listener,
                        Err(error) => {
                            let _ = ready.send(Err(error.to_string()));
                            return;
                        }
                    };
                    let _ = ready.send(Ok(()));
                    // The sender is held by `Bridge`, so this resolves when
                    // the bridge is dropped - which is when the session ends.
                    let stopped = tokio::task::spawn_blocking(move || {
                        let _ = stop.recv();
                    });
                    let shutdown = async {
                        let _ = stopped.await;
                    };
                    let _ = crate::bridge::serve(listener, router, shutdown).await;
                });
            })
            .with_context(|| format!("failed to start the {adapter} thread"))?;

        match started.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => bail!("the {adapter} could not start: {error}"),
            Err(_) => bail!("the {adapter} did not start within 10 seconds"),
        }

        let bridge = Self {
            port,
            token,
            shutdown: Some(shutdown),
            thread: Some(thread),
        };
        bridge.wait_until_ready(adapter)?;
        Ok(bridge)
    }

    pub(super) fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn wait_until_ready(&self, adapter: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let address = SocketAddr::from(([127, 0, 0, 1], self.port));
        while Instant::now() < deadline {
            if health_check(address) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(50));
        }
        bail!(
            "the {adapter} did not become ready on 127.0.0.1:{} within 10 seconds",
            self.port
        )
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Dropping the sender wakes the shutdown future; the join is bounded
        // by the fact that the server stops accepting immediately, and a
        // wedged runtime must not hold up the user's shell.
        self.shutdown.take();
        if let Some(thread) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !thread.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

/// The Codex model slugs the bridge will only serve, or `None` when it holds
/// no opinion — which is always, now.
///
/// The bridge keeps no model list at all. It translates whatever slug it is
/// handed and lets chatgpt.com be the party that refuses an unknown one,
/// which is what makes a model reachable on the day Codex ships it rather
/// than on the day alc catches up. A hard-coded list one release behind Codex
/// is the entire reason this code exists, so keeping one here would be a
/// fresh copy of the mistake it was written to remove.
///
/// Kept as a function returning `None` rather than deleted: every caller
/// already treats `None` as "no opinion" and leaves its list alone, and the
/// day a real reason to filter appears, it appears here.
///
/// The catalog now sources from that same party ([`crate::bridge::models`]),
/// so the list alc offers and the endpoint that serves it can no longer
/// disagree about what exists - which removes the last argument for keeping
/// a second opinion here.
pub(crate) fn bridge_codex_models() -> Option<BTreeSet<String>> {
    None
}

/// How to name the bridge, for `alc doctor` and `--dry-run`.
pub(crate) fn bridge_label() -> String {
    "alc native".to_owned()
}

fn health_check(address: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let request = b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(request).is_err() {
        return false;
    }
    let mut response = [0_u8; 128];
    let Ok(read) = stream.read(&mut response) else {
        return false;
    };
    String::from_utf8_lossy(&response[..read]).contains(" 200 ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_catalog::ModelCatalog;

    /// The bridge holds no model list, which is why a model Codex has just
    /// shipped reaches it. Every caller reads `None` as "no opinion" and
    /// offers its own catalog unfiltered, so this one assertion is what keeps
    /// a stale allowlist from creeping back in — the bug this code exists to
    /// remove.
    #[test]
    fn the_bridge_keeps_no_model_list_at_all() {
        assert!(bridge_codex_models().is_none());
    }

    /// `gpt-6-astra` is the model that proved the point: Codex offered it,
    /// the bridge alc used to depend on refused it, and no catalog filtering
    /// should be able to take it away again.
    #[test]
    fn the_catalog_keeps_gpt_6_astra() {
        let mut catalog = ModelCatalog::built_in();
        assert!(catalog.models.iter().any(|model| model.id == "gpt-6-astra"));
        catalog.retain_routable_against(bridge_codex_models());
        assert!(catalog.models.iter().any(|model| model.id == "gpt-6-astra"));
    }

    #[test]
    fn non_claude_bridges_enable_the_responses_api_and_pin_effort() {
        let plan = BridgePlan {
            model: "gpt-5.6-terra".into(),
            effort: Some(ReasoningEffort::High),
            context_window: None,
            options: Vec::new(),
            api: BridgeApi::Responses,
            upstream: None,
        };
        let config = bridge_config(
            PathBuf::from("auth.json"),
            &plan,
            Agent::Claude,
            "codex".to_owned(),
            None,
            crate::bridge::UpstreamKind::Codex,
        );
        assert!(config.responses_api);
        assert_eq!(config.effort, Some(ReasoningEffort::High));

        // Claude Code sends model and effort per request, so pinning either
        // would freeze a control the user can see in the session.
        let claude = BridgePlan {
            api: BridgeApi::Messages,
            effort: Some(ReasoningEffort::High),
            ..plan
        };
        let config = bridge_config(
            PathBuf::from("auth.json"),
            &claude,
            Agent::Claude,
            "codex".to_owned(),
            None,
            crate::bridge::UpstreamKind::Codex,
        );
        assert!(!config.responses_api);
        assert_eq!(config.effort, None);
    }
}
