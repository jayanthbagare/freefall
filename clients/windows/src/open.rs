//! `open "Name"` in drive mode: a Start menu shortcut, a folder of the
//! user's, or a web link, opened as the user's own shell would. Choosing is
//! pure and tested on any OS; only [`open`] starts anything.

use std::path::{Path, PathBuf};

use freefall_client_core::external::{NOT_FOUND, link};

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Shortcut(PathBuf),
    Folder(PathBuf),
    Link(String),
}

/// Spoken folder names under the user's profile ("" is the profile itself).
const FOLDERS: [(&str, &str); 8] = [
    ("home", ""),
    ("home folder", ""),
    ("desktop", "Desktop"),
    ("documents", "Documents"),
    ("downloads", "Downloads"),
    ("pictures", "Pictures"),
    ("music", "Music"),
    ("videos", "Videos"),
];

pub fn folder(name: &str, home: &Path) -> Option<PathBuf> {
    let wanted = name.trim().to_lowercase();
    let wanted = wanted.strip_suffix(" folder").unwrap_or(&wanted);
    FOLDERS.iter().find(|(spoken, _)| *spoken == wanted).map(|(_, dir)| {
        if dir.is_empty() {
            home.to_path_buf()
        } else {
            home.join(dir)
        }
    })
}

/// The shortcut for `wanted` among Start menu shortcuts: the one named
/// exactly so, else the shortest whose name has it as whole words ("Firefox"
/// finds "Firefox", "Chrome" finds "Google Chrome"). Uninstallers never.
pub fn pick<'a>(wanted: &str, shortcuts: &'a [PathBuf]) -> Option<&'a PathBuf> {
    let wanted = wanted.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let stem = |p: &PathBuf| {
        p.file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    let usable = |p: &&PathBuf| !stem(p).contains("uninstall");
    if let Some(exact) = shortcuts.iter().filter(usable).find(|p| stem(p) == wanted) {
        return Some(exact);
    }
    shortcuts
        .iter()
        .filter(usable)
        .filter(|p| format!(" {} ", stem(p)).contains(&format!(" {wanted} ")))
        .min_by_key(|p| stem(p).len())
}

pub fn resolve(
    name: &str,
    home: &Path,
    is_dir: &dyn Fn(&Path) -> bool,
    shortcuts: &[PathBuf],
) -> Result<Target, String> {
    if let Some(url) = link(name).map_err(str::to_string)? {
        return Ok(Target::Link(url));
    }
    // A folder's own name ("Downloads") is the folder, unless a shortcut
    // is called exactly that.
    let exact = |p: &&PathBuf| {
        p.file_stem()
            .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(name.trim()))
    };
    if let Some(shortcut) = shortcuts.iter().find(exact) {
        return Ok(Target::Shortcut(shortcut.clone()));
    }
    if let Some(dir) = folder(name, home).filter(|dir| is_dir(dir)) {
        return Ok(Target::Folder(dir));
    }
    match pick(name, shortcuts) {
        Some(shortcut) => Ok(Target::Shortcut(shortcut.clone())),
        None => Err(format!(
            "{NOT_FOUND}: no Start menu shortcut or folder is called {:?}",
            name.trim()
        )),
    }
}

/// Every `.lnk` under the Start menu folders (the user's and everyone's).
pub fn shortcuts(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for var in ["APPDATA", "ProgramData"] {
        if let Some(base) = env(var) {
            walk(
                &Path::new(&base)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"),
                0,
                &mut found,
            );
        }
    }
    found
}

fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < 4 {
                walk(&path, depth + 1, found);
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) && found.len() < 4000 {
            found.push(path);
        }
    }
}

/// Open `name`. Returns `observed.via`. No shell reads the name: the
/// target goes to the program as one argument.
pub fn open(name: &str) -> Result<&'static str, String> {
    let env = |k: &str| std::env::var(k).ok();
    let home = PathBuf::from(env("USERPROFILE").unwrap_or_default());
    let (program, args): (&str, Vec<String>) = match resolve(name, &home, &|p| p.is_dir(), &shortcuts(&env))? {
        Target::Folder(dir) => ("explorer.exe", vec![dir.to_string_lossy().into_owned()]),
        Target::Shortcut(path) => (
            "rundll32.exe",
            vec![
                "shell32.dll,ShellExec_RunDLL".into(),
                path.to_string_lossy().into_owned(),
            ],
        ),
        Target::Link(url) => ("rundll32.exe", vec!["url.dll,FileProtocolHandler".into(), url]),
    };
    let mut child = std::process::Command::new(program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|err| format!("bad_command: {program} did not start: {err}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok("open")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| PathBuf::from(format!("C:/menu/{n}.lnk")))
            .collect()
    }

    #[test]
    fn the_exact_name_wins_then_the_shortest_with_the_words() {
        let all = paths(&[
            "Google Chrome",
            "Chrome Remote Desktop",
            "Firefox",
            "Firefox Private Browsing",
            "Uninstall Firefox",
        ]);
        assert_eq!(pick("firefox", &all), Some(&all[2]));
        assert_eq!(pick("Chrome", &all), Some(&all[0]));
        assert_eq!(pick("fire", &all), None, "whole words only");
        assert_eq!(pick("uninstall firefox", &all), None);
        assert_eq!(pick(" ", &all), None);
    }

    #[test]
    fn links_shortcuts_and_folders_in_that_order() {
        let home = Path::new("C:/Users/me");
        let all = paths(&["Notepad", "Downloads Manager"]);
        let yes = |_: &Path| true;
        assert_eq!(
            resolve("https://example.com", home, &yes, &all),
            Ok(Target::Link("https://example.com".into()))
        );
        assert_eq!(
            resolve("notepad", home, &yes, &all),
            Ok(Target::Shortcut(all[0].clone()))
        );
        assert_eq!(
            resolve("Downloads", home, &yes, &all),
            Ok(Target::Folder(home.join("Downloads")))
        );
        assert_eq!(
            resolve("downloads folder", home, &yes, &all),
            Ok(Target::Folder(home.join("Downloads")))
        );
        assert!(
            resolve("file:///C:/x", home, &yes, &all)
                .unwrap_err()
                .starts_with("open_scheme_refused")
        );
        assert!(
            resolve("Paint", home, &yes, &all)
                .unwrap_err()
                .starts_with("open_not_found")
        );
        assert!(
            resolve("music", home, &|_| false, &all)
                .unwrap_err()
                .starts_with("open_not_found")
        );
    }
}
