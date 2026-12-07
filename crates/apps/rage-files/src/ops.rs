//! Directory enumeration, sorting, metadata formatting, copy/move/archive workers, and bookmarks.

use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Instant, UNIX_EPOCH},
};

use rage_sys::{
    archive::{is_archive_path, ArchiveError, ArchiveProgress},
    system_info::{preserve_mtime, MountedVolume, UnmountedVolume},
};
use rage_ui::{clipboard_set_file_uris, IconKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_secs: i64,
    pub is_symlink: bool,
    pub is_broken_symlink: bool,
    pub symlink_target: Option<PathBuf>,
    pub rel_path: Option<String>,
    pub trash_origin: Option<PathBuf>,
    pub trash_deleted: Option<String>,
}

impl FileItem {
    pub fn from_path_meta(
        name: String,
        path: PathBuf,
        lmeta: Option<&fs::Metadata>,
        tmeta: Option<&fs::Metadata>,
    ) -> Self {
        let is_symlink = lmeta.is_some_and(|m| m.file_type().is_symlink());
        let symlink_target = if is_symlink {
            fs::read_link(&path).ok()
        } else {
            None
        };
        let is_broken_symlink = is_symlink && tmeta.is_none();
        let eff_meta = tmeta.or(lmeta);
        let is_dir = eff_meta.map(|m| m.is_dir()).unwrap_or_else(|| path.is_dir());
        let modified_secs = metadata_modified_secs(eff_meta);
        let size_bytes = if is_dir {
            0
        } else {
            eff_meta.map(|m| m.len()).unwrap_or(0)
        };
        Self {
            name,
            path,
            is_dir,
            size_bytes,
            modified_secs,
            is_symlink,
            is_broken_symlink,
            symlink_target,
            rel_path: None,
            trash_origin: None,
            trash_deleted: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortField {
    Name,
    Modified,
    Type,
    Size,
}

impl SortField {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Modified => "Date",
            Self::Type => "Type",
            Self::Size => "Size",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Name => Self::Modified,
            Self::Modified => Self::Size,
            Self::Size => Self::Type,
            Self::Type => Self::Name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewPlace {
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Recent,
    Trash,
}

impl ViewPlace {
    pub(crate) const ALL: [Self; 7] = [
        Self::Home,
        Self::Desktop,
        Self::Documents,
        Self::Downloads,
        Self::Pictures,
        Self::Recent,
        Self::Trash,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Desktop => "Desktop",
            Self::Documents => "Documents",
            Self::Downloads => "Downloads",
            Self::Pictures => "Pictures",
            Self::Recent => "Recent",
            Self::Trash => "Trash",
        }
    }

    pub(crate) fn icon(self) -> IconKind {
        match self {
            Self::Home => IconKind::Home,
            Self::Desktop => IconKind::Desktop,
            Self::Documents => IconKind::FileDoc,
            Self::Downloads => IconKind::Download,
            Self::Pictures => IconKind::Preview,
            Self::Recent => IconKind::Clock,
            Self::Trash => IconKind::Trash,
        }
    }

    pub(crate) fn resolve_path(self) -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        match self {
            Self::Home | Self::Recent => home,
            Self::Desktop => home.join("Desktop"),
            Self::Documents => home.join("Documents"),
            Self::Downloads => home.join("Downloads"),
            Self::Pictures => home.join("Pictures"),
            Self::Trash => home.join(".local/share/Trash/files"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilterKind {
    All,
    Files,
    Folders,
    Images,
    Archives,
    Docs,
}

impl SearchFilterKind {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Files,
        Self::Folders,
        Self::Images,
        Self::Archives,
        Self::Docs,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Files => "Files",
            Self::Folders => "Folders",
            Self::Images => "Images",
            Self::Archives => "Archives",
            Self::Docs => "Docs",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSearchQuery {
    pub terms: Vec<String>,
    pub ext: Option<String>,
    pub kind_override: Option<SearchFilterKind>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

fn parse_size_spec(raw: &str) -> Option<u64> {
    let s = raw.trim().to_ascii_lowercase();
    let (num_part, mul) = if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (n, 1024 * 1024 * 1024)
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        (n, 1024 * 1024)
    } else if let Some(n) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        (n, 1024)
    } else if let Some(n) = s.strip_suffix('b') {
        (n, 1)
    } else {
        (s.as_str(), 1)
    };
    num_part.trim().parse::<u64>().ok().map(|n| n.saturating_mul(mul))
}

pub fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    let mut parsed = ParsedSearchQuery::default();
    for tok in raw.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if let Some(ext) = lower.strip_prefix("ext:") {
            let ext = ext.trim_start_matches('.');
            if !ext.is_empty() {
                parsed.ext = Some(ext.to_string());
                continue;
            }
        } else if let Some(t) = lower.strip_prefix("type:") {
            parsed.kind_override = match t {
                "dir" | "folder" | "folders" => Some(SearchFilterKind::Folders),
                "file" | "files" => Some(SearchFilterKind::Files),
                "img" | "image" | "images" => Some(SearchFilterKind::Images),
                "zip" | "archive" | "archives" => Some(SearchFilterKind::Archives),
                "doc" | "docs" | "text" => Some(SearchFilterKind::Docs),
                _ => parsed.kind_override,
            };
            continue;
        } else if let Some(sz) = lower.strip_prefix("size:>") {
            if let Some(val) = parse_size_spec(sz) {
                parsed.min_size = Some(val);
                continue;
            }
        } else if let Some(sz) = lower.strip_prefix("size:<") {
            if let Some(val) = parse_size_spec(sz) {
                parsed.max_size = Some(val);
                continue;
            }
        }
        parsed.terms.push(lower);
    }
    parsed
}

fn is_doc_extension(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "csv" | "rs" | "py" | "toml"
            | "json" | "yaml" | "yml" | "xml" | "html" | "sh" | "log"
    )
}

fn is_image_extension(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "svg" | "bmp" | "gif")
}

pub fn matches_search_filter(
    item: &FileItem,
    query: &ParsedSearchQuery,
    filter_kind: SearchFilterKind,
) -> bool {
    let effective_kind = query.kind_override.unwrap_or(filter_kind);
    let ext = Path::new(&item.name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let kind_ok = match effective_kind {
        SearchFilterKind::All => true,
        SearchFilterKind::Files => !item.is_dir,
        SearchFilterKind::Folders => item.is_dir,
        SearchFilterKind::Images => !item.is_dir && is_image_extension(&ext),
        SearchFilterKind::Archives => !item.is_dir && is_archive_path(&item.path),
        SearchFilterKind::Docs => !item.is_dir && is_doc_extension(&ext),
    };
    if !kind_ok {
        return false;
    }
    if let Some(ref want_ext) = query.ext {
        if ext != *want_ext {
            return false;
        }
    }
    if let Some(min_sz) = query.min_size {
        if item.is_dir || item.size_bytes < min_sz {
            return false;
        }
    }
    if let Some(max_sz) = query.max_size {
        if item.is_dir || item.size_bytes > max_sz {
            return false;
        }
    }
    if !query.terms.is_empty() {
        let hay = item.name.to_lowercase();
        if !query.terms.iter().all(|t| hay.contains(t)) {
            return false;
        }
    }
    true
}

pub(crate) fn metadata_modified_secs(meta: Option<&fs::Metadata>) -> i64 {
    meta.and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn dir_fingerprint(dir: &Path) -> Option<(i64, usize)> {
    let mtime = metadata_modified_secs(fs::metadata(dir).ok().as_ref());
    let count = fs::read_dir(dir).ok()?.count();
    Some((mtime, count))
}

pub(crate) fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        if trimmed == "~" {
            return home;
        }
        return home.join(&trimmed[2..]);
    }
    PathBuf::from(trimmed)
}

/// Tab-completes a user path string against matching filesystem entries.
pub fn complete_path_input(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    let tilde_prefix = trimmed == "~" || trimmed.starts_with("~/");
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let expanded = expand_user_path(trimmed);
    let ends_slash = trimmed.ends_with('/');
    let (search_dir, prefix) = if ends_slash {
        (expanded.clone(), String::new())
    } else {
        let parent = expanded
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf();
        let file = expanded
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        (parent, file)
    };
    let rd = fs::read_dir(&search_dir).ok()?;
    let show_hidden = prefix.starts_with('.');
    let mut matches: Vec<(String, bool)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') && prefix.is_empty() {
                return None;
            }
            let is_dir = e.path().is_dir();
            Some((name, is_dir))
        })
        .filter(|(name, _)| name.starts_with(&prefix))
        .collect();
    if matches.is_empty() && !prefix.is_empty() {
        let low = prefix.to_ascii_lowercase();
        matches = fs::read_dir(&search_dir)
            .ok()?
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.to_ascii_lowercase().starts_with(&low) {
                    Some((name, e.path().is_dir()))
                } else {
                    None
                }
            })
            .collect();
    }
    if matches.is_empty() {
        return None;
    }
    matches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let completed_name = if matches.len() == 1 {
        let (name, is_dir) = &matches[0];
        if *is_dir {
            format!("{name}/")
        } else {
            name.clone()
        }
    } else {
        let first = &matches[0].0;
        let mut common = first.clone();
        for (other, _) in &matches[1..] {
            let mut end = 0usize;
            for (c1, c2) in common.chars().zip(other.chars()) {
                if c1 == c2 {
                    end += c1.len_utf8();
                } else {
                    break;
                }
            }
            common.truncate(end);
        }
        if common.len() <= prefix.len() {
            common = matches[0].0.clone();
        }
        common
    };

    let full = search_dir.join(completed_name);
    let mut out = full.to_string_lossy().into_owned();
    if matches.len() == 1 && matches[0].1 && !out.ends_with('/') {
        out.push('/');
    }
    if tilde_prefix {
        let home_str = home.to_string_lossy();
        if let Some(rel) = out.strip_prefix(home_str.as_ref()) {
            let rel = rel.trim_start_matches('/');
            return Some(if rel.is_empty() {
                "~/".into()
            } else {
                format!("~/{rel}")
            });
        }
    }
    Some(out)
}

