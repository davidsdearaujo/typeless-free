//! Talks to the server.

use crate::settings::{Settings, Speech};
use anyhow::{anyhow, bail, Result};
use common::{pcm_to_bytes, ApiError, DictateRequest, DictateResponse, DISCOVERY_PORT, DISCOVERY_PROBE};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(4)))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

fn read<T: serde::de::DeserializeOwned>(
    settings: &Settings,
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<T> {
    let mut response = result.map_err(|e| anyhow!("{:#}: {e}", unreachable(settings)))?;
    if !response.status().is_success() {
        let status = response.status();
        let error = response.body_mut().read_json::<ApiError>().map(|e| e.error).unwrap_or_default();
        let mut letters = error.chars();
        match letters.next() {
            Some(first) => bail!("{}{}", first.to_uppercase(), letters.as_str()),
            None => bail!("The server answered {status}"),
        }
    }
    response.body_mut().read_json().map_err(|_| anyhow!("{} is not a typeless-free server", settings.server_url()))
}

pub fn unreachable(settings: &Settings) -> anyhow::Error {
    if settings.server.trim().is_empty() {
        // That choice hides the link.
        let hidden = settings.speech == Speech::Local;
        let hint = if hidden { ". Pick Automatic in the settings to set one" } else { "" };
        return anyhow!("No server link is set{hint}");
    }
    anyhow!("Cannot reach the server at {}", settings.server_url())
}

/// Quickly tells whether anything answers at the server link.
pub fn reachable(settings: &Settings) -> bool {
    !settings.server.trim().is_empty()
        && agent(Duration::from_secs(2)).get(format!("{}/api/status", settings.server_url())).call().is_ok()
}

pub fn dictate(settings: &Settings, request: &DictateRequest, pcm: &[i16]) -> Result<DictateResponse> {
    if settings.server.trim().is_empty() {
        return Err(unreachable(settings));
    }
    let mut body = serde_json::to_vec(request)?;
    body.push(b'\n');
    body.extend(pcm_to_bytes(pcm));
    let result = agent(Duration::from_secs(300))
        .post(format!("{}/api/dictate", settings.server_url()))
        .header("Authorization", format!("Bearer {}", settings.token))
        .content_type("application/octet-stream")
        .send(&body);
    read(settings, result)
}

/// A one-line summary of the server's state, or why it cannot be used.
pub fn check(settings: &Settings) -> Result<String> {
    let result = agent(Duration::from_secs(8))
        .get(format!("{}/api/status", settings.server_url()))
        .header("Authorization", format!("Bearer {}", settings.token))
        .call();
    let status: serde_json::Value = read(settings, result)?;
    let describe = |engine: &serde_json::Value| match engine["state"].as_str() {
        Some("ready") => format!("ready on {}", engine["device"].as_str().unwrap_or("?")),
        Some("downloading") => {
            let percent = engine["done"].as_u64().unwrap_or(0) * 100 / engine["total"].as_u64().unwrap_or(1).max(1);
            format!("downloading ({percent}%)")
        }
        Some("failed") => format!("failed: {}", engine["error"].as_str().unwrap_or("?")),
        Some(other) => other.to_owned(),
        None => "unknown".into(),
    };
    Ok(format!("Connected. Speech {}. Language model {}.", describe(&status["speech"]), describe(&status["language"])))
}

/// Broadcasts on every network and returns the link of the first server to answer.
pub fn discover() -> Result<String> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(300)))?;
    let mut targets = vec![Ipv4Addr::BROADCAST];
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v4) = interface.addr {
            targets.push(v4.broadcast.unwrap_or(v4.ip));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut buffer = [0; 16];
    while Instant::now() < deadline {
        for target in &targets {
            let _ = socket.send_to(DISCOVERY_PROBE, (*target, DISCOVERY_PORT));
        }
        if let Ok((n, from)) = socket.recv_from(&mut buffer) {
            if let (IpAddr::V4(ip), Ok(port)) = (from.ip(), String::from_utf8_lossy(&buffer[..n]).parse::<u16>()) {
                return Ok(format!("http://{ip}:{port}"));
            }
        }
    }
    bail!("No server found. Is it running, and allowed through the Windows firewall?")
}
