# The Sankalpa fork: drive mode on wlroots compositors

This branch (`sankalpa-drive`) adds to the Linux client what
[Sankalpa](https://github.com/jayanthbagare/sankalpa) needs on Hyprland, where there is no RemoteDesktop portal.

| Addition | Where | What it does |
| :--- | :--- | :--- |
| Virtual pointer and keyboard | `src/wl_input.rs` | Drive-mode input through `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1`. The keyboard has its own keymap, one key per keysym; every key of a post is placed in it and the keymap is sent once before the first key (a keymap sent between two keys makes Hyprland drop the keys after it). |
| User takeover | `src/evdev.rs` | Reads the user's own devices in `/dev/input` (needs the `input` group). A click, a key, a scroll or a burst of motion cuts a post short and stops the task. |
| `open "Name"` | `src/open.rs` | Launches a desktop entry, a home folder or an http(s) link. |
| Drawings | `core/src/ink.rs` | `point`, `circle`, `arrow`, `highlight` and `clear` go to an overlay program as JSON lines in global points. |
| Brain | `src/freefall/server/dispatch.py` | A drawing is never dropped as stale: what it marks may be a live video. |

## Flags

| Flag | Meaning |
| :--- | :--- |
| `--allow-drive` | Consent to drive mode; `--mode drive` is refused without it. |
| `--approve-unknown-focus` | Answer yes to the brain's "the focused element is unknown" question only. |
| `--confirm-command PROGRAM` | Every other confirmation: `PROGRAM QUESTION SECONDS`, exit 0 means yes. |
| `--draw-command PROGRAM` | Started at the first drawing; one JSON drawing per line on its standard input. |

## Trying input without a brain

    freefall-linux input-test where
    freefall-linux input-test move X Y | glide X Y [MS] | click X Y | scroll X Y LINES | circle SECONDS
    freefall-linux input-test type TEXT
    freefall-linux input-test key NAME...        # key ctrl a

Keys go to the focused window. Known limit: shift with a digit or symbol key gives the unshifted character
(typed text is not affected).

Build: `cargo build --release --features pipewire -p freefall-linux` in `clients/`.

## Windows

The Windows client (`clients/windows`) already had drive mode (`SendInput`) and takeover (low-level hooks). This
branch adds the same hooks there: `--confirm-command` and `--draw-command` (core `external.rs`; on both systems the value is a program,
or a JSON list such as `["sankalpa.exe","overlay"]` for a program with arguments), and `open "Name"` for Start menu shortcuts, the
user's folders and http(s) links (`clients/windows/src/open.rs`). Type-checked from Linux with
`cargo check -p freefall-windows --target x86_64-pc-windows-msvc`; not yet run on Windows.
