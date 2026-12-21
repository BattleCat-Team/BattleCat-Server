//! NDJSON event log of a server run (gameserver.ndjson), also streamed to admin watchers.

mod background;

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use serde_json::{Map, Value};
use tokio::sync::broadcast;

pub use background::BackgroundLog;

/// Records an admin watcher may fall behind before it skips the oldest ones.
const WATCH_BACKLOG: usize = 4096;

#[derive(Clone)]
pub struct EventLog {
    writer: BackgroundLog,
    watchers: broadcast::Sender<Arc<str>>,
    /// Events only watchers see.
    unwritten: &'static [&'static str],
}

impl EventLog {
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new().create(true).append(true).open(dir.join("gameserver.ndjson"))?;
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
