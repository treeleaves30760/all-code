//! A launch carried from its spec to a running agent: the bridge, the
//! settings file and the file setup it needs, and the guards that undo them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::LaunchSpec;
use super::bridge::Bridge;
use super::files::{CleanupFiles, process_file_setup};
use super::process::{codex_login_missing, exit_code, resolve_program};
use crate::agents;
use crate::agents::claude_settings;
use crate::config::{Agent, ProviderKind};

/// The side effects a running session owns: Claude Code's own default
/// model, the Codex bridge, and the temporary files written for the agent.
/// All three must outlive the agent process and be undone when it exits, so
/// they travel together.
///
/// Declaration order is drop order, and it is deliberate: the settings
/// restore goes first, because `Bridge::drop` waits up to two seconds for
/// its runtime thread and the user's shell should not come back before
/// their `~/.claude/settings.json` is right again. Remove Pi's temporary
/// provider while the bridge still owns the port used in its name.
pub(crate) struct SessionGuards {
    #[allow(
        dead_code,
        reason = "held for its Drop; it restores the pinned model on exit"
    )]
    claude_default: Option<crate::agents::claude::DefaultModelGuard>,
    cleanup: CleanupFiles,
    #[allow(
        dead_code,
        reason = "held for its Drop; the bridge dies with the session"
    )]
    bridge: Option<Bridge>,
    #[allow(dead_code, reason = "held while the child uses its loopback endpoint")]
    forward: Option<crate::usage::forward::ForwardServer>,
}

impl SessionGuards {
    /// Guards for a launch that has nothing to tear down, so tests can build
    /// a session without a bridge or a temporary file.
    ///
    /// On every platform: the card-push tests in `remote::session` build a
    /// live session under the platform's own shell, ConPTY included.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self {
            claude_default: None,
            cleanup: CleanupFiles::default(),
            bridge: None,
            forward: None,
        }
    }
}

/// A launch resolved down to the point just before spawning.
pub(crate) struct Prepared {
    pub program: PathBuf,
    pub spec: LaunchSpec,
    pub guards: SessionGuards,
}

impl Prepared {
    /// The temporary files this launch wrote that must not outlive it.
    ///
    /// Recorded to disk by the hub before the agent starts, so a hub that is
    /// killed outright does not leave the Kimi builder's plaintext key file
    /// sitting there - `SessionGuards` only runs on a clean exit.
    pub(crate) fn cleanup_paths(&self) -> Vec<String> {
        self.guards
            .cleanup
            .paths
            .iter()
            .map(|path| path.display().to_string())
            .collect()
    }
}

/// Refuses a launch that is supposed to run on the Codex adapter and has no
/// plan to start one.
///
/// Every agent but Codex itself reaches a `ProviderKind::Codex` profile
/// through the adapter, so on that combination the plan is not optional - it
/// is the launch. Without it the agent still carries the model id and the
/// picker the builder put in its arguments, and takes them to whichever
/// vendor it would have used anyway: a Codex model id posted to
/// api.anthropic.com, answered with a 404 that reads like the user's account
/// is at fault. That is not a hypothetical - it is what a shared session did,
/// because the plan was dropped between the client and the hub - and the
/// invariant is checked here, at the point of harm, so the next route that
/// loses it stops rather than mis-launches.
pub(super) fn needs_an_adapter_and_has_one(spec: &LaunchSpec) -> Result<()> {
    let upstream = match spec.provider_kind {
        ProviderKind::Codex if spec.agent != Agent::Codex => "Codex",
        _ => return Ok(()),
    };
    if !spec.is_bridged() {
        bail!(
            "this {} launch runs on the {upstream} adapter, but the launch reached the point of \
             spawning without one; refusing rather than starting {} against a model it cannot \
             reach. This is an alc bug - please report it",
            spec.agent,
            spec.agent
        );
    }
    Ok(())
}

