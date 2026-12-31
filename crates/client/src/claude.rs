//! Reviews the training data with Claude Code, installed on this computer and
//! signed in to the user's own account.

use crate::settings::data_dir;
use crate::state::Shared;
use crate::training::Sample;
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Model alias, description.
pub const MODELS: [(&str, &str); 2] = [("opus", "Opus, most careful"), ("sonnet", "Sonnet, faster")];

const BATCH: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

const REVIEW: &str = include_str!("../prompts/review.txt");
// The rules the server gives its own model, so that both agree on what is right.
const CLEANUP: &str = include_str!("../../server/prompts/cleanup.txt");
const TRANSLATE: &str = include_str!("../../server/prompts/translate.txt");

#[derive(Debug, Clone, Default)]
pub enum Status {
    #[default]
    Idle,
    Running {
        done: usize,
        total: usize,
    },
    Done(String),
    Failed(String),
}

#[derive(Default)]
pub struct Claude {
    status: Mutex<Status>,
    stop: AtomicBool,
}

impl Claude {
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Correct,
    Corrected,
    Unsure,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Opinion {
    /// Text, because models are bad at copying long numbers as numbers.
    pub id: String,
    pub verdict: Verdict,
    pub transcription: String,
    pub output: String,
    pub note: String,
}

/// Reviews everything nobody has looked at yet, in the background.
pub fn start(shared: &Arc<Shared>, model: &str) {
    let mut status = shared.claude.status.lock().unwrap();
    if matches!(*status, Status::Running { .. }) {
        return;
    }
    *status = Status::Running { done: 0, total: 0 };
    drop(status);
    shared.claude.stop.store(false, Ordering::Relaxed);
    let (shared, model) = (shared.clone(), model.to_owned());
    std::thread::spawn(move || {
        let mut tally = Tally::default();
        let status = match run(&shared, &model, &mut tally) {
            Ok(()) => Status::Done(tally.describe()),
            Err(e) if tally.reviewed == 0 => Status::Failed(format!("{e:#}")),
            Err(e) => Status::Failed(format!("{} Then it stopped: {e:#}", tally.describe())),
        };
        set(&shared, status);
    });
}

#[derive(Default)]
struct Tally {
    reviewed: usize,
    corrected: usize,
    unsure: usize,
}

impl Tally {
    fn describe(&self) -> String {
        let Self { reviewed, corrected, unsure } = self;
        format!("Claude looked at {reviewed}, corrected {corrected} and left {unsure} for you to decide.")
    }
}

fn set(shared: &Shared, status: Status) {
    *shared.claude.status.lock().unwrap() = status;
    shared.repaint();
}

fn run(shared: &Shared, model: &str, tally: &mut Tally) -> Result<()> {
    let samples = shared.training.lock().unwrap().unseen();
    let total = samples.len();
    for (i, batch) in samples.chunks(BATCH).enumerate() {
        set(shared, Status::Running { done: i * BATCH, total });
        let Some((opinions, reviewer)) = ask(model, batch, &shared.claude.stop)? else { return Ok(()) };
        for verdict in shared.training.lock().unwrap().apply(&opinions, &reviewer)? {
            tally.reviewed += 1;
            tally.corrected += usize::from(verdict == Verdict::Corrected);
            tally.unsure += usize::from(verdict == Verdict::Unsure);
        }
    }
    Ok(())
}

/// The opinions and the exact model that gave them. `None` if stopped.
fn ask(model: &str, samples: &[Sample], stop: &AtomicBool) -> Result<Option<(Vec<Opinion>, String)>> {
    let program = find().context(
        "Claude Code was not found on this computer. Install it from https://claude.com/claude-code and sign in once",
    )?;
    // An empty folder of its own, so that Claude Code picks up no project.
    let dir = data_dir().join("review");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("instructions.txt"), instructions())?;

    let mut command = Command::new(program);
    command
        .current_dir(&dir)
        .args(["-p", "--model", model, "--output-format", "json", "--json-schema", &schema().to_string()])
        .args(["--system-prompt-file", "instructions.txt"])
        // It only has to read and answer: no tools, and none of the user's own set-up.
        .args(["--tools", "", "--safe-mode", "--strict-mcp-config", "--disable-slash-commands"])
        .arg("--no-session-persistence")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // CREATE_NO_WINDOW

