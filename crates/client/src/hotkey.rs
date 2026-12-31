//! One key drives everything:
//!
//! - tap it to start, tap again to stop
//! - hold it to talk, release to stop
//! - add Space for "ask", or Shift for "translate"
//! - Esc cancels
//!
//! Any other key pressed while the trigger is down means the user is typing a
//! shortcut or an AltGr character, so nothing happens.

use crate::settings::Trigger;
use crate::state::Shared;
use common::Mode;
use handy_keys::{Hotkey, Key, KeyEvent, KeyboardListener, Modifiers};
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Releasing sooner than this is a tap: keep recording until the next tap.
const TAP: Duration = Duration::from_millis(350);
/// Same, once Space or Shift was added, because two keys take longer to release.
const CHORD_TAP: Duration = Duration::from_millis(900);
/// Wait this long before recording, in case it turns out to be a shortcut.
const ARM_DELAY: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Start(Mode),
    SetMode(Mode),
    Stop,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    TriggerDown,
    TriggerUp,
    Mode(Mode),
    Escape,
    OtherKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// Trigger is down. `mode` is set once recording has started.
    Pressed {
        since: Instant,
        mode: Option<Mode>,
    },
    /// Recording hands-free.
    Latched,
    /// Ignoring everything until the trigger is released.
    Spent,
}

struct Machine {
    state: State,
}

impl Machine {
    /// Call when `ARM_DELAY` may have passed.
    fn tick(&mut self, now: Instant) -> Option<Command> {
        match self.state {
            State::Pressed { since, mode: None } if now - since >= ARM_DELAY => {
                self.state = State::Pressed { since, mode: Some(Mode::Dictate) };
                Some(Command::Start(Mode::Dictate))
            }
            _ => None,
        }
    }

    fn feed(&mut self, input: Input, now: Instant) -> Option<Command> {
        let (state, command) = match (self.state, input) {
            (State::Idle, Input::TriggerDown) => (State::Pressed { since: now, mode: None }, None),
            (State::Idle, Input::Escape) => (State::Idle, Some(Command::Cancel)),
            (State::Pressed { since, mode }, Input::TriggerUp) => match mode {
                None => (State::Latched, Some(Command::Start(Mode::Dictate))),
                Some(mode) => {
                    let limit = if mode == Mode::Dictate { TAP } else { CHORD_TAP };
                    if now - since < limit {
                        (State::Latched, None)
                    } else {
                        (State::Idle, Some(Command::Stop))
                    }
                }
            },
            (State::Pressed { since, mode }, Input::Mode(new)) => {
                let command = if mode.is_none() { Command::Start(new) } else { Command::SetMode(new) };
                (State::Pressed { since, mode: Some(new) }, (mode != Some(new)).then_some(command))
            }
            (State::Pressed { mode, .. }, Input::OtherKey | Input::Escape) => {
                (State::Spent, mode.map(|_| Command::Cancel))
            }
            (State::Latched, Input::TriggerDown) => (State::Spent, Some(Command::Stop)),
            (State::Latched, Input::Escape) => (State::Idle, Some(Command::Cancel)),
            (State::Spent, Input::TriggerUp) => (State::Idle, None),
            (state, _) => (state, None),
        };
        self.state = state;
        command
    }
}

fn modifier(trigger: Trigger) -> Modifiers {
    match trigger {
        Trigger::RightAlt => Modifiers::OPT_RIGHT,
        Trigger::RightCtrl => Modifiers::CTRL_RIGHT,
        Trigger::RightCmd => Modifiers::CMD_RIGHT,
        Trigger::Fn => Modifiers::FN,
    }
}

fn translate(event: &KeyEvent, trigger: Modifiers) -> Option<Input> {
    match (event.changed_modifier, event.key) {
        (Some(m), _) if m == trigger => Some(if event.is_key_down { Input::TriggerDown } else { Input::TriggerUp }),
        (Some(m), _) if event.is_key_down && Modifiers::SHIFT.contains(m) => Some(Input::Mode(Mode::Translate)),
        (None, Some(Key::Space)) if event.is_key_down => Some(Input::Mode(Mode::Ask)),
        (None, Some(Key::Escape)) if event.is_key_down => Some(Input::Escape),
        (None, Some(_)) if event.is_key_down => Some(Input::OtherKey),
        _ => None,
    }
}

