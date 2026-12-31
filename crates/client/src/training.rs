//! What was said and what was written, saved on this computer to train a custom
//! model. Text only, never audio. docs/TRAINING.md describes the fields.

use crate::claude::{Opinion, Verdict};
use crate::settings::data_dir;
use anyhow::Result;
use common::{DictateRequest, DictateResponse};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FILE: &str = "dictations.jsonl";

/// Only strings, numbers and booleans: dataset loaders guess the type of a
/// column from its values and stumble over nulls and empty lists.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sample {
    /// Milliseconds since 1970, so it doubles as the time.
    pub id: u64,
    /// The words said.
    pub transcription: String,
    /// The text wanted.
    pub output: String,
    /// The two fields above were checked and are right.
    pub reviewed: bool,
    /// "you" or a Claude model. If set while `reviewed` is false, Claude was
    /// not sure and a person has to decide.
    pub reviewed_by: String,
    pub review_note: String,
    /// What the models said, before any correction.
    pub model_transcription: String,
    pub model_output: String,
    pub speech_model: String,
    /// Empty if no language model touched the text.
    pub language_model: String,
    pub language: String,
    pub mode: String,
    pub cleanup: String,
    pub target_language: String,
    pub selection: String,
    pub app: String,
    pub style: String,
    /// One entry per line.
    pub dictionary: String,
}

impl Sample {
    pub fn is_unseen(&self) -> bool {
        !self.reviewed && self.reviewed_by.is_empty()
    }
}

pub struct Training {
    dir: PathBuf,
    /// Oldest first, like the file.
    pub samples: Vec<Sample>,
}

impl Default for Training {
    fn default() -> Self {
        Self::load(&data_dir().join("training"))
    }
}

