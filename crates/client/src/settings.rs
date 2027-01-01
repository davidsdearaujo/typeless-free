use anyhow::Result;
use common::{Cleanup, DEFAULT_PORT};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Speech languages offered in the settings: code, name.
pub const LANGUAGES: [(&str, &str); 6] = [
    ("en", "English"),
    ("pt", "Português"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
];

/// Translation targets, named the way the language model expects them.
pub const TARGETS: [&str; 8] =
    ["English", "Portuguese (Brazil)", "Portuguese (Portugal)", "Spanish", "French", "German", "Italian", "Japanese"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    RightAlt,
    RightCtrl,
    RightCmd,
    Fn,
}

impl Trigger {
    pub const ALL: &[Trigger] = if cfg!(target_os = "macos") {
        &[Trigger::RightAlt, Trigger::RightCmd, Trigger::RightCtrl, Trigger::Fn]
    } else {
        &[Trigger::RightAlt, Trigger::RightCtrl, Trigger::RightCmd]
    };

    pub fn label(self) -> &'static str {
        let mac = cfg!(target_os = "macos");
        match self {
            Trigger::RightAlt if mac => "Right Option",
            Trigger::RightAlt => "Right Alt",
            Trigger::RightCtrl => "Right Ctrl",
            Trigger::RightCmd if mac => "Right Command",
            Trigger::RightCmd => "Right Windows key",
            Trigger::Fn => "Fn",
        }
    }
}

/// Where recordings are turned into text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speech {
    /// The server, or this computer if the server cannot do it.
    Automatic,
    Server,
    #[default]
    Local,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub server: String,
    pub token: String,
    pub speech: Speech,
    pub trigger: Trigger,
    pub languages: Vec<String>,
    pub cleanup: Cleanup,
    pub target_language: String,
    pub dictionary: Vec<String>,
    pub style: String,
    /// Name of the input device. Empty follows the system default.
    pub microphone: String,
    pub keep_history: bool,
    /// Empty in files of older versions whose user never decided. It follows
    /// `keep_history` then, as it did in those versions.
    pub save_training: Option<bool>,
    /// Claude model that reviews the training data.
    pub review_model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server: String::new(),
            token: String::new(),
            speech: Speech::default(),
            trigger: Trigger::RightAlt,
            languages: vec!["en".into(), "pt".into()],
            cleanup: Cleanup::Smart,
            target_language: TARGETS[0].into(),
            dictionary: Vec::new(),
            style: String::new(),
            microphone: String::new(),
            keep_history: false,
            save_training: Some(false),
            review_model: "opus".into(),
        }
    }
}

pub fn dir() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("typeless-free-client")
}

/// For models and training data, which do not belong in a roaming profile.
pub fn data_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_default().join("typeless-free-client")
}

fn file() -> PathBuf {
    dir().join("settings.json")
}

impl Settings {
    /// False the first time the app runs.
    pub fn exist() -> bool {
        file().exists()
    }

    pub fn load() -> Self {
        let text = std::fs::read_to_string(file()).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(dir())?;
        std::fs::write(file(), serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn saves_training(&self) -> bool {
        self.save_training.unwrap_or(self.keep_history)
    }

    /// Accepts anything from "192.168.1.5" to a full URL.
    pub fn server_url(&self) -> String {
        let link = self.server.trim().trim_end_matches('/');
        let (scheme, host) = link.split_once("://").unwrap_or(("http", link));
        let bare = !host.contains([':', '/']) && scheme == "http";
        if bare && !host.is_empty() {
            format!("{scheme}://{host}:{DEFAULT_PORT}")
        } else {
            format!("{scheme}://{host}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_nothing_unless_asked() {
        let new = Settings::default();
        assert_eq!(new.speech, Speech::Local);
        assert!(!new.keep_history && !new.saves_training());
        // Keeping the history does not turn on the training data.
        assert!(!Settings { keep_history: true, ..new }.saves_training());
    }

    #[test]
    fn older_choices_survive() {
        let old = r#"{"speech": "automatic", "keep_history": true, "save_training": null}"#;
        let old: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(old.speech, Speech::Automatic);
        assert!(old.keep_history && old.saves_training());
    }

    #[test]
    fn server_link_is_forgiving() {
        let url = |s: &str| Settings { server: s.into(), ..Default::default() }.server_url();
        assert_eq!(url("192.168.1.5"), "http://192.168.1.5:4890");
        assert_eq!(url(" http://desk:5000/ "), "http://desk:5000");
        assert_eq!(url("http://desk"), "http://desk:4890");
        assert_eq!(url("https://ai.example.com"), "https://ai.example.com");
        assert_eq!(url("https://example.com/typeless/"), "https://example.com/typeless");
    }
}