/// Runs forever. Retries while the OS denies access, e.g. until the user
/// grants the accessibility permission on macOS.
pub fn listen(shared: Arc<Shared>, commands: Sender<Command>) {
    loop {
        let trigger = shared.settings().trigger;
        match open(modifier(trigger)) {
            Ok(listener) => {
                shared.set_hotkey_error(None);
                pump(&shared, &commands, &listener, trigger);
            }
            Err(e) => {
                shared.set_hotkey_error(Some(e.to_string()));
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

fn open(trigger: Modifiers) -> handy_keys::Result<KeyboardListener> {
    // Keep trigger+Space from reaching the app: it opens the window menu on Windows.
    let ask = Hotkey::new(trigger, Key::Space)?;
    KeyboardListener::new_with_blocking(Arc::new(Mutex::new(HashSet::from([ask])))).or_else(|_| KeyboardListener::new())
}

/// Returns when the trigger setting changes or the listener dies.
fn pump(shared: &Shared, commands: &Sender<Command>, listener: &KeyboardListener, trigger: Trigger) {
    let mut machine = Machine { state: State::Idle };
    let key = modifier(trigger);
    loop {
        let waiting = matches!(machine.state, State::Pressed { mode: None, .. });
        let timeout = if waiting { Duration::from_millis(20) } else { Duration::from_millis(500) };
        let command = match listener.recv_timeout(timeout) {
            Ok(event) => {
                shared.keys_held.store(!event.modifiers.is_empty(), Ordering::Relaxed);
                let input = translate(&event, key);
                if input == Some(Input::TriggerDown) && trigger != Trigger::RightCtrl {
                    crate::platform::mask_menu_key();
                }
                input.and_then(|i| machine.feed(i, Instant::now()))
            }
            Err(handy_keys::Error::Timeout) => machine.tick(Instant::now()),
            Err(_) => return,
        };
        if let Some(command) = command {
            let _ = commands.send(command);
        }
        if machine.state == State::Idle && shared.settings().trigger != trigger {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays inputs at the given milliseconds, ticking every 10 ms in between.
    fn play(script: &[(u64, Input)]) -> Vec<Command> {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut machine = Machine { state: State::Idle };
        let mut out = Vec::new();
        let mut now = 0;
        for (ms, input) in script {
            while now < *ms {
                out.extend(machine.tick(at(now)));
                now += 10;
            }
            out.extend(machine.feed(*input, at(*ms)));
        }
        out
    }
    use Command::*;
    use Input::{Escape, OtherKey, TriggerDown as Down, TriggerUp as Up};

    #[test]
    fn tap_starts_and_tap_stops() {
        let expected = [Start(Mode::Dictate), Stop];
        assert_eq!(play(&[(0, Down), (60, Up), (3000, Down), (3060, Up)]), expected);
        assert_eq!(play(&[(0, Down), (200, Up), (3000, Down), (3900, Up)]), expected);
    }

    #[test]
    fn typing_while_hands_free_keeps_recording() {
        assert_eq!(play(&[(0, Down), (60, Up), (500, OtherKey), (600, OtherKey)]), [Start(Mode::Dictate)]);
    }

    #[test]
    fn hold_to_talk() {
        assert_eq!(play(&[(0, Down), (2000, Up)]), [Start(Mode::Dictate), Stop]);
    }

    #[test]
    fn altgr_characters_and_shortcuts_do_nothing() {
        assert_eq!(play(&[(0, Down), (80, OtherKey), (150, OtherKey), (200, Up)]), []);
        assert_eq!(play(&[(0, Down), (400, OtherKey), (500, Up)]), [Start(Mode::Dictate), Cancel]);
    }

    #[test]
    fn chords_pick_the_mode() {
        let ask = Input::Mode(Mode::Ask);
        assert_eq!(play(&[(0, Down), (80, ask), (400, Up), (3000, Down)]), [Start(Mode::Ask), Stop]);
        let translate = Input::Mode(Mode::Translate);
        assert_eq!(
            play(&[(0, Down), (200, translate), (3000, Up)]),
            [Start(Mode::Dictate), SetMode(Mode::Translate), Stop]
        );
        assert_eq!(play(&[(0, ask), (100, translate)]), []);
    }

    #[test]
    fn escape_cancels() {
        assert_eq!(
            play(&[(0, Down), (60, Up), (900, Escape), (1000, Down), (1050, Up)]).last(),
            Some(&Start(Mode::Dictate))
        );
        assert_eq!(play(&[(0, Down), (60, Up), (900, Escape)]), [Start(Mode::Dictate), Cancel]);
    }
}