pub fn new_id() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Training {
    fn load(dir: &Path) -> Self {
        let text = fs::read_to_string(dir.join(FILE)).unwrap_or_default();
        let samples = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        Self { dir: dir.to_owned(), samples }
    }

    pub fn add(&mut self, id: u64, request: &DictateRequest, response: &DictateResponse) -> Result<()> {
        let name = |value: serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        let sample = Sample {
            id,
            transcription: response.raw.clone(),
            output: response.text.clone(),
            reviewed: false,
            reviewed_by: String::new(),
            review_note: String::new(),
            model_transcription: response.raw.clone(),
            model_output: response.text.clone(),
            speech_model: response.speech_model.clone(),
            language_model: response.language_model.clone(),
            language: response.language.clone().unwrap_or_default(),
            mode: name(serde_json::to_value(request.mode)?),
            cleanup: name(serde_json::to_value(request.cleanup)?),
            target_language: request.target_language.clone(),
            selection: request.selection.clone(),
            app: request.app.clone(),
            style: request.style.clone(),
            dictionary: request.dictionary.join("\n"),
        };
        fs::create_dir_all(&self.dir)?;
        let line = serde_json::to_string(&sample)? + "\n";
        OpenOptions::new().create(true).append(true).open(self.dir.join(FILE))?.write_all(line.as_bytes())?;
        self.samples.push(sample);
        Ok(())
    }

    pub fn review(&mut self, id: u64, transcription: &str, output: &str) -> Result<()> {
        let Some(sample) = self.samples.iter_mut().find(|s| s.id == id) else { return Ok(()) };
        sample.transcription = transcription.trim().to_owned();
        sample.output = output.trim().to_owned();
        sample.reviewed = true;
        sample.reviewed_by = "you".into();
        sample.review_note.clear();
        self.save()
    }

    /// What neither a person nor Claude has looked at.
    pub fn unseen(&self) -> Vec<Sample> {
        self.samples.iter().filter(|s| s.is_unseen()).cloned().collect()
    }

    /// Takes over Claude's review and returns the verdicts that were used.
    pub fn apply(&mut self, opinions: &[Opinion], reviewer: &str) -> Result<Vec<Verdict>> {
        let mut used = Vec::new();
        for opinion in opinions {
            // Skips what the user reviewed or deleted in the meantime.
            let Some(sample) = self.samples.iter_mut().find(|s| s.is_unseen() && s.id.to_string() == opinion.id) else {
                continue;
            };
            let (transcription, output) = (opinion.transcription.trim(), opinion.output.trim());
            if opinion.verdict == Verdict::Corrected {
                if transcription.is_empty() || output.is_empty() {
                    continue;
                }
                sample.transcription = transcription.to_owned();
                sample.output = output.to_owned();
            }
            sample.reviewed = opinion.verdict != Verdict::Unsure;
            sample.reviewed_by = reviewer.to_owned();
            sample.review_note = opinion.note.trim().to_owned();
            used.push(opinion.verdict);
        }
        self.save()?;
        Ok(used)
    }

    pub fn remove(&mut self, id: u64) -> Result<()> {
        let before = self.samples.len();
        self.samples.retain(|s| s.id != id);
        if self.samples.len() == before {
            return Ok(());
        }
        self.save()
    }

    pub fn clear(&mut self) -> Result<()> {
        self.samples.clear();
        self.save()
    }

    /// Replaces the file in one step, so a crash never leaves half of it.
    fn save(&self) -> Result<()> {
        let mut text = String::new();
        for sample in &self.samples {
            text += &serde_json::to_string(sample)?;
            text.push('\n');
        }
        let new = self.dir.join("dictations.new");
        fs::write(&new, text)?;
        Ok(fs::rename(new, self.dir.join(FILE))?)
    }

    pub fn open_folder(&self) {
        let program = if cfg!(windows) {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if let Err(e) = std::process::Command::new(program).arg(&self.dir).spawn() {
            eprintln!("cannot open {}: {e}", self.dir.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_survive_a_restart_and_can_be_corrected_and_deleted() {
        let dir = std::env::temp_dir().join(format!("typeless-training-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut training = Training::load(&dir);
        let response = DictateResponse { raw: "olá\nmundo".into(), text: "Olá, mundo.".into(), ..Default::default() };
        for id in [1, 2] {
            training.add(id, &DictateRequest::default(), &response).unwrap();
        }
        training.review(1, " oi mundo ", "Oi, mundo.").unwrap();
        training.remove(2).unwrap();
        training.remove(3).unwrap();

        let mut training = Training::load(&dir);
        let [sample] = training.samples.as_slice() else { panic!("{:?}", training.samples) };
        assert_eq!((sample.transcription.as_str(), sample.model_transcription.as_str()), ("oi mundo", "olá\nmundo"));
        assert!(sample.reviewed && sample.mode == "dictate" && sample.cleanup == "smart");

        for id in [4, 5, 6, 7] {
            training.add(id, &DictateRequest::default(), &response).unwrap();
        }
        training.review(7, "mine", "Mine.").unwrap();
        let opinion = |id: u64, verdict, text: &str| Opinion {
            id: id.to_string(),
            verdict,
            transcription: text.into(),
            output: text.into(),
            note: "why".into(),
        };
        let opinions = [
            opinion(4, Verdict::Corrected, "better"),
            opinion(5, Verdict::Unsure, "guess"),
            opinion(6, Verdict::Corrected, ""),
            opinion(7, Verdict::Corrected, "not mine"),
            opinion(99, Verdict::Correct, "deleted"),
        ];
        assert_eq!(training.apply(&opinions, "claude-x").unwrap(), [Verdict::Corrected, Verdict::Unsure]);
        let get = |id| training.samples.iter().find(|s| s.id == id).unwrap();
        assert!(get(4).reviewed && get(4).output == "better" && get(4).reviewed_by == "claude-x");
        assert!(!get(5).reviewed && get(5).output == "Olá, mundo." && !get(5).is_unseen());
        assert!(get(7).output == "Mine." && get(7).reviewed_by == "you");
        assert_eq!(training.unseen().iter().map(|s| s.id).collect::<Vec<_>>(), [6]);

        training.clear().unwrap();
        assert!(Training::load(&dir).samples.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
