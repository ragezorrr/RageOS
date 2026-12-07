//! XDG Desktop Entry parser and application scanner for Dock and Launcher.

use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    fs,
    hash::{Hash, Hasher},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
    #[serde(default)]
    pub mime_types: Vec<String>,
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
    let mime_types = fields
        .get("MimeType")
        .map(|s| {
            s.split(';')
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(|m| m.to_ascii_lowercase())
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
        mime_types,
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
        if let Ok(mtime) = meta.modified().and_then(|t| t.duration_since(UNIX_EPOCH).map_err(std::io::Error::other)) {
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
    list.sort_by_key(|a| a.name.to_lowercase());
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

/// Guesses a standard MIME type from path type, extension, or UTF-8 content sniffing.
pub fn guess_mime_type(path: &Path) -> String {
    if path.is_dir() {
        return "inode/directory".into();
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let known = match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "pdf" => Some("application/pdf"),
        "zip" => Some("application/zip"),
        "tar" => Some("application/x-tar"),
        "gz" | "tgz" => Some("application/gzip"),
        "zst" | "tzst" => Some("application/zstd"),
        "xz" | "txz" => Some("application/x-xz"),
        "bz2" | "tbz2" => Some("application/x-bzip2"),
        "7z" => Some("application/x-7z-compressed"),
        "rar" => Some("application/vnd.rar"),
        "mp3" => Some("audio/mpeg"),
        "flac" => Some("audio/flac"),
        "ogg" | "oga" => Some("audio/ogg"),
        "wav" => Some("audio/wav"),
        "mp4" | "m4v" => Some("video/mp4"),
        "mkv" => Some("video/x-matroska"),
        "webm" => Some("video/webm"),
        "avi" => Some("video/x-msvideo"),
        "ttf" => Some("font/ttf"),
        "otf" => Some("font/otf"),
        "woff" => Some("font/woff"),
        "woff2" => Some("font/woff2"),
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "json" => Some("application/json"),
        "xml" => Some("application/xml"),
        "md" => Some("text/markdown"),
        "rs" => Some("text/x-rust"),
        "py" => Some("text/x-python"),
        "sh" => Some("application/x-shellscript"),
        "txt" | "log" | "cfg" | "conf" | "ini" | "toml" | "yaml" | "yml" => Some("text/plain"),
        _ => None,
    };
    if let Some(m) = known {
        return m.into();
    }
    if let Ok(mut f) = fs::File::open(path) {
        let mut buf = [0u8; 1024];
        if let Ok(n) = f.read(&mut buf) {
            let sample = &buf[..n];
            if !sample.contains(&0) && std::str::from_utf8(sample).is_ok() {
                return "text/plain".into();
            }
        }
    }
    "application/octet-stream".into()
}

/// Returns `$XDG_CONFIG_HOME/mimeapps.list` or `~/.config/mimeapps.list`.
pub fn mimeapps_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("mimeapps.list");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join(".config/mimeapps.list")
}

/// Parses the `[Default Applications]` section of a `mimeapps.list` file for `mime`.
pub fn parse_default_app_for_mime(content: &str, mime: &str) -> Option<String> {
    let target = mime.trim().to_ascii_lowercase();
    let mut in_defaults = false;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_defaults = line == "[Default Applications]";
            continue;
        }
        if !in_defaults {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case(&target) {
                if let Some(first) = v
                    .split(';')
                    .map(str::trim)
                    .find(|id| !id.is_empty())
                {
                    return Some(first.to_string());
                }
            }
        }
    }
    None
}

/// Looks up the default `.desktop` filename/id configured for `mime`.
pub fn default_app_id_for_mime(mime: &str) -> Option<String> {
    let user_path = mimeapps_config_path();
    if let Ok(content) = fs::read_to_string(&user_path) {
        if let Some(id) = parse_default_app_for_mime(&content, mime) {
            return Some(id);
        }
    }
    if let Ok(content) = fs::read_to_string("/usr/share/applications/mimeapps.list") {
        if let Some(id) = parse_default_app_for_mime(&content, mime) {
            return Some(id);
        }
    }
    None
}

/// Updates or inserts `mime=desktop_id` under `[Default Applications]` in `file`.
pub fn set_default_app_for_mime_in(
    file: &Path,
    mime: &str,
    desktop_id: &str,
) -> io::Result<()> {
    let normalized_id = if desktop_id.ends_with(".desktop") {
        desktop_id.to_string()
    } else {
        format!("{desktop_id}.desktop")
    };
    let mime_key = mime.trim().to_ascii_lowercase();
    let existing = fs::read_to_string(file).unwrap_or_default();
    let mut out_lines: Vec<String> = Vec::new();
    let mut has_section = false;
    let mut in_section = false;
    let mut replaced = false;

    for raw in existing.lines() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_section && !replaced {
                out_lines.push(format!("{mime_key}={normalized_id}"));
                replaced = true;
            }
            in_section = trimmed == "[Default Applications]";
            if in_section {
                has_section = true;
            }
            out_lines.push(raw.to_string());
            continue;
        }
        if in_section {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case(&mime_key) {
                    if !replaced {
                        out_lines.push(format!("{mime_key}={normalized_id}"));
                        replaced = true;
                    }
                    continue;
                }
            }
        }
        out_lines.push(raw.to_string());
    }

    if !has_section {
        if !out_lines.is_empty() && !out_lines.last().is_some_and(String::is_empty) {
            out_lines.push(String::new());
        }
        out_lines.push("[Default Applications]".into());
        out_lines.push(format!("{mime_key}={normalized_id}"));
    } else if !replaced {
        out_lines.push(format!("{mime_key}={normalized_id}"));
    }

    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut body = out_lines.join("\n");
    body.push('\n');
    fs::write(file, body)
}

