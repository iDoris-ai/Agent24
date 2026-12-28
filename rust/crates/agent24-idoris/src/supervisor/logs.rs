//! Separate bounded logs for supervisor events and child diagnostics.

use super::identity::{private_dir, private_open};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::{process::Command, task::JoinHandle};
use zeroize::Zeroizing;

const LOG_BYTES: u64 = 10 * 1024 * 1024;
const LOG_FILES: usize = 5;

pub(super) struct Output {
    sender: Option<mpsc::SyncSender<String>>,
    writer: Option<JoinHandle<io::Result<()>>>,
}
impl Output {
    pub fn new(
        directory: &Path,
        command: Option<&mut Command>,
        admin: Arc<Zeroizing<String>>,
    ) -> io::Result<Self> {
        let mut log = RotatingLog::new(directory, "idoris.log", LOG_BYTES, LOG_FILES)?;
        let mut diagnostics = Diagnostics::new(directory, command, admin)?;
        let (sender, receiver) = mpsc::sync_channel::<String>(64);
        let writer = tokio::task::spawn_blocking(move || {
            loop {
                let done = match receiver.recv_timeout(Duration::from_millis(250)) {
                    Ok(line) => {
                        log.write(line.as_bytes())?;
                        false
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => false,
                    Err(mpsc::RecvTimeoutError::Disconnected) => true,
                };
                diagnostics.drain(done)?;
                if done {
                    return Ok(());
                }
            }
        });
        let output = Self {
            sender: Some(sender),
            writer: Some(writer),
        };
        output.event("starting");
        Ok(output)
    }
    pub fn event(&self, phase: &str) {
        if let Some(sender) = &self.sender {
            let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let _ = sender.try_send(format!("{at} idoris: {phase}\n"));
        }
    }
    pub async fn finish(&mut self) {
        self.event("stopped");
        self.sender.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.await;
        }
    }
}
// A pipe breaks surviving launchers when agent24d exits (iDoris #621).
// A stable name lets the next supervisor drain the same inode on adoption.
// The tradeoff is temporary unredacted output in a 0600 file in the private
// log directory. Only filtered lines enter the rotating diagnostics log.
struct Diagnostics {
    input: File,
    offset: u64,
    inherited: bool,
    line: Vec<u8>,
    admin: Arc<Zeroizing<String>>,
    log: RotatingLog,
}

