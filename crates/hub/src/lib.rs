//! Resumable, checksum-verified downloads from Hugging Face.

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HUB: &str = "https://huggingface.co";
const ATTEMPTS: u32 = 5;

/// Where `fetch` puts a file.
pub fn path(dir: &Path, repo: &str, file: &str) -> PathBuf {
    dir.join(repo.replace('/', "--")).join(file)
}

/// Downloads `file` from `repo` unless it is already there. `progress` gets
/// (bytes done, bytes total) and returns false to cancel.
pub fn fetch(dir: &Path, repo: &str, file: &str, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<PathBuf> {
    let target = path(dir, repo, file);
    if target.exists() {
        return Ok(target);
    }
    fs::create_dir_all(target.parent().unwrap())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // Notices a connection that died in the middle of a file.
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into();
    let (size, sha256) = metadata(&agent, repo, file)?;

    let partial = target.with_extension("gguf.part");
    let mut attempt = 1;
    while let Err(e) = transfer(&agent, repo, file, &partial, size, progress) {
        ensure!(attempt < ATTEMPTS && !e.is::<Cancelled>(), e);
        eprintln!("download of {file} interrupted ({e:#}), resuming");
        std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
        attempt += 1;
    }

    if hash(&partial)? != sha256 {
        fs::remove_file(&partial)?;
        anyhow::bail!("{file} was corrupted in transit, please try again");
    }
    fs::rename(&partial, &target)?;
    Ok(target)
}

#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for Cancelled {}

/// True if the network failed, rather than Hugging Face refusing or this disk
/// being full. Trying again later is then likely to work.
pub fn is_offline(error: &anyhow::Error) -> bool {
    use ureq::Error::{ConnectionFailed, HostNotFound, Io, Timeout};
    error.chain().any(|cause| match cause.downcast_ref() {
        // A rejected certificate, which waiting does not fix.
        Some(Io(e)) => e.kind() != std::io::ErrorKind::InvalidData,
        Some(Timeout(_) | HostNotFound | ConnectionFailed) => true,
        _ => false,
    })
}

fn metadata(agent: &ureq::Agent, repo: &str, file: &str) -> Result<(u64, String)> {
    let url = format!("{HUB}/api/models/{repo}?blobs=true");
    let info: serde_json::Value = agent
        .get(&url)
        .call()
        .and_then(|mut r| r.body_mut().read_json())
        .with_context(|| format!("cannot reach Hugging Face for {repo}"))?;
    let entry = info["siblings"]
        .as_array()
        .and_then(|files| files.iter().find(|f| f["rfilename"] == file))
        .with_context(|| format!("{repo} has no file named {file}"))?;
    let size = entry["size"].as_u64().context("missing file size")?;
    let sha = entry["lfs"]["sha256"].as_str().context("missing checksum")?;
    Ok((size, sha.to_owned()))
}

fn transfer(
    agent: &ureq::Agent,
    repo: &str,
    file: &str,
    partial: &Path,
    size: u64,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<()> {
    let mut done = fs::metadata(partial).map_or(0, |m| m.len());
    if done == size {
        return Ok(());
    }
    if done > size {
        fs::remove_file(partial)?;
        done = 0;
    }
    let mut request = agent.get(format!("{HUB}/{repo}/resolve/main/{file}"));
    if done > 0 {
        request = request.header("Range", format!("bytes={done}-"));
    }
    let response = request.call()?;
    let mut out = if response.status() == 206 {
        OpenOptions::new().append(true).open(partial)?
    } else {
        done = 0;
        File::create(partial)?
    };
    let mut body = response.into_body().into_reader();
    let mut buffer = vec![0; 1 << 20];
    loop {
        // As a ureq error, `is_offline` can tell it from a failed write.
        let n = body.read(&mut buffer).map_err(ureq::Error::from)?;
        if n == 0 {
            break;
        }
        out.write_all(&buffer[..n])?;
        done += n as u64;
        if !progress(done, size) {
            return Err(Cancelled.into());
        }
    }
    ensure!(done == size, "connection closed after {done} of {size} bytes");
    Ok(())
}

fn hash(path: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn get(url: &str) -> anyhow::Error {
        ureq::get(url).call().context("cannot reach Hugging Face").unwrap_err()
    }

    #[test]
    fn only_network_failures_count_as_offline() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let refusal = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let _ = stream.read(&mut [0; 1024]);
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        assert!(!is_offline(&get(&url)));
        refusal.join().unwrap();
        // The server is gone now, so nobody is listening.
        assert!(is_offline(&get(&url)));

        let disk_full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(!is_offline(&disk_full.into()));
        assert!(!is_offline(&Cancelled.into()));
    }
}
