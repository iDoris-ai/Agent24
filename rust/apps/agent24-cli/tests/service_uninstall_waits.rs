//! Exercise the macOS CLI rollback with a simulated launchd job.
#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used)]

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[test]
fn uninstall_hands_off_the_lock_before_returning() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let lock_path = dir.join("daemon.lock");
    let lock = File::create(&lock_path).unwrap();
    lock.lock().unwrap();
    // The child inherits the locked file. Give it time to finish draining
    // after bootout, with a bounded lifetime even if the CLI test fails.
    let mut daemon = Command::new("/bin/sh")
        .arg("-c")
        .arg("for i in $(/usr/bin/seq 100); do [ -f bootout ] && break; sleep 0.1; done; sleep 0.5")
        .current_dir(dir)
        .stdin(Stdio::from(lock))
        .spawn()
        .unwrap();
    let pid = daemon.id();
    let reaper = std::thread::spawn(move || daemon.wait().unwrap());

    let stub = dir.join("launchctl");
    fs::write(&stub, "#!/bin/sh\ncase $1 in\nprint) printf '\\tpid = %s\\n' \"$STUB_PID\";;\nbootout) touch bootout;;\n*) exit 1;;\nesac\n").unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_agent24"))
        .args(["service", "uninstall"])
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("AGENT24_DATA_DIR", dir.join("data"))
        .env(
            "PATH",
            std::env::join_paths([
                dir,
                std::path::Path::new("/usr/bin"),
                std::path::Path::new("/bin"),
            ])
            .unwrap(),
        )
        .env("STUB_PID", pid.to_string())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(dir.join("bootout").exists());
    let available = File::open(lock_path).unwrap().try_lock().is_ok();
    reaper.join().unwrap();
    assert!(
        available,
        "uninstall returned while the old daemon still held the lock"
    );
}
