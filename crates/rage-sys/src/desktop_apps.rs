//! XDG Desktop Entry parser and application scanner for Dock and Launcher.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub exec: String,
    pub icon: Option<String>,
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
        categories,
        terminal,
        desktop_path: path.to_path_buf(),
    })
}

/// Scans standard XDG application directories (`XDG_DATA_HOME` + `/usr/share/applications`).
pub fn scan_applications() -> Vec<DesktopEntry> {
    let mut dirs = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    dirs.push(PathBuf::from("/usr/local/share/applications"));
    dirs.push(PathBuf::from("/usr/share/applications"));

    let mut seen: HashMap<String, DesktopEntry> = HashMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for item in entries.flatten() {
            let path = item.path();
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

    let mut list: Vec<_> = seen.into_values().collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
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
Categories=System;TerminalEmulator;
Terminal=false
";
        let entry = parse_desktop_entry("rage-terminal", Path::new("/tmp/a.desktop"), raw)
            .expect("should parse valid desktop entry");
        assert_eq!(entry.name, "Rage Terminal");
        assert_eq!(entry.clean_exec(), "rage-terminal --working-directory");
        assert_eq!(entry.categories, vec!["System", "TerminalEmulator"]);
    }

    #[test]
    fn skips_hidden_entries() {
        let raw = "[Desktop Entry]\nType=Application\nName=Hidden\nExec=foo\nNoDisplay=true\n";
        assert!(parse_desktop_entry("hidden", Path::new("/tmp/h.desktop"), raw).is_none());
    }
}
