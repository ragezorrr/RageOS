//! RageOS File Manager (`rage-files`), supporting grid/list views, tabs, thumbnails, Quick Preview, DnD, and Trash.

mod picker;
mod thumbs;

use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use rage_sys::{
    archive::{compress_to_zip, extract_archive, is_archive_path, ArchiveError, ArchiveProgress},
    system_info::{scan_mounted_volumes, unmount_volume, MountedVolume},
    trash::{empty_trash, list_trash, move_to_trash, restore_from_trash, TrashEntry},
};
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, clipboard_get_file_uris, clipboard_set, clipboard_set_file_uris,
    ctx_menu_disabled, draw_glyph_icon, draw_squircle_icon, run_app, split_sidebar_hit_index,
    ActionValue, Canvas, FontCache, IconKind, KeyInput, Keysym, RageApp, Rect, ThemeSnapshot,
    UiContext, UiInteraction, Widget, WidgetAction,
};
use thumbs::{is_thumbnail_image, QuickPreviewState, ThumbnailCache};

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
    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Modified => "Date",
            Self::Type => "Type",
            Self::Size => "Size",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Name => Self::Modified,
            Self::Modified => Self::Size,
            Self::Size => Self::Type,
            Self::Type => Self::Name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewPlace {
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Trash,
}

