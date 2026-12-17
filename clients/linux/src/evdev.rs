//! The user's own mouse, touchpad and keyboard on Wayland, read from the
//! kernel's event devices (`/dev/input/event*`) without consuming anything.
//!
//! A Wayland client can not see global input, and the stop shortcut alone
//! tells nothing about a hand on the mouse. Drive mode needs to know: the
//! moment the user moves the pointer, clicks, scrolls or types, the agent
//! lets go. Reading the devices needs the `input` group (or a seat ACL);
//! without it drive mode is refused on Wayland.
//!
//! What the agent posts never shows up here: it goes through the
//! compositor's virtual pointer and keyboard ([`crate::wl_input`]) or the
//! RemoteDesktop portal, not through a kernel device.
//!
//! The mapping ([`Tracker`]) and the shared state ([`Activity`]) are pure
//! and tested on any OS; the reader threads run on Linux only.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Instant;

use freefall_client_core::safety::UserEventKind;

pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;

const KEY_ESC: u16 = 1;
/// BTN_MISC up to (not including) KEY_OK: mouse, joystick, pad and tool buttons.
const BUTTONS: std::ops::Range<u16> = 0x100..0x160;
/// BTN_TOOL_PEN .. BTN_TOOL_QUADTAP: what touches a pad, not a click.
const TOOLS: std::ops::RangeInclusive<u16> = 0x140..=0x14f;
const BTN_TOUCH: u16 = 0x14a;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
/// REL_HWHEEL, REL_WHEEL and their high-resolution twins.
const WHEELS: [u16; 4] = [6, 8, 11, 12];
/// ABS_X, ABS_Y, ABS_MT_POSITION_X, ABS_MT_POSITION_Y.
const POSITIONS: [u16; 4] = [0, 1, 0x35, 0x36];
/// Left and right Ctrl, Shift, Alt and Super.
const MODIFIERS: [u16; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

/// A burst of pointer motion is a takeover: this many moves within the window
/// (the core arbiter's rule, `safety::InputArbiter`).
pub const MOVES_FOR_TAKEOVER: usize = 3;
pub const MOVE_WINDOW_S: f64 = 0.25;
/// Motion is reported at most this often per device: a mouse sends up to a
/// thousand events a second, and a single bump of the desk must not look
/// like a burst.
pub const MOVE_INTERVAL_S: f64 = 0.04;

/// One device's state: what its raw events mean.
#[derive(Debug, Default)]
pub struct Tracker {
    /// A finger or pen is on the surface: only then do absolute positions
    /// count as motion (an accelerometer also reports ABS_X and ABS_Y).
    touching: bool,
    last_move: Option<f64>,
}

/// What one raw event was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fed {
    pub kind: Option<UserEventKind>,
    /// +1 when a modifier went down, -1 when it came up.
    pub modifier: i64,
}

impl Tracker {
    pub fn feed(&mut self, kind: u16, code: u16, value: i32, t: f64) -> Fed {
        let none = Fed {
            kind: None,
            modifier: 0,
        };
        let some = |kind| Fed {
            kind: Some(kind),
            modifier: 0,
        };
        match kind {
            EV_KEY if code == BTN_TOUCH => {
                self.touching = value != 0;
                // A tap is a click the kernel never reports as a button.
                if value == 1 { self.motion(t) } else { none }
            }
            EV_KEY if TOOLS.contains(&code) => none,
            EV_KEY if BUTTONS.contains(&code) => match value {
                1 => some(UserEventKind::MouseDown),
                0 => some(UserEventKind::MouseUp),
                _ => none,
            },
            EV_KEY => {
                let modifier = MODIFIERS.contains(&code);
                match value {
                    1 => Fed {
                        kind: Some(UserEventKind::KeyDown {
                            escape: code == KEY_ESC,
                        }),
                        modifier: modifier as i64,
                    },
                    0 => Fed {
                        kind: Some(UserEventKind::KeyUp),
                        modifier: -(modifier as i64),
                    },
                    _ => none, // autorepeat
                }
            }
            EV_REL if code == REL_X || code == REL_Y => self.motion(t),
            EV_REL if WHEELS.contains(&code) => some(UserEventKind::Scroll),
            EV_ABS if self.touching && POSITIONS.contains(&code) => self.motion(t),
            _ => none,
        }
    }

    fn motion(&mut self, t: f64) -> Fed {
        if self.last_move.is_some_and(|last| t - last < MOVE_INTERVAL_S) {
            return Fed {
                kind: None,
                modifier: 0,
            };
        }
        self.last_move = Some(t);
        Fed {
            kind: Some(UserEventKind::MouseMove),
            modifier: 0,
        }
    }
}

/// What the input backend asks while it posts: did the user just take over,
/// and do they hold a modifier? Written by the reader threads.
#[derive(Debug)]
pub struct Activity {
    epoch: Instant,
    /// Milliseconds since `epoch` of the last takeover input, plus one
    /// (zero: none yet).
    last_takeover: AtomicU64,
    /// Modifier keys the user holds now, over all keyboards.
    modifiers: AtomicI64,
}

