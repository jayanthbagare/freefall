//! Drive-mode input on Wayland compositors without the RemoteDesktop portal
//! (Hyprland, sway and other wlroots-style compositors): the compositor's own
//! virtual pointer (`zwlr_virtual_pointer_v1`) and virtual keyboard
//! (`zwp_virtual_keyboard_v1`).
//!
//! The pointer moves in absolute positions over the whole layout (every
//! output's logical rectangle, from xdg-output). The keyboard brings its own
//! keymap with one key per keysym the agent presses, so any character types
//! whatever layout the user has, and the user's keyboard is never remapped.
//!
//! The user comes first: with the device monitor ([`crate::evdev`]) a post is
//! refused while the user holds a modifier and cut short the moment they move
//! the pointer, click, scroll or type. What was held is let go by the session.
//!
//! The keymap and the coordinate mapping are pure and tested on any OS.

use freefall_client_core::lines::Button;

use crate::keysyms;

/// The layout the absolute pointer maps onto: the bounding box of every
/// output, in the compositor's logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Layout {
    /// The bounding box of `[x, y, w, h]` output rectangles.
    pub fn around(outputs: &[[i32; 4]]) -> Option<Layout> {
        let seen: Vec<_> = outputs.iter().filter(|o| o[2] > 0 && o[3] > 0).collect();
        let x = seen.iter().map(|o| o[0]).min()?;
        let y = seen.iter().map(|o| o[1]).min()?;
        let right = seen.iter().map(|o| o[0] + o[2]).max()?;
        let bottom = seen.iter().map(|o| o[1] + o[3]).max()?;
        Some(Layout {
            x,
            y,
            w: (right - x) as u32,
            h: (bottom - y) as u32,
        })
    }

    /// A global point as `motion_absolute` wants it: a position inside the
    /// layout, clamped to it.
    pub fn absolute(&self, x: f64, y: f64) -> (u32, u32) {
        let inside = |v: f64, origin: i32, extent: u32| {
            (v - origin as f64).floor().clamp(0.0, extent.saturating_sub(1) as f64) as u32
        };
        (inside(x, self.x, self.w), inside(y, self.y, self.h))
    }
}

/// xkb modifier bits (the real modifiers, in the order every keymap has them).
pub const MOD_SHIFT: u32 = 1;
pub const MOD_CONTROL: u32 = 4;
pub const MOD_ALT: u32 = 8;
pub const MOD_SUPER: u32 = 64;

/// The modifier a keysym is, with its name in `modifier_map`.
pub fn modifier(keysym: u32) -> Option<(u32, &'static str)> {
    match keysym {
        0xffe1 | 0xffe2 => Some((MOD_SHIFT, "Shift")),
        0xffe3 | 0xffe4 => Some((MOD_CONTROL, "Control")),
        0xffe9 | 0xffea => Some((MOD_ALT, "Mod1")),
        0xffeb | 0xffec => Some((MOD_SUPER, "Mod4")),
        _ => None,
    }
}

/// The virtual keyboard's keymap: one key per keysym, in the order they were
/// first needed. A key keeps its code for good, so a new keysym never moves
/// a key that is held.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Keymap {
    syms: Vec<u32>,
}

/// xkb keycodes are evdev codes plus 8, and X clients stop at 255.
pub const MAX_KEYS: usize = 240;

impl Keymap {
    /// The evdev key code for `keysym`, and whether the keymap grew (it has
    /// to be sent to the compositor again before the key is used).
    pub fn code(&mut self, keysym: u32) -> Result<(u32, bool), String> {
        if let Some(i) = self.syms.iter().position(|s| *s == keysym) {
            return Ok((i as u32 + 1, false));
        }
        if self.syms.len() >= MAX_KEYS {
            return Err("bad_command: too many different characters for one session's keymap".into());
        }
        self.syms.push(keysym);
        Ok((self.syms.len() as u32, true))
    }

    pub fn len(&self) -> usize {
        self.syms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.syms.is_empty()
    }

