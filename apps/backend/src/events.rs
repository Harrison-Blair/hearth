//! Event log: one JSON object per line, in one file per day.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event<'a> {
    Connected {
        device_id: &'a str,
    },
    AuthRejected {
        /// `None` when the client did not give a name, or the registry does not confirm it.
        device_id: Option<&'a str>,
        reason: &'a str,
    },
    UserText {
        device_id: &'a str,
        turn_id: &'a str,
        text: &'a str,
    },
    Reply {
        device_id: &'a str,
        turn_id: &'a str,
        text: &'a str,
    },
    LlmError {
        device_id: &'a str,
        turn_id: &'a str,
        error: &'a str,
    },
    Disconnected {
        device_id: &'a str,
    },
}

#[derive(Serialize)]
struct Line<'a> {
    ts: String,
    #[serde(flatten)]
    event: Event<'a>,
}

/// Appends events to `<folder>/YYYY-MM-DD.jsonl`. The day and the times are in UTC.
pub struct EventLog {
    folder: PathBuf,
}

impl EventLog {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    pub fn write(&self, now: DateTime<Utc>, event: Event<'_>) -> io::Result<()> {
        let ts = now.to_rfc3339_opts(SecondsFormat::Micros, false);
        let mut line = serde_json::to_string(&Line { ts, event })?;
        line.push('\n');
        fs::create_dir_all(&self.folder)?;
        let path = self.folder.join(now.format("%Y-%m-%d.jsonl").to_string());
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        // One write, so that lines of two connections do not mix.
        file.write_all(line.as_bytes())
    }
}
