//! Hooks that hand a decision or a drawing to a program of the user's, and
//! what `open "Name"` accepts as a web link: shared by the clients that have
//! no window toolkit of their own (Windows; Linux has its own copies with the
//! evdev monitor wired in).

/// A hook's command: a program, or a JSON array of a program and its first
/// arguments (`["pythonw.exe","overlay.py"]`), for a script that needs its
/// interpreter. No shell reads either form.
pub fn parts(command: &str) -> Vec<String> {
    if command.trim_start().starts_with('[') {
        if let Ok(list) = serde_json::from_str::<Vec<String>>(command) {
            if !list.is_empty() && !list[0].is_empty() {
                return list;
            }
        }
    }
    vec![command.to_string()]
}

/// Longest a confirmation waits for the user, whatever the brain asks for.
pub const CONFIRM_MAX_S: f64 = 120.0;

/// `--confirm-command PROGRAM`: PROGRAM QUESTION SECONDS, exit status 0
/// approves; anything else, or no answer in time, is no.
pub fn confirmer(command: String) -> crate::session::Confirmer {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    Box::new(move |summary, countdown_s| {
        let seconds = if countdown_s.is_finite() {
            countdown_s.clamp(5.0, CONFIRM_MAX_S)
        } else {
            CONFIRM_MAX_S
        };
        let parts = parts(&command);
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
        // takeover: let the button come up (the session drops what the
        // monitor saw meanwhile).
        std::thread::sleep(Duration::from_millis(250));
        approved
    })
}

/// `--draw-command PROGRAM`: started at the first drawing, one JSON drawing
/// per line on its standard input, left running when the client ends.
pub fn drawer(command: String) -> crate::session::Drawer {
    use std::io::Write;
    use std::process::{Child, Command, Stdio};

    let parts = parts(&command);
    let mut overlay: Option<Child> = None;
    Box::new(move |ink| {
        let mut line = ink.to_json().to_string();
        line.push('\n');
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

pub const NOT_FOUND: &str = "open_not_found";
pub const SCHEME_REFUSED: &str = "open_scheme_refused";
pub const INVALID_URL: &str = "open_invalid_url";

/// A web link, when `name` is one. A link with another scheme (file:,
/// javascript:, an app's own) is refused and never read as an app name.
pub fn link(name: &str) -> Result<Option<String>, &'static str> {
    let text = name.trim();
    let Some((scheme, rest)) = text.split_once(':') else {
        return Ok(None);
    };
    let mut chars = scheme.chars();
    let is_scheme = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c));
    if !is_scheme {
        return Ok(None);
    }
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str()) {
        return Err(SCHEME_REFUSED);
    }
    let host = rest
        .strip_prefix("//")
        .map(|r| r.split(['/', '?', '#']).next().unwrap_or_default())
        .unwrap_or_default();
    let plain = text.len() <= 200
        && !text.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        && !host.is_empty()
        && !host.contains(['@', '%']);
    if plain {
        Ok(Some(text.to_string()))
    } else {
        Err(INVALID_URL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_with_its_value_is_taken_out() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (rest, value) = take_value(s(&["--fake", "--draw-command", "overlay", "--yes"]), "--draw-command").unwrap();
        assert_eq!((rest, value), (s(&["--fake", "--yes"]), Some("overlay".to_string())));
        assert!(take_value(s(&["--draw-command"]), "--draw-command").is_err());
    }

    #[test]
    fn a_command_is_a_program_or_a_json_list() {
        assert_eq!(parts("C:\\tools\\ask.exe"), vec!["C:\\tools\\ask.exe"]);
        assert_eq!(
            parts(r#"["pythonw.exe", "C:\\s\\overlay.py"]"#),
            vec!["pythonw.exe", "C:\\s\\overlay.py"]
        );
        assert_eq!(parts("[not json"), vec!["[not json"]);
        assert_eq!(parts("[]"), vec!["[]"]);
    }

    #[test]
    fn only_plain_web_links_are_links() {
        assert_eq!(link("Notepad"), Ok(None));
        assert_eq!(
            link("https://example.com/a?b=1&c=2"),
            Ok(Some("https://example.com/a?b=1&c=2".into()))
        );
        assert_eq!(link("file:///C:/Windows"), Err(SCHEME_REFUSED));
        assert_eq!(link("https://user@example.com"), Err(INVALID_URL));
    }
}
