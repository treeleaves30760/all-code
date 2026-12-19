//! Keeps a process alc leaves running from holding what its starter had open.
//!
//! The hub and the bridge outlive the command that starts them, by design.
//! Their standard streams are pointed at the null device, but on unix that
//! covers three descriptors. Every other one the starting `alc` was itself
//! handed, and that is not marked close-on-exec, would be handed on again and
//! then held for as long as the hub or bridge runs - days. Whoever waits for
//! such a descriptor to close waits that long: most plainly a program reading
//! a pipe to its end.
//!
//! No unusual caller is needed for that. macOS has no `pipe2`, so a program
//! there creates a pipe and marks it close-on-exec in two steps, and a process
//! another of its threads starts in between inherits both ends. alc's own
//! tests hung on exactly this: four threads each ran `alc hub start`, one of
//! those inherited the pipe a sibling's output was being read from and passed
//! it to the hub, and the test waited for an end of file that only the hub
//! exiting would give - which the test would only ask for after reading to
//! the end.
//!
//! Windows has the same problem with handles; `remote::win::spawn_detached`
//! is its answer.

use std::process::Command;

/// The sweep stops here however high the descriptor limit is. A limit in the
/// millions is common inside containers, and one system call for each number
/// would then cost more than the start it belongs to.
const SWEEP_CEILING: libc::rlim_t = 65_536;

/// The limit assumed when the system will not say what it is.
const ASSUMED_LIMIT: libc::rlim_t = 1024;

/// Makes the process `command` starts inherit its standard streams and
/// nothing else.
pub(crate) fn inherit_only_std(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    let end = sweep_end();
    // SAFETY: the closure runs in the child between `fork` and `exec`. It
    // calls only `fcntl`, which is async-signal-safe, and neither allocates
    // nor takes a lock. It marks descriptors instead of closing them, so the
    // pipe std reports a failed `exec` through - close-on-exec already -
    // still works.
    unsafe {
        command.pre_exec(move || {
            for descriptor in 3..end {
                // A number nothing has open answers EBADF: the usual case,
                // and not an error here.
                libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

/// One past the highest descriptor number the sweep looks at: the limit on
/// open files, or the ceiling when that is lower. A descriptor numbered
/// above the ceiling is not swept, nor is one opened before the limit was
/// lowered to below its number.
fn sweep_end() -> libc::c_int {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes the struct it is given and nothing else.
    let known = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } == 0;
    let soft = if known { limit.rlim_cur } else { ASSUMED_LIMIT };
    libc::c_int::try_from(soft.min(SWEEP_CEILING)).unwrap_or(libc::c_int::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::process::Stdio;

    /// Whether descriptor `number` is open in the shell `command` starts.
    ///
    /// Asked through `/dev/fd`, not with a redirection onto the number: a
    /// shell saves its own standard output at the first free descriptor from
    /// 10 up before it redirects, so `: >&10` succeeds on a closed 10.
    fn reaches(mut command: Command, number: libc::c_int) -> bool {
        command
            .args(["-c", &format!("[ -e /dev/fd/{number} ]")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run sh")
            .success()
    }

    #[test]
    fn a_descriptor_left_inheritable_does_not_reach_the_process() {
        let (_reader, writer) = std::io::pipe().expect("a pipe");
        // A copy without the close-on-exec mark std puts on its own pipes:
        // the state of a descriptor a shell handed down, or one caught
        // between `pipe` and `fcntl` on macOS. Nothing reads this pipe, so a
        // child of another test that inherits the copy meanwhile holds
        // nothing anyone waits for.
        // SAFETY: duplicates a descriptor this test owns; the copy is owned
        // by `inheritable` from here and closed when it drops.
        let inheritable = unsafe {
            let copy = libc::fcntl(writer.as_raw_fd(), libc::F_DUPFD, 100);
            assert!(copy >= 100, "no copy of the pipe: {copy}");
            OwnedFd::from_raw_fd(copy)
        };
        let number = inheritable.as_raw_fd();

        assert!(
            reaches(Command::new("sh"), number),
            "the control: a plain spawn hands descriptor {number} on"
        );
        let mut swept = Command::new("sh");
        inherit_only_std(&mut swept);
        assert!(
            !reaches(swept, number),
            "descriptor {number} reached a process that was to inherit only its standard streams"
        );
    }

    #[test]
    fn the_sweep_is_bounded_however_high_the_limit_is() {
        let end = sweep_end();
        assert!(end > 3, "the sweep covers nothing: it ends at {end}");
        assert!(libc::rlim_t::try_from(end).expect("a positive end") <= SWEEP_CEILING);
    }
}