/// Sets the default application for `mime` in the user's `mimeapps.list`.
pub fn set_default_app_for_mime(mime: &str, desktop_id: &str) -> io::Result<()> {
    set_default_app_for_mime_in(&mimeapps_config_path(), mime, desktop_id)
}

fn desktop_matches_id(entry: &DesktopEntry, target: &str) -> bool {
    let target_stem = target.strip_suffix(".desktop").unwrap_or(target);
    entry.id.eq_ignore_ascii_case(target_stem)
        || entry
            .desktop_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(target))
}

/// Returns desktop entries supporting `mime` (exact or `<type>/*`), placing the current default first.
pub fn apps_for_mime<'a>(apps: &'a [DesktopEntry], mime: &str) -> Vec<&'a DesktopEntry> {
    let target = mime.trim().to_ascii_lowercase();
    let wildcard = target
        .split_once('/')
        .map(|(major, _)| format!("{major}/*"));
    let default_id = default_app_id_for_mime(&target);

    let mut matched: Vec<&DesktopEntry> = apps
        .iter()
        .filter(|app| {
            app.mime_types.iter().any(|m| {
                m == &target || wildcard.as_ref().is_some_and(|w| m == w)
            })
        })
        .collect();

    if let Some(def) = default_id {
        if let Some(pos) = matched.iter().position(|app| desktop_matches_id(app, &def)) {
            let entry = matched.remove(pos);
            matched.insert(0, entry);
        }
    }
    matched
}

fn split_exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else if c == '\\' {
            if let Some(next) = chars.next() {
                cur.push(next);
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Launches `entry` with `paths` (expanding XDG `%f`/`%F`/`%u`/`%U` field codes) detached.
pub fn launch_desktop_entry(entry: &DesktopEntry, paths: &[PathBuf]) -> io::Result<()> {
    let raw_tokens = split_exec_tokens(&entry.exec);
    if raw_tokens.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Desktop entry has empty Exec",
        ));
    }
    let mut args: Vec<String> = Vec::new();
    let mut inserted_paths = false;
    for tok in raw_tokens {
        match tok.as_str() {
            "%f" | "%u" => {
                if let Some(first) = paths.first() {
                    args.push(first.to_string_lossy().into_owned());
                    inserted_paths = true;
                }
            }
            "%F" | "%U" => {
                for p in paths {
                    args.push(p.to_string_lossy().into_owned());
                }
                inserted_paths = true;
            }
            "%i" | "%c" | "%k" => {}
            _ => args.push(tok),
        }
    }
    if !inserted_paths {
        for p in paths {
            args.push(p.to_string_lossy().into_owned());
        }
    }
    let Some((prog, rest)) = args.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "No executable in Exec",
        ));
    };
    let mut cmd = if entry.terminal {
        let mut c = Command::new("rage-terminal");
        c.arg("-e").arg(prog).args(rest);
        c
    } else {
        let mut c = Command::new(prog);
        c.args(rest);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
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

    #[test]
    fn parses_mime_types_and_updates_mimeapps_list() {
        let raw = "\
[Desktop Entry]
Type=Application
Name=Image Viewer
Exec=rage-preview %f
MimeType=image/png;image/jpeg;
";
        let viewer = parse_desktop_entry("rage-preview", Path::new("/tmp/preview.desktop"), raw).unwrap();
        assert_eq!(viewer.mime_types, vec!["image/png", "image/jpeg"]);
        let apps = vec![viewer];
        let matched = apps_for_mime(&apps, "image/png");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "rage-preview");

        let tmp = std::env::temp_dir().join(format!("rage_mimeapps_test_{}.list", std::process::id()));
        let _ = fs::remove_file(&tmp);
        set_default_app_for_mime_in(&tmp, "image/png", "rage-preview").unwrap();
        let saved = fs::read_to_string(&tmp).unwrap();
        assert_eq!(
            parse_default_app_for_mime(&saved, "image/png").as_deref(),
            Some("rage-preview.desktop")
        );
        set_default_app_for_mime_in(&tmp, "image/png", "other.desktop").unwrap();
        let updated = fs::read_to_string(&tmp).unwrap();
        assert_eq!(
            parse_default_app_for_mime(&updated, "image/png").as_deref(),
            Some("other.desktop")
        );
        let _ = fs::remove_file(&tmp);
    }
}