    let mut child = command.spawn().context("cannot start Claude Code")?;
    let mut input = child.stdin.take().unwrap();
    let lines: Vec<String> = samples.iter().map(|s| question(s).to_string()).collect();
    std::thread::spawn(move || input.write_all(lines.join("\n").as_bytes()));
    let output = read_all(child.stdout.take().unwrap());
    let errors = read_all(child.stderr.take().unwrap());

    let started = Instant::now();
    while child.try_wait()?.is_none() {
        let stopped = stop.load(Ordering::Relaxed);
        if stopped || started.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            if stopped {
                return Ok(None);
            }
            bail!("Claude Code took too long to answer");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let output = output.join().unwrap_or_default();
    let errors = errors.join().unwrap_or_default();
    parse(&output).map(Some).map_err(|e| match errors.trim() {
        "" => e,
        _ if !output.trim().is_empty() => e,
        errors => anyhow!("Claude Code failed: {errors}"),
    })
}

fn read_all(mut from: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = from.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

fn parse(output: &str) -> Result<(Vec<Opinion>, String)> {
    let answer: Value = serde_json::from_str(output.trim()).context("Claude Code gave an unexpected answer")?;
    // Sign-in problems and usage limits arrive here, in words meant for people.
    if answer["is_error"] == true {
        bail!("Claude Code says: {}", answer["result"].as_str().unwrap_or("unknown error"));
    }
    let opinions = serde_json::from_value(answer["structured_output"]["items"].clone())
        .context("Claude Code did not return a review")?;
    let used = answer["modelUsage"].as_object();
    let main = used.and_then(|m| m.iter().max_by_key(|(_, usage)| usage["outputTokens"].as_u64()));
    Ok((opinions, main.map_or("claude".into(), |(name, _)| name.clone())))
}

fn question(s: &Sample) -> Value {
    json!({
        "id": s.id.to_string(), "mode": s.mode, "cleanup": s.cleanup, "language": s.language,
        "transcription": s.transcription, "output": s.output, "selection": s.selection,
        "target_language": if s.mode == "translate" { &s.target_language } else { "" },
        "dictionary": s.dictionary, "style": s.style, "app": s.app,
    })
}

fn instructions() -> String {
    let rules = |when: &str, rules: &str| {
        format!("\nIf {when} follows these instructions:\n\n<rules>\n{}\n</rules>\n", rules.trim())
    };
    REVIEW.to_owned()
        + &rules("\"mode\" is \"dictate\" and \"cleanup\" is \"smart\", the output", CLEANUP)
        + &rules("\"mode\" is \"translate\", the output is in \"target_language\" and", TRANSLATE)
}

fn schema() -> Value {
    let text = json!({ "type": "string" });
    json!({
        "type": "object",
        "properties": { "items": { "type": "array", "items": {
            "type": "object",
            "properties": {
                "id": text, "transcription": text, "output": text, "note": text,
                "verdict": { "type": "string", "enum": ["correct", "corrected", "unsure"] },
            },
            "required": ["id", "verdict", "transcription", "output", "note"],
            "additionalProperties": false,
        } } },
        "required": ["items"],
        "additionalProperties": false,
    })
}

/// Apps started from the desktop often get a shorter PATH than a terminal, so
/// the usual install locations are checked too.
fn find() -> Option<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut folders: Vec<PathBuf> =
        std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    folders.extend([home.join(".local/bin"), home.join(".claude/local")]);
    if cfg!(windows) {
        folders.extend(dirs::config_dir().map(|roaming| roaming.join("npm")));
    } else {
        folders.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    }
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd"] } else { &["claude"] };
    folders.iter().flat_map(|folder| names.iter().map(|name| folder.join(name))).find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_and_errors_are_understood() {
        let ok = r#"{"is_error":false,"modelUsage":{"small":{"outputTokens":5},"claude-big":{"outputTokens":90}},
            "structured_output":{"items":[{"id":"7","verdict":"unsure","transcription":"a","output":"b","note":"c"}]}}"#;
        let (opinions, model) = parse(ok).unwrap();
        assert_eq!(
            (opinions[0].id.as_str(), opinions[0].verdict, model.as_str()),
            ("7", Verdict::Unsure, "claude-big")
        );

        let error = |text: &str| format!("{:#}", parse(text).unwrap_err());
        assert!(error(r#"{"is_error":true,"result":"Not logged in"}"#).contains("Not logged in"));
        assert!(error(r#"{"is_error":false,"result":"No."}"#).contains("did not return a review"));
        assert!(error("oops").contains("unexpected answer"));
    }
}
