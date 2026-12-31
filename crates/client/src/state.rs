//! State shared between the hotkey thread, the controller and the UI.

use crate::claude::Claude;
use crate::history::History;
use crate::local::Local;
use crate::settings::Settings;
use crate::training::Training;
use common::Mode;
use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

#[derive(Debug, Clone, Default)]
pub enum Phase {
    #[default]
    Idle,
    Recording {
        mode: Mode,
        since: Instant,
    },
    Working,
    Notice {
        text: String,
        until: Instant,
    },
}

#[derive(Default)]
pub struct Shared {
    settings: RwLock<Settings>,
    phase: Mutex<Phase>,
    context: OnceLock<egui::Context>,
    hotkey_error: Mutex<Option<String>>,
    /// Loudness of the running recording, as f32 bits.
    pub level: Arc<AtomicU32>,
    /// True while any modifier key is physically down.
    pub keys_held: AtomicBool,
    pub open_settings: AtomicBool,
    /// Text for the answer card.
    pub answer: Mutex<Option<String>>,
    pub history: Mutex<History>,
    /// Set when a dictation failed and its audio can still be retried.
    pub can_retry: AtomicBool,
    pub local: Local,
    pub training: Mutex<Training>,
    pub claude: Claude,
}

impl Shared {
    pub fn new(settings: Settings) -> Self {
        let history = Mutex::new(History::load());
        Self { settings: RwLock::new(settings), history, ..Default::default() }
    }

    pub fn attach(&self, context: egui::Context) {
        let _ = self.context.set(context);
    }

    pub fn repaint(&self) {
        if let Some(context) = self.context.get() {
            context.request_repaint();
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    pub fn update_settings(&self, new: Settings) {
        if let Err(e) = new.save() {
            eprintln!("cannot save the settings: {e:#}");
        }
        *self.settings.write().unwrap() = new;
    }

    pub fn phase(&self) -> Phase {
        self.phase.lock().unwrap().clone()
    }

    pub fn set_phase(&self, phase: Phase) {
        *self.phase.lock().unwrap() = phase;
        self.repaint();
    }

    pub fn hotkey_error(&self) -> Option<String> {
        self.hotkey_error.lock().unwrap().clone()
    }

    pub fn set_hotkey_error(&self, error: Option<String>) {
        *self.hotkey_error.lock().unwrap() = error;
        self.repaint();
    }
}
