//! Freefall client for Linux.
//!
//! The session, protocol, safety and privacy rules come from
//! `freefall-client-core`. This crate adds the Linux backends:
//!
//! - X11 ([`x11`]): full screen from the root window (the default); Private
//!   mode pastes only the bound process's own window pixmaps (Composite,
//!   `_NET_WM_PID` plus the /proc start time) onto a black frame, and fails
//!   closed: a window shows only after the Damage extension reports the app
//!   drew into it. Drive-mode input with XTest. Esc twice from XInput2 raw events.
//! - Wayland ([`portal_dbus`]): the ScreenCast portal (monitor source for full
//!   screen, window source for Private mode) with frames from PipeWire
//!   (`pipewire` feature); drive-mode input through the RemoteDesktop portal;
//!   the GlobalShortcuts portal binds a stop shortcut that stops everything.
//! - Accessibility on both ([`atspi`], [`ax`], [`atspi_dbus`]): AT-SPI over
//!   D-Bus, only the target's own connections (pid plus start time), checked
//!   again for every bus name met while walking. Background mode acts through
//!   Action, EditableText and Component.GrabFocus, never the pointer. Password
//!   text is never read. Full-screen sessions do not touch AT-SPI at all.
//!
//! `platform: "linux"` in session.create comes from the client name (core
//! `platform_of`). User input reaches the session through the core runner's
//! `RunHooks.user_events`; acting modes are refused without a working stop
//! monitor.
//!
//! Everything OS-specific is behind `cfg(target_os = "linux")`; the rules
//! (pixels, ownership, paint tracking, the AT-SPI walk, key maps, event
//! mapping, portal parsing) are pure and tested on any OS.

pub mod atspi;
pub mod ax;
pub mod display;
pub mod evdev;
pub mod input;
pub mod keysyms;
pub mod monitor;
pub mod open;
pub mod pixels;
pub mod portal;
pub mod proc;
pub mod target;
pub mod windows;
pub mod wl_input;

#[cfg(target_os = "linux")]
pub mod atspi_dbus;
#[cfg(target_os = "linux")]
pub mod portal_dbus;
#[cfg(all(target_os = "linux", feature = "pipewire"))]
pub mod pw;
#[cfg(target_os = "linux")]
pub mod x11;

use freefall_client_core::backend::Backends;
use freefall_client_core::consent::Gate;
use freefall_client_core::fakes;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use freefall_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};
use freefall_client_core::session::UserMonitor;

use crate::monitor::ChannelMonitor;

pub const CLIENT_NAME: &str = concat!(
    "freefall-linux/",
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR")
);

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name} (Private mode)"),
        None => "your full screen (display 1)".into(),
    };
    let drive = if a.mode == Mode::Drive {
        " Freefall moves the pointer and types for you: touch the mouse or the keyboard to take over."
    } else {
        ""
    };
    format!(
        "Freefall is sharing {what} with the brain at {} until this run ends. \
         Press Esc twice to stop everything (on Wayland: the stop shortcut you confirm).{drive}",
        a.brain
    )
}

/// The real backends for one run, with the app instance `--private` resolved
/// to and the user-input monitor (None when none could start).
pub struct Real {
    pub backends: Backends,
    pub target: Option<TargetBinding>,
    pub monitor: Option<ChannelMonitor>,
    /// Why no monitor started; folded into the "needs a way to stop" refusal
    /// so a portal error (for example "An app id is required") is visible.
    pub monitor_error: Option<String>,
    /// The user's own devices, when drive mode watches them (Wayland).
    pub activity: Option<std::sync::Arc<evdev::Activity>>,
}

/// Acting modes need a way for the user to stop the agent.
pub fn require_monitor(mode: Mode, monitor: Option<ChannelMonitor>) -> Result<ChannelMonitor, String> {
    match monitor {
        Some(m) => Ok(m),
        None if mode.posts_nothing() => Ok(ChannelMonitor::idle()),
        None => Err(format!(
            "{} mode needs a way to stop the agent (Esc twice on X11, a bound stop shortcut on Wayland), and none is available",
            mode.as_str()
        )),
    }
}

/// The refusal with why the stop monitor did not start (public #906): the
/// portal's own words, such as "An app id is required", instead of only
/// "none is available".
pub fn with_cause(why: String, cause: Option<String>) -> String {
    match cause {
        Some(c) => format!("{why}: {c}"),
        None => why,
    }
}