impl ViewPlace {
    const ALL: [Self; 6] = [
        Self::Home,
        Self::Desktop,
        Self::Documents,
        Self::Downloads,
        Self::Pictures,
        Self::Trash,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Desktop => "Desktop",
            Self::Documents => "Documents",
            Self::Downloads => "Downloads",
            Self::Pictures => "Pictures",
            Self::Trash => "Trash",
        }
    }

    fn icon(self) -> IconKind {
        match self {
            Self::Home => IconKind::Home,
            Self::Desktop => IconKind::Desktop,
            Self::Documents => IconKind::FileDoc,
            Self::Downloads => IconKind::Download,
            Self::Pictures => IconKind::Preview,
            Self::Trash => IconKind::Trash,
        }
    }

    fn resolve_path(self) -> PathBuf {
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

fn metadata_modified_secs(meta: Option<&fs::Metadata>) -> i64 {
    meta.and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn dir_fingerprint(dir: &Path) -> Option<(i64, usize)> {
    let mtime = metadata_modified_secs(fs::metadata(dir).ok().as_ref());
    let count = fs::read_dir(dir).ok()?.count();
    Some((mtime, count))
}

fn expand_user_path(raw: &str) -> PathBuf {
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

fn item_kind_label(item: &FileItem) -> &'static str {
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

fn format_size(bytes: u64) -> String {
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

fn format_modified(secs: i64) -> String {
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

fn format_permissions(mode: u32) -> String {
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
enum ClipboardOp {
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

fn is_shebang_script(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && magic == *b"#!"
}

fn has_exec_bit(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn is_runnable_binary(path: &Path) -> bool {
    !is_shared_lib_name(path)
        && (is_elf_binary(path)
            || path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("appimage")))
}

fn make_executable(path: &Path) -> std::io::Result<()> {
    let meta = fs::metadata(path)?;
    let mut perms = meta.permissions();
    perms.set_mode(perms.mode() | 0o100);
    fs::set_permissions(path, perms)
}

fn launch_executable(path: &Path) -> Result<(), String> {
    if !has_exec_bit(path) {
        make_executable(path).map_err(|e| format!("chmod +x failed: {e}"))?;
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

fn icon_for_file(item: &FileItem) -> IconKind {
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

fn open_file_path(path: &Path) {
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

enum ArchiveEvent {
    Progress(ArchiveProgress),
    Finished(Result<PathBuf, ArchiveError>),
}

fn bookmarks_config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| ViewPlace::Home.resolve_path().join(".config"));
    base.join("rageos").join("files_bookmarks.txt")
}

fn load_bookmarks_from(path: &Path) -> Vec<PathBuf> {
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

fn save_bookmarks_to(path: &Path, bookmarks: &[PathBuf]) {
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

fn runtime_clipboard_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("rageos-file-clipboard")
}

fn write_shared_file_clipboard_to(clip_file: &Path, paths: &[PathBuf], cut: bool) {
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

fn read_shared_file_clipboard_from(clip_file: &Path) -> Option<ClipboardOp> {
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

fn write_shared_file_clipboard(paths: &[PathBuf], cut: bool) {
    write_shared_file_clipboard_to(&runtime_clipboard_path(), paths, cut);
    clipboard_set_file_uris(paths);
}

fn read_shared_file_clipboard() -> Option<ClipboardOp> {
    read_shared_file_clipboard_from(&runtime_clipboard_path())
}

fn clear_shared_file_clipboard() {
    let _ = fs::remove_file(runtime_clipboard_path());
}

fn measure_path_bytes(path: &Path) -> u64 {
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

fn copy_path_with_progress(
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
enum SidebarEntry {
    Header(&'static str),
    Place(ViewPlace),
    Bookmark(PathBuf),
    Root,
    Volume(MountedVolume),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileOpKind {
    Copy,
    Move,
    Duplicate,
}

impl FileOpKind {
    fn label(self) -> &'static str {
        match self {
            Self::Copy => "Copying",
            Self::Move => "Moving",
            Self::Duplicate => "Duplicating",
        }
    }
}

enum FileOpEvent {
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

struct FileOpJob {
    kind: FileOpKind,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<FileOpEvent>,
    progress: f32,
    pct: u8,
    current_entry: String,
    target_dir: PathBuf,
}

#[derive(Debug, Clone)]
enum UndoAction {
    Rename { old_path: PathBuf, new_path: PathBuf },
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    Trash { trash_paths: Vec<PathBuf> },
    Created { paths: Vec<PathBuf> },
}

impl UndoAction {
    fn label(&self) -> &'static str {
        match self {
            Self::Rename { .. } => "Rename",
            Self::Move { .. } => "Move",
            Self::Trash { .. } => "Move to Trash",
            Self::Created { .. } => "Create",
        }
    }
}

struct ArchiveJob {
    op_label: &'static str,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<ArchiveEvent>,
    progress: f32,
    pct: u8,
    current_entry: String,
    target_dir: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct DragSelect {
    button: u32,
    start_x: f32,
    start_y: f32,
    cur_x: f32,
    cur_y: f32,
    active: bool,
    additive: bool,
}

impl DragSelect {
    fn rect(self) -> Rect {
        let x0 = self.start_x.min(self.cur_x);
        let y0 = self.start_y.min(self.cur_y);
        let x1 = self.start_x.max(self.cur_x);
        let y1 = self.start_y.max(self.cur_y);
        Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
    }
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
}

#[derive(Debug, Clone)]
struct TabState {
    current_dir: PathBuf,
    history: Vec<PathBuf>,
    history_pos: usize,
    in_trash: bool,
    search: String,
    scroll_row: usize,
    scroll_accum: f32,
}

#[derive(Debug, Clone)]
enum DropTarget {
    Folder {
        dir: PathBuf,
        rect: Rect,
        label: String,
    },
    Trash {
        rect: Rect,
    },
}

impl DropTarget {
    fn rect(&self) -> Rect {
        match self {
            Self::Folder { rect, .. } | Self::Trash { rect } => *rect,
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Folder { label, .. } => label,
            Self::Trash { .. } => "Trash",
        }
    }
}

#[derive(Debug, Clone)]
struct ItemDrag {
    paths: Vec<PathBuf>,
    start_x: f32,
    start_y: f32,
    cur_x: f32,
    cur_y: f32,
    active: bool,
    drop_target: Option<DropTarget>,
}

struct FilesApp {
    theme: RageTheme,
    measure_fonts: FontCache,
    sidebar_idx: usize,
    bookmarks: Vec<PathBuf>,
    volumes: Vec<MountedVolume>,
    last_volume_poll: Instant,
    sidebar_context_menu: Option<(f32, f32, SidebarEntry)>,
    tabs: Vec<TabState>,
    active_tab: usize,
    current_dir: PathBuf,
    history: Vec<PathBuf>,
    history_pos: usize,
    in_trash: bool,
    list_mode: bool,
    show_hidden: bool,
    sort_field: SortField,
    sort_asc: bool,
    search: String,
    entries: Vec<FileItem>,
    trash_entries: Vec<TrashEntry>,
    selected_idx: Option<usize>,
    selected_indices: BTreeSet<usize>,
    drag_select: Option<DragSelect>,
    drag_base_selection: BTreeSet<usize>,
    item_drag: Option<ItemDrag>,
    last_pointer: (f32, f32),
    ctrl_down: bool,
    shift_down: bool,
    last_click: Option<(usize, Instant)>,
    clipboard: Option<ClipboardOp>,
    undo_stack: Vec<UndoAction>,
    renaming: Option<(PathBuf, String)>,
    path_bar: Option<String>,
    pending_focus_input: Option<String>,
    context_menu: Option<(f32, f32, Vec<(String, bool)>)>,
    last_hover_list_row: Option<usize>,
    scroll_row: usize,
    scroll_accum: f32,
    last_view_size: (f32, f32),
    archive_job: Option<ArchiveJob>,
    file_op_job: Option<FileOpJob>,
    thumbs: ThumbnailCache,
    quick_preview: Option<QuickPreviewState>,
    confirm_empty_trash: bool,
    confirm_delete_permanent: bool,
    dir_fingerprint: Option<(i64, usize)>,
    last_dir_poll: Instant,
    status: String,
}

impl FilesApp {
    #[cfg(test)]
    fn new(start_in_trash: bool) -> Self {
        Self::open(start_in_trash, None)
    }

    fn open(start_in_trash: bool, initial_path: Option<PathBuf>) -> Self {
        let mut place = if start_in_trash {
            ViewPlace::Trash
        } else {
            ViewPlace::Home
        };
        let mut start_dir = place.resolve_path();
        let mut select_file_name: Option<String> = None;

        if !start_in_trash {
            if let Some(raw) = initial_path {
                let expanded = raw
                    .to_str()
                    .map(expand_user_path)
                    .unwrap_or(raw);
                let resolved = fs::canonicalize(&expanded).unwrap_or(expanded);
                if resolved.is_dir() {
                    start_dir = resolved;
                    place = ViewPlace::ALL
                        .iter()
                        .copied()
                        .find(|p| *p != ViewPlace::Trash && p.resolve_path() == start_dir)
                        .unwrap_or(ViewPlace::Home);
                } else if resolved.is_file() {
                    if let Some(parent) = resolved.parent() {
                        start_dir = parent.to_path_buf();
                        select_file_name = resolved
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned());
                    }
                }
            }
        }

        let bookmarks = load_bookmarks_from(&bookmarks_config_path());
        let volumes = scan_mounted_volumes();
        let _ = place;

        let init_tab = TabState {
            current_dir: start_dir.clone(),
            history: vec![start_dir.clone()],
            history_pos: 0,
            in_trash: start_in_trash,
            search: String::new(),
            scroll_row: 0,
            scroll_accum: 0.0,
        };
        let mut app = Self {
            theme: RageTheme::default(),
            measure_fonts: FontCache::new(),
            sidebar_idx: 0,
            bookmarks,
            volumes,
            last_volume_poll: Instant::now(),
            sidebar_context_menu: None,
            tabs: vec![init_tab],
            active_tab: 0,
            current_dir: start_dir.clone(),
            history: vec![start_dir],
            history_pos: 0,
            in_trash: start_in_trash,
            list_mode: false,
            show_hidden: false,
            sort_field: SortField::Name,
            sort_asc: true,
            search: String::new(),
            entries: Vec::new(),
            trash_entries: Vec::new(),
            selected_idx: None,
            selected_indices: BTreeSet::new(),
            drag_select: None,
            drag_base_selection: BTreeSet::new(),
            item_drag: None,
            last_pointer: (-1.0, -1.0),
            ctrl_down: false,
            shift_down: false,
            last_click: None,
            clipboard: None,
            undo_stack: Vec::new(),
            renaming: None,
            path_bar: None,
            pending_focus_input: None,
            context_menu: None,
            last_hover_list_row: None,
            scroll_row: 0,
            scroll_accum: 0.0,
            last_view_size: (828.0, 520.0),
            archive_job: None,
            file_op_job: None,
            thumbs: ThumbnailCache::new(),
            quick_preview: None,
            confirm_empty_trash: false,
            confirm_delete_permanent: false,
            dir_fingerprint: None,
            last_dir_poll: Instant::now(),
            status: String::new(),
        };
        app.sync_sidebar_idx();
        app.reload();
        if let Some(target_name) = select_file_name {
            if let Some(idx) = app.entries.iter().position(|e| e.name == target_name) {
                app.select_single(idx);
                app.update_selection_status();
                app.ensure_selected_visible();
            }
        }
        app
    }

    fn build_sidebar_entries(&self) -> Vec<SidebarEntry> {
        let mut out = Vec::new();
        out.push(SidebarEntry::Header("FAVORITES"));
        for p in ViewPlace::ALL {
            out.push(SidebarEntry::Place(p));
        }
        for bm in &self.bookmarks {
            out.push(SidebarEntry::Bookmark(bm.clone()));
        }
        out.push(SidebarEntry::Header("LOCATIONS"));
        out.push(SidebarEntry::Root);
        for vol in &self.volumes {
            out.push(SidebarEntry::Volume(vol.clone()));
        }
        out
    }

    fn sidebar_widget_items(&self) -> Vec<(String, IconKind)> {
        self.build_sidebar_entries()
            .into_iter()
            .map(|entry| match entry {
                SidebarEntry::Header(title) => (format!("##{title}"), IconKind::Folder),
                SidebarEntry::Place(p) => (p.label().to_string(), p.icon()),
                SidebarEntry::Bookmark(p) => {
                    let lbl = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Folder")
                        .to_string();
                    (lbl, IconKind::Folder)
                }
                SidebarEntry::Root => ("Root (/)".to_string(), IconKind::Disks),
                SidebarEntry::Volume(v) => (
                    v.label,
                    if v.removable {
                        IconKind::DriveRemovable
                    } else {
                        IconKind::Disks
                    },
                ),
            })
            .collect()
    }

    fn sync_sidebar_idx(&mut self) {
        let entries = self.build_sidebar_entries();
        self.sidebar_idx = if self.in_trash {
            entries
                .iter()
                .position(|e| matches!(e, SidebarEntry::Place(ViewPlace::Trash)))
                .unwrap_or(usize::MAX)
        } else {
            entries
                .iter()
                .position(|e| match e {
                    SidebarEntry::Place(p) => *p != ViewPlace::Trash && p.resolve_path() == self.current_dir,
                    SidebarEntry::Bookmark(p) => *p == self.current_dir,
                    SidebarEntry::Root => self.current_dir == Path::new("/"),
                    SidebarEntry::Volume(v) => v.mount == self.current_dir,
                    SidebarEntry::Header(_) => false,
                })
                .unwrap_or(usize::MAX)
        };
    }

    fn pin_bookmark(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        if ViewPlace::ALL
            .iter()
            .any(|p| *p != ViewPlace::Trash && p.resolve_path() == dir)
            || dir == Path::new("/")
        {
            self.status = "Already in sidebar".into();
            return;
        }
        if !self.bookmarks.contains(&dir) {
            self.bookmarks.push(dir.clone());
            save_bookmarks_to(&bookmarks_config_path(), &self.bookmarks);
            self.sync_sidebar_idx();
            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.status = format!("Pinned {name} to sidebar");
        }
    }

    fn unpin_bookmark(&mut self, dir: &Path) {
        if let Some(pos) = self.bookmarks.iter().position(|p| p == dir) {
            self.bookmarks.remove(pos);
            save_bookmarks_to(&bookmarks_config_path(), &self.bookmarks);
            self.sync_sidebar_idx();
            self.status = "Removed bookmark from sidebar".into();
        }
    }

    fn request_empty_trash(&mut self) {
        if self.entries.is_empty() {
            self.status = "Trash is already empty".into();
        } else {
            self.confirm_empty_trash = true;
        }
    }

    fn is_selected(&self, idx: usize) -> bool {
        self.selected_indices.contains(&idx)
            || (self.selected_indices.is_empty() && self.selected_idx == Some(idx))
    }

    fn selected_count(&self) -> usize {
        if !self.selected_indices.is_empty() {
            self.selected_indices
                .iter()
                .filter(|&&i| i < self.entries.len())
                .count()
        } else if self.selected_idx.is_some_and(|i| i < self.entries.len()) {
            1
        } else {
            0
        }
    }

    fn selected_item(&self) -> Option<&FileItem> {
        self.selected_idx
            .filter(|&i| i < self.entries.len())
            .or_else(|| self.selected_indices.iter().next().copied().filter(|&i| i < self.entries.len()))
            .and_then(|i| self.entries.get(i))
    }

    fn selected_items(&self) -> Vec<FileItem> {
        if !self.selected_indices.is_empty() {
            self.selected_indices
                .iter()
                .filter_map(|&i| self.entries.get(i).cloned())
                .collect()
        } else {
            self.selected_idx
                .and_then(|i| self.entries.get(i).cloned())
                .into_iter()
                .collect()
        }
    }

    fn select_single(&mut self, idx: usize) {
        self.selected_indices.clear();
        if idx < self.entries.len() {
            self.selected_indices.insert(idx);
            self.selected_idx = Some(idx);
        } else {
            self.selected_idx = None;
        }
    }

    fn toggle_select(&mut self, idx: usize) {
        if idx >= self.entries.len() {
            return;
        }
        if self.selected_indices.is_empty() {
            if let Some(prev) = self.selected_idx {
                self.selected_indices.insert(prev);
            }
        }
        if self.selected_indices.contains(&idx) {
            self.selected_indices.remove(&idx);
            if self.selected_idx == Some(idx) {
                self.selected_idx = self.selected_indices.iter().next_back().copied();
            }
        } else {
            self.selected_indices.insert(idx);
            self.selected_idx = Some(idx);
        }
    }

    fn select_range(&mut self, to: usize) {
        if self.entries.is_empty() || to >= self.entries.len() {
            return;
        }
        let anchor = self.selected_idx.unwrap_or(0).min(self.entries.len() - 1);
        let (lo, hi) = if anchor <= to { (anchor, to) } else { (to, anchor) };
        self.selected_indices.clear();
        for i in lo..=hi {
            self.selected_indices.insert(i);
        }
        self.selected_idx = Some(anchor);
    }

    fn select_all(&mut self) {
        self.selected_indices = (0..self.entries.len()).collect();
        self.selected_idx = (!self.entries.is_empty()).then_some(0);
        self.update_selection_status();
    }

    fn clear_selection(&mut self) {
        self.selected_indices.clear();
        self.selected_idx = None;
        self.last_click = None;
    }

    fn update_selection_status(&mut self) {
        let items = self.selected_items();
        match items.len() {
            0 => {
                self.status = if self.in_trash {
                    format!("Trash — {} items", self.entries.len())
                } else {
                    format!("{} — {} items", self.current_dir.display(), self.entries.len())
                };
            }
            1 => {
                let item = &items[0];
                if self.in_trash {
                    self.status = format!("{} — in Trash (Restore or Empty Trash)", item.name);
                } else if item.is_dir {
                    self.status = item.path.display().to_string();
                } else {
                    self.status = format!("{} — {}", item.path.display(), format_size(item.size_bytes));
                }
            }
            n => {
                let total_bytes: u64 = items.iter().filter(|i| !i.is_dir).map(|i| i.size_bytes).sum();
                self.status = if total_bytes > 0 {
                    format!("{n} items selected ({})", format_size(total_bytes))
                } else {
                    format!("{n} items selected")
                };
            }
        }
    }

    fn ensure_selected_visible(&mut self) {
        let Some(idx) = self.selected_idx.filter(|&i| i < self.entries.len()) else {
            return;
        };
        let (w, h) = self.last_view_size;
        let (_, _, content_w, _, grid_h) = self.content_layout(w, h);
        let (row, visible_rows) = if !self.list_mode {
            let (cols, _, _, vis) = Self::grid_metrics(content_w, grid_h);
            (idx / cols.max(1), vis.max(1))
        } else {
            let vis = ((grid_h - 32.0) / 28.0).floor().max(1.0) as usize;
            (idx, vis)
        };
        if row < self.scroll_row {
            self.scroll_row = row;
        } else if row >= self.scroll_row + visible_rows {
            self.scroll_row = row + 1 - visible_rows;
        }
    }

    fn handle_item_click(&mut self, idx: usize) {
        let Some(item) = self.entries.get(idx).cloned() else {
            return;
        };
        if self.ctrl_down {
            self.last_click = None;
            self.toggle_select(idx);
            self.update_selection_status();
            return;
        }
        if self.shift_down {
            self.last_click = None;
            self.select_range(idx);
            self.update_selection_status();
            return;
        }
        let is_dbl = self
            .last_click
            .is_some_and(|(prev, t)| prev == idx && t.elapsed() <= Duration::from_millis(380));
        if is_dbl && !self.in_trash {
            self.last_click = None;
            self.open_item(item);
        } else {
            self.select_single(idx);
            self.last_click = Some((idx, Instant::now()));
            self.update_selection_status();
        }
    }

    fn set_sort(&mut self, field: SortField) {
        if self.sort_field == field {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_field = field;
            self.sort_asc = matches!(field, SortField::Name | SortField::Type);
        }
        self.reload_preserving_selection();
    }

    fn cycle_sort(&mut self) {
        let next = self.sort_field.next();
        self.sort_field = next;
        self.sort_asc = matches!(next, SortField::Name | SortField::Type);
        self.reload_preserving_selection();
    }

    fn push_undo(&mut self, act: UndoAction) {
        self.undo_stack.push(act);
        if self.undo_stack.len() > 32 {
            self.undo_stack.remove(0);
        }
    }

    fn undo_last(&mut self) {
        let Some(act) = self.undo_stack.pop() else {
            self.status = "Nothing to undo".into();
            return;
        };
        match act {
            UndoAction::Rename { old_path, new_path } => {
                match fs::rename(&new_path, &old_path) {
                    Ok(()) => {
                        self.reload();
                        if let Some(idx) = self.entries.iter().position(|e| e.path == old_path) {
                            self.select_single(idx);
                        }
                        self.status = format!(
                            "Undid rename -> {}",
                            old_path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                        );
                    }
                    Err(e) => self.status = format!("Undo rename failed: {e}"),
                }
            }
            UndoAction::Move { pairs } => {
                let mut undone = 0usize;
                for (orig, dst) in pairs.into_iter().rev() {
                    if !(dst.exists() || fs::symlink_metadata(&dst).is_ok()) || orig.exists() {
                        continue;
                    }
                    let res = fs::rename(&dst, &orig).or_else(|_| {
                        copy_path_recursive(&dst, &orig)?;
                        let meta = fs::symlink_metadata(&dst)?;
                        if meta.is_dir() && !meta.file_type().is_symlink() {
                            fs::remove_dir_all(&dst)
                        } else {
                            fs::remove_file(&dst)
                        }
                    });
                    if res.is_ok() {
                        undone += 1;
                    }
                }
                self.reload_preserving_selection();
                self.status = format!("Undid move ({undone} item(s))");
            }
            UndoAction::Trash { trash_paths } => {
                let trash = list_trash().unwrap_or_default();
                let mut restored = 0usize;
                for tp in trash_paths {
                    if let Some(entry) = trash.iter().find(|e| e.file_path == tp) {
                        if restore_from_trash(entry).is_ok() {
                            restored += 1;
                        }
                    }
                }
                self.reload_preserving_selection();
                self.status = format!("Restored {restored} item(s) (Undo)");
            }
            UndoAction::Created { paths } => {
                let mut trashed = 0usize;
                for p in paths {
                    if (p.exists() || fs::symlink_metadata(&p).is_ok()) && move_to_trash(&p).is_ok() {
                        trashed += 1;
                    }
                }
                self.reload_preserving_selection();
                self.status = format!("Undid creation ({trashed} item(s) moved to Trash)");
            }
        }
    }

    fn create_new_folder(&mut self) {
        if self.in_trash {
            return;
        }
        let target = unique_dest_path(&self.current_dir, "New Folder");
        match fs::create_dir(&target) {
            Ok(()) => {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "New Folder".into());
                self.push_undo(UndoAction::Created {
                    paths: vec![target.clone()],
                });
                self.reload();
                if let Some(idx) = self.entries.iter().position(|e| e.path == target) {
                    self.select_single(idx);
                }
                self.status = format!("Created folder: {name}");
            }
            Err(e) => self.status = format!("Create folder failed: {e}"),
        }
    }

    fn create_new_file(&mut self) {
        if self.in_trash {
            return;
        }
        let target = unique_dest_path(&self.current_dir, "New File.txt");
        match fs::write(&target, b"") {
            Ok(()) => {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "New File.txt".into());
                self.push_undo(UndoAction::Created {
                    paths: vec![target.clone()],
                });
                self.reload();
                if let Some(idx) = self.entries.iter().position(|e| e.path == target) {
                    self.select_single(idx);
                    self.ensure_selected_visible();
                }
                self.path_bar = None;
                self.renaming = Some((target, name.clone()));
                self.pending_focus_input = Some("rename_input".into());
                self.status = format!("Created {name} — type new name and press Enter");
            }
            Err(e) => self.status = format!("Create file failed: {e}"),
        }
    }

    fn copy_selected_to_clipboard(&mut self, cut: bool) {
        let paths: Vec<PathBuf> = self.selected_items().into_iter().map(|i| i.path).collect();
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        write_shared_file_clipboard(&paths, cut);
        self.clipboard = Some(if cut {
            ClipboardOp::Cut(paths)
        } else {
            ClipboardOp::Copy(paths)
        });
        let verb = if cut { "Cut" } else { "Copied" };
        self.status = if n == 1 {
            let name = self
                .selected_item()
                .map(|i| i.name.as_str())
                .unwrap_or("item");
            format!("{verb}: {name}")
        } else {
            format!("{verb} {n} items")
        };
    }

    fn has_paste_clipboard(&self) -> bool {
        self.clipboard.is_some() || read_shared_file_clipboard().is_some()
    }

    fn resolve_clipboard_for_paste(&self) -> Option<ClipboardOp> {
        self.clipboard
            .clone()
            .or_else(read_shared_file_clipboard)
            .or_else(|| {
                clipboard_get_file_uris()
                    .filter(|v| !v.is_empty())
                    .map(ClipboardOp::Copy)
            })
    }

    fn start_file_op_job(&mut self, kind: FileOpKind, ops: Vec<(PathBuf, PathBuf)>, target_dir: PathBuf) {
        if ops.is_empty() || self.file_op_job.is_some() || self.archive_job.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.status = format!("{} {} item(s)...", kind.label(), ops.len());
        self.file_op_job = Some(FileOpJob {
            kind,
            cancel,
            rx,
            progress: 0.0,
            pct: 0,
            current_entry: String::new(),
            target_dir,
        });
        std::thread::spawn(move || {
            let total_bytes: u64 = ops
                .iter()
                .map(|(s, _)| measure_path_bytes(s))
                .sum::<u64>()
                .max(1);
            let mut copied_bytes = 0u64;
            let mut done_pairs = Vec::with_capacity(ops.len());
            for (src, dst) in ops {
                if cancel_bg.load(Ordering::Relaxed) {
                    let _ = tx.send(FileOpEvent::Finished {
                        pairs: done_pairs,
                        err: None,
                        canceled: true,
                    });
                    return;
                }
                let entry_name = src
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let res = if kind == FileOpKind::Move {
                    if fs::rename(&src, &dst).is_ok() {
                        let b = measure_path_bytes(&dst);
                        copied_bytes = copied_bytes.saturating_add(b);
                        let _ = tx.send(FileOpEvent::Progress {
                            done_bytes: copied_bytes,
                            total_bytes,
                            entry: entry_name.clone(),
                        });
                        Ok(())
                    } else {
                        copy_path_with_progress(
                            &src,
                            &dst,
                            &cancel_bg,
                            &mut copied_bytes,
                            &mut |done, name| {
                                let _ = tx.send(FileOpEvent::Progress {
                                    done_bytes: done,
                                    total_bytes,
                                    entry: name.to_string(),
                                });
                            },
                        )
                        .and_then(|()| {
                            let meta = fs::symlink_metadata(&src).map_err(|e| e.to_string())?;
                            if meta.is_dir() && !meta.file_type().is_symlink() {
                                fs::remove_dir_all(&src).map_err(|e| e.to_string())
                            } else {
                                fs::remove_file(&src).map_err(|e| e.to_string())
                            }
                        })
                    }
                } else {
                    copy_path_with_progress(
                        &src,
                        &dst,
                        &cancel_bg,
                        &mut copied_bytes,
                        &mut |done, name| {
                            let _ = tx.send(FileOpEvent::Progress {
                                done_bytes: done,
                                total_bytes,
                                entry: name.to_string(),
                            });
                        },
                    )
                };
                match res {
                    Ok(()) => done_pairs.push((src, dst)),
                    Err(err) if err == "Canceled" => {
                        let _ = tx.send(FileOpEvent::Finished {
                            pairs: done_pairs,
                            err: None,
                            canceled: true,
                        });
                        return;
                    }
                    Err(err) => {
                        let _ = tx.send(FileOpEvent::Finished {
                            pairs: done_pairs,
                            err: Some(err),
                            canceled: false,
                        });
                        return;
                    }
                }
            }
            let _ = tx.send(FileOpEvent::Finished {
                pairs: done_pairs,
                err: None,
                canceled: false,
            });
        });
    }

    fn cancel_file_op_job(&mut self) {
        if let Some(job) = &self.file_op_job {
            job.cancel.store(true, Ordering::Relaxed);
            self.status = format!("Canceling {}...", job.kind.label().to_ascii_lowercase());
        }
    }

    fn poll_file_op_job(&mut self) -> bool {
        let mut changed = false;
        let mut finished: Option<(FileOpKind, PathBuf, Vec<(PathBuf, PathBuf)>, Option<String>, bool)> = None;
        if let Some(job) = &mut self.file_op_job {
            while let Ok(ev) = job.rx.try_recv() {
                changed = true;
                match ev {
                    FileOpEvent::Progress {
                        done_bytes,
                        total_bytes,
                        entry,
                    } => {
                        let ratio = (done_bytes as f32 / total_bytes.max(1) as f32).clamp(0.0, 1.0);
                        job.progress = ratio;
                        job.pct = (ratio * 100.0).round() as u8;
                        if !entry.is_empty() {
                            job.current_entry = entry;
                        }
                        self.status = if job.current_entry.is_empty() {
                            format!("{}... {}%", job.kind.label(), job.pct)
                        } else {
                            format!("{}... {}% ({})", job.kind.label(), job.pct, job.current_entry)
                        };
                    }
                    FileOpEvent::Finished {
                        pairs,
                        err,
                        canceled,
                    } => {
                        finished = Some((job.kind, job.target_dir.clone(), pairs, err, canceled));
                        break;
                    }
                }
            }
        }
        if let Some((kind, target_dir, pairs, err, canceled)) = finished {
            changed = true;
            self.file_op_job = None;
            if kind == FileOpKind::Move && err.is_none() && !canceled {
                self.clipboard = None;
                clear_shared_file_clipboard();
            }
            if !pairs.is_empty() {
                match kind {
                    FileOpKind::Move => self.push_undo(UndoAction::Move { pairs: pairs.clone() }),
                    FileOpKind::Copy | FileOpKind::Duplicate => self.push_undo(UndoAction::Created {
                        paths: pairs.iter().map(|(_, dst)| dst.clone()).collect(),
                    }),
                }
            }
            if !self.in_trash && self.current_dir == target_dir {
                self.reload();
                self.selected_indices.clear();
                for (_, dst) in &pairs {
                    if let Some(idx) = self.entries.iter().position(|e| &e.path == dst) {
                        self.selected_indices.insert(idx);
                        if self.selected_idx.is_none() {
                            self.selected_idx = Some(idx);
                        }
                    }
                }
            }
            if canceled {
                self.status = format!("{} canceled", kind.label());
            } else if let Some(msg) = err {
                self.status = format!("{} failed: {msg}", kind.label());
                if !cfg!(test) {
                    rage_sys::dbus_clients::send_desktop_notification(
                        rage_sys::dbus_clients::DesktopNotification {
                            app_name: "Files".into(),
                            app_icon: "rage-files".into(),
                            desktop_entry: "org.rageos.Files".into(),
                            summary: format!("{} Failed", kind.label()),
                            body: msg,
                            urgency: 2,
                            ..Default::default()
                        },
                    );
                }
            } else {
                let verb = match kind {
                    FileOpKind::Copy => "Copied",
                    FileOpKind::Move => "Moved",
                    FileOpKind::Duplicate => "Duplicated",
                };
                let summary_body = if pairs.len() == 1 {
                    format!(
                        "{verb}: {}",
                        pairs[0]
                            .1
                            .file_name()
                            .map(|n| n.to_string_lossy())
                            .unwrap_or_default()
                    )
                } else {
                    format!("{verb} {} items", pairs.len())
                };
                self.status = summary_body.clone();
                if !cfg!(test) && !pairs.is_empty() {
                    rage_sys::dbus_clients::send_desktop_notification(
                        rage_sys::dbus_clients::DesktopNotification {
                            app_name: "Files".into(),
                            app_icon: "rage-files".into(),
                            desktop_entry: "org.rageos.Files".into(),
                            summary: format!("{} Complete", kind.label()),
                            body: summary_body,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        changed
    }

    fn duplicate_selected(&mut self) {
        if self.in_trash {
            return;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let mut ops = Vec::with_capacity(items.len());
        let mut reserved = std::collections::HashSet::new();
        for item in &items {
            let mut dst = unique_dest_path(&self.current_dir, &item.name);
            while reserved.contains(&dst) {
                let next_name = dst
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| item.name.clone());
                dst = unique_dest_path(&self.current_dir, &format!("{next_name}_copy"));
            }
            reserved.insert(dst.clone());
            ops.push((item.path.clone(), dst));
        }
        self.start_file_op_job(FileOpKind::Duplicate, ops, self.current_dir.clone());
    }

    fn paste_clipboard(&mut self) {
        if self.in_trash {
            return;
        }
        let Some(op) = self.resolve_clipboard_for_paste() else {
            return;
        };
        let (srcs, is_cut) = match op {
            ClipboardOp::Copy(p) => (p, false),
            ClipboardOp::Cut(p) => (p, true),
        };
        if srcs.is_empty() {
            return;
        }
        let mut ops = Vec::new();
        let mut skipped_same_dir = 0usize;
        for src in srcs {
            let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_cut && src.parent() == Some(self.current_dir.as_path()) {
                skipped_same_dir += 1;
                continue;
            }
            let dst = unique_dest_path(&self.current_dir, name);
            ops.push((src, dst));
        }
        if ops.is_empty() {
            if skipped_same_dir > 0 {
                self.clipboard = None;
                clear_shared_file_clipboard();
                self.status = "Item is already in this folder".into();
            }
            return;
        }
        self.start_file_op_job(
            if is_cut { FileOpKind::Move } else { FileOpKind::Copy },
            ops,
            self.current_dir.clone(),
        );
    }

    fn commit_rename(&mut self) {
        let Some((old_path, new_name)) = self.renaming.clone() else {
            return;
        };
        let trimmed = new_name.trim().to_string();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains('/') {
            self.status = "Invalid name".into();
            return;
        }
        if let Some(parent) = old_path.parent() {
            let target = parent.join(&trimmed);
            if target == old_path {
                self.renaming = None;
                self.status = "Name unchanged".into();
                return;
            }
            if target.exists() || fs::symlink_metadata(&target).is_ok() {
                self.status = format!("Already exists: {trimmed}");
                return;
            }
            match fs::rename(&old_path, &target) {
                Ok(()) => {
                    self.renaming = None;
                    self.push_undo(UndoAction::Rename {
                        old_path,
                        new_path: target.clone(),
                    });
                    self.reload();
                    if let Some(idx) = self.entries.iter().position(|e| e.path == target) {
                        self.select_single(idx);
                    }
                    self.status = format!("Renamed to {trimmed}");
                }
                Err(e) => self.status = format!("Rename failed: {e}"),
            }
        }
    }

    fn trash_selected_item(&mut self) {
        if self.in_trash {
            return;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let mut trashed_paths = Vec::new();
        let mut last_name = String::new();
        for item in &items {
            match move_to_trash(&item.path) {
                Ok(entry) => {
                    trashed_paths.push(entry.file_path);
                    last_name = item.name.clone();
                }
                Err(e) => {
                    if !trashed_paths.is_empty() {
                        self.push_undo(UndoAction::Trash { trash_paths: trashed_paths });
                    }
                    self.reload();
                    self.status = format!("Move to Trash failed for {}: {e}", item.name);
                    return;
                }
            }
        }
        let count = trashed_paths.len();
        if !trashed_paths.is_empty() {
            self.push_undo(UndoAction::Trash { trash_paths: trashed_paths });
        }
        self.reload();
        self.status = if count == 1 {
            format!("Moved {last_name} to Trash")
        } else {
            format!("Moved {count} items to Trash")
        };
    }

    fn delete_selected_permanently(&mut self) {
        if self.in_trash {
            return;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let mut count = 0usize;
        let mut last_name = String::new();
        for item in &items {
            let meta = fs::symlink_metadata(&item.path);
            let res = match meta {
                Ok(m) if m.is_dir() && !m.file_type().is_symlink() => fs::remove_dir_all(&item.path),
                _ => fs::remove_file(&item.path),
            };
            match res {
                Ok(()) => {
                    count += 1;
                    last_name = item.name.clone();
                }
                Err(e) => {
                    self.reload();
                    self.status = format!("Delete failed for {}: {e}", item.name);
                    return;
                }
            }
        }
        self.reload();
        self.status = if count == 1 {
            format!("Permanently deleted {last_name}")
        } else {
            format!("Permanently deleted {count} items")
        };
    }

    fn restore_selected_trash_item(&mut self) {
        if !self.in_trash {
            return;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let mut restored = 0usize;
        let mut last_dest = PathBuf::new();
        for item in &items {
            let Some(entry) = self
                .trash_entries
                .iter()
                .find(|e| e.file_path == item.path)
                .cloned()
            else {
                self.status = format!("Trash metadata not found for {}", item.name);
                self.reload();
                return;
            };
            match restore_from_trash(&entry) {
                Ok(dest) => {
                    restored += 1;
                    last_dest = dest;
                }
                Err(e) => {
                    self.reload();
                    self.status = format!("Restore failed: {e}");
                    return;
                }
            }
        }
        self.reload();
        self.status = if restored == 1 {
            format!("Restored to {}", last_dest.display())
        } else {
            format!("Restored {restored} items")
        };
    }

    fn copy_selected_paths(&mut self) {
        let items = self.selected_items();
        let text = if items.is_empty() {
            self.current_dir.display().to_string()
        } else {
            items
                .iter()
                .map(|i| i.path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        clipboard_set(&text);
        self.status = if items.len() <= 1 {
            format!("Copied path: {text}")
        } else {
            format!("Copied {} paths to clipboard", items.len())
        };
    }

    fn properties_target_path(&self) -> PathBuf {
        self.selected_item()
            .map(|i| i.path.clone())
            .unwrap_or_else(|| self.current_dir.clone())
    }

    fn open_properties(&mut self) {
        let target = self.properties_target_path();
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rage-files"));
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| target.display().to_string());
        match Command::new(exe).arg("--properties").arg(&target).spawn() {
            Ok(_) => self.status = format!("Opened Properties for {name}"),
            Err(e) => self.status = format!("Properties launch failed: {e}"),
        }
    }

    fn commit_path_bar(&mut self) {
        let Some(raw) = self.path_bar.take() else {
            return;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let resolved = expand_user_path(trimmed);
        let canon = fs::canonicalize(&resolved).unwrap_or(resolved);
        if canon.is_dir() {
            self.navigate_dir(canon);
        } else if canon.is_file() {
            if let Some(parent) = canon.parent() {
                self.navigate_dir(parent.to_path_buf());
                if let Some(idx) = self.entries.iter().position(|e| e.path == canon) {
                    self.select_single(idx);
                    self.update_selection_status();
                    self.ensure_selected_visible();
                }
            }
        } else {
            self.status = format!("Path not found: {trimmed}");
        }
    }

    fn open_item(&mut self, item: FileItem) {
        if item.is_dir {
            self.navigate_dir(item.path);
        } else if is_archive_path(&item.path) {
            self.start_extract(item.path);
        } else if is_runnable_binary(&item.path) {
            match launch_executable(&item.path) {
                Ok(()) => self.status = format!("Launched {}", item.name),
                Err(err) => self.status = format!("Launch failed: {err}"),
            }
        } else {
            open_file_path(&item.path);
            self.status = format!("Opened {}", item.name);
        }
    }

    fn start_compress_selected(&mut self) {
        if self.in_trash || self.archive_job.is_some() {
            return;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let dest_dir = self.current_dir.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let label_name = if items.len() == 1 {
            items[0].name.clone()
        } else {
            format!("{} items", items.len())
        };
        let paths: Vec<PathBuf> = items.into_iter().map(|i| i.path).collect();
        self.status = format!("Compressing {label_name}...");
        self.archive_job = Some(ArchiveJob {
            op_label: "Compressing",
            cancel,
            rx,
            progress: 0.0,
            pct: 0,
            current_entry: label_name,
            target_dir: dest_dir.clone(),
        });
        std::thread::spawn(move || {
            let res = compress_to_zip(&paths, &dest_dir, &cancel_bg, |p| {
                let _ = tx.send(ArchiveEvent::Progress(p));
            });
            let _ = tx.send(ArchiveEvent::Finished(res));
        });
    }

    fn start_extract(&mut self, archive_path: PathBuf) {
        if self.in_trash || self.archive_job.is_some() || !is_archive_path(&archive_path) {
            return;
        }
        let target_dir = archive_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.current_dir.clone());
        let entry_name = archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Archive".into());
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.status = format!("Extracting {entry_name}...");
        self.archive_job = Some(ArchiveJob {
            op_label: "Extracting",
            cancel,
            rx,
            progress: 0.0,
            pct: 0,
            current_entry: entry_name,
            target_dir,
        });
        std::thread::spawn(move || {
            let res = extract_archive(&archive_path, &cancel_bg, |p| {
                let _ = tx.send(ArchiveEvent::Progress(p));
            });
            let _ = tx.send(ArchiveEvent::Finished(res));
        });
    }

    fn cancel_archive_job(&mut self) {
        if let Some(job) = &self.archive_job {
            job.cancel.store(true, Ordering::Relaxed);
            self.status = format!("Canceling {}...", job.op_label.to_ascii_lowercase());
        }
    }

    fn poll_archive_job(&mut self) -> bool {
        let mut changed = false;
        let mut finished: Option<(&'static str, PathBuf, Result<PathBuf, ArchiveError>)> = None;
        if let Some(job) = &mut self.archive_job {
            while let Ok(ev) = job.rx.try_recv() {
                changed = true;
                match ev {
                    ArchiveEvent::Progress(p) => {
                        let ratio = if p.total_bytes > 0 {
                            (p.processed_bytes as f32 / p.total_bytes as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        job.progress = ratio;
                        job.pct = (ratio * 100.0).round() as u8;
                        if !p.current_entry.is_empty() {
                            job.current_entry = p.current_entry;
                        }
                        self.status = if job.current_entry.is_empty() {
                            format!("{}... {}%", job.op_label, job.pct)
                        } else {
                            format!("{}... {}% ({})", job.op_label, job.pct, job.current_entry)
                        };
                    }
                    ArchiveEvent::Finished(res) => {
                        finished = Some((job.op_label, job.target_dir.clone(), res));
                        break;
                    }
                }
            }
        }
        if let Some((op_label, target_dir, res)) = finished {
            changed = true;
            self.archive_job = None;
            match res {
                Ok(out_path) => {
                    if !self.in_trash && self.current_dir == target_dir {
                        self.reload();
                        if let Some(idx) = self.entries.iter().position(|e| e.path == out_path) {
                            self.select_single(idx);
                        }
                    }
                    let name = out_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| out_path.display().to_string());
                    let verb = if op_label == "Compressing" {
                        "Compressed to"
                    } else {
                        "Extracted to"
                    };
                    self.status = format!("{verb} {name}");
                    if !cfg!(test) {
                        rage_sys::dbus_clients::send_desktop_notification(
                            rage_sys::dbus_clients::DesktopNotification {
                                app_name: "Files".into(),
                                app_icon: "rage-files".into(),
                                desktop_entry: "org.rageos.Files".into(),
                                summary: format!("{op_label} Complete"),
                                body: format!("{verb} {name}"),
                                ..Default::default()
                            },
                        );
                    }
                }
                Err(ArchiveError::Canceled) => {
                    self.status = format!("{op_label} canceled");
                }
                Err(err) => {
                    self.status = format!("{op_label} failed: {err}");
                    if !cfg!(test) {
                        rage_sys::dbus_clients::send_desktop_notification(
                            rage_sys::dbus_clients::DesktopNotification {
                                app_name: "Files".into(),
                                app_icon: "rage-files".into(),
                                desktop_entry: "org.rageos.Files".into(),
                                summary: format!("{op_label} Failed"),
                                body: err.to_string(),
                                urgency: 2,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
        }
        changed
    }

    fn navigate_dir(&mut self, dir: PathBuf) {
        self.in_trash = false;
        self.renaming = None;
        self.path_bar = None;
        self.context_menu = None;
        self.drag_select = None;
        self.confirm_delete_permanent = false;
        self.current_dir = dir.clone();
        if self.history_pos + 1 < self.history.len() {
            self.history.truncate(self.history_pos + 1);
        }
        self.history.push(dir);
        self.history_pos = self.history.len() - 1;
        self.sync_sidebar_idx();
        self.reload();
    }

    fn reload_entries(&mut self) {
        self.last_dir_poll = Instant::now();
        if self.in_trash {
            let trash = list_trash().unwrap_or_default();
            self.entries = trash
                .iter()
                .map(|t| {
                    let meta = fs::symlink_metadata(&t.file_path).ok();
                    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                    let modified_secs = metadata_modified_secs(meta.as_ref());
                    let size_bytes = if is_dir {
                        0
                    } else {
                        meta.map(|m| m.len()).unwrap_or(0)
                    };
                    FileItem {
                        name: t.name.clone(),
                        path: t.file_path.clone(),
                        is_dir,
                        size_bytes,
                        modified_secs,
                    }
                })
                .collect();
            self.trash_entries = trash;
            sort_file_items(&mut self.entries, self.sort_field, self.sort_asc);
            self.dir_fingerprint = None;
            self.status = format!("Trash — {} items", self.entries.len());
        } else {
            self.trash_entries.clear();
            self.entries =
                read_directory_sorted_opts(&self.current_dir, &self.search, self.show_hidden);
            sort_file_items(&mut self.entries, self.sort_field, self.sort_asc);
            self.dir_fingerprint = dir_fingerprint(&self.current_dir);
            self.status = format!(
                "{} — {} items",
                self.current_dir.display(),
                self.entries.len()
            );
        }
    }

    fn reload(&mut self) {
        self.clear_selection();
        self.context_menu = None;
        self.scroll_row = 0;
        self.scroll_accum = 0.0;
        self.reload_entries();
    }

    fn reload_preserving_selection(&mut self) {
        let prev_paths: Vec<PathBuf> = self.selected_items().into_iter().map(|i| i.path).collect();
        let prev_anchor = self.selected_item().map(|i| i.path.clone());
        let prev_scroll = self.scroll_row;
        self.reload_entries();
        self.selected_indices.clear();
        for p in &prev_paths {
            if let Some(idx) = self.entries.iter().position(|e| &e.path == p) {
                self.selected_indices.insert(idx);
            }
        }
        self.selected_idx = prev_anchor
            .and_then(|p| self.entries.iter().position(|e| e.path == p))
            .or_else(|| self.selected_indices.iter().next().copied());
        let max_s = self.current_max_scroll(self.last_view_size.0, self.last_view_size.1);
        self.scroll_row = prev_scroll.min(max_s);
        if !prev_paths.is_empty() {
            self.update_selection_status();
        }
    }

    fn breadcrumb_segments(&self) -> Vec<(String, PathBuf)> {
        if self.in_trash {
            return vec![("Trash".into(), ViewPlace::Trash.resolve_path())];
        }
        let home = ViewPlace::Home.resolve_path();
        if let Ok(rel) = self.current_dir.strip_prefix(&home) {
            let mut segs = vec![("Home".into(), home.clone())];
            let mut cur = home;
            for comp in rel.components() {
                if let std::path::Component::Normal(os) = comp {
                    cur = cur.join(os);
                    segs.push((os.to_string_lossy().into_owned(), cur.clone()));
                }
            }
            return segs;
        }
        let mut segs = vec![("/".into(), PathBuf::from("/"))];
        let mut cur = PathBuf::from("/");
        for comp in self.current_dir.components() {
            if let std::path::Component::Normal(os) = comp {
                cur = cur.join(os);
                segs.push((os.to_string_lossy().into_owned(), cur.clone()));
            }
        }
        segs
    }

    fn tab_bar_height(&self) -> f32 {
        if self.tabs.len() > 1 { 34.0 } else { 0.0 }
    }

    fn content_layout(&self, width: f32, height: f32) -> (f32, f32, f32, f32, f32) {
        let sidebar_w = 220.0;
        let top = self.theme.geometry.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (width - content_x - 16.0).max(240.0);
        let grid_y = top + 40.0 + self.tab_bar_height();
        let grid_h = (height - grid_y - 32.0).max(120.0);
        (sidebar_w, content_x, content_w, grid_y, grid_h)
    }

    fn save_active_tab(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active_tab) {
            t.current_dir = self.current_dir.clone();
            t.history = self.history.clone();
            t.history_pos = self.history_pos;
            t.in_trash = self.in_trash;
            t.search = self.search.clone();
            t.scroll_row = self.scroll_row;
            t.scroll_accum = self.scroll_accum;
        }
    }

    fn switch_to_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active_tab {
            return;
        }
        self.save_active_tab();
        self.active_tab = idx;
        let t = self.tabs[idx].clone();
        self.current_dir = t.current_dir;
        self.history = t.history;
        self.history_pos = t.history_pos;
        self.in_trash = t.in_trash;
        self.search = t.search;
        self.renaming = None;
        self.path_bar = None;
        self.context_menu = None;
        self.sidebar_context_menu = None;
        self.drag_select = None;
        self.item_drag = None;
        self.quick_preview = None;
        self.sync_sidebar_idx();
        self.clear_selection();
        self.reload_entries();
        self.scroll_row = t.scroll_row;
        self.scroll_accum = t.scroll_accum;
    }

    fn open_new_tab(&mut self, dir: PathBuf) {
        self.save_active_tab();
        let target = if dir.is_dir() {
            dir
        } else {
            ViewPlace::Home.resolve_path()
        };
        self.tabs.push(TabState {
            current_dir: target.clone(),
            history: vec![target],
            history_pos: 0,
            in_trash: false,
            search: String::new(),
            scroll_row: 0,
            scroll_accum: 0.0,
        });
        let new_idx = self.tabs.len() - 1;
        self.switch_to_tab(new_idx);
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return;
        }
        if idx == self.active_tab {
            let next = if idx + 1 < self.tabs.len() { idx + 1 } else { idx - 1 };
            self.switch_to_tab(next);
            let adj_remove = idx;
            if adj_remove < self.tabs.len() {
                self.tabs.remove(adj_remove);
                if self.active_tab > adj_remove {
                    self.active_tab -= 1;
                }
            }
        } else {
            self.tabs.remove(idx);
            if self.active_tab > idx {
                self.active_tab -= 1;
            }
        }
    }

    fn toggle_or_update_quick_preview(&mut self, toggle: bool) {
        if toggle && self.quick_preview.is_some() {
            self.quick_preview = None;
            return;
        }
        let Some(item) = self.selected_item().cloned() else {
            if !toggle {
                self.quick_preview = None;
            }
            return;
        };
        let sz = if item.is_dir {
            let cnt = fs::read_dir(&item.path).map(|rd| rd.count()).unwrap_or(0);
            format!("{cnt} items")
        } else {
            format_size(item.size_bytes)
        };
        let mod_lbl = format_modified(item.modified_secs);
        self.quick_preview = Some(QuickPreviewState::load(
            &item.path,
            item_kind_label(&item),
            &sz,
            &mod_lbl,
            icon_for_file(&item),
        ));
    }

    fn begin_item_drag_at(&mut self, idx: usize, sx: f32, sy: f32) {
        if self.in_trash || self.ctrl_down || self.shift_down {
            return;
        }
        let paths: Vec<PathBuf> = if self.is_selected(idx) && self.selected_count() > 1 {
            self.selected_items().into_iter().map(|i| i.path).collect()
        } else if let Some(item) = self.entries.get(idx) {
            vec![item.path.clone()]
        } else {
            Vec::new()
        };
        if !paths.is_empty() {
            self.item_drag = Some(ItemDrag {
                paths,
                start_x: sx,
                start_y: sy,
                cur_x: sx,
                cur_y: sy,
                active: false,
                drop_target: None,
            });
        }
    }

    fn resolve_drop_target(
        &self,
        px: f32,
        py: f32,
        drag_paths: &[PathBuf],
        width: f32,
        height: f32,
    ) -> Option<DropTarget> {
        let (sidebar_w, _, _, _, _) = self.content_layout(width, height);
        let top = self.theme.geometry.titlebar_height + 6.0;
        if px < sidebar_w && py >= top {
            let sb_rect = Rect::new(0.0, top, sidebar_w, (height - top - 8.0).max(180.0));
            let sb_items = self.sidebar_widget_items();
            if let Some(sb_idx) = split_sidebar_hit_index(sb_rect, &sb_items, px, py) {
                let target_rect = Rect::new(
                    10.0,
                    top + 6.0 + sb_idx as f32 * 34.0,
                    sidebar_w - 20.0,
                    34.0,
                );
                if let Some(entry) = self.build_sidebar_entries().get(sb_idx) {
                    return match entry {
                        SidebarEntry::Place(ViewPlace::Trash) => Some(DropTarget::Trash {
                            rect: sb_rect,
                        }),
                        SidebarEntry::Place(p) => {
                            let dir = p.resolve_path();
                            (!drag_paths.contains(&dir)).then(|| DropTarget::Folder {
                                dir,
                                rect: target_rect,
                                label: p.label().into(),
                            })
                        }
                        SidebarEntry::Bookmark(dir) => (!drag_paths.contains(dir)).then(|| {
                            let lbl = dir
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("Folder")
                                .to_string();
                            DropTarget::Folder {
                                dir: dir.clone(),
                                rect: target_rect,
                                label: lbl,
                            }
                        }),
                        SidebarEntry::Root => Some(DropTarget::Folder {
                            dir: PathBuf::from("/"),
                            rect: target_rect,
                            label: "Root (/)".into(),
                        }),
                        SidebarEntry::Volume(v) => (!drag_paths.contains(&v.mount)).then(|| {
                            DropTarget::Folder {
                                dir: v.mount.clone(),
                                rect: target_rect,
                                label: v.label.clone(),
                            }
                        }),
                        SidebarEntry::Header(_) => None,
                    };
                }
            }
            return None;
        }

        if let Some(hit) = self.hit_item_at(px, py, width, height) {
            if let Some(item) = self.entries.get(hit) {
                if item.is_dir && !drag_paths.contains(&item.path) {
                    if let Some(r) = self.item_rect_at(hit, width, height) {
                        return Some(DropTarget::Folder {
                            dir: item.path.clone(),
                            rect: r,
                            label: item.name.clone(),
                        });
                    }
                }
            }
        }
        None
    }

    fn execute_item_drop(&mut self, paths: Vec<PathBuf>, target: DropTarget) {
        match target {
            DropTarget::Trash { .. } => {
                let mut trashed = Vec::new();
                for p in &paths {
                    if let Ok(entry) = move_to_trash(p) {
                        trashed.push(entry.file_path);
                    }
                }
                let n = trashed.len();
                if !trashed.is_empty() {
                    self.push_undo(UndoAction::Trash { trash_paths: trashed });
                }
                self.reload();
                self.status = format!("Moved {n} item(s) to Trash");
            }
            DropTarget::Folder { dir, label, .. } => {
                let is_copy = self.ctrl_down;
                let mut ops = Vec::new();
                for src in paths {
                    if !is_copy && src.parent() == Some(dir.as_path()) {
                        continue;
                    }
                    if src == dir {
                        continue;
                    }
                    if let Some(name) = src.file_name().and_then(|n| n.to_str()) {
                        let dst = unique_dest_path(&dir, name);
                        ops.push((src, dst));
                    }
                }
                if ops.is_empty() {
                    self.status = format!("Already in {label}");
                    return;
                }
                self.start_file_op_job(
                    if is_copy {
                        FileOpKind::Copy
                    } else {
                        FileOpKind::Move
                    },
                    ops,
                    self.current_dir.clone(),
                );
            }
        }
    }

    fn grid_metrics(content_w: f32, grid_h: f32) -> (usize, f32, f32, usize) {
        let cols = ((content_w - 10.0) / 112.0).floor().clamp(3.0, 7.0) as usize;
        let cell_h = 88.0;
        let gap = 10.0;
        let visible_rows = ((grid_h + gap) / (cell_h + gap)).floor().max(1.0) as usize;
        (cols, cell_h, gap, visible_rows)
    }

    fn current_max_scroll(&self, width: f32, height: f32) -> usize {
        let (_, _, content_w, _, grid_h) = self.content_layout(width, height);
        if !self.list_mode {
            let (cols, _, _, visible_rows) = Self::grid_metrics(content_w, grid_h);
            self.entries.len().div_ceil(cols).saturating_sub(visible_rows)
        } else {
            let visible_rows = ((grid_h - 32.0) / 28.0).floor().max(1.0) as usize;
            self.entries.len().saturating_sub(visible_rows)
        }
    }

    fn hit_item_at(&self, px: f32, py: f32, width: f32, height: f32) -> Option<usize> {
        let (_, content_x, content_w, grid_y, grid_h) = self.content_layout(width, height);

        if !self.list_mode {
            let area_w = content_w - 12.0;
            if px < content_x || px > content_x + area_w || py < grid_y || py > grid_y + grid_h {
                return None;
            }
            let (cols, cell_h, gap, visible_rows) = Self::grid_metrics(content_w, grid_h);
            let cell_w = ((area_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(1.0);
            let rel_x = px - content_x;
            let rel_y = py - grid_y;
            let col = (rel_x / (cell_w + gap)).floor() as usize;
            let row = (rel_y / (cell_h + gap)).floor() as usize;
            if col >= cols || row >= visible_rows {
                return None;
            }
            let tx = col as f32 * (cell_w + gap);
            let ty = row as f32 * (cell_h + gap);
            if rel_x > tx + cell_w || rel_y > ty + cell_h {
                return None;
            }
            let idx = (self.scroll_row + row) * cols + col;
            (idx < self.entries.len()).then_some(idx)
        } else {
            let list_w = content_w - 10.0;
            let visible_rows = ((grid_h - 32.0) / 28.0).floor().max(1.0) as usize;
            if px < content_x || px > content_x + list_w || py < grid_y + 30.0 || py > grid_y + grid_h {
                return None;
            }
            let row_idx = ((py - grid_y - 30.0) / 28.0).floor() as usize;
            if row_idx >= visible_rows {
                return None;
            }
            let idx = self.scroll_row + row_idx;
            (idx < self.entries.len()).then_some(idx)
        }
    }

    fn item_rect_at(&self, idx: usize, width: f32, height: f32) -> Option<Rect> {
        if idx >= self.entries.len() {
            return None;
        }
        let (_, content_x, content_w, grid_y, grid_h) = self.content_layout(width, height);
        if !self.list_mode {
            let area_w = content_w - 12.0;
            let (cols, cell_h, gap, visible_rows) = Self::grid_metrics(content_w, grid_h);
            let start_idx = self.scroll_row * cols;
            if idx < start_idx {
                return None;
            }
            let rel = idx - start_idx;
            let row = rel / cols;
            let col = rel % cols;
            if row >= visible_rows {
                return None;
            }
            let cell_w = ((area_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(1.0);
            Some(Rect::new(
                content_x + col as f32 * (cell_w + gap),
                grid_y + row as f32 * (cell_h + gap),
                cell_w,
                cell_h,
            ))
        } else {
            let row_h = 28.0;
            let visible_rows = ((grid_h - 32.0) / row_h).floor().max(1.0) as usize;
            if idx < self.scroll_row {
                return None;
            }
            let row_idx = idx - self.scroll_row;
            if row_idx >= visible_rows {
                return None;
            }
            let list_w = content_w - 10.0;
            Some(Rect::new(
                content_x + 6.0,
                grid_y + 30.0 + row_idx as f32 * row_h,
                list_w - 12.0,
                row_h - 2.0,
            ))
        }
    }

    fn apply_marquee_selection(&mut self, marquee: Rect, width: f32, height: f32, additive: bool) {
        let mut next = if additive {
            self.drag_base_selection.clone()
        } else {
            BTreeSet::new()
        };
        let mut last_hit = None;
        for idx in 0..self.entries.len() {
            if let Some(ir) = self.item_rect_at(idx, width, height) {
                if rects_intersect(marquee, ir) {
                    next.insert(idx);
                    last_hit = Some(idx);
                }
            }
        }
        self.selected_indices = next;
        self.selected_idx = last_hit.or_else(|| self.selected_indices.iter().next().copied());
        self.update_selection_status();
    }

    fn sidebar_ctx_items(entry: &SidebarEntry) -> Vec<(String, bool)> {
        match entry {
            SidebarEntry::Bookmark(_) => vec![
                ("Open".into(), false),
                ("Copy Path".into(), false),
                ("---".into(), false),
                ("Remove from Sidebar".into(), true),
            ],
            SidebarEntry::Volume(vol) => vec![
                ("Open".into(), false),
                ("Copy Mount Path".into(), false),
                ("---".into(), false),
                (
                    if vol.removable {
                        "Eject"
                    } else {
                        "Unmount"
                    }
                    .into(),
                    true,
                ),
            ],
            _ => Vec::new(),
        }
    }

    fn context_menu_items(&self) -> Vec<(String, bool)> {
        let count = self.selected_count();
        let has_clip = self.has_paste_clipboard();
        let paste_entry = if has_clip {
            ("Paste".into(), false)
        } else {
            ctx_menu_disabled("Paste")
        };
        let undo_entry = match self.undo_stack.last() {
            Some(act) => (format!("Undo {}", act.label()), false),
            None => ctx_menu_disabled("Undo"),
        };
        if self.in_trash {
            if count > 0 {
                vec![
                    ("Restore".into(), false),
                    ("---".into(), false),
                    ("Empty Trash".into(), true),
                ]
            } else {
                vec![("Empty Trash".into(), true)]
            }
        } else if let Some(item) = self.selected_item() {
            let is_archive = count == 1 && !item.is_dir && is_archive_path(&item.path);
            let is_binary = count == 1 && !item.is_dir && is_runnable_binary(&item.path);
            let is_script = count == 1 && !item.is_dir && is_shebang_script(&item.path);
            let is_dir_single = count == 1 && item.is_dir;
            let mut items = Vec::new();
            if is_binary || is_script {
                items.push(("Run".into(), false));
                if !has_exec_bit(&item.path) {
                    items.push(("Make Executable".into(), false));
                }
            }
            if count == 1 {
                items.push(("Open".into(), false));
                if item.is_dir {
                    items.push(("Open in New Tab".into(), false));
                }
                if is_archive {
                    items.push(("Extract Here".into(), false));
                }
                if !item.is_dir && rage_theme::is_supported_wallpaper_path(&item.path) {
                    items.push(("Set as Wallpaper".into(), false));
                }
            }
            items.push(("Open in Terminal".into(), false));
            if is_dir_single {
                items.push((
                    if self.bookmarks.contains(&item.path) {
                        "Unpin from Sidebar".into()
                    } else {
                        "Pin to Sidebar".into()
                    },
                    false,
                ));
            }
            items.push(("---".into(), false));
            items.push(("Copy".into(), false));
            items.push(("Cut".into(), false));
            items.push(paste_entry);
            items.push(("Duplicate".into(), false));
            items.push(undo_entry);
            items.push(if count == 1 {
                ("Rename".into(), false)
            } else {
                ctx_menu_disabled("Rename")
            });
            items.push(("Copy Path".into(), false));
            items.push(("Compress to ZIP".into(), false));
            items.push(("Properties".into(), false));
            items.push(("---".into(), false));
            items.push(("Move to Trash".into(), true));
            items.push(("Delete Permanently...".into(), true));
            items
        } else {
            let pinned_cur = self.bookmarks.contains(&self.current_dir);
            vec![
                ("New Folder".into(), false),
                ("New File".into(), false),
                paste_entry,
                undo_entry,
                ("---".into(), false),
                (
                    if pinned_cur {
                        "Unpin from Sidebar".into()
                    } else {
                        "Pin Current Folder".into()
                    },
                    false,
                ),
                ("Refresh".into(), false),
                ("Open in Terminal".into(), false),
                (
                    if self.show_hidden {
                        "Hide Dotfiles".into()
                    } else {
                        "Show Hidden Files".into()
                    },
                    false,
                ),
                ("Properties".into(), false),
            ]
        }
    }
}

impl RageApp for FilesApp {
    fn title(&self) -> &str {
        ""
    }

    fn app_id(&self) -> &str {
        "org.rageos.Files"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn on_modifiers_changed(&mut self, ctrl: bool, shift: bool) {
        self.ctrl_down = ctrl;
        self.shift_down = shift;
    }

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(220.0)
    }

    fn hover_motion_needs_redraw(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        if !self.list_mode {
            self.last_hover_list_row = None;
            return false;
        }
        let (_, content_x, content_w, grid_y, grid_h) = self.content_layout(w, h);
        let row_w = (content_w - 10.0) - 12.0;
        let row_h = 28.0_f32;
        let visible_rows = ((grid_h - 32.0) / row_h).floor().max(1.0) as usize;
        let new_row = self
            .entries
            .iter()
            .enumerate()
            .skip(self.scroll_row)
            .take(visible_rows)
            .find_map(|(i, _)| {
                let row_idx = i - self.scroll_row;
                let ry = grid_y + 30.0 + row_idx as f32 * row_h;
                let row_r = Rect::new(content_x + 6.0, ry, row_w, row_h - 2.0);
                row_r.contains(px, py).then_some(i)
            });
        let changed = new_row != self.last_hover_list_row;
        self.last_hover_list_row = new_row;
        changed
    }

    fn custom_animating(&self) -> bool {
        self.archive_job.is_some() || self.file_op_job.is_some()
    }

    fn has_pending_background(&self) -> bool {
        self.archive_job.is_some()
            || self.file_op_job.is_some()
            || self.thumbs.has_pending()
            || !self.in_trash
    }

    fn poll_background(&mut self) -> bool {
        let mut dirty = self.poll_archive_job() | self.poll_file_op_job() | self.thumbs.poll();
        if self.last_volume_poll.elapsed() >= Duration::from_millis(3000) {
            self.last_volume_poll = Instant::now();
            let vols = scan_mounted_volumes();
            if vols != self.volumes {
                self.volumes = vols;
                self.sync_sidebar_idx();
                dirty = true;
            }
        }
        if !self.in_trash
            && self.renaming.is_none()
            && self.path_bar.is_none()
            && self.drag_select.is_none()
            && self.last_dir_poll.elapsed() >= Duration::from_millis(1000)
        {
            self.last_dir_poll = Instant::now();
            let fp = dir_fingerprint(&self.current_dir);
            if fp != self.dir_fingerprint {
                self.reload_preserving_selection();
                dirty = true;
            }
        }
        dirty
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.pending_focus_input.take()
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.poll_archive_job();
        self.poll_file_op_job();
        self.last_view_size = (ctx.width, ctx.height);
        let sidebar_w = 220.0;
        let top = ctx.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (ctx.width - content_x - 16.0).max(240.0);

        let wide = content_w >= 480.0;
        let sort_arrow = if self.sort_asc { "↑" } else { "↓" };
        let sort_lbl = format!("{} {sort_arrow}", self.sort_field.label());
        let sel_count = self.selected_count();
        let mut toolbar_specs: Vec<(String, String, f32, bool)> = Vec::new();
        if self.in_trash {
            if sel_count > 0 {
                toolbar_specs.push((
                    "restore_trash".into(),
                    if wide { "Restore" } else { "Rest" }.into(),
                    if wide { 70.0 } else { 52.0 },
                    false,
                ));
            }
            toolbar_specs.push((
                "empty_trash".into(),
                "Empty".into(),
                if wide { 70.0 } else { 54.0 },
                true,
            ));
        } else {
            toolbar_specs.push((
                "new_folder".into(),
                if wide { "+ Folder" } else { "+" }.into(),
                if wide { 76.0 } else { 36.0 },
                false,
            ));
            toolbar_specs.push((
                "refresh".into(),
                if wide { "Refresh" } else { "Ref" }.into(),
                if wide { 66.0 } else { 42.0 },
                false,
            ));
            if self.archive_job.is_some() {
                toolbar_specs.push((
                    "cancel_archive".into(),
                    if wide { "Cancel" } else { "Stop" }.into(),
                    if wide { 62.0 } else { 44.0 },
                    true,
                ));
            } else if self.file_op_job.is_some() {
                toolbar_specs.push((
                    "cancel_file_op".into(),
                    if wide { "Cancel" } else { "Stop" }.into(),
                    if wide { 62.0 } else { 44.0 },
                    true,
                ));
            } else if sel_count == 1 {
                if let Some(item) = self.selected_item() {
                    if !item.is_dir && is_runnable_binary(&item.path) {
                        toolbar_specs.push((
                            "run_selected".into(),
                            "Run".into(),
                            if wide { 48.0 } else { 36.0 },
                            true,
                        ));
                    } else if !item.is_dir && is_archive_path(&item.path) {
                        toolbar_specs.push((
                            "extract_selected".into(),
                            if wide { "Unzip" } else { "Ext" }.into(),
                            if wide { 56.0 } else { 38.0 },
                            true,
                        ));
                    }
                }
            }
            toolbar_specs.push(("sort_cycle".into(), sort_lbl, if wide { 76.0 } else { 58.0 }, false));
            if sel_count > 0 {
                toolbar_specs.push((
                    "trash_selected".into(),
                    if wide { "Trash" } else { "Tr" }.into(),
                    if wide { 58.0 } else { 36.0 },
                    false,
                ));
            }
        }
        let gap_tb = 6.0;
        let btns_total_w: f32 = toolbar_specs.iter().map(|(_, _, w, _)| *w).sum::<f32>()
            + gap_tb * toolbar_specs.len() as f32;
        let search_w = (content_w - btns_total_w).max(90.0);

        let seg_x = (ctx.width - ctx.titlebar_right_inset - 114.0).max(sidebar_w + 76.0);
        let mut widgets = vec![
            Widget::NavigationButtons {
                rect: Rect::new(sidebar_w + 12.0, 6.0, 56.0, 28.0),
                id: "nav".into(),
                can_back: !self.in_trash && self.history_pos > 0,
                can_forward: !self.in_trash && self.history_pos + 1 < self.history.len(),
            },
            Widget::SegmentedControl {
                rect: Rect::new(seg_x, 6.0, 114.0, 28.0),
                id: "view_mode".into(),
                items: vec!["Grid".into(), "List".into()],
                selected: usize::from(self.list_mode),
            },
            Widget::SplitSidebar {
                rect: Rect::new(0.0, top, sidebar_w, (ctx.height - top - 8.0).max(180.0)),
                id: "places".into(),
                items: self.sidebar_widget_items(),
                selected: self.sidebar_idx,
            },
            Widget::TextInput {
                rect: Rect::new(content_x, top, search_w, 30.0),
                id: if self.renaming.is_some() {
                    "rename_input"
                } else if self.path_bar.is_some() {
                    "path_input"
                } else {
                    "search"
                }
                .into(),
                text: self
                    .renaming
                    .as_ref()
                    .map(|(_, s)| s.clone())
                    .or_else(|| self.path_bar.clone())
                    .unwrap_or_else(|| self.search.clone()),
                placeholder: if self.renaming.is_some() {
                    "New name (Enter to apply)..."
                } else if self.path_bar.is_some() {
                    "Enter path (Enter to open, Esc to cancel)..."
                } else {
                    "Search files... (Ctrl+L for path)"
                }
                .into(),
            },
        ];

        // Clickable breadcrumbs in TitleBar between Nav and SegmentedControl
        let segs = self.breadcrumb_segments();
        let avail_crumb_w = (seg_x - 8.0 - (sidebar_w + 76.0)).max(0.0);
        let mut chosen = Vec::new();
        let mut used_w = 0.0_f32;
        for (i, (lbl, _)) in segs.iter().enumerate().rev() {
            let text_w = self.measure_fonts.measure_width(lbl, 12.5).ceil();
            let bw = (text_w + 24.0).clamp(38.0, avail_crumb_w.max(38.0));
            let sep_w = if chosen.is_empty() { 0.0 } else { 12.0 };
            if !chosen.is_empty() && used_w + bw + sep_w > avail_crumb_w {
                break;
            }
            used_w += bw + sep_w;
            chosen.push((i, lbl.clone(), bw));
        }
        chosen.reverse();
        let mut cx_crumb = sidebar_w + 76.0;
        for (pos, (seg_idx, lbl, bw)) in chosen.into_iter().enumerate() {
            if pos > 0 {
                widgets.push(Widget::Label {
                    rect: Rect::new(cx_crumb + 2.0, 10.0, 8.0, 20.0),
                    text: "›".into(),
                    size: 13.0,
                    secondary: true,
                });
                cx_crumb += 12.0;
            }
            widgets.push(Widget::Button {
                rect: Rect::new(cx_crumb, 7.0, bw, 26.0),
                id: format!("crumb_{seg_idx}"),
                label: lbl,
                primary: false,
            });
            cx_crumb += bw;
        }

        let accent = self.theme.palette().accent;
        let mut bx = content_x + search_w + gap_tb;
        for (id, label, bw, primary) in toolbar_specs {
            let destructive = id == "empty_trash" || id == "cancel_archive" || id == "cancel_file_op";
            let tint = if primary && !destructive { Some(accent) } else { None };
            widgets.push(Widget::GlassButton {
                rect: Rect::new(bx, top, bw, 30.0),
                id,
                label,
                tint,
                icon: None,
                destructive,
                loading: false,
            });
            bx += bw + gap_tb;
        }

        let grid_y = top + 40.0 + self.tab_bar_height();
        let grid_h = (ctx.height - grid_y - 32.0).max(120.0);

        if self.tabs.len() > 1 {
            let tab_y = top + 36.0;
            let count = self.tabs.len();
            let plus_w = 28.0;
            let gap_t = 6.0;
            let avail = (content_w - plus_w - gap_t * count as f32).max(120.0);
            let tw = (avail / count as f32).clamp(90.0, 178.0);
            for i in 0..count {
                let tx = content_x + i as f32 * (tw + gap_t);
                let lbl = if self.tabs[i].in_trash {
                    "Trash".into()
                } else {
                    self.tabs[i]
                        .current_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("/")
                        .to_string()
                };
                widgets.push(Widget::Button {
                    rect: Rect::new(tx, tab_y, (tw - 22.0).max(60.0), 26.0),
                    id: format!("tab_{i}"),
                    label: lbl,
                    primary: i == self.active_tab,
                });
                widgets.push(Widget::Button {
                    rect: Rect::new(tx + tw - 20.0, tab_y + 2.0, 20.0, 22.0),
                    id: format!("tab_close_{i}"),
                    label: "×".into(),
                    primary: false,
                });
            }
            let plus_x = content_x + count as f32 * (tw + gap_t);
            if plus_x + plus_w <= content_x + content_w {
                widgets.push(Widget::Button {
                    rect: Rect::new(plus_x, tab_y, plus_w, 26.0),
                    id: "tab_new".into(),
                    label: "+".into(),
                    primary: false,
                });
            }
        }

        if !self.list_mode {
            let (cols, cell_h, gap, visible_rows) = Self::grid_metrics(content_w, grid_h);
            let total_rows = self.entries.len().div_ceil(cols);
            let max_scroll = total_rows.saturating_sub(visible_rows);
            if self.scroll_row > max_scroll {
                self.scroll_row = max_scroll;
            }
            let start_idx = self.scroll_row * cols;
            let visible_count = visible_rows * cols;

            let grid_children: Vec<Widget> = self
                .entries
                .iter()
                .enumerate()
                .skip(start_idx)
                .take(visible_count)
                .map(|(i, item)| Widget::IconTile {
                    rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                    id: format!("item_{i}"),
                    label: item.name.clone(),
                    icon: icon_for_file(item),
                    selected: self.is_selected(i),
                })
                .collect();

            let scroll_ratio = if max_scroll == 0 {
                0.0
            } else {
                self.scroll_row as f32 / max_scroll as f32
            };
            let visible_frac = if total_rows == 0 {
                1.0
            } else {
                (visible_rows as f32 / total_rows as f32).min(1.0)
            };

            widgets.push(Widget::Grid {
                rect: Rect::new(content_x, grid_y, content_w - 12.0, grid_h),
                columns: cols,
                gap,
                cell_height: cell_h,
                children: grid_children,
            });
            widgets.push(Widget::ScrollBar {
                rect: Rect::new(ctx.width - 10.0, grid_y, 4.0, grid_h),
                ratio: scroll_ratio,
                visible_fraction: visible_frac,
            });
        } else {
            let row_h = 28.0;
            let visible_rows = ((grid_h - 32.0) / row_h).floor().max(1.0) as usize;
            let max_scroll = self.entries.len().saturating_sub(visible_rows);
            if self.scroll_row > max_scroll {
                self.scroll_row = max_scroll;
            }
            widgets.push(Widget::Card {
                rect: Rect::new(content_x, grid_y, content_w - 10.0, grid_h),
                children: vec![],
            });
            let scroll_ratio = if max_scroll == 0 {
                0.0
            } else {
                self.scroll_row as f32 / max_scroll as f32
            };
            let visible_frac = if self.entries.is_empty() {
                1.0
            } else {
                (visible_rows as f32 / self.entries.len() as f32).min(1.0)
            };
            widgets.push(Widget::ScrollBar {
                rect: Rect::new(ctx.width - 10.0, grid_y + 28.0, 4.0, (grid_h - 32.0).max(20.0)),
                ratio: scroll_ratio,
                visible_fraction: visible_frac,
            });
        }

        let has_job = self.archive_job.is_some() || self.file_op_job.is_some();
        let status_w = if has_job {
            (content_w - 188.0).max(80.0)
        } else {
            content_w
        };
        widgets.push(Widget::Label {
            rect: Rect::new(content_x, ctx.height - 24.0, status_w, 18.0),
            text: self.status.clone(),
            size: 12.0,
            secondary: true,
        });
        if let Some(progress) = self
            .file_op_job
            .as_ref()
            .map(|j| j.progress)
            .or_else(|| self.archive_job.as_ref().map(|j| j.progress))
        {
            widgets.push(Widget::ProgressBar {
                rect: Rect::new(content_x + content_w - 176.0, ctx.height - 19.0, 166.0, 8.0),
                value: progress,
            });
        }
        if let Some((mx, my, ref entry)) = self.sidebar_context_menu {
            let items = Self::sidebar_ctx_items(entry);
            if !items.is_empty() {
                widgets.push(Widget::ContextMenu {
                    rect: Rect::new(mx, my, 196.0, 0.0),
                    id: "sidebar_ctx".into(),
                    items,
                });
            }
        }
        if let Some((mx, my, ref items)) = self.context_menu {
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(mx, my, 208.0, 0.0),
                id: "ctx_menu".into(),
                items: items.clone(),
            });
        }
        if self.confirm_delete_permanent {
            let dw = 332.0_f32.min((ctx.width - 32.0).max(240.0));
            let dh = 148.0;
            let count = self.selected_count().max(1);
            widgets.push(Widget::ConfirmDialog {
                rect: Rect::new((ctx.width - dw) * 0.5, (ctx.height - dh) * 0.5, dw, dh),
                id: "confirm_delete_perm".into(),
                title: "Delete Permanently?".into(),
                message: format!("Permanently delete {count} item(s)? This cannot be undone."),
                confirm_label: "Delete".into(),
                cancel_label: "Cancel".into(),
                destructive: true,
            });
        }
        if self.confirm_empty_trash {
            let dw = 316.0_f32.min((ctx.width - 32.0).max(240.0));
            let dh = 148.0;
            widgets.push(Widget::ConfirmDialog {
                rect: Rect::new((ctx.width - dw) * 0.5, (ctx.height - dh) * 0.5, dw, dh),
                id: "confirm_empty_trash".into(),
                title: "Empty Trash?".into(),
                message: format!("Permanently delete {} item(s)?", self.entries.len()),
                confirm_label: "Empty Trash".into(),
                cancel_label: "Cancel".into(),
                destructive: true,
            });
        }
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let palette = self.theme.palette();
        let (_, content_x, content_w, grid_y, grid_h) = self.content_layout(width, height);
        if !self.list_mode {
            let (cols, cell_h, _gap, visible_rows) = Self::grid_metrics(content_w, grid_h);
            let start_idx = self.scroll_row * cols;
            let visible_count = visible_rows * cols;
            let max_i = (start_idx + visible_count).min(self.entries.len());
            for i in start_idx..max_i {
                let item = &self.entries[i];
                if item.is_dir || !is_thumbnail_image(&item.path) {
                    continue;
                }
                let Some(img) = self.thumbs.request_or_get(&item.path, item.modified_secs) else {
                    continue;
                };
                let Some(r) = self.item_rect_at(i, width, height) else {
                    continue;
                };
                let icon_sz = (cell_h - 26.0).clamp(24.0, 48.0);
                let bg_cover = Rect::new(r.x + (r.w - icon_sz - 6.0) * 0.5, r.y + 4.0, icon_sz + 6.0, icon_sz + 4.0);
                let cover_col = if self.is_selected(i) {
                    palette.window_bg
                } else {
                    palette.window_bg
                };
                canvas.fill_rounded_rect(bg_cover.x, bg_cover.y, bg_cover.w, bg_cover.h, 6.0, cover_col);
                if self.is_selected(i) {
                    canvas.fill_rounded_rect(
                        bg_cover.x,
                        bg_cover.y,
                        bg_cover.w,
                        bg_cover.h,
                        6.0,
                        palette.accent.with_alpha(0.16),
                    );
                }
                let box_w = 56.0_f32;
                let box_h = 46.0_f32;
                let scale = (box_w / img.width.max(1) as f32)
                    .min(box_h / img.height.max(1) as f32)
                    .min(1.0);
                let dw = (img.width as f32 * scale).max(16.0);
                let dh = (img.height as f32 * scale).max(16.0);
                let dx = r.x + (r.w - dw) * 0.5;
                let dy = r.y + 6.0 + (box_h - dh) * 0.5;
                canvas.fill_image_rounded(dx, dy, dw, dh, 7.0, &img, 1.0);
                canvas.stroke_continuous_rect(dx, dy, dw, dh, 7.0, 0.75, palette.separator);
            }
        } else {
            let content_w = content_w - 10.0;

            let show_mod = content_w >= 540.0;
            let mod_x = content_x + content_w - 310.0;
            let type_x = content_x + content_w - 175.0;
            let size_x = content_x + content_w - 86.0;

            let hdr_lbl = |field: SortField, base: &str| {
                if self.sort_field == field {
                    format!("{base} {}", if self.sort_asc { "↑" } else { "↓" })
                } else {
                    base.to_string()
                }
            };
            let hdr_col = |field: SortField| {
                if self.sort_field == field {
                    palette.text_primary
                } else {
                    palette.text_secondary
                }
            };

            canvas.draw_text_bold(
                fonts,
                &hdr_lbl(SortField::Name, "Name"),
                content_x + 36.0,
                grid_y + 19.0,
                12.0,
                hdr_col(SortField::Name),
            );
            if show_mod {
                canvas.draw_text_bold(
                    fonts,
                    &hdr_lbl(SortField::Modified, "Modified"),
                    mod_x,
                    grid_y + 19.0,
                    12.0,
                    hdr_col(SortField::Modified),
                );
            }
            canvas.draw_text_bold(
                fonts,
                &hdr_lbl(SortField::Type, "Type"),
                type_x,
                grid_y + 19.0,
                12.0,
                hdr_col(SortField::Type),
            );
            canvas.draw_text_bold(
                fonts,
                &hdr_lbl(SortField::Size, "Size"),
                size_x,
                grid_y + 19.0,
                12.0,
                hdr_col(SortField::Size),
            );
            canvas.fill_rounded_rect(content_x + 8.0, grid_y + 26.0, content_w - 16.0, 1.0, 0.0, palette.separator);

            let row_h = 28.0;
            let visible_rows = ((grid_h - 32.0) / row_h).floor().max(1.0) as usize;
            let white = Color::from_rgb_hex(0xFFFFFF);
            let name_max_w = if show_mod {
                (content_w - 360.0).max(80.0)
            } else {
                (content_w - 230.0).max(80.0)
            };

            for (i, item) in self
                .entries
                .iter()
                .enumerate()
                .skip(self.scroll_row)
                .take(visible_rows)
            {
                let row_idx = i - self.scroll_row;
                let ry = grid_y + 30.0 + row_idx as f32 * row_h;
                let row_r = Rect::new(content_x + 6.0, ry, content_w - 12.0, row_h - 2.0);
                let sel = self.is_selected(i);
                let hov = row_r.contains(ui.pointer_x, ui.pointer_y);
                if sel {
                    canvas.fill_continuous_rect(row_r.x, row_r.y, row_r.w, row_r.h, 7.0, palette.accent);
                } else if hov {
                    canvas.fill_continuous_rect(row_r.x, row_r.y, row_r.w, row_r.h, 7.0, palette.separator);
                } else if row_idx % 2 == 1 {
                    canvas.fill_continuous_rect(
                        row_r.x,
                        row_r.y,
                        row_r.w,
                        row_r.h,
                        7.0,
                        palette.alt_surface_bg.with_alpha(0.55),
                    );
                }

                let icon = icon_for_file(item);
                if sel {
                    draw_glyph_icon(canvas, row_r.x + 14.0, row_r.y + row_r.h * 0.5, 16.0, icon, white);
                } else {
                    draw_squircle_icon(canvas, Rect::new(row_r.x + 6.0, row_r.y + 4.0, 18.0, 18.0), icon);
                }
                let fg = if sel { white } else { palette.text_primary };
                let sec_fg = if sel { white.with_alpha(0.85) } else { palette.text_secondary };
                let name = fonts.elide_text(&item.name, name_max_w, 12.5, false);
                canvas.draw_text(fonts, &name, row_r.x + 30.0, row_r.y + 18.0, 12.5, fg);
                if show_mod {
                    let mod_str = format_modified(item.modified_secs);
                    canvas.draw_text_tabular(fonts, &mod_str, mod_x, row_r.y + 18.0, 11.5, sec_fg, false);
                }
                canvas.draw_text(fonts, item_kind_label(item), type_x, row_r.y + 18.0, 12.0, sec_fg);
                let sz_lbl = if item.is_dir {
                    "—".into()
                } else {
                    format_size(item.size_bytes)
                };
                canvas.draw_text_tabular(fonts, &sz_lbl, size_x, row_r.y + 18.0, 12.0, sec_fg, false);
            }
        }

        if let Some(drag) = self.drag_select {
            if drag.active {
                let r = drag.rect();
                canvas.fill_continuous_rect(
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    6.0,
                    palette.accent.with_alpha(0.18),
                );
                canvas.stroke_continuous_rect(
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    6.0,
                    1.0,
                    palette.accent.with_alpha(0.85),
                );
            }
        }
        if let Some(drag) = &self.item_drag {
            if drag.active {
                if let Some(target) = &drag.drop_target {
                    let tr = target.rect();
                    canvas.fill_continuous_rect(
                        tr.x,
                        tr.y,
                        tr.w,
                        tr.h,
                        8.0,
                        palette.accent.with_alpha(0.20),
                    );
                    canvas.stroke_continuous_rect(
                        tr.x,
                        tr.y,
                        tr.w,
                        tr.h,
                        8.0,
                        1.5,
                        palette.accent,
                    );
                }
                let verb = if self.ctrl_down { "Copy" } else { "Move" };
                let badge_txt = match &drag.drop_target {
                    Some(t) => format!("{verb} {} → {}", drag.paths.len(), t.label()),
                    None => format!("{verb} {} item(s)", drag.paths.len()),
                };
                let bw = (fonts.measure_width(&badge_txt, 12.0) + 20.0).clamp(90.0, 260.0);
                let bx = (drag.cur_x + 14.0).min((width - bw - 8.0).max(8.0));
                let by = (drag.cur_y + 14.0).min((height - 34.0).max(8.0));
                let is_dark = matches!(self.theme.mode, ThemeMode::Dark);
                let bg = if is_dark {
                    Color::from_rgba8(32, 34, 42, 232)
                } else {
                    Color::from_rgba8(252, 252, 255, 240)
                };
                canvas.fill_continuous_rect(bx, by, bw, 26.0, 10.0, bg);
                canvas.stroke_continuous_rect(bx, by, bw, 26.0, 10.0, 1.0, palette.accent);
                let elided = fonts.elide_text(&badge_txt, bw - 14.0, 12.0, true);
                canvas.draw_text_bold(fonts, &elided, bx + 9.0, by + 17.0, 12.0, palette.text_primary);
            }
        }
        if let Some(ql) = &self.quick_preview {
            ql.paint(canvas, fonts, &self.theme, width, height);
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        self.last_pointer = (px, py);
        if self.quick_preview.is_some() {
            self.quick_preview = None;
            return true;
        }
        let (sidebar_w, content_x, content_w, grid_y, grid_h) = self.content_layout(width, height);
        let top = self.theme.geometry.titlebar_height + 6.0;

        if button == 0x112 {
            // Middle-click opens folder or sidebar bookmark in a new tab
            if px < sidebar_w && py >= top {
                let sb_rect = Rect::new(0.0, top, sidebar_w, (height - top - 8.0).max(180.0));
                let sb_items = self.sidebar_widget_items();
                if let Some(idx) = split_sidebar_hit_index(sb_rect, &sb_items, px, py) {
                    if let Some(entry) = self.build_sidebar_entries().get(idx).cloned() {
                        match entry {
                            SidebarEntry::Place(p) if p != ViewPlace::Trash => {
                                self.open_new_tab(p.resolve_path());
                                return true;
                            }
                            SidebarEntry::Bookmark(dir) => {
                                self.open_new_tab(dir);
                                return true;
                            }
                            SidebarEntry::Root => {
                                self.open_new_tab(PathBuf::from("/"));
                                return true;
                            }
                            SidebarEntry::Volume(v) => {
                                self.open_new_tab(v.mount);
                                return true;
                            }
                            _ => {}
                        }
                    }
                }
            } else if let Some(hit) = self.hit_item_at(px, py, width, height) {
                if let Some(item) = self.entries.get(hit).filter(|i| i.is_dir).cloned() {
                    self.open_new_tab(item.path);
                    return true;
                }
            }
            return false;
        }

        if button == 0x111 {
            if px < sidebar_w && py >= top {
                let sb_rect = Rect::new(0.0, top, sidebar_w, (height - top - 8.0).max(180.0));
                let sb_items = self.sidebar_widget_items();
                if let Some(idx) = split_sidebar_hit_index(sb_rect, &sb_items, px, py) {
                    if let Some(entry) = self.build_sidebar_entries().get(idx).cloned() {
                        if !Self::sidebar_ctx_items(&entry).is_empty() {
                            self.context_menu = None;
                            self.sidebar_context_menu = Some((px, py, entry));
                            return true;
                        }
                    }
                }
                return false;
            }
            self.sidebar_context_menu = None;
            if px >= content_x && py >= grid_y && py <= grid_y + grid_h {
                let additive = self.ctrl_down || self.shift_down;
                self.drag_base_selection = if additive {
                    self.selected_indices.clone()
                } else {
                    BTreeSet::new()
                };
                if let Some(hit) = self.hit_item_at(px, py, width, height) {
                    if !self.is_selected(hit) {
                        if additive {
                            self.toggle_select(hit);
                        } else {
                            self.select_single(hit);
                        }
                    }
                } else if !additive {
                    self.clear_selection();
                }
                self.update_selection_status();
                self.context_menu = None;
                self.drag_select = Some(DragSelect {
                    button,
                    start_x: px,
                    start_y: py,
                    cur_x: px,
                    cur_y: py,
                    active: false,
                    additive,
                });
                return true;
            }
            return false;
        }
        if self.list_mode
            && px >= content_x
            && px <= content_x + content_w - 10.0
            && py >= grid_y
            && py < grid_y + 28.0
        {
            let lw = content_w - 10.0;
            let show_mod = lw >= 540.0;
            let mod_x = content_x + lw - 310.0;
            let type_x = content_x + lw - 175.0;
            let size_x = content_x + lw - 86.0;
            let field = if px >= size_x - 8.0 {
                SortField::Size
            } else if px >= type_x - 8.0 {
                SortField::Type
            } else if show_mod && px >= mod_x - 8.0 {
                SortField::Modified
            } else {
                SortField::Name
            };
            self.set_sort(field);
            return true;
        }
        if !self.list_mode {
            if px >= content_x && px <= content_x + content_w && py >= grid_y && py <= grid_y + grid_h {
                let additive = self.ctrl_down || self.shift_down;
                self.drag_base_selection = if additive {
                    self.selected_indices.clone()
                } else {
                    BTreeSet::new()
                };
                if !additive {
                    self.clear_selection();
                }
                self.update_selection_status();
                self.drag_select = Some(DragSelect {
                    button,
                    start_x: px,
                    start_y: py,
                    cur_x: px,
                    cur_y: py,
                    active: false,
                    additive,
                });
                return true;
            }
            return false;
        }
        if let Some(idx) = self.hit_item_at(px, py, width, height) {
            self.handle_item_click(idx);
            self.begin_item_drag_at(idx, px, py);
            return true;
        } else if px >= content_x && px <= content_x + content_w - 10.0 && py >= grid_y + 30.0 && py <= grid_y + grid_h {
            let additive = self.ctrl_down || self.shift_down;
            self.drag_base_selection = if additive {
                self.selected_indices.clone()
            } else {
                BTreeSet::new()
            };
            if !additive {
                self.clear_selection();
            }
            self.update_selection_status();
            self.drag_select = Some(DragSelect {
                button,
                start_x: px,
                start_y: py,
                cur_x: px,
                cur_y: py,
                active: false,
                additive,
            });
            return true;
        }
        false
    }

    fn on_viewport_motion(&mut self, px: f32, py: f32, width: f32, height: f32) -> bool {
        self.last_pointer = (px, py);
        if let Some(mut item_drag) = self.item_drag.take() {
            item_drag.cur_x = px;
            item_drag.cur_y = py;
            if !item_drag.active && (px - item_drag.start_x).hypot(py - item_drag.start_y) >= 8.0 {
                item_drag.active = true;
            }
            let active = item_drag.active;
            if active {
                item_drag.drop_target =
                    self.resolve_drop_target(px, py, &item_drag.paths, width, height);
            }
            self.item_drag = Some(item_drag);
            return active;
        }
        let Some(mut drag) = self.drag_select else {
            return false;
        };
        drag.cur_x = px;
        drag.cur_y = py;
        if !drag.active && (px - drag.start_x).hypot(py - drag.start_y) >= 6.0 {
            drag.active = true;
            self.context_menu = None;
        }
        self.drag_select = Some(drag);
        if drag.active {
            let marquee = drag.rect();
            self.apply_marquee_selection(marquee, width, height, drag.additive);
            return true;
        }
        false
    }

    fn on_viewport_release(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        if button == 0x110 {
            if let Some(drag) = self.item_drag.take() {
                if drag.active {
                    let target = self
                        .resolve_drop_target(px, py, &drag.paths, width, height)
                        .or(drag.drop_target);
                    if let Some(t) = target {
                        self.execute_item_drop(drag.paths, t);
                    }
                    return true;
                }
            }
        }
        if self.drag_select.is_some_and(|d| d.button == button) {
            let drag = self.drag_select.take().unwrap();
            if drag.active {
                self.update_selection_status();
                return true;
            }
            if button == 0x111 {
                let items = self.context_menu_items();
                self.context_menu = Some((drag.start_x, drag.start_y, items));
                return true;
            }
        }
        false
    }

    fn on_scroll(&mut self, delta_y: f64) {
        self.scroll_accum += delta_y as f32;
        while self.scroll_accum >= 16.0 {
            self.scroll_row = self.scroll_row.saturating_add(1);
            self.scroll_accum -= 16.0;
        }
        while self.scroll_accum <= -16.0 {
            self.scroll_row = self.scroll_row.saturating_sub(1);
            self.scroll_accum += 16.0;
        }
        let max_s = self.current_max_scroll(self.last_view_size.0, self.last_view_size.1);
        if self.scroll_row > max_s {
            self.scroll_row = max_s;
            self.scroll_accum = 0.0;
        }
        if self.scroll_row == 0 && self.scroll_accum < 0.0 {
            self.scroll_accum = 0.0;
        }
    }

    fn on_shortcut_key_ex(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        shift: bool,
        focused_input: Option<&str>,
    ) -> bool {
        if sym == Keysym::Escape {
            if self.item_drag.take().is_some() {
                return true;
            }
            if self.quick_preview.take().is_some() {
                return true;
            }
            if self.drag_select.take().is_some() {
                return true;
            }
            if self.sidebar_context_menu.take().is_some() {
                return true;
            }
            if self.context_menu.take().is_some() {
                return true;
            }
            if self.confirm_delete_permanent {
                self.confirm_delete_permanent = false;
                return true;
            }
            if self.confirm_empty_trash {
                self.confirm_empty_trash = false;
                return true;
            }
            if self.path_bar.take().is_some() {
                self.status = "Path edit canceled".into();
                return true;
            }
            if self.renaming.is_some() {
                self.renaming = None;
                self.status = "Rename canceled".into();
                return true;
            }
            if self.archive_job.is_some() {
                self.cancel_archive_job();
                return true;
            }
            if self.file_op_job.is_some() {
                self.cancel_file_op_job();
                return true;
            }
            if !self.search.is_empty() {
                self.search.clear();
                self.reload();
                return true;
            }
        }
        if ctrl {
            if (sym == Keysym::z || sym == Keysym::Z) && focused_input.is_none() {
                self.undo_last();
                return true;
            }
            if sym == Keysym::l || sym == Keysym::L {
                if !self.in_trash {
                    self.renaming = None;
                    self.path_bar = Some(self.current_dir.display().to_string());
                    self.pending_focus_input = Some("path_input".into());
                    return true;
                }
            }
            if (sym == Keysym::a || sym == Keysym::A) && focused_input.is_none() {
                self.select_all();
                return true;
            }
            if (sym == Keysym::c || sym == Keysym::C) && focused_input.is_none() {
                if self.selected_count() > 0 {
                    self.copy_selected_to_clipboard(false);
                    return true;
                }
            }
            if (sym == Keysym::x || sym == Keysym::X) && focused_input.is_none() {
                if self.selected_count() > 0 {
                    self.copy_selected_to_clipboard(true);
                    return true;
                }
            }
            if (sym == Keysym::v || sym == Keysym::V) && focused_input.is_none() {
                self.paste_clipboard();
                return true;
            }
            if (sym == Keysym::d || sym == Keysym::D) && focused_input.is_none() {
                self.duplicate_selected();
                return true;
            }
            if (sym == Keysym::i || sym == Keysym::I) && focused_input.is_none() {
                self.open_properties();
                return true;
            }
            if sym == Keysym::t || sym == Keysym::T {
                let dir = self.current_dir.clone();
                self.open_new_tab(dir);
                return true;
            }
            if sym == Keysym::w || sym == Keysym::W {
                if self.tabs.len() > 1 {
                    self.close_tab(self.active_tab);
                    return true;
                }
            }
            if matches!(sym, Keysym::Tab | Keysym::Page_Down) && self.tabs.len() > 1 {
                let next = if shift {
                    (self.active_tab + self.tabs.len() - 1) % self.tabs.len()
                } else {
                    (self.active_tab + 1) % self.tabs.len()
                };
                self.switch_to_tab(next);
                return true;
            }
            if sym == Keysym::Page_Up && self.tabs.len() > 1 {
                let prev = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
                self.switch_to_tab(prev);
                return true;
            }
            if sym == Keysym::r || sym == Keysym::R {
                self.reload_preserving_selection();
                self.status = "Refreshed".into();
                return true;
            }
            if sym == Keysym::n || sym == Keysym::N {
                self.create_new_folder();
                return true;
            }
            if sym == Keysym::h || sym == Keysym::H {
                self.show_hidden = !self.show_hidden;
                self.reload();
                self.status = if self.show_hidden {
                    "Showing hidden files (Ctrl+H)".into()
                } else {
                    "Hiding dotfiles (Ctrl+H)".into()
                };
                return true;
            }
        }
        if sym == Keysym::F5 {
            self.reload_preserving_selection();
            self.status = "Refreshed".into();
            return true;
        }
        if focused_input.is_some()
            || self.confirm_delete_permanent
            || self.confirm_empty_trash
        {
            return false;
        }
        if sym == Keysym::space && self.renaming.is_none() && !self.in_trash {
            self.toggle_or_update_quick_preview(true);
            return true;
        }
        if sym == Keysym::Return && self.renaming.is_none() && !self.in_trash {
            self.quick_preview = None;
            if let Some(item) = self.selected_item().cloned() {
                self.open_item(item);
                return true;
            }
        }
        if sym == Keysym::BackSpace && !self.in_trash && self.renaming.is_none() {
            if let Some(parent) = self.current_dir.parent() {
                self.navigate_dir(parent.to_path_buf());
                return true;
            }
        }
        if sym == Keysym::F2 && !self.in_trash {
            if let Some(item) = self.selected_item().cloned() {
                self.path_bar = None;
                self.renaming = Some((item.path, item.name));
                self.pending_focus_input = Some("rename_input".into());
                return true;
            }
        }
        if sym == Keysym::Delete && !self.in_trash && self.renaming.is_none() {
            if self.selected_count() > 0 {
                if shift {
                    self.confirm_delete_permanent = true;
                } else {
                    self.trash_selected_item();
                }
                return true;
            }
        }
        if !self.entries.is_empty()
            && matches!(
                sym,
                Keysym::Up
                    | Keysym::Down
                    | Keysym::Left
                    | Keysym::Right
                    | Keysym::Home
                    | Keysym::End
            )
        {
            let cols = if self.list_mode {
                1
            } else {
                let cw = (self.last_view_size.0 - 252.0).max(240.0);
                let gh = (self.last_view_size.1 - 92.0).max(120.0);
                Self::grid_metrics(cw, gh).0.max(1)
            };
            let len = self.entries.len();
            let cur = self.selected_idx.unwrap_or(0).min(len - 1);
            let next = if self.selected_idx.is_none() {
                match sym {
                    Keysym::End => len - 1,
                    _ => 0,
                }
            } else {
                match sym {
                    Keysym::Left => cur.saturating_sub(1),
                    Keysym::Right => (cur + 1).min(len - 1),
                    Keysym::Up => cur.saturating_sub(cols),
                    Keysym::Down => (cur + cols).min(len - 1),
                    Keysym::Home => 0,
                    Keysym::End => len - 1,
                    _ => cur,
                }
            };
            if shift {
                self.select_range(next);
            } else {
                self.select_single(next);
            }
            self.update_selection_status();
            self.ensure_selected_visible();
            if self.quick_preview.is_some() {
                self.toggle_or_update_quick_preview(false);
            }
            return true;
        }
        false
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("search", ActionValue::Text(t)) => {
                self.search = t;
                self.reload();
            }
            ("view_mode", ActionValue::Index(i)) => {
                self.list_mode = i == 1;
                self.scroll_row = 0;
            }
            ("nav", ActionValue::Index(0)) if !self.in_trash && self.history_pos > 0 => {
                self.history_pos -= 1;
                self.current_dir = self.history[self.history_pos].clone();
                self.sync_sidebar_idx();
                self.reload();
            }
            ("nav", ActionValue::Index(1))
                if !self.in_trash && self.history_pos + 1 < self.history.len() =>
            {
                self.history_pos += 1;
                self.current_dir = self.history[self.history_pos].clone();
                self.sync_sidebar_idx();
                self.reload();
            }
            (id, ActionValue::Trigger) if id.starts_with("crumb_") => {
                if let Ok(idx) = id[6..].parse::<usize>() {
                    if let Some((_, path)) = self.breadcrumb_segments().get(idx).cloned() {
                        if path != self.current_dir {
                            self.navigate_dir(path);
                        }
                    }
                }
            }
            ("places", ActionValue::Index(i)) => {
                if let Some(entry) = self.build_sidebar_entries().get(i).cloned() {
                    self.sidebar_idx = i;
                    self.renaming = None;
                    self.path_bar = None;
                    self.context_menu = None;
                    self.sidebar_context_menu = None;
                    self.drag_select = None;
                    self.confirm_empty_trash = false;
                    self.confirm_delete_permanent = false;
                    match entry {
                        SidebarEntry::Place(place) => {
                            self.in_trash = place == ViewPlace::Trash;
                            let dir = place.resolve_path();
                            if !self.in_trash {
                                self.navigate_dir(dir);
                            } else {
                                self.current_dir = dir;
                                self.sync_sidebar_idx();
                                self.reload();
                            }
                        }
                        SidebarEntry::Bookmark(dir) => {
                            self.navigate_dir(dir);
                        }
                        SidebarEntry::Root => {
                            self.navigate_dir(PathBuf::from("/"));
                        }
                        SidebarEntry::Volume(vol) => {
                            self.navigate_dir(vol.mount);
                        }
                        SidebarEntry::Header(_) => {}
                    }
                }
            }
            ("sidebar_ctx", ActionValue::Bool(false)) => {
                self.sidebar_context_menu = None;
            }
            ("sidebar_ctx", ActionValue::Index(i)) => {
                if let Some((_, _, entry)) = self.sidebar_context_menu.take() {
                    let label = Self::sidebar_ctx_items(&entry)
                        .get(i)
                        .map(|(l, _)| l.clone())
                        .unwrap_or_default();
                    match (entry, label.as_str()) {
                        (SidebarEntry::Bookmark(dir), "Open") => self.navigate_dir(dir),
                        (SidebarEntry::Bookmark(dir), "Copy Path") => {
                            clipboard_set(&dir.display().to_string());
                            self.status = format!("Copied path: {}", dir.display());
                        }
                        (SidebarEntry::Bookmark(dir), "Remove from Sidebar") => {
                            self.unpin_bookmark(&dir);
                        }
                        (SidebarEntry::Volume(vol), "Open") => self.navigate_dir(vol.mount),
                        (SidebarEntry::Volume(vol), "Copy Mount Path") => {
                            clipboard_set(&vol.mount.display().to_string());
                            self.status = format!("Copied path: {}", vol.mount.display());
                        }
                        (SidebarEntry::Volume(vol), "Eject" | "Unmount") => {
                            match unmount_volume(&vol.mount, &vol.device) {
                                Ok(()) => {
                                    self.volumes = scan_mounted_volumes();
                                    if self.current_dir.starts_with(&vol.mount) {
                                        self.navigate_dir(ViewPlace::Home.resolve_path());
                                    } else {
                                        self.sync_sidebar_idx();
                                    }
                                    self.status = format!("Unmounted {}", vol.label);
                                }
                                Err(e) => self.status = format!("Unmount failed: {e}"),
                            }
                        }
                        _ => {}
                    }
                }
            }
            ("ctx_menu", ActionValue::Bool(false)) => {
                self.context_menu = None;
            }
            ("ctx_menu", ActionValue::Index(i)) => {
                let items = self
                    .context_menu
                    .take()
                    .map(|(_, _, items)| items)
                    .unwrap_or_else(|| self.context_menu_items());
                let label = items.get(i).map(|(l, _)| l.clone()).unwrap_or_default();
                match label.as_str() {
                    "Restore" => self.restore_selected_trash_item(),
                    "Empty Trash" => self.request_empty_trash(),
                    "Run" => {
                        if let Some(item) = self.selected_item().cloned() {
                            match launch_executable(&item.path) {
                                Ok(()) => self.status = format!("Launched {}", item.name),
                                Err(err) => self.status = format!("Launch failed: {err}"),
                            }
                        }
                    }
                    "Make Executable" => {
                        if let Some(item) = self.selected_item().cloned() {
                            match make_executable(&item.path) {
                                Ok(()) => {
                                    self.status = format!("Marked {} as executable", item.name)
                                }
                                Err(err) => self.status = format!("chmod +x failed: {err}"),
                            }
                        }
                    }
                    "Open" => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.open_item(item);
                        }
                    }
                    "Open in New Tab" => {
                        let target = self
                            .selected_item()
                            .filter(|i| i.is_dir)
                            .map(|i| i.path.clone())
                            .unwrap_or_else(|| self.current_dir.clone());
                        self.open_new_tab(target);
                    }
                    "Extract Here" => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.start_extract(item.path);
                        }
                    }
                    "Set as Wallpaper" => {
                        if let Some(item) = self.selected_item().cloned() {
                            if rage_theme::is_supported_wallpaper_path(&item.path) {
                                let stored = rage_theme::import_custom_wallpaper(&item.path)
                                    .unwrap_or_else(|_| item.path.clone());
                                rage_ui::set_desktop_wallpaper(&stored.to_string_lossy());
                                self.status = format!("Wallpaper set to {}", item.name);
                            }
                        }
                    }
                    "Open in Terminal" => {
                        let target_dir = self
                            .selected_item()
                            .filter(|item| item.is_dir)
                            .map(|item| item.path.clone())
                            .unwrap_or_else(|| self.current_dir.clone());
                        if let Err(e) = std::process::Command::new("rage-terminal")
                            .current_dir(&target_dir)
                            .spawn()
                        {
                            self.status = format!("Terminal launch failed: {e}");
                        }
                    }
                    "New Folder" => self.create_new_folder(),
                    "New File" => self.create_new_file(),
                    "Copy" => self.copy_selected_to_clipboard(false),
                    "Cut" => self.copy_selected_to_clipboard(true),
                    "Paste" => self.paste_clipboard(),
                    "Duplicate" => self.duplicate_selected(),
                    l if l.starts_with("Undo ") || l == "Undo" => self.undo_last(),
                    "Pin to Sidebar" => {
                        if let Some(item) = self.selected_item().filter(|i| i.is_dir).cloned() {
                            self.pin_bookmark(item.path);
                        }
                    }
                    "Pin Current Folder" => {
                        let cur = self.current_dir.clone();
                        self.pin_bookmark(cur);
                    }
                    "Unpin from Sidebar" => {
                        let target = self
                            .selected_item()
                            .filter(|i| i.is_dir)
                            .map(|i| i.path.clone())
                            .unwrap_or_else(|| self.current_dir.clone());
                        self.unpin_bookmark(&target);
                    }
                    "Rename" if !self.in_trash => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.path_bar = None;
                            self.renaming = Some((item.path, item.name));
                            self.pending_focus_input = Some("rename_input".into());
                            self.status = "Type new name and press Enter".into();
                        }
                    }
                    "Copy Path" => self.copy_selected_paths(),
                    "Compress to ZIP" => self.start_compress_selected(),
                    "Properties" => self.open_properties(),
                    "Move to Trash" => self.trash_selected_item(),
                    "Delete Permanently..." if !self.in_trash => {
                        if self.selected_count() > 0 {
                            self.confirm_delete_permanent = true;
                        }
                    }
                    "Refresh" => {
                        self.reload_preserving_selection();
                        self.status = "Refreshed".into();
                    }
                    "Show Hidden Files" | "Hide Dotfiles" => {
                        self.show_hidden = !self.show_hidden;
                        self.reload();
                    }
                    _ => {}
                }
            }
            ("new_folder", ActionValue::Trigger) => {
                self.create_new_folder();
            }
            ("refresh", ActionValue::Trigger) => {
                self.reload_preserving_selection();
                self.status = "Refreshed".into();
            }
            ("sort_cycle", ActionValue::Trigger) => {
                self.cycle_sort();
            }
            ("copy", ActionValue::Trigger) => {
                self.copy_selected_to_clipboard(false);
            }
            ("paste", ActionValue::Trigger) => {
                self.paste_clipboard();
            }
            ("rename", ActionValue::Trigger) if !self.in_trash => {
                if self.renaming.is_some() {
                    self.commit_rename();
                } else if let Some(item) = self.selected_item().cloned() {
                    self.path_bar = None;
                    self.renaming = Some((item.path, item.name));
                    self.pending_focus_input = Some("rename_input".into());
                    self.status = "Type new name and press Enter".into();
                }
            }
            ("run_selected", ActionValue::Trigger) => {
                if let Some(item) = self.selected_item().cloned() {
                    match launch_executable(&item.path) {
                        Ok(()) => self.status = format!("Launched {}", item.name),
                        Err(err) => self.status = format!("Launch failed: {err}"),
                    }
                }
            }
            ("compress_selected", ActionValue::Trigger) => {
                self.start_compress_selected();
            }
            ("extract_selected", ActionValue::Trigger) => {
                if let Some(item) = self.selected_item().cloned() {
                    self.start_extract(item.path);
                }
            }
            ("cancel_archive", ActionValue::Trigger) => {
                self.cancel_archive_job();
            }
            ("cancel_file_op", ActionValue::Trigger) => {
                self.cancel_file_op_job();
            }
            ("up", ActionValue::Trigger) => {
                if !self.in_trash {
                    if let Some(parent) = self.current_dir.parent() {
                        self.navigate_dir(parent.to_path_buf());
                    }
                }
            }
            ("trash_selected", ActionValue::Trigger) => {
                self.trash_selected_item();
            }
            ("restore_trash", ActionValue::Trigger) => {
                self.restore_selected_trash_item();
            }
            ("empty_trash", ActionValue::Trigger) if self.in_trash => {
                self.request_empty_trash();
            }
            ("confirm_empty_trash", ActionValue::Bool(confirmed)) => {
                self.confirm_empty_trash = false;
                if confirmed && self.in_trash {
                    if let Ok(removed) = empty_trash() {
                        self.reload();
                        self.status = format!("Emptied Trash ({removed} items removed)");
                    }
                }
            }
            ("confirm_delete_perm", ActionValue::Bool(confirmed)) => {
                self.confirm_delete_permanent = false;
                if confirmed {
                    self.delete_selected_permanently();
                }
            }
            ("tab_new", ActionValue::Trigger) => {
                let dir = self.current_dir.clone();
                self.open_new_tab(dir);
            }
            (id, ActionValue::Trigger) if id.starts_with("tab_close_") => {
                if let Ok(idx) = id[10..].parse::<usize>() {
                    self.close_tab(idx);
                }
            }
            (id, ActionValue::Trigger) if id.starts_with("tab_") => {
                if let Ok(idx) = id[4..].parse::<usize>() {
                    self.switch_to_tab(idx);
                }
            }
            (id, ActionValue::Trigger) if id.starts_with("item_") => {
                if let Ok(idx) = id[5..].parse::<usize>() {
                    self.handle_item_click(idx);
                    let (sx, sy) = self.last_pointer;
                    self.begin_item_drag_at(idx, sx, sy);
                }
            }
            _ => {}
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id == "rename_input" {
            if let Some((_, ref mut name)) = self.renaming {
                match key {
                    KeyInput::Char(c) => name.push(c),
                    KeyInput::Backspace => {
                        name.pop();
                    }
                    KeyInput::Enter => self.commit_rename(),
                }
            }
            return;
        }
        if input_id == "path_input" {
            if let Some(ref mut path_str) = self.path_bar {
                match key {
                    KeyInput::Char(c) => path_str.push(c),
                    KeyInput::Backspace => {
                        path_str.pop();
                    }
                    KeyInput::Enter => self.commit_path_bar(),
                }
            }
            return;
        }
        if input_id != "search" {
            return;
        }
        match key {
            KeyInput::Char(c) => self.search.push(c),
            KeyInput::Backspace => {
                self.search.pop();
            }
            KeyInput::Enter => {}
        }
        self.reload();
    }
}

struct PropertiesApp {
    theme: RageTheme,
    target: PathBuf,
    title: String,
    name: String,
    kind: String,
    size_lbl: String,
    modified_lbl: String,
    perm_lbl: String,
    is_dir: bool,
    is_exec: bool,
    icon: IconKind,
    status: String,
}

impl PropertiesApp {
    fn new(target: PathBuf) -> Self {
        let mut app = Self {
            theme: RageTheme::default(),
            target,
            title: String::from("Properties"),
            name: String::new(),
            kind: String::new(),
            size_lbl: String::new(),
            modified_lbl: String::new(),
            perm_lbl: String::new(),
            is_dir: false,
            is_exec: false,
            icon: IconKind::FileDoc,
            status: String::new(),
        };
        app.refresh();
        app
    }

    fn refresh(&mut self) {
        let meta = fs::symlink_metadata(&self.target).ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let name = self
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.target.display().to_string());
        let item = FileItem {
            name: name.clone(),
            path: self.target.clone(),
            is_dir,
            size_bytes: if is_dir {
                0
            } else {
                meta.as_ref().map(|m| m.len()).unwrap_or(0)
            },
            modified_secs: metadata_modified_secs(meta.as_ref()),
        };
        self.icon = icon_for_file(&item);
        self.is_dir = is_dir;
        self.is_exec = !is_dir && has_exec_bit(&self.target);
        self.title = format!("{name} — Properties");
        self.name = name;
        self.kind = item_kind_label(&item).to_string();
        self.size_lbl = if is_dir {
            let cnt = fs::read_dir(&self.target).map(|rd| rd.count()).unwrap_or(0);
            format!("{cnt} items")
        } else {
            format_size(item.size_bytes)
        };
        self.modified_lbl = format_modified(item.modified_secs);
        let mode = meta.as_ref().map(|m| m.permissions().mode()).unwrap_or(0);
        self.perm_lbl = format_permissions(mode);
    }
}

impl RageApp for PropertiesApp {
    fn title(&self) -> &str {
        &self.title
    }

    fn app_id(&self) -> &str {
        "org.rageos.Files.Properties"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 10.0;
        let w = (ctx.width - 28.0).max(260.0);
        let accent = self.theme.palette().accent;
        let card_h = if self.is_dir { 114.0 } else { 150.0 };
        let card_y = top + 60.0;

        let mut card_children = vec![
            Widget::Label {
                rect: Rect::new(28.0, card_y + 14.0, w - 28.0, 20.0),
                text: format!("Location: {}", self.target.display()),
                size: 12.5,
                secondary: false,
            },
            Widget::Label {
                rect: Rect::new(28.0, card_y + 42.0, w - 28.0, 20.0),
                text: format!("Modified: {}", self.modified_lbl),
                size: 12.5,
                secondary: true,
            },
            Widget::Label {
                rect: Rect::new(28.0, card_y + 70.0, w - 28.0, 20.0),
                text: format!("Permissions: {}", self.perm_lbl),
                size: 12.5,
                secondary: true,
            },
        ];
        if !self.is_dir {
            card_children.push(Widget::Label {
                rect: Rect::new(28.0, card_y + 104.0, w - 92.0, 22.0),
                text: "Allow executing file as program".into(),
                size: 13.0,
                secondary: false,
            });
            card_children.push(Widget::Toggle {
                rect: Rect::new(14.0 + w - 62.0, card_y + 102.0, 48.0, 24.0),
                id: "props_exec".into(),
                checked: self.is_exec,
            });
        }

        let btn_y = (ctx.height - 46.0).max(card_y + card_h + 14.0);
        let mut widgets = vec![
            Widget::Label {
                rect: Rect::new(74.0, top + 6.0, (ctx.width - 92.0).max(160.0), 22.0),
                text: self.name.clone(),
                size: 15.5,
                secondary: false,
            },
            Widget::Label {
                rect: Rect::new(74.0, top + 28.0, (ctx.width - 92.0).max(160.0), 18.0),
                text: format!("{}   •   {}", self.kind, self.size_lbl),
                size: 12.5,
                secondary: true,
            },
            Widget::Card {
                rect: Rect::new(14.0, card_y, w, card_h),
                children: card_children,
            },
            Widget::GlassButton {
                rect: Rect::new(14.0, btn_y, 102.0, 30.0),
                id: "props_copy_path".into(),
                label: "Copy Path".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(124.0, btn_y, 118.0, 30.0),
                id: "props_open_parent".into(),
                label: "Show in Files".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(ctx.width - 98.0, btn_y, 84.0, 30.0),
                id: "props_refresh".into(),
                label: "Refresh".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            },
        ];
        if !self.status.is_empty() {
            widgets.push(Widget::Label {
                rect: Rect::new(16.0, card_y + card_h + 8.0, w, 18.0),
                text: self.status.clone(),
                size: 12.0,
                secondary: true,
            });
        }
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        _fonts: &mut FontCache,
        _ui: &UiInteraction,
        _width: f32,
        _height: f32,
    ) {
        let top = self.theme.geometry.titlebar_height + 14.0;
        draw_squircle_icon(canvas, Rect::new(18.0, top, 44.0, 44.0), self.icon);
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("props_exec", ActionValue::Bool(exec)) => {
                if let Ok(meta) = fs::metadata(&self.target) {
                    let mut perms = meta.permissions();
                    let mut mode = perms.mode();
                    if exec {
                        mode |= 0o111;
                    } else {
                        mode &= !0o111;
                    }
                    perms.set_mode(mode);
                    match fs::set_permissions(&self.target, perms) {
                        Ok(()) => {
                            self.refresh();
                            self.status = if exec {
                                "Marked as executable".into()
                            } else {
                                "Removed execute permission".into()
                            };
                        }
                        Err(e) => self.status = format!("Permission change failed: {e}"),
                    }
                }
            }
            ("props_copy_path", ActionValue::Trigger) => {
                let s = self.target.display().to_string();
                clipboard_set(&s);
                self.status = "Path copied to clipboard".into();
            }
            ("props_open_parent", ActionValue::Trigger) => {
                let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rage-files"));
                let _ = Command::new(exe).arg(&self.target).spawn();
            }
            ("props_refresh", ActionValue::Trigger) => {
                self.refresh();
                self.status = "Updated".into();
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut start_in_trash = false;
    let mut properties_path: Option<PathBuf> = None;
    let mut initial_path: Option<PathBuf> = None;
    let mut pick_mode: Option<picker::PickerMode> = None;
    let mut picker_dir: Option<PathBuf> = None;
    let mut picker_filter: Option<String> = None;
    let mut picker_name: Option<String> = None;
    let mut picker_title: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--trash" => start_in_trash = true,
            "--properties" => properties_path = args.next().map(PathBuf::from),
            "--pick-file" => pick_mode = Some(picker::PickerMode::Open),
            "--save-file" => pick_mode = Some(picker::PickerMode::Save),
            "--dir" => picker_dir = args.next().map(PathBuf::from),
            "--filter" => picker_filter = args.next(),
            "--name" => picker_name = args.next(),
            "--title" => picker_title = args.next(),
            _ if !arg.starts_with('-') && initial_path.is_none() => {
                initial_path = Some(PathBuf::from(arg));
            }
            _ => {}
        }
    }
    if let Some(mode) = pick_mode {
        if let Some(chosen) = picker::run_picker(
            mode,
            picker_dir.or(initial_path),
            picker_name,
            picker_filter,
            picker_title,
        )? {
            println!("{}", chosen.display());
        }
        return Ok(());
    }
    if let Some(prop_path) = properties_path {
        return run_app(PropertiesApp::new(prop_path), 420, 324);
    }
    run_app(FilesApp::open(start_in_trash, initial_path), 828, 520)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finish_file_op(app: &mut FilesApp) {
        let start = std::time::Instant::now();
        while app.file_op_job.is_some() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.poll_file_op_job();
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        assert!(app.file_op_job.is_none());
    }

    #[test]
    fn lists_and_filters_directory_with_dirs_first() {
        let base = std::env::temp_dir().join("rage_files_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub_folder")).unwrap();
        fs::write(base.join("notes.txt"), "hello").unwrap();
        fs::write(base.join(".hidden"), "secret").unwrap();

        let all = read_directory_sorted(&base, "");
        assert_eq!(all.len(), 2);
        assert!(all[0].is_dir);
        assert_eq!(all[0].name, "sub_folder");
        assert_eq!(all[1].name, "notes.txt");
        assert_eq!(all[1].size_bytes, 5);

        let filtered = read_directory_sorted(&base, "note");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "notes.txt");

        let copy_dst = unique_dest_path(&base, "notes.txt");
        assert!(copy_dst.file_name().unwrap().to_string_lossy().contains("(1)"));
        copy_path_recursive(&base.join("notes.txt"), &copy_dst).unwrap();
        assert_eq!(fs::read_to_string(&copy_dst).unwrap(), "hello");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn icon_mapping_and_rename_cut_right_click_behave_correctly() {
        let base = std::env::temp_dir().join("rage_files_bugs_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("calendar.txt"), "hello").unwrap();
        fs::write(base.join("existing.txt"), "world").unwrap();

        let dir_item = FileItem {
            name: "sub".into(),
            path: base.join("sub"),
            is_dir: true,
            size_bytes: 0,
            modified_secs: 0,
        };
        let cal_txt = FileItem {
            name: "calendar.txt".into(),
            path: base.join("calendar.txt"),
            is_dir: false,
            size_bytes: 5,
            modified_secs: 0,
        };
        let pic = FileItem {
            name: "vacation.jpg".into(),
            path: base.join("vacation.jpg"),
            is_dir: false,
            size_bytes: 10,
            modified_secs: 0,
        };
        let vid = FileItem {
            name: "movie.mp4".into(),
            path: base.join("movie.mp4"),
            is_dir: false,
            size_bytes: 20,
            modified_secs: 0,
        };
        assert_eq!(icon_for_file(&dir_item), IconKind::Folder);
        assert_eq!(icon_for_file(&cal_txt), IconKind::FileDoc);
        assert_eq!(icon_for_file(&pic), IconKind::Preview);
        assert_eq!(icon_for_file(&vid), IconKind::Player);

        let mut app = FilesApp::new(false);
        app.navigate_dir(base.clone());
        assert_eq!(app.entries.len(), 3);

        // Right-clicking tile #1 selects tile #1 even if tile #0 was selected (opens menu on release)
        app.selected_idx = Some(0);
        // Content starts at x=236, y=84; tile 1 in an 828x520 grid sits at x~410, y~120
        assert!(app.on_viewport_press(410.0, 120.0, 0x111, 828.0, 520.0));
        assert!(app.on_viewport_release(410.0, 120.0, 0x111, 828.0, 520.0));
        assert_eq!(app.selected_idx, Some(1));
        assert!(app.context_menu.is_some());

        // Cut + paste into same directory is a safe no-op (no duplicate "calendar (1).txt")
        app.clipboard = Some(ClipboardOp::Cut(vec![base.join("calendar.txt")]));
        app.paste_clipboard();
        assert!(base.join("calendar.txt").exists());
        assert!(!base.join("calendar (1).txt").exists());
        assert!(app.clipboard.is_none());

        // Colliding rename keeps renaming text intact instead of clearing it
        app.renaming = Some((base.join("calendar.txt"), "existing.txt".into()));
        app.commit_rename();
        assert!(app.renaming.is_some());

        // Empty-area left click in grid mode clears selection
        assert!(app.on_viewport_press(400.0, 420.0, 0x110, 828.0, 520.0));
        assert_eq!(app.selected_idx, None);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn context_menu_and_background_zip_unzip_work_end_to_end() {
        let base = std::env::temp_dir().join("rage_files_zip_ui_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("docs")).unwrap();
        fs::write(base.join("docs/readme.txt"), b"rage zip payload").unwrap();

        let mut app = FilesApp::new(false);
        app.navigate_dir(base.clone());
        app.selected_idx = app.entries.iter().position(|e| e.name == "docs");
        assert!(app.selected_idx.is_some());

        let menu_for_dir: Vec<String> = app
            .context_menu_items()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(menu_for_dir.contains(&"Compress to ZIP".to_string()));
        assert!(!menu_for_dir.contains(&"Extract Here".to_string()));
        assert!(!menu_for_dir.contains(&"New Folder".to_string()));
        assert!(!menu_for_dir.contains(&"New File".to_string()));

        // Empty-space context menu keeps New Folder / New File
        let saved_sel = app.selected_idx;
        app.clear_selection();
        let menu_empty: Vec<String> = app
            .context_menu_items()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(menu_empty.contains(&"New Folder".to_string()));
        assert!(menu_empty.contains(&"New File".to_string()));
        if let Some(idx) = saved_sel {
            app.select_single(idx);
        }

        // Start compressing `docs` in background and poll until finished
        app.start_compress_selected();
        let start = std::time::Instant::now();
        while app.archive_job.is_some() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.poll_archive_job();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.archive_job.is_none());
        assert!(base.join("docs.zip").is_file());
        assert_eq!(
            app.selected_item().map(|i| i.name.as_str()),
            Some("docs.zip")
        );

        let menu_for_zip: Vec<String> = app
            .context_menu_items()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(menu_for_zip.contains(&"Extract Here".to_string()));
        assert!(menu_for_zip.contains(&"Compress to ZIP".to_string()));

        // Double-click / open archive triggers extraction beside itself as `docs (1)`
        let zip_item = app.selected_item().cloned().unwrap();
        app.open_item(zip_item);
        let start = std::time::Instant::now();
        while app.archive_job.is_some() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.poll_archive_job();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.archive_job.is_none());
        assert_eq!(
            fs::read(base.join("docs (1)/readme.txt")).unwrap(),
            b"rage zip payload"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_and_runs_elf_binaries_and_scripts() {
        let base = std::env::temp_dir().join("rage_files_bin_launch_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let elf_path = base.join("my_app");
        fs::write(&elf_path, b"\x7fELF\x02\x01\x01\x00").unwrap();
        let mut perms = fs::metadata(&elf_path).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&elf_path, perms).unwrap();

        let so_path = base.join("libhelper.so.1");
        fs::write(&so_path, b"\x7fELF\x02\x01\x01\x00").unwrap();

        let script_out = base.join("out.txt");
        let script_path = base.join("run.sh");
        fs::write(&script_path, "#!/bin/sh\necho ok > out.txt\n").unwrap();

        assert!(is_runnable_binary(&elf_path));
        assert!(!is_runnable_binary(&so_path));
        assert!(is_shebang_script(&script_path));
        assert!(!has_exec_bit(&elf_path));

        let elf_item = FileItem {
            name: "my_app".into(),
            path: elf_path.clone(),
            is_dir: false,
            size_bytes: 8,
            modified_secs: 0,
        };
        assert_eq!(icon_for_file(&elf_item), IconKind::Launcher);

        let mut app = FilesApp::new(false);
        app.navigate_dir(base.clone());
        app.selected_idx = app.entries.iter().position(|e| e.name == "my_app");
        let menu: Vec<String> = app
            .context_menu_items()
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(menu.contains(&"Run".to_string()));
        assert!(menu.contains(&"Make Executable".to_string()));

        make_executable(&elf_path).unwrap();
        assert!(has_exec_bit(&elf_path));

        launch_executable(&script_path).unwrap();
        let start = std::time::Instant::now();
        while !script_out.exists() && start.elapsed() < std::time::Duration::from_secs(2) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::read_to_string(&script_out).unwrap().trim(), "ok");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cli_path_opens_directory_or_selects_file() {
        let base = std::env::temp_dir().join("rage_files_cli_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("target.txt"), "data").unwrap();

        let dir_app = FilesApp::open(false, Some(base.join("sub")));
        assert_eq!(dir_app.current_dir, fs::canonicalize(base.join("sub")).unwrap());
        assert_eq!(dir_app.selected_count(), 0);

        let file_app = FilesApp::open(false, Some(base.join("target.txt")));
        assert_eq!(file_app.current_dir, fs::canonicalize(&base).unwrap());
        assert_eq!(file_app.selected_item().map(|i| i.name.as_str()), Some("target.txt"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sorting_and_size_and_modified_formatting() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(2_147_483_648), "2.0 GB");
        assert_eq!(format_size(2_199_023_255_552), "2.0 TB");
        assert_eq!(format_modified(0), "—");
        assert_eq!(format_modified(1_700_000_000), "2023-11-14 22:13");
        assert_eq!(format_permissions(0o100755), "rwxr-xr-x (0755)");

        let mut items = vec![
            FileItem { name: "small.txt".into(), path: PathBuf::from("small.txt"), is_dir: false, size_bytes: 10, modified_secs: 100 },
            FileItem { name: "folder".into(), path: PathBuf::from("folder"), is_dir: true, size_bytes: 0, modified_secs: 50 },
            FileItem { name: "big.bin".into(), path: PathBuf::from("big.bin"), is_dir: false, size_bytes: 5000, modified_secs: 200 },
        ];
        sort_file_items(&mut items, SortField::Size, false);
        assert_eq!(items[0].name, "folder");
        assert_eq!(items[1].name, "big.bin");
        assert_eq!(items[2].name, "small.txt");

        sort_file_items(&mut items, SortField::Modified, true);
        assert_eq!(items[0].name, "folder");
        assert_eq!(items[1].name, "small.txt");
        assert_eq!(items[2].name, "big.bin");
    }

    #[test]
    fn multi_selection_batch_duplicate_and_permanent_delete() {
        let base = std::env::temp_dir().join("rage_files_batch_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.txt"), "1").unwrap();
        fs::write(base.join("b.txt"), "2").unwrap();

        let mut app = FilesApp::open(false, Some(base.clone()));
        app.select_all();
        assert_eq!(app.selected_count(), 2);

        // Context menu disables Rename when multiple items are selected
        let ctx = app.context_menu_items();
        assert!(ctx.iter().any(|(l, _)| l == "~Rename"));

        // Batch duplicate creates copies for both files in background
        app.duplicate_selected();
        finish_file_op(&mut app);
        assert!(base.join("a (1).txt").is_file());
        assert!(base.join("b (1).txt").is_file());

        // Shift+Delete confirms permanent deletion of all selected items
        app.select_all();
        assert!(app.on_shortcut_key_ex(Keysym::Delete, false, true, None));
        assert!(app.confirm_delete_permanent);
        app.on_action(WidgetAction {
            id: "confirm_delete_perm".into(),
            value: ActionValue::Bool(true),
        });
        assert!(!app.confirm_delete_permanent);
        assert!(app.entries.is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn keyboard_navigation_path_bar_and_properties_toggle() {
        let base = std::env::temp_dir().join("rage_files_nav_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("dir_one")).unwrap();
        let script = base.join("hello.sh");
        fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();

        let mut app = FilesApp::open(false, Some(base.clone()));
        assert!(app.on_shortcut_key_ex(Keysym::Down, false, false, None));
        assert_eq!(app.selected_idx, Some(0));
        assert!(app.on_shortcut_key_ex(Keysym::Right, false, false, None));
        assert_eq!(app.selected_idx, Some(1));

        // Standalone PropertiesApp reads target metadata and toggles +x bit
        assert_eq!(app.properties_target_path(), fs::canonicalize(&script).unwrap());
        let mut props = PropertiesApp::new(script.clone());
        assert!(!props.is_exec);
        props.on_action(WidgetAction {
            id: "props_exec".into(),
            value: ActionValue::Bool(true),
        });
        assert!(props.is_exec);
        assert!(has_exec_bit(&script));

        // Ctrl+L path bar navigation into sub-folder
        assert!(app.on_shortcut_key_ex(Keysym::l, true, false, None));
        assert!(app.path_bar.is_some());
        let sub_str = base.join("dir_one").display().to_string();
        app.path_bar = Some(sub_str);
        app.on_text_input("path_input", KeyInput::Enter);
        assert_eq!(app.current_dir, fs::canonicalize(base.join("dir_one")).unwrap());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn marquee_drag_selection_and_breadcrumb_widths() {
        let base = std::env::temp_dir().join("rage_files_marquee_test");
        let _ = fs::remove_dir_all(&base);
        let deep = base.join("Downloads");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("alpha.txt"), "1").unwrap();
        fs::write(deep.join("beta.txt"), "2").unwrap();

        let mut app = FilesApp::open(false, Some(deep.clone()));
        assert_eq!(app.entries.len(), 2);

        // Holding RMB and dragging across tile 0 and tile 1 selects both without opening context menu
        assert!(app.on_viewport_press(250.0, 100.0, 0x111, 828.0, 520.0));
        assert!(app.on_viewport_motion(420.0, 130.0, 828.0, 520.0));
        assert_eq!(app.selected_count(), 2);
        assert!(app.on_viewport_release(420.0, 130.0, 0x111, 828.0, 520.0));
        assert!(app.context_menu.is_none());
        assert_eq!(app.selected_count(), 2);

        // LMB drag from empty space across tile 0 & tile 1 selects both
        assert!(app.on_viewport_press(400.0, 420.0, 0x110, 828.0, 520.0));
        assert_eq!(app.selected_count(), 0);
        assert!(app.on_viewport_motion(250.0, 110.0, 828.0, 520.0));
        assert_eq!(app.selected_count(), 2);
        assert!(app.on_viewport_release(250.0, 110.0, 0x110, 828.0, 520.0));

        // Breadcrumb button width covers label text without elision
        let ctx = UiContext {
            width: 828.0,
            height: 520.0,
            titlebar_height: 40.0,
            titlebar_left_inset: 80.0,
            titlebar_right_inset: 16.0,
        };
        let widgets = app.view(&ctx);
        let crumb_btn = widgets
            .iter()
            .find_map(|w| match w {
                Widget::Button { rect, label, .. } if label == "Downloads" => Some(*rect),
                _ => None,
            })
            .expect("Downloads breadcrumb button should be visible");
        let text_w = app.measure_fonts.measure_width("Downloads", 12.5);
        assert!(
            crumb_btn.w - 14.0 >= text_w,
            "breadcrumb width {} leaves {} < text width {}",
            crumb_btn.w,
            crumb_btn.w - 14.0,
            text_w
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn bookmarks_and_sectioned_sidebar_entries() {
        let base = std::env::temp_dir().join("rage_files_bookmarks_test");
        let _ = fs::remove_dir_all(&base);
        let proj = base.join("MyProject");
        fs::create_dir_all(&proj).unwrap();

        let cfg = base.join("files_bookmarks.txt");
        save_bookmarks_to(&cfg, &[proj.clone(), base.join("missing_dir")]);
        let loaded = load_bookmarks_from(&cfg);
        assert_eq!(loaded, vec![proj.clone()]);

        let mut app = FilesApp::open(false, Some(proj.clone()));
        app.bookmarks = loaded;
        app.sync_sidebar_idx();
        let items = app.sidebar_widget_items();
        assert_eq!(items[0].0, "##FAVORITES");
        assert!(items.iter().any(|(lbl, _)| lbl == "MyProject"));
        assert!(items.iter().any(|(lbl, _)| lbl == "##LOCATIONS"));
        assert!(items.iter().any(|(lbl, _)| lbl == "Root (/)"));
        assert_ne!(app.sidebar_idx, usize::MAX);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn background_copy_move_and_undo_stack() {
        let base = std::env::temp_dir().join("rage_files_bg_undo_test");
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let dst_dir = base.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("note.txt"), b"hello undo").unwrap();

        let mut app = FilesApp::open(false, Some(src_dir.clone()));
        app.select_single(0);
        // Test rename + Ctrl+Z undo rename
        app.renaming = Some((src_dir.join("note.txt"), "renamed.txt".into()));
        app.commit_rename();
        assert!(src_dir.join("renamed.txt").is_file());
        assert!(app.on_shortcut_key_ex(Keysym::z, true, false, None));
        assert!(src_dir.join("note.txt").is_file());
        assert!(!src_dir.join("renamed.txt").is_file());

        // Test background move (cut + paste into dst) + Ctrl+Z undo move back to src
        app.select_single(0);
        app.clipboard = Some(ClipboardOp::Cut(vec![src_dir.join("note.txt")]));
        app.navigate_dir(dst_dir.clone());
        app.paste_clipboard();
        finish_file_op(&mut app);
        assert!(dst_dir.join("note.txt").is_file());
        assert!(!src_dir.join("note.txt").exists());

        assert!(app.on_shortcut_key_ex(Keysym::z, true, false, None));
        assert!(src_dir.join("note.txt").is_file());
        assert!(!dst_dir.join("note.txt").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cross_window_clipboard_file_roundtrip() {
        let base = std::env::temp_dir().join("rage_files_clip_ipc_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let f1 = base.join("one.txt");
        let f2 = base.join("two.txt");
        fs::write(&f1, "1").unwrap();
        fs::write(&f2, "2").unwrap();

        let clip_file = base.join("clipboard.state");
        write_shared_file_clipboard_to(&clip_file, &[f1.clone(), f2.clone()], true);
        let read = read_shared_file_clipboard_from(&clip_file).expect("shared clipboard should parse");
        match read {
            ClipboardOp::Cut(paths) => assert_eq!(paths, vec![f1, f2]),
            _ => panic!("expected Cut operation"),
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn tabs_open_switch_and_close_preserve_state() {
        let base = std::env::temp_dir().join("rage_files_tabs_test");
        let _ = fs::remove_dir_all(&base);
        let dir_a = base.join("alpha");
        let dir_b = base.join("beta");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::write(dir_a.join("a.txt"), "a").unwrap();
        fs::write(dir_b.join("b.txt"), "b").unwrap();

        let mut app = FilesApp::open(false, Some(dir_a.clone()));
        assert_eq!(app.tabs.len(), 1);
        app.open_new_tab(dir_b.clone());
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
        assert_eq!(app.current_dir, dir_b);
        assert!(app.entries.iter().any(|e| e.name == "b.txt"));

        assert!(app.on_shortcut_key_ex(Keysym::Tab, true, false, None));
        assert_eq!(app.active_tab, 0);
        assert_eq!(app.current_dir, dir_a);
        assert!(app.entries.iter().any(|e| e.name == "a.txt"));

        app.close_tab(0);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active_tab, 0);
        assert_eq!(app.current_dir, dir_b);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn quick_preview_and_thumbnail_cache_load_files() {
        let base = std::env::temp_dir().join("rage_files_quick_preview_thumbs_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let txt_path = base.join("readme.rs");
        fs::write(&txt_path, "fn main() {}\n// line two\n").unwrap();

        let png_path = base.join("sample.png");
        let rgba = [255u8, 80, 40, 255].repeat(16);
        rage_ui::save_rgba_png(&png_path, 4, 4, &rgba, false).unwrap();

        let mut app = FilesApp::open(false, Some(base.clone()));
        let txt_idx = app.entries.iter().position(|e| e.name == "readme.rs").unwrap();
        app.select_single(txt_idx);
        assert!(app.on_shortcut_key_ex(Keysym::space, false, false, None));
        match &app.quick_preview.as_ref().expect("quick preview opened").content {
            thumbs::QuickPreviewContent::Text(lines) => {
                assert!(lines.iter().any(|l| l.contains("fn main()")));
            }
            _ => panic!("expected text preview"),
        }
        // Pressing Escape dismisses Quick Preview.
        assert!(app.on_shortcut_key_ex(Keysym::Escape, false, false, None));
        assert!(app.quick_preview.is_none());

        assert!(thumbs::is_thumbnail_image(&png_path));
        let mut cache = thumbs::ThumbnailCache::new();
        assert!(cache.request_or_get(&png_path, 123).is_none());
        let start = std::time::Instant::now();
        let mut decoded = None;
        while start.elapsed() < std::time::Duration::from_secs(3) {
            cache.poll();
            if let Some(img) = cache.request_or_get(&png_path, 123) {
                decoded = Some(img);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        let img = decoded.expect("async thumbnail should finish decoding");
        assert!(img.width > 0 && img.height > 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn drag_and_drop_moves_and_copies_into_folder() {
        let base = std::env::temp_dir().join("rage_files_dnd_test");
        let _ = fs::remove_dir_all(&base);
        let folder = base.join("target_dir");
        fs::create_dir_all(&folder).unwrap();
        let doc = base.join("dragged.txt");
        fs::write(&doc, b"drag payload").unwrap();

        let mut app = FilesApp::open(false, Some(base.clone()));
        // Drop onto folder (move by default when Ctrl is released).
        app.ctrl_down = false;
        app.execute_item_drop(
            vec![doc.clone()],
            DropTarget::Folder {
                dir: folder.clone(),
                rect: Rect::new(0.0, 0.0, 80.0, 80.0),
                label: "target_dir".into(),
            },
        );
        finish_file_op(&mut app);
        assert!(!doc.exists());
        assert!(folder.join("dragged.txt").is_file());

        // Drop from subfolder back into base while Ctrl is held -> copy.
        app.navigate_dir(folder.clone());
        app.ctrl_down = true;
        app.execute_item_drop(
            vec![folder.join("dragged.txt")],
            DropTarget::Folder {
                dir: base.clone(),
                rect: Rect::new(0.0, 0.0, 80.0, 80.0),
                label: "base".into(),
            },
        );
        finish_file_op(&mut app);
        assert!(folder.join("dragged.txt").is_file());
        assert!(base.join("dragged.txt").is_file());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn picker_filters_extensions_and_confirms_paths() {
        let base = std::env::temp_dir().join("rage_files_picker_test");
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let img = base.join("photo.png");
        let note = base.join("notes.txt");
        fs::write(&img, b"png").unwrap();
        fs::write(&note, b"txt").unwrap();

        let filtered = picker::filter_picker_items(
            read_directory_sorted_opts(&base, "", false),
            &["png".into()],
        );
        assert!(filtered.iter().any(|i| i.is_dir && i.name == "sub"));
        assert!(filtered.iter().any(|i| !i.is_dir && i.name == "photo.png"));
        assert!(!filtered.iter().any(|i| i.name == "notes.txt"));

        let out = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut save_picker = picker::FilePickerApp::new(
            picker::PickerMode::Save,
            Some(base.clone()),
            Some("draft.md".into()),
            None,
            None,
            out.clone(),
        );
        save_picker.confirm();
        assert_eq!(out.lock().unwrap().as_ref(), Some(&base.join("draft.md")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn hover_motion_needs_redraw_tracks_only_list_row_changes() {
        let base = std::env::temp_dir().join("rage_files_hover_redraw_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.txt"), "a").unwrap();
        fs::write(base.join("b.txt"), "b").unwrap();

        let mut app = FilesApp::open(false, Some(base.clone()));
        assert!(!app.list_mode);
        assert!(!app.hover_motion_needs_redraw(300.0, 140.0, 828.0, 520.0));
        assert!(!app.hover_motion_needs_redraw(320.0, 150.0, 828.0, 520.0));

        app.list_mode = true;
        let (_, content_x, _content_w, grid_y, _) = app.content_layout(828.0, 520.0);
        let row0_y = grid_y + 38.0;
        let row1_y = row0_y + 28.0;
        assert!(app.hover_motion_needs_redraw(content_x + 40.0, row0_y, 828.0, 520.0));
        assert!(!app.hover_motion_needs_redraw(content_x + 60.0, row0_y + 2.0, 828.0, 520.0));
        assert!(app.hover_motion_needs_redraw(content_x + 40.0, row1_y, 828.0, 520.0));
        assert!(app.hover_motion_needs_redraw(10.0, 10.0, 828.0, 520.0));
        assert!(!app.hover_motion_needs_redraw(12.0, 12.0, 828.0, 520.0));

        let _ = fs::remove_dir_all(&base);
    }
}
