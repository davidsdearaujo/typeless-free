//! The recording pill (root window), the settings window and the answer card.

use crate::claude;
use crate::history::ago;
use crate::local::{self, Status};
use crate::settings::{Settings, Speech, Trigger, LANGUAGES, TARGETS};
use crate::state::{Phase, Shared};
use crate::{api, audio, platform, training};
use common::{Cleanup, Mode};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Button, CentralPanel, Color32, ComboBox, CornerRadius, FontId, Grid, Layout,
    Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui, Vec2, ViewportBuilder, ViewportCommand,
    ViewportId,
};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ACCENT: Color32 = Color32::from_rgb(5, 150, 105);
const PILL: Color32 = Color32::from_rgb(24, 26, 25);
const PILL_TEXT: Color32 = Color32::from_rgb(236, 240, 238);
const BARS: usize = 21;
const SAMPLES_PER_PAGE: usize = 50;
/// A microphone that is still silent after this long is probably muted.
const MUTED: Duration = Duration::from_secs(4);
/// Gap between the pill and the bottom of the screen.
const BOTTOM: f32 = 96.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Dictionary,
    History,
    Training,
}

/// A dictation being corrected.
#[derive(Clone)]
struct Review {
    id: u64,
    transcription: String,
    output: String,
}

pub struct App {
    shared: Arc<Shared>,
    retry: Sender<()>,
    #[cfg(not(target_os = "linux"))]
    _tray: Option<tray_icon::TrayIcon>,
    pill_size: Vec2,
    levels: [f32; BARS],
    last_level: Instant,
    settings_open: bool,
    tab: Tab,
    draft: Settings,
    new_word: String,
    review: Option<Review>,
    only_unreviewed: bool,
    samples_shown: usize,
    confirm_delete: bool,
    training_error: Option<String>,
    microphones: Vec<String>,
    autostart: bool,
    /// Result of the last connection test or search, filled in by a thread.
    connection: Arc<Mutex<Option<Connection>>>,
}

