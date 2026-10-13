//! NDJSON event log of a server run (gameserver.ndjson).

mod background;

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::time::SystemTime;

use serde_json::{Map, Value};

pub use background::BackgroundLog;

#[derive(Clone)]
pub struct EventLog {
    writer: BackgroundLog,
}

impl EventLog {
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new().create(true).append(true).open(dir.join("gameserver.ndjson"))?;
        Ok(Self { writer: BackgroundLog::new(file, "game-event-log")? })
    }

    /// Records an event; object fields are merged into the record.
    pub fn event(&self, event: &str, fields: Value) {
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
        let mut line = Value::Object(record).to_string();
        line.push('\n');
        self.writer.submit(line.into_bytes());
    }
}
