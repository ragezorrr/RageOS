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
    time::UNIX_EPOCH,
};

use rage_sys::{
    archive::{is_archive_path, ArchiveError, ArchiveProgress},
    system_info::{MountedVolume, UnmountedVolume},
};
use rage_ui::{clipboard_set_file_uris, IconKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_secs: i64,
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
    Trash,
}

impl ViewPlace {
    pub(crate) const ALL: [Self; 6] = [
        Self::Home,
        Self::Desktop,
        Self::Documents,
        Self::Downloads,
        Self::Pictures,
        Self::Trash,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Desktop => "Desktop",
            Self::Documents => "Documents",
            Self::Downloads => "Downloads",
            Self::Pictures => "Pictures",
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
            Self::Trash => IconKind::Trash,
        }
    }

    pub(crate) fn resolve_path(self) -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        match self {
            Self::Home => home,
            Self::Desktop => home.join("Desktop"),
            Self::Documents => home.join("Documents"),
            Self::Downloads => home.join("Downloads"),
            Self::Pictures => home.join("Pictures"),
            Self::Trash => home.join(".local/share/Trash/files"),
        }
    }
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

#[cfg(test)]
pub fn read_directory_sorted(dir: &Path, filter: &str) -> Vec<FileItem> {
    read_directory_sorted_opts(dir, filter, false)
}

pub fn read_directory_sorted_opts(dir: &Path, filter: &str, show_hidden: bool) -> Vec<FileItem> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let q = filter.trim().to_lowercase();
    let mut items: Vec<FileItem> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !show_hidden && name.starts_with('.') {
                return None;
            }
            if !q.is_empty() && !name.to_lowercase().contains(&q) {
                return None;
            }
            let path = e.path();
            let meta = e.metadata().ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or_else(|| path.is_dir());
            let modified_secs = metadata_modified_secs(meta.as_ref());
            let size_bytes = if is_dir {
                0
            } else {
                meta.map(|m| m.len()).unwrap_or(0)
            };
            Some(FileItem {
                name,
                path,
                is_dir,
                size_bytes,
                modified_secs,
            })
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
    let q = filter.trim().to_lowercase();
    if q.is_empty() {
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
            let meta = fs::symlink_metadata(&path).ok();
            let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            if file_name.to_lowercase().contains(&q) {
                let rel_name = path
                    .strip_prefix(root)
                    .map(|r| r.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| file_name.clone());
                let modified_secs = metadata_modified_secs(meta.as_ref());
                let size_bytes = if is_dir {
                    0
                } else {
                    meta.as_ref().map(|m| m.len()).unwrap_or(0)
                };
                out.push(FileItem {
                    name: rel_name,
                    path: path.clone(),
                    is_dir,
                    size_bytes,
                    modified_secs,
                });
            }
            if is_dir && !is_symlink && depth < max_depth {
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
    if item.is_dir {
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

pub(crate) fn format_modified(secs: i64) -> String {
    if secs <= 0 {
        return "—".into();
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    // Civil date from Unix days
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

pub fn unique_dest_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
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
        if !p.exists() {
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
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "mp3" | "wav" | "flac" | "ogg" | "m4a" | "opus" => {
            IconKind::Player
        }
        _ => IconKind::FileDoc,
    }
}

pub(crate) fn open_file_path(path: &Path) {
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
}

#[derive(Debug, Clone)]
pub(crate) enum UndoAction {
    Rename { old_path: PathBuf, new_path: PathBuf },
    BatchRename { pairs: Vec<(PathBuf, PathBuf)> },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    Trash { trash_paths: Vec<PathBuf> },
    Created { paths: Vec<PathBuf> },
}

impl UndoAction {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Rename { .. } => "Rename",
            Self::BatchRename { .. } => "Batch Rename",
            Self::Move { .. } => "Move",
            Self::Trash { .. } => "Move to Trash",
            Self::Created { .. } => "Create",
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


