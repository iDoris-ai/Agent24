//! 临时迁移代码，SW-7（下一个发布版）删除。
//!
//! 上一版把常驻进程记在用户目录的状态文件里。内核被强杀后该进程会留下。
//! [`stop_previous`] 在拉起后台常驻服务之前调用：记录里的 pid 仍活着、启动时间一致、
//! 是进程组组长、且可执行文件就是记录里的那个，才向该进程组发信号。可执行文件
//! 装在哪个目录不作要求（上一版的发行目录在数据目录下，不在旧状态目录下）。
//! pid 已不在或启动时间对不上时删除记录；其余对不上的情况保留记录、不发信号。
//! 只按记录里的 pid 与进程组操作。

use std::path::Path;

#[cfg(unix)]
use std::{path::PathBuf, time::Duration};

#[cfg(unix)]
use rustix::process::{Pid, Signal, getpgid, kill_process_group, test_kill_process_group};
#[cfg(unix)]
use serde::Deserialize;

#[cfg(unix)]
const LEGACY_ROOT: &str = "Library/Application Support/Agent24/idoris";
#[cfg(unix)]
const RECORD_REL: &str = "data/state/managed-process.json";
#[cfg(unix)]
const TERM_WAIT: Duration = Duration::from_secs(20);
#[cfg(unix)]
const KILL_WAIT: Duration = Duration::from_secs(5);

#[cfg(unix)]
#[derive(Deserialize)]
struct Record {
    pid: u32,
    start_time: u64,
    executable: PathBuf,
}

#[cfg(not(unix))]
pub(crate) async fn stop_previous(_home: &Path) {}

#[cfg(unix)]
pub(crate) async fn stop_previous(home: &Path) {
    let path = home.join(LEGACY_ROOT).join(RECORD_REL);
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    match matched(&bytes) {
        Verdict::Stop(pid) => {
            if end_group(pid).await {
                let _ = std::fs::remove_file(&path);
            }
        }
        Verdict::Gone => {
            let _ = std::fs::remove_file(&path);
        }
        Verdict::Keep => {}
    }
}

#[cfg(unix)]
enum Verdict {
    /// 记录的进程还在，且就是记录里的那个：停掉它的进程组。
    Stop(i32),
    /// 记录读不懂，或记录的进程已经不在：记录没用了。
    Gone,
    /// 有个活着的进程占着这个 pid 和启动时间，但认不准是不是它：不发信号，记录留着。
    Keep,
}

#[cfg(unix)]
fn matched(bytes: &[u8]) -> Verdict {
    let Ok(record) = serde_json::from_slice::<Record>(bytes) else {
        return Verdict::Gone;
    };
    let Some(pid) = i32::try_from(record.pid).ok().filter(|pid| *pid > 1) else {
        return Verdict::Gone;
    };
    if !agent24_os_proc::is_alive(pid) || !same_start(pid, record.start_time) {
        return Verdict::Gone;
    }
    let same_executable = || {
        let live = std::fs::canonicalize(agent24_os_proc::executable_path(pid).ok()?).ok()?;
        let recorded = std::fs::canonicalize(&record.executable).ok()?;
        Some(live == recorded)
    };
    if leader(pid) && same_executable() == Some(true) {
        Verdict::Stop(pid)
    } else {
        Verdict::Keep
    }
}

#[cfg(unix)]
fn same_start(pid: i32, recorded: u64) -> bool {
    agent24_os_proc::start_time(pid).is_ok_and(|start| pack_start(start) == recorded)
}

/// 与上一版写入的启动时间对齐：macOS 为秒与微秒拼成的一个整数，其他平台为 stat 的启动刻度。
#[cfg(unix)]
fn pack_start(start: agent24_os_proc::ProcStart) -> u64 {
    #[cfg(target_os = "macos")]
    {
        start
            .sec
            .saturating_mul(1_000_000)
            .saturating_add(start.usec)
    }
    #[cfg(not(target_os = "macos"))]
    {
        start.sec
    }
}

#[cfg(unix)]
fn leader(pid: i32) -> bool {
    Pid::from_raw(pid)
        .and_then(|pid| getpgid(Some(pid)).ok())
        .is_some_and(|group| group.as_raw_nonzero().get() == pid)
}

/// SIGTERM，最多等 20 秒；组里还有进程就 SIGKILL。组已空才返回真。
#[cfg(unix)]
async fn end_group(pid: i32) -> bool {
    let Some(group) = Pid::from_raw(pid) else {
        return false;
    };
    let _ = kill_process_group(group, Signal::Term);
    if wait_until_gone(group, TERM_WAIT).await {
        return true;
    }
    let _ = kill_process_group(group, Signal::Kill);
    wait_until_gone(group, KILL_WAIT).await
}

