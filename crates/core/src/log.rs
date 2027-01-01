//! Append-only diagnostic log, rotated by size. Callers must never pass cookies,
//! tokens, upload URLs or request bodies.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

pub struct FileLog {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
}

impl FileLog {
    pub fn new(path: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes,
            file: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn rotated(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".1");
        PathBuf::from(p)
    }

    pub fn write_line(&mut self, line: &str) {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size > 0 && size + line.len() as u64 + 1 > self.max_bytes {
            self.file = None;
            let _ = std::fs::rename(&self.path, self.rotated());
        }
        if self.file.is_none() {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{line}");
        }
    }
}

static LOG: OnceLock<Mutex<FileLog>> = OnceLock::new();

/// Starts logging to `path`; later calls are ignored.
pub fn init(path: impl Into<PathBuf>) {
    let _ = LOG.set(Mutex::new(FileLog::new(path, MAX_LOG_BYTES)));
}

pub fn path() -> Option<PathBuf> {
    LOG.get().map(|l| {
        l.lock()
            .unwrap_or_else(|e| e.into_inner())
            .path()
            .to_path_buf()
    })
}

fn timestamp() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", d.as_secs(), d.subsec_millis())
}

/// Writes `<unix time> <kind> <message>` when logging is initialised.
pub fn write(kind: &str, msg: &str) {
    if let Some(l) = LOG.get() {
        let line = format!("{} {kind} {}", timestamp(), msg.replace(['\r', '\n'], " "));
        l.lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_line(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_size() {
        let dir = std::env::temp_dir().join(format!("driveyt-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("logs").join("t.log");
        let mut log = FileLog::new(&path, 64);
        for i in 0..10 {
            log.write_line(&format!("line {i} 0123456789"));
        }
        let cur = std::fs::read_to_string(&path).unwrap();
        let old = std::fs::read_to_string(log.rotated()).unwrap();
        assert!(cur.len() <= 64 && old.len() <= 64);
        assert!(cur.contains("line 9"));
        assert!(!cur.contains("line 0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
