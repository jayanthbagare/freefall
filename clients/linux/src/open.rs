//! `open "Name"` on Linux: an installed app by its name, a well-known folder
//! of the home directory, or a web link. Drive mode only (the session checks).
//!
//! Apps come from the desktop entries every launcher reads
//! (`applications/*.desktop` in the XDG data directories); nothing is run by
//! path or by command line, so the model can open only what the user's own
//! app menu can. Links are http and https only. Finding the target is pure
//! and tested on any OS; starting it runs on Linux only.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A desktop entry's path and its app name.
    App {
        entry: String,
        name: String,
    },
    Folder(PathBuf),
    Link(String),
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

/// Spoken folder names under the home directory ("" is home itself).
const FOLDERS: [(&str, &str); 9] = [
    ("home", ""),
    ("home folder", ""),
    ("desktop", "Desktop"),
    ("documents", "Documents"),
    ("downloads", "Downloads"),
    ("pictures", "Pictures"),
    ("music", "Music"),
    ("videos", "Videos"),
    ("projects", "Projects"),
];

pub fn folder(name: &str, home: &Path) -> Option<PathBuf> {
    let wanted = name.trim().to_lowercase();
    let wanted = wanted
        .strip_suffix(" folder")
        .filter(|w| *w != "home")
        .unwrap_or(&wanted);
    FOLDERS.iter().find(|(spoken, _)| *spoken == wanted).map(|(_, dir)| {
        if dir.is_empty() {
            home.to_path_buf()
        } else {
            home.join(dir)
        }
    })
}

/// One launchable desktop entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: String,
    /// The file name without `.desktop` ("org.mozilla.firefox").
    pub id: String,
    pub name: String,
    pub generic: Option<String>,
}

/// A desktop file's launchable entry: an application the menus show.
pub fn parse_entry(path: &str, text: &str) -> Option<Entry> {
    let id = Path::new(path).file_stem()?.to_string_lossy().into_owned();
    let mut in_main = false;
    let (mut name, mut generic, mut app, mut shown, mut exec) = (None, None, false, true, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Name" => name = Some(value.to_string()),
            "GenericName" => generic = Some(value.to_string()),
            "Type" => app = value == "Application",
            "Exec" => exec = !value.is_empty(),
            "NoDisplay" | "Hidden" if value == "true" => shown = false,
            _ => {}
        }
    }
    (app && shown && exec).then_some(Entry {
        path: path.to_string(),
        id,
        name: name?,
        generic,
    })
}

/// The entry `wanted` names, best match first: the app's name, its file id
/// ("firefox", or the last part of "org.mozilla.firefox"), a name that starts
/// with it ("Chrome" is "Chrome Web Browser"... but "Google Chrome" by word),
/// then the kind of app ("web browser"). Earlier entries win a tie, so the
/// user's own directory comes before the system's.
pub fn pick<'a>(wanted: &str, entries: &'a [Entry]) -> Option<&'a Entry> {
    let w = wanted.trim().to_lowercase();
    if w.is_empty() {
        return None;
    }
    let name = |e: &Entry| e.name.to_lowercase();
    let id = |e: &Entry| e.id.to_lowercase();
    let word = |text: String| text.split(|c: char| !c.is_alphanumeric()).any(|part| part == w);
    let ranks: [&dyn Fn(&Entry) -> bool; 6] = [
        &|e| name(e) == w,
        &|e| id(e) == w || id(e).rsplit('.').next() == Some(w.as_str()),
        &|e| name(e).starts_with(&format!("{w} ")),
        &|e| word(name(e)),
        &|e| e.generic.as_ref().is_some_and(|g| g.to_lowercase() == w),
        &|e| word(id(e)),
    ];
    ranks.iter().find_map(|rank| entries.iter().find(|e| rank(e)))
}

