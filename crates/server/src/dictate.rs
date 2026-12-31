//! Audio in, finished text out.

use crate::app::App;
use crate::worker::Engine;
use anyhow::{bail, Result};
use common::{
    apply_dictionary, parse_dictionary, pcm_to_bytes, Action, Cleanup, DictateRequest, DictateResponse, LlmRequest,
    Mode, SttRequest, WorkerReply,
};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

const CLEANUP: &str = include_str!("../prompts/cleanup.txt");
const TRANSLATE: &str = include_str!("../prompts/translate.txt");
const ASK: &str = include_str!("../prompts/ask.txt");
static CLEANUP_EXAMPLES: LazyLock<Vec<(String, String)>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../prompts/cleanup_examples.json")).unwrap());

static TRANSLATE_EXAMPLES: LazyLock<Vec<(String, String)>> =
    LazyLock::new(|| serde_json::from_str(include_str!("../prompts/translate_examples.json")).unwrap());

/// Shorter transcripts have nothing worth rewriting.
const MIN_WORDS_FOR_CLEANUP: usize = 4;

pub fn run(app: &Arc<App>, req: &DictateRequest, pcm: &[i16]) -> Result<DictateResponse> {
    let started = Instant::now();
    let (aliases, spellings) = parse_dictionary(&req.dictionary);
    let heard = if let Some(text) = &req.transcript {
        WorkerReply { text: text.trim().to_owned(), ..Default::default() }
    } else {
        let stt = SttRequest {
            samples: pcm.len(),
            languages: req.languages.clone(),
            clean: req.mode != Mode::Dictate || req.cleanup != Cleanup::Verbatim,
            vocabulary: spellings.clone(),
        };
        app.call(Engine::Speech, &stt, &pcm_to_bytes(pcm))?
    };
    let raw = apply_dictionary(&heard.text, &aliases);
    let config = app.config();
    let speech_model = match (&req.transcript, &heard.language) {
        (Some(_), _) => String::new(),
        (None, Some(language)) => config.speech_by_language.get(language).unwrap_or(&config.speech_model).clone(),
        (None, None) => config.speech_model.clone(),
    };
    let mut out = DictateResponse {
        text: raw.clone(),
        raw,
        language: heard.language,
        speech_model,
        stt_ms: started.elapsed().as_millis() as u64,
        ..Default::default()
    };
    if out.raw.is_empty() {
        return Ok(out);
    }

    let started = Instant::now();
    let spellings = resembling(spellings, &out.raw);
    let words = out.raw.split_whitespace().count();
    match req.mode {
        Mode::Dictate if req.cleanup != Cleanup::Smart || words < MIN_WORDS_FOR_CLEANUP => {}
        // Switched off on purpose, so not worth a warning every time.
        Mode::Dictate if config.language_model == crate::catalog::OFF => {}
        Mode::Dictate => match clean_up(app, req, &spellings, &out.raw) {
            Ok(Some(text)) => {
                out.text = apply_dictionary(&text, &aliases);
                out.language_model = config.language_model;
            }
            Ok(None) => out.warning = Some("The clean-up changed too much, so this is the plain transcript.".into()),
            Err(e) => out.warning = Some(format!("Clean-up skipped: {e:#}")),
        },
        Mode::Translate => {
            // Translating in one step keeps the speaker's self-corrections, so resolve those first.
            let source = match clean_up(app, req, &spellings, &out.raw) {
                Ok(Some(text)) => text,
                _ => out.raw.clone(),
            };
            let request = LlmRequest {
                system: TRANSLATE.into(),
                examples: TRANSLATE_EXAMPLES.clone(),
                // No spellings: the clean-up applied them, and models add unspoken ones here.
                user: prompt(req, &[], &source, true),
                max_tokens: words * 5 + 100,
            };
            let text = app.call(Engine::Language, &request, &[])?.text;
            out.text = apply_dictionary(&text, &aliases);
            out.language_model = config.language_model;
        }
        Mode::Ask => {
            let mut user = String::new();
            if !req.selection.is_empty() {
                user += &format!("<selection>\n{}\n</selection>\n", req.selection);
            }
            user += &format!("<request>{}</request>", out.raw);
            let request = LlmRequest { system: ASK.into(), user, max_tokens: 2048, ..Default::default() };
            let reply = app.call(Engine::Language, &request, &[])?.text;
            (out.action, out.text) = parse_ask(&reply);
            out.language_model = config.language_model;
            if out.text.is_empty() {
                bail!("the model returned an empty answer");
            }
        }
    }
    out.llm_ms = started.elapsed().as_millis() as u64;
    Ok(out)
}

