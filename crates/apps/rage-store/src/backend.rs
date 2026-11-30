//! Arch Linux (`pacman`), RageOS (`[rageos]`), and AUR (`curl` RPC v5 + `yay` / `makepkg`) backend.

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
};

use rage_sys::{
    desktop_apps::scan_applications,
    updates::{check_system_updates, parse_pacman_updates, PendingPackageUpdate},
};

use crate::json::{parse_json, JsonValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackageSource {
    Core,
    Extra,
    Multilib,
    RageOs,
    Aur,
    Local,
}

impl PackageSource {
    pub fn from_repo(repo: &str) -> Self {
        match repo.to_ascii_lowercase().as_str() {
            "core" => Self::Core,
            "extra" => Self::Extra,
            "multilib" => Self::Multilib,
            "rageos" => Self::RageOs,
            "aur" => Self::Aur,
            _ => Self::Local,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Extra => "extra",
            Self::Multilib => "multilib",
            Self::RageOs => "rageos",
            Self::Aur => "AUR",
            Self::Local => "local",
        }
    }

    pub fn badge_hex(self) -> u32 {
        match self {
            Self::Core | Self::Extra | Self::Multilib => 0x1793D1,
            Self::RageOs => 0x3385FF,
            Self::Aur => 0x8B5CF6,
            Self::Local => 0x6B7280,
        }
    }

    pub fn is_aur(self) -> bool {
        self == Self::Aur
    }
}

#[derive(Debug, Clone)]
pub struct PackageSummary {
    pub name: String,
    pub version: String,
    pub description: String,
    pub source: PackageSource,
    pub installed: bool,
    pub votes: Option<u64>,
    pub popularity: Option<f64>,
    pub out_of_date: bool,
}

#[derive(Debug, Clone)]
pub struct PackageDetails {
    pub version: String,
    pub description: String,
    pub source: PackageSource,
    pub installed_size: String,
    pub license: String,
    pub maintainer: String,
    pub url: String,
    pub depends: Vec<String>,
    pub votes: Option<u64>,
    pub out_of_date: bool,
}

#[derive(Debug, Clone)]
pub struct StoreUpdate {
    pub name: String,
    pub old_version: String,
    pub new_version: String,
    pub source: PackageSource,
}

#[derive(Debug, Clone)]
pub enum TaskKind {
    Install { name: String, source: PackageSource },
    Remove { name: String },
    UpdateOne { name: String, source: PackageSource },
    UpdateAll { has_aur: bool },
}

#[derive(Debug, Clone)]
pub enum TaskMessage {
    LogLine(String),
    Finished { ok: bool, summary: String },
}

#[derive(Debug, Clone, Default)]
pub struct InstalledSnapshot {
    pub versions: HashMap<String, String>,
    pub foreign: HashSet<String>,
    pub launch_map: HashMap<String, String>,
    pub yay_available: bool,
}

pub fn has_yay() -> bool {
    Command::new("sh")
        .args(["-c", "command -v yay >/dev/null 2>&1"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn load_installed_snapshot() -> InstalledSnapshot {
    let mut snap = InstalledSnapshot {
        yay_available: has_yay(),
        ..Default::default()
    };

    if let Ok(out) = Command::new("pacman").arg("-Q").output() {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((name, ver)) = line.trim().split_once(' ') {
                    snap.versions.insert(name.to_string(), ver.to_string());
                }
            }
        }
    }

    if let Ok(out) = Command::new("pacman").arg("-Qm").output() {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((name, _)) = line.trim().split_once(' ') {
                    snap.foreign.insert(name.to_string());
                }
            }
        }
    }

    for entry in scan_applications() {
        let exec = entry.clean_exec();
        if exec.is_empty() {
            continue;
        }
        let bin = exec
            .split_whitespace()
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_lowercase();
        let id_lower = entry.id.to_lowercase();
        let name_lower = entry.name.to_lowercase();
        if !bin.is_empty() {
            snap.launch_map.entry(bin).or_insert_with(|| exec.clone());
        }
        if !id_lower.is_empty() {
            snap.launch_map
                .entry(id_lower)
                .or_insert_with(|| exec.clone());
        }
        if !name_lower.is_empty() {
            snap.launch_map
                .entry(name_lower)
                .or_insert_with(|| exec.clone());
        }
    }

    snap
}