/// Resolve `name`: a link, then a folder that exists, then an app.
pub fn resolve(name: &str, home: &Path, is_dir: &dyn Fn(&Path) -> bool, entries: &[Entry]) -> Result<Target, String> {
    if let Some(url) = link(name)? {
        return Ok(Target::Link(url));
    }
    if let Some(e) = pick(name, entries) {
        return Ok(Target::App {
            entry: e.path.clone(),
            name: e.name.clone(),
        });
    }
    match folder(name, home) {
        Some(dir) if is_dir(&dir) => Ok(Target::Folder(dir)),
        _ => Err(NOT_FOUND.into()),
    }
}

/// The `applications` directories, the user's first.
pub fn application_dirs(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let set = |key: &str| env(key).filter(|v| !v.is_empty());
    let home = set("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| Path::new(&h).join(".local/share")));
    let system = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .map(|d| d.join("applications"))
        .collect()
}

#[cfg(target_os = "linux")]
pub use linux::open;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::process::{Command, Stdio};

    fn entries() -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for dir in application_dirs(&|k| std::env::var(k).ok()) {
            let Ok(files) = std::fs::read_dir(&dir) else { continue };
            let mut paths: Vec<PathBuf> = files.flatten().map(|f| f.path()).collect();
            paths.sort();
            for path in paths {
                if path.extension().is_none_or(|x| x != "desktop") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                // A file of the same id in an earlier directory replaces this one.
                if let Some(e) = parse_entry(&path.to_string_lossy(), &text)
                    && !out.iter().any(|seen| seen.id == e.id)
                {
                    out.push(e);
                }
            }
        }
        out
    }

    fn start(program: &str, args: &[&str]) -> Result<(), String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("bad_command: {program}: {err}"))?;
        // The launcher leaves once the app runs; reap it without waiting here.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// Open `name` as the user's own launcher would. Returns `observed.via`.
    pub fn open(name: &str) -> Result<&'static str, String> {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        match resolve(name, &home, &|p| p.is_dir(), &entries())? {
            Target::App { entry, .. } => start("gio", &["launch", &entry])?,
            Target::Folder(dir) => start("xdg-open", &[&dir.to_string_lossy()])?,
            Target::Link(url) => start("xdg-open", &[&url])?,
        }
        Ok("open")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, generic: Option<&str>) -> Entry {
        Entry {
            path: format!("/usr/share/applications/{id}.desktop"),
            id: id.into(),
            name: name.into(),
            generic: generic.map(str::to_string),
        }
    }

    #[test]
    fn links_are_http_and_https_only() {
        assert_eq!(link("Firefox"), Ok(None));
        assert_eq!(link("10:30 meeting"), Ok(None), "not a scheme");
        assert_eq!(
            link(" https://example.com/a?b=1 "),
            Ok(Some("https://example.com/a?b=1".into()))
        );
        assert_eq!(link("HTTP://example.com"), Ok(Some("HTTP://example.com".into())));
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "steam://run/1",
        ] {
            assert_eq!(link(refused), Err(SCHEME_REFUSED), "{refused}");
        }
        for invalid in [
            "https://",
            "https:example.com",
            "https://user:pw@example.com/",
            "https://exa mple.com",
            "https://example.com/\\x",
            "https://ex%61mple.com",
        ] {
            assert_eq!(link(invalid), Err(INVALID_URL), "{invalid}");
        }
        assert_eq!(
            link(&format!("https://example.com/{}", "a".repeat(200))),
            Err(INVALID_URL)
        );
    }

    #[test]
    fn desktop_entries_parse_and_hidden_ones_are_skipped() {
        let text = "[Desktop Entry]\nVersion=1.0\nName=Firefox\nGenericName=Web Browser\nExec=firefox %u\n\
                    Type=Application\n\n[Desktop Action new-window]\nName=New Window\nExec=firefox --new-window\n";
        assert_eq!(
            parse_entry("/usr/share/applications/firefox.desktop", text),
            Some(entry("firefox", "Firefox", Some("Web Browser")))
        );
        let hidden = "[Desktop Entry]\nName=Helper\nExec=helper\nType=Application\nNoDisplay=true\n";
        assert_eq!(parse_entry("/x/helper.desktop", hidden), None);
        assert_eq!(
            parse_entry("/x/link.desktop", "[Desktop Entry]\nName=Docs\nType=Link\n"),
            None
        );
        assert_eq!(
            parse_entry("/x/noexec.desktop", "[Desktop Entry]\nName=A\nType=Application\n"),
            None
        );
    }

    #[test]
    fn an_app_is_found_by_name_id_or_kind() {
        let apps = [
            entry("org.gnome.Nautilus", "Files", Some("File Manager")),
            entry("chromium", "Chromium", Some("Web Browser")),
            entry("google-chrome", "Google Chrome", Some("Web Browser")),
            entry("firefox", "Firefox", Some("Web Browser")),
            entry("com.mitchellh.ghostty", "Ghostty", Some("Terminal")),
            entry("code", "Visual Studio Code", None),
        ];
        let found = |w: &str| pick(w, &apps).map(|e| e.id.as_str());
        assert_eq!(found("Firefox"), Some("firefox"));
        assert_eq!(found(" firefox "), Some("firefox"));
        assert_eq!(found("files"), Some("org.gnome.Nautilus"));
        assert_eq!(found("nautilus"), Some("org.gnome.Nautilus"), "the last part of the id");
        assert_eq!(
            found("chrome"),
            Some("google-chrome"),
            "a word of the name, not Chromium"
        );
        assert_eq!(found("ghostty"), Some("com.mitchellh.ghostty"));
        assert_eq!(found("visual studio code"), Some("code"));
        assert_eq!(found("Visual"), Some("code"));
        assert_eq!(found("terminal"), Some("com.mitchellh.ghostty"), "by kind");
        assert_eq!(found("web browser"), Some("chromium"), "the first of that kind");
        assert_eq!(found("photoshop"), None);
        assert_eq!(found(""), None);
    }

    #[test]
    fn resolve_prefers_a_link_then_an_app_then_a_folder_that_exists() {
        let apps = [entry("org.gnome.Nautilus", "Files", None)];
        let home = Path::new("/home/u");
        let exists = |p: &Path| p == Path::new("/home/u/Downloads") || p == home;
        assert_eq!(
            resolve("https://example.com", home, &exists, &apps),
            Ok(Target::Link("https://example.com".into()))
        );
        assert_eq!(
            resolve("file:///etc/passwd", home, &exists, &apps),
            Err(SCHEME_REFUSED.into())
        );
        assert!(matches!(resolve("Files", home, &exists, &apps), Ok(Target::App { .. })));
        assert_eq!(
            resolve("Downloads", home, &exists, &apps),
            Ok(Target::Folder("/home/u/Downloads".into()))
        );
        assert_eq!(
            resolve("downloads folder", home, &exists, &apps),
            Ok(Target::Folder("/home/u/Downloads".into()))
        );
        assert_eq!(
            resolve("home folder", home, &exists, &apps),
            Ok(Target::Folder(home.into()))
        );
        assert_eq!(
            resolve("Music", home, &exists, &apps),
            Err(NOT_FOUND.into()),
            "no such folder here"
        );
        assert_eq!(
            resolve("/etc", home, &exists, &apps),
            Err(NOT_FOUND.into()),
            "never a path"
        );
    }

    #[test]
    fn the_users_applications_come_first() {
        let env = |k: &str| match k {
            "HOME" => Some("/home/u".to_string()),
            "XDG_DATA_DIRS" => Some("/usr/local/share:/usr/share".to_string()),
            _ => None,
        };
        assert_eq!(
            application_dirs(&env),
            [
                "/home/u/.local/share/applications",
                "/usr/local/share/applications",
                "/usr/share/applications"
            ]
            .map(PathBuf::from)
        );
    }
}