/// The Linux client's own flag, after the shared ones in `--help`.
pub const MAX_WIDTH_USAGE: &str = "       [--max-width N]  scale screenshots down to at most N px wide (default 1920; \
     1280 helps a slow model on this computer, public #1225)";

/// Smallest and largest `--max-width`.
pub const MAX_WIDTH_RANGE: std::ops::RangeInclusive<u32> = 320..=7680;

/// Take `--max-width N` out of the arguments (the shared parser does not know
/// it): the rest, and the width when given.
pub fn take_max_width(args: Vec<String>) -> Result<(Vec<String>, Option<u32>), String> {
    let mut rest = Vec::with_capacity(args.len());
    let mut width = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg != "--max-width" {
            rest.push(arg);
            continue;
        }
        let value = it.next().ok_or("--max-width needs a value")?;
        let w: u32 = value
            .parse()
            .ok()
            .filter(|w| MAX_WIDTH_RANGE.contains(w))
            .ok_or_else(|| {
                format!(
                    "--max-width must be a number from {} to {}",
                    MAX_WIDTH_RANGE.start(),
                    MAX_WIDTH_RANGE.end()
                )
            })?;
        width = Some(w);
    }
    Ok((rest, width))
}

/// Run against the brain with the real Linux backends.
pub fn run_real(
    a: &Args,
    confirm_command: Option<String>,
    draw_command: Option<String>,
    output: impl FnMut(String),
) -> Result<(), String> {
    let real = real_backends(a.mode, a.private.as_deref())?;
    let confirmer = confirm_command.map(|command| command_confirmer(command, real.activity.clone()));
    let monitor = require_monitor(a.mode, real.monitor).map_err(|why| with_cause(why, real.monitor_error))?;
    let hooks = RunHooks {
        // Unused without --private (full screen binds nothing).
        target: real.target.unwrap_or(FAKE_TARGET),
        user_events: user_monitor(monitor),
        // What is shared, printed once the user said yes.
        consent: Some(Gate::terminal(a.yes).sharing(disclosure(a))),
        owner_token: None,
        confirmer,
        opener: opener(a.mode),
        drawer: draw_command.map(command_drawer),
    };
    runner::run_with_output(CLIENT_NAME, a, real.backends, hooks, output)
}

/// `--confirm-command PROGRAM`: the brain's confirmations go to the user
/// through a program of theirs (a dialog). It gets the question and the
/// seconds it may take as arguments; exit status 0 is yes, anything else
/// (or no answer in time) is no.
pub const CONFIRM_COMMAND_USAGE: &str = "       [--confirm-command PROGRAM]  ask the user the brain's confirmations: PROGRAM QUESTION SECONDS, \
     exit status 0 approves (without it every confirmation is denied)";

/// Longest a confirmation waits for the user, whatever the brain asks for.
pub const CONFIRM_MAX_S: f64 = 120.0;

fn command_confirmer(
    command: String,
    activity: Option<std::sync::Arc<evdev::Activity>>,
) -> freefall_client_core::session::Confirmer {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    Box::new(move |summary, countdown_s| {
        let seconds = if countdown_s.is_finite() {
            countdown_s.clamp(5.0, CONFIRM_MAX_S)
        } else {
            CONFIRM_MAX_S
        };
        // PROGRAM, or a JSON list of a program and its first arguments.
        let parts = freefall_client_core::external::parts(&command);
        let child = Command::new(&parts[0])
            .args(&parts[1..])
            .arg(summary)
            .arg(format!("{}", seconds as u64))
            .stdin(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return false };
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        let approved = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        // The click or key that answered is the user's answer, not a
        // takeover: let the button come up, then forget it.
        std::thread::sleep(Duration::from_millis(250));
        if let Some(a) = &activity {
            a.forgive();
        }
        approved
    })
}

/// `--draw-command PROGRAM`: Guide drawings go to an overlay program of the
/// user's. It is started at the first drawing and gets one JSON object per
/// line on its standard input, in global points:
/// `{"shape":"rect","x":..,"y":..,"w":..,"h":..}`, `circle` (x, y, r), `arrow`
/// (x1, y1, x2, y2), `point` (x, y, label) and `clear`. It is left running
/// when the client ends, so a drawing stays as long as the overlay shows it.
pub const DRAW_COMMAND_USAGE: &str = "       [--draw-command PROGRAM]  show Guide drawings (highlight, circle, arrow, point) on an overlay: \
     PROGRAM reads one JSON drawing per line";

