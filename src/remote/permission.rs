//! Changing a running session's permission mode, and being honest about
//! whether it worked.
//!
//! Three agents can be told a mode outright, two can only be asked to open
//! their own picker, two can only be cycled relatively, and one has no
//! permission model at all. `caps.rs` says which; this module carries it
//! out and reports what actually happened rather than flattening every case
//! into success.
//!
//! # Reading the mode back
//!
//! There is no interface for asking a terminal program what mode it is in.
//! The probe matches known phrases against the bottom rows of the rendered
//! screen, which is version-fragile by construction: an agent restyling its
//! status line silently stops it working. So the probe is never allowed to
//! *decide* anything - only to label the control and to stop a cycle early.
//! What the page shows alongside is `Confidence`, which says plainly whether
//! alc knows the mode (it passed the flag), read it (the probe matched), or
//! is guessing.
//!
//! # The escalation gate
//!
//! Only operators can use the mode control. A target above the configured
//! ceiling or marked as an escalation by the agent table needs a
//! confirmation typed at a terminal on the host itself: `alc confirm
//! <ticket>`. The ticket lives in the 0700 run directory, which only the
//! machine's owner can write to, and `alc confirm` additionally refuses to
//! run with redirected stdin. This check does not identify a human or
//! constrain raw keystrokes sent through an operator link.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};

use std::ffi::OsString;

use crate::config::Agent;
use crate::launch::LaunchSpec;
use crate::remote::caps::{AgentCaps, Applied, Confidence, SafetyRung, SetMethod, caps};
use crate::remote::session::Session;
use crate::remote::settings::{Secrets, generate_token};

/// How long a minted ticket may go unredeemed.
const TICKET_LIFETIME: Duration = Duration::from_secs(300);

/// How long a redeemed grant stays usable. Short: the point is that a human
/// is at the machine right now, not that they once were.
const GRANT_LIFETIME: Duration = Duration::from_secs(60);

/// How many rows up from the bottom the probe reads. Status lines live at
/// the bottom of every agent that has one.
const PROBE_ROWS: usize = 4;

/// What the page shows for a session's permission mode.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PermState {
    pub rung: Option<SafetyRung>,
    /// The agent's own name for it, shown beside the rung because a shared
    /// label alone misleads - see the note in `caps.rs`. Owned rather than
    /// borrowed because this crosses the hub's control socket.
    pub native: Option<String>,
    pub confidence: Confidence,
}

impl PermState {
    pub(crate) fn unknown() -> Self {
        Self {
            rung: None,
            native: None,
            confidence: Confidence::Assumed,
        }
    }

    /// The state a session starts in when alc passed the flag itself.
    pub(crate) fn launched(caps: &AgentCaps, rung: SafetyRung) -> Self {
        Self {
            rung: Some(rung),
            native: caps.mode(rung).map(|mode| mode.label.to_owned()),
            confidence: Confidence::Launched,
        }
    }
}

/// Matches the agent's own status line against known phrases.
///
/// Returns `None` when nothing matches, which is the common case and is not
/// an error: most agents do not render their mode anywhere.
pub(crate) fn probe(caps: &AgentCaps, screen: &[String]) -> Option<SafetyRung> {
    if caps.probe.is_empty() {
        return None;
    }
    let tail = screen
        .iter()
        .rev()
        .take(PROBE_ROWS)
        .map(|row| row.to_lowercase())
        .collect::<Vec<_>>();
    for (needle, rung) in caps.probe {
        if tail.iter().any(|row| contains_words(row, needle)) {
            return Some(*rung);
        }
    }
    None
}