#[derive(Clone)]
enum Connection {
    Busy(&'static str),
    Ok(String),
    Found(String),
    Failed(String),
}

impl App {
    pub fn new(cc: &eframe::CreationContext, shared: Arc<Shared>, retry: Sender<()>) -> Self {
        shared.attach(cc.egui_ctx.clone());
        cc.egui_ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = vec2(8.0, 8.0);
            style.spacing.button_padding = vec2(12.0, 6.0);
            style.spacing.interact_size.y = 30.0;
            style.visuals.selection.bg_fill = ACCENT;
            style.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
            style.visuals.hyperlink_color = ACCENT;
            style.visuals.weak_text_alpha = 0.75;
            style.visuals.widgets.inactive.bg_stroke = style.visuals.widgets.noninteractive.bg_stroke;
            for w in [
                &mut style.visuals.widgets.inactive,
                &mut style.visuals.widgets.hovered,
                &mut style.visuals.widgets.active,
                &mut style.visuals.widgets.open,
                &mut style.visuals.widgets.noninteractive,
            ] {
                w.corner_radius = CornerRadius::same(7);
            }
            for font in style.text_styles.values_mut() {
                font.size *= 1.12;
            }
        });
        let draft = shared.settings();
        let first_run = !Settings::exist();
        if first_run {
            shared.update_settings(draft.clone());
        }
        let needs_server = draft.server.is_empty() && draft.speech != Speech::Local;
        let app = Self {
            #[cfg(not(target_os = "linux"))]
            _tray: tray(&shared),
            shared,
            retry,
            pill_size: Vec2::ZERO,
            levels: [0.0; BARS],
            last_level: Instant::now(),
            settings_open: false,
            tab: Tab::General,
            draft,
            new_word: String::new(),
            review: None,
            only_unreviewed: false,
            samples_shown: SAMPLES_PER_PAGE,
            confirm_delete: false,
            training_error: None,
            microphones: Vec::new(),
            autostart: false,
            connection: Default::default(),
        };
        if first_run || needs_server || !platform::accessibility_granted() || cfg!(target_os = "linux") {
            app.shared.open_settings.store(true, Ordering::Relaxed);
        }
        app
    }

    /// Sizes the pill window and places it on the screen the user is typing on.
    /// Idle means one transparent pixel: showing a hidden window again would
    /// steal the keyboard focus.
    fn place_pill(&mut self, ctx: &egui::Context, phase: &Phase) {
        let size = match phase {
            Phase::Idle => vec2(1.0, 1.0),
            Phase::Notice { .. } => vec2(460.0, 84.0),
            _ => vec2(280.0, 52.0),
        };
        if size == self.pill_size {
            return;
        }
        let corner = if let Some(screen) = platform::focused_screen() {
            let corner = pill_corner(screen.area, size * screen.scale, BOTTOM * screen.scale);
            // egui multiplies by the scale of the screen the pill is still on.
            if cfg!(windows) {
                corner / ctx.pixels_per_point()
            } else {
                corner
            }
        } else if let Some(size_of_monitor) = ctx.input(|i| i.viewport().monitor_size) {
            pill_corner(Rect::from_min_size(Pos2::ZERO, size_of_monitor), size, BOTTOM)
        } else {
            return ctx.request_repaint();
        };
        self.pill_size = size;
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(corner));
    }

    fn paint_pill(&mut self, ui: &mut Ui, phase: &Phase) {
        let area = Rect::from_min_size(Pos2::ZERO, ui.ctx().content_rect().size()).shrink(2.0);
        if matches!(phase, Phase::Idle) || area.width() < 60.0 {
            return;
        }
        let painter = ui.painter().clone();
        painter.rect_filled(area, 18.0, PILL);
        painter.rect_stroke(area, 18.0, Stroke::new(1.0, Color32::from_white_alpha(28)), egui::StrokeKind::Inside);
        let font = FontId::proportional(14.0);

        match phase {
            Phase::Recording { mode, since } => {
                let color = match mode {
                    Mode::Dictate => Color32::from_rgb(52, 211, 153),
                    Mode::Translate => Color32::from_rgb(96, 165, 250),
                    Mode::Ask => Color32::from_rgb(251, 191, 36),
                };
                if !self.shared.meter.hearing.load(Ordering::Relaxed) {
                    let muted = since.elapsed() > MUTED;
                    let text = if muted { "No sound. Is it muted?" } else { "Starting microphone…" };
                    return paint_waiting(ui, area, text, color);
                }
                if self.last_level.elapsed() > Duration::from_millis(45) {
                    self.last_level = Instant::now();
                    self.levels.rotate_left(1);
                    self.levels[BARS - 1] = f32::from_bits(self.shared.meter.level.load(Ordering::Relaxed));
                }
                for (i, level) in self.levels.iter().enumerate() {
                    let height = 3.0 + level * 25.0;
                    let center = pos2(area.left() + 20.0 + i as f32 * 5.0, area.center().y);
                    painter.rect_filled(Rect::from_center_size(center, vec2(3.0, height)), 1.5, color);
                }
                let label = match mode {
                    Mode::Dictate => "Listening".to_owned(),
                    Mode::Ask => "Ask".to_owned(),
                    Mode::Translate => {
                        let target = self.shared.settings().target_language;
                        format!("To {}", target.split(' ').next().unwrap_or_default())
                    }
                };
                painter.text(
                    pos2(area.left() + 134.0, area.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    font.clone(),
                    PILL_TEXT,
                );
                let seconds = since.elapsed().as_secs();
                let clock = format!("{}:{:02}", seconds / 60, seconds % 60);
                let dim = PILL_TEXT.gamma_multiply(0.6);
                painter.text(pos2(area.right() - 16.0, area.center().y), Align2::RIGHT_CENTER, clock, font, dim);
                ui.ctx().request_repaint_after(Duration::from_millis(45));
            }
            Phase::Working => paint_waiting(ui, area, "Writing", PILL_TEXT),
            Phase::Notice { text, until } => {
                let mut job = egui::text::LayoutJob::simple(text.clone(), font, PILL_TEXT, area.width() - 40.0);
                job.wrap.max_rows = 3;
                let galley = painter.layout_job(job);
                let corner = pos2(area.left() + 20.0, area.center().y - galley.size().y / 2.0);
                painter.galley(corner, galley, PILL_TEXT);
                ui.ctx().request_repaint_after(until.saturating_duration_since(Instant::now()));
            }
            Phase::Idle => {}
        }
    }

    // -------------------------------------------------------------- settings

    fn settings_window(&mut self, ctx: &egui::Context) {
        let builder = ViewportBuilder::default()
            .with_title("typeless-free")
            .with_icon(icon())
            .with_inner_size([560.0, 700.0])
            .with_min_inner_size([460.0, 420.0]);
        ctx.show_viewport_immediate(ViewportId::from_hash_of("settings"), builder, |ui, _| {
            if ui.input(|i| i.viewport().close_requested()) {
                self.settings_open = false;
            }
            self.settings_body(ui);
        });
        if self.draft != self.shared.settings() {
            self.shared.update_settings(self.draft.clone());
            local::prepare(&self.shared);
        }
    }

    fn settings_body(&mut self, ui: &mut Ui) {
        let fill = ui.visuals().window_fill();
        CentralPanel::default().frame(egui::Frame::new().fill(fill).inner_margin(Margin::same(20))).show(ui, |ui| {
            ui.horizontal(|ui| {
                for (tab, name) in [
                    (Tab::General, "General"),
                    (Tab::Dictionary, "Dictionary"),
                    (Tab::History, "History"),
                    (Tab::Training, "Training"),
                ] {
                    ui.selectable_value(&mut self.tab, tab, name);
                }
            });
            ui.add_space(8.0);
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.tab {
                Tab::General => self.general(ui),
                Tab::Dictionary => self.dictionary(ui),
                Tab::History => self.history(ui),
                Tab::Training => self.training(ui),
            });
        });
    }

    fn general(&mut self, ui: &mut Ui) {
        if !platform::accessibility_granted() {
            callout(ui, "macOS has to allow this app to read the shortcut key and paste text.", |ui| {
                if ui.button("Open Accessibility settings").clicked() {
                    platform::open_accessibility_settings();
                }
            });
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        } else if let Some(error) = self.shared.hotkey_error() {
            callout(ui, &format!("The shortcut key is unavailable: {error}"), |_| {});
        }

        heading(ui, "Speech recognition");
        for (value, name, detail) in [
            (Speech::Automatic, "Automatic", "The server, or this computer when that fails"),
            (Speech::Server, "Server", "Always the server. Most accurate"),
            (Speech::Local, "This computer", "Works offline, but makes more mistakes"),
        ] {
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.draft.speech, value, name);
                ui.weak(detail);
            });
        }
        match self.shared.local.status() {
            Status::Off => {}
            Status::Downloading(percent) => {
                ui.weak(format!("Downloading TinyASR to this computer ({percent}%)"));
            }
            Status::Offline => {
                ui.weak(local::OFFLINE);
                if ui.button("Try now").clicked() {
                    local::prepare(&self.shared);
                }
            }
            Status::Ready => {
                ui.weak("TinyASR is ready on this computer.");
            }
            Status::Failed(error) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("TinyASR could not be downloaded: {error}"));
                if ui.button("Try again").clicked() {
                    local::prepare(&self.shared);
                }
            }
        }
        if self.draft.speech != Speech::Local {
            self.server(ui);
        } else if self.draft.server.trim().is_empty() {
            ui.weak("Smart clean-up, translation and questions need a server. Pick Automatic to set one.");
        } else {
            let server = self.draft.server_url();
            ui.weak(format!(
                "Smart clean-up, translation and questions send the text, never the audio, to {server}. \
                 Pick Automatic to change it."
            ));
        }

        heading(ui, "Shortcut");
        ComboBox::from_id_salt("trigger").width(200.0).selected_text(self.draft.trigger.label()).show_ui(ui, |ui| {
            for trigger in Trigger::ALL {
                ui.selectable_value(&mut self.draft.trigger, *trigger, trigger.label());
            }
        });
        let key = self.draft.trigger.label();
        Grid::new("shortcuts").num_columns(2).spacing([20.0, 4.0]).show(ui, |ui| {
            for (keys, effect) in [
                (format!("Tap {key}"), "Start, tap again to finish"),
                (format!("Hold {key}"), "Talk while held"),
                (format!("{key} + Shift"), "Translate what you say"),
                (format!("{key} + Space"), "Ask, or edit the selected text"),
                ("Esc".to_owned(), "Cancel"),
            ] {
                ui.label(keys);
                ui.weak(effect);
                ui.end_row();
            }
        });

        heading(ui, "Languages you speak");
        ui.horizontal_wrapped(|ui| {
            for (code, name) in LANGUAGES {
                let mut on = self.draft.languages.iter().any(|l| l == code);
                if ui.checkbox(&mut on, name).changed() {
                    self.draft.languages.retain(|l| l != code);
                    if on {
                        self.draft.languages.push(code.into());
                    }
                }
            }
        });
        let hint = match self.draft.languages.len() {
            0 => "Every language is considered. Picking yours is more reliable.",
            1 => "Always this language.",
            _ => "Detected each time you speak.",
        };
        ui.weak(hint);
        ui.horizontal(|ui| {
            ui.label("Translate to");
            ComboBox::from_id_salt("target").width(200.0).selected_text(&self.draft.target_language).show_ui(
                ui,
                |ui| {
                    for target in TARGETS {
                        ui.selectable_value(&mut self.draft.target_language, target.to_owned(), target);
                    }
                },
            );
        });

        heading(ui, "Clean-up");
        for (value, name, detail) in [
            (Cleanup::Smart, "Smart", "Fixes self-corrections, punctuation and lists"),
            (Cleanup::Light, "Light", "Only drops fillers like “um”. Fastest"),
            (Cleanup::Verbatim, "Verbatim", "Every word as spoken"),
        ] {
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.draft.cleanup, value, name);
                ui.weak(detail);
            });
        }
        if self.draft.cleanup == Cleanup::Smart {
            ui.label("Personal style (optional)");
            ui.add(
                TextEdit::multiline(&mut self.draft.style)
                    .hint_text("Example: use British spelling and never use semicolons")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
        }

        heading(ui, "This computer");
        ui.horizontal(|ui| {
            ui.label("Microphone");
            let current = if self.draft.microphone.is_empty() { "System default" } else { &self.draft.microphone };
            ComboBox::from_id_salt("microphone").width(300.0).selected_text(current.to_owned()).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.draft.microphone, String::new(), "System default");
                for name in &self.microphones {
                    ui.selectable_value(&mut self.draft.microphone, name.clone(), name);
                }
            });
        });
        if ui.checkbox(&mut self.autostart, "Start when I log in").changed() {
            if let Err(e) = crate::set_autostart(self.autostart) {
                eprintln!("cannot change autostart: {e:#}");
                self.autostart = !self.autostart;
            }
        }
    }

    fn server(&mut self, ui: &mut Ui) {
        heading(ui, "AI server");
        let edited = ui
            .add(
                TextEdit::singleline(&mut self.draft.server)
                    .hint_text("http://192.168.1.10:4890")
                    .desired_width(f32::INFINITY),
            )
            .on_hover_text("The link shown by typeless-server")
            .changed();
        if edited {
            *self.connection.lock().unwrap() = None;
        }
        ui.horizontal(|ui| {
            let busy = matches!(&*self.connection.lock().unwrap(), Some(Connection::Busy(_)));
            if ui.add_enabled(!busy, Button::new("Find server")).clicked() {
                self.connect("Searching the network…", |_| match api::discover() {
                    Ok(url) => Connection::Found(url),
                    Err(e) => Connection::Failed(format!("{e:#}")),
                });
            }
            if ui.add_enabled(!busy && !self.draft.server.is_empty(), Button::new("Test connection")).clicked() {
                self.test_connection();
            }
        });
        let connection = self.connection.lock().unwrap().clone();
        match connection {
            Some(Connection::Busy(text)) => {
                ui.weak(text);
            }
            Some(Connection::Ok(text)) => {
                ui.colored_label(ACCENT, text);
            }
            Some(Connection::Failed(text)) => {
                ui.colored_label(ui.visuals().error_fg_color, text);
            }
            Some(Connection::Found(url)) => {
                self.draft.server = url;
                self.test_connection();
            }
            None => {}
        }
        ui.collapsing("Access token", |ui| {
            ui.weak("Only needed if the server was started with --token.");
            ui.add(TextEdit::singleline(&mut self.draft.token).password(true).desired_width(f32::INFINITY));
        });
    }

    fn test_connection(&self) {
        self.connect("Connecting…", |settings| match api::check(settings) {
            Ok(text) => Connection::Ok(text),
            Err(e) => Connection::Failed(format!("{e:#}")),
        });
    }

    fn connect(&self, busy: &'static str, work: fn(&Settings) -> Connection) {
        *self.connection.lock().unwrap() = Some(Connection::Busy(busy));
        let (slot, settings, shared) = (self.connection.clone(), self.draft.clone(), self.shared.clone());
        std::thread::spawn(move || {
            let result = work(&settings);
            *slot.lock().unwrap() = Some(result);
            shared.repaint();
        });
    }

    fn dictionary(&mut self, ui: &mut Ui) {
        ui.label("Names, acronyms and jargon to spell your way.");
        ui.weak("If a word keeps being misheard, write: what it hears => what you mean");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let width = ui.available_width() - 80.0;
            let field = ui.add(TextEdit::singleline(&mut self.new_word).hint_text("Kubernetes").desired_width(width));
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let word = self.new_word.trim().to_owned();
            if (ui.button("Add").clicked() || entered) && !word.is_empty() {
                if !self.draft.dictionary.contains(&word) {
                    self.draft.dictionary.insert(0, word);
                }
                self.new_word.clear();
                field.request_focus();
            }
        });
        ui.add_space(8.0);
        if self.draft.dictionary.is_empty() {
            ui.weak("No words yet.");
        }
        let mut removed = None;
        for (i, word) in self.draft.dictionary.iter().enumerate() {
            row(ui, |ui| {
                if ui.button("Remove").clicked() {
                    removed = Some(i);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(word));
            });
        }
        if let Some(i) = removed {
            self.draft.dictionary.remove(i);
        }
    }

    fn history(&mut self, ui: &mut Ui) {
        if self.shared.can_retry.load(Ordering::Relaxed) {
            callout(ui, "The last recording could not be processed.", |ui| {
                if ui.button("Retry").clicked() {
                    self.shared.can_retry.store(false, Ordering::Relaxed);
                    let _ = self.retry.send(());
                }
            });
        }
        let mut history = self.shared.history.lock().unwrap();
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.draft.keep_history, "Keep history on this computer");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!history.entries.is_empty(), Button::new("Delete all")).clicked() {
                    history.clear();
                }
            });
        });
        if self.draft.saves_training() {
            ui.weak("Deleting one entry also removes it from Training. “Delete all” does not.");
        }
        ui.add_space(8.0);
        if history.entries.is_empty() && self.draft.keep_history {
            ui.weak("Your dictations will show up here.");
        }
        let mut removed = None;
        for (i, entry) in history.entries.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.weak(ago(entry.time));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Delete").clicked() {
                        removed = Some(i);
                    }
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(entry.text.clone());
                    }
                });
            });
            ui.label(&entry.text);
            ui.separator();
        }
        if let Some(i) = removed {
            let id = history.entries[i].training_id;
            history.remove(i);
            let result = self.shared.training.lock().unwrap().remove(id);
            self.training_error = result.err().map(|e| format!("{e:#}"));
        }
    }

    fn claude_review(&mut self, ui: &mut Ui, unseen: usize) {
        let status = self.shared.claude.status();
        if let claude::Status::Running { done, total } = status {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Claude is reviewing, {done} of {total} done"));
                if ui.button("Stop").clicked() {
                    self.shared.claude.stop();
                }
            });
            return;
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(unseen > 0, Button::new(format!("Review {unseen} with Claude"))).clicked() {
                claude::start(&self.shared, &self.draft.review_model);
            }
            let name = |id: &str| claude::MODELS.iter().find(|(m, _)| *m == id).map_or(id.to_owned(), |m| m.1.into());
            let chosen = name(&self.draft.review_model);
            ComboBox::from_id_salt("review_model").width(170.0).selected_text(chosen).show_ui(ui, |ui| {
                for (id, name) in claude::MODELS {
                    ui.selectable_value(&mut self.draft.review_model, id.to_owned(), name);
                }
            });
        });
        ui.weak("Sends these texts to Anthropic, through Claude Code on this computer and your account.");
        match status {
            claude::Status::Done(text) => {
                ui.colored_label(ACCENT, text);
            }
            claude::Status::Failed(text) => {
                ui.colored_label(ui.visuals().error_fg_color, text);
            }
            _ => {}
        }
    }

    fn training(&mut self, ui: &mut Ui) {
        let shared = self.shared.clone();
        let mut training = shared.training.lock().unwrap();

        let mut on = self.draft.saves_training();
        if ui.checkbox(&mut on, "Save my text to train a custom model").changed() {
            self.draft.save_training = Some(on);
        }
        ui.weak("What you said and what was written, in a file on this computer. Never your voice.");
        if let Some(error) = &self.training_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(8.0);
        if training.samples.is_empty() {
            ui.weak("Nothing saved yet.");
            return;
        }

        let total = training.samples.len();
        let reviewed = training.samples.iter().filter(|s| s.reviewed).count();
        let unseen = training.samples.iter().filter(|s| s.is_unseen()).count();
        let undecided = total - reviewed - unseen;
        ui.label(if undecided > 0 {
            format!("{total} dictations, {reviewed} reviewed, {undecided} for you to decide.")
        } else {
            format!("{total} dictations, {reviewed} reviewed.")
        });
        ui.horizontal(|ui| {
            if ui.button("Open folder").clicked() {
                training.open_folder();
            }
            if !self.confirm_delete {
                self.confirm_delete = ui.button("Delete all").clicked();
                return;
            }
            if ui.button(format!("Delete {total} dictations for good")).clicked() {
                self.training_error = training.clear().err().map(|e| format!("{e:#}"));
                self.confirm_delete = false;
                self.review = None;
            }
            if ui.button("Keep them").clicked() {
                self.confirm_delete = false;
            }
        });
        ui.add_space(8.0);
        ui.label("Fix what came out wrong. Reviewed dictations teach a model the most.");
        self.claude_review(ui, unseen);
        ui.checkbox(&mut self.only_unreviewed, "Hide the reviewed ones");
        ui.separator();

        enum Do {
            Finish(Review),
            Cancel,
            Remove(u64),
        }
        let mut action = None;
        let wanted = |s: &&training::Sample| !(self.only_unreviewed && s.reviewed);
        let matching = training.samples.iter().filter(wanted).count();
        for sample in training.samples.iter().rev().filter(wanted).take(self.samples_shown) {
            let editing = self.review.as_ref().is_some_and(|r| r.id == sample.id);
            ui.horizontal(|ui| {
                let state = match (sample.reviewed, sample.reviewed_by.as_str()) {
                    (true, "" | "you") => ", reviewed",
                    (true, _) => ", reviewed by Claude",
                    (false, "") => "",
                    (false, _) => ", please decide",
                };
                ui.weak(ago(sample.id / 1000) + state);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Delete").clicked() {
                        action = Some(Do::Remove(sample.id));
                    }
                    if !editing && ui.button("Review").clicked() {
                        self.review = Some(Review {
                            id: sample.id,
                            transcription: sample.transcription.clone(),
                            output: sample.output.clone(),
                        });
                    }
                });
            });
            if !sample.review_note.is_empty() {
                ui.colored_label(ACCENT, format!("Claude: {}", sample.review_note));
            }
            match &mut self.review {
                Some(review) if editing => {
                    let mut field = |label: &str, text: &mut String| {
                        ui.label(label);
                        ui.add(TextEdit::multiline(text).desired_rows(2).desired_width(f32::INFINITY));
                    };
                    field("The words you said", &mut review.transcription);
                    // Without a language model, what was said is what was written.
                    if sample.language_model.is_empty() {
                        review.output.clone_from(&review.transcription);
                    } else {
                        field("The text you wanted", &mut review.output);
                    }
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!review.transcription.trim().is_empty(), Button::new("Save as correct"))
                            .clicked()
                        {
                            action = Some(Do::Finish(review.clone()));
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some(Do::Cancel);
                        }
                    });
                }
                _ => {
                    ui.label(&sample.transcription);
                    if sample.output != sample.transcription {
                        ui.weak("Written as");
                        ui.label(&sample.output);
                    }
                }
            }
            ui.separator();
        }
        if matching > self.samples_shown && ui.button("Show more").clicked() {
            self.samples_shown += SAMPLES_PER_PAGE;
        }
        let result = match action {
            None => return,
            Some(Do::Remove(id)) => training.remove(id),
            Some(Do::Finish(r)) => {
                self.review = None;
                training.review(r.id, &r.transcription, &r.output)
            }
            Some(Do::Cancel) => {
                self.review = None;
                return;
            }
        };
        self.training_error = result.err().map(|e| format!("{e:#}"));
    }

    fn answer_window(&mut self, ctx: &egui::Context, answer: String) {
        let builder = ViewportBuilder::default()
            .with_title("Answer")
            .with_icon(icon())
            .with_inner_size([460.0, 280.0])
            .with_min_inner_size([320.0, 160.0])
            .with_always_on_top();
        ctx.show_viewport_immediate(ViewportId::from_hash_of("answer"), builder, |ui, _| {
            let escape = ui.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape));
            self.answer_body(ui, &answer, escape);
        });
    }

    fn answer_body(&self, ui: &mut Ui, answer: &str, close: bool) {
        let fill = ui.visuals().window_fill();
        CentralPanel::default().frame(egui::Frame::new().fill(fill).inner_margin(Margin::same(20))).show(ui, |ui| {
            let text_height = ui.available_height() - 44.0;
            ScrollArea::vertical().max_height(text_height).auto_shrink(false).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(answer).size(15.0)).selectable(true).wrap());
            });
            ui.horizontal(|ui| {
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(answer.to_owned());
                }
                if ui.button("Close").clicked() || close {
                    *self.shared.answer.lock().unwrap() = None;
                }
            });
        });
    }
}

impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Phase::Notice { until, .. } = self.shared.phase() {
            if Instant::now() >= until {
                self.shared.set_phase(Phase::Idle);
            }
        }
        let phase = self.shared.phase();
        if !matches!(phase, Phase::Recording { .. }) {
            self.levels = [0.0; BARS];
        }
        self.place_pill(&ctx, &phase);
        self.paint_pill(ui, &phase);

        if self.shared.open_settings.swap(false, Ordering::Relaxed) {
            self.draft = self.shared.settings();
            self.microphones = audio::microphones();
            self.autostart = crate::autostart_enabled();
            self.settings_open = true;
            ctx.send_viewport_cmd_to(ViewportId::from_hash_of("settings"), ViewportCommand::Focus);
        }
        if self.settings_open {
            self.settings_window(&ctx);
        }
        let answer = self.shared.answer.lock().unwrap().clone();
        if let Some(answer) = answer {
            self.answer_window(&ctx, answer);
        }
    }
}

/// Bottom center of a screen, whose top left corner is not always at zero.
fn pill_corner(screen: Rect, pill: Vec2, gap: f32) -> Pos2 {
    pos2(screen.center().x - pill.x / 2.0, screen.bottom() - pill.y - gap)
}

/// Three pulsing dots and a text.
fn paint_waiting(ui: &Ui, area: Rect, text: &str, dots: Color32) {
    let painter = ui.painter();
    let time = ui.input(|i| i.time) as f32;
    for i in 0..3 {
        let pulse = 0.35 + 0.65 * (time * 5.0 - i as f32 * 0.8).sin().max(0.0);
        let center = pos2(area.left() + 26.0 + i as f32 * 14.0, area.center().y);
        painter.circle_filled(center, 4.0, dots.gamma_multiply(pulse));
    }
    let start = pos2(area.left() + 76.0, area.center().y);
    painter.text(start, Align2::LEFT_CENTER, text, FontId::proportional(14.0), PILL_TEXT);
    ui.ctx().request_repaint_after(Duration::from_millis(33));
}

fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(text).strong().size(16.0));
}

fn callout(ui: &mut Ui, text: &str, buttons: impl FnOnce(&mut Ui)) {
    let warn = ui.visuals().warn_fg_color;
    egui::Frame::new().stroke(Stroke::new(1.0, warn)).corner_radius(8).inner_margin(12).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(text);
        buttons(ui);
    });
}

fn row(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    let size = vec2(ui.available_width(), 34.0);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), contents);
    let line = ui.allocate_exact_size(vec2(size.x, 1.0), Sense::hover()).0;
    ui.painter().rect_filled(line, 0.0, ui.visuals().widgets.noninteractive.bg_stroke.color);
}

/// Four sound bars on a rounded green square.
fn icon_pixels(size: usize) -> Vec<u8> {
    let s = size as f32;
    let inside = |x: f32, y: f32, cx: f32, cy: f32, w: f32, h: f32, r: f32| {
        let dx = ((x - cx).abs() - w / 2.0 + r).max(0.0);
        let dy = ((y - cy).abs() - h / 2.0 + r).max(0.0);
        (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0)
    };
    let mut pixels = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let square = inside(px, py, s / 2.0, s / 2.0, s, s, s * 0.22);
            let bar = [0.26, 0.56, 0.38, 0.18].iter().enumerate().fold(0f32, |m, (i, h)| {
                m.max(inside(px, py, s * (0.26 + 0.16 * i as f32), s / 2.0, s * 0.085, s * h, s * 0.042))
            });
            let mix = |c: u8| (c as f32 + (255.0 - c as f32) * bar) as u8;
            pixels.extend([mix(ACCENT.r()), mix(ACCENT.g()), mix(ACCENT.b()), (square * 255.0) as u8]);
        }
    }
    pixels
}

