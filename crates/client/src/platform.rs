//! The few things each operating system does its own way.

pub use imp::*;

/// Where to show the overlay. In points on macOS and pixels on Windows, with
/// the top left corner of the main screen at zero.
pub struct Screen {
    pub area: eframe::egui::Rect,
    /// Units of `area` per point.
    pub scale: f32,
}

#[cfg(windows)]
mod imp {
    use super::Screen;
    use eframe::egui::{pos2, Rect};
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VK_CONTROL,
        VK_INSERT, VK_V,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId};

    /// Marks our mask key so that handy-keys ignores it, as it does its own.
    const MASK_MARKER: usize = 0x484B_4D4D;
    const MASK_KEY: u16 = 0xE8;

    fn send(keys: &[(u16, u32, usize)]) {
        let inputs: Vec<INPUT> = keys
            .iter()
            .map(|&(key, flags, extra)| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT { wVk: key, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: extra },
                },
            })
            .collect();
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    }

    /// A lone Alt or Win tap opens a menu, unless some key was pressed with it.
    pub fn mask_menu_key() {
        send(&[(MASK_KEY, 0, MASK_MARKER), (MASK_KEY, KEYEVENTF_KEYUP, MASK_MARKER)]);
    }

    fn with_ctrl(key: u16, flags: u32) {
        send(&[
            (VK_CONTROL, 0, 0),
            (key, flags, 0),
            (key, flags | KEYEVENTF_KEYUP, 0),
            (VK_CONTROL, KEYEVENTF_KEYUP, 0),
        ]);
    }

    pub fn paste() {
        with_ctrl(VK_V, 0);
    }

    /// Ctrl+Insert rather than Ctrl+C, which would interrupt a terminal.
    pub fn copy() {
        with_ctrl(VK_INSERT, KEYEVENTF_EXTENDEDKEY);
    }

    /// Program name, plus the page title for browsers.
    pub fn foreground_app() -> String {
        unsafe {
            let window = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return String::new();
            }
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);
            CloseHandle(process);
            if ok == 0 {
                return String::new();
            }
            let path = String::from_utf16_lossy(&buffer[..length as usize]);
            let file = path.rsplit('\\').next().unwrap_or_default();
            let name = file.strip_suffix(".exe").unwrap_or(file).to_owned();
            if !["chrome", "msedge", "firefox", "brave", "opera", "vivaldi"].contains(&name.to_lowercase().as_str()) {
                return name;
            }
            let length = GetWindowTextW(window, buffer.as_mut_ptr(), buffer.len() as i32).max(0) as usize;
            format!("{name}: {}", String::from_utf16_lossy(&buffer[..length]))
        }
    }

    /// The screen with the window that has the keyboard focus.
    pub fn focused_screen() -> Option<Screen> {
        unsafe {
            let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            let (mut dpi, mut dpi_y) = (0, 0);
            if GetMonitorInfoW(monitor, &mut info) == 0
                || GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) != 0
            {
                return None;
            }
            let r = info.rcMonitor;
            let area = Rect::from_min_max(pos2(r.left as f32, r.top as f32), pos2(r.right as f32, r.bottom as f32));
            Some(Screen { area, scale: dpi as f32 / 96.0 })
        }
    }

    pub fn accessibility_granted() -> bool {
        true
    }
    pub fn open_accessibility_settings() {}
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Screen;
    use eframe::egui::{pos2, vec2, Rect};
    use objc2_app_kit::{NSScreen, NSWorkspace};
    use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation};

    const KEY_C: u16 = 8;
    const KEY_V: u16 = 9;

    pub fn mask_menu_key() {}

    fn with_command(key: u16) {
        // A private source ignores modifiers the user may still be holding.
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(source.as_deref(), key, down);
            CGEvent::set_flags(event.as_deref(), CGEventFlags::MaskCommand);
            CGEvent::post(CGEventTapLocation::HIDEventTap, event.as_deref());
        }
    }

    pub fn paste() {
        with_command(KEY_V);
    }
    pub fn copy() {
        with_command(KEY_C);
    }

    pub fn foreground_app() -> String {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication();
        app.and_then(|a| a.localizedName()).map(|n| n.to_string()).unwrap_or_default()
    }

    /// The screen with the window that has the keyboard focus.
    pub fn focused_screen() -> Option<Screen> {
        let main_thread = objc2_foundation::MainThreadMarker::new()?;
        let frame = NSScreen::mainScreen(main_thread)?.frame();
        // macOS measures up from the bottom of the first screen.
        let first = NSScreen::screens(main_thread).firstObject()?.frame();
        let top = first.size.height - (frame.origin.y + frame.size.height);
        let size = vec2(frame.size.width as f32, frame.size.height as f32);
        Some(Screen { area: Rect::from_min_size(pos2(frame.origin.x as f32, top as f32), size), scale: 1.0 })
    }

    pub fn accessibility_granted() -> bool {
        handy_keys::check_accessibility()
    }
    pub fn open_accessibility_settings() {
        let _ = handy_keys::open_accessibility_settings();
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Screen;
    use enigo::{Direction, Enigo, Key, Keyboard, Settings};

    pub fn mask_menu_key() {}

    fn with_ctrl(key: Key) {
        let Ok(mut enigo) = Enigo::new(&Settings::default()) else { return };
        let _ = enigo.key(Key::Control, Direction::Press);
        let _ = enigo.key(key, Direction::Click);
        let _ = enigo.key(Key::Control, Direction::Release);
    }

    pub fn paste() {
        with_ctrl(Key::Unicode('v'));
    }
    pub fn copy() {
        with_ctrl(Key::Insert);
    }
    pub fn foreground_app() -> String {
        String::new()
    }
    pub fn focused_screen() -> Option<Screen> {
        None
    }
    pub fn accessibility_granted() -> bool {
        true
    }
    pub fn open_accessibility_settings() {}
}
