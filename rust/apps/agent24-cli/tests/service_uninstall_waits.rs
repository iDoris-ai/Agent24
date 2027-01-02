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

#[test]
fn install_and_uninstall_retire_the_legacy_job_before_replacing_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let agents = home.join("Library/LaunchAgents");
    fs::create_dir_all(&agents).unwrap();
    let labels: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../apps/desktop/src/main/legacy-service.json"
    ))
    .unwrap();
    let label = labels["LEGACY_LABEL"].as_str().unwrap();
    let old = agents.join(format!("{label}.plist"));
    let new = agents.join("ai.idoris.agent24.plist");
    let daemon = home.join("agent24d");
    fs::write(&daemon, "test daemon").unwrap();
    // Only stubs are on PATH. Simulate a legacy job that is no longer loaded.
    for (name, script) in [
        ("id", "echo 501"),
        (
            "launchctl",
            r#"case "$1" in
  print) exit 1;;
  bootout) if [ "$2" = "gui/501/$LEGACY" ] && [ -f "$OLD" ]; then
    [ ! -f "$NEW" ] && echo "$2" >> "$HOME/retired"
  fi
  exit 1;;
  bootstrap) [ ! -f "$OLD" ] && [ -f "$NEW" ];;
esac"#,
        ),
    ] {
        let stub = home.join(name);
        fs::write(&stub, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(stub, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for action in ["install", "uninstall"] {
        fs::write(&old, "old").unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_agent24"))
            .args(["service", action])
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", home)
            .env("AGENT24D_BIN", &daemon)
            .env("LEGACY", label)
            .env("OLD", &old)
            .env("NEW", &new)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(!old.exists());
        assert_eq!(new.exists(), action == "install");
        assert_eq!(
            fs::read_to_string(home.join("retired")).unwrap(),
            format!("gui/501/{label}\n")
        );
        fs::remove_file(home.join("retired")).unwrap();
        if action == "install" {
            fs::remove_file(&new).unwrap();
        }
    }
}
