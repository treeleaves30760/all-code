use std::env;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Result;
use unicode_width::UnicodeWidthStr;

use crate::config::{
    ADD_ANTIGRAVITY, Agent, AuthStyle, Config, ContextChoice, Provider, ProviderKind,
    ReasoningEffort, Store,
};
use crate::dashboard::{out, outln};
use crate::model_catalog::{CodexSource, ModelCatalog};
use crate::{ollama, openai_server};

pub(crate) const INDENT: &str = "  ";
pub(crate) const GUTTER: &str = "  ";
/// Profile names are elided past this so one outlier cannot stretch every column.
const NAME_LIMIT: usize = 24;

/// The report in the interactive viewer, each section as its check ends.
pub fn run_interactive(store: &Store) -> Result<u8> {
    struct Doctor(std::sync::Arc<Store>);
    impl crate::dashboard::report::Controls for Doctor {
        fn loaders(&self) -> Vec<(String, crate::dashboard::report::Loader)> {
            let store = std::sync::Arc::clone(&self.0);
            vec![(
                "Checks".to_owned(),
                std::sync::Arc::new(move || Ok(if run(&store)? { 0 } else { 1 })),
            )]
        }
    }
    crate::dashboard::report::Viewer::new("alc doctor", Doctor(std::sync::Arc::new(store.clone())))
        .run()
}

pub fn run(store: &Store) -> Result<bool> {
    Ok(report(store).is_empty())
}

/// `alc doctor --json`: what the checks found, for a script to read.
///
/// The same checks run and the same issues decide the exit status. Only what
/// is settled enough to promise is in here: a row's wording may change, and a
/// script that needs one can read `problem`. No key or token is in it.
#[derive(serde::Serialize)]
struct Findings {
    schema: &'static str,
    alc: &'static str,
    os: &'static str,
    arch: &'static str,
    config: String,
    ok: bool,
    issues: Vec<Issue>,
    agents: Vec<AgentFinding>,
    profiles: Vec<ProfileFinding>,
}

#[derive(serde::Serialize)]
struct AgentFinding {
    name: &'static str,
    /// The program alc would start; `null` when it is not on PATH.
    path: Option<String>,
    /// The profile it starts on; `null` when there is no such profile, or it
    /// cannot run this agent.
    profile: Option<String>,
}

#[derive(serde::Serialize)]
struct ProfileFinding {
    name: String,
    kind: String,
    enabled: bool,
    key: String,
}

pub fn run_json(store: &Store) -> Result<bool> {
    let issues = {
        // Nobody reads the text, and nobody needs to: a closed channel
        // swallows it.
        let (swallow, _) = std::sync::mpsc::channel();
        let _quiet = crate::dashboard::capture(swallow);
        report(store)
    };
    let findings = findings(store, issues);
    println!("{}", serde_json::to_string_pretty(&findings)?);
    Ok(findings.ok)
}

fn findings(store: &Store, issues: Vec<Issue>) -> Findings {
    Findings {
        schema: "alc.doctor.v1",
        alc: env!("CARGO_PKG_VERSION"),
        os: env::consts::OS,
        arch: env::consts::ARCH,
        config: store.config_path().display().to_string(),
        ok: issues.is_empty(),
        issues,
        agents: Agent::ALL
            .iter()
            .map(|&agent| AgentFinding {
                name: agent.as_str(),
                path: resolve(&binary_for(agent)).map(|path| path.display().to_string()),
                profile: store
                    .config
                    .resolve(agent, None)
                    .ok()
                    .map(|(name, _)| name.to_owned()),
            })
            .collect(),
        profiles: store
            .config
            .providers
            .iter()
            .map(|(name, provider)| ProfileFinding {
                name: name.clone(),
                kind: provider.kind.to_string(),
                enabled: provider.enabled,
                key: key_status(store, name, provider).0,
            })
            .collect(),
    }
}

/// Runs every check, writes the report, and answers with what needs fixing.
fn report(store: &Store) -> Vec<Issue> {
    let theme = Theme::detect();
    let mut issues = Vec::new();
    let installed = installed_agents();
    let codex_bridge_enabled = store
        .config
        .providers
        .values()
        .any(|provider| provider.enabled && provider.kind == ProviderKind::Codex);

    // The slow answers - other programs and local servers, each one a process
    // spawn or a network timeout - are all asked at once, up front, and the
    // report is still written section by section in its usual order: each
    // section waits only for its own answers. Asked one after another they
    // added up to most of a minute on a machine where a spawn is slow.
    std::thread::scope(|scope| {
        let probes = Probes::start(scope, store, codex_bridge_enabled);

        outln!("{}", theme.paint(Tone::Head, "alc doctor"));
        // A front running for a damaged install is its own, perhaps older,
        // code: it says so, leaves out what would describe its own runtime
        // rather than the installed one's, and repairs nothing itself.
        let damaged = crate::runtime::running_for_damaged();
        if let Some((version, _)) = damaged {
            outln!(
                "{}",
                theme.paint(
                    Tone::Warn,
                    &format!(
                        "Running from the install's front (alc {}) because the installed alc \
                         {version} is damaged; hub and background-session rows are left out, \
                         and nothing is repaired here.",
                        env!("CARGO_PKG_VERSION")
                    )
                )
            );
        }
        environment(store, &theme, &mut issues);
        network(&theme, &mut issues);
        binaries(store, &theme, &mut issues, probes.codex_version);
        profiles(store, &theme, &mut issues, &installed);
        defaults(store, &theme);
        if codex_bridge_enabled {
            codex_bridge(store, &theme, &mut issues, probes.codex_login);
        }
        antigravity(store, &theme);
        claude_code_default_model(store, &theme, &mut issues, damaged.is_none());
        if damaged.is_none() {
            background_sessions(store, &theme);
        }
        local_models(store, &theme, &mut issues, probes.ollama, &installed);
        openai_servers(&theme, &mut issues, probes.openai);
        if let Some(report) = probes.remote {
            remote(&theme, &mut issues, report);
        }
        summary(&theme, &issues);
    });

    issues
}

/// An answer being gathered on its own thread.
type Pending<'scope, T> = std::thread::ScopedJoinHandle<'scope, T>;

/// The answer, or the probe's panic carried on to the report, which is what a
/// panic did when the probe ran inline.
fn answer<T>(pending: Pending<'_, T>) -> T {
    pending
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// What one Ollama profile's server said.
struct OllamaAnswer {
    root: String,
    version: Result<String>,
    /// Asked only once the server answered, as it always was.
    facts: Option<ollama::ModelFacts>,
}

/// What one llama.cpp or vLLM profile's server said.
struct OpenAiAnswer {
    root: String,
    key: Option<String>,
    reach: openai_server::Reach,
    /// Asked only once `/v1/models` answered, as it always was.
    messages: Option<bool>,
}

/// Everything slow doctor asks, started together.
struct Probes<'scope> {
    /// Where Codex resolved, and the version it printed.
    codex_version: Pending<'scope, Option<(PathBuf, Option<String>)>>,
    /// `codex login status` for each login an enabled Codex profile signs
    /// with.
    codex_login: Vec<(CodexLoginCheck, Pending<'scope, Option<bool>>)>,
    ollama: Vec<(
        &'scope str,
        &'scope Provider,
        Pending<'scope, Option<OllamaAnswer>>,
    )>,
    openai: Vec<(
        &'scope str,
        &'scope Provider,
        Pending<'scope, Option<OpenAiAnswer>>,
    )>,
    /// Not asked from a front running for a damaged install: it would
    /// describe the front's runtime, not the installed one's.
    remote: Option<Pending<'scope, crate::remote::RemoteReport>>,
}

impl<'scope> Probes<'scope> {
    fn start<'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        store: &'scope Store,
        codex_bridge_enabled: bool,
    ) -> Self {
        let codex_version = scope.spawn(|| {
            let path = resolve(&binary_for(Agent::Codex))?;
            let version = codex_version(&path);
            Some((path, version))
        });
        let codex_login = if codex_bridge_enabled {
            codex_logins(&store.config, shell_codex_home().as_deref())
                .into_iter()
                .map(|login| {
                    let home = login.home.clone();
                    let pending = scope.spawn(move || codex_login_status(home.as_deref()));
                    (login, pending)
                })
                .collect()
        } else {
            Vec::new()
        };
        let ollama = store
            .config
            .providers
            .iter()
            .filter(|(_, provider)| provider.enabled && provider.kind == ProviderKind::Ollama)
            .map(|(name, provider)| {
                let pending = scope.spawn(move || {
                    let root = ollama::api_root(provider)?;
                    let version = ollama::server_version(&root);
                    let facts = version
                        .is_ok()
                        .then(|| ollama::model_facts(&root, &provider.model))
                        .flatten();
                    Some(OllamaAnswer {
                        root,
                        version,
                        facts,
                    })
                });
                (name.as_str(), provider, pending)
            })
            .collect();
        let openai = store
            .config
            .providers
            .iter()
            .filter(|(_, provider)| {
                provider.enabled
                    && matches!(provider.kind, ProviderKind::Llamacpp | ProviderKind::Vllm)
            })
            .map(|(name, provider)| {
                let pending = scope.spawn(move || {
                    let root = openai_server::root(provider)?;
                    let key = store.credentials.key_for(name, provider);
                    let reach = openai_server::inspect(provider, key.as_deref(), &provider.model);
                    let messages = matches!(reach, openai_server::Reach::Answered(_))
                        .then(|| openai_server::serves_messages(provider, key.as_deref()))
                        .flatten();
                    Some(OpenAiAnswer {
                        root,
                        key,
                        reach,
                        messages,
                    })
                });
                (name.as_str(), provider, pending)
            })
            .collect();
        let remote = crate::runtime::running_for_damaged()
            .is_none()
            .then(|| scope.spawn(|| crate::remote::report(store)));
        Self {
            codex_version,
            codex_login,
            ollama,
            openai,
            remote,
        }
    }
}

fn environment(store: &Store, theme: &Theme, issues: &mut Vec<Issue>) {
    heading(theme, "Environment");
    let validation = match store.config.validate() {
        Ok(()) => format!("{} ok", theme.mark(Status::Good)),
        Err(error) => {
            let error = error.to_string();
            let line = format!(
                "{} {}",
                theme.mark(Status::Bad),
                theme.paint(Tone::Bad, &error)
            );
            issues.push(Issue::new("config", error, None));
            line
        }
    };
    pairs(&[
        ("Config", store.config_path().display().to_string()),
        (
            "Credentials",
            store.credentials_path().display().to_string(),
        ),
        ("Validation", validation),
    ]);
}

