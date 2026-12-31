//! Server state: configuration, plus one supervised worker per engine.

use crate::catalog::{self, resolve};
use crate::worker::{Engine, Worker};
use anyhow::{bail, Context, Result};
use common::{LlmConfig, SttConfig, WorkerReply};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

/// Enough for roughly fifteen minutes of speech, in and out.
const CONTEXT_TOKENS: u32 = 8192;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub speech_model: String,
    /// Language code -> model, for languages that should not use `speech_model`.
    pub speech_by_language: BTreeMap<String, String>,
    /// "off" disables the language model.
    pub language_model: String,
    pub cpu_only: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            speech_model: catalog::DEFAULT_SPEECH.into(),
            speech_by_language: BTreeMap::new(),
            language_model: catalog::DEFAULT_LANGUAGE.into(),
            cpu_only: false,
        }
    }
}

impl Config {
    fn validate(&self) -> Result<()> {
        for id in std::iter::once(&self.speech_model).chain(self.speech_by_language.values()) {
            resolve(id).with_context(|| format!("unknown speech model \"{id}\""))?;
        }
        if self.language_model != catalog::OFF {
            resolve(&self.language_model)
                .with_context(|| format!("unknown language model \"{}\"", self.language_model))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    #[default]
    Off,
    Downloading {
        file: String,
        done: u64,
        total: u64,
    },
    Loading,
    Ready {
        device: String,
        warning: Option<String>,
    },
    Failed {
        error: String,
    },
}

#[derive(Default)]
struct Slot {
    worker: Mutex<Option<Worker>>,
    status: RwLock<Status>,
    /// Held while (re)loading so that reloads run one after another.
    loading: Mutex<()>,
}

pub struct App {
    pub data: PathBuf,
    pub token: Option<String>,
    pub port: u16,
    config: RwLock<Config>,
    speech: Slot,
    language: Slot,
}

impl App {
    pub fn new(data: PathBuf, port: u16, token: Option<String>) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data)?;
        let config = match std::fs::read_to_string(data.join("server.json")) {
            Ok(text) => serde_json::from_str(&text).context("server.json is not valid")?,
            Err(_) => Config::default(),
        };
        config.validate()?;
        let app = Arc::new(Self {
            data,
            token,
            port,
            config: RwLock::new(config),
            speech: Slot::default(),
            language: Slot::default(),
        });
        app.reload(Engine::Speech);
        app.reload(Engine::Language);
        Ok(app)
    }

    pub fn config(&self) -> Config {
        self.config.read().unwrap().clone()
    }

    pub fn status(&self, engine: Engine) -> Status {
        self.slot(engine).status.read().unwrap().clone()
    }

    pub fn set_config(self: &Arc<Self>, new: Config) -> Result<()> {
        new.validate()?;
        let old = std::mem::replace(&mut *self.config.write().unwrap(), new.clone());
        std::fs::write(self.data.join("server.json"), serde_json::to_string_pretty(&new)?)?;
        for engine in [Engine::Speech, Engine::Language] {
            let failed = matches!(self.status(engine), Status::Failed { .. });
            if wanted(&old, engine) != wanted(&new, engine) || failed {
                self.reload(engine);
            }
        }
        Ok(())
    }

    fn slot(&self, engine: Engine) -> &Slot {
        match engine {
            Engine::Speech => &self.speech,
            Engine::Language => &self.language,
        }
    }

    fn set_status(&self, engine: Engine, status: Status) {
        *self.slot(engine).status.write().unwrap() = status;
    }

    /// Downloads and loads whatever the configuration asks for, in the background.
    fn reload(self: &Arc<Self>, engine: Engine) {
        let app = self.clone();
        std::thread::spawn(move || {
            let slot = app.slot(engine);
            let _turn = slot.loading.lock().unwrap();
            let config = app.config();
            if engine == Engine::Language && config.language_model == catalog::OFF {
                *slot.worker.lock().unwrap() = None;
                return app.set_status(engine, Status::Off);
            }
            app.set_status(engine, Status::Loading);
            match app.load(engine, &config) {
                Ok((mut worker, warning)) => {
                    if engine == Engine::Language {
                        let _ = worker.call(&crate::dictate::warm_up_request(), &[]);
                    }
                    let device = worker.device.clone();
                    println!("{engine:?} model ready on {device}");
                    *slot.worker.lock().unwrap() = Some(worker);
                    app.set_status(engine, Status::Ready { device, warning });
                }
                // The configuration changed meanwhile; the next reload takes over.
                Err(e) if e.is::<hub::Cancelled>() => {}
                Err(e) => {
                    eprintln!("{engine:?} model failed: {e:#}");
                    app.set_status(engine, Status::Failed { error: format!("{e:#}") });
                }
            }
        });
    }

