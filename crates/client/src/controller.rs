//! Turns hotkey commands into recordings, requests and inserted text.

use crate::audio::Recording;
use crate::dictate::{self, Job};
use crate::hotkey::Command;
use crate::settings::Speech;
use crate::state::{Phase, Shared};
use crate::{insert, platform, training};
use anyhow::Result;
use common::{Action, DictateRequest, Mode, SAMPLE_RATE};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The language model's context holds roughly this much speech.
const MAX_RECORDING: Duration = Duration::from_secs(10 * 60);
const MIN_SAMPLES: usize = SAMPLE_RATE as usize / 4;

struct Active {
    recording: Recording,
    mode: Mode,
    since: Instant,
    app: String,
    online: Option<JoinHandle<bool>>,
}

pub struct Controller {
    shared: Arc<Shared>,
    active: Option<Active>,
    /// Bumped to make running jobs drop their result.
    current_job: Arc<AtomicU64>,
    failed: Arc<Mutex<Option<Job>>>,
}

pub fn notice(shared: &Shared, text: impl Into<String>) {
    let text = text.into();
    let reading_time = Duration::from_millis(2500 + 45 * text.len() as u64);
    shared.set_phase(Phase::Notice { text, until: Instant::now() + reading_time });
}

impl Controller {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared, active: None, current_job: Default::default(), failed: Default::default() }
    }

    pub fn run(mut self, commands: Receiver<Command>, retries: Receiver<()>) {
        loop {
            match commands.recv_timeout(Duration::from_millis(200)) {
                Ok(Command::Start(mode)) => self.start(mode),
                Ok(Command::SetMode(mode)) => self.set_mode(mode),
                Ok(Command::Stop) => self.stop(),
                Ok(Command::Cancel) => self.cancel(),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.active.as_ref().is_some_and(|a| a.since.elapsed() > MAX_RECORDING) {
                self.stop();
            }
            if retries.try_recv().is_ok() {
                if let Some(job) = self.failed.lock().unwrap().take() {
                    // The original cursor position is long gone, so show the result instead.
                    self.spawn(job, true);
                }
            }
        }
    }

    fn start(&mut self, mode: Mode) {
        self.active = None;
        let settings = self.shared.settings();
        if settings.speech == Speech::Server && settings.server.trim().is_empty() {
            self.shared.open_settings.store(true, Ordering::Relaxed);
            return notice(&self.shared, "Set the server link first");
        }
        match Recording::start(&settings.microphone, self.shared.meter.clone()) {
            Ok(recording) => {
                let since = Instant::now();
                let (app, online) = (platform::foreground_app(), dictate::probe(&settings));
                self.active = Some(Active { recording, mode, since, app, online });
                self.shared.set_phase(Phase::Recording { mode, since });
            }
            Err(e) => notice(&self.shared, format!("{e:#}")),
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        if let Some(active) = &mut self.active {
            active.mode = mode;
            self.shared.set_phase(Phase::Recording { mode, since: active.since });
        }
    }

    fn cancel(&mut self) {
        let working = matches!(self.shared.phase(), Phase::Working);
        if self.active.take().is_some() || working {
            self.current_job.fetch_add(1, Ordering::SeqCst);
            self.shared.set_phase(Phase::Idle);
        }
    }

    fn stop(&mut self) {
        let Some(active) = self.active.take() else { return };
        let microphone = active.recording.microphone.clone();
        let Some(pcm) = active.recording.finish() else {
            let text = if self.shared.meter.hearing.load(Ordering::Relaxed) {
                format!("Nothing was heard. Speak closer to {microphone}, or raise its input volume.")
            } else {
                format!("No sound from {microphone}. It may be muted in this computer's sound settings.")
            };
            return notice(&self.shared, text);
        };
        if pcm.len() < MIN_SAMPLES {
            return self.shared.set_phase(Phase::Idle);
        }
        let s = self.shared.settings();
        let request = DictateRequest {
            mode: active.mode,
            cleanup: s.cleanup,
            languages: s.languages,
            target_language: s.target_language,
            dictionary: s.dictionary,
            app: active.app,
            style: s.style,
            selection: String::new(),
            transcript: None,
        };
        self.spawn(Job { request, pcm, online: active.online }, false);
    }

    fn spawn(&self, mut job: Job, show_only: bool) {
        let id = self.current_job.fetch_add(1, Ordering::SeqCst) + 1;
        let current = self.current_job.clone();
        let (shared, failed) = (self.shared.clone(), self.failed.clone());
        shared.set_phase(Phase::Working);
        std::thread::spawn(move || {
            let is_current = || current.load(Ordering::SeqCst) == id;
            let result = process(&shared, &mut job, show_only, &is_current);
            if !is_current() {
                return;
            }
            match result {
                Ok(None) => shared.set_phase(Phase::Idle),
                Ok(Some(warning)) => notice(&shared, warning),
                Err(e) => {
                    *failed.lock().unwrap() = Some(job);
                    shared.can_retry.store(true, Ordering::Relaxed);
                    notice(&shared, format!("{e:#}. The recording is kept: open History to retry."));
                }
            }
        });
    }
}

/// Returns a message for the user, if there is one.
fn process(
    shared: &Arc<Shared>,
    job: &mut Job,
    show_only: bool,
    is_current: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    if job.request.mode == Mode::Ask && !show_only {
        job.request.selection = insert::selected_text(shared);
    }
    let settings = shared.settings();
    let response = dictate::run(shared, &settings, job)?;
    if !is_current() {
        return Ok(None);
    }
    if response.text.is_empty() {
        return Ok(Some("No speech was recognized.".into()));
    }
    let training_id = if settings.saves_training() { training::new_id() } else { 0 };
    if settings.keep_history {
        shared.history.lock().unwrap().add(&response.text, training_id);
    }
    if show_only || response.action == Action::Answer {
        *shared.answer.lock().unwrap() = Some(response.text.clone());
    } else {
        insert::insert(shared, &response.text)?;
    }
    if training_id == 0 {
        return Ok(response.warning);
    }
    // Last, so that a failed attempt that is retried is only saved once.
    let mut training = shared.training.lock().unwrap();
    let first = training.samples.is_empty();
    let saved = match training.add(training_id, &job.request, &response) {
        Err(e) => Some(format!("The text could not be saved for training: {e:#}")),
        Ok(()) if first => Some("Your text is now saved on this computer for training. See the Training tab.".into()),
        Ok(()) => None,
    };
    Ok(response.warning.or(saved))
}
