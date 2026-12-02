//! XDG Desktop Entry parser and application scanner for Dock and Launcher.

use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub exec: String,
    pub icon: Option<String>,
    pub startup_wm_class: Option<String>,
    pub categories: Vec<String>,
    pub terminal: bool,
    pub desktop_path: PathBuf,
}

impl DesktopEntry {
    /// Returns the executable command line stripped of XDG field codes (`%u`, `%F`, etc.).
    pub fn clean_exec(&self) -> String {
        self.exec
            .split_whitespace()
            .filter(|tok| !tok.starts_with('%'))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Parses a single `.desktop` file contents into a `DesktopEntry` if visible and launchable.
pub fn parse_desktop_entry(id: &str, path: &Path, content: &str) -> Option<DesktopEntry> {
    let mut in_main_section = false;
    let mut fields: HashMap<&str, &str> = HashMap::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main_section = line == "[Desktop Entry]";
            continue;
        }
        if !in_main_section {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            fields.entry(key.trim()).or_insert_with(|| val.trim());
        }
    }

    if fields.get("Type").copied() != Some("Application") {
        return None;
    }
    if fields.get("NoDisplay").copied() == Some("true")
        || fields.get("Hidden").copied() == Some("true")
    {
        return None;
    }

    let name = fields.get("Name")?.to_string();
    let exec = fields.get("Exec")?.to_string();
    let comment = fields.get("Comment").copied().unwrap_or("").to_string();
    let icon = fields.get("Icon").map(|s| s.to_string());
    let startup_wm_class = fields
        .get("StartupWMClass")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let terminal = fields.get("Terminal").copied() == Some("true");
    let categories = fields
        .get("Categories")
        .map(|s| {
            s.split(';')
                .filter(|c| !c.is_empty())
                .map(|c| c.to_string())
                .collect()
        })
        .unwrap_or_default();

    Some(DesktopEntry {
        id: id.to_string(),
        name,
        comment,
        exec,
        icon,
        startup_wm_class,
        categories,
        terminal,
        desktop_path: path.to_path_buf(),
    })
}

/// Returns standard XDG application directories in user-override priority order.
pub fn application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };

    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        if !data_home.is_empty() {
            push_unique(PathBuf::from(data_home).join("applications"));
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        let home_path = PathBuf::from(home);
        push_unique(home_path.join(".local/share/applications"));
        push_unique(home_path.join(".local/share/flatpak/exports/share/applications"));
    }

    if let Some(xdg_dirs) = std::env::var_os("XDG_DATA_DIRS") {
        for base in std::env::split_paths(&xdg_dirs) {
            if !base.as_os_str().is_empty() {
                push_unique(base.join("applications"));
            }
        }
    }

    push_unique(PathBuf::from("/usr/local/share/applications"));
    push_unique(PathBuf::from("/usr/share/applications"));
    push_unique(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    dirs
}

