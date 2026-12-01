//! RageOS File Manager (`rage-files`), supporting grid/list views, history, search, and Trash.

use std::{
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

use rage_sys::{
    archive::{compress_to_zip, extract_archive, is_archive_path, ArchiveError, ArchiveProgress},
    trash::{empty_trash, list_trash, move_to_trash, restore_from_trash, TrashEntry},
};
use rage_theme::{Color, RageTheme};
use rage_ui::{
    apply_theme_snapshot, draw_glyph_icon, draw_squircle_icon, run_app, ActionValue, Canvas,
    FontCache, IconKind, KeyInput, Keysym, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction,
    Widget, WidgetAction,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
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
            })
        })
        .collect();

    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone)]
enum ClipboardOp {
    Copy(PathBuf),
    Cut(PathBuf),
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
        "png" | "jpg" | "jpeg" | "webp" | "svg" | "bmp" | "gif" => "rage-preview",
        "mp4" | "mkv" | "webm" | "avi" | "mp3" | "wav" | "flac" | "ogg" => "rage-player",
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

struct ArchiveJob {
    op_label: &'static str,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<ArchiveEvent>,
    progress: f32,
    pct: u8,
    current_entry: String,
    target_dir: PathBuf,
}

struct FilesApp {
    theme: RageTheme,
    sidebar_idx: usize,
    current_dir: PathBuf,
    history: Vec<PathBuf>,
    history_pos: usize,
    in_trash: bool,
    list_mode: bool,
    show_hidden: bool,
    search: String,
    entries: Vec<FileItem>,
    trash_entries: Vec<TrashEntry>,
    selected_idx: Option<usize>,
    clipboard: Option<ClipboardOp>,
    renaming: Option<(PathBuf, String)>,
    pending_focus_input: Option<String>,
    context_menu: Option<(f32, f32)>,
    scroll_row: usize,
    scroll_accum: f32,
    last_view_size: (f32, f32),
    archive_job: Option<ArchiveJob>,
    confirm_empty_trash: bool,
    status: String,
}

impl FilesApp {
    fn new(start_in_trash: bool) -> Self {
        let place = if start_in_trash {
            ViewPlace::Trash
        } else {
            ViewPlace::Home
        };
        let sidebar_idx = ViewPlace::ALL.iter().position(|p| *p == place).unwrap_or(0);
        let current_dir = place.resolve_path();
        let mut app = Self {
            theme: RageTheme::default(),
            sidebar_idx,
            current_dir: current_dir.clone(),
            history: vec![current_dir],
            history_pos: 0,
            in_trash: start_in_trash,
            list_mode: false,
            show_hidden: false,
            search: String::new(),
            entries: Vec::new(),
            trash_entries: Vec::new(),
            selected_idx: None,
            clipboard: None,
            renaming: None,
            pending_focus_input: None,
            context_menu: None,
            scroll_row: 0,
            scroll_accum: 0.0,
            last_view_size: (828.0, 520.0),
            archive_job: None,
            confirm_empty_trash: false,
            status: String::new(),
        };
        app.reload();
        app
    }

    fn request_empty_trash(&mut self) {
        if self.entries.is_empty() {
            self.status = "Trash is already empty".into();
        } else {
            self.confirm_empty_trash = true;
        }
    }

