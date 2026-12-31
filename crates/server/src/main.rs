mod app;
mod catalog;
mod dictate;
mod worker;

use anyhow::{bail, Context, Result};
use app::{App, Config};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use common::{ApiError, DictateRequest, DictateResponse, DEFAULT_PORT, DISCOVERY_PORT, DISCOVERY_PROBE};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use worker::Engine;

/// About fifty minutes of audio.
const MAX_BODY: usize = 100 << 20;

const HELP: &str = "\
typeless-server: local speech-to-text server for typeless-free

Usage: typeless-server [options]
  --port <n>       Port to listen on (default 4890)
  --token <text>   Require this token from clients (default: open to the local network)
  --data <dir>     Where models and settings are stored
  --autostart on|off   Start with Windows, then exit
  --help";

struct Args {
    port: u16,
    token: Option<String>,
    data: PathBuf,
}

fn parse_args() -> Result<Option<Args>> {
    let data = dirs::data_local_dir().context("no home directory")?.join("typeless-free");
    let mut parsed = Args { port: DEFAULT_PORT, token: std::env::var("TYPELESS_TOKEN").ok(), data };
    let mut args = std::env::args().skip(1);
    let mut kept = Vec::new();
    let mut autostart = None;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{HELP}");
            return Ok(None);
        }
        let value = args.next().with_context(|| format!("{arg} needs a value\n\n{HELP}"))?;
        match arg.as_str() {
            "--port" => parsed.port = value.parse().context("--port must be a number")?,
            "--token" => parsed.token = Some(value.clone()),
            "--data" => parsed.data = value.clone().into(),
            "--autostart" => {
                autostart = Some(value);
                continue;
            }
            _ => bail!("unknown option {arg}\n\n{HELP}"),
        }
        kept.extend([arg, value]);
    }
    if let Some(value) = autostart {
        set_autostart(&value, &kept)?;
        return Ok(None);
    }
    Ok(Some(parsed))
}

fn set_autostart(value: &str, args: &[String]) -> Result<()> {
    if !cfg!(windows) {
        bail!("--autostart only works on Windows");
    }
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let mut command = std::process::Command::new("reg");
    match value {
        "on" => {
            let mut line = format!("\"{}\"", std::env::current_exe()?.display());
            for arg in args {
                line += &format!(" \"{arg}\"");
            }
            command.args(["add", KEY, "/v", "typeless-server", "/d", &line, "/f"]);
        }
        "off" => {
            command.args(["delete", KEY, "/v", "typeless-server", "/f"]);
        }
        _ => bail!("--autostart takes on or off"),
    }
    if !command.status()?.success() {
        bail!("could not change the startup entry");
    }
    Ok(())
}

fn main() -> Result<()> {
    let Some(args) = parse_args()? else { return Ok(()) };
    // Workers inherit this: a missing vulkan-1.dll becomes an error we can
    // handle instead of a dialog box nobody sees.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS};
        SetErrorMode(SEM_FAILCRITICALERRORS);
    }

    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, args.port))
            .await
            .with_context(|| format!("cannot listen on port {} (is the server already running?)", args.port))?;
        let app = App::new(args.data, args.port, args.token)?;

        println!("typeless-server {}", env!("CARGO_PKG_VERSION"));
        println!("Dashboard:           http://localhost:{}", app.port);
        for url in urls(app.port) {
            println!("Server link (LAN):   {url}");
        }
        println!("Data folder:         {}\n", app.data.display());
        std::thread::spawn({
            let port = app.port;
            move || answer_discovery(port)
        });

        axum::serve(listener, router(app)).await?;
        Ok(())
    })
}

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/config", post(set_config))
        .route("/api/dictate", post(dictate))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize))
        .route("/", get(|| async { Html(include_str!("dashboard.html")) }))
        .with_state(app)
}

fn failure(status: StatusCode, error: impl std::fmt::Display) -> Response {
    (status, Json(ApiError { error: error.to_string() })).into_response()
}

async fn authorize(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if let Some(token) = &app.token {
        let sent = request.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok());
        if sent.and_then(|v| v.strip_prefix("Bearer ")) != Some(token) {
            return failure(StatusCode::UNAUTHORIZED, "this server needs an access token");
        }
    }
    next.run(request).await
}

async fn status(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "urls": urls(app.port),
        "speech": app.status(Engine::Speech),
        "language": app.status(Engine::Language),
        "config": app.config(),
        "catalog": catalog::CATALOG,
    }))
}

async fn set_config(State(app): State<Arc<App>>, Json(config): Json<Config>) -> Response {
    match app.set_config(config) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => failure(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

/// Body: one line of JSON (`DictateRequest`), then raw 16 kHz mono s16le audio.
async fn dictate(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let Some(split) = body.iter().position(|b| *b == b'\n') else {
        return failure(StatusCode::BAD_REQUEST, "malformed request");
    };
    let request: DictateRequest = match serde_json::from_slice(&body[..split]) {
        Ok(r) => r,
        Err(e) => return failure(StatusCode::BAD_REQUEST, e),
    };
    let work = move || {
        let pcm = common::pcm_from_bytes(&body[split + 1..]);
        dictate::run(&app, &request, &pcm)
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(response)) => Json::<DictateResponse>(response).into_response(),
        Ok(Err(e)) => failure(StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}")),
        Err(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}

fn urls(port: u16) -> Vec<String> {
    let mut addresses: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(ip) if ip.is_private() => Some(ip),
            _ => None,
        })
        .collect();
    // Home networks first; 172.16/12 is mostly virtual adapters (WSL, Docker).
    addresses.sort_by_key(|ip| (ip.octets()[0] == 172, ip.octets()[0] == 10, *ip));
    addresses.iter().map(|ip| format!("http://{ip}:{port}")).collect()
}

/// Lets clients find the server by broadcasting on the local network.
fn answer_discovery(port: u16) {
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)) else {
        return eprintln!("discovery is unavailable: UDP port {DISCOVERY_PORT} is in use");
    };
    let mut buffer = [0; 64];
    loop {
        if let Ok((n, from)) = socket.recv_from(&mut buffer) {
            if &buffer[..n] == DISCOVERY_PROBE {
                let _ = socket.send_to(port.to_string().as_bytes(), from);
            }
        }
    }
}
