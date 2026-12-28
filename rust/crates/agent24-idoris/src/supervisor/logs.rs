//! Separate bounded logs for supervisor events and child diagnostics.

use super::identity::{private_dir, private_open};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::FileExt,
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
        child: Option<(&mut Command, Arc<Zeroizing<String>>)>,
    ) -> io::Result<Self> {
        let mut log = RotatingLog::new(directory, "idoris.log", LOG_BYTES, LOG_FILES)?;
        let mut diagnostics = match child {
            Some((command, admin)) => Some(Diagnostics::new(directory, command, admin)?),
            None => None,
        };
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
                if let Some(child) = &mut diagnostics {
                    child.drain(done)?;
                }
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
// Both streams share one file offset in an unlinked file. Only filtered
// complete lines enter the named log, even across split child writes.
struct Diagnostics {
    input: File,
    offset: u64,
    reclaimed: u64,
    line: Vec<u8>,
    admin: Arc<Zeroizing<String>>,
    log: RotatingLog,
}

impl Diagnostics {
    fn new(
        directory: &Path,
        command: &mut Command,
        admin: Arc<Zeroizing<String>>,
    ) -> io::Result<Self> {
        let input = tempfile::tempfile_in(directory)?;
        command
            .stdout(input.try_clone()?)
            .stderr(input.try_clone()?);
        Ok(Self {
            input,
            offset: 0,
            reclaimed: 0,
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
        // Truncation frees the consumed blocks without moving the child's
        // write offset. The next write leaves a sparse hole before new data.
        if self.offset - self.reclaimed >= LOG_BYTES {
            self.input.set_len(0)?;
            self.reclaimed = self.offset;
        }
        Ok(())
    }

    fn flush_line(&mut self, limit: usize) -> io::Result<()> {
        let line = String::from_utf8_lossy(&self.line);
        if self.line.len() > limit
            || line.contains(self.admin.as_str())
            || line.contains("idk_")
            || line.contains("Bearer ")
            || line.contains("sk-")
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