/// Whether `needle` appears in `row` as whole words: not inside a longer
/// word on either side. OpenCode's needles are `plan` and `build`, and a
/// reply ending "...the explanation" or "rebuild it" near the bottom of the
/// screen is not its status line. That mattered less while a launched mode
/// was out of the probe's reach; now a reading that disagrees with it
/// replaces it (`after_reading`), so a substring hit would move the chip.
fn contains_words(row: &str, needle: &str) -> bool {
    row.match_indices(needle).any(|(at, _)| {
        let before = row[..at].chars().next_back();
        let after = row[at + needle.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// What a reading off the screen does to the state alc holds: the new state,
/// or `None` when it leaves it as it is. `shown_before` says whether the
/// previous look found a mode named on screen.
///
/// What each confidence claims, and so what may replace it:
///
/// - `Launched` says only which mode alc started the agent in. The page shows
///   it as "at launch", never as the current mode: nothing stops a person
///   pressing Shift+Tab or typing `/mode` in their own terminal - under
///   `--mux` that reaches the agent without passing through alc at all - and
///   for most agents there is nothing on screen to read the change off.
/// - `Reported` says the screen names this mode now. It is the only claim
///   about the current mode, so a reading that agrees with `Launched` (or
///   `Assumed`) promotes it.
/// - `Assumed` says alc does not know.
///
/// A reading that disagrees replaces whatever alc held, `Launched` included:
/// the status line naming another mode is evidence the agent has moved.
///
/// No reading is not evidence of a mode - most agents render nothing to read,
/// and a status line that is briefly covered by a picker or a dialog is not
/// a change. But a mode name that WAS on screen and has gone is evidence the
/// state alc reported may have ended: Claude Code names plan, accept edits
/// and bypass on its status line and names nothing at all in its default
/// mode, so cycling back to `ask` looks exactly like this. The chip then
/// keeps the last mode it saw, marked as not known (`Assumed`), rather than
/// go on stating it - and becomes `Reported` again the moment the line is
/// back. It never invents the mode it cannot see.
///
/// This moves only the label: nothing alc gates reads this state (`apply`
/// gates on the rung asked for, never on the current one), so the ceiling and
/// the confirmation flow are exactly as strict whatever it says.
pub(crate) fn after_reading(
    caps: &AgentCaps,
    current: &PermState,
    reading: Option<SafetyRung>,
    shown_before: bool,
) -> Option<PermState> {
    let Some(rung) = reading else {
        if shown_before && current.rung.is_some() && current.confidence != Confidence::Assumed {
            return Some(PermState {
                confidence: Confidence::Assumed,
                ..current.clone()
            });
        }
        return None;
    };
    if current.rung == Some(rung) && current.confidence == Confidence::Reported {
        return None;
    }
    Some(PermState {
        rung: Some(rung),
        native: caps.mode(rung).map(|mode| mode.label.to_owned()),
        confidence: Confidence::Reported,
    })
}

/// Carries out a mode change on a running session.
///
/// The mode control requires confirmation for every target past `ceiling`
/// and for modes marked as escalations, regardless of the current mode.
pub(crate) fn apply(
    session: &Session,
    rung: SafetyRung,
    ceiling: SafetyRung,
    gate: &EscalationGate,
    granted: Option<&str>,
) -> Result<Applied> {
    let caps = caps(session.agent());
    let Some(mode) = caps.mode(rung) else {
        return Ok(Applied::Unsupported {
            reason: format!(
                "{} has no {rung} mode; it offers {}",
                session.agent(),
                describe_rungs(caps)
            ),
        });
    };

    // Gated on the TARGET, never on the direction of travel.
    //
    // A direction check reads more naturally and is wrong: alc's idea of the
    // mode a session is currently in is usually `Assumed` - it sent a slash
    // command and cannot see whether the agent was mid-turn - so "this is
    // not a loosening, it is already there" is a belief, not a fact. A
    // browser that could get alc to believe a session was already loose
    // would then reach that rung for free. Asking about the destination
    // instead needs no belief at all.
    if rung > ceiling || mode.escalation {
        match granted {
            Some(ticket) if gate.redeem(ticket, session.id(), rung)? => {}
            _ => {
                return Ok(Applied::NeedsConfirmation {
                    ticket: gate.mint(session.id(), rung)?,
                    rung,
                });
            }
        }
    }

    match caps.set {
        SetMethod::Unsupported { reason } => Ok(Applied::Unsupported {
            reason: reason.to_owned(),
        }),
        SetMethod::RelaunchOnly => Ok(Applied::NeedsRelaunch {
            rung,
            cli: mode.cli.iter().map(|arg| (*arg).to_owned()).collect(),
        }),
        SetMethod::OpenPicker { command } => {
            session.input_confirmed(command.as_bytes())?;
            session.set_permission(PermState {
                rung: None,
                native: None,
                confidence: Confidence::Assumed,
            });
            Ok(Applied::PickerOpen {
                command: render(command),
            })
        }
        SetMethod::Absolute { template } => {
            let command = template.replace("{}", mode.label);
            session.input_confirmed(command.as_bytes())?;
            session.set_permission(PermState {
                rung: Some(rung),
                native: Some(mode.label.to_owned()),
                // Assumed until the screen says otherwise: alc cannot see
                // whether the agent was mid-turn, in which case the slash
                // command became part of the prompt instead.
                confidence: Confidence::Assumed,
            });
            if settled_on(session, caps, rung) {
                return Ok(Applied::Done { rung });
            }
            Ok(Applied::Sent {
                rung,
                bytes: render(&command),
            })
        }
        SetMethod::Cycle { keys, .. } => {
            // Relative only. One press, then let the probe say where it
            // landed - alc does not spin the cycle hunting for a target,
            // because the order is version-dependent and a wrong guess
            // would walk the session somewhere looser than asked.
            session.input_confirmed(keys.as_bytes())?;
            session.set_permission(PermState {
                rung: None,
                native: None,
                confidence: Confidence::Assumed,
            });
            Ok(Applied::Sent {
                rung,
                bytes: render(keys),
            })
        }
    }
}

/// Waits briefly for the agent to redraw, then asks the screen whether the
/// mode actually changed.
///
/// Bounded and best-effort on purpose. Most agents render nothing to read,
/// and this is only ever the difference between telling the user "sent" and
/// "done" - it never gates the change itself, so a slow redraw costs an
/// honest label rather than a broken session.
fn settled_on(session: &Session, caps: &AgentCaps, rung: SafetyRung) -> bool {
    if caps.probe.is_empty() {
        return false;
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    while std::time::Instant::now() < deadline {
        if session.permission().rung == Some(rung) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn describe_rungs(caps: &AgentCaps) -> String {
    let rungs = caps.rungs();
    if rungs.is_empty() {
        return "none".to_owned();
    }
    rungs
        .iter()
        .map(|rung| rung.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Renders control bytes so the page can show exactly what was sent.
///
/// The page shows this verbatim. alc cannot tell whether an agent was
/// mid-turn when a slash command arrived - in which case it became part of
/// the prompt rather than a command - so the honest thing is to show the
/// keystrokes and let the user see the result in the terminal beside it.
fn render(raw: &str) -> String {
    raw.chars()
        .map(|character| match character {
            '\u{1b}' => "<ESC>".to_owned(),
            '\r' => "<CR>".to_owned(),
            '\t' => "<TAB>".to_owned(),
            other => other.to_string(),
        })
        .collect()
}

/// Adds the launch arguments for `rung` to a spec, and reports what alc can
/// honestly claim about the resulting session.
///
/// Two rules keep this from doing harm:
///
/// * A flag is injected for an agent alc has not verified ONLY when the user
///   asked for a rung by name. Guessing a flag into argv does not produce a
///   tightened session, it produces one that will not start, and silently
///   breaking `alc --share qwen` to improve a label is a bad trade.
/// * If the user's own passthrough already sets the mode, alc leaves it
///   alone entirely - including the claim about what it is.
pub(crate) fn arm_at_launch(spec: &mut LaunchSpec, requested: Option<SafetyRung>) -> PermState {
    let caps = caps(spec.agent);
    // Claude's agent view takes its mode after `agents`. Keep OpenHands'
    // override, Cline's isolated directory and Grok's model before other flags.
    // Only the remaining arguments can contain the user's own mode.
    let at = match (spec.agent, spec.args.as_slice()) {
        (Agent::Claude, [first, ..]) if first == "agents" => 1,
        (Agent::Openhands, [first, ..]) if first == crate::agents::openhands::OVERRIDE => 1,
        (Agent::Cline, [first, _, ..]) if first == crate::agents::cline::DATA_DIR => 2,
        (Agent::Grok, [first, model, ..]) if first == "-m" && model == "alc" => 2,
        _ => 0,
    };
    if user_already_set_the_mode(caps, &spec.args[at..]) {
        return PermState::unknown();
    }
    let rung = match (requested, caps.flags_verified) {
        (Some(rung), _) => rung,
        // A shared session defaults to asking. Goose in particular starts
        // fully autonomous otherwise, which is not what someone opening a
        // link on a phone expects to be looking at.
        (None, true) => SafetyRung::Ask,
        (None, false) => return PermState::unknown(),
    };
    let Some(mode) = caps.mode(rung) else {
        return PermState::unknown();
    };

    for (offset, argument) in mode.cli.iter().enumerate() {
        spec.args.insert(at + offset, OsString::from(*argument));
    }
    if let Some((name, value)) = mode.env {
        spec.env.insert(OsString::from(name), OsString::from(value));
    }
    if let Some((key, value)) = mode.inline_config {
        match spec.agent {
            Agent::Kilo => {
                crate::agents::kilo::set_inline_key(&mut spec.env, key, value);
            }
            _ => {
                crate::agents::opencode::set_inline_key(&mut spec.env, key, value);
            }
        }
    }
    PermState::launched(caps, rung)
}

/// True when the user's own arguments already choose a mode, in which case
/// alc must not add a second, contradictory one.
fn user_already_set_the_mode(caps: &AgentCaps, args: &[OsString]) -> bool {
    match caps.agent {
        Agent::Crush => return crate::agents::crush::has_own_permissions(args),
        Agent::Openhands => return crate::agents::openhands::has_own_permissions(args),
        Agent::Vibe => return crate::agents::vibe::has_own_permissions(args),
        Agent::Cline => return crate::agents::cline::has_own_permissions(args),
        Agent::Hermes => return crate::agents::hermes::has_own_permissions(args),
        Agent::Grok => return crate::agents::grok::has_own_permissions(args),
        _ => {}
    }
    let flags: Vec<&str> = caps
        .modes
        .iter()
        .flat_map(|mode| mode.cli.iter())
        .filter(|argument| argument.starts_with('-'))
        .copied()
        .collect();
    // `opencode run --agent plan` names the agent itself, and alc's
    // `default_agent` would only be overruled by it, not contradict it - but
    // the page should not claim a mode the user replaced.
    let names_an_agent = caps.modes.iter().any(|mode| {
        mode.inline_config
            .is_some_and(|(key, _)| key == "default_agent")
    });
    args.iter().any(|argument| {
        argument.to_str().is_some_and(|text| {
            let flag = text.split('=').next().unwrap_or(text);
            flags.contains(&flag) || (names_an_agent && flag == "--agent")
        })
    })
}

/// Tickets for loosening a session past the configured ceiling.
pub(crate) struct EscalationGate {
    dir: PathBuf,
}

impl EscalationGate {
    /// Lives inside the 0700 run directory, so only the machine's owner can
    /// create or read a ticket in the first place.
    pub(crate) fn new(config_dir: &Path) -> Result<Self> {
        let dir = Secrets::run_dir(config_dir).join("confirm");
        crate::remote::settings::restricted_dir(&dir)?;
        Ok(Self { dir })
    }

    pub(crate) fn mint(&self, session: &str, rung: SafetyRung) -> Result<String> {
        self.sweep();
        let ticket = short_ticket()?;
        // Keep both rung files readable by older alc. The runtime owns this
        // directory and the full, immutable session id includes the agent.
        // Publish the binding first so an older confirm can grant safely.
        let target = self.target_path(&ticket);
        crate::config::atomic_write(&target, session.as_bytes(), true)?;
        if let Err(error) =
            crate::config::atomic_write(&self.request_path(&ticket), rung.as_str().as_bytes(), true)
        {
            let _ = fs::remove_file(target);
            return Err(error);
        }
        Ok(ticket)
    }

    /// What `alc confirm` grants. Refuses a ticket that was never minted or
    /// has expired, so a guessed one does nothing.
    pub(crate) fn grant(&self, ticket: &str) -> Result<(SafetyRung, Option<String>)> {
        validate_ticket(ticket)?;
        let request = self.request_path(ticket);
        let rung: SafetyRung = fs::read_to_string(&request)
            .map_err(|_| anyhow::anyhow!("no pending request matches '{ticket}'"))?
            .trim()
            .parse()?;
        if age(&request)? > TICKET_LIFETIME {
            let _ = fs::remove_file(&request);
            let _ = fs::remove_file(self.target_path(ticket));
            bail!("that request has expired; ask for the change again");
        }
        let session = match fs::read_to_string(self.target_path(ticket)) {
            Ok(id) => Some(id),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        fs::remove_file(request)?;
        crate::config::atomic_write(&self.grant_path(ticket), rung.as_str().as_bytes(), true)?;
        Ok((rung, session))
    }

    /// A failed target check consumes the grant too. No binding means no
    /// authority, including a rung-only grant left over from an older hub.
    pub(crate) fn redeem(&self, ticket: &str, session: &str, rung: SafetyRung) -> Result<bool> {
        if validate_ticket(ticket).is_err() {
            return Ok(false);
        }
        let grant = self.grant_path(ticket);
        if !grant.try_exists()? {
            return Ok(false);
        }
        // Creating the marker is the claim. Exclusive creation has one
        // winner on every platform; a rename does not on Windows, where it
        // moves the file behind an open handle and so succeeds for every
        // caller that opened the binding before the first move. The marker
        // stays until the sweep, so a ticket is claimed at most once.
        let claimed = self.dir.join(format!("{ticket}.claimed"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claimed)
        {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        let target = self.target_path(ticket);
        let valid = age(&grant).is_ok_and(|age| age <= GRANT_LIFETIME)
            && fs::read_to_string(&target).is_ok_and(|id| id == session)
            && fs::read_to_string(&grant).is_ok_and(|recorded| recorded.trim() == rung.as_str());
        // The binding goes first. Without it nothing is left to redeem,
        // even if a concurrent old CLI writes the grant again.
        let _ = fs::remove_file(target);
        let _ = fs::remove_file(&grant);
        let _ = fs::remove_file(self.request_path(ticket));
        Ok(valid)
    }

    /// Removes tickets nobody redeemed, so the directory does not accumulate
    /// a record of every escalation ever asked for.
    fn sweep(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            // A confirmation in the last second still has a full minute.
            if age(&entry.path()).is_ok_and(|age| age > TICKET_LIFETIME + GRANT_LIFETIME) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn request_path(&self, ticket: &str) -> PathBuf {
        self.dir.join(format!("{ticket}.request"))
    }

    fn target_path(&self, ticket: &str) -> PathBuf {
        self.dir.join(format!("{ticket}.target"))
    }

    fn grant_path(&self, ticket: &str) -> PathBuf {
        self.dir.join(format!("{ticket}.granted"))
    }
}

/// Ten characters of the same alphabet a session id uses: short enough to
/// read off a phone and type at a keyboard, long enough not to be guessed
/// inside the five minutes it lives.
fn short_ticket() -> Result<String> {
    Ok(generate_token()?
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(10)
        .collect())
}

/// A ticket becomes a file name, so it is held to an identifier charset
/// rather than trusted.
fn validate_ticket(ticket: &str) -> Result<()> {
    if ticket.len() != 10 || !ticket.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("'{ticket}' is not a confirmation ticket");
    }
    Ok(())
}

fn age(path: &Path) -> Result<Duration> {
    let modified = fs::metadata(path)?.modified()?;
    Ok(SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Agent;
    use crate::remote::caps::caps;

    fn gate() -> (tempfile::TempDir, EscalationGate) {
        let temp = tempfile::tempdir().unwrap();
        let gate = EscalationGate::new(temp.path()).unwrap();
        (temp, gate)
    }

    #[test]
    fn an_expired_request_removes_its_session_binding_too() {
        let (_temp, gate) = gate();
        let ticket = gate.mint("claude-A", SafetyRung::Full).unwrap();
        let request = gate.request_path(&ticket);
        fs::File::options()
            .write(true)
            .open(&request)
            .unwrap()
            .set_modified(SystemTime::now() - TICKET_LIFETIME - Duration::from_secs(5))
            .unwrap();
        assert!(
            gate.grant(&ticket)
                .unwrap_err()
                .to_string()
                .contains("expired")
        );
        assert!(!request.exists());
        assert!(!gate.target_path(&ticket).exists());
        assert!(!gate.grant_path(&ticket).exists());
    }

    #[test]
    fn an_unbound_grant_from_an_old_hub_is_not_authority_for_any_session() {
        let (_temp, gate) = gate();
        fs::write(gate.grant_path("ABCDEFGHIJ"), "full").unwrap();
        assert!(
            !gate
                .redeem("ABCDEFGHIJ", "claude-A", SafetyRung::Full)
                .unwrap()
        );
    }

    #[test]
    fn concurrent_redemptions_have_one_winner() {
        let (_temp, gate) = gate();
        for _ in 0..16 {
            let ticket = gate.mint("claude-A", SafetyRung::Full).unwrap();
            gate.grant(&ticket).unwrap();
            let ready = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                let attempts: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            ready.wait();
                            gate.redeem(&ticket, "claude-A", SafetyRung::Full).unwrap()
                        })
                    })
                    .collect();
                let winners = attempts
                    .into_iter()
                    .map(|attempt| attempt.join().unwrap())
                    .filter(|won| *won)
                    .count();
                assert_eq!(winners, 1);
            });
        }
    }

    #[test]
    fn a_grant_cannot_be_spent_on_a_different_session_at_the_same_rung() {
        let (_temp, gate) = gate();
        let ticket = gate.mint("claude-A", SafetyRung::Full).unwrap();
        gate.grant(&ticket).unwrap();
        assert!(!gate.redeem(&ticket, "claude-B", SafetyRung::Full).unwrap());
        assert!(!gate.redeem(&ticket, "claude-A", SafetyRung::Full).unwrap());
    }

    #[test]
    fn older_confirm_and_older_hub_keep_their_rung_only_files() {
        let (_temp, gate) = gate();
        let ticket = gate.mint("claude-A", SafetyRung::Full).unwrap();
        assert_eq!(
            fs::read_to_string(gate.request_path(&ticket)).unwrap(),
            "full"
        );
        fs::write(gate.grant_path(&ticket), "full").unwrap();
        assert!(gate.redeem(&ticket, "claude-A", SafetyRung::Full).unwrap());

        let old = "ABCDEFGHIJ";
        fs::write(gate.request_path(old), "auto").unwrap();
        assert_eq!(gate.grant(old).unwrap(), (SafetyRung::Auto, None));
        assert_eq!(fs::read_to_string(gate.grant_path(old)).unwrap(), "auto");
    }

    #[test]
    fn a_ticket_is_only_good_once() {
        let (_temp, gate) = gate();
        let ticket = gate.mint("claude-A", SafetyRung::Full).unwrap();
        assert_eq!(
            gate.grant(&ticket).unwrap(),
            (SafetyRung::Full, Some("claude-A".to_owned()))
        );
        assert!(gate.redeem(&ticket, "claude-A", SafetyRung::Full).unwrap());
        assert!(
            !gate.redeem(&ticket, "claude-A", SafetyRung::Full).unwrap(),
            "a redeemed ticket was accepted a second time"
        );
    }

    #[test]
    fn a_grant_for_one_rung_cannot_be_spent_on_a_looser_one() {
        let (_temp, gate) = gate();
        let ticket = gate.mint("claude-A", SafetyRung::Auto).unwrap();
        gate.grant(&ticket).unwrap();
        assert!(!gate.redeem(&ticket, "claude-A", SafetyRung::Full).unwrap());
    }

    #[test]
    fn a_ticket_nobody_minted_is_refused() {
        let (_temp, gate) = gate();
        assert!(gate.grant("ABCDEFGHIJ").is_err());
        assert!(
            !gate
                .redeem("ABCDEFGHIJ", "claude-A", SafetyRung::Full)
                .unwrap()
        );
    }

    #[test]
    fn a_ticket_that_is_not_an_identifier_is_refused_before_it_reaches_the_filesystem() {
        let (_temp, gate) = gate();
        for hostile in ["../../etc/x", "short", "with space", ""] {
            assert!(gate.grant(hostile).is_err(), "{hostile} was accepted");
            assert!(!gate.redeem(hostile, "claude-A", SafetyRung::Full).unwrap());
        }
    }

    #[test]
    fn a_minted_ticket_is_readable_only_by_its_owner() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let (_temp, gate) = gate();
            let ticket = gate.mint("claude-A", SafetyRung::Full).unwrap();
            let mode = fs::metadata(gate.request_path(&ticket))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn the_probe_reads_a_mode_off_the_bottom_of_the_screen() {
        let screen = vec![
            "some earlier output".to_owned(),
            "".to_owned(),
            "  ⏵⏵ accept edits on (shift+tab to cycle)".to_owned(),
        ];
        assert_eq!(
            probe(caps(Agent::Claude), &screen),
            Some(SafetyRung::AutoEdit)
        );
    }

    #[test]
    fn the_probe_ignores_a_phrase_that_has_scrolled_out_of_reach() {
        // Only the bottom rows are a status line; the same words higher up
        // are just something the agent printed.
        let mut screen = vec!["plan mode".to_owned()];
        screen.extend(std::iter::repeat_n(String::new(), PROBE_ROWS + 2));
        assert_eq!(probe(caps(Agent::Claude), &screen), None);
    }

    #[test]
    fn the_probe_matches_whole_words_only() {
        let opencode = caps(Agent::Opencode);
        let reply = vec!["that is the whole explanation; rebuild it".to_owned()];
        assert_eq!(probe(opencode, &reply), None);
        let status = vec!["  Plan  claude-sonnet-4-5  ctrl+p commands".to_owned()];
        assert_eq!(probe(opencode, &status), Some(SafetyRung::Plan));
        let status = vec!["Build · tab to switch".to_owned()];
        assert_eq!(probe(opencode, &status), Some(SafetyRung::Ask));
    }

    #[test]
    fn an_agent_with_no_status_line_never_reports_a_mode() {
        let screen = vec!["goose> auto".to_owned()];
        assert_eq!(probe(caps(Agent::Goose), &screen), None);
    }

    #[test]
    fn a_launched_mode_is_confirmed_or_replaced_only_by_what_the_screen_names() {
        let claude = caps(Agent::Claude);
        let launched = PermState::launched(claude, SafetyRung::Ask);
        // Nothing on screen: the launch mode stands, as the launch mode.
        assert_eq!(after_reading(claude, &launched, None, false), None);
        // Shift+Tab in the user's own terminal: the status line now says
        // accept edits, and the chip follows it.
        let moved = after_reading(claude, &launched, Some(SafetyRung::AutoEdit), false).unwrap();
        assert_eq!(moved.rung, Some(SafetyRung::AutoEdit));
        assert_eq!(moved.native.as_deref(), Some("Accept edits"));
        assert_eq!(moved.confidence, Confidence::Reported);
        // Read again: no change, so nothing is pushed twice.
        assert_eq!(
            after_reading(claude, &moved, Some(SafetyRung::AutoEdit), true),
            None
        );
        // The screen naming the launch mode makes it a reading of now.
        let auto_edit = PermState::launched(claude, SafetyRung::AutoEdit);
        let confirmed =
            after_reading(claude, &auto_edit, Some(SafetyRung::AutoEdit), false).unwrap();
        assert_eq!(confirmed.rung, Some(SafetyRung::AutoEdit));
        assert_eq!(confirmed.confidence, Confidence::Reported);
    }

    /// Claude Code names plan, accept edits and bypass, and nothing at all
    /// in its default mode: a name that disappears may be the agent cycling
    /// back to `ask`. The chip must stop stating the mode it last saw.
    #[test]
    fn a_mode_name_that_leaves_the_screen_is_no_longer_stated() {
        let claude = caps(Agent::Claude);
        let plan = PermState {
            rung: Some(SafetyRung::Plan),
            native: Some("Plan".to_owned()),
            confidence: Confidence::Reported,
        };
        let gone = after_reading(claude, &plan, None, true).unwrap();
        assert_eq!(
            gone.rung,
            Some(SafetyRung::Plan),
            "it does not invent a mode"
        );
        assert_eq!(gone.confidence, Confidence::Assumed);
        // Told once, not on every quiet look after.
        assert_eq!(after_reading(claude, &gone, None, false), None);
        assert_eq!(after_reading(claude, &gone, None, true), None);
        // A dialog that covered the line goes away: read again, stated again.
        let back = after_reading(claude, &gone, Some(SafetyRung::Plan), false).unwrap();
        assert_eq!(back.confidence, Confidence::Reported);
        // The same for a launch mode the screen had confirmed.
        let launched = PermState::launched(claude, SafetyRung::AutoEdit);
        assert_eq!(
            after_reading(claude, &launched, None, true)
                .unwrap()
                .confidence,
            Confidence::Assumed
        );
        // Nothing known, nothing to take back.
        assert_eq!(
            after_reading(claude, &PermState::unknown(), None, true),
            None
        );
    }

    #[test]
    fn an_assumed_mode_becomes_reported_when_the_screen_confirms_it() {
        let claude = caps(Agent::Claude);
        let assumed = PermState {
            rung: Some(SafetyRung::Plan),
            native: Some("Plan".to_owned()),
            confidence: Confidence::Assumed,
        };
        let read = after_reading(claude, &assumed, Some(SafetyRung::Plan), false).unwrap();
        assert_eq!(read.confidence, Confidence::Reported);
        assert_eq!(
            after_reading(claude, &PermState::unknown(), Some(SafetyRung::Full), false)
                .unwrap()
                .rung,
            Some(SafetyRung::Full)
        );
    }

    #[test]
    fn control_bytes_are_rendered_so_the_page_can_show_what_was_sent() {
        assert_eq!(render("\u{1b}[Z"), "<ESC>[Z");
        assert_eq!(render("/mode approve\r"), "/mode approve<CR>");
        assert_eq!(render("\t"), "<TAB>");
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use crate::config::Agent;

    fn launch_spec(agent: Agent) -> LaunchSpec {
        let mut spec = LaunchSpec::for_test();
        spec.agent = agent;
        spec
    }

    #[test]
    fn a_verified_agent_starts_at_ask_with_the_flag_alc_passed() {
        let mut spec = launch_spec(Agent::Claude);
        let state = arm_at_launch(&mut spec, None);

        assert_eq!(state.rung, Some(SafetyRung::Ask));
        assert_eq!(state.confidence, Confidence::Launched);
        assert_eq!(
            spec.args,
            vec![
                OsString::from("--permission-mode"),
                OsString::from("manual")
            ]
        );
    }

    /// Agent view takes `--permission-mode` as the default for the sessions it
    /// dispatches, and only after the subcommand; in front of it the flag is
    /// not agent view's at all.
    #[test]
    fn claude_agents_takes_the_permission_flag_after_the_subcommand() {
        let mut spec = launch_spec(Agent::Claude);
        spec.args = vec![OsString::from("agents")];
        arm_at_launch(&mut spec, None);
        assert_eq!(
            spec.args,
            ["agents", "--permission-mode", "manual"].map(OsString::from)
        );

        let mut spec = launch_spec(Agent::Claude);
        spec.args = vec![OsString::from("-p"), OsString::from("hi")];
        arm_at_launch(&mut spec, None);
        assert_eq!(
            spec.args,
            ["--permission-mode", "manual", "-p", "hi"].map(OsString::from)
        );
    }

    #[test]
    fn a_two_axis_agent_keeps_both_flags_in_order() {
        let mut spec = launch_spec(Agent::Codex);
        arm_at_launch(&mut spec, Some(SafetyRung::Plan));
        assert_eq!(
            spec.args,
            vec![
                OsString::from("-s"),
                OsString::from("read-only"),
                OsString::from("-a"),
                OsString::from("on-request"),
            ]
        );
    }

    #[test]
    fn shared_codex_permission_flags_preserve_a_planned_metrics_endpoint() {
        let mut spec = launch_spec(Agent::Codex);
        spec.provider_name = "fixture".to_owned();
        let original = "model_providers.alc_fixture.base_url=\"https://example.test/v1\"";
        spec.args = ["--config", original].map(OsString::from).to_vec();
        let plan = crate::agents::metrics::ForwardPlan {
            upstream: "https://example.test/v1".to_owned(),
            key_digests: Vec::new(),
            patch: crate::agents::metrics::EndpointPatch::CodexConfig {
                argument: 1,
                original: original.to_owned(),
            },
            durable: false,
            coverage_reason: None,
        };
        arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        crate::agents::metrics::apply(&mut spec, "http://127.0.0.1:24817/capability", &plan)
            .unwrap();
        assert!(spec.args.iter().any(|argument| argument
            == "model_providers.alc_fixture.base_url=\"http://127.0.0.1:24817/capability\""));
        assert!(!spec.args.iter().any(|argument| argument == original));
    }

    #[test]
    fn an_unverified_agent_is_left_alone_unless_the_user_asked() {
        // Guessing `--approval-mode` into argv would break the launch
        // outright if the installed qwen spells it differently.
        let mut spec = launch_spec(Agent::Qwen);
        let state = arm_at_launch(&mut spec, None);
        assert!(spec.args.is_empty());
        assert_eq!(state.confidence, Confidence::Assumed);
        assert_eq!(state.rung, None);

        let mut spec = launch_spec(Agent::Qwen);
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Plan));
        assert_eq!(state.rung, Some(SafetyRung::Plan));
        assert_eq!(
            spec.args,
            vec![OsString::from("--approval-mode"), OsString::from("plan")]
        );
    }

    /// agy's own default already asks and has no flag of its own, so the
    /// shared default adds nothing - yet alc still knows the rung, because
    /// it is the one a bare `agy` starts in.
    #[test]
    fn a_shared_agy_starts_at_ask_with_nothing_added() {
        let mut spec = launch_spec(Agent::Agy);
        let state = arm_at_launch(&mut spec, None);
        assert!(spec.args.is_empty());
        assert_eq!(state.rung, Some(SafetyRung::Ask));
        assert_eq!(state.confidence, Confidence::Launched);

        let mut spec = launch_spec(Agent::Agy);
        arm_at_launch(&mut spec, Some(SafetyRung::Auto));
        assert_eq!(
            spec.args,
            ["--sandbox", "--dangerously-skip-permissions"].map(OsString::from)
        );
    }

    #[test]
    fn an_agent_that_takes_its_mode_from_the_environment_gets_it_there() {
        let mut spec = launch_spec(Agent::Goose);
        arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        assert!(spec.args.is_empty());
        assert_eq!(
            spec.env.get(&OsString::from("GOOSE_MODE")),
            Some(&OsString::from("approve"))
        );
    }

    #[test]
    fn the_users_own_choice_wins_and_alc_claims_nothing() {
        let mut spec = launch_spec(Agent::Claude);
        spec.args = vec![OsString::from("--permission-mode"), OsString::from("plan")];
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Full));

        assert_eq!(spec.args.len(), 2, "alc added a contradictory flag");
        assert_eq!(state.rung, None);
        assert_eq!(state.confidence, Confidence::Assumed);
    }

    #[test]
    fn junie_has_no_tested_permission_modes() {
        let row = caps(Agent::Junie);
        assert!(row.modes.is_empty() && row.probe.is_empty() && !row.set_verified);
        assert!(matches!(row.set, SetMethod::Unsupported { .. }));
        let mut spec = launch_spec(Agent::Junie);
        spec.args = vec!["--agent=mine".into()];
        for requested in [None, Some(SafetyRung::Ask), Some(SafetyRung::Full)] {
            assert_eq!(arm_at_launch(&mut spec, requested), PermState::unknown());
            assert_eq!(spec.args, ["--agent=mine"]);
        }
    }

    #[test]
    fn grok_preserves_native_permissions_and_only_adds_an_explicit_mode() {
        let mut spec = launch_spec(Agent::Grok);
        spec.args = ["-m", "alc", "-p", "hi"].map(OsString::from).into();
        assert_eq!(arm_at_launch(&mut spec, None), PermState::unknown());
        assert_eq!(spec.args, ["-m", "alc", "-p", "hi"]);
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        assert_eq!(state.rung, Some(SafetyRung::Ask));
        assert_eq!(
            spec.args,
            ["-m", "alc", "--permission-mode", "default", "-p", "hi"]
        );
        for flag in [
            "--permission-mode=dontAsk",
            "--always-approve",
            "--yolo",
            "--no-plan",
        ] {
            spec.args = ["-m", "alc", flag].map(OsString::from).into();
            assert_eq!(
                arm_at_launch(&mut spec, Some(SafetyRung::Full)),
                PermState::unknown()
            );
            assert_eq!(spec.args, ["-m", "alc", flag]);
        }
    }

    #[test]
    fn hermes_puts_yolo_first_and_respects_the_users_own_choice() {
        let mut spec = launch_spec(Agent::Hermes);
        spec.args = ["chat", "-q", "--yolo"].map(OsString::from).into();
        let original = spec.args.clone();
        assert_eq!(arm_at_launch(&mut spec, None), PermState::unknown());
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        assert_eq!(state.rung, Some(SafetyRung::Ask));
        assert_eq!(spec.args, original);
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Full));
        assert_eq!(state.rung, Some(SafetyRung::Full));
        assert_eq!(spec.args, ["--yolo", "chat", "-q", "--yolo"]);
        assert_eq!(
            arm_at_launch(&mut spec, Some(SafetyRung::Ask)),
            PermState::unknown()
        );
        assert_eq!(spec.args, ["--yolo", "chat", "-q", "--yolo"]);
    }

    #[test]
    fn cline_inserts_an_explicit_policy_after_the_data_directory() {
        let mut spec = launch_spec(Agent::Cline);
        spec.args = ["--data-dir", "dir", "-s", "--plan", "task"]
            .map(OsString::from)
            .into();
        let original = spec.args.clone();
        assert_eq!(arm_at_launch(&mut spec, None), PermState::unknown());
        assert_eq!(spec.args, original);
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        assert_eq!(state.rung, Some(SafetyRung::Ask));
        assert_eq!(state.confidence, Confidence::Launched);
        assert_eq!(
            spec.args,
            [
                "--data-dir",
                "dir",
                "--auto-approve",
                "false",
                "-s",
                "--plan",
                "task"
            ]
        );
    }

    #[test]
    fn cline_respects_native_permissions_without_claiming_a_mode() {
        for args in [
            &["-p"][..],
            &["--plan"],
            &["--act"],
            &["-y"],
            &["--yolo"],
            &["--auto-approve", "false"],
            &["--auto-approve=true"],
            &["-ipy"],
        ] {
            let mut spec = launch_spec(Agent::Cline);
            spec.args = ["--data-dir", "dir"].map(OsString::from).into();
            spec.args.extend(args.iter().map(OsString::from));
            let original = spec.args.clone();
            assert_eq!(
                arm_at_launch(&mut spec, Some(SafetyRung::Ask)),
                PermState::unknown()
            );
            assert_eq!(spec.args, original);
        }
    }

    #[test]
    fn vibe_preserves_agent_and_approval_choices_without_claiming_a_mode() {
        for args in [
            &["--agent", "custom"][..],
            &["--agent=accept-edits"],
            &["--approval-policy", "smart-approve"],
            &["--approval-policy=ask"],
            &["--auto-approve"],
            &["--smart-approve"],
        ] {
            let mut spec = launch_spec(Agent::Vibe);
            spec.args = args.iter().map(OsString::from).collect();
            let state = arm_at_launch(&mut spec, Some(SafetyRung::Ask));
            assert_eq!(state, PermState::unknown());
            assert_eq!(spec.args, args);
        }
    }

    #[test]
    fn vibe_only_adds_an_explicit_policy_and_skips_other_options_values() {
        let mut spec = launch_spec(Agent::Vibe);
        spec.args = ["--model", "--agent", "--prompt=--auto-approve"]
            .map(OsString::from)
            .into();
        assert_eq!(arm_at_launch(&mut spec, None), PermState::unknown());
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Auto));
        assert_eq!(state.rung, Some(SafetyRung::Auto));
        assert_eq!(
            spec.args,
            [
                "--approval-policy",
                "smart-approve",
                "--model",
                "--agent",
                "--prompt=--auto-approve"
            ]
        );
    }

    #[test]
    fn openhands_respects_user_approval_flags_and_headless_mode() {
        for flag in [
            "--always-approve",
            "--yolo",
            "--llm-approve",
            "--headless",
            "--al",
            "--yo",
            "--ll",
            "--head",
        ] {
            let mut spec = launch_spec(Agent::Openhands);
            spec.args = ["--override-with-envs", flag, "-t", "task"]
                .map(OsString::from)
                .into();
            for requested in [SafetyRung::Ask, SafetyRung::Auto] {
                let state = arm_at_launch(&mut spec, Some(requested));
                assert_eq!(state.rung, None, "{flag}");
                assert_eq!(spec.args, ["--override-with-envs", flag, "-t", "task"]);
            }
        }
    }

    #[test]
    fn openhands_only_adds_an_explicit_approval_flag_after_the_override() {
        let mut spec = launch_spec(Agent::Openhands);
        spec.args.push("--override-with-envs".into());
        assert_eq!(arm_at_launch(&mut spec, None).rung, None);
        let ask = arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        assert_eq!(ask.rung, Some(SafetyRung::Ask));
        assert_eq!(ask.confidence, Confidence::Launched);
        assert_eq!(spec.args, ["--override-with-envs"]);
        for (rung, flag) in [
            (SafetyRung::Auto, "--llm-approve"),
            (SafetyRung::Full, "--always-approve"),
        ] {
            spec.args = ["--override-with-envs", "-t", "acp"]
                .map(OsString::from)
                .into();
            let state = arm_at_launch(&mut spec, Some(rung));
            assert_eq!(state.rung, Some(rung));
            assert_eq!(spec.args, ["--override-with-envs", flag, "-t", "acp"]);
        }
    }

    #[test]
    fn crush_respects_short_yolo_and_never_claims_run_will_ask() {
        for arg in [
            "-y",
            "-yy",
            "-dy",
            "--yolo",
            "--sysadmin",
            "--normal",
            "run",
        ] {
            let mut spec = launch_spec(Agent::Crush);
            spec.args.push(arg.into());
            let state = arm_at_launch(&mut spec, Some(SafetyRung::Ask));
            assert_eq!(spec.args, [arg]);
            assert_eq!(state.rung, None);
        }
        let mut spec = launch_spec(Agent::Crush);
        arm_at_launch(&mut spec, None);
        assert!(spec.args.is_empty());
        arm_at_launch(&mut spec, Some(SafetyRung::Ask));
        assert_eq!(spec.args, ["--normal"]);
    }

    #[test]
    fn pi_is_left_completely_untouched() {
        let mut spec = launch_spec(Agent::Pi);
        let state = arm_at_launch(&mut spec, Some(SafetyRung::Plan));
        assert!(spec.args.is_empty());
        assert!(spec.env.is_empty());
        assert_eq!(state.rung, None);
    }
}