fn network(theme: &Theme, issues: &mut Vec<Issue>) {
    heading(theme, "Network");
    let rows: Vec<_> = crate::network::report()
        .into_iter()
        .map(|(label, result)| {
            let text = result.unwrap_or_else(|error| {
                let problem = format!("{error:#}");
                issues.push(Issue::new(label, problem.clone(), None));
                format!(
                    "{} {}",
                    theme.mark(Status::Bad),
                    theme.paint(Tone::Bad, &problem)
                )
            });
            (label, text)
        })
        .collect();
    pairs(&rows);
}

fn binaries(
    store: &Store,
    theme: &Theme,
    issues: &mut Vec<Issue>,
    codex: Pending<'_, Option<(PathBuf, Option<String>)>>,
) {
    heading(theme, "Agent binaries");
    let mut rows = Vec::new();
    let mut codex = Some(codex);

    for agent in Agent::ALL {
        let binary = binary_for(agent);
        match resolve(&binary) {
            Some(path) => {
                // Codex alone carries its version here. alc does not route
                // through it, but its release is what used to decide the
                // model list, and not printing it anywhere is the single
                // reason a picker silently missing GPT-6 took a day to
                // diagnose. `doctor` can afford the spawn; a launch cannot.
                // The spawn was started with the report; its answer is used
                // only when it asked the same binary this row names.
                if agent == Agent::Codex {
                    let version = match codex.take().map(answer) {
                        Some(Some((probed, version))) if probed == path => version,
                        _ => codex_version(&path),
                    };
                    rows.push(codex_row(theme, &path, version.as_deref()));
                    continue;
                }
                // Read from its npm package, without a spawn. Only a version
                // too old for what alc relies on changes the row.
                if agent == Agent::Qwen {
                    let version = crate::agents::qwen::installed_version(&path);
                    rows.push(qwen_row(theme, &path, version.as_deref()));
                    continue;
                }
                // Asked what it runs as only when its npm package is older
                // than alc needs, so a current install costs one file read.
                if agent == Agent::Copilot {
                    let old = crate::agents::copilot::too_old(&path, None);
                    rows.push(copilot_row(theme, &path, old.as_deref()));
                    continue;
                }
                rows.push(Row::new(Status::Good, agent, path.display().to_string()));
            }
            None => {
                let name = binary.to_string_lossy().into_owned();
                // An agent nobody has pointed a default at yet is just not
                // installed; only an explicit default's missing binary is
                // something the user actually needs to fix.
                if store.config.defaults.is_explicit(agent) {
                    rows.push(Row::new(
                        Status::Bad,
                        agent,
                        theme.paint(Tone::Bad, &format!("not found ({name})")),
                    ));
                    issues.push(Issue::new(
                        agent.to_string(),
                        format!("`{name}` is not on PATH"),
                        Some(format!("install {agent}, then reopen your shell")),
                    ));
                } else {
                    rows.push(Row::new(
                        Status::Warn,
                        agent,
                        theme.paint(Tone::Warn, &format!("not found ({name})")),
                    ));
                }
            }
        }
    }

    // Ordinary commands trust the executable's stamp record (for a day at
    // most); doctor hashes it in full, as every command once did. A
    // mismatch is a failing row with what to do, not an error before the
    // report: this is the routine full check.
    match crate::runtime::verify_running() {
        crate::runtime::Integrity::NotInstalled => {}
        crate::runtime::Integrity::Verified(path) => rows.push(Row::new(
            Status::Good,
            "alc",
            format!(
                "{}{}",
                path.display(),
                theme.paint(Tone::Dim, &format!("{GUTTER}(checksum verified)"))
            ),
        )),
        crate::runtime::Integrity::Failed { problem, fix } => {
            rows.push(Row::new(
                Status::Bad,
                "alc",
                theme.paint(Tone::Bad, &problem),
            ));
            issues.push(Issue::new("alc", problem, Some(fix)));
        }
    }

    // The front on PATH (Windows keeps it a copy of the active generation):
    // missing is a failing row; not yet replaced, or failing to be, is a
    // warning - commands still work, through a second process.
    for note in crate::runtime::front_notes() {
        if note.bad {
            rows.push(Row::new(
                Status::Bad,
                "alc front",
                theme.paint(Tone::Bad, &note.problem),
            ));
            issues.push(Issue::new("alc front", note.problem, Some(note.fix)));
        } else {
            rows.push(Row::new(
                Status::Warn,
                "alc front",
                theme.paint(Tone::Warn, &format!("{}; {}", note.problem, note.fix)),
            ));
        }
    }

    // The bridge is linked into this binary, so there is nothing to find
    // and nothing that can be a different version from alc.
    rows.push(Row::new(
        Status::Good,
        "adapter",
        format!(
            "built in{}",
            theme.paint(
                Tone::Dim,
                &format!("{GUTTER}({})", crate::launch::bridge_label())
            )
        ),
    ));

    marked(theme, &rows);
}

fn profiles(store: &Store, theme: &Theme, issues: &mut Vec<Issue>, installed: &[Agent]) {
    heading(theme, "Provider profiles");
    let mut headers = vec!["PROFILE".to_owned(), "KIND".to_owned(), "KEY".to_owned()];
    headers.extend(Agent::ALL.map(|agent| agent.as_str().to_uppercase()));
    let mut table = Table::new(headers);

    for (name, provider) in &store.config.providers {
        let (key, mut tone) = key_status(store, name, provider);
        if tone == Tone::Bad && store.config.is_idle_starter(name, installed) {
            tone = Tone::Dim;
        }
        if tone == Tone::Bad {
            issues.push(Issue::new(
                name.clone(),
                "API key missing".to_owned(),
                Some(format!("alc config key {name}")),
            ));
        }
        if provider.enabled
            && provider.auth != AuthStyle::Native
            && !store.credentials.api_keys.contains_key(name)
            && !store.config.is_idle_starter(name, installed)
            && let Some(gateway) = provider.shell_gateway(|name| env::var(name).ok())
        {
            let (key, address) = (gateway.key, gateway.address);
            let fix = match provider.kind {
                // Gemini CLI cannot be given the gateway's address.
                ProviderKind::Google => format!("alc config key {name}"),
                _ => provider.adopt(name, &gateway),
            };
            issues.push(Issue::new(
                name.clone(),
                format!("{address} points to another server than this profile, which takes {key}"),
                Some(fix),
            ));
        }
        if provider.enabled
            && provider.kind == ProviderKind::Anthropic
            && installed.contains(&Agent::Claude)
            && store.credentials.key_for(name, provider).is_none()
            && let Some((problem, fix)) =
                provider.login_past_gateway(name, |name| env::var(name).ok())
        {
            issues.push(Issue::new(name.clone(), problem, Some(fix)));
        }

        let mut row = vec![
            Cell::left(
                truncate(name, NAME_LIMIT),
                if provider.enabled {
                    Tone::Plain
                } else {
                    Tone::Dim
                },
            ),
            Cell::left(provider.kind.to_string(), Tone::Dim),
            Cell::left(key, tone),
        ];
        row.extend(Agent::ALL.map(|agent| {
            let status = if provider.supports(agent) {
                Status::Good
            } else {
                Status::Off
            };
            Cell::center(theme.glyph(status), status.tone())
        }));
        table.push(row);
    }

    for line in table.render(theme) {
        outln!("{INDENT}{line}");
    }
}

/// Unusable defaults are already reported by `Config::validate`, so this section
/// only points at which agent is affected instead of counting the problem twice.
fn defaults(store: &Store, theme: &Theme) {
    heading(theme, "Defaults");
    let rows = Agent::ALL.map(|agent| default_row(&store.config, theme, agent));
    marked(theme, &rows);
}

fn default_row(config: &Config, theme: &Theme, agent: Agent) -> Row {
    let name = config.defaults.get(agent);
    match config.providers.get(name) {
        Some(provider) if provider.supports(agent) => match provider.bridge_wire(agent) {
            Some(wire) => Row::new(
                Status::Good,
                agent,
                format!(
                    "{name}{GUTTER}{}",
                    theme.paint(
                        Tone::Dim,
                        &format!("(through alc's bridge, as {})", wire.as_str())
                    )
                ),
            ),
            None => Row::new(Status::Good, agent, name.to_owned()),
        },
        Some(_) => Row::new(
            Status::Bad,
            agent,
            format!(
                "{name}{GUTTER}{}",
                theme.paint(Tone::Bad, "(cannot run this agent)")
            ),
        ),
        // Every config.toml written before the antigravity kind lacks the
        // profile agy falls back to, and the starter configuration has none
        // for Gemini CLI. Neither is a mistake, so it is a warning carrying
        // the command that adds it - unless a profile of the kind under
        // another name already serves the launch, which is what `resolve`
        // does next.
        None if !config.defaults.is_explicit(agent) => match config.resolve(agent, None) {
            Ok((resolved, _)) => Row::new(Status::Good, agent, resolved.to_owned()),
            Err(_) => Row::new(
                Status::Warn,
                agent,
                format!(
                    "{name}{GUTTER}{}",
                    theme.paint(
                        Tone::Warn,
                        &format!("(no such profile; run `alc config upsert {name} --kind {name}`)")
                    )
                ),
            ),
        },
        None => Row::new(
            Status::Bad,
            agent,
            format!(
                "{name}{GUTTER}{}",
                theme.paint(Tone::Bad, "(no such profile)")
            ),
        ),
    }
}