pub fn resolve_launch_exec(snap: &InstalledSnapshot, pkg_name: &str) -> Option<String> {
    if !snap.versions.contains_key(pkg_name) {
        return None;
    }
    let lower = pkg_name.to_lowercase();
    if let Some(exec) = snap.launch_map.get(&lower) {
        return Some(exec.clone());
    }
    let stripped = lower
        .trim_end_matches("-bin")
        .trim_end_matches("-git")
        .trim_end_matches("-fresh")
        .trim_end_matches("-desktop");
    if let Some(exec) = snap.launch_map.get(stripped) {
        return Some(exec.clone());
    }
    let alias = match lower.as_str() {
        "visual-studio-code-bin" => "code",
        "google-chrome" => "google-chrome-stable",
        "brave-bin" => "brave",
        "vesktop-bin" => "vesktop",
        "heroic-games-launcher-bin" => "heroic",
        "obs-studio" => "obs",
        "libreoffice-fresh" => "libreoffice",
        _ => "",
    };
    if !alias.is_empty() {
        if let Some(exec) = snap.launch_map.get(alias) {
            return Some(exec.clone());
        }
    }
    None
}

pub fn launch_desktop_exec(exec: &str) {
    let mut parts = exec.split_whitespace();
    let Some(bin) = parts.next() else {
        return;
    };
    let args: Vec<&str> = parts
        .filter(|a| !a.starts_with('%'))
        .collect();
    let _ = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn parse_pacman_search(stdout: &str, installed: &HashMap<String, String>) -> Vec<PackageSummary> {
    let mut out = Vec::new();
    let lines: Vec<&str> = stdout.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let header = lines[i];
        if !header.starts_with(' ') && !header.starts_with('\t') && header.contains('/') {
            let mut parts = header.split_whitespace();
            if let Some(repo_pkg) = parts.next() {
                if let Some((repo, name)) = repo_pkg.split_once('/') {
                    let version = parts.next().unwrap_or("").to_string();
                    let desc = if i + 1 < lines.len()
                        && (lines[i + 1].starts_with(' ') || lines[i + 1].starts_with('\t'))
                    {
                        i += 1;
                        lines[i].trim().to_string()
                    } else {
                        String::new()
                    };
                    out.push(PackageSummary {
                        name: name.to_string(),
                        version,
                        description: desc,
                        source: PackageSource::from_repo(repo),
                        installed: installed.contains_key(name),
                        votes: None,
                        popularity: None,
                        out_of_date: false,
                    });
                }
            }
        }
        i += 1;
    }
    out
}