#[cfg(test)]
mod gate_direction_tests {
    use super::*;
    use crate::config::Agent;

    /// The rungs a browser may reach on its own, given a ceiling. Mirrors
    /// what `apply` decides, without needing a live session to ask.
    fn needs_ticket(agent: Agent, rung: SafetyRung, ceiling: SafetyRung) -> bool {
        let caps = caps(agent);
        caps.mode(rung)
            .is_some_and(|mode| rung > ceiling || mode.escalation)
    }

    #[test]
    fn tightening_is_never_gated() {
        for rung in [SafetyRung::Plan, SafetyRung::Ask] {
            for agent in [Agent::Claude, Agent::Codex, Agent::Goose, Agent::Qwen] {
                assert!(
                    !needs_ticket(agent, rung, SafetyRung::AutoEdit),
                    "{agent} gated {rung}"
                );
            }
        }
    }

    #[test]
    fn a_rung_past_the_ceiling_is_gated_every_time_not_only_the_first() {
        // The bypass this guards against: a direction check would let a
        // second request through once alc believed the session had already
        // moved - and that belief is usually only `Assumed`.
        assert!(needs_ticket(
            Agent::Claude,
            SafetyRung::Auto,
            SafetyRung::AutoEdit
        ));
        assert!(needs_ticket(
            Agent::Claude,
            SafetyRung::Auto,
            SafetyRung::AutoEdit
        ));
    }

    #[test]
    fn a_mode_marked_escalation_is_gated_even_below_the_ceiling() {
        // Goose's `auto` is a free pass whatever the ceiling says.
        assert!(needs_ticket(
            Agent::Goose,
            SafetyRung::Auto,
            SafetyRung::Full
        ));
    }

    #[test]
    fn raising_the_ceiling_opens_exactly_the_rungs_below_it() {
        assert!(!needs_ticket(
            Agent::Claude,
            SafetyRung::Auto,
            SafetyRung::Auto
        ));
        assert!(needs_ticket(
            Agent::Claude,
            SafetyRung::Full,
            SafetyRung::Auto
        ));
    }
}
