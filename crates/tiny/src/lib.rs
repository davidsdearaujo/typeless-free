//! TinyASR: a small CPU-only recognizer, separate from transcribe.cpp.
//! It recognizes exactly one language per clip, so the caller has to pick it.

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use std::fs::File;
use std::io::Read;
use tinyasr::{lid, Files, Models, Transcription, DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE};

/// Where the models live on Hugging Face.
pub const REPO: &str = "TelegramMessenger/TinyASR";
pub const VAD_FILE: &str = "models/silero_vad.onnx.gz";
pub const DETECTOR_FILE: &str = "models/tinylid.bin.gz";

/// More threads barely help a model this small.
const MAX_THREADS: usize = 4;
/// Quiet recordings are raised to this peak, or the voice detector takes them for silence.
const PEAK: f32 = 0.5;
const MAX_GAIN: f32 = 100.0;

pub struct Tiny(Models);

impl Tiny {
    /// Its models have their own file format, always gzipped.
    pub fn handles(path: &str) -> bool {
        path.ends_with(".tzf.gz")
    }

    pub fn load(model: &str, vad: Option<&str>) -> Result<Self> {
        let vad = unzip(vad.context("the voice detector is missing")?)?;
        let mut models = Models::load(Files { asr: &unzip(model)?, vad: &vad }).map_err(|e| anyhow!(e))?;
        models.set_threads(threads());
        Ok(Self(models))
    }

    /// Plain language codes: "uz", not "uz-Latn".
    pub fn languages(&self) -> Vec<String> {
        let mut codes: Vec<String> = self.0.langs().iter().map(|l| plain(l).to_owned()).collect();
        codes.dedup();
        codes
    }

    pub fn run(&self, pcm: &[f32], language: &str, vocabulary: &[String]) -> Result<String> {
        if !self.languages().iter().any(|l| l == language) {
            bail!(
                "this TinyASR model does not know the language \"{language}\", only {}. Pick another speech model for it on the server's page",
                self.languages().join(", ")
            );
        }
        let gain = gain(pcm);
        let text = self.transcribe(pcm, gain, language, vocabulary)?;
        if text.is_empty() && gain > 1.0 {
            // Rarely, the detector only hears the original level.
            return self.transcribe(pcm, 1.0, language, vocabulary);
        }
        Ok(text)
    }

    fn transcribe(&self, pcm: &[f32], gain: f32, language: &str, vocabulary: &[String]) -> Result<String> {
        let mut run = Transcription::new(&self.0, language, DEFAULT_BEAM).map_err(|e| anyhow!(e))?;
        let phrases: Vec<&str> = vocabulary.iter().map(String::as_str).collect();
        run.set_context_phrases(&phrases, DEFAULT_CONTEXT_SCORE);
        run.push(&amplify(pcm, gain));
        run.finish();
        let mut text = String::new();
        for word in run.flatten() {
            if !text.is_empty() && !word.join {
                text.push(' ');
            }
            text += &word.text;
        }
        Ok(text)
    }
}

/// Tells which language is spoken.
pub struct Detector(lid::Model);

impl Detector {
    pub fn load(model: &str, vad: &str) -> Result<Self> {
        let mut model = lid::Model::from_bytes(&unzip(model)?).map_err(|e| anyhow!(e))?;
        model.set_vad(&unzip(vad)?).map_err(|e| anyhow!(e))?;
        model.set_threads(threads());
        Ok(Self(model))
    }

    /// The likeliest of `allowed`, or `None` without speech.
    pub fn detect(&self, pcm: &[f32], allowed: &[&str]) -> Option<String> {
        self.0.detect(&amplify(pcm, gain(pcm)), allowed).map(|(language, _)| language)
    }
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS))
}

fn gain(pcm: &[f32]) -> f32 {
    let peak = pcm.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    (PEAK / peak.max(f32::EPSILON)).clamp(1.0, MAX_GAIN)
}

fn amplify(pcm: &[f32], gain: f32) -> Vec<f32> {
    pcm.iter().map(|s| s * gain).collect()
}

fn plain(code: &str) -> &str {
    code.split(['-', '_']).next().unwrap_or(code)
}

fn unzip(path: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path).with_context(|| format!("opening {path}"))?;
    GzDecoder::new(file).read_to_end(&mut bytes).with_context(|| format!("unpacking {path}"))?;
    Ok(bytes)
}
