//! Stops whatever a test left running under its own config directory.
//!
//! A test that starts a hub (`alc hub start` detaches one) or a bridge host
//! and then fails - a timeout waiting for it, an assertion in between - used to
//! return without stopping it. The process outlived the test, and on Windows it
//! could hold the test's pipes open, so `cargo test` never returned. A
//! `Reaper` is created before anything is started and, on every way out of the
//! test including a panic, first asks politely (the caller's stop commands)
//! and then kills every process that is still running for that config
//! directory, with all of its descendants, and checks that they are gone.
//!
//! Processes are found by the config directory's own name appearing on their
//! command line - every hub and bridge alc detaches is handed
//! `--config-dir <dir>` - rather than by the hub's record, which a hub that
//! never came up has not written. The name is a fresh random temporary
//! directory, so nothing outside the test can match it.
//!
//! A process is only killed through proof that it is the one listed: the
//! listing takes seconds on a loaded machine, and a PID freed in that time can
//! be handed to anything. So each kill re-reads the process's start time
//! immediately before it and kills only on a match - on Windows from inside
//! one PowerShell, through the `Process` object whose handle pins the PID; on
//! unix in one `sh`, comparing `ps`'s start time and then `exec`ing `kill`.
//! Never a whole tree by PID (`taskkill /T`): descendants are listed above
//! with their own start times, each checked the same way.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// How long killed processes get to disappear. Generous: process creation
/// and teardown on a loaded Windows machine can take seconds each.
const GONE_WITHIN: Duration = Duration::from_secs(60);

type Stop = Box<dyn Fn()>;

pub struct Reaper {
    marker: String,
    stops: Vec<Stop>,
}

impl Reaper {
    /// Reaps processes whose command line names `config`.
    pub fn new(config: &Path) -> Self {
        let marker = config
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a config directory with a name")
            .to_owned();
        // A short, common name would match too much; every caller hands a
        // fresh `tempfile` directory, whose name carries random characters.
        assert!(
            marker.len() >= 8,
            "{marker:?} is not distinctive enough to reap by"
        );
        Self {
            marker,
            stops: Vec::new(),
        }
    }

    /// Runs `stop` first when the test ends - the graceful way down, such as
    /// `alc hub stop`. Its outcome is not checked: it is there so a healthy
    /// hub ends the way it normally does, and what it misses is killed.
    pub fn stop_with(mut self, stop: impl Fn() + 'static) -> Self {
        self.stops.push(Box::new(stop));
        self
    }

    /// Kills what is left and asserts that it is gone. Called by `drop`.
    fn reap(&self) {
        let left = matching(&self.marker);
        if left.is_empty() {
            return;
        }
        let pids: Vec<u32> = left.iter().map(|process| process.pid).collect();
        eprintln!(
            "reaping {} process(es) left running for {}: {pids:?}",
            left.len(),
            self.marker
        );
        kill(&left.iter().collect::<Vec<_>>());
        let deadline = Instant::now() + GONE_WITHIN;
        loop {
            let now = list();
            let alive: Vec<&Process> = left
                .iter()
                .filter(|gone| now.iter().any(|process| process.same_as(gone)))
                .collect();
            if alive.is_empty() {
                return;
            }
            let message = format!(
                "processes started for {} are still running after being killed: {alive:?}",
                self.marker
            );
            if Instant::now() >= deadline {
                // Panicking while already unwinding aborts the whole test
                // binary and loses the first failure's message.
                if std::thread::panicking() {
                    eprintln!("{message}");
                    return;
                }
                panic!("{message}");
            }
            kill(&alive);
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        for stop in &self.stops {
            stop();
        }
        self.reap();
    }
}

#[derive(Debug, Clone)]
struct Process {
    pid: u32,
    parent: u32,
    /// When it started, as the platform reports it: told apart from a later
    /// process that was given the same pid.
    started: String,
    /// `ps`'s own start time, words joined by single spaces: what the kill
    /// compares against right before it kills.
    #[cfg(unix)]
    lstart: String,
    command: String,
}

impl Process {
    fn same_as(&self, other: &Process) -> bool {
        self.pid == other.pid && self.started == other.started
    }
}

/// Every process naming `marker`, and every process descended from one.
fn matching(marker: &str) -> Vec<Process> {
    let all = list();
    let own = std::process::id();
    let mut found: Vec<Process> = all
        .iter()
        .filter(|process| process.pid != own && process.command.contains(marker))
        .cloned()
        .collect();
    // Descendants by parent pid, only ones that started after their parent
    // did: a pid outlives its process, and an unrelated program given a dead
    // parent's pid must not be taken for its child.
    let mut grew = true;
    while grew {
        grew = false;
        for process in &all {
            if process.pid == own || found.iter().any(|seen| seen.pid == process.pid) {
                continue;
            }
            let child_of_found = found.iter().any(|parent| {
                parent.pid == process.parent && parent.started.as_str() <= process.started.as_str()
            });
            if child_of_found {
                found.push(process.clone());
                grew = true;
            }
        }
    }
    found
}

#[cfg(windows)]
fn list() -> Vec<Process> {
    // CIM is the one place Windows gives out another process's command line
    // without native code. Start times as fixed-width ticks, so they compare
    // as strings.
    let script = "Get-CimInstance Win32_Process | ForEach-Object { \
        \"{0}`t{1}`t{2:D20}`t{3}\" -f $_.ProcessId, $_.ParentProcessId, \
        $(if ($_.CreationDate) { $_.CreationDate.Ticks } else { 0 }), $_.CommandLine }";
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .expect("list processes with PowerShell");
    parse(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(unix)]
fn list() -> Vec<Process> {
    // `lstart` is the start time to the second, made sortable below so a
    // child can be told to have started no earlier than its parent.
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,lstart=,args="])
        .output()
        .expect("list processes with ps");
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            // `lstart` is five words: "Thu Dec  4 01:15:00 2026".
            let started: Vec<&str> = fields.by_ref().take(5).collect();
            let command = fields.collect::<Vec<_>>().join(" ");
            Some(Process {
                pid,
                parent,
                started: sortable_lstart(&started),
                lstart: started.join(" "),
                command,
            })
        })
        .collect()
}