impl Default for Activity {
    fn default() -> Self {
        Activity::new()
    }
}

impl Activity {
    pub fn new() -> Self {
        Activity {
            epoch: Instant::now(),
            last_takeover: AtomicU64::new(0),
            modifiers: AtomicI64::new(0),
        }
    }
    /// Seconds since this monitor started: the clock of every event.
    pub fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }
    pub fn mark_takeover(&self, t: f64) {
        self.last_takeover
            .fetch_max((t.max(0.0) * 1000.0) as u64 + 1, Ordering::Relaxed);
    }
    /// Forget the takeover: the input was the user answering a question the
    /// agent asked (a confirmation), not taking the pointer back.
    pub fn forgive(&self) {
        self.last_takeover.store(0, Ordering::Relaxed);
    }
    /// The time of the last takeover input, if any.
    pub fn last_takeover(&self) -> Option<f64> {
        match self.last_takeover.load(Ordering::Relaxed) {
            0 => None,
            ms => Some((ms - 1) as f64 / 1000.0),
        }
    }
    /// True when the user took over at or after `since`.
    pub fn taken_over_since(&self, since: f64) -> bool {
        self.last_takeover().is_some_and(|t| t >= since)
    }
    pub fn modifier(&self, delta: i64) {
        if delta != 0 {
            // A key held before the monitor started comes up without ever
            // going down: never count below zero.
            let _ = self
                .modifiers
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some((n + delta).max(0)));
        }
    }
    pub fn user_holds_modifier(&self) -> bool {
        self.modifiers.load(Ordering::Relaxed) > 0
    }
}

/// The takeover rule for one device, fed with what [`Tracker`] reports: a
/// key or button press and a scroll at once, pointer motion as a burst.
#[derive(Debug, Default)]
pub struct Takeover {
    moves: Vec<f64>,
}

impl Takeover {
    pub fn observe(&mut self, kind: UserEventKind, t: f64) -> bool {
        match kind {
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll => true,
            UserEventKind::MouseMove => {
                self.moves.retain(|m| t - m <= MOVE_WINDOW_S);
                self.moves.push(t);
                self.moves.len() >= MOVES_FOR_TAKEOVER
            }
            UserEventKind::KeyUp | UserEventKind::MouseUp => false,
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::start_monitor;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::Read;
    use std::sync::Arc;
    use std::sync::mpsc::Sender;

    use freefall_client_core::safety::UserEvent;

    use crate::monitor::Signal;

    /// `struct input_event`: a timeval (two longs), type, code, value.
    const EVENT_SIZE: usize = 2 * std::mem::size_of::<usize>() + 8;

    /// Watch every readable event device, one thread each. Returns how many
    /// are watched; fails when there is none (no permission).
    pub fn start_monitor(tx: Sender<Signal>, activity: Arc<Activity>) -> Result<usize, String> {
        let dir = std::fs::read_dir("/dev/input").map_err(|err| format!("/dev/input: {err}"))?;
        let mut watched = 0;
        let mut denied = 0;
        for entry in dir.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with("event") {
                continue;
            }
            let file = match std::fs::File::open(entry.path()) {
                Ok(f) => f,
                Err(_) => {
                    denied += 1;
                    continue;
                }
            };
            let tx = tx.clone();
            let activity = activity.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("freefall-{}", name.to_string_lossy()))
                .spawn(move || watch(file, tx, activity));
            if spawned.is_ok() {
                watched += 1;
            }
        }
        if watched == 0 {
            return Err(format!(
                "cannot read the input devices in /dev/input ({denied} refused): add your user to the \
                 `input` group (sudo usermod -aG input $USER, then log in again)"
            ));
        }
        Ok(watched)
    }