#[cfg(test)]
pub fn read_directory_sorted(dir: &Path, filter: &str) -> Vec<FileItem> {
    read_directory_sorted_opts(dir, filter, false)
}

pub fn read_directory_sorted_opts(dir: &Path, filter: &str, show_hidden: bool) -> Vec<FileItem> {
    read_directory_filtered_opts(dir, filter, show_hidden, SearchFilterKind::All)
}

pub fn read_directory_filtered_opts(
    dir: &Path,
    filter: &str,
    show_hidden: bool,
    filter_kind: SearchFilterKind,
) -> Vec<FileItem> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let parsed = parse_search_query(filter);
    let mut items: Vec<FileItem> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !show_hidden && name.starts_with('.') {
                return None;
            }
            let path = e.path();
            let lmeta = fs::symlink_metadata(&path).ok();
            let tmeta = fs::metadata(&path).ok();
            let item = FileItem::from_path_meta(name, path, lmeta.as_ref(), tmeta.as_ref());
            if !matches_search_filter(&item, &parsed, filter_kind) {
                return None;
            }
            Some(item)
        })
        .collect();

    sort_file_items(&mut items, SortField::Name, true);
    items
}

/// Recursively searches inside `root` without following directory symlinks, returning
/// matching files/folders with relative names (e.g. `sub/notes.txt`).
pub fn search_directory_recursive(
    root: &Path,
    filter: &str,
    show_hidden: bool,
    max_depth: usize,
    max_results: usize,
    cancel: &AtomicBool,
) -> Vec<FileItem> {
    search_directory_recursive_filtered(
        root,
        filter,
        show_hidden,
        SearchFilterKind::All,
        max_depth,
        max_results,
        cancel,
    )
}

