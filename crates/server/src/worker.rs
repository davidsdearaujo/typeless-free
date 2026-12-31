//! Runs an inference worker as a child process.
//!
//! The two native libraries each bundle their own incompatible copy of ggml,
//! so they cannot share a process. Separate processes also mean a GPU driver
//! crash never takes the server down.

use anyhow::{bail, Context, Result};
use common::{read_msg, write_msg, Ready, WorkerReply};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

include!(concat!(env!("OUT_DIR"), "/engines.rs"));

const LOAD_TIMEOUT: Duration = Duration::from_secs(300);
const REPLY_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Speech,
    Language,
}

impl Engine {
    fn name(self) -> &'static str {
        match self {
            Engine::Speech => "engine-stt",
            Engine::Language => "engine-llm",
        }
    }

    /// Path of the executable, unpacking the embedded copy if there is one.
    fn executable(self, data: &Path) -> Result<PathBuf> {
        let file = format!("{}{}", self.name(), std::env::consts::EXE_SUFFIX);
        let embedded = match self {
            Engine::Speech => ENGINE_STT,
            Engine::Language => ENGINE_LLM,
        };
        let Some(bytes) = embedded else {
            let path = std::env::current_exe()?.with_file_name(&file);
            return if path.exists() { Ok(path) } else { bail!("{} is missing", path.display()) };
        };
        // Versioned by content so an upgrade never runs a stale worker.
        let digest: String = Sha256::digest(bytes).iter().take(6).map(|b| format!("{b:02x}")).collect();
        let path = data.join("engines").join(digest).join(&file);
        if fs::metadata(&path).map_or(true, |m| m.len() != bytes.len() as u64) {
            remove_old_versions(&data.join("engines"), &file);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, bytes)?;
            #[cfg(unix)]
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        }
        if let Some(stub) = VULKAN_STUB {
            let dll = path.with_file_name("vulkan-1.dll");
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default());
            // Re-checked every time: a driver may be installed or removed later.
            if system.join("System32").join("vulkan-1.dll").exists() {
                let _ = fs::remove_file(dll);
            } else {
                fs::write(dll, stub)?;
            }
        }
        Ok(path)
    }
}

fn remove_old_versions(engines: &Path, file: &str) {
    for version in fs::read_dir(engines).into_iter().flatten().flatten() {
        if version.path().join(file).exists() {
            let _ = fs::remove_dir_all(version.path());
        }
    }
}

pub struct Worker {
    child: Child,
    input: BufWriter<ChildStdin>,
    replies: Receiver<WorkerReply>,
    pub device: String,
}

impl Worker {
    pub fn start(engine: Engine, data: &Path, config: &impl Serialize) -> Result<Self> {
        let log = data.join(format!("{}.log", engine.name()));
        let mut command = Command::new(engine.executable(data)?);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(File::create(&log)?);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // CREATE_NO_WINDOW

        let mut child = command.spawn()?;
        let mut input = BufWriter::new(child.stdin.take().unwrap());
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (ready_tx, ready) = channel::<Ready>();
        let (reply_tx, replies) = channel::<WorkerReply>();
        // Exits on its own when the child closes its output.
        std::thread::spawn(move || {
            let Ok(Some(message)) = read_msg(&mut output) else { return };
            let _ = ready_tx.send(message);
            while let Ok(Some(reply)) = read_msg(&mut output) {
                if reply_tx.send(reply).is_err() {
                    return;
                }
            }
        });

        // A failed write means the child died; the receive below explains why.
        let _ = write_msg(&mut input, config);
        let mut worker = Self { child, input, replies, device: String::new() };
        match ready.recv_timeout(LOAD_TIMEOUT) {
            Ok(Ready { error: Some(e), .. }) => bail!(e),
            Ok(Ready { device, .. }) => worker.device = device,
            Err(_) => {
                let _ = worker.child.kill();
                let status = worker.child.wait().map_or(String::new(), |s| format!(" ({s})"));
                bail!("{} failed to start{status}, see {}", engine.name(), log.display());
            }
        }
        Ok(worker)
    }

    /// `Err` means the worker is unusable and must be restarted. Errors the
    /// worker reports about a single request arrive inside the reply.
    pub fn call(&mut self, request: &impl Serialize, payload: &[u8]) -> Result<WorkerReply> {
        write_msg(&mut self.input, request)?;
        self.input.write_all(payload)?;
        self.input.flush()?;
        self.replies.recv_timeout(REPLY_TIMEOUT).context("the inference worker stopped responding")
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