/// Starts the bridge, wires it into `spec`, writes Claude Code's settings
/// document, performs the file setup, and resolves the program path -
/// everything `execute` used to do inline before spawning. Splitting it out
/// lets a caller spawn the child itself (under a pseudo-terminal, say) while
/// keeping the ordering this sequence depends on: `apply_bridge` must run
/// before `process_file_setup`, because the Pi and Kimi builders write files
/// whose contents name the bridge's base URL.
///
/// It is also where the snapshot of Claude Code's own default model is taken
/// and where its settings file is written, and that placement is the point:
/// both spawn paths - `execute` here and `Hub::create` - go through this
/// function and nothing else does, while `--dry-run` returns before reaching
/// it, so a dry run still takes no snapshot, writes no settings file and
/// starts no bridge.
pub(crate) fn prepare(
    mut spec: LaunchSpec,
    config_dir: &Path,
    shared_cwd: Option<&Path>,
) -> Result<Prepared> {
    crate::runtime::require_own_generation()?;
    needs_an_adapter_and_has_one(&spec)?;
    // The hub may have been started days ago in another directory. Its
    // environment must never decide which proxy sees this session's traffic.
    let network = || match shared_cwd {
        Some(cwd) => crate::network::Network::for_session(&spec.env, cwd),
        None => crate::network::Network::current(),
    };
    let network = (spec.is_bridged() || spec.forward.is_some())
        .then(network)
        .transpose()?;

    crate::runtime::claim_namespace(config_dir)?;
    if spec
        .settings_plan
        .as_ref()
        .is_some_and(|plan| plan.document.get("apiKeyHelper").is_some())
    {
        // Planning, including --dry-run, only names the immutable helper. The
        // real spawn path is the first place its executable may be published.
        crate::runtime::materialize_exe(config_dir)?;
    }

    // Every launch, of any agent, bridged or not, finishes what a killed
    // bridged session left undone - here because both spawn paths, the
    // terminal's and the hub's, come through this function. Before the
    // snapshot below, so a session starting after a crash snapshots the
    // repaired value rather than the leftover pin.
    let records = agents::claude::default_model_records(config_dir);
    agents::claude::recover_stale_defaults(&records);

    // Before the agent starts, so what is read is what the user had.
    // `claude_settings_file` is only set for a bridged Claude launch, and the
    // plan's `offered` is the list this session put in Claude Code's picker,
    // the starting model included - which is exactly the set of ids that must
    // not be left behind as a machine-wide default.
    let claude_default = spec
        .claude_settings_file
        .clone()
        .zip(spec.settings_plan.as_ref().map(|plan| plan.offered.clone()))
        .map(|(settings, offered)| {
            agents::claude::DefaultModelGuard::arm(settings, offered, &records)
        });

    let bridge = if let Some(plan) = spec.bridge.clone() {
        let bridge = Bridge::start(
            &plan,
            &spec,
            config_dir,
            network.as_ref().expect("bridge network"),
        )?;
        agents::apply_bridge(&mut spec, &bridge.base_url(), &bridge.token, &plan)?;
        Some(bridge)
    } else {
        None
    };

    let forward = if let Some(plan) = spec.forward.clone() {
        if plan.durable {
            crate::bridge_host::prepare_forward(&mut spec, &plan, config_dir)?;
            None
        } else {
            let ledger = std::sync::Arc::new(crate::usage::ledger::Ledger::new(
                config_dir.join(crate::usage::ledger::LEDGER_FILE),
                spec.agent,
                spec.provider_name.clone(),
                spec.provider_kind,
                None,
            ));
            let server = crate::usage::forward::ForwardServer::start(
                &plan.upstream,
                ledger,
                plan.key_digests.clone(),
                network.as_ref().expect("forwarding network"),
            )
            .context("could not start API observation; retry without --metrics to keep a direct connection")?;
            crate::agents::metrics::apply(&mut spec, &server.base_url(), &plan)?;
            Some(server)
        }
    } else {
        None
    };

    // Claude Code's settings: finished once the bridge's port is known, then
    // written by content and put in the arguments - after the subcommand when
    // there is one, first otherwise.
    if let Some(plan) = spec.settings_plan.clone() {
        let origin = match &plan.route {
            Some(route) => Some(start_route(route, config_dir)?),
            None => None,
        };
        let bytes = claude_settings::finish(&plan, origin.as_deref())?;
        let path = claude_settings::write_settings(config_dir, &bytes)?;
        let at = claude_settings::insertion_point(&plan, &spec.args);
        spec.args.splice(
            at..at,
            [OsString::from("--settings"), path.into_os_string()],
        );
    }

    let program = resolve_program(&spec.program, spec.agent)?;
    if spec.agent == Agent::Pi {
        // Finalize both direct and bridged entries before the cleanup guard
        // captures the exact JSON that it will compare on exit.
        agents::pi::finish_for_binary(&mut spec, &program, shared_cwd);
    }
    // What a hub prints goes to its log, and it starts sessions one at a
    // time. The client has said these before it handed the launch over.
    if shared_cwd.is_none() {
        match spec.agent {
            Agent::Qwen => agents::qwen::finish_for_binary(&spec, &program),
            Agent::Copilot => agents::copilot::finish_for_binary(&program),
            _ => {}
        }
    }
    // Held until the child exits so a failed launch still cleans up.
    let cleanup = process_file_setup(&spec)?;
    if matches!(spec.agent, Agent::Opencode | Agent::Kilo) {
        crate::agents::opencode::finish_for_binary(&mut spec, &program, shared_cwd)?;
    }

    // Last, after everything that can still refuse: a missing `codex login`
    // or an agent that is not on PATH must not count as a launch, or typing
    // `alc claude` five times before fixing it reads as five sessions. Both
    // spawn paths go through this function and `--dry-run` returns long
    // before it, so a dry run still records nothing.
    crate::usage::ledger::Ledger::record_launch(config_dir, &spec);

    Ok(Prepared {
        program,
        spec,
        guards: SessionGuards {
            claude_default,
            cleanup,
            bridge,
            forward,
        },
    })
}