pub fn search_directory_recursive_filtered(
    root: &Path,
    filter: &str,
    show_hidden: bool,
    filter_kind: SearchFilterKind,
    max_depth: usize,
    max_results: usize,
    cancel: &AtomicBool,
) -> Vec<FileItem> {
    let parsed = parse_search_query(filter);
    if parsed.terms.is_empty()
        && parsed.ext.is_none()
        && parsed.kind_override.is_none()
        && parsed.min_size.is_none()
        && parsed.max_size.is_none()
        && filter_kind == SearchFilterKind::All
    {
        return read_directory_sorted_opts(root, filter, show_hidden);
    }
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || out.len() >= max_results {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if cancel.load(Ordering::Relaxed) || out.len() >= max_results {
                break;
            }
            let file_name = e.file_name().to_string_lossy().to_string();
            if !show_hidden && file_name.starts_with('.') {
                continue;
            }
            let path = e.path();
            let lmeta = fs::symlink_metadata(&path).ok();
            let is_symlink = lmeta.as_ref().is_some_and(|m| m.file_type().is_symlink());
            let tmeta = fs::metadata(&path).ok();
            let mut item = FileItem::from_path_meta(
                file_name.clone(),
                path.clone(),
                lmeta.as_ref(),
                tmeta.as_ref(),
            );
            let rel_name = path
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_else(|_| file_name.clone());
            let rel_parent = Path::new(&rel_name)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty());
            item.name = rel_name;
            item.rel_path = rel_parent;
            if matches_search_filter(&item, &parsed, filter_kind) {
                out.push(item.clone());
            }
            if item.is_dir && !is_symlink && depth < max_depth {
                stack.push((path, depth + 1));
            }
        }
    }
    sort_file_items(&mut out, SortField::Name, true);
    out
}

