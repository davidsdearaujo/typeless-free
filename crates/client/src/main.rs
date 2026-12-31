#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod audio;
mod claude;
mod controller;
mod dictate;
mod history;
mod hotkey;
mod insert;
mod local;
mod platform;
mod settings;
mod state;
mod training;
mod ui;

use anyhow::Result;
use eframe::egui::ViewportBuilder;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;
use std::sync::Arc;

/// Held by the running instance. Starting the app again pokes this port,
/// which opens the settings of the first one.
const INSTANCE_PORT: u16 = 48_904;

fn main() -> Result<()> {
    let Ok(instance) = UdpSocket::bind((Ipv4Addr::LOCALHOST, INSTANCE_PORT)) else {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?.send_to(b"settings", (Ipv4Addr::LOCALHOST, INSTANCE_PORT))?;
        return Ok(());
    };

    let shared = Arc::new(state::Shared::new(settings::Settings::load()));
    local::prepare(&shared);
    let (commands_tx, commands) = channel();
    let (retry_tx, retries) = channel();
    std::thread::spawn({
        let shared = shared.clone();
        move || {
            while instance.recv(&mut [0; 16]).is_ok() {
                shared.open_settings.store(true, Ordering::Relaxed);
                shared.repaint();
            }
        }
    });
    std::thread::spawn({
        let shared = shared.clone();
        move || hotkey::listen(shared, commands_tx)
    });
    std::thread::spawn({
        let shared = shared.clone();
        move || controller::Controller::new(shared).run(commands, retries)
    });

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("typeless-free")
            .with_inner_size([1.0, 1.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(false)
            .with_resizable(false)
            .with_taskbar(false)
            .with_active(false)
            .with_mouse_passthrough(true)
            .with_always_on_top(),
        ..Default::default()
    };
    eframe::run_native(
        "typeless-free",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "macos")]
            hide_from_dock();
            Ok(Box::new(ui::App::new(cc, shared, retry_tx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(target_os = "macos")]
fn hide_from_dock() {
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    if let Some(main_thread) = objc2_foundation::MainThreadMarker::new() {
        NSApplication::sharedApplication(main_thread).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
}

fn autostart() -> Result<auto_launch::AutoLaunch> {
    let mut path = std::env::current_exe()?.to_string_lossy().into_owned();
    if cfg!(windows) {
        path = format!("\"{path}\"");
    }
    let mut builder = auto_launch::AutoLaunchBuilder::new();
    builder.set_app_name("typeless-free").set_app_path(&path);
    #[cfg(target_os = "macos")]
    builder.set_use_launch_agent(true);
    Ok(builder.build()?)
}

fn autostart_enabled() -> bool {
    autostart().is_ok_and(|a| a.is_enabled().unwrap_or(false))
}

fn set_autostart(on: bool) -> Result<()> {
    let entry = autostart()?;
    if on {
        entry.enable()?
    } else {
        entry.disable()?
    }
    Ok(())
}