    /// The keymap in xkb text form. Keysyms are written as numbers, so no
    /// name table is needed; a lowercase Latin letter gets its capital on the
    /// second level, as on a real keyboard (shift+t is T).
    pub fn text(&self) -> String {
        let mut codes = String::new();
        let mut symbols = String::new();
        let mut modifiers = String::new();
        for (i, sym) in self.syms.iter().enumerate() {
            let n = i + 1;
            codes.push_str(&format!("<K{n}> = {};\n", n + 8));
            if (0x61..=0x7a).contains(sym) {
                symbols.push_str(&format!("key <K{n}> {{ [ {sym:#x}, {:#x} ] }};\n", sym - 0x20));
            } else {
                symbols.push_str(&format!("key <K{n}> {{ [ {sym:#x} ] }};\n"));
            }
            if let Some((_, name)) = modifier(*sym) {
                modifiers.push_str(&format!("modifier_map {name} {{ <K{n}> }};\n"));
            }
        }
        format!(
            "xkb_keymap {{\n\
             xkb_keycodes \"freefall\" {{\nminimum = 8;\nmaximum = {max};\n{codes}}};\n\
             xkb_types \"freefall\" {{ include \"complete\" }};\n\
             xkb_compatibility \"freefall\" {{ include \"complete\" }};\n\
             xkb_symbols \"freefall\" {{\n{symbols}{modifiers}}};\n\
             }};\n",
            max = self.syms.len() + 9,
        )
    }
}

/// One wheel notch in the compositor's axis units (what libinput reports).
pub const NOTCH: f64 = 15.0;

/// An X scroll button (4 up, 5 down, 6 left, 7 right) as a Wayland axis:
/// true for horizontal, and the sign of one notch.
pub fn axis(x_button: u8) -> (bool, i32) {
    (x_button >= 6, if x_button == 4 || x_button == 6 { -1 } else { 1 })
}

pub fn button_code(b: Button) -> u32 {
    keysyms::evdev_button(b) as u32
}

pub const INTERRUPTED: &str = "bad_command: interrupted by the user";
pub const USER_HOLDS_MODIFIER: &str = "bad_command: the user holds a modifier key";
/// User input this recent (seconds) refuses a post before it starts.
pub const RECENT_S: f64 = 0.3;