/// Reports a Codex-only model left pinned as Claude Code's own default.
///
/// alc teaches Claude Code's `/model` picker the models the bridge serves, so
/// they can be switched mid-session. Claude Code saves the model it settles
/// on to its user-level `settings.json` as "your default for new sessions",
/// and that file is read by every Claude Code session on the machine -
/// including the ones alc did not start, which have no bridge in front of
/// them. Those ask api.anthropic.com for a GPT model and are told, correctly,
/// that it does not exist.
///
/// Since 1.8.0 alc puts that one key back when a bridged session exits
/// (`agents::claude::DefaultModelGuard`), and a session killed outright -
/// `kill -9`, a crash, a lost power supply - leaves a record of what the
/// user had, which this check completes first and reports as repaired
/// (`agents::claude::recover_stale_defaults`). So anything still found after
/// that is *leftover*: a pin written by an alc older than 1.8.0 or before
/// records existed, a record kept under another `--config-dir`, or a value
/// the user set by hand. The remediation says so, and names the launch that
/// clears it - a pre-launch value that is itself bridge-only is removed
/// rather than re-pinned.
///
/// Reported whether or not a Codex profile is still configured, and that
/// matters more now than it did: the pin is a machine-global side effect
/// that outlives the profile that produced it, and somebody who removed the
/// profile will never run the launch that self-heals.
/// `repair`: finish the records left by killed sessions first; not from a
/// front running for a damaged install, whose code may predate them.
fn claude_code_default_model(store: &Store, theme: &Theme, issues: &mut Vec<Issue>, repair: bool) {
    let repaired = if repair {
        crate::agents::claude::recover_stale_defaults(
            &crate::agents::claude::default_model_records(&store.dir),
        )
    } else {
        Vec::new()
    };
    let rows = repaired_default_model_rows(theme, &repaired);
    let mut heading_shown = false;
    if !rows.is_empty() {
        heading(theme, "Claude Code settings");
        marked(theme, &rows);
        heading_shown = true;
    }

    // Resolved through the profile Claude Code would launch on, so a profile
    // that pins its own config directory is checked there rather than in
    // whatever `~/.claude` the shell points at. An unresolvable default falls
    // back to a profile that pins nothing, which is the environment-only
    // answer this check used before profiles could pin anything.
    let fallback = Provider::for_kind(ProviderKind::Anthropic);
    let provider = store
        .config
        .resolve(Agent::Claude, None)
        .map(|(_, provider)| provider)
        .unwrap_or(&fallback);
    let Some(settings) = crate::agents::claude::user_settings_path(provider) else {
        return;
    };
    let Some(model) = crate::agents::claude::pinned_model(&settings) else {
        return;
    };
    let offered: Vec<String> = ModelCatalog::load(&store.dir)
        .models
        .into_iter()
        .map(|info| info.id)
        .collect();
    if !crate::agents::claude::bridge_only_model(&offered, &model) {
        return;
    }
    if !heading_shown {
        heading(theme, "Claude Code settings");
    }
    marked(
        theme,
        &[Row::new(
            Status::Warn,
            "default model",
            format!(
                "{model}{}",
                theme.paint(
                    Tone::Warn,
                    "  plain `claude` cannot reach this; only `alc --codex claude` can"
                )
            ),
        )],
    );
    issues.push(Issue::new(
        "claude settings",
        format!(
            "{} pins model '{model}', which only the Codex bridge serves",
            settings.display()
        ),
        Some(format!(
            "run `alc --codex claude` once and it clears the line on exit, or remove the \"model\" \
             line from {} yourself; alc passes the model itself",
            settings.display()
        )),
    ));
}

/// One good row per repair the check above just made. Good rather than a
/// warning because there is nothing left for the reader to do; shown at all
/// because alc wrote to a file that is not its own, and says so.
fn repaired_default_model_rows(
    theme: &Theme,
    repaired: &[crate::agents::claude::Recovered],
) -> Vec<Row> {
    repaired
        .iter()
        .map(|repair| {
            Row::new(
                Status::Good,
                "default model",
                format!(
                    "repaired{GUTTER}{}",
                    theme.paint(
                        Tone::Dim,
                        &format!(
                            "{} - a bridged session ended without doing it",
                            repair.describe()
                        )
                    )
                ),
            )
        })
        .collect()
}

/// The bridge Claude Code sessions reach the Codex login through, and whether
/// agent view is switched off. Informational: a bridge that is not running is
/// the normal state between sessions, since the next one starts it.
fn background_sessions(store: &Store, theme: &Theme) {
    heading(theme, "Background sessions");
    let mut rows = crate::bridge_host::status_rows(&store.dir);
    if let Some(reason) = agent_view_switched_off() {
        rows.push((
            "agent view",
            format!("off ({reason}); Claude Code's own setting, not alc's"),
        ));
    }
    pairs(&rows);
}

/// Why Claude Code's agent view is off, when it is.
fn agent_view_switched_off() -> Option<String> {
    if env::var_os("CLAUDE_CODE_DISABLE_AGENT_VIEW").is_some_and(|value| !value.is_empty()) {
        return Some("CLAUDE_CODE_DISABLE_AGENT_VIEW".to_owned());
    }
    let settings = crate::agents::claude::resolve_claude_config_dir(
        None,
        env::var_os("CLAUDE_CONFIG_DIR"),
        crate::launch::home_dir(),
    )?
    .join("settings.json");
    let text = std::fs::read_to_string(&settings).ok()?;
    let document: serde_json::Value = serde_json::from_str(&text).ok()?;
    (document.get("disableAgentView") == Some(&serde_json::Value::Bool(true)))
        .then(|| format!("disableAgentView in {}", settings.display()))
}