#[cfg(unix)]
async fn wait_until_gone(group: Pid, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if test_kill_process_group(group) == Err(rustix::io::Errno::SRCH) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use rustix::process::{Pid, Signal};

    use super::{LEGACY_ROOT, RECORD_REL, pack_start, stop_previous};

    /// 测试结束时按 pid 停掉假进程。先于断言声明，失败路径也会执行。
    struct KillOnDrop(i32);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if let Some(pid) = Pid::from_raw(self.0) {
                let _ = rustix::process::kill_process(pid, Signal::Kill);
            }
        }
    }

    fn record_path(home: &Path) -> PathBuf {
        home.join(LEGACY_ROOT).join(RECORD_REL)
    }

    fn write_record(home: &Path, pid: u32, start_time: u64, executable: &Path) {
        let path = record_path(home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = serde_json::json!({
            "pid": pid,
            "start_time": start_time,
            "executable": executable,
            "uid": 501_u32,
        });
        std::fs::write(path, body.to_string()).unwrap();
    }

    fn spawn_leader(exe: &Path) -> std::process::Child {
        let mut cmd = Command::new(exe);
        cmd.arg("120")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // 刚拷好的可执行文件，别的测试线程 fork 出的子进程可能还短暂持有它的写句柄，
        // 这时 exec 会报 ETXTBSY（Linux CI 上偶发）；稍等重试。
        for _ in 0..50 {
            match cmd.spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                other => return other.unwrap(),
            }
        }
        cmd.spawn().unwrap()
    }

    fn kill_child(child: &mut std::process::Child) {
        if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
            let _ = rustix::process::kill_process(pid, Signal::Kill);
        }
        let _ = child.wait();
    }

    #[tokio::test]
    async fn a_missing_record_returns() {
        let home = tempfile::tempdir().unwrap();
        stop_previous(home.path()).await;
        assert!(!record_path(home.path()).exists());
    }

    #[tokio::test]
    async fn an_exited_pid_only_removes_the_record() {
        let home = tempfile::tempdir().unwrap();
        let mut child = spawn_leader(Path::new("/bin/sleep"));
        let raw = i32::try_from(child.id()).unwrap();
        let start = pack_start(agent24_os_proc::start_time(raw).unwrap());
        kill_child(&mut child);
        write_record(
            home.path(),
            u32::try_from(raw).unwrap(),
            start,
            Path::new("/bin/sleep"),
        );
        stop_previous(home.path()).await;
        assert!(!record_path(home.path()).exists());
        assert!(!agent24_os_proc::is_alive(raw));
    }

    #[tokio::test]
    async fn a_live_process_with_another_executable_is_not_signalled_and_the_record_stays() {
        let home = tempfile::tempdir().unwrap();
        let mut child = spawn_leader(Path::new("/bin/sleep"));
        let raw = i32::try_from(child.id()).unwrap();
        let _guard = KillOnDrop(raw);
        let start = pack_start(agent24_os_proc::start_time(raw).unwrap());
        // 记录里写的是另一个可执行文件。
        let other = std::fs::canonicalize("/bin/ls").unwrap();
        write_record(home.path(), u32::try_from(raw).unwrap(), start, &other);
        stop_previous(home.path()).await;
        let alive = agent24_os_proc::is_alive(raw);
        let kept = record_path(home.path()).exists();
        assert!(
            alive,
            "a process that is not the recorded executable must stay alive"
        );
        assert!(
            kept,
            "the record stays when the process cannot be identified"
        );
        kill_child(&mut child);
    }

    /// 上一版的发行目录在数据目录下（`<数据目录>/components/...`），不在旧状态目录下。
    #[tokio::test]
    async fn a_process_installed_outside_the_old_directory_is_stopped_and_the_record_removed() {
        let home = tempfile::tempdir().unwrap();
        let bin = home
            .path()
            .join(".agent24/components/demo/releases/1.0.0/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("sleep");
        if std::fs::hard_link("/bin/sleep", &exe).is_err() {
            std::fs::copy("/bin/sleep", &exe).unwrap();
        }
        let mut child = spawn_leader(&exe);
        let raw = i32::try_from(child.id()).unwrap();
        let guard = KillOnDrop(raw);
        let start = pack_start(agent24_os_proc::start_time(raw).unwrap());
        let recorded = std::fs::canonicalize(&exe).unwrap();
        write_record(home.path(), u32::try_from(raw).unwrap(), start, &recorded);
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });
        stop_previous(home.path()).await;
        let gone = !agent24_os_proc::is_alive(raw);
        let removed = !record_path(home.path()).exists();
        drop(guard);
        reaper.join().unwrap();
        assert!(
            gone,
            "the recorded process must be stopped wherever it is installed"
        );
        assert!(removed);
    }

    #[tokio::test]
    async fn a_record_that_does_not_parse_is_removed() {
        let home = tempfile::tempdir().unwrap();
        let path = record_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{").unwrap();
        stop_previous(home.path()).await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_process_under_the_old_directory_is_stopped_and_the_record_removed() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(LEGACY_ROOT).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("sleep");
        if std::fs::hard_link("/bin/sleep", &exe).is_err() {
            std::fs::copy("/bin/sleep", &exe).unwrap();
        }
        let mut child = spawn_leader(&exe);
        let raw = i32::try_from(child.id()).unwrap();
        let guard = KillOnDrop(raw);
        let start = pack_start(agent24_os_proc::start_time(raw).unwrap());
        let recorded = std::fs::canonicalize(&exe).unwrap();
        write_record(home.path(), u32::try_from(raw).unwrap(), start, &recorded);
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });
        stop_previous(home.path()).await;
        let gone = !agent24_os_proc::is_alive(raw);
        let removed = !record_path(home.path()).exists();
        drop(guard);
        reaper.join().unwrap();
        assert!(gone, "matching process must be stopped");
        assert!(removed);
    }
}