fn command_drawer(command: String) -> freefall_client_core::session::Drawer {
    use std::io::Write;
    use std::process::{Child, Command, Stdio};

    let mut overlay: Option<Child> = None;
    Box::new(move |ink| {
        let mut line = ink.to_json().to_string();
        line.push('\n');
        let parts = freefall_client_core::external::parts(&command);
        // Twice: an overlay that went away (its drawings faded) starts again.
        for _ in 0..2 {
            if overlay.is_none() {
                overlay = Some(
                    Command::new(&parts[0])
                        .args(&parts[1..])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|err| format!("bad_command: the drawing overlay did not start: {err}"))?,
                );
            }
            let sent = overlay
                .as_mut()
                .and_then(|child| child.stdin.as_mut())
                .is_some_and(|stdin| stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_ok());
            if sent {
                return Ok(());
            }
            if let Some(mut gone) = overlay.take() {
                let _ = gone.wait();
            }
        }
        Err("bad_command: the drawing overlay is not running".into())
    })
}

/// `open "Name"` in drive mode: apps from the desktop entries, the home
/// folders, web links ([`open`]).
fn opener(mode: Mode) -> Option<freefall_client_core::session::Opener> {
    #[cfg(target_os = "linux")]
    if mode == Mode::Drive {
        return Some(Box::new(open::open));
    }
    let _ = mode;
    None
}

/// Take `flag VALUE` out of the arguments: the rest, and the last value given.
pub fn take_value(args: Vec<String>, flag: &str) -> Result<(Vec<String>, Option<String>), String> {
    let mut rest = Vec::with_capacity(args.len());
    let mut found = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg == flag {
            found = Some(
                it.next()
                    .filter(|v| !v.is_empty())
                    .ok_or(format!("{flag} needs a value"))?,
            );
        } else {
            rest.push(arg);
        }
    }
    Ok((rest, found))
}

/// The core's `UserMonitor`: the session polls it between brain messages and
/// before every command.
pub fn user_monitor(mut monitor: ChannelMonitor) -> UserMonitor {
    Box::new(move || monitor.drain())
}

/// The binary: `--fake` runs the fake backends on any OS; otherwise the real
/// Linux backends (Linux only).
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("input-test") {
        return match input_test(&args[1..]) {
            Ok(()) => 0,
            Err(err) => {
                println!("error: {err}");
                1
            }
        };
    }
    let (args, max_width) = match take_max_width(args) {
        Ok(split) => split,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Some(width) = max_width {
        pixels::set_frame_width(width);
    }
    let (args, confirm_command) = match take_value(args, "--confirm-command") {
        Ok(split) => split,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let (args, draw_command) = match take_value(args, "--draw-command") {
        Ok(split) => split,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let a = match runner::parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            if e.starts_with("usage:") || e.contains("\nusage:") {
                eprintln!("{MAX_WIDTH_USAGE}");
                eprintln!("{CONFIRM_COMMAND_USAGE}");
                eprintln!("{DRAW_COMMAND_USAGE}");
            }
            return 2;
        }
    };
    let print = |line: String| println!("{line}");
    // A run without --text only checks the connection: it builds no screen
    // backend at all (on Wayland that would open the screen-share dialog and
    // a PipeWire stream), so the fake ones stand in and no frame is sent.
    let result = if a.fake || a.text.is_none() {
        let backends = fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0;
        runner::run_with_output(CLIENT_NAME, &a, backends, RunHooks::fake(), print)
    } else {
        run_real(&a, confirm_command, draw_command, print)
    };
    runner::exit_code(result)
}

pub const INPUT_TEST_USAGE: &str = "usage: input-test where | move X Y | glide X Y [MS] | click X Y | \
     type TEXT | key NAME... | scroll X Y LINES | circle SECONDS
  Drive-mode input without a brain or a model (Wayland virtual pointer and keyboard).
  X Y are global points. Your own mouse or keyboard interrupts it, as in a real run.";