    fn watch(mut file: std::fs::File, tx: Sender<Signal>, activity: Arc<Activity>) {
        let mut tracker = Tracker::default();
        let mut takeover = Takeover::default();
        let mut buf = [0u8; EVENT_SIZE * 64];
        let long = std::mem::size_of::<usize>();
        loop {
            // An unplugged device ends its thread; the others go on.
            let Ok(n) = file.read(&mut buf) else { return };
            if n == 0 {
                return;
            }
            let t = activity.now();
            for ev in buf[..n].chunks_exact(EVENT_SIZE) {
                let ev = &ev[2 * long..];
                let kind = u16::from_ne_bytes([ev[0], ev[1]]);
                let code = u16::from_ne_bytes([ev[2], ev[3]]);
                let value = i32::from_ne_bytes([ev[4], ev[5], ev[6], ev[7]]);
                let fed = tracker.feed(kind, code, value, t);
                activity.modifier(fed.modifier);
                let Some(kind) = fed.kind else { continue };
                if takeover.observe(kind, t) {
                    activity.mark_takeover(t);
                }
                if tx.send(Signal::User(UserEvent { kind, tag: 0, t })).is_err() {
                    return; // the session ended
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(t: &mut Tracker, events: &[(u16, u16, i32, f64)]) -> Vec<UserEventKind> {
        events
            .iter()
            .filter_map(|(k, c, v, at)| t.feed(*k, *c, *v, *at).kind)
            .collect()
    }

    #[test]
    fn keys_buttons_wheels_and_motion_map_to_user_events() {
        let mut t = Tracker::default();
        assert_eq!(
            kinds(
                &mut t,
                &[
                    (EV_KEY, 1, 1, 0.0),     // Esc down
                    (EV_KEY, 1, 2, 0.1),     // autorepeat
                    (EV_KEY, 1, 0, 0.2),     // Esc up
                    (EV_KEY, 30, 1, 0.3),    // A down
                    (EV_KEY, 0x110, 1, 0.4), // left button
                    (EV_KEY, 0x110, 0, 0.5),
                    (EV_REL, 8, -1, 0.6),  // wheel
                    (EV_REL, 0, 3, 0.7),   // x motion
                    (4, 4, 30, 0.8),       // EV_MSC scan code
                    (0, 0, 0, 0.8),        // EV_SYN
                    (EV_KEY, 240, 1, 0.9), // KEY_UNKNOWN is still a key
                ]
            ),
            vec![
                UserEventKind::KeyDown { escape: true },
                UserEventKind::KeyUp,
                UserEventKind::KeyDown { escape: false },
                UserEventKind::MouseDown,
                UserEventKind::MouseUp,
                UserEventKind::Scroll,
                UserEventKind::MouseMove,
                UserEventKind::KeyDown { escape: false },
            ]
        );
    }

    #[test]
    fn absolute_positions_count_only_while_touching() {
        let mut t = Tracker::default();
        // An accelerometer: ABS_X and ABS_Y for ever, no touch.
        assert!(kinds(&mut t, &[(EV_ABS, 0, 12, 0.0), (EV_ABS, 1, 9, 0.5)]).is_empty());
        // A touchpad: the touch itself (a tap) and the finger moving.
        assert_eq!(
            kinds(
                &mut t,
                &[
                    (EV_KEY, 0x145, 1, 1.0), // BTN_TOOL_FINGER: not a click
                    (EV_KEY, BTN_TOUCH, 1, 1.0),
                    (EV_ABS, 0x35, 500, 1.1),
                    (EV_ABS, 0x36, 300, 1.2),
                    (EV_ABS, 0x3a, 40, 1.3), // pressure
                    (EV_KEY, BTN_TOUCH, 0, 1.4),
                    (EV_ABS, 0x35, 501, 1.5),
                ]
            ),
            vec![UserEventKind::MouseMove; 3]
        );
    }

    #[test]
    fn motion_is_rate_limited_and_a_burst_takes_over() {
        let mut t = Tracker::default();
        let mut take = Takeover::default();
        // A 1000 Hz mouse for 30 ms: one report, no takeover (a bumped desk).
        let mut reported = 0;
        let mut taken = false;
        for i in 0..30 {
            let at = i as f64 / 1000.0;
            if let Some(kind) = t.feed(EV_REL, REL_X, 1, at).kind {
                reported += 1;
                taken |= take.observe(kind, at);
            }
        }
        assert_eq!((reported, taken), (1, false));
        // The hand stays on it: a burst within a quarter second.
        for i in 30..130 {
            let at = i as f64 / 1000.0;
            if let Some(kind) = t.feed(EV_REL, REL_Y, 1, at).kind {
                taken |= take.observe(kind, at);
            }
        }
        assert!(taken);
        // Slow, separate nudges never add up.
        let mut slow = Takeover::default();
        assert!(!(0..10).any(|i| slow.observe(UserEventKind::MouseMove, i as f64 * 0.2)));
        // A click, a key and a scroll take over at once; releases never do.
        for kind in [
            UserEventKind::MouseDown,
            UserEventKind::Scroll,
            UserEventKind::KeyDown { escape: false },
        ] {
            assert!(Takeover::default().observe(kind, 0.0));
        }
        assert!(!Takeover::default().observe(UserEventKind::MouseUp, 0.0));
        assert!(!Takeover::default().observe(UserEventKind::KeyUp, 0.0));
    }

    #[test]
    fn activity_remembers_the_takeover_and_held_modifiers() {
        let a = Activity::new();
        assert_eq!(a.last_takeover(), None);
        assert!(!a.taken_over_since(0.0));
        a.mark_takeover(1.5);
        a.mark_takeover(1.2); // an older event from another device's thread
        assert_eq!(a.last_takeover(), Some(1.5));
        assert!(a.taken_over_since(1.5) && !a.taken_over_since(1.6));
        a.forgive();
        assert!(!a.taken_over_since(0.0), "answering a confirmation is no takeover");
        a.mark_takeover(1.5);
        let mut t = Tracker::default();
        a.modifier(t.feed(EV_KEY, 29, 0, 0.0).modifier); // Ctrl up, held before the start
        assert!(!a.user_holds_modifier());
        a.modifier(t.feed(EV_KEY, 42, 1, 0.1).modifier); // Shift down
        a.modifier(t.feed(EV_KEY, 30, 1, 0.2).modifier); // A: no modifier
        assert!(a.user_holds_modifier());
        a.modifier(t.feed(EV_KEY, 42, 0, 0.3).modifier);
        assert!(!a.user_holds_modifier());
    }
}