impl Diagnostics {
    fn new(
        directory: &Path,
        command: Option<&mut Command>,
        admin: Arc<Zeroizing<String>>,
    ) -> io::Result<Self> {
        let path = directory.join("idoris-output.raw");
        let input = private_open(&path)?;
        let inherited = input.metadata()?.len() > 0;
        if let Some(command) = command {
            // O_APPEND keeps both streams at the new EOF after each truncation.
            let output = fs::OpenOptions::new()
                .append(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            command.stdout(output.try_clone()?).stderr(output);
        }
        Ok(Self {
            input,
            offset: 0,
            inherited,
            line: Vec::new(),
            admin,
            log: RotatingLog::new(directory, "idoris-stderr.log", LOG_BYTES, LOG_FILES)?,
        })
    }

    fn drain(&mut self, done: bool) -> io::Result<()> {
        const MAX_LINE: usize = 64 * 1024;
        let mut buf = [0; 8192];
        loop {
            let n = self.input.read_at(&mut buf, self.offset)?;
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            for part in buf[..n].split_inclusive(|b| *b == b'\n') {
                if self.line.len() <= MAX_LINE {
                    self.line.extend_from_slice(part);
                }
                if part.ends_with(b"\n") {
                    self.flush_line(MAX_LINE)?;
                }
            }
        }
        if done && !self.line.is_empty() {
            self.flush_line(MAX_LINE)?;
        }
        let backlog_drained = self.inherited && self.line.is_empty();
        if self.offset > 0 && (done || backlog_drained || self.offset >= LOG_BYTES) {
            self.input.set_len(0)?;
            self.offset = 0;
            self.inherited &= !self.line.is_empty();
        }
        Ok(())
    }

    fn flush_line(&mut self, limit: usize) -> io::Result<()> {
        let line = String::from_utf8_lossy(&self.line);
        let lower = line.to_ascii_lowercase();
        // Adoption rotates the admin token. The previous one is unavailable
        // but mint_token always emits 64 hex digits.
        let old_admin = self.inherited
            && self
                .line
                .split(|b| !b.is_ascii_hexdigit())
                .any(|s| s.len() >= 64);
        if self.line.len() > limit
            || old_admin
            || line.contains(self.admin.as_str())
            || lower.contains("idk_")
            || lower.contains("bearer ")
            || lower.contains("sk-")
        {
            self.log.write(b"[redacted]\n")?;
        } else {
            self.log.write(line.as_bytes())?;
        }
        self.line.clear();
        Ok(())
    }
}

struct RotatingLog {
    directory: PathBuf,
    name: &'static str,
    file: File,
    size: u64,
    limit: u64,
    files: usize,
}
impl RotatingLog {
    fn new(directory: &Path, name: &'static str, limit: u64, files: usize) -> io::Result<Self> {
        private_dir(directory)?;
        let file = private_open(&directory.join(name))?;
        let size = file.metadata()?.len();
        // private_open is read/write, so seek explicitly for append semantics.
        use std::io::{Seek, SeekFrom};
        let mut file = file;
        file.seek(SeekFrom::End(0))?;
        Ok(Self {
            directory: directory.into(),
            name,
            file,
            size,
            limit,
            files,
        })
    }
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.size + bytes.len() as u64 > self.limit {
            for number in (1..self.files).rev() {
                let from = if number == 1 {
                    self.directory.join(self.name)
                } else {
                    self.directory.join(format!("{}.{}", self.name, number - 1))
                };
                let to = self.directory.join(format!("{}.{number}", self.name));
                match fs::rename(from, to) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            self.file = private_open(&self.directory.join(self.name))?;
            self.file.set_len(0)?;
            self.size = 0;
        }
        self.file.write_all(bytes)?;
        self.size += bytes.len() as u64;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn watchdog_adoption_reclaims_surviving_child_output() {
        use tokio::io::AsyncWriteExt;
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("idoris-output.raw");
        let old = Arc::new(Zeroizing::new("a".repeat(64)));
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "read first; echo; echo \"$first\"; echo before; read second; echo \"$second\" >&2",
            ])
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut output = Output::new(dir.path(), Some(&mut command), old.clone()).unwrap();
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        output.finish().await;
        assert_eq!(
            fs::metadata(&raw).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let input = private_open(&raw).unwrap();
        input.set_len(LOG_BYTES).unwrap();
        let first = format!("{}\n", old.as_str());
        stdin.write_all(first.as_bytes()).await.unwrap();
        async fn wait_for_size(input: &File, size: u64) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while input.metadata().unwrap().len() != size {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        let pending = first.len() + b"\nbefore\n".len();
        wait_for_size(&input, LOG_BYTES + pending as u64).await;
        let admin = Arc::new(Zeroizing::new("b".repeat(64)));
        let mut adopted = Output::new(dir.path(), None, admin).unwrap();
        wait_for_size(&input, 0).await;
        input.write_all_at(b"\n", LOG_BYTES - 1).unwrap();
        wait_for_size(&input, 0).await;
        stdin.write_all(b"after adoption\n").await.unwrap();
        assert!(child.wait().await.unwrap().success());
        assert_eq!(
            input.metadata().unwrap().len(),
            b"after adoption\n".len() as u64
        );
        adopted.finish().await;
        let log = fs::read_to_string(dir.path().join("idoris-stderr.log")).unwrap();
        assert!(log.contains("before\n"));
        assert!(log.contains("after adoption\n"));
        assert!(!log.contains(old.as_str()));
        assert!(!log.contains('\0'));
    }

    #[tokio::test]
    async fn watchdog_redacts_mixed_case_markers() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf 'bearer abc\\nBeArEr def\\nIDK_xyz\\nSk-xyz\\n'",
        ]);
        let admin = Arc::new(Zeroizing::new("a".repeat(64)));
        let mut output = Output::new(dir.path(), Some(&mut command), admin).unwrap();
        assert!(command.status().await.unwrap().success());
        output.finish().await;
        let log = fs::read_to_string(dir.path().join("idoris-stderr.log")).unwrap();
        assert_eq!(log, "[redacted]\n".repeat(4));
    }

    #[test]
    fn logs_rotate_five_private_files() {
        let directory = tempfile::tempdir().unwrap();
        let mut log = RotatingLog::new(directory.path(), "idoris-stderr.log", 32, 5).unwrap();
        for _ in 0..20 {
            log.write(b"sanitized diagnostic output\n").unwrap();
        }
        let entries: Vec<_> = fs::read_dir(directory.path()).unwrap().collect();
        assert_eq!(entries.len(), 5);
        for entry in entries {
            let metadata = entry.unwrap().metadata().unwrap();
            assert!(metadata.len() <= 32);
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        }
    }
}
