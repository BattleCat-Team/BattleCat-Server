//! NDJSON event log of a server run (gameserver.ndjson), also streamed to admin watchers.

mod background;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde_json::{Map, Value};
use tokio::sync::broadcast;

pub use background::BackgroundLog;

/// Records an admin watcher may fall behind before it skips the oldest ones.
const WATCH_BACKLOG: usize = 4096;
/// Maximum bytes per gameserver.ndjson segment before rotating.
const MAX_LOG_BYTES: u64 = 50 * 1024 * 1024;
/// Number of rotated segments kept alongside the active file (5 * 50 MiB = 250 MiB cap).
const MAX_ROTATED_FILES: usize = 4;
/// Rotated segments a dedicated server keeps: about 48 hours of full matches (110 MiB an hour), 5.4 GiB.
pub const DEDICATED_ROTATED_FILES: usize = 110;

struct RotatingFile {
    path: PathBuf,
    file: File,
    written: u64,
    max_bytes: u64,
    max_rotated: usize,
}

impl RotatingFile {
    fn open(path: PathBuf, max_bytes: u64, max_rotated: usize) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self { path, file, written, max_bytes, max_rotated })
    }

    fn rotated_path(&self, index: usize) -> PathBuf {
        let stem = self.path.file_stem().and_then(|s| s.to_str()).unwrap_or("gameserver");
        let ext = self.path.extension().and_then(|s| s.to_str()).unwrap_or("ndjson");
        self.path.with_file_name(format!("{stem}.{index}.{ext}"))
    }

    fn rotate(&mut self) -> io::Result<()> {
        let _ = self.file.flush();
        if self.max_rotated > 0 {
            let _ = fs::remove_file(self.rotated_path(self.max_rotated));
            for i in (1..self.max_rotated).rev() {
                let from = self.rotated_path(i);
                if from.exists() { let _ = fs::rename(from, self.rotated_path(i + 1)); }
            }
            let _ = fs::rename(&self.path, self.rotated_path(1));
        } else {
            let _ = fs::remove_file(&self.path);
        }
        self.file = OpenOptions::new().create(true).write(true).truncate(true).open(&self.path)?;
        self.written = 0;
        Ok(())
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written > 0 && self.written.saturating_add(buf.len() as u64) > self.max_bytes {
            let _ = self.rotate();
        }
        let n = self.file.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Clone)]
pub struct EventLog {
    writer: BackgroundLog,
    watchers: broadcast::Sender<Arc<str>>,
    /// Events only watchers see.
    unwritten: &'static [&'static str],
}

impl EventLog {
    pub fn open(dir: &Path) -> anyhow::Result<Self> { Self::open_keeping(dir, MAX_ROTATED_FILES) }

    /// Opens the log with room for `rotated` full segments besides the active file.
    pub fn open_keeping(dir: &Path, rotated: usize) -> anyhow::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = RotatingFile::open(dir.join("gameserver.ndjson"), MAX_LOG_BYTES, rotated)?;
        Ok(Self { writer: BackgroundLog::new(file, "game-event-log")?, watchers: broadcast::channel(WATCH_BACKLOG).0, unwritten: &[] })
    }

    /// Leaves these events out of the file.
    pub fn without(self, unwritten: &'static [&'static str]) -> Self { Self { unwritten, ..self } }

    /// Every record from now on, as an NDJSON line without its newline.
    pub fn watch(&self) -> broadcast::Receiver<Arc<str>> {
        self.watchers.subscribe()
    }

    pub fn event(&self, event: &str, fields: Value) {
        let written = !self.unwritten.contains(&event);
        if !written && self.watchers.receiver_count() == 0 { return; }
        let mut record = Map::new();
        record.insert("utc".into(), humantime::format_rfc3339_millis(SystemTime::now()).to_string().into());
        record.insert("event".into(), event.into());
        match fields {
            Value::Object(map) => record.extend(map),
            Value::Null => {}
            other => {
                record.insert("value".into(), other);
            }
        }
        let dropped = self.writer.dropped_records();
        if dropped != 0 {
            record.insert("logDroppedRecords".into(), dropped.into());
        }
        let line = Value::Object(record).to_string();
        if self.watchers.receiver_count() != 0 {
            let _ = self.watchers.send(line.as_str().into());
        }
        if written { self.writer.submit(format!("{line}\n").into_bytes()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotating_file_caps_size_and_segment_count() {
        let dir = std::env::temp_dir().join(format!("bc-eventlog-rot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gameserver.ndjson");
        let mut rot = RotatingFile::open(path.clone(), 20, 2).unwrap();
        for i in 0..8 {
            rot.write_all(format!("line-{i:04}-payload!\n").as_bytes()).unwrap();
        }
        rot.flush().unwrap();
        assert!(path.is_file());
        assert!(dir.join("gameserver.1.ndjson").is_file());
        assert!(dir.join("gameserver.2.ndjson").is_file());
        assert!(!dir.join("gameserver.3.ndjson").exists(), "oldest segment must be pruned");
        let _ = fs::remove_dir_all(&dir);
    }
}