fn codex_bridge(
    store: &Store,
    theme: &Theme,
    issues: &mut Vec<Issue>,
    logins: Vec<(CodexLoginCheck, Pending<'_, Option<bool>>)>,
) {
    heading(theme, "Codex bridge");
    outln!(
        "{INDENT}{}",
        theme.paint(
            Tone::Dim,
            "one `codex login` serves every agent except Gemini CLI, Hermes Agent, Grok Build and Junie CLI"
        )
    );
    let catalog = ModelCatalog::load(&store.dir);
    let mut rows = Vec::new();

    for (name, provider) in &store.config.providers {
        if !provider.enabled || provider.kind != ProviderKind::Codex {
            continue;
        }
        let (mut status, model) = match crate::launch::resolve_codex_model(provider) {
            Ok(model) => (Status::Good, model),
            Err(_) => (Status::Warn, "<unresolved>".to_owned()),
        };
        // Resolving says nothing about whether the bridge can serve it. A
        // green tick against a model every launch refuses sends the reader
        // looking for the problem somewhere it is not.
        //
        // Only asked when a model was actually resolved: `<unresolved>` is a
        // placeholder, not a slug, and reporting that the bridge cannot route
        // it would be true of every string that is not a model.
        let unroutable = status != Status::Warn
            && crate::launch::bridge_codex_models()
                .is_some_and(|routable| !routable.contains(&model));
        if unroutable {
            status = Status::Bad;
            // Names a model out of the catalog rather than a slug written
            // down here, so the advice cannot go stale the way the catalog
            // itself once did.
            let suggestion = catalog
                .models
                .first()
                .map_or("gpt-6.1-sol", |entry| entry.id.as_str());
            issues.push(Issue::new(
                name.clone(),
                format!("the bridge cannot route '{model}'"),
                Some(format!("alc config upsert {name} --model {suggestion}")),
            ));
        }
        let effort = crate::launch::resolve_codex_effort(provider)
            .ok()
            .flatten()
            .or_else(|| catalog.find(&model).map(|entry| entry.default_effort))
            .unwrap_or(ReasoningEffort::Medium);
        // The standard window is Codex's own default and goes unsaid; the
        // maximum spends plan limits faster past it, so it is named.
        let context = if provider.context == ContextChoice::Max {
            theme.paint(Tone::Dim, " / max context")
        } else {
            String::new()
        };
        let note = if unroutable {
            theme.paint(Tone::Bad, "  bridge cannot route this")
        } else {
            String::new()
        };
        rows.push(Row::new(
            status,
            name.clone(),
            format!(
                "{model}{}{context}{note}",
                theme.paint(Tone::Dim, &format!(" / {effort}"))
            ),
        ));
    }

    for (login, pending) in logins {
        // A profile's own home is named with the profiles that sign there:
        // the shell's login says nothing about them, and theirs nothing
        // about the rest.
        let place = login.place().map_or_else(String::new, |place| {
            theme.paint(Tone::Dim, &format!("{GUTTER}{place}"))
        });
        match answer(pending) {
            Some(true) => rows.push(Row::new(Status::Good, "login", format!("signed in{place}"))),
            Some(false) => {
                rows.push(Row::new(
                    Status::Bad,
                    "login",
                    format!("{}{place}", theme.paint(Tone::Bad, "signed out or expired")),
                ));
                issues.push(Issue::new(
                    login.subject(),
                    "signed out or expired".to_owned(),
                    Some(login.fix()),
                ));
            }
            None => {
                rows.push(Row::new(
                    Status::Warn,
                    "login",
                    theme.paint(Tone::Warn, "cannot check (Codex binary missing)"),
                ));
                // One program answers for every login: say it once.
                break;
            }
        }
    }
    rows.push(Row::blank(
        "catalog",
        theme.paint(Tone::Dim, &catalog.source),
    ));
    // The models alc had to supply itself. A catalog that is complete only
    // because alc insisted looks identical to one the source agreed with,
    // and telling the two apart is what this whole section could not do when
    // GPT-6 went missing.
    for id in &catalog.unreported {
        rows.push(Row::blank(
            "",
            theme.paint(
                Tone::Dim,
                &format!("{id} restored from the catalog alc ships"),
            ),
        ));
    }
    // The stamp the catalog was written against versus the Codex that is
    // installed now. A disagreement means the list on disk predates the Codex
    // release this machine actually has, which is exactly the window a user
    // upgrading Codex used to fall into.
    //
    // A catalog that has never been synced is excluded rather than warned
    // about, because "written before the installed Codex release" would be a
    // plain falsehood: the bundled fallback was written before every Codex
    // release, it ships inside the binary, and `refreshed_at == 0` is how it
    // says so. Warning there put a yellow row and a remediation on a fresh
    // install whose only fault was not having launched anything yet - and the
    // first launch syncs it without being asked.
    let installed_stamp = CodexSource::detect().cache_stamp();
    let ever_synced = catalog.refreshed_at != 0;
    if ever_synced && installed_stamp.is_some() && installed_stamp != catalog.codex_cache_stamp {
        rows.push(Row::new(
            Status::Warn,
            "catalog",
            theme.paint(Tone::Warn, "written before the installed Codex release"),
        ));
        issues.push(Issue::new(
            "codex catalog",
            "the model catalog predates the installed Codex".to_owned(),
            Some("alc models --refresh".to_owned()),
        ));
    }
    if let Some(reason) = &catalog.fallback_reason {
        rows.push(Row::new(
            Status::Warn,
            "catalog",
            theme.paint(Tone::Warn, reason),
        ));
        issues.push(Issue::new(
            "codex catalog",
            reason.clone(),
            Some("alc models --refresh".to_owned()),
        ));
    }

    marked(theme, &rows);
}

/// The Antigravity CLI: is agy installed, which profile `alc agy` launches,
/// and how the other agents reach it. alc never reads agy's login, so there
/// is no login row: agy says itself whether it is signed in.
///
/// Raises no issue of its own. A missing agy that is an explicit default is
/// already one in the binaries section, and an explicit default naming a
/// profile that is gone is already one from `Config::validate`; counting
/// either again here would double the summary.
fn antigravity(store: &Store, theme: &Theme) {
    heading(theme, "Antigravity");
    outln!(
        "{INDENT}{}",
        theme.paint(
            Tone::Dim,
            "agy owns its Google login; alc never reads it, and other agents reach agy only by running it"
        )
    );
    let binary = binary_for(Agent::Agy);
    let found = resolve(&binary);
    let facts = AgyFacts {
        binary,
        found,
        // Off the disk only: asking agy is a network round trip, and doctor
        // stays fast and writes nothing.
        models: crate::antigravity::source_on_disk(&store.dir),
    };
    marked(theme, &antigravity_rows(&store.config, theme, &facts));
}

/// What the Antigravity section reports on, gathered by the caller so the
/// rows can be built without touching PATH or the network.
struct AgyFacts {
    binary: std::ffi::OsString,
    found: Option<PathBuf>,
    models: String,
}

fn antigravity_rows(config: &Config, theme: &Theme, facts: &AgyFacts) -> Vec<Row> {
    let mut rows = Vec::new();
    let explicit = config.defaults.is_explicit(Agent::Agy);

    match &facts.found {
        Some(path) => rows.push(Row::new(Status::Good, "agy", path.display().to_string())),
        None => {
            // The same rule, and words, as the binaries section.
            let status = if explicit { Status::Bad } else { Status::Warn };
            let name = facts.binary.to_string_lossy();
            rows.push(Row::new(
                status,
                "agy",
                theme.paint(status.tone(), &format!("not found ({name})")),
            ));
        }
    }

    rows.push(match config.resolve(Agent::Agy, None) {
        Ok((name, provider)) => {
            let model = match provider.model.trim() {
                "" => "agy's default model",
                model => model,
            };
            // Shown as the launch sends it: agy has no `ultra`.
            let effort = provider
                .reasoning_effort
                .map(crate::agents::agy::clamp_for_agy)
                .map_or_else(|| "agy's default effort".to_owned(), |e| e.to_string());
            Row::new(
                Status::Good,
                "profile",
                format!(
                    "{name}{GUTTER}{model}{}",
                    theme.paint(Tone::Dim, &format!(" / {effort}"))
                ),
            )
        }
        Err(error) => {
            let status = if explicit { Status::Bad } else { Status::Warn };
            let none_of_the_kind = !config
                .providers
                .values()
                .any(|provider| provider.kind == ProviderKind::Antigravity);
            // The upsert hint only where the name is free: `upsert` on a
            // taken name rewrites that profile for the new kind.
            let taken = config.providers.get("antigravity");
            let detail = match taken {
                None if none_of_the_kind && !explicit => {
                    format!("no antigravity profile; {ADD_ANTIGRAVITY}")
                }
                Some(other) if !explicit && other.kind != ProviderKind::Antigravity => format!(
                    "the profile named 'antigravity' is {}, not the antigravity kind; add one under another name with `alc config upsert <name> --kind antigravity` and make it agy's default with `alc config set-default agy <name>`",
                    other.kind
                ),
                _ => error.to_string(),
            };
            Row::new(status, "profile", theme.paint(status.tone(), &detail))
        }
    });

    rows.push(Row::blank("models", theme.paint(Tone::Dim, &facts.models)));
    rows.push(Row::new(
        Status::Good,
        "others",
        "other agents hand agy tasks through `alc mcp agy` (it runs `agy --print`); `alc claude --with-agy` wires it in".to_owned(),
    ));
    // Said whether or not anyone uses it: the route is alc's, not Google's.
    rows.push(Row::blank(
        "codex",
        theme.paint(
            Tone::Dim,
            "`alc --codex agy` points agy's CLOUD_CODE_URL at alc's bridge; that changes the official client's endpoint, which Antigravity does not sanction",
        ),
    ));
    rows
}

/// The Codex row of the binaries section: where it is and the version it
/// printed. Below [`MINIMUM_VERSION`](crate::agents::codex::MINIMUM_VERSION)
/// the row is a warning naming both versions and the upgrade; a row, not an
/// issue, because launching an older Codex still works as it always did.
/// A version that cannot be read, or does not parse, is reported exactly as
/// before: alc cannot say it is too old.
fn codex_row(theme: &Theme, path: &Path, version: Option<&str>) -> Row {
    let Some(version) = version else {
        return Row::new(Status::Good, Agent::Codex, path.display().to_string());
    };
    if codex_older_than_minimum(version) {
        let minimum = crate::agents::codex::MINIMUM_VERSION;
        return Row::new(
            Status::Warn,
            Agent::Codex,
            format!(
                "{}{}",
                path.display(),
                theme.paint(
                    Tone::Warn,
                    &format!(
                        "{GUTTER}({version}) · alc supports Codex {minimum} or newer · run `codex update`"
                    )
                )
            ),
        );
    }
    Row::new(
        Status::Good,
        Agent::Codex,
        format!(
            "{}{}",
            path.display(),
            theme.paint(Tone::Dim, &format!("{GUTTER}({version})"))
        ),
    )
}

/// The Qwen Code row of the binaries section. A warning when its version is
/// too old for the telemetry protections alc relies on, as the note at
/// launch says: a row, not an issue, because the session itself works. Any
/// other version, or none alc could read, leaves the row as it always was.
fn qwen_row(theme: &Theme, path: &Path, version: Option<&str>) -> Row {
    let old = version
        .and_then(|version| Some((version, crate::agents::qwen::old_version_advice(version)?)));
    let Some((version, advice)) = old else {
        return Row::new(Status::Good, Agent::Qwen, path.display().to_string());
    };
    Row::new(
        Status::Warn,
        Agent::Qwen,
        format!(
            "{}{}",
            path.display(),
            theme.paint(
                Tone::Warn,
                &format!("{GUTTER}({version}) · {advice} · update Qwen Code")
            )
        ),
    )
}

/// The Copilot CLI row of the binaries section. A warning with the version
/// when it is older than the first that uses the provider alc sets: such a
/// Copilot CLI asks for a GitHub login and does not use the profile.
fn copilot_row(theme: &Theme, path: &Path, old: Option<&str>) -> Row {
    let Some(version) = old else {
        return Row::new(Status::Good, Agent::Copilot, path.display().to_string());
    };
    let first = crate::agents::copilot::FIRST_WITH_THE_PROVIDER;
    Row::new(
        Status::Warn,
        Agent::Copilot,
        format!(
            "{}{}",
            path.display(),
            theme.paint(
                Tone::Warn,
                &format!(
                    "{GUTTER}({version}) · alc needs Copilot CLI {first} or newer, an older one does not use the profile · run `copilot update`"
                )
            )
        ),
    )
}

/// Read as semver, a leading `v` tolerated. A pre-release counts as older
/// than its release, as semver orders it (`0.177.3-alpha.1` < `0.177.3`);
/// build metadata does not count. Anything that does not parse is not
/// called old.
fn codex_older_than_minimum(version: &str) -> bool {
    let parse = |text: &str| semver::Version::parse(text.strip_prefix('v').unwrap_or(text)).ok();
    match (parse(version), parse(crate::agents::codex::MINIMUM_VERSION)) {
        (Some(installed), Some(minimum)) => installed.cmp_precedence(&minimum).is_lt(),
        _ => false,
    }
}

/// The installed Codex's own version string, for the one row that reports it.
fn codex_version(binary: &Path) -> Option<String> {
    let output = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // `codex-cli 0.154.0`: the trailing token, so a rename of the product
    // prefix does not cost the version.
    let version = text.split_whitespace().next_back()?.trim();
    (!version.is_empty()).then(|| version.to_owned())
}

/// Claude Code opens every session with a prompt of roughly 25k-40k tokens
/// (system prompt, tool schemas, project context); a smaller window means
/// Ollama silently truncates it before the model ever sees the request.
const MIN_LOCAL_CONTEXT_TOKENS: u64 = 65_536;

/// Every enabled Ollama profile, checked against the running server: is it
/// up, is the model pulled, can the model call tools, and how much context
/// does it really get. All three answers come from local metadata calls that
/// give up after a moment, so a stopped server only costs a warning.
fn local_models(
    store: &Store,
    theme: &Theme,
    issues: &mut Vec<Issue>,
    profiles: Vec<(&str, &Provider, Pending<'_, Option<OllamaAnswer>>)>,
    installed: &[Agent],
) {
    if profiles.is_empty() {
        return;
    }

    heading(theme, "Ollama");
    outln!(
        "{INDENT}{}",
        theme.paint(
            Tone::Dim,
            "coding agents need a model that calls tools and a context window that fits their first prompt"
        )
    );
    let mut rows = Vec::new();
    for (name, provider, pending) in profiles {
        let name = name.to_owned();
        let Some(OllamaAnswer {
            root,
            version,
            facts,
        }) = answer(pending)
        else {
            continue;
        };
        match version {
            Ok(version) => rows.push(Row::new(
                Status::Good,
                name.clone(),
                format!(
                    "{root}{}",
                    theme.paint(Tone::Dim, &format!("  Ollama {version}"))
                ),
            )),
            Err(error) if store.config.is_idle_starter(&name, installed) => {
                rows.push(Row::new(
                    Status::Off,
                    name,
                    theme.paint(
                        Tone::Dim,
                        &format!("no server answering at {root}: {error}"),
                    ),
                ));
                continue;
            }
            Err(error) => {
                rows.push(Row::new(
                    Status::Bad,
                    name.clone(),
                    theme.paint(
                        Tone::Bad,
                        &format!("no server answering at {root}: {error}"),
                    ),
                ));
                issues.push(Issue::new(
                    name.clone(),
                    format!("Ollama is not answering at {root}"),
                    Some("start Ollama, or fix the profile's base_url".to_owned()),
                ));
                continue;
            }
        }

        let model = provider.model.as_str();
        let Some(facts) = facts else {
            rows.push(Row::new(
                Status::Bad,
                model,
                theme.paint(Tone::Bad, "not pulled"),
            ));
            issues.push(Issue::new(
                name.clone(),
                format!("model '{model}' is not pulled"),
                Some(format!("ollama pull {model}")),
            ));
            continue;
        };
        let context = match facts.context_length {
            Some(tokens) => format!("{tokens} tokens of context"),
            None => "unknown context length".to_owned(),
        };
        if !facts.supports_tools() {
            rows.push(Row::new(
                Status::Bad,
                model,
                format!(
                    "{}{}",
                    theme.paint(Tone::Bad, "cannot call tools"),
                    theme.paint(Tone::Dim, &format!("  {context}"))
                ),
            ));
            issues.push(Issue::new(
                name.clone(),
                format!("model '{model}' cannot call tools, which every coding agent relies on"),
                Some("pick a model whose `ollama show` lists the tools capability".to_owned()),
            ));
        } else if facts
            .context_length
            .is_some_and(|tokens| tokens < MIN_LOCAL_CONTEXT_TOKENS)
        {
            rows.push(Row::new(
                Status::Warn,
                model,
                format!(
                    "tools{}",
                    theme.paint(
                        Tone::Warn,
                        &format!(
                            "  {context}, below the {MIN_LOCAL_CONTEXT_TOKENS} Claude Code needs"
                        )
                    )
                ),
            ));
            issues.push(Issue::new(
                name.clone(),
                format!("model '{model}' gets only {context}; Claude Code's first request alone can be 40k"),
                Some(
                    "raise the context length in Ollama's settings (or OLLAMA_CONTEXT_LENGTH)"
                        .to_owned(),
                ),
            ));
        } else {
            rows.push(Row::new(
                Status::Good,
                model,
                format!("tools{}", theme.paint(Tone::Dim, &format!("  {context}"))),
            ));
        }
    }
    marked(theme, &rows);
}

/// Every enabled llama.cpp and vLLM profile, checked against its server: is
/// it up and does it take the key, does it list the model, how much context
/// does one request get, and is there an Anthropic Messages route for Claude
/// Code. The route is asked with an empty body, which the server refuses
/// before any model reads a token, so this costs a shared server nothing.
fn openai_servers(
    theme: &Theme,
    issues: &mut Vec<Issue>,
    profiles: Vec<(&str, &Provider, Pending<'_, Option<OpenAiAnswer>>)>,
) {
    if profiles.is_empty() {
        return;
    }

    heading(theme, "llama.cpp and vLLM");
    outln!(
        "{INDENT}{}",
        theme.paint(
            Tone::Dim,
            "Claude Code needs the server's /v1/messages; the context shown is what one request gets"
        )
    );
    let mut rows = Vec::new();
    for (name, provider, pending) in profiles {
        let name = name.to_owned();
        let Some(OpenAiAnswer {
            root,
            key,
            reach,
            messages,
        }) = answer(pending)
        else {
            continue;
        };
        let model = provider.model.as_str();
        let facts = match reach {
            openai_server::Reach::Answered(facts) => facts,
            openai_server::Reach::Refused(status @ (401 | 403)) => {
                let (problem, fix) = if key.is_some() {
                    (
                        format!("{root} refused this profile's key ({status})"),
                        format!("save the key the server was started with: alc config key {name}"),
                    )
                } else {
                    (
                        format!("{root} wants an API key ({status})"),
                        format!("alc config key {name}"),
                    )
                };
                rows.push(Row::new(
                    Status::Bad,
                    name.clone(),
                    theme.paint(Tone::Bad, &problem),
                ));
                issues.push(Issue::new(name.clone(), problem, Some(fix)));
                continue;
            }
            openai_server::Reach::Refused(status) => {
                let problem = format!("{root}/v1/models answered {status}");
                rows.push(Row::new(
                    Status::Bad,
                    name.clone(),
                    theme.paint(Tone::Bad, &problem),
                ));
                issues.push(Issue::new(
                    name.clone(),
                    problem,
                    Some("check the profile's base_url; it should end in /v1".to_owned()),
                ));
                continue;
            }
            openai_server::Reach::Unreachable(error) => {
                rows.push(Row::new(
                    Status::Bad,
                    name.clone(),
                    theme.paint(
                        Tone::Bad,
                        &format!("no server answering at {root}: {error}"),
                    ),
                ));
                issues.push(Issue::new(
                    name.clone(),
                    format!("nothing is answering at {root}"),
                    Some(
                        "start the server (or its SSH tunnel), or fix the profile's base_url"
                            .to_owned(),
                    ),
                ));
                continue;
            }
        };
        let engine = facts
            .engine
            .as_deref()
            .map(|engine| theme.paint(Tone::Dim, &format!("  {engine}")))
            .unwrap_or_default();
        rows.push(Row::new(
            Status::Good,
            name.clone(),
            format!("{root}{engine}"),
        ));

        let mut status = Status::Good;
        let mut notes = Vec::new();
        if facts.serves(model) {
            notes.push("served".to_owned());
        } else {
            let listed = facts.models.join(", ");
            // One model loaded in llama-server answers under any name, so the
            // mismatch costs nothing but a misleading name; anywhere else the
            // request is a 404.
            let lenient = provider.kind == ProviderKind::Llamacpp && facts.models.len() == 1;
            status = if lenient { Status::Warn } else { Status::Bad };
            notes.push(theme.paint(
                if lenient { Tone::Warn } else { Tone::Bad },
                &format!("not listed; the server serves {listed}"),
            ));
            issues.push(Issue::new(
                name.clone(),
                format!("model '{model}' is not one the server lists ({listed})"),
                facts
                    .models
                    .first()
                    .map(|first| format!("alc config upsert {name} --model {first}")),
            ));
        }
        match facts.context_length {
            Some(tokens) if tokens < MIN_LOCAL_CONTEXT_TOKENS => {
                if status == Status::Good {
                    status = Status::Warn;
                }
                notes.push(theme.paint(
                    Tone::Warn,
                    &format!("{tokens} tokens of context, below the {MIN_LOCAL_CONTEXT_TOKENS} Claude Code needs"),
                ));
                issues.push(Issue::new(
                    name.clone(),
                    format!("one request gets only {tokens} tokens; Claude Code's first request alone can be 40k"),
                    Some(match provider.kind {
                        ProviderKind::Vllm => "start vLLM with a larger --max-model-len".to_owned(),
                        _ => "start llama-server with a larger --ctx-size (it is split across --parallel slots)".to_owned(),
                    }),
                ));
            }
            Some(tokens) => notes.push(format!("{tokens} tokens of context")),
            None => notes.push(theme.paint(Tone::Dim, "unknown context length")),
        }
        match messages {
            Some(true) => notes.push("Anthropic Messages".to_owned()),
            Some(false) => {
                status = Status::Bad;
                notes.push(theme.paint(Tone::Bad, "no /v1/messages"));
                issues.push(Issue::new(
                    name.clone(),
                    format!("{root} has no Anthropic Messages route, which Claude Code needs; the other agents are unaffected"),
                    Some(match provider.kind {
                        ProviderKind::Vllm => "update vLLM".to_owned(),
                        _ => "update llama.cpp".to_owned(),
                    }),
                ));
            }
            None => {}
        }
        rows.push(Row::new(status, model, notes.join("  ")));
    }
    marked(theme, &rows);
}

pub(crate) fn summary(theme: &Theme, issues: &[Issue]) {
    out!("{}", summary_text(theme, issues));
}

/// The same block as a string, for the reports that build one rather than
/// streaming to a terminal. `alc usage` renders through this so the two
/// commands cannot drift apart.
pub(crate) fn summary_text(theme: &Theme, issues: &[Issue]) -> String {
    let mut out = String::from("\n");
    if issues.is_empty() {
        out.push_str(&format!(
            "{} {}\n",
            theme.mark(Status::Good),
            theme.paint(Tone::Good, "ready")
        ));
        return out;
    }

    let count = issues.len();
    let noun = if count == 1 { "issue" } else { "issues" };
    out.push_str(&format!(
        "{} {}\n",
        theme.mark(Status::Bad),
        theme.paint(
            Tone::Bad,
            &format!("needs attention {} {count} {noun}", theme.dash())
        )
    ));

    let subject = issues
        .iter()
        .map(|issue| width(&issue.subject))
        .max()
        .unwrap_or_default();
    // Only the issues that carry a fix line up their arrows; a long fix-less problem
    // would otherwise push that column off to the right.
    let problem = issues
        .iter()
        .filter(|issue| issue.fix.is_some())
        .map(|issue| width(&issue.problem))
        .max()
        .unwrap_or_default();
    for issue in issues {
        let fix = match &issue.fix {
            Some(fix) => format!(
                "{GUTTER}{}{GUTTER}{}",
                theme.arrow(),
                theme.paint(Tone::Dim, fix)
            ),
            None => String::new(),
        };
        let tail = pad(
            &issue.problem,
            if fix.is_empty() { 0 } else { problem },
            Align::Left,
        );
        out.push_str(&format!(
            "{INDENT}{} {}{GUTTER}{tail}{fix}\n",
            theme.bullet(),
            pad(&issue.subject, subject, Align::Left)
        ));
    }
    if let Some(note) = issues
        .iter()
        .filter_map(|issue| issue.fix.as_deref())
        .find_map(crate::config::other_dir_note)
    {
        out.push_str(&format!("\n{INDENT}{}\n", theme.paint(Tone::Dim, &note)));
    }
    out
}

/// Remote control's posture.
///
/// Almost all of this is informational: a user who never turns sharing on
/// should not start failing `alc doctor` because the feature exists. Only a
/// credential another account can read is a real problem.
fn remote(
    theme: &Theme,
    issues: &mut Vec<Issue>,
    report: Pending<'_, crate::remote::RemoteReport>,
) {
    let report = answer(report);
    heading(theme, "Remote control");
    pairs(&report.rows);
    for (subject, problem, fix) in report.issues {
        issues.push(Issue::new(subject, problem, Some(fix)));
    }
}

pub(crate) fn heading(theme: &Theme, title: &str) {
    out!("{}", heading_text(theme, title));
}

/// See [`summary_text`].
pub(crate) fn heading_text(theme: &Theme, title: &str) -> String {
    format!("\n{}\n", theme.paint(Tone::Head, title))
}

/// Prints `label  value` rows with the labels padded to a common width.
fn pairs(rows: &[(&str, String)]) {
    let label = rows
        .iter()
        .map(|(label, _)| width(label))
        .max()
        .unwrap_or_default();
    for (name, value) in rows {
        outln!("{INDENT}{}{GUTTER}{value}", pad(name, label, Align::Left));
    }
}

/// Prints `glyph  name  detail` rows with the names padded to a common width.
pub(crate) fn marked(theme: &Theme, rows: &[Row]) {
    let name = rows
        .iter()
        .map(|row| width(&row.name))
        .max()
        .unwrap_or_default();
    for row in rows {
        let mark = match row.status {
            Some(status) => theme.mark(status),
            None => " ".to_owned(),
        };
        outln!(
            "{INDENT}{mark}{GUTTER}{}{GUTTER}{}",
            pad(&row.name, name, Align::Left),
            row.detail
        );
    }
}

fn key_status(store: &Store, name: &str, provider: &Provider) -> (String, Tone) {
    if provider.shell_key().is_some() {
        ("env".to_owned(), Tone::Good)
    } else if store.credentials.api_keys.contains_key(name) {
        ("saved".to_owned(), Tone::Good)
    } else if matches!(provider.auth, AuthStyle::Native | AuthStyle::None) {
        ("n/a".to_owned(), Tone::Dim)
    } else if provider.kind == ProviderKind::Anthropic {
        ("login/key".to_owned(), Tone::Plain)
    } else {
        ("missing".to_owned(), Tone::Bad)
    }
}

/// A `glyph  name  detail` line; `status` is `None` for rows that only carry information.
pub(crate) struct Row {
    status: Option<Status>,
    name: String,
    detail: String,
}

impl Row {
    pub(crate) fn new(status: Status, name: impl ToString, detail: String) -> Self {
        Self {
            status: Some(status),
            name: name.to_string(),
            detail,
        }
    }

    pub(crate) fn blank(name: impl ToString, detail: String) -> Self {
        Self {
            status: None,
            name: name.to_string(),
            detail,
        }
    }
}

/// One reason `alc doctor` reports failure, with the command that clears it.
#[derive(serde::Serialize)]
pub(crate) struct Issue {
    subject: String,
    problem: String,
    fix: Option<String>,
}

impl Issue {
    pub(crate) fn new(subject: impl Into<String>, problem: String, fix: Option<String>) -> Self {
        Self {
            subject: subject.into(),
            problem,
            fix,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Good,
    Warn,
    Bad,
    Off,
}

impl Status {
    pub(crate) fn tone(self) -> Tone {
        match self {
            Self::Good => Tone::Good,
            Self::Warn => Tone::Warn,
            Self::Bad => Tone::Bad,
            Self::Off => Tone::Dim,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    Head,
    Dim,
    Good,
    Warn,
    Bad,
}

impl Tone {
    fn code(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::Head => Some("1"),
            Self::Dim => Some("90"),
            Self::Good => Some("32"),
            Self::Warn => Some("33"),
            Self::Bad => Some("31"),
        }
    }
}

/// What the stream the report is written to can render.
pub(crate) struct Theme {
    color: bool,
    unicode: bool,
}

impl Theme {
    pub(crate) fn detect() -> Self {
        Self {
            color: color_supported(),
            unicode: unicode_supported(),
        }
    }

    /// A theme with both capabilities pinned, so a test asserts on one
    /// rendering rather than on whatever the machine running it supports.
    #[cfg(test)]
    pub(crate) fn for_test(color: bool, unicode: bool) -> Self {
        Self { color, unicode }
    }

    pub(crate) fn paint(&self, tone: Tone, text: &str) -> String {
        match tone.code() {
            Some(code) if self.color => format!("\x1b[{code}m{text}\x1b[0m"),
            _ => text.to_owned(),
        }
    }

    fn glyph(&self, status: Status) -> &'static str {
        match (status, self.unicode) {
            (Status::Good, true) => "✓",
            (Status::Good, false) => "+",
            (Status::Warn, _) => "!",
            (Status::Bad, true) => "✗",
            (Status::Bad, false) => "x",
            (Status::Off, true) => "·",
            (Status::Off, false) => "-",
        }
    }

    pub(crate) fn mark(&self, status: Status) -> String {
        self.paint(status.tone(), self.glyph(status))
    }

    fn arrow(&self) -> &'static str {
        if self.unicode { "→" } else { "->" }
    }

    fn bullet(&self) -> &'static str {
        if self.unicode { "•" } else { "*" }
    }

    pub(crate) fn unicode(&self) -> bool {
        self.unicode
    }

    pub(crate) fn dash(&self) -> &'static str {
        if self.unicode { "—" } else { "-" }
    }
}

fn color_supported() -> bool {
    if env::var_os("NO_COLOR").is_some() || !io::stdout().is_terminal() {
        return false;
    }
    if env::var("TERM").is_ok_and(|term| term == "dumb") {
        return false;
    }
    #[cfg(windows)]
    {
        crossterm::ansi_support::supports_ansi()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn unicode_supported() -> bool {
    if env::var_os("ALC_ASCII").is_some() {
        return false;
    }
    // Rust routes console writes on Windows through the wide API, so the code page
    // does not decide this; elsewhere the locale does.
    if cfg!(windows) {
        return true;
    }
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
        .is_none_or(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

pub(crate) struct Cell {
    text: String,
    tone: Tone,
    align: Align,
}

impl Cell {
    pub(crate) fn left(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            align: Align::Left,
        }
    }

    pub(crate) fn right(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            align: Align::Right,
        }
    }

    fn center(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            align: Align::Center,
        }
    }
}

/// A whitespace-aligned table whose columns are sized from the widest value in each,
/// so the layout cannot drift as profile names and provider kinds change.
pub(crate) struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    pub(crate) fn new<S: Into<String>>(headers: Vec<S>) -> Self {
        Self {
            headers: headers.into_iter().map(Into::into).collect(),
            rows: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, row: Vec<Cell>) {
        self.rows.push(row);
    }

    fn widths(&self) -> Vec<usize> {
        self.headers
            .iter()
            .enumerate()
            .map(|(column, header)| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(|cell| width(&cell.text))
                    .chain(std::iter::once(width(header)))
                    .max()
                    .unwrap_or_default()
            })
            .collect()
    }

    pub(crate) fn render(&self, theme: &Theme) -> Vec<String> {
        let widths = self.widths();
        let last = self.headers.len().saturating_sub(1);
        let mut lines = Vec::with_capacity(self.rows.len() + 1);

        let header: Vec<String> = self
            .headers
            .iter()
            .enumerate()
            .map(|(column, header)| {
                trim_last(pad(header, widths[column], Align::Left), column, last)
            })
            .collect();
        lines.push(theme.paint(Tone::Dim, &header.join(GUTTER)));

        for row in &self.rows {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(column, cell)| {
                    let text = trim_last(pad(&cell.text, widths[column], cell.align), column, last);
                    theme.paint(cell.tone, &text)
                })
                .collect();
            lines.push(cells.join(GUTTER));
        }
        lines
    }
}

/// Drops the padding of the final column so rows carry no trailing whitespace.
fn trim_last(text: String, column: usize, last: usize) -> String {
    if column == last {
        text.trim_end().to_owned()
    } else {
        text
    }
}

pub(crate) fn width(value: &str) -> usize {
    UnicodeWidthStr::width(value)
}

fn pad(value: &str, to: usize, align: Align) -> String {
    let current = width(value);
    if current >= to {
        return value.to_owned();
    }
    let missing = to - current;
    match align {
        Align::Left => format!("{value}{}", " ".repeat(missing)),
        Align::Right => format!("{}{value}", " ".repeat(missing)),
        Align::Center => {
            let left = missing / 2;
            format!("{}{value}{}", " ".repeat(left), " ".repeat(missing - left))
        }
    }
}

pub(crate) fn binary_for(agent: Agent) -> std::ffi::OsString {
    let override_name = match agent {
        Agent::Claude => "ALC_CLAUDE_BIN",
        Agent::Codex => "ALC_CODEX_BIN",
        Agent::Opencode => "ALC_OPENCODE_BIN",
        Agent::Pi => "ALC_PI_BIN",
        Agent::Copilot => "ALC_COPILOT_BIN",
        Agent::Goose => "ALC_GOOSE_BIN",
        Agent::Qwen => "ALC_QWEN_BIN",
        Agent::Kimi => "ALC_KIMI_BIN",
        Agent::Agy => "ALC_AGY_BIN",
        Agent::Kilo => "ALC_KILO_BIN",
        Agent::Aider => "ALC_AIDER_BIN",
        Agent::Gemini => "ALC_GEMINI_BIN",
        Agent::Crush => "ALC_CRUSH_BIN",
        Agent::Openhands => "ALC_OPENHANDS_BIN",
        Agent::Vibe => "ALC_VIBE_BIN",
        Agent::Cline => "ALC_CLINE_BIN",
        Agent::Hermes => "ALC_HERMES_BIN",
        Agent::Grok => "ALC_GROK_BIN",
        Agent::Junie => "ALC_JUNIE_BIN",
    };
    env::var_os(override_name).unwrap_or_else(|| agent.as_str().into())
}

pub(crate) fn installed_agents() -> Vec<Agent> {
    Agent::ALL
        .into_iter()
        .filter(|agent| resolve(&binary_for(*agent)).is_some())
        .collect()
}

pub(crate) fn resolve(binary: &std::ffi::OsStr) -> Option<PathBuf> {
    let path = PathBuf::from(binary);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file().then_some(path);
    }
    which::which(binary).ok()
}

