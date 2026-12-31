//! Finished dictations, kept only on this computer.

use crate::settings::dir;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since 1970.
    pub time: u64,
    pub text: String,
    /// The matching entry in the training data. Zero if there is none.
    #[serde(default)]
    pub training_id: u64,
}

#[derive(Default)]
pub struct History {
    /// Newest first.
    pub entries: Vec<Entry>,
}

impl History {
    pub fn load() -> Self {
        let text = std::fs::read_to_string(dir().join("history.json")).unwrap_or_default();
        Self { entries: serde_json::from_str(&text).unwrap_or_default() }
    }

    fn save(&self) {
        let write = || -> anyhow::Result<()> {
            std::fs::create_dir_all(dir())?;
            std::fs::write(dir().join("history.json"), serde_json::to_string(&self.entries)?)?;
            Ok(())
        };
        if let Err(e) = write() {
            eprintln!("cannot save the history: {e:#}");
        }
    }

    pub fn add(&mut self, text: &str, training_id: u64) {
        self.entries.insert(0, Entry { time: now(), text: text.to_owned(), training_id });
        self.entries.truncate(LIMIT);
        self.save();
    }

    pub fn remove(&mut self, index: usize) {
        self.entries.remove(index);
        self.save();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.save();
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn ago(time: u64) -> String {
    match now().saturating_sub(time) {
        0..60 => "just now".into(),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86_400 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}