pub fn search_pacman(query: &str, installed: &HashMap<String, String>) -> Vec<PackageSummary> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let Ok(out) = Command::new("pacman").args(["-Ss", q]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut items = parse_pacman_search(&String::from_utf8_lossy(&out.stdout), installed);
    let q_low = q.to_lowercase();
    items.sort_by(|a, b| {
        let a_exact = a.name.to_lowercase() == q_low;
        let b_exact = b.name.to_lowercase() == q_low;
        let a_prefix = a.name.to_lowercase().starts_with(&q_low);
        let b_prefix = b.name.to_lowercase().starts_with(&q_low);
        b_exact
            .cmp(&a_exact)
            .then_with(|| b_prefix.cmp(&a_prefix))
            .then_with(|| b.installed.cmp(&a.installed))
            .then_with(|| a.name.len().cmp(&b.name.len()))
    });
    items.truncate(48);
    items
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub fn parse_aur_search_json(raw: &str, installed: &HashMap<String, String>) -> Vec<PackageSummary> {
    let Ok(root) = parse_json(raw) else {
        return Vec::new();
    };
    let Some(results) = root.get("results").and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(results.len());
    for item in results {
        let Some(name) = item.get("Name").and_then(JsonValue::as_str) else {
            continue;
        };
        let version = item
            .get("Version")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        let description = item
            .get("Description")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        let votes = item.get("NumVotes").and_then(JsonValue::as_u64);
        let popularity = item.get("Popularity").and_then(JsonValue::as_f64);
        let out_of_date = item
            .get("OutOfDate")
            .and_then(JsonValue::as_u64)
            .is_some();
        out.push(PackageSummary {
            name: name.to_string(),
            version,
            description,
            source: PackageSource::Aur,
            installed: installed.contains_key(name),
            votes,
            popularity,
            out_of_date,
        });
    }
    out
}

pub fn search_aur(query: &str, installed: &HashMap<String, String>) -> Vec<PackageSummary> {
    let q = query.trim();
    if q.len() < 2 {
        return Vec::new();
    }
    let url = format!(
        "https://aur.archlinux.org/rpc/v5/search/{}",
        url_encode_component(q)
    );
    let Ok(out) = Command::new("curl")
        .args(["-fsSL", "--max-time", "7", &url])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut items = parse_aur_search_json(&String::from_utf8_lossy(&out.stdout), installed);
    let q_low = q.to_lowercase();
    items.sort_by(|a, b| {
        let a_exact = a.name.to_lowercase() == q_low;
        let b_exact = b.name.to_lowercase() == q_low;
        b_exact
            .cmp(&a_exact)
            .then_with(|| {
                b.popularity
                    .unwrap_or(0.0)
                    .partial_cmp(&a.popularity.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| b.votes.unwrap_or(0).cmp(&a.votes.unwrap_or(0)))
    });
    items.truncate(40);
    items
}

pub fn parse_pacman_info(
    stdout: &str,
    fallback_source: PackageSource,
    snap: &InstalledSnapshot,
) -> Option<PackageDetails> {
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut last_key = String::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if !key.is_empty() && !line.starts_with(' ') {
                last_key = key.to_string();
                fields.insert(last_key.clone(), v.trim().to_string());
                continue;
            }
        }
        if !last_key.is_empty() && line.starts_with(' ') {
            if let Some(entry) = fields.get_mut(&last_key) {
                entry.push(' ');
                entry.push_str(line.trim());
            }
        }
    }
    let _name = fields.get("Name")?;
    let version = fields.get("Version").cloned().unwrap_or_default();
    let description = fields.get("Description").cloned().unwrap_or_default();
    let source = fields
        .get("Repository")
        .map(|r| PackageSource::from_repo(r))
        .unwrap_or(fallback_source);
    let installed_size = fields
        .get("Installed Size")
        .or_else(|| fields.get("Download Size"))
        .cloned()
        .unwrap_or_else(|| "—".into());
    let license = fields
        .get("Licenses")
        .cloned()
        .unwrap_or_else(|| "—".into());
    let maintainer = fields
        .get("Packager")
        .cloned()
        .unwrap_or_else(|| "Arch Linux".into());
    let url = fields.get("URL").cloned().unwrap_or_default();
    let depends = fields
        .get("Depends On")
        .map(|raw| {
            if raw == "None" {
                Vec::new()
            } else {
                raw.split_whitespace().map(|s| s.to_string()).collect()
            }
        })
        .unwrap_or_default();
    let _ = snap;
    Some(PackageDetails {
        version,
        description,
        source,
        installed_size,
        license,
        maintainer,
        url,
        depends,
        votes: None,
        out_of_date: false,
    })
}

pub fn fetch_package_details(
    name: &str,
    source: PackageSource,
    snap: &InstalledSnapshot,
) -> Option<PackageDetails> {
    if source.is_aur() {
        let url = format!(
            "https://aur.archlinux.org/rpc/v5/info?arg[]={}",
            url_encode_component(name)
        );
        if let Ok(out) = Command::new("curl")
            .args(["-fsSL", "--max-time", "7", &url])
            .output()
        {
            if out.status.success() {
                if let Ok(root) = parse_json(&String::from_utf8_lossy(&out.stdout)) {
                    if let Some(item) = root
                        .get("results")
                        .and_then(JsonValue::as_array)
                        .and_then(|arr| arr.first())
                    {
                        let version = item
                            .get("Version")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let description = item
                            .get("Description")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let maintainer = item
                            .get("Maintainer")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("Orphan")
                            .to_string();
                        let pkg_url = item
                            .get("URL")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let license = item
                            .get("License")
                            .and_then(JsonValue::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(JsonValue::as_str)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "—".into());
                        let depends = item
                            .get("Depends")
                            .and_then(JsonValue::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(JsonValue::as_str)
                                    .map(|s| s.to_string())
                                    .collect()
                            })
                            .unwrap_or_default();
                        let votes = item.get("NumVotes").and_then(JsonValue::as_u64);
                        let out_of_date = item
                            .get("OutOfDate")
                            .and_then(JsonValue::as_u64)
                            .is_some();
                        return Some(PackageDetails {
                            version,
                            description,
                            source: PackageSource::Aur,
                            installed_size: "AUR build".into(),
                            license,
                            maintainer,
                            url: pkg_url,
                            depends,
                            votes,
                            out_of_date,
                        });
                    }
                }
            }
        }
    }

    // Try sync DB first (`pacman -Si`), then local DB (`pacman -Qi`).
    for flag in ["-Si", "-Qi"] {
        if let Ok(out) = Command::new("pacman").args([flag, name]).output() {
            if out.status.success() {
                if let Some(details) =
                    parse_pacman_info(&String::from_utf8_lossy(&out.stdout), source, snap)
                {
                    return Some(details);
                }
            }
        }
    }

    None
}