/// Plans batch renames supporting `{name}`, `{ext}`, `{n}`, `{nn}` templates or `find->replace`.
pub fn plan_batch_rename(paths: &[PathBuf], pattern: &str) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let raw = pattern.trim();
    if raw.is_empty() {
        return Err("Enter a pattern (e.g. photo_{nn}{ext} or old->new)".into());
    }
    let find_replace = raw.split_once("->");
    let has_ext_token = raw.contains("{ext}");
    let has_dot = raw.contains('.');

    let mut pairs = Vec::with_capacity(paths.len());
    let mut dst_set = std::collections::HashSet::with_capacity(paths.len());
    let src_set: std::collections::HashSet<&Path> = paths.iter().map(|p| p.as_path()).collect();

    for (idx, src) in paths.iter().enumerate() {
        let Some(parent) = src.parent() else {
            return Err("Invalid source path".into());
        };
        let fname = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Invalid UTF-8 filename".to_string())?;
        let (stem, ext_with_dot) = match fname.rfind('.') {
            Some(dot) if dot > 0 => (&fname[..dot], &fname[dot..]),
            _ => (fname, ""),
        };

        let next_name = if let Some((find, replace)) = find_replace {
            let find = find.trim();
            if find.is_empty() {
                return Err("Search text before '->' cannot be empty".into());
            }
            fname.replace(find, replace)
        } else {
            let mut rendered = raw
                .replace("{name}", stem)
                .replace("{ext}", ext_with_dot)
                .replace("{nn}", &format!("{:02}", idx + 1))
                .replace("{n}", &(idx + 1).to_string());
            if !has_ext_token && !has_dot && !ext_with_dot.is_empty() {
                rendered.push_str(ext_with_dot);
            }
            rendered
        };

        let next_trimmed = next_name.trim();
        if next_trimmed.is_empty()
            || next_trimmed == "."
            || next_trimmed == ".."
            || next_trimmed.contains('/')
        {
            return Err(format!("Invalid resulting name: {next_trimmed}"));
        }
        let dst = parent.join(next_trimmed);
        if !dst_set.insert(dst.clone()) {
            return Err(format!("Duplicate target name: {next_trimmed}"));
        }
        if dst != *src && !src_set.contains(dst.as_path()) && (dst.exists() || fs::symlink_metadata(&dst).is_ok()) {
            return Err(format!("Already exists: {next_trimmed}"));
        }
        pairs.push((src.clone(), dst));
    }
    Ok(pairs)
}

