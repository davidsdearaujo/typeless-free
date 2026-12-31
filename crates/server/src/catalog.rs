//! Built-in models. Everything is downloaded from Hugging Face.
//! Accuracy figures and sources: docs/MODELS.md.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Speech,
    Language,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub id: &'static str,
    pub kind: Kind,
    pub label: &'static str,
    pub note: &'static str,
    pub repo: &'static str,
    pub file: &'static str,
    pub gigabytes: f64,
}

pub const DEFAULT_SPEECH: &str = "cohere-transcribe-2.0";
pub const DEFAULT_LANGUAGE: &str = "gemma-4-e4b";
pub const OFF: &str = "off";

/// Tells the user's languages apart. Small enough to always download.
pub const LANGID: (&str, &str) =
    ("handy-computer/lang-id-voxlingua107-ecapa-gguf", "lang-id-voxlingua107-ecapa-Q8_0.gguf");

macro_rules! speech {
    ($id:literal, $label:literal, $note:literal, $repo:literal, $file:literal, $gb:literal) => {
        Entry { id: $id, kind: Kind::Speech, label: $label, note: $note, repo: $repo, file: $file, gigabytes: $gb }
    };
}
macro_rules! language {
    ($id:literal, $label:literal, $note:literal, $repo:literal, $file:literal, $gb:literal) => {
        Entry { id: $id, kind: Kind::Language, label: $label, note: $note, repo: $repo, file: $file, gigabytes: $gb }
    };
}

pub const CATALOG: &[Entry] = &[
    speech!(
        "cohere-transcribe-2.0",
        "Cohere Transcribe 2",
        "Best for English and Portuguese",
        "handy-computer/cohere-transcribe-2.0-gguf",
        "cohere-transcribe-2.0-Q8_0.gguf",
        2.4
    ),
    speech!(
        "cohere-transcribe-2.0-nano",
        "Cohere Transcribe 2 Nano",
        "3x faster, for PCs without a GPU",
        "handy-computer/cohere-transcribe-2.0-nano-gguf",
        "cohere-transcribe-2.0-nano-Q8_0.gguf",
        0.5
    ),
    speech!(
        "qwen3-asr-1.7b",
        "Qwen3-ASR 1.7B",
        "Strong English alternative",
        "handy-computer/Qwen3-ASR-1.7B-gguf",
        "Qwen3-ASR-1.7B-Q8_0.gguf",
        2.2
    ),
    speech!(
        "parakeet-ultra",
        "Parakeet Ultra",
        "Fast, European languages",
        "handy-computer/parakeet-ultra-gguf",
        "parakeet-ultra-Q8_0.gguf",
        0.7
    ),
    speech!(
        "whisper-large-v3",
        "Whisper large-v3",
        "Widest language coverage (99)",
        "handy-computer/whisper-large-v3-gguf",
        "whisper-large-v3-Q8_0.gguf",
        1.7
    ),
    speech!(
        "tinyasr-en-es-it-pt",
        "TinyASR",
        "Tiny and fast without a GPU, less accurate",
        "TelegramMessenger/TinyASR",
        "models/en-es-it-pt.tzf.gz",
        0.03
    ),
    language!(
        "gemma-4-e4b",
        "Gemma 4 E4B",
        "Recommended",
        "google/gemma-4-E4B-it-qat-q4_0-gguf",
        "gemma-4-E4B_q4_0-it.gguf",
        5.2
    ),
    language!(
        "qwen3.5-4b",
        "Qwen3.5 4B",
        "Uses half the memory",
        "unsloth/Qwen3.5-4B-GGUF",
        "Qwen3.5-4B-Q4_K_M.gguf",
        2.7
    ),
];

/// True for models that run on TinyASR rather than transcribe.cpp.
pub fn is_tinyasr(id: &str) -> bool {
    resolve(id).is_some_and(|(_, file)| file.ends_with(".tzf.gz"))
}

/// Resolves a catalogue id, or a custom `owner/repo/path/to/file`, to a repo
/// and file. Files are .gguf, or .tzf.gz for TinyASR.
pub fn resolve(id: &str) -> Option<(String, String)> {
    if let Some(e) = CATALOG.iter().find(|e| e.id == id) {
        return Some((e.repo.into(), e.file.into()));
    }
    let parts: Vec<&str> = id.split('/').collect();
    let safe = |p: &&str| {
        !p.is_empty() && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    match parts.as_slice() {
        [owner, repo, file @ ..]
            if !file.is_empty() && parts.iter().all(safe) && (id.ends_with(".gguf") || id.ends_with(".tzf.gz")) =>
        {
            Some((format!("{owner}/{repo}"), file.join("/")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_ids_and_custom_files() {
        assert!(resolve(DEFAULT_SPEECH).is_some() && resolve(DEFAULT_LANGUAGE).is_some());
        assert_eq!(resolve("a/b/c.gguf"), Some(("a/b".into(), "c.gguf".into())));
        assert_eq!(resolve("a/b/models/c.tzf.gz"), Some(("a/b".into(), "models/c.tzf.gz".into())));
        assert!(is_tinyasr("tinyasr-en-es-it-pt") && !is_tinyasr(DEFAULT_SPEECH));
        for bad in [
            "",
            "a/c.gguf",
            "a/b//c.gguf",
            "a/b/m/../c.gguf",
            "a/b/c.tar.gz",
            "nope",
            "a/b/c.bin",
            "../b/c.gguf",
            "a/b/../c.gguf",
            "a/b/..gguf",
            "a/b/c d.gguf",
        ] {
            assert_eq!(resolve(bad), None, "{bad}");
        }
    }
}