/// One Codex login that enabled profiles sign with.
#[derive(Debug, PartialEq, Eq)]
struct CodexLoginCheck {
    /// A home a profile keeps for itself (`codex_home`); `None` is the one
    /// this shell would use.
    home: Option<PathBuf>,
    /// The enabled profiles that sign with it, in the config's order.
    profiles: Vec<String>,
}

impl CodexLoginCheck {
    /// The home and its profiles, for the row; nothing for the shell's own.
    fn place(&self) -> Option<String> {
        let home = self.home.as_ref()?;
        let noun = if self.profiles.len() == 1 {
            "profile"
        } else {
            "profiles"
        };
        Some(format!(
            "{} ({noun} {})",
            home.display(),
            self.profiles.join(", ")
        ))
    }

    fn subject(&self) -> String {
        match self.home {
            Some(_) => format!("codex login ({})", self.profiles.join(", ")),
            None => "codex login".to_owned(),
        }
    }

    /// The login that writes this home. A plain `codex login` writes the
    /// shell's, which a profile with a home of its own never reads.
    fn fix(&self) -> String {
        match &self.home {
            Some(home) => format!("codex login, with CODEX_HOME set to {}", home.display()),
            None => "codex login".to_owned(),
        }
    }
}

/// The Codex home a plain `codex` uses in this shell.
fn shell_codex_home() -> Option<PathBuf> {
    env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::launch::home_dir().map(|home| home.join(".codex")))
}