/// Counts total entries and bytes under `dir` recursively without following directory symlinks.
pub fn measure_dir_stats(dir: &Path, cancel: &AtomicBool) -> (usize, u64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            count += 1;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() && !meta.file_type().is_symlink() {
                stack.push(path);
            } else {
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (count, bytes)
}

pub(crate) fn item_kind_label(item: &FileItem) -> &'static str {
    if item.is_broken_symlink {
        "Broken Link"
    } else if item.is_symlink && item.is_dir {
        "Folder Link"
    } else if item.is_symlink {
        "Symlink"
    } else if item.is_dir {
        "Folder"
    } else if is_runnable_binary(&item.path) {
        "Application"
    } else if is_archive_path(&item.path) {
        "Archive"
    } else {
        "File"
    }
}

pub fn sort_file_items(items: &mut [FileItem], field: SortField, asc: bool) {
    items.sort_by(|a, b| {
        let dir_ord = b.is_dir.cmp(&a.is_dir);
        if dir_ord != std::cmp::Ordering::Equal {
            return dir_ord;
        }
        let field_ord = match field {
            SortField::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortField::Modified => a.modified_secs.cmp(&b.modified_secs),
            SortField::Size => a.size_bytes.cmp(&b.size_bytes),
            SortField::Type => item_kind_label(a).cmp(item_kind_label(b)),
        };
        let ordered = if asc { field_ord } else { field_ord.reverse() };
        ordered.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

pub(crate) fn format_size(bytes: u64) -> String {
    if bytes >= 1_099_511_627_776 {
        format!("{:.1} TB", bytes as f64 / 1_099_511_627_776.0)
    } else if bytes >= 1_073_741_824 {
        format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn format_speed(bps: f64) -> String {
    if bps <= 0.0 {
        return "0 B/s".into();
    }
    format!("{}/s", format_size(bps.round() as u64))
}

pub(crate) fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

pub(crate) fn format_modified(secs: i64) -> String {
    if secs <= 0 {
        return "—".into();
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

pub(crate) fn format_permissions(mode: u32) -> String {
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    let rwx: String = bits
        .iter()
        .map(|(mask, ch)| if mode & mask != 0 { *ch } else { '-' })
        .collect();
    format!("{rwx} ({:04o})", mode & 0o7777)
}

#[derive(Debug, Clone)]
pub(crate) enum ClipboardOp {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    Ask,
    Replace,
    Skip,
    KeepBoth,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFileOps {
    /// `(src, dst, overwrite_existing)`
    pub ready: Vec<(PathBuf, PathBuf, bool)>,
    /// Pairs `(src, direct_dst)` where `direct_dst` already exists on disk.
    pub collisions: Vec<(PathBuf, PathBuf)>,
}

/// Resolves copy/move pairs against `target_dir` under `policy`, separating clean ops from collisions.
pub fn prepare_file_ops(
    sources: &[PathBuf],
    target_dir: &Path,
    is_move: bool,
    policy: ConflictPolicy,
) -> PreparedFileOps {
    let mut ready = Vec::new();
    let mut collisions = Vec::new();
    let mut reserved = std::collections::HashSet::new();
    for src in sources {
        let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_move && src.parent() == Some(target_dir) {
            continue;
        }
        if src == target_dir {
            continue;
        }
        let direct = target_dir.join(name);
        let exists = direct.exists() || fs::symlink_metadata(&direct).is_ok() || reserved.contains(&direct);
        if !exists {
            reserved.insert(direct.clone());
            ready.push((src.clone(), direct, false));
        } else {
            match policy {
                ConflictPolicy::Ask => collisions.push((src.clone(), direct)),
                ConflictPolicy::Replace => {
                    reserved.insert(direct.clone());
                    ready.push((src.clone(), direct, true));
                }
                ConflictPolicy::Skip => {}
                ConflictPolicy::KeepBoth => {
                    let mut dst = unique_dest_path(target_dir, name);
                    while reserved.contains(&dst) {
                        let next_name = dst
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| name.to_string());
                        dst = unique_dest_path(target_dir, &format!("{next_name}_copy"));
                    }
                    reserved.insert(dst.clone());
                    ready.push((src.clone(), dst, false));
                }
            }
        }
    }
    PreparedFileOps { ready, collisions }
}

pub fn unique_dest_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() && fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|e| e.to_str());
    for n in 1..1000 {
        let next_name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let p = dir.join(next_name);
        if !p.exists() && fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
    dir.join(format!("{name}_copy"))
}

pub fn copy_path_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        return std::os::unix::fs::symlink(target, dst);
    }
    if meta.is_dir() {
        if let Ok(canon_src) = fs::canonicalize(src) {
            if let Some(dst_parent) = dst.parent() {
                if let Ok(canon_parent) = fs::canonicalize(dst_parent) {
                    if canon_parent == canon_src || canon_parent.starts_with(&canon_src) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "Cannot copy a directory into itself",
                        ));
                    }
                }
            }
        }
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_path_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

fn is_shared_lib_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".so") || lower.contains(".so.")
}

fn is_elf_binary(path: &Path) -> bool {
    if is_shared_lib_name(path) {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == [0x7F, b'E', b'L', b'F']
}

pub(crate) fn is_shebang_script(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && magic == *b"#!"
}

pub(crate) fn has_exec_bit(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

pub(crate) fn is_runnable_binary(path: &Path) -> bool {
    !is_shared_lib_name(path)
        && (is_elf_binary(path)
            || path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("appimage")))
}

pub(crate) fn make_executable(path: &Path) -> std::io::Result<()> {
    let meta = fs::metadata(path)?;
    let mut perms = meta.permissions();
    perms.set_mode(perms.mode() | 0o100);
    fs::set_permissions(path, perms)
}

pub(crate) fn launch_executable(path: &Path) -> Result<(), String> {
    if !has_exec_bit(path) {
        return Err("NOT_EXECUTABLE".to_string());
    }
    let cwd = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Command::new(path)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(crate) fn make_executable_and_launch(path: &Path) -> Result<(), String> {
    if !has_exec_bit(path) {
        make_executable(path).map_err(|e| format!("chmod +x failed: {e}"))?;
    }
    launch_executable(path)
}

pub(crate) fn icon_for_file(item: &FileItem) -> IconKind {
    if item.is_dir {
        return IconKind::Folder;
    }
    if is_runnable_binary(&item.path) {
        return IconKind::Launcher;
    }
    let ext = Path::new(&item.name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "svg" | "bmp" | "gif" | "ppm" | "pdf" => IconKind::Preview,
        "ttf" | "otf" | "woff" | "woff2" => IconKind::Fonts,
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "mp3" | "wav" | "flac" | "ogg" | "m4a" | "opus" => {
            IconKind::Player
        }
        _ => IconKind::FileDoc,
    }
}

pub(crate) fn open_file_path(path: &Path) {
    let mime = rage_sys::desktop_apps::guess_mime_type(path);
    if let Some(def_id) = rage_sys::desktop_apps::default_app_id_for_mime(&mime) {
        let apps = rage_sys::desktop_apps::scan_applications();
        let stem = def_id.strip_suffix(".desktop").unwrap_or(&def_id);
        if let Some(entry) = apps.iter().find(|a| {
            a.id.eq_ignore_ascii_case(stem)
                || a.desktop_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&def_id))
        }) {
            if rage_sys::desktop_apps::launch_desktop_entry(entry, &[path.to_path_buf()]).is_ok() {
                return;
            }
        }
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let app = match ext.as_str() {
        "txt" | "md" | "rs" | "toml" | "json" | "yaml" | "yml" | "sh" | "py" | "js" | "ts"
        | "c" | "h" | "cpp" | "css" | "html" | "ini" | "conf" | "log" => "rage-editor",
        "png" | "jpg" | "jpeg" | "webp" | "svg" | "bmp" | "gif" | "ppm" | "pdf" => "rage-preview",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "mp3" | "wav" | "flac" | "ogg" | "m4a"
        | "opus" => "rage-player",
        _ => "xdg-open",
    };
    if std::process::Command::new(app).arg(path).spawn().is_err() && app != "xdg-open" {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

pub(crate) enum ArchiveEvent {
    Progress(ArchiveProgress),
    Finished(Result<PathBuf, ArchiveError>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveFormat {
    Zip,
    TarGz,
    TarZst,
}

pub(crate) fn bookmarks_config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| ViewPlace::Home.resolve_path().join(".config"));
    base.join("rageos").join("files_bookmarks.txt")
}

pub(crate) fn load_bookmarks_from(path: &Path) -> Vec<PathBuf> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let p = PathBuf::from(line.trim());
        if !p.as_os_str().is_empty() && p.is_dir() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

pub(crate) fn save_bookmarks_to(path: &Path, bookmarks: &[PathBuf]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let body = bookmarks
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = fs::write(path, body);
}

pub(crate) fn runtime_clipboard_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("rageos-file-clipboard")
}

pub(crate) fn write_shared_file_clipboard_to(clip_file: &Path, paths: &[PathBuf], cut: bool) {
    let mode = if cut { "cut" } else { "copy" };
    let mut content = String::from(mode);
    content.push('\n');
    for p in paths {
        content.push_str(&p.to_string_lossy());
        content.push('\n');
    }
    if let Some(parent) = clip_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(clip_file, content);
}

pub(crate) fn read_shared_file_clipboard_from(clip_file: &Path) -> Option<ClipboardOp> {
    let raw = fs::read_to_string(clip_file).ok()?;
    let mut lines = raw.lines();
    let mode = lines.next()?.trim();
    let paths: Vec<PathBuf> = lines
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists() || fs::symlink_metadata(p).is_ok())
        .collect();
    if paths.is_empty() {
        return None;
    }
    match mode {
        "cut" => Some(ClipboardOp::Cut(paths)),
        "copy" => Some(ClipboardOp::Copy(paths)),
        _ => None,
    }
}

pub(crate) fn write_shared_file_clipboard(paths: &[PathBuf], cut: bool) {
    write_shared_file_clipboard_to(&runtime_clipboard_path(), paths, cut);
    clipboard_set_file_uris(paths);
}

pub(crate) fn read_shared_file_clipboard() -> Option<ClipboardOp> {
    read_shared_file_clipboard_from(&runtime_clipboard_path())
}

pub(crate) fn clear_shared_file_clipboard() {
    let _ = fs::remove_file(runtime_clipboard_path());
}

pub(crate) fn remove_existing_path(path: &Path) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}

pub(crate) fn measure_path_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 1;
    }
    if meta.is_dir() {
        let mut sum = 1u64;
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                sum = sum.saturating_add(measure_path_bytes(&e.path()));
            }
        }
        sum.max(1)
    } else {
        meta.len().max(1)
    }
}