/// `None` when the model did something other than editing the transcript.
fn clean_up(app: &Arc<App>, req: &DictateRequest, spellings: &[String], raw: &str) -> Result<Option<String>> {
    let request = LlmRequest {
        system: CLEANUP.into(),
        examples: CLEANUP_EXAMPLES.clone(),
        user: prompt(req, spellings, raw, false),
        max_tokens: raw.split_whitespace().count() * 4 + 100,
    };
    let text = app.call(Engine::Language, &request, &[])?.text;
    Ok(is_faithful(raw, &text).then_some(text))
}

/// Evaluates the shared prompt so that the first dictation does not wait for it.
pub fn warm_up_request() -> LlmRequest {
    LlmRequest {
        system: CLEANUP.into(),
        examples: CLEANUP_EXAMPLES.clone(),
        user: "<transcript>ok</transcript>".into(),
        max_tokens: 16,
    }
}

/// The variable part of a request. It goes last so the engine can reuse the
/// already evaluated system prompt and examples.
fn prompt(req: &DictateRequest, spellings: &[String], transcript: &str, translate: bool) -> String {
    let mut context = Vec::new();
    if translate {
        context.push(format!("Target language: {}", req.target_language));
    }
    if !spellings.is_empty() {
        context.push(format!("Spellings: {}", spellings.join(", ")));
    }
    if let Some(tone) = tone(&req.app) {
        context.push(format!("Destination: {tone}"));
    }
    if !req.style.trim().is_empty() {
        context.push(format!("Speaker's preferences: {}", req.style.trim()));
    }
    let transcript = format!("<transcript>{transcript}</transcript>");
    if context.is_empty() {
        return transcript;
    }
    format!("<context>\n{}\n</context>\n{transcript}", context.join("\n"))
}

fn tone(app: &str) -> Option<&'static str> {
    const TONES: [(&[&str], &str); 3] = [
        (
            &["slack", "discord", "whatsapp", "telegram", "messages", "teams", "signal"],
            "a casual chat message; keep it relaxed and in short sentences",
        ),
        (
            &["outlook", "mail", "thunderbird", "spark"],
            "an email; separate greeting, body and sign-off into paragraphs if they were spoken",
        ),
        (
            &[
                "code",
                "cursor",
                "zed",
                "terminal",
                "iterm",
                "powershell",
                "idea",
                "pycharm",
                "webstorm",
                "claude",
                "xcode",
            ],
            "a developer tool; keep technical terms, identifiers and commands exactly as spoken",
        ),
    ];
    let app = app.to_lowercase();
    let words: HashSet<&str> = app.split(|c: char| !c.is_alphanumeric()).collect();
    TONES.iter().find(|(names, _)| names.iter().any(|n| words.contains(n))).map(|(_, tone)| *tone)
}

fn parse_ask(reply: &str) -> (Action, String) {
    let (first, rest) = reply.split_once(char::is_whitespace).unwrap_or((reply, ""));
    match first.trim().trim_matches(|c: char| !c.is_alphabetic()) {
        "WRITE" => (Action::Insert, rest.trim().into()),
        "ANSWER" => (Action::Answer, rest.trim().into()),
        // No verdict: show it rather than overwrite the user's text.
        _ => (Action::Answer, reply.trim().into()),
    }
}