fn icon() -> egui::IconData {
    egui::IconData { rgba: icon_pixels(64), width: 64, height: 64 }
}

#[cfg(not(target_os = "linux"))]
fn tray(shared: &Arc<Shared>) -> Option<tray_icon::TrayIcon> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    let menu = Menu::new();
    let settings = MenuItem::with_id("settings", "Settings and history", true, None);
    let quit = MenuItem::with_id("quit", "Quit", true, None);
    menu.append_items(&[&settings, &PredefinedMenuItem::separator(), &quit]).ok()?;
    let shared = shared.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| match event.id.0.as_str() {
        "quit" => std::process::exit(0),
        _ => {
            shared.open_settings.store(true, Ordering::Relaxed);
            shared.repaint();
        }
    })));
    tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("typeless-free")
        .with_icon(tray_icon::Icon::from_rgba(icon_pixels(32), 32, 32).ok()?)
        .build()
        .inspect_err(|e| eprintln!("no tray icon: {e}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_lands_on_the_right_screen() {
        // An ultrawide left of a laptop and a little higher.
        let screen = Rect::from_min_size(pos2(-3440.0, -135.0), vec2(3440.0, 1440.0));
        let pill = vec2(280.0, 52.0);
        let corner = pill_corner(screen, pill, BOTTOM);
        assert_eq!(corner, pos2(-1860.0, 1157.0));
        assert!(screen.contains_rect(Rect::from_min_size(corner, pill)));
    }
}