pub(crate) fn copy_path_with_progress(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    copied_bytes: &mut u64,
    on_progress: &mut impl FnMut(u64, &str),
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Canceled".into());
    }
    let meta = fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(target, dst).map_err(|e| e.to_string())?;
        *copied_bytes = copied_bytes.saturating_add(1);
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        on_progress(*copied_bytes, &name);
        return Ok(());
    }
    if meta.is_dir() {
        if let Ok(canon_src) = fs::canonicalize(src) {
            if let Some(dst_parent) = dst.parent() {
                if let Ok(canon_parent) = fs::canonicalize(dst_parent) {
                    if canon_parent == canon_src || canon_parent.starts_with(&canon_src) {
                        return Err("Cannot copy a directory into itself".into());
                    }
                }
            }
        }
        fs::create_dir_all(dst).map_err(|e| e.to_string())?;
        *copied_bytes = copied_bytes.saturating_add(1);
        for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            copy_path_with_progress(
                &entry.path(),
                &dst.join(entry.file_name()),
                cancel,
                copied_bytes,
                on_progress,
            )?;
        }
        preserve_mtime(&meta, dst);
        return Ok(());
    }

    let mut reader = fs::File::open(src).map_err(|e| e.to_string())?;
    let mut writer = fs::File::create(dst).map_err(|e| e.to_string())?;
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut buf = vec![0u8; 256 * 1024];
    let file_len = meta.len();
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(writer);
            let _ = fs::remove_file(dst);
            return Err("Canceled".into());
        }
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        *copied_bytes = copied_bytes.saturating_add(n as u64);
        on_progress(*copied_bytes, &name);
    }
    if file_len == 0 {
        *copied_bytes = copied_bytes.saturating_add(1);
        on_progress(*copied_bytes, &name);
    }
    let _ = fs::set_permissions(dst, meta.permissions());
    preserve_mtime(&meta, dst);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarEntry {
    Header(&'static str),
    Place(ViewPlace),
    Bookmark(PathBuf),
    Root,
    Volume(MountedVolume),
    UnmountedVolume(UnmountedVolume),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileOpKind {
    Copy,
    Move,
    Duplicate,
}

impl FileOpKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Copy => "Copying",
            Self::Move => "Moving",
            Self::Duplicate => "Duplicating",
        }
    }
}