pub fn execute(spec: LaunchSpec, config_dir: &Path) -> Result<u8> {
    let prepared = prepare(spec, config_dir, None)?;
    let Prepared {
        program,
        spec,
        guards,
    } = prepared;

    let mut command = Command::new(&program);
    command
        .args(&spec.args)
        .envs(&spec.env)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for name in &spec.env_remove {
        command.env_remove(name);
    }

    // `spawn` + `wait` rather than `status` so the child has a pid a caller
    // can report, and so the guards below drop after the agent has exited
    // rather than at an unspecified point during it.
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to launch {}", program.display()))?;
    let status = child
        .wait()
        .context("failed to wait for the coding agent")?;
    drop(guards);
    Ok(exit_code(status))
}

/// Records a Codex route and makes sure a bridge is up to
/// serve it, answering the origin the settings document points Claude Code
/// at. A missing login is refused here, in the user's terminal, as it always
/// was - before the route is written or a bridge started.
fn start_route(
    route: &crate::bridge_host::files::RouteRecord,
    config_dir: &Path,
) -> Result<String> {
    if !route.auth_file.is_file() {
        return Err(codex_login_missing(&route.auth_file));
    }
    crate::bridge_host::files::write_route(config_dir, route)?;
    Ok(crate::bridge_host::ensure(config_dir)?.origin())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::empty_spec;
    use crate::launch::{BridgeApi, BridgePlan};

    /// The last line of defence for the bug this check was written after: a
    /// Codex-backed agent must not be spawned with its plan missing, however
    /// it went missing.
    #[test]
    fn a_codex_launch_without_an_adapter_is_refused_at_the_point_of_spawning() {
        let mut spec = empty_spec();
        spec.provider_kind = ProviderKind::Codex;
        spec.agent = Agent::Claude;

        let error = needs_an_adapter_and_has_one(&spec).unwrap_err().to_string();
        assert!(error.contains("Codex adapter"), "{error}");

        spec.bridge = Some(BridgePlan {
            model: "gpt-5.6-terra".to_owned(),
            effort: None,
            context_window: None,
            options: Vec::new(),
            api: BridgeApi::Messages,
            upstream: None,
        });
        assert!(needs_an_adapter_and_has_one(&spec).is_ok());

        // Claude Code runs on a route of the background bridge instead of an
        // in-process adapter; a plan without a route is the same bug again.
        let mut routed = empty_spec();
        routed.provider_kind = ProviderKind::Codex;
        routed.agent = Agent::Claude;
        routed.settings_plan = LaunchSpec::saturated().settings_plan;
        assert!(needs_an_adapter_and_has_one(&routed).is_ok());
        if let Some(plan) = routed.settings_plan.as_mut() {
            plan.route = None;
        }
        assert!(needs_an_adapter_and_has_one(&routed).is_err());

        // `alc codex` on the same profile talks to Codex directly, and a
        // plain provider needs no adapter at all.
        let mut native = empty_spec();
        native.provider_kind = ProviderKind::Codex;
        native.agent = Agent::Codex;
        assert!(needs_an_adapter_and_has_one(&native).is_ok());

        let mut plain = empty_spec();
        plain.provider_kind = ProviderKind::Openrouter;
        plain.agent = Agent::Claude;
        assert!(needs_an_adapter_and_has_one(&plain).is_ok());
    }
}