/// Computes a fast filesystem fingerprint across all XDG `applications/` directories so the
/// compositor detects newly installed or removed `.desktop` files without polling file contents.
pub fn applications_fingerprint() -> u64 {
    let mut hasher = DefaultHasher::new();
    for dir in application_dirs() {
        dir.hash(&mut hasher);
        let Ok(meta) = fs::metadata(&dir) else {
            0u8.hash(&mut hasher);
            continue;
        };
        1u8.hash(&mut hasher);
        if let Ok(mtime) = meta.modified().and_then(|t| t.duration_since(UNIX_EPOCH).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))) {
            mtime.as_secs().hash(&mut hasher);
            mtime.subsec_nanos().hash(&mut hasher);
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut names: Vec<String> = Vec::new();
            for item in entries.flatten() {
                let name = item.file_name();
                if let Some(s) = name.to_str() {
                    if s.ends_with(".desktop") {
                        names.push(s.to_string());
                    } else if item.file_type().is_ok_and(|ft| ft.is_dir()) && !s.starts_with('.') {
                        let sub = item.path();
                        if let Ok(sm) = fs::metadata(&sub) {
                            names.push(format!(
                                "d:{s}:{}",
                                sm.modified()
                                    .ok()
                                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0)
                            ));
                        }
                    }
                }
            }
            names.sort();
            names.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn scan_desktop_dir(dir: &Path, depth: usize, seen: &mut HashMap<String, DesktopEntry>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for item in entries.flatten() {
        let path = item.path();
        if depth > 0 && item.file_type().is_ok_and(|ft| ft.is_dir()) {
            let hidden = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'));
            if !hidden {
                scan_desktop_dir(&path, depth - 1, seen);
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if seen.contains_key(stem) {
            continue;
        }
        if let Ok(content) = fs::read_to_string(&path) {
            if let Some(parsed) = parse_desktop_entry(stem, &path, &content) {
                seen.insert(stem.to_string(), parsed);
            }
        }
    }
}

/// Scans standard XDG application directories (`XDG_DATA_HOME`, `XDG_DATA_DIRS`, `/usr/share/applications`, Flatpak).
pub fn scan_applications() -> Vec<DesktopEntry> {
    let mut seen: HashMap<String, DesktopEntry> = HashMap::new();
    for dir in application_dirs() {
        scan_desktop_dir(&dir, 1, &mut seen);
    }

    let mut list: Vec<_> = seen.into_values().collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

/// Returns `true` for desktop apps in XDG browser, chat, or web-app categories
/// that emit their own notification audio internally.
pub fn is_self_voicing_desktop_entry(entry: &DesktopEntry) -> bool {
    entry.categories.iter().any(|c| {
        matches!(
            c.as_str(),
            "WebBrowser" | "InstantMessaging" | "Chat" | "VideoConference"
        )
    }) || entry
        .startup_wm_class
        .as_deref()
        .is_some_and(|w| w.starts_with("crx_"))
        || entry.exec.contains("--app-id=")
}

/// Collects raw identifiers (`id`, `name`, `startup_wm_class`) for self-voicing applications.
pub fn scan_self_voicing_notif_identifiers() -> Vec<String> {
    let mut keys = Vec::new();
    for entry in scan_applications() {
        if !is_self_voicing_desktop_entry(&entry) {
            continue;
        }
        keys.push(entry.id);
        keys.push(entry.name);
        if let Some(wm) = entry.startup_wm_class {
            keys.push(wm);
        }
    }
    keys
}

/// Filters scanned applications by case-insensitive substring on name, comment, or id.
pub fn search_applications<'a>(apps: &'a [DesktopEntry], query: &str) -> Vec<&'a DesktopEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return apps.iter().collect();
    }
    apps.iter()
        .filter(|app| {
            app.name.to_lowercase().contains(&q)
                || app.comment.to_lowercase().contains(&q)
                || app.id.to_lowercase().contains(&q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_visible_desktop_entry_and_strips_field_codes() {
        let raw = "\
[Desktop Entry]
Type=Application
Name=Rage Terminal
Comment=Fast GPU terminal
Exec=rage-terminal --working-directory %f
Icon=utilities-terminal
StartupWMClass=Google-chrome
Categories=System;TerminalEmulator;
Terminal=false
";
        let entry = parse_desktop_entry("rage-terminal", Path::new("/tmp/a.desktop"), raw)
            .expect("should parse valid desktop entry");
        assert_eq!(entry.name, "Rage Terminal");
        assert_eq!(entry.clean_exec(), "rage-terminal --working-directory");
        assert_eq!(entry.startup_wm_class.as_deref(), Some("Google-chrome"));
        assert_eq!(entry.categories, vec!["System", "TerminalEmulator"]);
    }

    #[test]
    fn skips_hidden_entries() {
        let raw = "[Desktop Entry]\nType=Application\nName=Hidden\nExec=foo\nNoDisplay=true\n";
        assert!(parse_desktop_entry("hidden", Path::new("/tmp/h.desktop"), raw).is_none());
    }

    #[test]
    fn application_dirs_includes_system_applications_and_fingerprint_is_deterministic() {
        let dirs = application_dirs();
        assert!(dirs.iter().any(|d| d == Path::new("/usr/share/applications")));
        let fp1 = applications_fingerprint();
        let fp2 = applications_fingerprint();
        assert_eq!(fp1, fp2);
    }

    #[test]
    fn identifies_self_voicing_browsers_chat_and_web_apps() {
        let browser = parse_desktop_entry(
            "web-browser",
            Path::new("/tmp/wb.desktop"),
            "[Desktop Entry]\nType=Application\nName=Web Browser\nExec=browser %u\nCategories=Network;WebBrowser;\n",
        )
        .unwrap();
        assert!(is_self_voicing_desktop_entry(&browser));

        let chat = parse_desktop_entry(
            "org.example.chat",
            Path::new("/tmp/chat.desktop"),
            "[Desktop Entry]\nType=Application\nName=Messenger\nExec=msg\nCategories=Chat;InstantMessaging;\n",
        )
        .unwrap();
        assert!(is_self_voicing_desktop_entry(&chat));

        let pwa = parse_desktop_entry(
            "web-app-chat",
            Path::new("/tmp/pwa.desktop"),
            "[Desktop Entry]\nType=Application\nName=Web Chat\nExec=/usr/bin/browser --app-id=abcdef\nStartupWMClass=crx_abcdef\n",
        )
        .unwrap();
        assert!(is_self_voicing_desktop_entry(&pwa));

        let files = parse_desktop_entry(
            "rage-files",
            Path::new("/tmp/rf.desktop"),
            "[Desktop Entry]\nType=Application\nName=Files\nExec=rage-files\nCategories=System;FileManager;\n",
        )
        .unwrap();
        assert!(!is_self_voicing_desktop_entry(&files));
    }
}
