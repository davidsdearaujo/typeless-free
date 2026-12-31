//! Speech recognition on this computer, with TinyASR.

use crate::settings::{data_dir, Settings, Speech};
use crate::state::Shared;
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tiny::{Detector, Tiny, DETECTOR_FILE, REPO, VAD_FILE};

/// Model files and the languages each one knows. Together they cover every
/// language offered in the settings.
const PACKS: [(&str, &[&str]); 2] =
    [("models/en-es-it-pt.tzf.gz", &["en", "es", "it", "pt"]), ("models/fr-de.tzf.gz", &["fr", "de"])];

/// How long to wait for the network before trying to download again.
const RETRY: Duration = Duration::from_secs(15);
pub const OFFLINE: &str = "No connection to Hugging Face. TinyASR will download when you are back online.";

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Status {
    #[default]
    Off,
    /// Percent.
    Downloading(u64),
    /// No network. Tries again by itself.
    Offline,
    Ready,
    Failed(String),
}

#[derive(Default)]
pub struct Local {
    status: Mutex<Status>,
    downloading: AtomicBool,
    /// Cuts the wait for the network short. Goes with `status`.
    retry: Condvar,
    /// Loaded on first use, which takes a fraction of a second.
    engine: Mutex<Engine>,
}

#[derive(Default)]
struct Engine {
    detector: Option<Detector>,
    packs: BTreeMap<&'static str, Tiny>,
}

impl Local {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
}

fn models() -> PathBuf {
    data_dir().join("models")
}

fn path(file: &str) -> String {
    hub::path(&models(), REPO, file).to_string_lossy().into_owned()
}

/// The languages to consider. Not choosing any means all of them.
fn languages(settings: &Settings) -> Vec<&'static str> {
    let known = PACKS.iter().flat_map(|(_, languages)| languages.iter().copied());
    known.filter(|l| settings.languages.is_empty() || settings.languages.iter().any(|s| s == l)).collect()
}

fn files(settings: &Settings) -> Vec<&'static str> {
    let wanted = languages(settings);
    let packs = PACKS.iter().filter(|(_, known)| known.iter().any(|l| wanted.contains(l))).map(|(file, _)| *file);
    [VAD_FILE, DETECTOR_FILE].into_iter().chain(packs).collect()
}

fn missing(settings: &Settings) -> Vec<&'static str> {
    files(settings).into_iter().filter(|f| !std::path::Path::new(&path(f)).exists()).collect()
}

/// Downloads what the settings ask for, in the background. Cheap to call again,
/// which also retries right away if the network was down.
pub fn prepare(shared: &Arc<Shared>) {
    let local = &shared.local;
    let settings = shared.settings();
    let set = |status| {
        *shared.local.status.lock().unwrap() = status;
        shared.repaint();
    };
    if settings.speech == Speech::Server {
        // Free the memory, unless a dictation is using it right now.
        if let Ok(mut engine) = local.engine.try_lock() {
            *engine = Engine::default();
        }
        return set(Status::Off);
    }
    if missing(&settings).is_empty() {
        return set(Status::Ready);
    }
    if local.downloading.swap(true, Ordering::SeqCst) {
        let mut status = local.status.lock().unwrap();
        if *status == Status::Offline {
            *status = Status::Downloading(0);
            local.retry.notify_all();
        }
        return;
    }
    // Retries nobody asked for stay quiet until they get somewhere.
    if local.status() != Status::Offline {
        set(Status::Downloading(0));
    }
    let shared = shared.clone();
    std::thread::spawn(move || {
        let result = missing(&settings).into_iter().try_for_each(|file| {
            let mut progress = |done: u64, total: u64| {
                *shared.local.status.lock().unwrap() = Status::Downloading(done * 100 / total.max(1));
                shared.repaint();
                shared.settings().speech != Speech::Server
            };
            hub::fetch(&models(), REPO, file, &mut progress).map(|_| ())
        });
        let local = &shared.local;
        let offline = result.as_ref().is_err_and(hub::is_offline);
        if offline && shared.settings().speech != Speech::Server {
            let mut status = local.status.lock().unwrap();
            *status = Status::Offline;
            shared.repaint();
            drop(local.retry.wait_timeout(status, RETRY));
        }
        local.downloading.store(false, Ordering::SeqCst);
        match result {
            Err(e) if !offline && !e.is::<hub::Cancelled>() => {
                *local.status.lock().unwrap() = Status::Failed(format!("{e:#}"));
                shared.repaint();
            }
            // The settings may have changed meanwhile, so look again.
            _ => prepare(&shared),
        }
    });
}

pub struct Heard {
    pub text: String,
    pub language: String,
}

pub fn transcribe(shared: &Arc<Shared>, settings: &Settings, pcm: &[i16], vocabulary: &[String]) -> Result<Heard> {
    if !missing(settings).is_empty() {
        let before = shared.local.status();
        prepare(shared);
        match before {
            Status::Failed(e) => bail!("TinyASR could not be downloaded ({e}), trying again"),
            Status::Offline => bail!(OFFLINE),
            Status::Downloading(percent) => bail!("TinyASR is still downloading ({percent}%)"),
            _ => bail!("TinyASR is still downloading"),
        }
    }
    let pcm: Vec<f32> = pcm.iter().map(|s| *s as f32 / 32768.0).collect();
    let allowed = languages(settings);
    let mut engine = shared.local.engine.lock().unwrap_or_else(|e| e.into_inner());
    let language = match allowed.as_slice() {
        [] => bail!("TinyASR does not know any of the languages in the settings"),
        [only] => only.to_string(),
        _ => {
            if engine.detector.is_none() {
                engine.detector = Some(Detector::load(&path(DETECTOR_FILE), &path(VAD_FILE))?);
            }
            let detector = engine.detector.as_ref().unwrap();
            // The language only stays unknown when nobody spoke.
            detector.detect(&pcm, &allowed).unwrap_or_else(|| allowed[0].to_owned())
        }
    };
    let (file, _) = PACKS.iter().find(|(_, known)| known.contains(&language.as_str())).expect("a language we offered");
    if !engine.packs.contains_key(file) {
        engine.packs.insert(file, Tiny::load(&path(file), Some(&path(VAD_FILE)))?);
    }
    let text = engine.packs[file].run(&pcm, &language, vocabulary)?.trim().to_owned();
    Ok(Heard { text, language })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::LANGUAGES;

    fn speaking(languages: &[&str]) -> Settings {
        Settings { languages: languages.iter().map(|l| l.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn only_the_needed_packs_are_downloaded() {
        let packs = |l: &[&str]| files(&speaking(l))[2..].to_vec();
        assert_eq!(packs(&["en", "pt"]), [PACKS[0].0]);
        assert_eq!(packs(&["de"]), [PACKS[1].0]);
        assert_eq!(packs(&[]).len(), 2);
        assert!(LANGUAGES.iter().all(|(code, _)| languages(&speaking(&[])).contains(code)));
    }
}