/// What `input-test` posts: the events of one diagnostic, in the order they
/// go out. `from` is where a glide starts (the layout's centre when the
/// pointer's place is unknown). Pure, so it is tested on any OS.
pub fn input_test_events(
    args: &[String],
    from: (f64, f64),
) -> Result<Vec<freefall_client_core::plan::PlannedEvent>, String> {
    use freefall_client_core::lines::Button;
    use freefall_client_core::plan::PlannedEvent as E;

    let num = |i: usize| -> Result<f64, String> {
        args.get(i)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .ok_or_else(|| INPUT_TEST_USAGE.to_string())
    };
    let glide = |from: (f64, f64), to: (f64, f64), ms: f64| -> Vec<E> {
        let steps = (ms / 10.0).round().max(1.0) as usize;
        (1..=steps)
            .flat_map(|i| {
                let f = i as f64 / steps as f64;
                // Ease in and out, as a hand does.
                let f = f * f * (3.0 - 2.0 * f);
                [
                    E::MouseMove {
                        x: from.0 + (to.0 - from.0) * f,
                        y: from.1 + (to.1 - from.1) * f,
                    },
                    E::Sleep { ms: 10 },
                ]
            })
            .collect()
    };
    match args.first().map(String::as_str) {
        Some("move") => Ok(vec![E::MouseMove { x: num(1)?, y: num(2)? }]),
        Some("glide") => Ok(glide(
            from,
            (num(1)?, num(2)?),
            num(3).unwrap_or(600.0).clamp(10.0, 10_000.0),
        )),
        Some("click") => Ok(vec![
            E::MouseMove { x: num(1)?, y: num(2)? },
            E::Sleep { ms: 120 },
            E::MouseDown { button: Button::Left },
            E::Sleep { ms: 60 },
            E::MouseUp { button: Button::Left },
        ]),
        Some("type") => {
            let text = args.get(1).filter(|t| !t.is_empty()).ok_or(INPUT_TEST_USAGE)?;
            // One character at a time, so a hand on the keyboard stops it.
            Ok(text
                .chars()
                .flat_map(|c| [E::Unicode { text: c.to_string() }, E::Sleep { ms: 25 }])
                .collect())
        }
        Some("key") => {
            let keys = &args[1..];
            if keys.is_empty() {
                return Err(INPUT_TEST_USAGE.into());
            }
            let down = keys.iter().map(|k| E::KeyDown { key: k.clone() });
            let up = keys.iter().rev().map(|k| E::KeyUp { key: k.clone() });
            Ok(down.chain([E::Sleep { ms: 40 }]).chain(up).collect())
        }
        Some("scroll") => Ok(vec![
            E::MouseMove { x: num(1)?, y: num(2)? },
            E::Sleep { ms: 120 },
            E::Scroll {
                dx: 0,
                dy: num(3)? as i64,
            },
        ]),
        Some("circle") => {
            let seconds = num(1)?.clamp(1.0, 120.0);
            let steps = (seconds * 100.0) as usize;
            Ok((0..steps)
                .flat_map(|i| {
                    // One turn every four seconds, 150 points wide.
                    let a = i as f64 / 400.0 * std::f64::consts::TAU;
                    [
                        E::MouseMove {
                            x: from.0 + 150.0 * a.cos(),
                            y: from.1 + 150.0 * a.sin(),
                        },
                        E::Sleep { ms: 10 },
                    ]
                })
                .collect())
        }
        _ => Err(INPUT_TEST_USAGE.into()),
    }
}

/// `freefall-linux input-test ...`: post drive-mode input with the real
/// backend and the real user monitor, without a brain. Prints what happened;
/// an interrupted post is an error naming the user.
fn input_test(args: &[String]) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use freefall_client_core::backend::Input;
        use std::time::Instant;

        if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
            return Err(INPUT_TEST_USAGE.into());
        }
        let activity = std::sync::Arc::new(evdev::Activity::new());
        let (_monitor, tx) = ChannelMonitor::new();
        let watched = evdev::start_monitor(tx, activity.clone())?;
        println!("watching {watched} input devices for your own mouse and keyboard");
        let mut input = wl_input::WlInput::connect(Some(activity.clone()))?;
        let l = input.layout();
        println!("layout x={} y={} w={} h={}", l.x, l.y, l.w, l.h);
        if args[0] == "where" {
            return Ok(());
        }
        let centre = (l.x as f64 + l.w as f64 / 2.0, l.y as f64 + l.h as f64 / 2.0);
        // `--from X Y` after the command's own arguments: where a glide starts.
        let (args, from) = match args.iter().position(|a| a == "--from") {
            Some(i) => {
                let at = |j: usize| args.get(i + j).and_then(|v| v.parse::<f64>().ok());
                (&args[..i], at(1).zip(at(2)).ok_or(INPUT_TEST_USAGE)?)
            }
            None => (args, centre),
        };
        let events = input_test_events(args, from)?;
        let start = Instant::now();
        let posted = input.post(&events, Mode::Drive, None);
        let ms = start.elapsed().as_millis();
        let released = input.let_go().unwrap_or_default();
        if !released.is_empty() {
            println!("released: {}", released.join(", "));
        }
        match posted {
            Ok(via) => {
                println!("posted {} events in {ms} ms via {via}", events.len());
                Ok(())
            }
            Err(err) if err == wl_input::INTERRUPTED => {
                let since = activity.last_takeover().map(|t| activity.now() - t).unwrap_or_default();
                Err(format!(
                    "{err} after {ms} ms (stopped {:.0} ms after your input)",
                    since * 1000.0
                ))
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        Err("input-test runs on Linux only".into())
    }
}