pub fn list_installed_packages(snap: &InstalledSnapshot) -> Vec<PackageSummary> {
    let Ok(out) = Command::new("pacman").arg("-Qi").output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut items = Vec::new();
    let mut name = String::new();
    let mut version = String::new();
    let mut desc = String::new();

    let flush = |items: &mut Vec<PackageSummary>,
                 name: &mut String,
                 version: &mut String,
                 desc: &mut String| {
        if !name.is_empty() {
            let source = if name.starts_with("rage-") {
                PackageSource::RageOs
            } else if snap.foreign.contains(name.as_str()) {
                PackageSource::Aur
            } else {
                PackageSource::Extra
            };
            items.push(PackageSummary {
                name: std::mem::take(name),
                version: std::mem::take(version),
                description: std::mem::take(desc),
                source,
                installed: true,
                votes: None,
                popularity: None,
                out_of_date: false,
            });
        }
    };

    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut items, &mut name, &mut version, &mut desc);
        } else if let Some(v) = line.strip_prefix("Name            :") {
            name = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Version         :") {
            version = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Description     :") {
            desc = v.trim().to_string();
        }
    }
    flush(&mut items, &mut name, &mut version, &mut desc);
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

pub fn check_all_updates(snap: &InstalledSnapshot) -> Vec<StoreUpdate> {
    let mut updates = Vec::new();

    if let Ok(sys) = check_system_updates() {
        for u in sys {
            let source = if u.name.starts_with("rage-") || u.name == "yay-bin" {
                PackageSource::RageOs
            } else {
                PackageSource::Extra
            };
            updates.push(StoreUpdate {
                name: u.name,
                old_version: u.old_version,
                new_version: u.new_version,
                source,
            });
        }
    }

    // AUR updates via `yay -Qua`, or fallback to AUR RPC batch `/info`
    let mut aur_updates: Vec<PendingPackageUpdate> = Vec::new();
    if snap.yay_available {
        if let Ok(out) = Command::new("yay").args(["-Qua"]).output() {
            let code = out.status.code().unwrap_or(1);
            if code == 0 || code == 1 {
                aur_updates = parse_pacman_updates(&String::from_utf8_lossy(&out.stdout));
            }
        }
    } else if !snap.foreign.is_empty() {
        let foreign_list: Vec<&String> = snap.foreign.iter().take(60).collect();
        let query: String = foreign_list
            .iter()
            .map(|p| format!("arg[]={}", url_encode_component(p)))
            .collect::<Vec<_>>()
            .join("&");
        let url = format!("https://aur.archlinux.org/rpc/v5/info?{query}");
        if let Ok(out) = Command::new("curl")
            .args(["-fsSL", "--max-time", "7", &url])
            .output()
        {
            if out.status.success() {
                if let Ok(root) = parse_json(&String::from_utf8_lossy(&out.stdout)) {
                    if let Some(results) = root.get("results").and_then(JsonValue::as_array) {
                        for item in results {
                            if let (Some(n), Some(remote_v)) = (
                                item.get("Name").and_then(JsonValue::as_str),
                                item.get("Version").and_then(JsonValue::as_str),
                            ) {
                                if let Some(local_v) = snap.versions.get(n) {
                                    if local_v != remote_v {
                                        aur_updates.push(PendingPackageUpdate {
                                            name: n.to_string(),
                                            old_version: local_v.clone(),
                                            new_version: remote_v.to_string(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for u in aur_updates {
        if !updates.iter().any(|existing| existing.name == u.name) {
            updates.push(StoreUpdate {
                name: u.name,
                old_version: u.old_version,
                new_version: u.new_version,
                source: PackageSource::Aur,
            });
        }
    }

    updates
}

fn validate_pkg_name(name: &str) -> Result<&str, String> {
    if !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'+' | b'-'))
    {
        Ok(name)
    } else {
        Err(format!("Invalid package name: '{name}'"))
    }
}

pub fn build_task_command(kind: &TaskKind, yay_available: bool) -> Result<(String, Vec<String>), String> {
    match kind {
        TaskKind::Install { name, source } => {
            let pkg = validate_pkg_name(name)?;
            if source.is_aur() {
                if yay_available {
                    Ok((
                        "yay".into(),
                        vec![
                            "--sudo".into(),
                            "/usr/bin/pkexec".into(),
                            "--sudoflags".into(),
                            String::new(),
                            "--color".into(),
                            "never".into(),
                            "--noconfirm".into(),
                            "--needed".into(),
                            "--answerclean".into(),
                            "None".into(),
                            "--answerdiff".into(),
                            "None".into(),
                            "--answeredit".into(),
                            "None".into(),
                            "--answerupgrade".into(),
                            "None".into(),
                            "--batchinstall".into(),
                            "-S".into(),
                            pkg.into(),
                        ],
                    ))
                } else {
                    let script = format!(
                        "set -euo pipefail; \
                         TMP=$(mktemp -d /tmp/rage-store-aur.XXXXXX); \
                         trap 'rm -rf \"$TMP\"' EXIT; \
                         git clone --depth=1 https://aur.archlinux.org/{pkg}.git \"$TMP/pkg\"; \
                         cd \"$TMP/pkg\"; \
                         PACMAN='pkexec /usr/bin/pacman' makepkg -s --noconfirm --needed; \
                         pkexec /usr/bin/pacman -U --noconfirm ./*.pkg.tar.*"
                    );
                    Ok(("bash".into(), vec!["-c".into(), script]))
                }
            } else {
                Ok((
                    "pkexec".into(),
                    vec![
                        "/usr/bin/pacman".into(),
                        "-S".into(),
                        "--noconfirm".into(),
                        "--needed".into(),
                        pkg.into(),
                    ],
                ))
            }
        }
        TaskKind::Remove { name } => {
            let pkg = validate_pkg_name(name)?;
            Ok((
                "pkexec".into(),
                vec![
                    "/usr/bin/pacman".into(),
                    "-Rns".into(),
                    "--noconfirm".into(),
                    pkg.into(),
                ],
            ))
        }
        TaskKind::UpdateOne { name, source } => {
            build_task_command(
                &TaskKind::Install {
                    name: name.clone(),
                    source: *source,
                },
                yay_available,
            )
        }
        TaskKind::UpdateAll { has_aur } => {
            if *has_aur && yay_available {
                Ok((
                    "yay".into(),
                    vec![
                        "--sudo".into(),
                        "/usr/bin/pkexec".into(),
                        "--sudoflags".into(),
                        String::new(),
                        "--color".into(),
                        "never".into(),
                        "--noconfirm".into(),
                        "--answerclean".into(),
                        "None".into(),
                        "--answerdiff".into(),
                        "None".into(),
                        "--answeredit".into(),
                        "None".into(),
                        "--answerupgrade".into(),
                        "None".into(),
                        "-Syu".into(),
                    ],
                ))
            } else {
                Ok((
                    "pkexec".into(),
                    vec!["/usr/bin/pacman".into(), "-Syu".into(), "--noconfirm".into()],
                ))
            }
        }
    }
}

/// Strips ANSI CSI (`\x1b[...`) and OSC (`\x1b]...`) terminal escape sequences from command logs.
pub fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            if ch != '\r' {
                out.push(ch);
            }
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\\' && out.ends_with('\x1b')) {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

pub fn spawn_package_task(kind: TaskKind, yay_available: bool) -> mpsc::Receiver<TaskMessage> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (bin, args) = match build_task_command(&kind, yay_available) {
            Ok(cmd) => cmd,
            Err(e) => {
                let _ = tx.send(TaskMessage::LogLine(e.clone()));
                let _ = tx.send(TaskMessage::Finished {
                    ok: false,
                    summary: e,
                });
                return;
            }
        };

        let _ = tx.send(TaskMessage::LogLine(format!("$ {bin} {}", args.join(" "))));

        let mut cmd = Command::new(&bin);
        cmd.args(&args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        rage_sys::scheduler::configure_child_background_priority(&mut cmd);
        let mut child = match cmd.spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("Failed to start {bin}: {e}");
                let _ = tx.send(TaskMessage::LogLine(msg.clone()));
                let _ = tx.send(TaskMessage::Finished {
                    ok: false,
                    summary: msg,
                });
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let tx_err = tx.clone();
        let err_thread = std::thread::spawn(move || {
            if let Some(stream) = stderr {
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    let clean = strip_ansi_escapes(&line);
                    let trimmed = clean.trim();
                    if !trimmed.is_empty() {
                        let _ = tx_err.send(TaskMessage::LogLine(trimmed.to_string()));
                    }
                }
            }
        });

        if let Some(stream) = stdout {
            let reader = BufReader::new(stream);
            for line in reader.lines().map_while(Result::ok) {
                let clean = strip_ansi_escapes(&line);
                let trimmed = clean.trim();
                if !trimmed.is_empty() {
                    let _ = tx.send(TaskMessage::LogLine(trimmed.to_string()));
                }
            }
        }

        let _ = err_thread.join();
        match child.wait() {
            Ok(status) if status.success() => {
                let _ = tx.send(TaskMessage::Finished {
                    ok: true,
                    summary: "Completed".into(),
                });
            }
            Ok(status) => {
                let _ = tx.send(TaskMessage::Finished {
                    ok: false,
                    summary: format!("Exited with status {}", status.code().unwrap_or(-1)),
                });
            }
            Err(e) => {
                let _ = tx.send(TaskMessage::Finished {
                    ok: false,
                    summary: format!("Wait error: {e}"),
                });
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pacman_search_output() {
        let sample = "\
extra/firefox 134.0-1 [installed]
    Fast, Private & Safe Web Browser
rageos/rage-compositor 0.1.1-1
    Pure-Rust Smithay Wayland compositor for RageOS
";
        let mut inst = HashMap::new();
        inst.insert("firefox".into(), "134.0-1".into());
        let parsed = parse_pacman_search(sample, &inst);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "firefox");
        assert!(parsed[0].installed);
        assert_eq!(parsed[0].source, PackageSource::Extra);
        assert_eq!(parsed[1].name, "rage-compositor");
        assert_eq!(parsed[1].source, PackageSource::RageOs);
        assert!(!parsed[1].installed);
    }

    #[test]
    fn builds_safe_pacman_and_yay_commands() {
        let (bin, args) = build_task_command(
            &TaskKind::Install {
                name: "firefox".into(),
                source: PackageSource::Extra,
            },
            true,
        )
        .unwrap();
        assert_eq!(bin, "pkexec");
        assert!(args.contains(&"/usr/bin/pacman".to_string()));

        let (bin, args) = build_task_command(
            &TaskKind::Install {
                name: "spotify".into(),
                source: PackageSource::Aur,
            },
            true,
        )
        .unwrap();
        assert_eq!(bin, "yay");
        assert!(args.contains(&"/usr/bin/pkexec".to_string()));
        assert!(!args.contains(&"--nosudoloop".to_string()));
        assert!(args.contains(&"--color".to_string()));

        let (bin_up, args_up) =
            build_task_command(&TaskKind::UpdateAll { has_aur: true }, true).unwrap();
        assert_eq!(bin_up, "yay");
        assert!(!args_up.contains(&"--nosudoloop".to_string()));
        assert!(args_up.contains(&"--color".to_string()));
        assert!(args_up.contains(&"-Syu".to_string()));

        assert!(build_task_command(
            &TaskKind::Remove {
                name: "--bad;rm -rf /".into(),
            },
            true
        )
        .is_err());
    }

    #[test]
    fn strips_ansi_escape_codes_from_command_logs() {
        let raw = "\x1b[1m\x1b[31m -> \x1b[0m\x1b[0msome output\x1b]0;title\x07";
        assert_eq!(strip_ansi_escapes(raw), " -> some output");
    }
}