    fn selected_item(&self) -> Option<&FileItem> {
        self.selected_idx.and_then(|i| self.entries.get(i))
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
                self.reload();
                self.status = format!("Created folder: {name}");
            }
            Err(e) => self.status = format!("Create folder failed: {e}"),
        }
    }

    fn paste_clipboard(&mut self) {
        if self.in_trash {
            return;
        }
        let Some(op) = self.clipboard.clone() else {
            return;
        };
        let (src, is_cut) = match op {
            ClipboardOp::Copy(p) => (p, false),
            ClipboardOp::Cut(p) => (p, true),
        };
        let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if is_cut && src.parent() == Some(self.current_dir.as_path()) {
            self.clipboard = None;
            self.status = format!("{name} is already in this folder");
            return;
        }
        let dst = unique_dest_path(&self.current_dir, name);
        let res = if is_cut {
            fs::rename(&src, &dst).or_else(|_| {
                copy_path_recursive(&src, &dst)?;
                let meta = fs::symlink_metadata(&src)?;
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    fs::remove_dir_all(&src)
                } else {
                    fs::remove_file(&src)
                }
            })
        } else {
            copy_path_recursive(&src, &dst)
        };
        match res {
            Ok(()) => {
                if is_cut {
                    self.clipboard = None;
                }
                self.reload();
                self.status = format!(
                    "{}: {}",
                    if is_cut { "Moved" } else { "Copied" },
                    dst.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                );
            }
            Err(e) => self.status = format!("Paste failed: {e}"),
        }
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
                    self.reload();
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
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        match move_to_trash(&item.path) {
            Ok(_) => {
                self.reload();
                self.status = format!("Moved {} to Trash", item.name);
            }
            Err(e) => {
                self.status = format!("Move to Trash failed: {e}");
            }
        }
    }

    fn restore_selected_trash_item(&mut self) {
        if !self.in_trash {
            return;
        }
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        let Some(entry) = self
            .trash_entries
            .iter()
            .find(|e| e.file_path == item.path)
            .cloned()
        else {
            self.status = "Trash metadata not found".into();
            return;
        };
        match restore_from_trash(&entry) {
            Ok(restored_to) => {
                self.reload();
                self.status = format!("Restored to {}", restored_to.display());
            }
            Err(e) => self.status = format!("Restore failed: {e}"),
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
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        let dest_dir = self.current_dir.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.status = format!("Compressing {}...", item.name);
        self.archive_job = Some(ArchiveJob {
            op_label: "Compressing",
            cancel,
            rx,
            progress: 0.0,
            pct: 0,
            current_entry: item.name.clone(),
            target_dir: dest_dir.clone(),
        });
        std::thread::spawn(move || {
            let res = compress_to_zip(&[item.path], &dest_dir, &cancel_bg, |p| {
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

    fn poll_archive_job(&mut self) {
        let mut finished: Option<(&'static str, PathBuf, Result<PathBuf, ArchiveError>)> = None;
        if let Some(job) = &mut self.archive_job {
            while let Ok(ev) = job.rx.try_recv() {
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
            self.archive_job = None;
            match res {
                Ok(out_path) => {
                    if !self.in_trash && self.current_dir == target_dir {
                        self.reload();
                        if let Some(idx) = self.entries.iter().position(|e| e.path == out_path) {
                            self.selected_idx = Some(idx);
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
                }
                Err(ArchiveError::Canceled) => {
                    self.status = format!("{op_label} canceled");
                }
                Err(err) => {
                    self.status = format!("{op_label} failed: {err}");
                }
            }
        }
    }

    fn navigate_dir(&mut self, dir: PathBuf) {
        self.in_trash = false;
        self.renaming = None;
        self.context_menu = None;
        self.current_dir = dir.clone();
        if self.history_pos + 1 < self.history.len() {
            self.history.truncate(self.history_pos + 1);
        }
        self.history.push(dir);
        self.history_pos = self.history.len() - 1;
        self.sidebar_idx = ViewPlace::ALL
            .iter()
            .position(|p| p.resolve_path() == self.current_dir)
            .unwrap_or(usize::MAX);
        self.reload();
    }

    fn reload(&mut self) {
        self.selected_idx = None;
        self.context_menu = None;
        self.scroll_row = 0;
        self.scroll_accum = 0.0;
        if self.in_trash {
            let trash = list_trash().unwrap_or_default();
            self.entries = trash
                .iter()
                .map(|t| {
                    let meta = fs::symlink_metadata(&t.file_path).ok();
                    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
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
                    }
                })
                .collect();
            self.trash_entries = trash;
            self.status = format!("Trash — {} items", self.entries.len());
        } else {
            self.trash_entries.clear();
            self.entries =
                read_directory_sorted_opts(&self.current_dir, &self.search, self.show_hidden);
            self.status = format!(
                "{} — {} items",
                self.current_dir.display(),
                self.entries.len()
            );
        }
    }

    fn breadcrumbs(&self) -> String {
        if self.in_trash {
            return "Trash".into();
        }
        let parts: Vec<String> = self
            .current_dir
            .components()
            .filter_map(|c| match c {
                std::path::Component::RootDir => None,
                other => Some(other.as_os_str().to_string_lossy().into_owned()),
            })
            .collect();
        if parts.is_empty() {
            "/".into()
        } else {
            let tail: Vec<&str> = parts.iter().rev().take(3).map(String::as_str).collect();
            tail.into_iter().rev().collect::<Vec<_>>().join("  ›  ")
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
        let sidebar_w = 220.0;
        let top = self.theme.geometry.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (width - content_x - 16.0).max(240.0);
        let grid_y = top + 40.0;
        let grid_h = (height - grid_y - 32.0).max(120.0);
        if !self.list_mode {
            let (cols, _, _, visible_rows) = Self::grid_metrics(content_w, grid_h);
            self.entries.len().div_ceil(cols).saturating_sub(visible_rows)
        } else {
            let visible_rows = ((grid_h - 32.0) / 28.0).floor().max(1.0) as usize;
            self.entries.len().saturating_sub(visible_rows)
        }
    }

    fn hit_item_at(&self, px: f32, py: f32, width: f32, height: f32) -> Option<usize> {
        let sidebar_w = 220.0;
        let top = self.theme.geometry.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (width - content_x - 16.0).max(240.0);
        let grid_y = top + 40.0;
        let grid_h = (height - grid_y - 32.0).max(120.0);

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

    fn context_menu_items(&self) -> Vec<(String, bool)> {
        if self.in_trash {
            if self.selected_idx.is_some() {
                vec![
                    ("Restore".into(), false),
                    ("---".into(), false),
                    ("Empty Trash".into(), true),
                ]
            } else {
                vec![("Empty Trash".into(), true)]
            }
        } else if let Some(item) = self.selected_item() {
            let is_archive = !item.is_dir && is_archive_path(&item.path);
            let is_binary = !item.is_dir && is_runnable_binary(&item.path);
            let is_script = !item.is_dir && is_shebang_script(&item.path);
            let mut items = Vec::new();
            if is_binary || is_script {
                items.push(("Run".into(), false));
                if !has_exec_bit(&item.path) {
                    items.push(("Make Executable".into(), false));
                }
            }
            items.push(("Open".into(), false));
            if is_archive {
                items.push(("Extract Here".into(), false));
            }
            items.push(("Open in Terminal".into(), false));
            items.push(("---".into(), false));
            items.push(("New Folder".into(), false));
            items.push(("Copy".into(), false));
            items.push(("Cut".into(), false));
            if self.clipboard.is_some() {
                items.push(("Paste".into(), false));
            }
            items.push(("Rename".into(), false));
            items.push(("Compress to ZIP".into(), false));
            items.push(("---".into(), false));
            items.push(("Move to Trash".into(), true));
            items
        } else {
            let mut items = vec![("New Folder".into(), false)];
            if self.clipboard.is_some() {
                items.push(("Paste".into(), false));
            }
            items.push(("Open in Terminal".into(), false));
            items.push((
                if self.show_hidden {
                    "Hide Dotfiles".into()
                } else {
                    "Show Hidden Files".into()
                },
                false,
            ));
            items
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

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(220.0)
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn custom_animating(&self) -> bool {
        self.archive_job.is_some()
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.pending_focus_input.take()
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.poll_archive_job();
        self.last_view_size = (ctx.width, ctx.height);
        let sidebar_w = 220.0;
        let top = ctx.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (ctx.width - content_x - 16.0).max(240.0);

        let wide = content_w >= 480.0;
        let mut toolbar_specs: Vec<(&str, &str, f32, bool)> = Vec::new();
        if self.in_trash {
            if self.selected_idx.is_some() {
                toolbar_specs.push(("restore_trash", if wide { "Restore" } else { "Rest" }, if wide { 70.0 } else { 52.0 }, false));
            }
            toolbar_specs.push(("empty_trash", "Empty", if wide { 70.0 } else { 54.0 }, true));
        } else {
            toolbar_specs.push(("new_folder", if wide { "+ Folder" } else { "+" }, if wide { 72.0 } else { 36.0 }, false));
            toolbar_specs.push(("copy", if wide { "Copy" } else { "Cp" }, if wide { 52.0 } else { 36.0 }, false));
            if self.clipboard.is_some() {
                toolbar_specs.push(("paste", if wide { "Paste" } else { "Ps" }, if wide { 54.0 } else { 36.0 }, true));
            }
            toolbar_specs.push(("rename", if wide { "Rename" } else { "Ren" }, if wide { 64.0 } else { 42.0 }, self.renaming.is_some()));
            if self.archive_job.is_some() {
                toolbar_specs.push(("cancel_archive", if wide { "Cancel" } else { "Stop" }, if wide { 62.0 } else { 44.0 }, true));
            } else if let Some(item) = self.selected_item() {
                if !item.is_dir && is_runnable_binary(&item.path) {
                    toolbar_specs.push(("run_selected", "Run", if wide { 46.0 } else { 36.0 }, true));
                    toolbar_specs.push(("compress_selected", "Zip", if wide { 44.0 } else { 36.0 }, false));
                } else if !item.is_dir && is_archive_path(&item.path) {
                    toolbar_specs.push(("extract_selected", if wide { "Unzip" } else { "Ext" }, if wide { 56.0 } else { 38.0 }, true));
                } else {
                    toolbar_specs.push(("compress_selected", "Zip", if wide { 44.0 } else { 36.0 }, false));
                }
            }
            toolbar_specs.push(("up", "Up", if wide { 42.0 } else { 34.0 }, false));
            toolbar_specs.push(("trash_selected", if wide { "Trash" } else { "Tr" }, if wide { 58.0 } else { 36.0 }, false));
        }
        let gap_tb = 6.0;
        let btns_total_w: f32 = toolbar_specs.iter().map(|(_, _, w, _)| *w).sum::<f32>()
            + gap_tb * toolbar_specs.len() as f32;
        let search_w = (content_w - btns_total_w).max(70.0);

        let mut widgets = vec![
            Widget::NavigationButtons {
                rect: Rect::new(sidebar_w + 12.0, 6.0, 56.0, 28.0),
                id: "nav".into(),
                can_back: !self.in_trash && self.history_pos > 0,
                can_forward: !self.in_trash && self.history_pos + 1 < self.history.len(),
            },
            Widget::Label {
                rect: Rect::new(
                    sidebar_w + 78.0,
                    9.0,
                    (ctx.width - ctx.titlebar_right_inset - 122.0 - (sidebar_w + 86.0)).max(60.0),
                    22.0,
                ),
                text: self.breadcrumbs(),
                size: 13.0,
                secondary: false,
            },
            Widget::SegmentedControl {
                rect: Rect::new(
                    (ctx.width - ctx.titlebar_right_inset - 114.0).max(sidebar_w + 76.0),
                    6.0,
                    114.0,
                    28.0,
                ),
                id: "view_mode".into(),
                items: vec!["Grid".into(), "List".into()],
                selected: usize::from(self.list_mode),
            },
            Widget::SplitSidebar {
                rect: Rect::new(0.0, top, sidebar_w, (ctx.height - top - 8.0).max(180.0)),
                id: "places".into(),
                items: ViewPlace::ALL
                    .iter()
                    .map(|p| (p.label().into(), p.icon()))
                    .collect(),
                selected: self.sidebar_idx,
            },
            Widget::TextInput {
                rect: Rect::new(content_x, top, search_w, 30.0),
                id: if self.renaming.is_some() {
                    "rename_input"
                } else {
                    "search"
                }
                .into(),
                text: self
                    .renaming
                    .as_ref()
                    .map(|(_, s)| s.clone())
                    .unwrap_or_else(|| self.search.clone()),
                placeholder: if self.renaming.is_some() {
                    "New name (Enter to apply)..."
                } else {
                    "Search files..."
                }
                .into(),
            },
        ];

        let accent = self.theme.palette().accent;
        let mut bx = content_x + search_w + gap_tb;
        for (id, label, bw, primary) in toolbar_specs {
            let destructive = id == "empty_trash" || id == "cancel_archive";
            let tint = if primary && !destructive { Some(accent) } else { None };
            widgets.push(Widget::GlassButton {
                rect: Rect::new(bx, top, bw, 30.0),
                id: id.into(),
                label: label.into(),
                tint,
                icon: None,
                destructive,
                loading: false,
            });
            bx += bw + gap_tb;
        }

        let grid_y = top + 40.0;
        let grid_h = (ctx.height - grid_y - 32.0).max(120.0);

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
                    selected: self.selected_idx == Some(i),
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

        let status_w = if self.archive_job.is_some() {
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
        if let Some(job) = &self.archive_job {
            widgets.push(Widget::ProgressBar {
                rect: Rect::new(content_x + content_w - 176.0, ctx.height - 19.0, 166.0, 8.0),
                value: job.progress,
            });
        }
        if let Some((mx, my)) = self.context_menu {
            let menu_w = 176.0;
            let items = self.context_menu_items();
            let menu_h = 12.0
                + items
                    .iter()
                    .map(|(l, _)| if l == "---" { 9.0 } else { 28.0 })
                    .sum::<f32>();
            let x = mx.clamp(8.0, (ctx.width - menu_w - 8.0).max(8.0));
            let y = my.clamp(
                ctx.titlebar_height + 4.0,
                (ctx.height - menu_h - 8.0).max(ctx.titlebar_height + 4.0),
            );
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(x, y, menu_w, 0.0),
                id: "ctx_menu".into(),
                items,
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
        if !self.list_mode {
            return;
        }
        let palette = self.theme.palette();
        let sidebar_w = 220.0;
        let top = self.theme.geometry.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (width - content_x - 16.0).max(240.0) - 10.0;
        let grid_y = top + 40.0;
        let grid_h = (height - grid_y - 32.0).max(120.0);

        canvas.draw_text_bold(fonts, "Name", content_x + 36.0, grid_y + 19.0, 12.0, palette.text_secondary);
        canvas.draw_text_bold(
            fonts,
            "Type",
            content_x + content_w - 190.0,
            grid_y + 19.0,
            12.0,
            palette.text_secondary,
        );
        canvas.draw_text_bold(
            fonts,
            "Size",
            content_x + content_w - 92.0,
            grid_y + 19.0,
            12.0,
            palette.text_secondary,
        );
        canvas.fill_rounded_rect(content_x + 8.0, grid_y + 26.0, content_w - 16.0, 1.0, 0.0, palette.separator);

        let row_h = 28.0;
        let visible_rows = ((grid_h - 32.0) / row_h).floor().max(1.0) as usize;
        let white = Color::from_rgb_hex(0xFFFFFF);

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
            let sel = self.selected_idx == Some(i);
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
            let name = fonts.elide_text(&item.name, (content_w - 245.0).max(80.0), 12.5, false);
            canvas.draw_text(fonts, &name, row_r.x + 30.0, row_r.y + 18.0, 12.5, fg);
            canvas.draw_text(
                fonts,
                if item.is_dir {
                    "Folder"
                } else if is_runnable_binary(&item.path) {
                    "Application"
                } else if is_archive_path(&item.path) {
                    "Archive"
                } else {
                    "File"
                },
                content_x + content_w - 190.0,
                row_r.y + 18.0,
                12.0,
                sec_fg,
            );
            let sz_lbl = if item.is_dir {
                "—".into()
            } else {
                format_size(item.size_bytes)
            };
            canvas.draw_text_tabular(
                fonts,
                &sz_lbl,
                content_x + content_w - 92.0,
                row_r.y + 18.0,
                12.0,
                sec_fg,
                false,
            );
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        let sidebar_w = 220.0;
        let top = self.theme.geometry.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (width - content_x - 16.0).max(240.0);
        let grid_y = top + 40.0;
        let grid_h = (height - grid_y - 32.0).max(120.0);

        if button == 0x111 {
            if px >= content_x && py >= grid_y {
                self.selected_idx = self.hit_item_at(px, py, width, height);
                self.context_menu = Some((px, py));
                return true;
            }
            return false;
        }
        if !self.list_mode {
            if px >= content_x && px <= content_x + content_w && py >= grid_y && py <= grid_y + grid_h {
                self.selected_idx = None;
                return true;
            }
            return false;
        }
        if let Some(idx) = self.hit_item_at(px, py, width, height) {
            if let Some(item) = self.entries.get(idx).cloned() {
                if self.in_trash {
                    self.selected_idx = Some(idx);
                    self.status = format!("{} — in Trash (Restore or Empty Trash)", item.name);
                } else if self.selected_idx == Some(idx) {
                    self.open_item(item);
                } else {
                    self.selected_idx = Some(idx);
                    self.status = if item.is_dir {
                        item.path.display().to_string()
                    } else {
                        format!("{} — {}", item.path.display(), format_size(item.size_bytes))
                    };
                }
                return true;
            }
        } else if px >= content_x && px <= content_x + content_w - 10.0 && py >= grid_y + 30.0 && py <= grid_y + grid_h {
            self.selected_idx = None;
            return true;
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
        _shift: bool,
        focused_input: Option<&str>,
    ) -> bool {
        if sym == Keysym::Escape {
            if self.context_menu.take().is_some() {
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
            if !self.search.is_empty() {
                self.search.clear();
                self.reload();
                return true;
            }
        }
        if ctrl {
            if sym == Keysym::c || sym == Keysym::C {
                if let Some(item) = self.selected_item().cloned() {
                    self.clipboard = Some(ClipboardOp::Copy(item.path));
                    self.status = format!("Copied: {}", item.name);
                    return true;
                }
            }
            if sym == Keysym::x || sym == Keysym::X {
                if let Some(item) = self.selected_item().cloned() {
                    self.clipboard = Some(ClipboardOp::Cut(item.path));
                    self.status = format!("Cut: {}", item.name);
                    return true;
                }
            }
            if (sym == Keysym::v || sym == Keysym::V) && focused_input.is_none() {
                self.paste_clipboard();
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
        if sym == Keysym::Return && self.renaming.is_none() && !self.in_trash {
            if let Some(item) = self.selected_item().cloned() {
                self.open_item(item);
                return true;
            }
        }
        if sym == Keysym::BackSpace && !self.in_trash && self.renaming.is_none() && focused_input.is_none() {
            if let Some(parent) = self.current_dir.parent() {
                self.navigate_dir(parent.to_path_buf());
                return true;
            }
        }
        if sym == Keysym::F2 && !self.in_trash {
            if let Some(item) = self.selected_item().cloned() {
                self.renaming = Some((item.path, item.name));
                self.pending_focus_input = Some("rename_input".into());
                return true;
            }
        }
        if sym == Keysym::Delete && !self.in_trash && self.renaming.is_none() && focused_input.is_none() {
            self.trash_selected_item();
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
                self.sidebar_idx = ViewPlace::ALL
                    .iter()
                    .position(|p| p.resolve_path() == self.current_dir)
                    .unwrap_or(usize::MAX);
                self.reload();
            }
            ("nav", ActionValue::Index(1))
                if !self.in_trash && self.history_pos + 1 < self.history.len() =>
            {
                self.history_pos += 1;
                self.current_dir = self.history[self.history_pos].clone();
                self.sidebar_idx = ViewPlace::ALL
                    .iter()
                    .position(|p| p.resolve_path() == self.current_dir)
                    .unwrap_or(usize::MAX);
                self.reload();
            }
            ("places", ActionValue::Index(i)) => {
                if let Some(place) = ViewPlace::ALL.get(i).copied() {
                    self.sidebar_idx = i;
                    self.in_trash = place == ViewPlace::Trash;
                    self.renaming = None;
                    self.context_menu = None;
                    self.confirm_empty_trash = false;
                    let dir = place.resolve_path();
                    if !self.in_trash {
                        self.navigate_dir(dir);
                    } else {
                        self.current_dir = dir;
                        self.reload();
                    }
                }
            }
            ("ctx_menu", ActionValue::Bool(false)) => {
                self.context_menu = None;
            }
            ("ctx_menu", ActionValue::Index(i)) => {
                let label = self
                    .context_menu_items()
                    .get(i)
                    .map(|(l, _)| l.clone())
                    .unwrap_or_default();
                self.context_menu = None;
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
                                Ok(()) => self.status = format!("Marked {} as executable", item.name),
                                Err(err) => self.status = format!("chmod +x failed: {err}"),
                            }
                        }
                    }
                    "Open" => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.open_item(item);
                        }
                    }
                    "Extract Here" => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.start_extract(item.path);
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
                    "Copy" => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.clipboard = Some(ClipboardOp::Copy(item.path));
                            self.status = format!("Copied: {}", item.name);
                        }
                    }
                    "Cut" => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.clipboard = Some(ClipboardOp::Cut(item.path));
                            self.status = format!("Cut: {}", item.name);
                        }
                    }
                    "Paste" => self.paste_clipboard(),
                    "Rename" if !self.in_trash => {
                        if let Some(item) = self.selected_item().cloned() {
                            self.renaming = Some((item.path, item.name));
                            self.pending_focus_input = Some("rename_input".into());
                            self.status = "Type new name and press Enter".into();
                        }
                    }
                    "Compress to ZIP" => self.start_compress_selected(),
                    "Move to Trash" => self.trash_selected_item(),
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
            ("copy", ActionValue::Trigger) => {
                if let Some(item) = self.selected_item().cloned() {
                    self.clipboard = Some(ClipboardOp::Copy(item.path));
                    self.status = format!("Copied: {}", item.name);
                }
            }
            ("paste", ActionValue::Trigger) => {
                self.paste_clipboard();
            }
            ("rename", ActionValue::Trigger) if !self.in_trash => {
                if self.renaming.is_some() {
                    self.commit_rename();
                } else if let Some(item) = self.selected_item().cloned() {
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
            (id, ActionValue::Trigger) if id.starts_with("item_") => {
                if let Ok(idx) = id[5..].parse::<usize>() {
                    if let Some(item) = self.entries.get(idx).cloned() {
                        if self.in_trash {
                            self.selected_idx = Some(idx);
                            self.status = format!("{} — in Trash (Restore or Empty Trash)", item.name);
                        } else if self.selected_idx == Some(idx) {
                            self.open_item(item);
                        } else {
                            self.selected_idx = Some(idx);
                            self.status = if item.is_dir {
                                item.path.display().to_string()
                            } else {
                                format!("{} — {}", item.path.display(), format_size(item.size_bytes))
                            };
                        }
                    }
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let start_in_trash = std::env::args().any(|a| a == "--trash");
    run_app(FilesApp::new(start_in_trash), 828, 520)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        let cal_txt = FileItem {
            name: "calendar.txt".into(),
            path: base.join("calendar.txt"),
            is_dir: false,
            size_bytes: 5,
        };
        let pic = FileItem {
            name: "vacation.jpg".into(),
            path: base.join("vacation.jpg"),
            is_dir: false,
            size_bytes: 10,
        };
        let vid = FileItem {
            name: "movie.mp4".into(),
            path: base.join("movie.mp4"),
            is_dir: false,
            size_bytes: 20,
        };
        assert_eq!(icon_for_file(&dir_item), IconKind::Folder);
        assert_eq!(icon_for_file(&cal_txt), IconKind::FileDoc);
        assert_eq!(icon_for_file(&pic), IconKind::Preview);
        assert_eq!(icon_for_file(&vid), IconKind::Player);

        let mut app = FilesApp::new(false);
        app.navigate_dir(base.clone());
        assert_eq!(app.entries.len(), 3);

        // Right-clicking tile #1 selects tile #1 even if tile #0 was selected
        app.selected_idx = Some(0);
        // Content starts at x=236, y=84; tile 1 in an 828x520 grid sits at x~410, y~120
        assert!(app.on_viewport_press(410.0, 120.0, 0x111, 828.0, 520.0));
        assert_eq!(app.selected_idx, Some(1));
        assert!(app.context_menu.is_some());

        // Cut + paste into same directory is a safe no-op (no duplicate "calendar (1).txt")
        app.clipboard = Some(ClipboardOp::Cut(base.join("calendar.txt")));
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
}