/// The spellings that sound like something in the text. Small models force
/// unrelated ones into it when they see the whole dictionary.
fn resembling(spellings: Vec<String>, text: &str) -> Vec<String> {
    let words: Vec<Vec<char>> = text.split_whitespace().map(sound).filter(|w| !w.is_empty()).collect();
    // Names are often heard as several words: "super base".
    let heard: Vec<Vec<char>> = (1..=3).flat_map(|n| words.windows(n).map(|w| w.concat())).collect();
    // At most a third may differ. On 500 real sentences and 36 names, that
    // offered 0.4 unrelated names per sentence and caught 19 of 23 misheard ones.
    let similar = |a: &[char], b: &[char]| edits(a, b) * 3 <= a.len().max(b.len());
    spellings
        .into_iter()
        .filter(|spelling| {
            let spelling = sound(spelling);
            heard.iter().any(|h| similar(h, &spelling))
        })
        .collect()
}

/// A rough phonetic form: "Kowalczyk" and "coval chick" come out almost equal.
fn sound(text: &str) -> Vec<char> {
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    let mut out = Vec::new();
    for (i, c) in letters.iter().enumerate() {
        let next = letters.get(i + 1);
        let folded = match c {
            'p' if next == Some(&'h') => 'f',
            'h' => continue,
            'c' if matches!(next, Some('e' | 'i' | 'y' | 'é' | 'ê' | 'í')) => 's',
            'c' | 'q' => 'k',
            'w' => 'v',
            'z' | 'ç' => 's',
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'y' | 'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            other => *other,
        };
        if out.last() != Some(&folded) {
            out.push(folded);
        }
    }
    out
}

/// Levenshtein distance.
fn edits(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let substitute = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = substitute.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Catches the model answering or inventing instead of editing: most of what
/// comes out has to be words that went in.
fn is_faithful(input: &str, output: &str) -> bool {
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(Into::into).collect()
    };
    let spoken: HashSet<String> = words(input).into_iter().collect();
    // Digits are usually spoken words the model wrote as numbers.
    let written: Vec<String> =
        words(output).into_iter().filter(|w| !w.starts_with(|c: char| c.is_ascii_digit())).collect();
    let kept = written.iter().filter(|w| spoken.contains(*w)).count();
    !output.trim().is_empty() && kept * 10 >= written.len() * 6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_that_sound_alike_are_offered() {
        let all = || ["Kowalczyk", "Kubernetes", "Supabase", "Araújo"].map(String::from).to_vec();
        assert_eq!(resembling(all(), "ask coval chick about it"), ["Kowalczyk"]);
        assert_eq!(resembling(all(), "the Coopernetes cluster and super base."), ["Kubernetes", "Supabase"]);
        assert_eq!(resembling(all(), "fala com o arauju"), ["Araújo"]);
        assert!(resembling(all(), "primeiro, arroz, segundo, feijão, e terceiro, café").is_empty());
    }

    #[test]
    fn faithful_edits_pass_and_answers_do_not() {
        assert!(is_faithful("meet on Tuesday no wait Wednesday at three", "Meet on Wednesday at 3."));
        assert!(is_faithful("primeiro arroz segundo feijão terceiro café", "- Arroz\n- Feijão\n- Café"));
        assert!(!is_faithful("what is the capital of France", "Paris."));
        assert!(!is_faithful("write a poem about rain", "Soft drops descend, the rooftops sing of grey"));
        assert!(!is_faithful("hello there", "  "));
    }

    #[test]
    fn ask_replies_without_a_verdict_never_overwrite() {
        assert_eq!(parse_ask("WRITE\nHi Bob"), (Action::Insert, "Hi Bob".into()));
        assert_eq!(parse_ask("**ANSWER**\n\n42"), (Action::Answer, "42".into()));
        assert_eq!(parse_ask("Sure! Here it is"), (Action::Answer, "Sure! Here it is".into()));
    }

    #[test]
    fn tone_matches_app_names_not_fragments() {
        assert!(tone("Slack.exe").unwrap().contains("chat"));
        assert!(tone("Visual Studio Code").unwrap().contains("developer"));
        assert!(tone("Barcode Studio").is_none());
    }
}
