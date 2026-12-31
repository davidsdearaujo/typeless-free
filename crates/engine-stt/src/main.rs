//! Speech-to-text worker. Speaks the framing in `common` over stdin/stdout.

use anyhow::{Context, Result};
use common::{pcm_from_bytes, read_msg, write_msg, Ready, SttConfig, SttRequest, WorkerReply, SAMPLE_RATE};
use std::collections::BTreeMap;
use std::io::{BufReader, Read};
use tiny::Tiny;
use transcribe_cpp::{
    Backend, Feature, LangIdOptions, LangIdSession, Model, ModelOptions, RunOptions, Session, TranscriptStyle,
};

/// Below this, forcing the detected language beats the model's own detection.
/// Above it, leaving the language open handles mid-sentence switches better.
const AUTO_LANGUAGE_MIN_SECONDS: usize = 4;

enum Speech {
    Transcribe { session: Session, model: Model },
    Tiny(Box<Tiny>),
}

struct Engine {
    /// Loaded models by path, so languages sharing a file share the weights.
    models: BTreeMap<String, Speech>,
    config: SttConfig,
    langid: Option<LangIdSession>,
}

impl Engine {
    fn load(config: SttConfig) -> Result<Self> {
        let options =
            ModelOptions { backend: if config.cpu { Backend::Cpu } else { Backend::Auto }, ..Default::default() };
        let mut models = BTreeMap::new();
        for path in std::iter::once(&config.default_model).chain(config.by_language.values()) {
            if !models.contains_key(path) {
                let speech = if Tiny::handles(path) {
                    Speech::Tiny(Box::new(Tiny::load(path, config.vad_model.as_deref())?))
                } else {
                    let model = Model::load_with(path, &options).with_context(|| format!("loading {path}"))?;
                    Speech::Transcribe { session: model.session()?, model }
                };
                models.insert(path.clone(), speech);
            }
        }
        // Tiny model: the CPU is fast enough and keeps VRAM free.
        let cpu = ModelOptions { backend: Backend::Cpu, ..Default::default() };
        let langid = match &config.langid_model {
            Some(path) => Some(Model::load_with(path, &cpu)?.langid_session()?),
            None => None,
        };
        Ok(Self { models, config, langid })
    }

    fn device(&self) -> String {
        let Speech::Transcribe { model, .. } = &self.models[&self.config.default_model] else {
            return "CPU".into();
        };
        match model.device() {
            Ok(d) if !d.description.is_empty() => format!("{} ({})", d.description, d.kind),
            _ => model.backend(),
        }
    }

    fn detect(&mut self, pcm: &[f32], allowed: &[String]) -> Option<String> {
        let options = LangIdOptions { allowed: Some(allowed.to_vec()) };
        match self.langid.as_mut()?.run(pcm, &options) {
            Ok(r) => r.candidates.into_iter().max_by(|a, b| a.p.total_cmp(&b.p)).map(|c| c.code),
            Err(e) => {
                eprintln!("language detection failed: {e}");
                None
            }
        }
    }

    fn path_for(&self, language: &str) -> &String {
        self.config.by_language.get(language).unwrap_or(&self.config.default_model)
    }

    fn run(&mut self, req: &SttRequest, pcm: &[f32]) -> Result<WorkerReply> {
        let language = match req.languages.as_slice() {
            [] => None,
            [only] => Some(only.clone()),
            many => self.detect(pcm, many),
        };
        let path = language.as_deref().map_or(&self.config.default_model, |l| self.path_for(l)).clone();

        if let Speech::Tiny(tiny) = &self.models[&path] {
            let known = tiny.languages();
            // This engine cannot leave the language open.
            let language = language
                .or_else(|| req.languages.first().cloned())
                .or_else(|| self.detect(pcm, &known))
                .unwrap_or_else(|| known[0].clone());
            let Speech::Tiny(tiny) = &self.models[&path] else { unreachable!() };
            let text = tiny.run(pcm, &language, &req.vocabulary)?;
            return Ok(WorkerReply { text, language: Some(language), error: None });
        }

        let same_model = req.languages.iter().all(|l| *self.path_for(l) == path);
        let long_enough = pcm.len() >= AUTO_LANGUAGE_MIN_SECONDS * SAMPLE_RATE as usize;
        let leave_open = req.languages.len() > 1 && same_model && long_enough;

        let Some(Speech::Transcribe { session, model }) = self.models.get_mut(&path) else { unreachable!() };
        let mut options =
            RunOptions { language: if leave_open { None } else { language.clone() }, ..Default::default() };
        if model.supports(Feature::TranscriptStyle) {
            options.transcript_style = if req.clean { TranscriptStyle::Clean } else { TranscriptStyle::Verbatim };
        }
        if model.supports(Feature::Vocabulary) {
            options.vocabulary = req.vocabulary.clone();
        }
        let out = session.run(pcm, &options)?;
        Ok(WorkerReply { text: out.text.trim().to_owned(), language: out.language.or(language), error: None })
    }
}

fn main() -> Result<()> {
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut output = std::io::stdout().lock();

    let config: SttConfig = read_msg(&mut input)?.context("no configuration received")?;
    let mut engine = match Engine::load(config) {
        Ok(e) => e,
        Err(e) => {
            write_msg(&mut output, &Ready { error: Some(format!("{e:#}")), ..Default::default() })?;
            std::process::exit(1);
        }
    };
    // The first run compiles GPU pipelines. Pay for that now, not on the first dictation.
    let warmup = SttRequest { languages: vec!["en".into()], ..Default::default() };
    if let Err(e) = engine.run(&warmup, &vec![0.0; SAMPLE_RATE as usize * 2]) {
        eprintln!("warm-up failed: {e:#}");
    }
    write_msg(&mut output, &Ready { device: engine.device(), error: None })?;

    while let Some(req) = read_msg::<SttRequest>(&mut input)? {
        let mut bytes = vec![0; req.samples * 2];
        input.read_exact(&mut bytes)?;
        let pcm: Vec<f32> = pcm_from_bytes(&bytes).into_iter().map(|s| s as f32 / 32768.0).collect();
        let reply = engine
            .run(&req, &pcm)
            .unwrap_or_else(|e| WorkerReply { error: Some(format!("{e:#}")), ..Default::default() });
        write_msg(&mut output, &reply)?;
    }
    Ok(())
}
