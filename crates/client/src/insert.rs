//! Moves text in and out of the foreground application through the clipboard.

use crate::platform;
use crate::state::Shared;
use anyhow::{Context, Result};
use arboard::Clipboard;
use std::sync::atomic::Ordering;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How long applications get to read the clipboard before it is restored.
const PASTE_GRACE: Duration = Duration::from_millis(500);

enum Saved {
    Text(String),
    Image(arboard::ImageData<'static>),
    Nothing,
}

fn save(clipboard: &mut Clipboard) -> Saved {
    if let Ok(text) = clipboard.get_text() {
        return Saved::Text(text);
    }
    clipboard.get_image().map_or(Saved::Nothing, Saved::Image)
}

fn restore(clipboard: &mut Clipboard, saved: Saved) {
    let _ = match saved {
        Saved::Text(text) => clipboard.set_text(text),
        Saved::Image(image) => clipboard.set_image(image),
        Saved::Nothing => clipboard.clear(),
    };
}

/// A held trigger key would turn Ctrl+V into something else.
fn wait_for_released_keys(shared: &Shared) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while shared.keys_held.load(Ordering::Relaxed) && Instant::now() < deadline {
        sleep(Duration::from_millis(15));
    }
}

pub fn insert(shared: &Shared, text: &str) -> Result<()> {
    wait_for_released_keys(shared);
    let mut clipboard = Clipboard::new().context("cannot open the clipboard")?;
    let saved = save(&mut clipboard);
    let set = clipboard.set();
    #[cfg(windows)]
    let set = arboard::SetExtWindows::exclude_from_history(set);
    #[cfg(target_os = "macos")]
    let set = arboard::SetExtApple::exclude_from_history(set);
    set.text(text).context("cannot write to the clipboard")?;
    sleep(Duration::from_millis(40));
    platform::paste();
    sleep(PASTE_GRACE);
    // Leave it alone if the user copied something in the meantime.
    if clipboard.get_text().is_ok_and(|now| now == text) {
        restore(&mut clipboard, saved);
    }
    Ok(())
}

pub fn selected_text(shared: &Shared) -> String {
    wait_for_released_keys(shared);
    let Ok(mut clipboard) = Clipboard::new() else { return String::new() };
    let saved = save(&mut clipboard);
    let _ = clipboard.clear();
    platform::copy();
    let mut selection = String::new();
    for _ in 0..15 {
        sleep(Duration::from_millis(20));
        if let Ok(text) = clipboard.get_text() {
            if !text.is_empty() {
                selection = text;
                break;
            }
        }
    }
    restore(&mut clipboard, saved);
    selection
}