#[cfg(target_os = "linux")]
pub use linux::WlInput;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use freefall_client_core::backend::Input;
    use freefall_client_core::plan::{Held, PlannedEvent};
    use freefall_client_core::privacy::TargetBinding;
    use freefall_client_core::protocol::Mode;
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_output::{self, WlOutput};
    use wayland_client::protocol::wl_pointer;
    use wayland_client::protocol::wl_registry::WlRegistry;
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
    use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
    use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
    use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
    use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
    use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
    use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

    use crate::evdev::Activity;
    use crate::input::{self, Op};

    fn e(err: impl std::fmt::Display) -> String {
        format!("wayland: {err}")
    }

    /// What the compositor says about one output.
    #[derive(Debug, Default, Clone, Copy)]
    struct Output {
        position: Option<(i32, i32)>,
        mode: Option<(i32, i32)>,
        scale: i32,
        logical_position: Option<(i32, i32)>,
        logical_size: Option<(i32, i32)>,
    }

    impl Output {
        /// `[x, y, w, h]` in logical points: xdg-output's answer, or the
        /// mode divided by the scale when the compositor has no xdg-output.
        fn rect(&self) -> Option<[i32; 4]> {
            let scale = self.scale.max(1);
            let (x, y) = self.logical_position.or(self.position)?;
            let (w, h) = self.logical_size.or(self.mode.map(|(w, h)| (w / scale, h / scale)))?;
            Some([x, y, w, h])
        }
    }

    #[derive(Default)]
    struct State {
        outputs: Vec<Output>,
    }

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as wayland_client::Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<WlOutput, usize> for State {
        fn event(
            state: &mut Self,
            _: &WlOutput,
            event: wl_output::Event,
            i: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(o) = state.outputs.get_mut(*i) else { return };
            match event {
                wl_output::Event::Geometry { x, y, .. } => o.position = Some((x, y)),
                wl_output::Event::Mode {
                    flags, width, height, ..
                } if flags.into_result().is_ok_and(|f| f.contains(wl_output::Mode::Current)) => {
                    o.mode = Some((width, height))
                }
                wl_output::Event::Scale { factor } => o.scale = factor,
                _ => {}
            }
        }
    }

    impl Dispatch<ZxdgOutputV1, usize> for State {
        fn event(
            state: &mut Self,
            _: &ZxdgOutputV1,
            event: zxdg_output_v1::Event,
            i: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(o) = state.outputs.get_mut(*i) else { return };
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => o.logical_position = Some((x, y)),
                zxdg_output_v1::Event::LogicalSize { width, height } => o.logical_size = Some((width, height)),
                _ => {}
            }
        }
    }

    delegate_noop!(State: ignore WlSeat);
    delegate_noop!(State: ZxdgOutputManagerV1);
    delegate_noop!(State: ZwlrVirtualPointerManagerV1);
    delegate_noop!(State: ZwlrVirtualPointerV1);
    delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
    delegate_noop!(State: ZwpVirtualKeyboardV1);

    /// The compositor's virtual pointer and keyboard, for drive mode only.
    pub struct WlInput {
        conn: Connection,
        queue: EventQueue<State>,
        state: State,
        pointer: ZwlrVirtualPointerV1,
        keyboard: ZwpVirtualKeyboardV1,
        layout: Layout,
        keymap: Keymap,
        /// Modifiers the agent holds (xkb bits).
        mods: u32,
        held: Held,
        /// The user's own devices; None: nothing watches them (tests).
        activity: Option<Arc<Activity>>,
        start: Instant,
    }

    impl WlInput {
        /// Connect to the compositor and create the two devices. Fails when
        /// the compositor lacks either protocol (GNOME, KDE: they have the
        /// RemoteDesktop portal instead).
        pub fn connect(activity: Option<Arc<Activity>>) -> Result<WlInput, String> {
            let conn = Connection::connect_to_env().map_err(e)?;
            let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(e)?;
            let qh = queue.handle();
            let seat: WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|err| format!("no seat: {err}"))?;
            let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|err| {
                format!("the compositor has no virtual pointer (zwlr_virtual_pointer_manager_v1): {err}")
            })?;
            let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|err| {
                format!("the compositor has no virtual keyboard (zwp_virtual_keyboard_manager_v1): {err}")
            })?;
            let xdg: Option<ZxdgOutputManagerV1> = globals.bind(&qh, 1..=3, ()).ok();
            let mut state = State::default();
            for global in globals.contents().clone_list() {
                if global.interface != "wl_output" {
                    continue;
                }
                let i = state.outputs.len();
                state.outputs.push(Output::default());
                let output: WlOutput = globals.registry().bind(global.name, global.version.min(4), &qh, i);
                if let Some(xdg) = &xdg {
                    xdg.get_xdg_output(&output, &qh, i);
                }
            }
            // Twice: the second answers what the first round's binds asked.
            queue.roundtrip(&mut state).map_err(e)?;
            queue.roundtrip(&mut state).map_err(e)?;
            let rects: Vec<[i32; 4]> = state.outputs.iter().filter_map(Output::rect).collect();
            let layout = Layout::around(&rects).ok_or("the compositor reported no output")?;
            let pointer = pointers.create_virtual_pointer(Some(&seat), &qh, ());
            let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
            let mut input = WlInput {
                conn,
                queue,
                state,
                pointer,
                keyboard,
                layout,
                keymap: Keymap::default(),
                mods: 0,
                held: Held::default(),
                activity,
                start: Instant::now(),
            };
            // A refused device (a compositor permission) shows here, not at
            // the first click.
            input.sync()?;
            Ok(input)
        }

        pub fn layout(&self) -> Layout {
            self.layout
        }

        fn time(&self) -> u32 {
            self.start.elapsed().as_millis() as u32
        }

        fn sync(&mut self) -> Result<(), String> {
            self.queue.roundtrip(&mut self.state).map(|_| ()).map_err(e)
        }

        fn flush(&self) -> Result<(), String> {
            self.conn.flush().map_err(e)
        }

        /// Send the keymap again after it grew.
        fn upload_keymap(&mut self) -> Result<(), String> {
            let text = self.keymap.text();
            let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
            let path = format!("{dir}/freefall-keymap-{}-{}", std::process::id(), self.keymap.len());
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|err| format!("keymap file: {err}"))?;
            // The compositor maps the open file; its name is not needed.
            let _ = std::fs::remove_file(&path);
            file.write_all(text.as_bytes())
                .and_then(|_| file.write_all(&[0]))
                .and_then(|_| file.flush())
                .map_err(|err| format!("keymap file: {err}"))?;
            const XKB_V1: u32 = 1;
            self.keyboard.keymap(XKB_V1, file.as_fd(), text.len() as u32 + 1);
            // The compositor has read it before the file closes.
            self.sync()
        }

        fn key(&mut self, keysym: u32, press: bool) -> Result<(), String> {
            let (code, grew) = self.keymap.code(keysym)?;
            if grew {
                self.upload_keymap()?;
                // A new keymap resets the compositor's modifier state.
                if self.mods != 0 {
                    self.keyboard.modifiers(self.mods, 0, 0, 0);
                }
            }
            self.keyboard.key(self.time(), code, press as u32);
            if let Some((bit, _)) = modifier(keysym) {
                if press {
                    self.mods |= bit;
                } else {
                    self.mods &= !bit;
                }
                self.keyboard.modifiers(self.mods, 0, 0, 0);
            }
            Ok(())
        }

        /// The user moved first: refuse (or cut short) the post.
        fn user_first(&self, since: f64) -> Result<(), String> {
            match &self.activity {
                Some(a) if a.taken_over_since(since) => Err(INTERRUPTED.into()),
                _ => Ok(()),
            }
        }

        fn run(&mut self, op: Op, guard: Option<f64>) -> Result<(), String> {
            match op {
                Op::Motion { x, y } => {
                    let (ax, ay) = self.layout.absolute(x, y);
                    self.pointer
                        .motion_absolute(self.time(), ax, ay, self.layout.w, self.layout.h);
                    self.pointer.frame();
                }
                Op::Button { button, press } => {
                    let state = if press {
                        wl_pointer::ButtonState::Pressed
                    } else {
                        wl_pointer::ButtonState::Released
                    };
                    self.pointer.button(self.time(), button_code(button), state);
                    self.pointer.frame();
                }
                Op::Scroll { x_button, count } => {
                    let (horizontal, sign) = axis(x_button);
                    let which = if horizontal {
                        wl_pointer::Axis::HorizontalScroll
                    } else {
                        wl_pointer::Axis::VerticalScroll
                    };
                    for _ in 0..count {
                        self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
                        self.pointer
                            .axis_discrete(self.time(), which, NOTCH * sign as f64, sign);
                        self.pointer.frame();
                    }
                }
                Op::Key { keysym, press } => self.key(keysym, press)?,
                Op::Sleep { ms } => {
                    self.flush()?;
                    // In short slices, so the user's hand is noticed at once.
                    let end = Instant::now() + Duration::from_millis(ms);
                    loop {
                        if let Some(since) = guard {
                            self.user_first(since)?;
                        }
                        let left = end.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        std::thread::sleep(left.min(Duration::from_millis(10)));
                    }
                }
            }
            Ok(())
        }

        /// Post events; with `guard`, stop as soon as the user took over at
        /// or after that time.
        fn post_events(&mut self, events: &[PlannedEvent], guard: Option<f64>) -> Result<(), String> {
            // A key no keymap can hold fails before anything goes out.
            let ops = input::ops(events)?;
            // Every key of this post gets its place in the keymap first, and
            // the keymap goes out once. A keymap sent between two keys makes
            // the compositor drop the keys that follow it: only the first
            // character of a text arrived.
            let mut grew = false;
            for op in &ops {
                if let Op::Key { keysym, .. } = op {
                    grew |= self.keymap.code(*keysym)?.1;
                }
            }
            if grew {
                self.upload_keymap()?;
                if self.mods != 0 {
                    self.keyboard.modifiers(self.mods, 0, 0, 0);
                }
                self.sync()?;
                // Windows take the new keymap in before the first key.
                std::thread::sleep(Duration::from_millis(80));
            }
            for event in events {
                for op in input::ops(std::slice::from_ref(event))? {
                    if let Some(since) = guard {
                        self.user_first(since)?;
                    }
                    self.run(op, guard)?;
                }
                self.held.apply(event);
            }
            self.sync()
        }

        fn let_go_with(&mut self, events: Vec<PlannedEvent>) -> Result<Vec<String>, String> {
            let names = self.held.names();
            if names.is_empty() {
                return Ok(names);
            }
            // Letting go is never cut short, and the tracking is cleared
            // even when the compositor is gone.
            let posted = self.post_events(&events, None);
            self.held.clear();
            self.mods = 0;
            posted.map(|_| names)
        }
    }

    impl Input for WlInput {
        fn name(&self) -> &'static str {
            "wayland-virtual-input"
        }

        fn post(
            &mut self,
            events: &[PlannedEvent],
            mode: Mode,
            target: Option<TargetBinding>,
        ) -> Result<&'static str, String> {
            if mode != Mode::Drive {
                return input::ElementsOnly.post(events, mode, target);
            }
            let mut guard = None;
            if let Some(a) = &self.activity {
                if a.user_holds_modifier() {
                    return Err(USER_HOLDS_MODIFIER.into());
                }
                guard = Some(a.now() - RECENT_S);
            }
            self.post_events(events, guard)?;
            Ok("hid-events")
        }

        fn held(&self) -> Vec<String> {
            self.held.names()
        }

        fn release_all(&mut self) -> Result<Vec<String>, String> {
            let events = self.held.release_events();
            self.let_go_with(events)
        }

        fn let_go(&mut self) -> Result<Vec<String>, String> {
            let events = self.held.let_go_events();
            self.let_go_with(events)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_is_the_box_around_every_output() {
        assert_eq!(Layout::around(&[]), None);
        assert_eq!(Layout::around(&[[0, 0, 0, 0]]), None, "an output with no size yet");
        let one = Layout::around(&[[0, 0, 2560, 1440]]).unwrap();
        assert_eq!(
            one,
            Layout {
                x: 0,
                y: 0,
                w: 2560,
                h: 1440
            }
        );
        assert_eq!(one.absolute(1280.5, 720.0), (1280, 720));
        assert_eq!(one.absolute(-5.0, 9999.0), (0, 1439), "clamped to the layout");
        // A second monitor to the left, lower: the origin is negative.
        let two = Layout::around(&[[0, 0, 2560, 1440], [-1920, 200, 1920, 1080]]).unwrap();
        assert_eq!(
            two,
            Layout {
                x: -1920,
                y: 0,
                w: 4480,
                h: 1440
            }
        );
        assert_eq!(two.absolute(0.0, 0.0), (1920, 0));
        assert_eq!(two.absolute(-1920.0, 200.0), (0, 200));
    }

    #[test]
    fn the_keymap_gives_each_keysym_a_key_that_never_moves() {
        let mut k = Keymap::default();
        assert_eq!(k.code(0xffe3), Ok((1, true)), "ctrl is the first key");
        assert_eq!(k.code(0x61), Ok((2, true)));
        assert_eq!(k.code(0xffe3), Ok((1, false)), "known: no new keymap");
        assert_eq!(k.code(0x0100_20ac), Ok((3, true)));
        let text = k.text();
        assert!(text.starts_with("xkb_keymap {"), "{text}");
        assert!(
            text.contains("minimum = 8;") && text.contains("maximum = 12;"),
            "{text}"
        );
        assert!(
            text.contains("<K1> = 9;") && text.contains("<K3> = 11;"),
            "evdev code plus 8: {text}"
        );
        assert!(text.contains("key <K1> { [ 0xffe3 ] };"), "{text}");
        assert!(
            text.contains("key <K2> { [ 0x61, 0x41 ] };"),
            "a letter has its capital: {text}"
        );
        assert!(text.contains("key <K3> { [ 0x10020ac ] };"), "{text}");
        assert!(text.contains("modifier_map Control { <K1> };"), "{text}");
        assert_eq!(text.matches("modifier_map").count(), 1);
        for i in 0..MAX_KEYS - 3 {
            k.code(0x0100_4e00 + i as u32).unwrap();
        }
        assert_eq!(k.len(), MAX_KEYS);
        assert!(k.code(0x0100_9999).is_err(), "full");
        assert_eq!(k.code(0x61), Ok((2, false)), "known keys still work");
    }

    #[test]
    fn modifiers_buttons_and_wheel_directions() {
        for (name, bit) in [
            ("shift", MOD_SHIFT),
            ("ctrl", MOD_CONTROL),
            ("alt", MOD_ALT),
            ("super", MOD_SUPER),
            ("rightcmd", MOD_SUPER),
        ] {
            assert_eq!(
                modifier(keysyms::keysym(name).unwrap()).map(|m| m.0),
                Some(bit),
                "{name}"
            );
        }
        for sym in keysyms::MODIFIERS {
            assert!(modifier(sym).is_some(), "{sym:#x}");
        }
        assert_eq!(modifier(keysyms::keysym("a").unwrap()), None);
        assert_eq!(button_code(Button::Left), 0x110);
        assert_eq!(button_code(Button::Right), 0x111);
        // Wayland: positive is down and right. X buttons: 4 up, 5 down, 6 left, 7 right.
        assert_eq!(axis(4), (false, -1));
        assert_eq!(axis(5), (false, 1));
        assert_eq!(axis(6), (true, -1));
        assert_eq!(axis(7), (true, 1));
    }
}
