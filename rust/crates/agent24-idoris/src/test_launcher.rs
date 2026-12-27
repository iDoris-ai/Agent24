use nix::{
    sys::{
        signal::{Signal, kill},
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::Pid,
};
use std::{fs, path::PathBuf};

// Drop before TempDir, even when the Tokio runtime cannot poll shutdown again.
pub(crate) struct Launchers(pub PathBuf);

fn launcher_pid(line: &str) -> Option<Pid> {
    let raw = line.parse::<i32>().ok()?;
    (raw > 1).then(|| Pid::from_raw(raw))
}

fn live_child(pid: Pid) -> bool {
    matches!(
        waitpid(pid, Some(WaitPidFlag::WNOHANG)),
        Ok(WaitStatus::StillAlive)
    )
}

impl Drop for Launchers {
    fn drop(&mut self) {
        let Ok(pids) = fs::read_to_string(self.0.join("launcher.pids")) else {
            return;
        };
        for pid in pids.lines().filter_map(launcher_pid) {
            if live_child(pid) && kill(pid, Signal::SIGKILL).is_ok() {
                while waitpid(pid, None) == Err(nix::errno::Errno::EINTR) {}
            }
        }
    }
}

#[test]
fn launcher_pid_rejects_group_and_system_targets() {
    for value in ["-1", "0", "1"] {
        assert_eq!(launcher_pid(value), None);
    }
}

#[test]
fn launcher_cleanup_rejects_non_children() {
    assert!(!live_child(Pid::this()));
}
