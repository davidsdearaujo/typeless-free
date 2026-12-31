//! Decides where a recording is recognized: on the server or on this computer.

use crate::api;
use crate::local::{self, Heard};
use crate::settings::{Settings, Speech};
use crate::state::Shared;
use anyhow::{anyhow, bail, Result};
use common::{apply_dictionary, parse_dictionary, Cleanup, DictateRequest, DictateResponse, Mode};
use std::sync::Arc;
use std::thread::JoinHandle;

const TINYASR: &str = "tinyasr";

pub struct Job {
    pub request: DictateRequest,
    pub pcm: Vec<i16>,
    /// Whether the server answers, checked while the user was still talking.
    pub online: Option<JoinHandle<bool>>,
}

/// Starts checking for the server, if there is an alternative to it.
pub fn probe(settings: &Settings) -> Option<JoinHandle<bool>> {
    let settings = settings.clone();
    (settings.speech != Speech::Server).then(|| std::thread::spawn(move || api::reachable(&settings)))
}

pub fn run(shared: &Arc<Shared>, settings: &Settings, job: &mut Job) -> Result<DictateResponse> {
    let online = job.online.take().is_none_or(|probe| probe.join().unwrap_or(true));
    let ask_server = |request: &DictateRequest, pcm: &[i16]| {
        if online {
            api::dictate(settings, request, pcm)
        } else {
            Err(api::unreachable(settings))
        }
    };
    let (aliases, spellings) = parse_dictionary(&job.request.dictionary);
    let here = || local::transcribe(shared, settings, &job.pcm, &spellings);
    let plain = |heard: Heard, warning: Option<String>| {
        let text = apply_dictionary(&heard.text, &aliases);
        let (language, speech_model) = (Some(heard.language), TINYASR.into());
        DictateResponse { raw: text.clone(), text, warning, language, speech_model, ..Default::default() }
    };
    let dictating = job.request.mode == Mode::Dictate;

    match settings.speech {
        Speech::Server => api::dictate(settings, &job.request, &job.pcm),
        Speech::Automatic => match ask_server(&job.request, &job.pcm) {
            // Translating and answering need the server's language model anyway.
            Err(e) if dictating => match here() {
                Ok(heard) => Ok(plain(heard, Some(format!("Written on this computer. {e:#}")))),
                Err(local) => Err(anyhow!("{e:#}. {local:#}")),
            },
            result => result,
        },
        Speech::Local => {
            let heard = here()?;
            let polish = !dictating || (job.request.cleanup == Cleanup::Smart && !settings.server.trim().is_empty());
            if heard.text.is_empty() || !polish {
                return Ok(plain(heard, None));
            }
            let request = DictateRequest { transcript: Some(heard.text.clone()), ..job.request.clone() };
            let polished = ask_server(&request, &[]).and_then(|response| {
                // Older servers ignore the transcript and hear an empty recording.
                if response.raw.is_empty() {
                    bail!("The server needs an update");
                }
                let (language, speech_model) = (Some(heard.language.clone()), TINYASR.into());
                Ok(DictateResponse { language, speech_model, ..response })
            });
            match polished {
                Err(e) if dictating => Ok(plain(heard, Some(format!("Not cleaned up. {e:#}")))),
                result => result,
            }
        }
    }
}