/// The logins to ask about: the shell's own when an enabled Codex profile
/// signs with it, then each home a profile keeps for itself, once.
///
/// Asking only the shell's was wrong both ways for a profile with its own
/// home: signed out there went unseen, and a shell that was never signed in
/// failed the report although no profile used it.
fn codex_logins(config: &Config, shell_home: Option<&Path>) -> Vec<CodexLoginCheck> {
    let mut logins: Vec<CodexLoginCheck> = Vec::new();
    for (name, provider) in &config.providers {
        if !provider.enabled || provider.kind != ProviderKind::Codex {
            continue;
        }
        let home = provider
            .pinned_codex_home()
            .map(PathBuf::from)
            .filter(|home| Some(home.as_path()) != shell_home);
        match logins.iter_mut().find(|login| login.home == home) {
            Some(login) => login.profiles.push(name.clone()),
            None => logins.push(CodexLoginCheck {
                home,
                profiles: vec![name.clone()],
            }),
        }
    }
    // The shell's own first, where the section has always had it.
    logins.sort_by_key(|login| login.home.is_some());
    logins
}

fn codex_login_status(home: Option<&Path>) -> Option<bool> {
    let binary = resolve(&binary_for(Agent::Codex))?;
    let mut command = Command::new(binary);
    command
        .args(["login", "status"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(home) = home {
        command.env("CODEX_HOME", home);
    }
    command.status().ok().map(|status| status.success())
}

pub(crate) fn truncate(value: &str, width: usize) -> String {
    if value.chars().count() <= width {
        value.to_owned()
    } else {
        let mut result: String = value.chars().take(width.saturating_sub(1)).collect();
        result.push('…');
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> Theme {
        Theme {
            color: false,
            unicode: true,
        }
    }

    fn upgraded_config() -> Config {
        let mut config = Config::default();
        config.providers.remove("antigravity");
        config
    }

    fn codex_profile(home: Option<&str>, enabled: bool) -> Provider {
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.codex_home = home.map(str::to_owned);
        provider.enabled = enabled;
        provider
    }

    fn codex_only(profiles: &[(&str, Option<&str>, bool)]) -> Config {
        let mut config = upgraded_config();
        config
            .providers
            .retain(|_, provider| provider.kind != ProviderKind::Codex);
        for (name, home, enabled) in profiles {
            config
                .providers
                .insert((*name).to_owned(), codex_profile(*home, *enabled));
        }
        config
    }

    /// A profile that keeps a Codex home of its own signs there and nowhere
    /// else, so each home is asked about once and named with its profiles.
    #[test]
    fn doctor_asks_about_each_codex_login_a_profile_signs_with() {
        let config = codex_only(&[
            ("codex", None, true),
            ("personal", Some("/logins/personal"), true),
            ("work", Some("/logins/work"), true),
            ("work-fast", Some("/logins/work"), true),
        ]);
        let logins = codex_logins(&config, Some(Path::new("/home/me/.codex")));
        assert_eq!(
            logins,
            [
                CodexLoginCheck {
                    home: None,
                    profiles: vec!["codex".to_owned()],
                },
                CodexLoginCheck {
                    home: Some(PathBuf::from("/logins/personal")),
                    profiles: vec!["personal".to_owned()],
                },
                CodexLoginCheck {
                    home: Some(PathBuf::from("/logins/work")),
                    profiles: vec!["work".to_owned(), "work-fast".to_owned()],
                },
            ]
        );
        assert_eq!(logins[0].place(), None);
        assert_eq!(logins[0].subject(), "codex login");
        assert_eq!(logins[0].fix(), "codex login");
        assert_eq!(
            logins[2].place().as_deref(),
            Some("/logins/work (profiles work, work-fast)")
        );
        assert_eq!(logins[2].subject(), "codex login (work, work-fast)");
        // A plain login would write the shell's home, which they never read.
        assert_eq!(
            logins[2].fix(),
            "codex login, with CODEX_HOME set to /logins/work"
        );
    }

    /// The shell's login is nobody's when every profile has a home of its
    /// own: a shell that was never signed in must not fail the report.
    #[test]
    fn doctor_leaves_out_a_codex_login_no_enabled_profile_uses() {
        let config = codex_only(&[
            ("codex", None, false),
            ("work", Some("/logins/work"), true),
            ("old", Some("/logins/old"), false),
        ]);
        let logins = codex_logins(&config, Some(Path::new("/home/me/.codex")));
        assert_eq!(
            logins,
            [CodexLoginCheck {
                home: Some(PathBuf::from("/logins/work")),
                profiles: vec!["work".to_owned()],
            }]
        );
    }

    /// A home written out in full that is the shell's own is one login, not
    /// two rows about the same folder.
    #[test]
    fn doctor_counts_the_shells_codex_home_once_however_a_profile_names_it() {
        let config = codex_only(&[
            ("codex", None, true),
            ("same", Some("/home/me/.codex"), true),
        ]);
        let logins = codex_logins(&config, Some(Path::new("/home/me/.codex")));
        assert_eq!(
            logins,
            [CodexLoginCheck {
                home: None,
                profiles: vec!["codex".to_owned(), "same".to_owned()],
            }]
        );
    }

    fn facts(found: Option<PathBuf>) -> AgyFacts {
        AgyFacts {
            binary: "agy".into(),
            found,
            models: "bundled".to_owned(),
        }
    }

    fn row<'a>(rows: &'a [Row], name: &str) -> &'a Row {
        rows.iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("no {name} row"))
    }

    /// The repair `alc doctor` makes before it looks for a leftover pin, from
    /// the record exactly as a killed session leaves it: the JSON, and a lock
    /// file beside it that nobody holds.
    #[test]
    fn doctor_completes_a_killed_sessions_record_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("alc");
        let records = crate::agents::claude::default_model_records(&config_dir);
        std::fs::create_dir_all(&records).unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(&settings, r#"{"model": "gpt-6-astra"}"#).unwrap();
        let record = serde_json::json!({
            "settings": settings,
            "previous": "opus[1m]",
            "offered": ["gpt-6-astra"],
        });
        std::fs::write(records.join("00c0ffee00c0ffee.json"), record.to_string()).unwrap();
        std::fs::write(records.join("00c0ffee00c0ffee.lock"), "").unwrap();

        let repaired = crate::agents::claude::recover_stale_defaults(&records);
        let rows = repaired_default_model_rows(&plain(), &repaired);

        assert_eq!(
            crate::agents::claude::pinned_model(&settings).as_deref(),
            Some("opus[1m]")
        );
        let repaired = row(&rows, "default model");
        assert!(repaired.status == Some(Status::Good));
        assert!(repaired.detail.contains("repaired"), "{}", repaired.detail);
        assert!(
            repaired.detail.contains("'opus[1m]'"),
            "{}",
            repaired.detail
        );
        assert!(
            repaired.detail.contains("gpt-6-astra"),
            "{}",
            repaired.detail
        );
        assert!(
            repaired_default_model_rows(&plain(), &[]).is_empty(),
            "nothing repaired, nothing said"
        );
    }

    #[test]
    fn a_copilot_cli_too_old_to_use_the_profile_is_a_warning() {
        let path = Path::new("/bin/copilot");
        let row = copilot_row(&plain(), path, Some("1.0.7"));
        assert!(row.status == Some(Status::Warn));
        assert_eq!(
            row.detail,
            "/bin/copilot  (1.0.7) · alc needs Copilot CLI 1.0.8 or newer, an older one does not use the profile · run `copilot update`"
        );
        let row = copilot_row(&plain(), path, None);
        assert!(row.status == Some(Status::Good));
        assert_eq!(row.detail, "/bin/copilot");
    }

    #[test]
    fn a_qwen_code_too_old_for_the_telemetry_protections_is_a_warning() {
        let path = Path::new("/bin/qwen");
        let row = qwen_row(&plain(), path, Some("0.30.9"));
        assert!(row.status == Some(Status::Warn));
        assert_eq!(
            row.detail,
            "/bin/qwen  (0.30.9) · a folder's `.env` can still say where telemetry you turned on goes, 0.31.0 or newer closes that · update Qwen Code"
        );
        let row = qwen_row(&plain(), path, Some("0.11.0"));
        assert!(row.status == Some(Status::Warn));
        assert_eq!(
            row.detail,
            "/bin/qwen  (0.11.0) · too old to read the telemetry switch alc sets, 0.12.0 or newer does · update Qwen Code"
        );
        // New enough, unreadable or not a version: the row as it always was.
        for fine in [Some("0.31.0"), Some("0.32.0"), Some("dev"), None] {
            let row = qwen_row(&plain(), path, fine);
            assert!(row.status == Some(Status::Good), "{fine:?}");
            assert_eq!(row.detail, "/bin/qwen", "{fine:?}");
        }
    }

    #[test]
    fn a_codex_older_than_the_minimum_is_a_warning_naming_both_versions_and_the_upgrade() {
        let path = Path::new("/bin/codex");
        for older in ["0.177.2", "0.171.0", "0.177.3-alpha.1", "v0.176.9", "0.9.0"] {
            let row = codex_row(&plain(), path, Some(older));
            assert!(row.status == Some(Status::Warn), "{older}");
            assert_eq!(
                row.detail,
                format!(
                    "{}  ({older}) · alc supports Codex {} or newer · run `codex update`",
                    path.display(),
                    crate::agents::codex::MINIMUM_VERSION
                ),
            );
        }
    }

    /// Equal, newer, unreadable or unparsable: the row is what it was before
    /// the minimum existed, byte for byte.
    #[test]
    fn a_codex_at_or_above_the_minimum_or_unreadable_reads_as_it_always_did() {
        let path = Path::new("/bin/codex");
        let minimum = crate::agents::codex::MINIMUM_VERSION;
        for fine in [
            minimum,
            "0.177.3+build.7",
            "v0.177.3",
            "0.177.4",
            "0.178.0",
            "1.0.0",
            "0.178.0-alpha.3",
            // Not semver: alc cannot say it is old, so it does not.
            "0.170",
            "dev",
            "0.170.0.1",
        ] {
            let row = codex_row(&plain(), path, Some(fine));
            assert!(row.status == Some(Status::Good), "{fine}");
            assert_eq!(row.detail, format!("{}  ({fine})", path.display()));
        }
        let unread = codex_row(&plain(), path, None);
        assert!(unread.status == Some(Status::Good));
        assert_eq!(unread.detail, path.display().to_string());
    }

    #[test]
    fn the_minimum_codex_version_is_semver() {
        semver::Version::parse(crate::agents::codex::MINIMUM_VERSION).unwrap();
    }

    #[test]
    fn the_section_reads_no_login_and_points_other_agents_at_agy_itself() {
        let rows = antigravity_rows(&Config::default(), &plain(), &facts(None));
        assert!(
            rows.iter()
                .all(|row| row.name != "login" && row.name != "project")
        );
        assert!(row(&rows, "others").detail.contains("alc mcp agy"));
        assert!(row(&rows, "codex").detail.contains("CLOUD_CODE_URL"));
    }

    #[test]
    fn a_missing_agy_is_a_problem_only_when_agy_is_an_explicit_default() {
        let rows = antigravity_rows(&Config::default(), &plain(), &facts(None));
        let agy = row(&rows, "agy");
        assert!(agy.status == Some(Status::Warn));
        assert_eq!(agy.detail, "not found (agy)");

        let mut config = Config::default();
        config.defaults.set(Agent::Agy, "antigravity");
        let rows = antigravity_rows(&config, &plain(), &facts(None));
        assert!(row(&rows, "agy").status == Some(Status::Bad));

        let found = PathBuf::from("/opt/agy/bin/agy");
        let rows = antigravity_rows(&config, &plain(), &facts(Some(found.clone())));
        let agy = row(&rows, "agy");
        assert!(agy.status == Some(Status::Good));
        assert_eq!(agy.detail, found.display().to_string());
    }

    #[test]
    fn the_antigravity_profile_row_shows_its_model_and_effort() {
        let mut config = Config::default();
        let rows = antigravity_rows(&config, &plain(), &facts(None));
        let profile = row(&rows, "profile");
        assert!(profile.status == Some(Status::Good));
        assert!(profile.detail.contains("antigravity"), "{}", profile.detail);
        assert!(
            profile.detail.contains("claude-opus-5-5-high"),
            "{}",
            profile.detail
        );
        assert!(
            profile.detail.contains("agy's default effort"),
            "{}",
            profile.detail
        );

        config
            .providers
            .get_mut("antigravity")
            .unwrap()
            .reasoning_effort = Some(ReasoningEffort::Xhigh);
        let rows = antigravity_rows(&config, &plain(), &facts(None));
        assert!(row(&rows, "profile").detail.contains("/ xhigh"));
        assert_eq!(row(&rows, "models").detail, "bundled");
    }

    #[test]
    fn a_config_from_before_the_antigravity_kind_is_warned_with_the_command_that_adds_it() {
        let rows = antigravity_rows(&upgraded_config(), &plain(), &facts(None));
        let profile = row(&rows, "profile");
        assert!(profile.status == Some(Status::Warn));
        assert!(
            profile
                .detail
                .contains("run `alc config upsert antigravity --kind antigravity`"),
            "{}",
            profile.detail
        );

        let default = default_row(&upgraded_config(), &plain(), Agent::Agy);
        assert!(default.status == Some(Status::Warn));
        assert!(
            default
                .detail
                .contains("run `alc config upsert antigravity --kind antigravity`"),
            "{}",
            default.detail
        );
    }

    #[test]
    fn a_profile_named_antigravity_of_another_kind_is_not_offered_the_upsert_that_replaces_it() {
        let mut config = upgraded_config();
        config.providers.insert(
            "antigravity".to_owned(),
            Provider::for_kind(ProviderKind::Custom),
        );
        let rows = antigravity_rows(&config, &plain(), &facts(None));
        let profile = row(&rows, "profile");
        assert!(profile.status == Some(Status::Warn));
        assert!(
            !profile.detail.contains("upsert antigravity"),
            "{}",
            profile.detail
        );
        assert!(
            profile
                .detail
                .contains("the profile named 'antigravity' is custom, not the antigravity kind"),
            "{}",
            profile.detail
        );
    }

    #[test]
    fn gemini_without_a_google_profile_is_a_warning_with_the_command() {
        let mut config = Config::default();
        let default = default_row(&config, &plain(), Agent::Gemini);
        assert!(default.status == Some(Status::Warn));
        assert!(
            default
                .detail
                .contains("`alc config upsert google --kind google`"),
            "{}",
            default.detail
        );
        // One of another name already serves the launch.
        config
            .providers
            .insert("work".to_owned(), Provider::for_kind(ProviderKind::Google));
        let default = default_row(&config, &plain(), Agent::Gemini);
        assert!(default.status == Some(Status::Good));
        assert_eq!(default.detail, "work");
    }

    #[test]
    fn an_explicit_default_that_does_not_exist_stays_a_problem() {
        let mut config = upgraded_config();
        config.defaults.set(Agent::Agy, "antigravity");
        let default = default_row(&config, &plain(), Agent::Agy);
        assert!(default.status == Some(Status::Bad));
        assert!(default.detail.contains("(no such profile)"));
        let rows = antigravity_rows(&config, &plain(), &facts(None));
        assert!(row(&rows, "profile").status == Some(Status::Bad));

        let mut config = Config::default();
        config.defaults.set(Agent::Pi, "nowhere");
        assert!(default_row(&config, &plain(), Agent::Pi).status == Some(Status::Bad));
    }

    #[test]
    fn an_antigravity_profile_under_another_name_serves_the_implicit_default() {
        let mut config = upgraded_config();
        config.providers.insert(
            "work-agy".to_owned(),
            Provider::for_kind(ProviderKind::Antigravity),
        );
        let default = default_row(&config, &plain(), Agent::Agy);
        assert!(default.status == Some(Status::Good));
        assert!(default.detail.contains("work-agy"), "{}", default.detail);
        let rows = antigravity_rows(&config, &plain(), &facts(None));
        assert!(row(&rows, "profile").detail.contains("work-agy"));
    }

    #[test]
    fn truncation_keeps_short_values() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abcdefghijk", 5), "abcd…");
    }

    #[test]
    fn padding_fills_to_the_requested_width() {
        assert_eq!(pad("ab", 5, Align::Left), "ab   ");
        assert_eq!(pad("ab", 5, Align::Center), " ab  ");
        assert_eq!(pad("✓", 5, Align::Center), "  ✓  ");
    }

    #[test]
    fn right_aligned_counts_use_unicode_display_columns_and_survive_colour() {
        assert_eq!(width("模型"), 4);
        assert_eq!(width("e\u{301}"), 1);
        assert_eq!(pad("模型", 7, Align::Right), "   模型");
        let build = || {
            let mut table = Table::new(vec!["NAME", "COUNT", "USD"]);
            table.push(vec![
                Cell::left("模型", Tone::Plain),
                Cell::right("1,234,567", Tone::Good),
                Cell::right("0.000000000001", Tone::Plain),
            ]);
            table.push(vec![
                Cell::left("e\u{301}", Tone::Plain),
                Cell::right("7", Tone::Good),
                Cell::right("1", Tone::Plain),
            ]);
            table
        };
        let plain_lines = build().render(&plain());
        let starts = [
            plain_lines[1].rfind("1,234,567").unwrap(),
            plain_lines[2].rfind('7').unwrap(),
        ];
        assert_eq!(
            width(&plain_lines[1][..starts[0]]) + 9,
            width(&plain_lines[2][..starts[1]]) + 1
        );
        let colored = build().render(&Theme {
            color: true,
            unicode: true,
        });
        assert_eq!(
            colored
                .iter()
                .map(|line| strip_ansi(line))
                .collect::<Vec<_>>(),
            plain_lines
        );
        assert!(plain_lines.iter().all(|line| line == line.trim_end()));
    }

    #[test]
    fn padding_never_shrinks_a_wide_value() {
        assert_eq!(pad("abcdef", 3, Align::Left), "abcdef");
    }

    #[test]
    fn columns_take_the_width_of_their_widest_value() {
        let mut table = Table::new(vec!["PROFILE", "KIND"]);
        table.push(vec![
            Cell::left("openrouter", Tone::Plain),
            Cell::left("x", Tone::Plain),
        ]);
        table.push(vec![
            Cell::left("a", Tone::Plain),
            Cell::left("anthropic", Tone::Plain),
        ]);
        assert_eq!(table.widths(), vec![10, 9]);
    }

    #[test]
    fn every_rendered_row_lines_up() {
        let mut table = Table::new(vec!["PROFILE", "KIND", "CLAUDE"]);
        table.push(vec![
            Cell::left("openrouter", Tone::Plain),
            Cell::left("openrouter", Tone::Plain),
            Cell::center("✓", Tone::Good),
        ]);
        table.push(vec![
            Cell::left("vllm", Tone::Plain),
            Cell::left("vllm", Tone::Plain),
            Cell::center("·", Tone::Dim),
        ]);

        let lines = table.render(&plain());
        let column = lines[0].find("KIND").expect("header column");
        for line in &lines[1..] {
            assert_eq!(
                line.char_indices()
                    .nth(column)
                    .map(|(_, character)| character),
                line[column..].chars().next(),
                "row does not start the KIND column at {column}: {line}"
            );
        }
        assert!(lines.iter().all(|line| line == line.trim_end()));
    }

    #[test]
    fn rendered_rows_carry_no_escape_codes_without_colour() {
        let mut table = Table::new(vec!["KEY"]);
        table.push(vec![Cell::left("missing", Tone::Bad)]);
        assert_eq!(table.render(&plain())[1], "missing");
    }

    /// Colour codes are invisible but not zero-width to `str::len`, so padding has to
    /// happen before painting or every coloured column drifts.
    #[test]
    fn colour_does_not_disturb_the_layout() {
        let build = || {
            let mut table = Table::new(vec!["PROFILE", "KEY", "CLAUDE"]);
            table.push(vec![
                Cell::left("openrouter", Tone::Plain),
                Cell::left("missing", Tone::Bad),
                Cell::center("✓", Tone::Good),
            ]);
            table.push(vec![
                Cell::left("vllm", Tone::Plain),
                Cell::left("n/a", Tone::Dim),
                Cell::center("·", Tone::Dim),
            ]);
            table
        };

        let coloured = build().render(&Theme {
            color: true,
            unicode: true,
        });
        assert!(
            coloured.iter().any(|line| line.contains('\x1b')),
            "expected colour codes to be emitted"
        );
        let stripped: Vec<String> = coloured.iter().map(|line| strip_ansi(line)).collect();
        assert_eq!(stripped, build().render(&plain()));
    }

    fn strip_ansi(line: &str) -> String {
        let mut out = String::new();
        let mut characters = line.chars();
        while let Some(character) = characters.next() {
            if character == '\x1b' {
                for escaped in characters.by_ref() {
                    if escaped == 'm' {
                        break;
                    }
                }
            } else {
                out.push(character);
            }
        }
        out
    }

    #[test]
    fn ascii_themes_avoid_multi_byte_glyphs() {
        let ascii = Theme {
            color: false,
            unicode: false,
        };
        for status in [Status::Good, Status::Warn, Status::Bad, Status::Off] {
            assert!(ascii.glyph(status).is_ascii());
        }
        assert!(ascii.arrow().is_ascii() && ascii.bullet().is_ascii() && ascii.dash().is_ascii());
    }

    #[test]
    fn every_glyph_is_one_column_wide() {
        let theme = plain();
        for status in [Status::Good, Status::Warn, Status::Bad, Status::Off] {
            assert_eq!(width(theme.glyph(status)), 1);
        }
    }
}
