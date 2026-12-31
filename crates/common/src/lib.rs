//! Types shared by the client, the server and the two inference workers.
//!
//! Every hop uses the same framing: one line of JSON, optionally followed by
//! raw audio (16 kHz mono, signed 16-bit little endian).

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, BufRead, Write};

pub const SAMPLE_RATE: u32 = 16_000;
pub const DEFAULT_PORT: u16 = 4890;
/// UDP port and probe used by "Find server" in the client.
pub const DISCOVERY_PORT: u16 = 4891;
pub const DISCOVERY_PROBE: &[u8] = b"typeless-free?";

pub fn write_msg(w: &mut impl Write, msg: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *w, msg)?;
    w.write_all(b"\n")?;
    w.flush()
}

/// Returns `None` at end of stream.
pub fn read_msg<T: DeserializeOwned>(r: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&line)?))
}

pub fn pcm_to_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

pub fn pcm_from_bytes(bytes: &[u8]) -> Vec<i16> {
    bytes.as_chunks().0.iter().map(|b| i16::from_le_bytes(*b)).collect()
}

// ---------------------------------------------------------------- client API

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Dictate,
    Translate,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cleanup {
    /// Exactly what was said, fillers included.
    Verbatim,
    /// Fillers and repetitions removed by the speech model. No LLM.
    Light,
    /// Full rewrite pass: self-corrections, lists, punctuation, tone.
    #[default]
    Smart,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DictateRequest {
    pub mode: Mode,
    pub cleanup: Cleanup,
    /// Languages the user speaks. One entry forces it, several are detected.
    pub languages: Vec<String>,
    /// Target for `Mode::Translate`, as an English language name.
    pub target_language: String,
    pub dictionary: Vec<String>,
    /// Foreground application, used to pick the tone.
    pub app: String,
    /// Extra user instructions for the clean-up pass.
    pub style: String,
    /// Selected text, for `Mode::Ask`.
    pub selection: String,
    /// Set when the client did the speech recognition itself. No audio follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Type the text at the cursor (replacing the selection, if any).
    #[default]
    Insert,
    /// Show the text in a card and leave the document alone.
    Answer,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DictateResponse {
    pub text: String,
    /// Transcript before the clean-up pass.
    pub raw: String,
    pub language: Option<String>,
    pub action: Action,
    /// Set when something degraded, e.g. the LLM was unavailable.
    pub warning: Option<String>,
    /// The models that produced `raw` and `text`. Empty if none was needed.
    pub speech_model: String,
    pub language_model: String,
    pub stt_ms: u64,
    pub llm_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiError {
    pub error: String,
}

// ---------------------------------------------------------------- dictionary

/// Entries are either a spelling ("Kubernetes") or a fix ("cooper netties => Kubernetes").
pub fn parse_dictionary(entries: &[String]) -> (Vec<(String, String)>, Vec<String>) {
    let mut aliases = Vec::new();
    let mut spellings: Vec<String> = Vec::new();
    for entry in entries {
        let (heard, written) = entry.split_once("=>").unwrap_or((entry, entry));
        let (heard, written) = (heard.trim(), written.trim());
        if !heard.is_empty() && !written.is_empty() {
            aliases.push((heard.to_owned(), written.to_owned()));
            if !spellings.iter().any(|s| s == written) {
                spellings.push(written.to_owned());
            }
        }
    }
    (aliases, spellings)
}

/// Replaces whole words, ignoring case.
pub fn apply_dictionary(text: &str, aliases: &[(String, String)]) -> String {
    let mut text = text.to_owned();
    for (heard, written) in aliases {
        let needle: Vec<char> = heard.chars().flat_map(char::to_lowercase).collect();
        let chars: Vec<char> = text.chars().collect();
        let boundary = |i: Option<&char>| i.is_none_or(|c| !c.is_alphanumeric());
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < chars.len() {
            let end = i + needle.len();
            let hit = end <= chars.len()
                && chars[i..end].iter().zip(&needle).all(|(a, b)| a.to_lowercase().eq([*b]))
                && boundary(i.checked_sub(1).and_then(|p| chars.get(p)))
                && boundary(chars.get(end));
            if hit {
                out += written;
                i = end;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        text = out;
    }
    text
}

// --------------------------------------------------------------- worker IPC

/// First line sent to the speech worker.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SttConfig {
    pub default_model: String,
    /// Per-language overrides: language code -> model path.
    pub by_language: std::collections::BTreeMap<String, String>,
    pub langid_model: Option<String>,
    /// Voice detector, only needed by TinyASR models.
    pub vad_model: Option<String>,
    pub cpu: bool,
}

/// Followed by `samples` 16-bit samples.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SttRequest {
    pub samples: usize,
    pub languages: Vec<String>,
    pub clean: bool,
    pub vocabulary: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmConfig {
    pub model: String,
    pub cpu: bool,
    pub context: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmRequest {
    pub system: String,
    /// Alternating example turns: (user, assistant).
    pub examples: Vec<(String, String)>,
    pub user: String,
    pub max_tokens: usize,
}

/// First line a worker prints once its models are loaded.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Ready {
    pub device: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerReply {
    pub text: String,
    pub language: Option<String>,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_fixes_whole_words_only() {
        let (aliases, spellings) =
            parse_dictionary(&["Slack".into(), "cooper netties => Kubernetes".into(), " => x".into()]);
        assert_eq!(spellings, ["Slack", "Kubernetes"]);
        assert_eq!(
            apply_dictionary("slack me about Cooper Netties, no slacking. É slack", &aliases),
            "Slack me about Kubernetes, no slacking. É Slack"
        );
    }
}