    fn load(&self, engine: Engine, config: &Config) -> Result<(Worker, Option<String>)> {
        // Free the previous model's memory before loading the next one.
        let start = |cpu: bool| -> Result<Worker> {
            match engine {
                Engine::Speech => Worker::start(engine, &self.data, &self.speech_config(config, cpu)?),
                Engine::Language => {
                    let model = self.download(engine, config, &config.language_model)?;
                    let llm = LlmConfig { model, cpu, context: CONTEXT_TOKENS };
                    self.set_status(engine, Status::Loading);
                    Worker::start(engine, &self.data, &llm)
                }
            }
        };
        *self.slot(engine).worker.lock().unwrap() = None;
        match start(config.cpu_only) {
            Ok(worker) => Ok((worker, None)),
            Err(e) if config.cpu_only || e.is::<hub::Cancelled>() => Err(e),
            Err(gpu) => match start(true) {
                Ok(worker) => Ok((worker, Some(format!("Running on the CPU because the GPU failed: {gpu:#}")))),
                Err(_) => Err(gpu),
            },
        }
    }

    fn speech_config(&self, config: &Config, cpu: bool) -> Result<SttConfig> {
        let engine = Engine::Speech;
        let default_model = self.download(engine, config, &config.speech_model)?;
        let by_language = config
            .speech_by_language
            .iter()
            .map(|(language, id)| Ok((language.clone(), self.download(engine, config, id)?)))
            .collect::<Result<_>>()?;
        let (repo, file) = catalog::LANGID;
        let langid_model = Some(self.download_file(engine, config, repo, file)?);
        let vad_model = if std::iter::once(&config.speech_model)
            .chain(config.speech_by_language.values())
            .any(|id| catalog::is_tinyasr(id))
        {
            Some(self.download_file(engine, config, tiny::REPO, tiny::VAD_FILE)?)
        } else {
            None
        };
        self.set_status(engine, Status::Loading);
        Ok(SttConfig { default_model, by_language, langid_model, vad_model, cpu })
    }

    fn download(&self, engine: Engine, config: &Config, id: &str) -> Result<String> {
        let (repo, file) = resolve(id).context("unknown model")?;
        self.download_file(engine, config, &repo, &file)
    }

    fn download_file(&self, engine: Engine, config: &Config, repo: &str, file: &str) -> Result<String> {
        let mut progress = |done, total| {
            self.set_status(engine, Status::Downloading { file: file.into(), done, total });
            wanted(&self.config(), engine) == wanted(config, engine)
        };
        let path = hub::fetch(&self.data.join("models"), repo, file, &mut progress)?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// Sends a request to a worker, restarting it once if it has died.
    pub fn call(self: &Arc<Self>, engine: Engine, request: &impl Serialize, payload: &[u8]) -> Result<WorkerReply> {
        let slot = self.slot(engine);
        for attempt in 0..2 {
            let mut guard = slot.worker.lock().unwrap();
            let Some(worker) = guard.as_mut() else {
                match self.status(engine) {
                    Status::Downloading { done, total, .. } => {
                        bail!("the server is still downloading its model ({}%)", done * 100 / total.max(1))
                    }
                    Status::Off if engine == Engine::Language => {
                        bail!("the language model is switched off on the server")
                    }
                    Status::Failed { error } => bail!("the model failed to load: {error}"),
                    _ => bail!("the server is still loading its model"),
                }
            };
            match worker.call(request, payload) {
                Ok(WorkerReply { error: Some(e), .. }) => bail!(e),
                Ok(reply) => return Ok(reply),
                Err(e) => {
                    eprintln!("{engine:?} worker crashed: {e:#}");
                    *guard = None;
                    drop(guard);
                    if attempt == 1 {
                        self.reload(engine);
                        return Err(e);
                    }
                    let _turn = slot.loading.lock().unwrap();
                    if slot.worker.lock().unwrap().is_none() {
                        self.set_status(engine, Status::Loading);
                        let (worker, warning) = self.load(engine, &self.config()).inspect_err(|e| {
                            self.set_status(engine, Status::Failed { error: format!("{e:#}") });
                        })?;
                        self.set_status(engine, Status::Ready { device: worker.device.clone(), warning });
                        *slot.worker.lock().unwrap() = Some(worker);
                    }
                }
            }
        }
        unreachable!()
    }
}

/// The part of the configuration that matters to one engine.
fn wanted(config: &Config, engine: Engine) -> impl PartialEq + 'static {
    match engine {
        Engine::Speech => (config.cpu_only, config.speech_model.clone(), config.speech_by_language.clone()),
        Engine::Language => (config.cpu_only, config.language_model.clone(), BTreeMap::new()),
    }
}