/// The Linux backends for this session.
pub fn real_backends(mode: Mode, private: Option<&str>) -> Result<Real, String> {
    #[cfg(target_os = "linux")]
    {
        linux::build(mode, private)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mode, private);
        Err("the real Linux backends run on Linux only; use --fake here".into())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use freefall_client_core::backend::{Accessibility, AxAction, Input};
    use freefall_client_core::privacy::{AxNode, ProcessProbe};
    use freefall_client_core::protocol::AxElement;

    use crate::display::{self, DisplayServer};
    use crate::proc::ProcProbe;
    use crate::target::{self, Candidate};

    /// How long `--private NAME` waits for the app to register on the AT-SPI
    /// bus after `DbusSource::connect` turned accessibility on, and how often
    /// it looks (see [`target::resolve_waiting`]).
    const REGISTER_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
    const REGISTER_POLL: std::time::Duration = std::time::Duration::from_millis(250);

    fn atspi_candidates(src: &mut atspi_dbus::DbusSource, probe: &ProcProbe) -> Vec<Candidate> {
        src.app_names()
            .into_iter()
            .filter_map(|(pid, name)| {
                let start_time = probe.start_time(pid)?;
                let mut names = crate::proc::names(pid);
                names.push(name);
                Some(Candidate {
                    binding: TargetBinding { pid, start_time },
                    names,
                })
            })
            .collect()
    }

    pub fn build(mode: Mode, private: Option<&str>) -> Result<Real, String> {
        let server = display::detect(&|k| std::env::var(k).ok());
        let probe = ProcProbe;
        let (monitor, tx) = ChannelMonitor::new();
        // AT-SPI only in Private mode: full screen reads no app's tree, so it
        // neither connects to the accessibility bus nor turns it on.
        let mut atspi = match private {
            Some(_) => Some(
                atspi_dbus::DbusSource::connect()
                    .map_err(|err| format!("Private mode needs the AT-SPI bus (at-spi2-core): {err}"))?,
            ),
            None => None,
        };
        match server {
            DisplayServer::None => Err("no graphical session (DISPLAY or WAYLAND_DISPLAY is not set)".into()),
            DisplayServer::X11 => {
                let x = x11::X11::connect()?;
                let target = match (private, atspi.as_mut()) {
                    (Some(name), Some(a)) => Some(target::resolve_waiting(name, REGISTER_WAIT, REGISTER_POLL, || {
                        let mut candidates = x.candidates(&probe);
                        candidates.extend(atspi_candidates(a, &probe));
                        candidates
                    })?),
                    _ => None,
                };
                let capture = x11::X11Capture::new(x, target)?;
                let input: Box<dyn Input> = if mode == Mode::Drive {
                    Box::new(x11::XTestInput::new(x11::X11::connect()?)?)
                } else {
                    Box::new(input::ElementsOnly)
                };
                let (monitor, monitor_error) = match x11::start_monitor(tx) {
                    Ok(()) => (Some(monitor), None),
                    Err(err) => (None, Some(err)),
                };
                Ok(Real {
                    backends: Backends {
                        capture: Box::new(capture),
                        ax: ax_backend(atspi),
                        input,
                        probe: Box::new(ProcProbe),
                    },
                    target,
                    monitor,
                    monitor_error,
                    activity: None,
                })
            }
            DisplayServer::Wayland => {
                let target = match (private, atspi.as_mut()) {
                    (Some(name), Some(a)) => Some(target::resolve_waiting(name, REGISTER_WAIT, REGISTER_POLL, || {
                        atspi_candidates(a, &probe)
                    })?),
                    _ => None,
                };
                // Drive: the compositor's own virtual pointer and keyboard
                // where it has them (Hyprland, sway), else the RemoteDesktop
                // portal (GNOME, KDE).
                let activity = std::sync::Arc::new(evdev::Activity::new());
                let (mut virtual_input, virtual_error) = match mode {
                    Mode::Drive => match wl_input::WlInput::connect(Some(activity.clone())) {
                        Ok(input) => (Some(input), None),
                        Err(err) => (None, Some(err)),
                    },
                    _ => (None, None),
                };
                let remote = mode == Mode::Drive && virtual_input.is_none();
                let mut session = portal_dbus::Portal::connect()?
                    .start(target.is_some(), remote)
                    .map_err(|err| match &virtual_error {
                        Some(v) => format!(
                            "drive mode found no way to post input: the compositor's virtual pointer and \
                             keyboard failed ({v}), and so did the RemoteDesktop portal ({err})"
                        ),
                        None => err,
                    })?;
                let frames = frame_source(session.fd.take().ok_or("no PipeWire remote")?, &session.stream)?;
                let session = std::rc::Rc::new(session);
                let capture = portal_dbus::PortalCapture::new(session.clone(), frames, target);
                let input: Box<dyn Input> = match virtual_input.take() {
                    Some(input) => Box::new(input),
                    None if remote => Box::new(portal_dbus::RemoteInput::new(session)),
                    None => Box::new(input::ElementsOnly),
                };
                // Drive must see the user's own mouse and keyboard, so a hand
                // on either takes over at once: without that, no drive.
                let devices = match mode {
                    Mode::Drive => Some(evdev::start_monitor(tx.clone(), activity.clone()).map_err(|err| {
                        format!("drive mode has to see your mouse and keyboard so you can take over: {err}")
                    })?),
                    _ => None,
                };
                // No bound stop shortcut and no watched device means no
                // monitor: acting modes are refused.
                let (monitor, monitor_error) = match (portal_dbus::start_shortcut_monitor(tx), devices) {
                    (Ok(()), _) | (_, Some(_)) => (Some(monitor), None),
                    (Err(err), None) => (None, Some(err)),
                };
                Ok(Real {
                    backends: Backends {
                        capture: Box::new(capture),
                        ax: ax_backend(atspi),
                        input,
                        probe: Box::new(ProcProbe),
                    },
                    target,
                    monitor,
                    monitor_error,
                    activity: (mode == Mode::Drive).then_some(activity),
                })
            }
        }
    }

    fn ax_backend(atspi: Option<atspi_dbus::DbusSource>) -> Box<dyn Accessibility> {
        match atspi {
            Some(src) => Box::new(ax::AtspiAx::new(src, Box::new(ProcProbe))),
            None => Box::new(NoAccessibility),
        }
    }

    /// Full screen: no target, so no app's tree is ever read.
    struct NoAccessibility;

    impl Accessibility for NoAccessibility {
        fn tree(&mut self, _t: TargetBinding, _r: [f64; 4], _f: [u32; 2]) -> Result<Vec<AxNode>, String> {
            Ok(Vec::new())
        }
        fn act(&mut self, _t: TargetBinding, _e: &AxElement, _a: &AxAction) -> Result<&'static str, String> {
            Err("no_target_app".into())
        }
    }

    #[cfg(feature = "pipewire")]
    fn frame_source(
        fd: zbus::zvariant::OwnedFd,
        stream: &crate::portal::Stream,
    ) -> Result<Box<dyn portal_dbus::FrameSource>, String> {
        Ok(Box::new(pw::PipeWireFrames::start(fd, stream)?))
    }

    #[cfg(not(feature = "pipewire"))]
    fn frame_source(
        _fd: zbus::zvariant::OwnedFd,
        _stream: &crate::portal::Stream,
    ) -> Result<Box<dyn portal_dbus::FrameSource>, String> {
        Err("this build has no PipeWire support (Wayland capture); rebuild with --features pipewire".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::protocol::platform_of;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn max_width_is_taken_out_before_the_shared_parser() {
        // public #1225: a slow local model answers with smaller screenshots.
        let (rest, width) = take_max_width(s(&["--mode", "guide", "--max-width", "1280", "--text", "hi"])).unwrap();
        assert_eq!(rest, s(&["--mode", "guide", "--text", "hi"]));
        assert_eq!(width, Some(1280));
        assert!(runner::parse_args(&rest).is_ok(), "the shared parser never sees it");
        let (rest, width) = take_max_width(s(&["--fake"])).unwrap();
        assert_eq!((rest, width), (s(&["--fake"]), None));
        // The last one wins, as for the shared flags.
        assert_eq!(
            take_max_width(s(&["--max-width", "800", "--max-width", "960"]))
                .unwrap()
                .1,
            Some(960)
        );
        for bad in [
            &["--max-width"][..],
            &["--max-width", "0"],
            &["--max-width", "100"],
            &["--max-width", "wide"],
        ] {
            assert!(take_max_width(s(bad)).is_err(), "{bad:?}");
        }
        assert!(MAX_WIDTH_USAGE.contains("--max-width"));
    }

    #[test]
    fn the_frame_width_defaults_to_1920_and_follows_the_flag() {
        assert_eq!(pixels::MAX_FRAME_WIDTH, 1920);
        let before = pixels::frame_width();
        pixels::set_frame_width(1280);
        let canvas = pixels::Canvas::black(1920, 1080);
        let fitted = canvas.fit_width(pixels::frame_width());
        assert_eq!((fitted.width, fitted.height), (960, 540), "a whole factor: 1920 / 2");
        pixels::set_frame_width(before);
    }

    #[test]
    fn input_test_plans_each_diagnostic() {
        use freefall_client_core::lines::Button;
        use freefall_client_core::plan::PlannedEvent as E;

        let plan = |v: &[&str]| input_test_events(&s(v), (100.0, 100.0));
        assert_eq!(
            plan(&["move", "10", "20.5"]).unwrap(),
            vec![E::MouseMove { x: 10.0, y: 20.5 }]
        );
        let click = plan(&["click", "300", "400"]).unwrap();
        assert_eq!(click[0], E::MouseMove { x: 300.0, y: 400.0 });
        assert!(click.contains(&E::MouseDown { button: Button::Left }));
        assert_eq!(click.last(), Some(&E::MouseUp { button: Button::Left }));
        // A glide starts next to `from` and ends exactly on the target.
        let glide = plan(&["glide", "500", "100", "100"]).unwrap();
        assert_eq!(glide.len(), 20, "ten moves, ten pauses");
        assert!(matches!(glide[0], E::MouseMove { x, y } if x > 100.0 && x < 120.0 && y == 100.0));
        assert_eq!(glide[18], E::MouseMove { x: 500.0, y: 100.0 });
        let typed = plan(&["type", "hé"]).unwrap();
        assert_eq!(typed[0], E::Unicode { text: "h".into() });
        assert_eq!(typed[2], E::Unicode { text: "é".into() });
        assert_eq!(
            plan(&["key", "ctrl", "a"]).unwrap(),
            vec![
                E::KeyDown { key: "ctrl".into() },
                E::KeyDown { key: "a".into() },
                E::Sleep { ms: 40 },
                E::KeyUp { key: "a".into() },
                E::KeyUp { key: "ctrl".into() },
            ]
        );
        assert_eq!(
            plan(&["scroll", "5", "6", "-9"]).unwrap()[2],
            E::Scroll { dx: 0, dy: -9 }
        );
        let circle = plan(&["circle", "1"]).unwrap();
        assert_eq!(circle.len(), 200);
        assert_eq!(circle[0], E::MouseMove { x: 250.0, y: 100.0 });
        for bad in [
            &[][..],
            &["move", "1"],
            &["click", "a", "b"],
            &["type"],
            &["key"],
            &["dance"],
        ] {
            assert!(plan(bad).unwrap_err().starts_with("usage: input-test"), "{bad:?}");
        }
    }

    #[test]
    fn the_confirm_command_is_taken_out_and_its_answer_is_the_exit_status() {
        let (rest, command) = take_value(
            s(&["--mode", "guide", "--confirm-command", "/bin/ask", "--yes"]),
            "--confirm-command",
        )
        .unwrap();
        assert_eq!(rest, s(&["--mode", "guide", "--yes"]));
        assert_eq!(command.as_deref(), Some("/bin/ask"));
        assert!(take_value(s(&["--confirm-command"]), "--confirm-command").is_err());
        assert_eq!(take_value(s(&["--fake"]), "--confirm-command").unwrap().1, None);
        #[cfg(unix)]
        {
            let activity = std::sync::Arc::new(evdev::Activity::new());
            activity.mark_takeover(activity.now());
            let mut yes = command_confirmer("true".into(), Some(activity.clone()));
            assert!(yes("press return (the focused element is unknown)", 60.0));
            assert!(!activity.taken_over_since(0.0), "the answer is no takeover");
            let mut no = command_confirmer("false".into(), None);
            assert!(!no("press return", 60.0));
            let mut missing = command_confirmer("/nonexistent/freefall-ask".into(), None);
            assert!(!missing("press return", 60.0), "no dialog, no yes");
        }
        assert!(opener(Mode::DryRun).is_none() && opener(Mode::Guide).is_none());
    }

    #[test]
    fn client_name_reports_the_package_release() {
        let release = CLIENT_NAME.strip_prefix("freefall-linux/").unwrap();
        assert!(release.split('.').eq(env!("CARGO_PKG_VERSION").split('.').take(2)));
    }

    #[test]
    fn disclosure_platform_and_the_stop_monitor_rule() {
        let full = runner::parse_args(&["--fake".to_string()]).unwrap();
        assert!(disclosure(&full).contains("full screen") && disclosure(&full).contains("Esc twice"));
        let private = runner::parse_args(&["--private".to_string(), "gedit".to_string()]).unwrap();
        assert!(disclosure(&private).contains("only the windows of gedit"));
        assert!(!disclosure(&full).contains("take over"));
        let drive = runner::parse_args(&["--mode".into(), "drive".into(), "--allow-drive".into()]).unwrap();
        assert!(disclosure(&drive).contains("touch the mouse or the keyboard to take over"));
        assert_eq!(platform_of(CLIENT_NAME), Some("linux"));
        assert!(require_monitor(Mode::DryRun, None).is_ok());
        assert!(require_monitor(Mode::Guide, None).is_ok());
        assert!(
            require_monitor(Mode::Background, None)
                .unwrap_err()
                .contains("stop the agent")
        );
        assert!(require_monitor(Mode::Background, Some(ChannelMonitor::new().0)).is_ok());
        // public #906: the portal's reason reaches the refusal.
        let why = require_monitor(Mode::Background, None).unwrap_err();
        let full = with_cause(why.clone(), Some("An app id is required".into()));
        assert!(
            full.starts_with(&why) && full.ends_with(": An app id is required"),
            "{full}"
        );
        assert_eq!(with_cause(why.clone(), None), why);
        let (m, tx) = ChannelMonitor::new();
        let mut poll = user_monitor(m);
        tx.send(monitor::Signal::Stop).unwrap();
        let events = poll();
        assert_eq!(events.len(), 2, "a stop reaches the session as Esc twice");
        assert!(poll().is_empty());
        #[cfg(not(target_os = "linux"))]
        assert!(real_backends(Mode::DryRun, None).err().unwrap().contains("Linux only"));
    }

    #[test]
    fn a_dry_run_without_a_stop_monitor_keeps_running() {
        use freefall_client_core::safety::Decision;
        use freefall_client_core::transport::{Transport, mem_pair};
        use freefall_client_core::{Client, ClientConfig};
        use std::time::Duration;

        // Wayland without GlobalShortcuts, or a cancelled bind dialog: no monitor.
        for mode in [Mode::DryRun, Mode::Guide] {
            let (client_end, mut brain) = mem_pair();
            let created = r#"{"type":"session.created","id":"e","session":"s_1","ts":1.0,"data":{"session":"s_1","brain":"freefall/0.2"}}"#;
            brain.send_text(created.into()).unwrap();
            let mut cfg = ClientConfig::new(CLIENT_NAME);
            cfg.mode = mode;
            let mut c = Client::new(cfg, client_end, fakes::backends(None).0);
            c.set_user_monitor(user_monitor(require_monitor(mode, None).unwrap()));
            c.start(Duration::from_secs(1)).unwrap();
            for frame in 1..=3 {
                assert_eq!(
                    c.poll_user().unwrap(),
                    Decision::Ignore,
                    "{} poll {frame}",
                    mode.as_str()
                );
                assert!(c.capture_once().unwrap(), "{} frame {frame} sent", mode.as_str());
            }
            assert!(!c.stopped());
        }
    }
}