pub(crate) enum FileOpEvent {
    Progress {
        done_bytes: u64,
        total_bytes: u64,
        entry: String,
    },
    Finished {
        pairs: Vec<(PathBuf, PathBuf)>,
        err: Option<String>,
        canceled: bool,
    },
}

pub(crate) struct FileOpJob {
    pub(crate) kind: FileOpKind,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) rx: mpsc::Receiver<FileOpEvent>,
    pub(crate) progress: f32,
    pub(crate) pct: u8,
    pub(crate) current_entry: String,
    pub(crate) target_dir: PathBuf,
    pub(crate) started_at: Instant,
    pub(crate) done_bytes: u64,
    pub(crate) total_bytes: u64,
    pub(crate) speed_bps: f64,
    pub(crate) eta_secs: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) enum UndoAction {
    Rename { old_path: PathBuf, new_path: PathBuf },
    BatchRename { pairs: Vec<(PathBuf, PathBuf)> },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    Trash { trash_paths: Vec<PathBuf> },
    Restore { orig_paths: Vec<PathBuf> },
    Created { paths: Vec<PathBuf> },
    Symlink { link_path: PathBuf, target: PathBuf },
}

impl UndoAction {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Rename { .. } => "Rename",
            Self::BatchRename { .. } => "Batch Rename",
            Self::Move { .. } => "Move",
            Self::Trash { .. } => "Move to Trash",
            Self::Restore { .. } => "Restore",
            Self::Created { .. } => "Create",
            Self::Symlink { .. } => "Symlink",
        }
    }
}

pub(crate) struct ArchiveJob {
    pub(crate) op_label: &'static str,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) rx: mpsc::Receiver<ArchiveEvent>,
    pub(crate) progress: f32,
    pub(crate) pct: u8,
    pub(crate) current_entry: String,
    pub(crate) target_dir: PathBuf,
}