/// `lstart`'s words as "YYYY MM DD HH:MM:SS", which sorts as time does.
#[cfg(unix)]
fn sortable_lstart(words: &[&str]) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    match words {
        [_, month, day, time, year] => {
            let month = MONTHS.iter().position(|name| name == month).unwrap_or(0) + 1;
            format!("{year} {month:02} {day:0>2} {time}")
        }
        _ => words.join(" "),
    }
}

#[cfg(windows)]
fn parse(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            Some(Process {
                pid: fields.next()?.trim().parse().ok()?,
                parent: fields.next()?.trim().parse().ok()?,
                started: fields.next()?.trim().to_owned(),
                command: fields.next().unwrap_or_default().trim().to_owned(),
            })
        })
        .collect()
}

/// Kills each listed process that is still the process listed: its start
/// time is read again immediately before the kill, and a PID that now names
/// a different process is left alone.
fn kill(processes: &[&Process]) {
    if processes.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        // `pid:ticks` pairs. The handle taken before the start time is read
        // pins the PID, so the process compared is the process killed.
        // Win32_Process gives the start time to the microsecond, `StartTime`
        // to 100 ns: equal within 10 ticks. A process listed without a start
        // time (0) never matches.
        let pairs: Vec<String> = processes
            .iter()
            .map(|process| {
                let ticks: u64 = process.started.trim().parse().unwrap_or(0);
                format!("{}:{ticks}", process.pid)
            })
            .collect();
        let script = "foreach ($pair in $env:ALC_REAP_PAIRS.Split(',')) { \
            $id, $ticks = $pair.Split(':'); \
            $p = Get-Process -Id ([int]$id) -ErrorAction SilentlyContinue; \
            if (-not $p) { continue }; \
            try { \
                $null = $p.Handle; \
                if ([long]$ticks -ne 0 -and [Math]::Abs($p.StartTime.Ticks - [long]$ticks) -lt 10) { $p.Kill() } \
                else { [Console]::Error.WriteLine(\"not reaping pid ${id}: it is no longer the process listed\") } \
            } catch { } }";
        let _ = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("ALC_REAP_PAIRS", pairs.join(","))
            .output();
    }
    #[cfg(unix)]
    {
        // One `sh` per process: `ps` reads the start time, and `kill` is
        // exec'd only if it is the one listed. `echo $(...)` squeezes `ps`'s
        // padding to the single spaces the listing was joined with.
        for process in processes {
            let _ = Command::new("sh")
                .args([
                    "-c",
                    "now=$(echo $(ps -o lstart= -p \"$1\" 2>/dev/null)); \
                     [ -n \"$now\" ] && [ \"$now\" = \"$2\" ] && exec kill -KILL \"$1\"",
                    "sh",
                    &process.pid.to_string(),
                    &process.lstart,
                ])
                .output();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process this test started, killed through its own handle however
    /// the test ends.
    struct Started(std::process::Child);

    impl Drop for Started {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn sleeper() -> Started {
        #[cfg(windows)]
        let mut command = {
            let mut command = Command::new("ping");
            command.args(["-n", "120", "127.0.0.1"]);
            command
        };
        #[cfg(unix)]
        let mut command = {
            let mut command = Command::new("sleep");
            command.arg("120");
            command
        };
        Started(
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("start a sleeper"),
        )
    }

    fn listed(pid: u32) -> Process {
        let deadline = Instant::now() + GONE_WITHIN;
        loop {
            if let Some(found) = list().into_iter().find(|process| process.pid == pid) {
                return found;
            }
            assert!(Instant::now() < deadline, "pid {pid} was never listed");
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// The reaper kills the process it listed, and not a process that has
    /// since been given the same PID - simulated by listing this test's own
    /// sleeper with a start time that is not its own.
    #[test]
    fn a_pid_whose_start_time_changed_is_not_killed_and_the_listed_process_is() {
        let mut started = sleeper();
        let process = listed(started.0.id());

        let mut stranger = process.clone();
        #[cfg(windows)]
        {
            let ticks: u64 = process.started.trim().parse().unwrap();
            stranger.started = format!("{:020}", ticks - 10_000_000);
        }
        #[cfg(unix)]
        {
            stranger.lstart = "Thu Jan 1 00:00:00 1970".to_owned();
        }
        kill(&[&stranger]);
        std::thread::sleep(Duration::from_secs(1));
        assert!(
            started.0.try_wait().unwrap().is_none(),
            "a PID whose start time did not match was killed"
        );

        kill(&[&process]);
        let deadline = Instant::now() + GONE_WITHIN;
        while started.0.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the listed process was not killed"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
