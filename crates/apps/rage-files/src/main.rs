//! RageOS File Manager (`rage-files`), supporting grid/list views, split view, tabs,
//! XDG thumbnails, Quick Preview, cross-window Wayland DnD, `inotify` watching, and Trash.

mod context_menu;
mod dnd;
mod input;
mod ops;
mod pane;
mod picker;
mod properties;
mod thumbs;
mod view;

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

use rage_sys::{
    archive::{
        compress_to_tar_gz, compress_to_tar_zst, compress_to_zip, extract_archive,
        extract_archive_to_subfolder, is_archive_path, ArchiveError,
    },
    fs_watch::DirWatcher,
    recent::{read_recent_files, record_recent_file},
    system_info::{
        mount_volume, query_fs_space, scan_mounted_volumes, scan_unmounted_volumes, FsSpaceInfo,
        MountedVolume, UnmountedVolume,
    },
    trash::{list_trash, move_to_trash, restore_from_trash, TrashEntry},
};
use rage_theme::RageTheme;
use rage_ui::{
    apply_theme_snapshot, clipboard_get_file_uris, clipboard_set, run_app, Canvas, FontCache,
    IconKind, KeyInput, Keysym, OutgoingDnd, RageApp, Rect, ThemeSnapshot, UiContext,
    UiInteraction, Widget, WidgetAction,
};

use dnd::{DropTarget, ItemDrag};
use ops::*;
use pane::*;
use properties::PropertiesApp;
use thumbs::{QuickPreviewState, ThumbnailCache};

type ContextMenuItems = Vec<(String, bool)>;
type FinishedFileOp = (
    FileOpKind,
    PathBuf,
    Vec<(PathBuf, PathBuf)>,
    Option<String>,
    bool,
);

fn execute_rename_pairs(pairs: &[(PathBuf, PathBuf)]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let active: Vec<(PathBuf, PathBuf)> = pairs
        .iter()
        .filter(|(s, d)| s != d)
        .cloned()
        .collect();
    if active.is_empty() {
        return Ok(Vec::new());
    }
    let src_set: std::collections::HashSet<&Path> =
        active.iter().map(|(s, _)| s.as_path()).collect();
    for (_, dst) in &active {
        if !src_set.contains(dst.as_path())
            && (dst.exists() || fs::symlink_metadata(dst).is_ok())
        {
            return Err(format!("Target already exists: {}", dst.display()));
        }
    }
    let pid = std::process::id();
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(active.len());
    for (idx, (src, dst)) in active.iter().enumerate() {
        let Some(parent) = src.parent() else {
            for (orig, tmp, _) in staged.into_iter().rev() {
                let _ = fs::rename(&tmp, &orig);
            }
            return Err("Invalid source path".into());
        };
        let mut seq = 0usize;
        let tmp = loop {
            let candidate = parent.join(format!(".rage_rename_tmp_{pid}_{idx}_{seq}"));
            if !candidate.exists() && fs::symlink_metadata(&candidate).is_err() {
                break candidate;
            }
            seq += 1;
        };
        if let Err(e) = fs::rename(src, &tmp) {
            for (orig, prev_tmp, _) in staged.into_iter().rev() {
                let _ = fs::rename(&prev_tmp, &orig);
            }
            return Err(format!("Rename failed for {}: {e}", src.display()));
        }
        staged.push((src.clone(), tmp, dst.clone()));
    }
    let mut moved: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(staged.len());
    for i in 0..staged.len() {
        let (ref src, ref tmp, ref dst) = staged[i];
        if let Err(e) = fs::rename(tmp, dst) {
            for (orig, prev_tmp, prev_dst) in moved.into_iter().rev() {
                let _ = fs::rename(&prev_dst, &prev_tmp);
                let _ = fs::rename(&prev_tmp, &orig);
            }
            for (orig, rem_tmp, _) in staged[i..].iter().rev() {
                let _ = fs::rename(rem_tmp, orig);
            }
            return Err(format!("Rename failed for {}: {e}", dst.display()));
        }
        moved.push((src.clone(), tmp.clone(), dst.clone()));
    }
    Ok(active)
}

pub(crate) struct FilesApp {
    pub(crate) theme: RageTheme,
    pub(crate) measure_fonts: FontCache,
    pub(crate) sidebar_idx: usize,
    pub(crate) bookmarks: Vec<PathBuf>,
    pub(crate) volumes: Vec<MountedVolume>,
    pub(crate) unmounted_volumes: Vec<UnmountedVolume>,
    pub(crate) volume_spaces: HashMap<PathBuf, FsSpaceInfo>,
    pub(crate) dir_space: Option<FsSpaceInfo>,
    pub(crate) last_volume_poll: Instant,
    pub(crate) sidebar_context_menu: Option<(f32, f32, SidebarEntry)>,
    pub(crate) tabs: Vec<TabState>,
    pub(crate) active_tab: usize,
    pub(crate) secondary_pane: Option<PaneState>,
    pub(crate) active_pane: usize,
    pub(crate) current_dir: PathBuf,
    pub(crate) history: Vec<PathBuf>,
    pub(crate) history_pos: usize,
    pub(crate) in_trash: bool,
    pub(crate) in_recent: bool,
    pub(crate) list_mode: bool,
    pub(crate) show_hidden: bool,
    pub(crate) sort_field: SortField,
    pub(crate) sort_asc: bool,
    pub(crate) search: String,
    pub(crate) search_recursive: bool,
    pub(crate) search_filter: SearchFilterKind,
    pub(crate) entries: Vec<FileItem>,
    pub(crate) trash_entries: Vec<TrashEntry>,
    pub(crate) selected_idx: Option<usize>,
    pub(crate) selected_indices: BTreeSet<usize>,
    pub(crate) drag_select: Option<DragSelect>,
    pub(crate) drag_base_selection: BTreeSet<usize>,
    pub(crate) item_drag: Option<ItemDrag>,
    pub(crate) pending_dnd_start: Option<OutgoingDnd>,
    pub(crate) external_dnd_target: Option<DropTarget>,
    pub(crate) last_pointer: (f32, f32),
    pub(crate) ctrl_down: bool,
    pub(crate) shift_down: bool,
    pub(crate) last_click: Option<(usize, Instant)>,
    pub(crate) clipboard: Option<ClipboardOp>,
    pub(crate) undo_stack: Vec<UndoAction>,
    pub(crate) redo_stack: Vec<UndoAction>,
    pub(crate) renaming: Option<(PathBuf, String)>,
    pub(crate) batch_rename: Option<BatchRenameState>,
    pub(crate) conflict_prompt: Option<ConflictPromptState>,
    pub(crate) open_with: Option<OpenWithState>,
    pub(crate) path_bar: Option<String>,
    pub(crate) pending_focus_input: Option<String>,
    pub(crate) context_menu: Option<(f32, f32, ContextMenuItems)>,
    pub(crate) last_hover_list_row: Option<usize>,
    pub(crate) scroll_row: usize,
    pub(crate) scroll_accum: f32,
    pub(crate) scrollbar_drag: bool,
    pub(crate) last_view_size: (f32, f32),
    pub(crate) archive_job: Option<ArchiveJob>,
    pub(crate) file_op_job: Option<FileOpJob>,
    pub(crate) file_op_queue: VecDeque<QueuedFileOp>,
    pub(crate) dir_load_job: Option<DirLoadJob>,
    pub(crate) dir_load_gen: u64,
    pub(crate) mount_job: Option<MountJob>,
    pub(crate) unmount_job: Option<UnmountJob>,
    pub(crate) bg_poll_in_flight: bool,
    pub(crate) bg_poll_rx: Option<mpsc::Receiver<BgPollResult>>,
    pub(crate) dir_watcher: Option<DirWatcher>,
    pub(crate) secondary_watcher: Option<DirWatcher>,
    pub(crate) thumbs: ThumbnailCache,
    pub(crate) quick_preview: Option<QuickPreviewState>,
    pub(crate) confirm_empty_trash: bool,
    pub(crate) confirm_delete_permanent: bool,
    pub(crate) confirm_run_executable: Option<PathBuf>,
    pub(crate) dir_fingerprint: Option<(i64, usize)>,
    pub(crate) last_dir_poll: Instant,
    pub(crate) typeahead_buf: String,
    pub(crate) typeahead_at: Instant,
    pub(crate) status: String,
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
                        .find(|p| {
                            !matches!(p, ViewPlace::Trash | ViewPlace::Recent)
                                && p.resolve_path() == start_dir
                        })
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
            in_recent: false,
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
            unmounted_volumes: Vec::new(),
            volume_spaces: HashMap::new(),
            dir_space: None,
            last_volume_poll: Instant::now() - Duration::from_millis(2850),
            sidebar_context_menu: None,
            tabs: vec![init_tab],
            active_tab: 0,
            secondary_pane: None,
            active_pane: 0,
            current_dir: start_dir.clone(),
            history: vec![start_dir],
            history_pos: 0,
            in_trash: start_in_trash,
            in_recent: false,
            list_mode: false,
            show_hidden: false,
            sort_field: SortField::Name,
            sort_asc: true,
            search: String::new(),
            search_recursive: false,
            search_filter: SearchFilterKind::All,
            entries: Vec::new(),
            trash_entries: Vec::new(),
            selected_idx: None,
            selected_indices: BTreeSet::new(),
            drag_select: None,
            drag_base_selection: BTreeSet::new(),
            item_drag: None,
            pending_dnd_start: None,
            external_dnd_target: None,
            last_pointer: (-1.0, -1.0),
            ctrl_down: false,
            shift_down: false,
            last_click: None,
            clipboard: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            renaming: None,
            batch_rename: None,
            conflict_prompt: None,
            open_with: None,
            path_bar: None,
            pending_focus_input: None,
            context_menu: None,
            last_hover_list_row: None,
            scroll_row: 0,
            scroll_accum: 0.0,
            scrollbar_drag: false,
            last_view_size: (828.0, 520.0),
            archive_job: None,
            file_op_job: None,
            file_op_queue: VecDeque::new(),
            dir_load_job: None,
            dir_load_gen: 0,
            mount_job: None,
            unmount_job: None,
            bg_poll_in_flight: false,
            bg_poll_rx: None,
            dir_watcher: DirWatcher::new().ok(),
            secondary_watcher: DirWatcher::new().ok(),
            thumbs: ThumbnailCache::new(),
            quick_preview: None,
            confirm_empty_trash: false,
            confirm_delete_permanent: false,
            confirm_run_executable: None,
            dir_fingerprint: None,
            last_dir_poll: Instant::now(),
            typeahead_buf: String::new(),
            typeahead_at: Instant::now() - Duration::from_secs(10),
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

    pub(crate) fn status_with_space(&self) -> String {
        if self.in_trash || self.in_recent || self.file_op_job.is_some() || self.archive_job.is_some() {
            return self.status.clone();
        }
        if let Some(space) = self.dir_space {
            if space.total_bytes > 0 && !self.status.contains("free") {
                return format!(
                    "{}   •   {} free of {}",
                    self.status,
                    format_size(space.available_bytes),
                    format_size(space.total_bytes)
                );
            }
        }
        self.status.clone()
    }

    pub(crate) fn build_sidebar_entries(&self) -> Vec<SidebarEntry> {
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
        for vol in &self.unmounted_volumes {
            out.push(SidebarEntry::UnmountedVolume(vol.clone()));
        }
        out
    }

    pub(crate) fn sidebar_widget_items(&self) -> Vec<(String, IconKind)> {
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
                SidebarEntry::UnmountedVolume(u) => (
                    format!("{} (Mount)", u.label),
                    if u.removable {
                        IconKind::DriveRemovable
                    } else {
                        IconKind::Disks
                    },
                ),
            })
            .collect()
    }

    pub(crate) fn sync_sidebar_idx(&mut self) {
        let entries = self.build_sidebar_entries();
        self.sidebar_idx = if self.in_trash {
            entries
                .iter()
                .position(|e| matches!(e, SidebarEntry::Place(ViewPlace::Trash)))
                .unwrap_or(usize::MAX)
        } else if self.in_recent {
            entries
                .iter()
                .position(|e| matches!(e, SidebarEntry::Place(ViewPlace::Recent)))
                .unwrap_or(usize::MAX)
        } else {
            entries
                .iter()
                .position(|e| match e {
                    SidebarEntry::Place(p) => {
                        !matches!(p, ViewPlace::Trash | ViewPlace::Recent)
                            && p.resolve_path() == self.current_dir
                    }
                    SidebarEntry::Bookmark(p) => *p == self.current_dir,
                    SidebarEntry::Root => self.current_dir == Path::new("/"),
                    SidebarEntry::Volume(v) => v.mount == self.current_dir,
                    SidebarEntry::UnmountedVolume(_) | SidebarEntry::Header(_) => false,
                })
                .unwrap_or(usize::MAX)
        };
    }

    pub(crate) fn pin_bookmark(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        if ViewPlace::ALL
            .iter()
            .any(|p| !matches!(p, ViewPlace::Trash | ViewPlace::Recent) && p.resolve_path() == dir)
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

    pub(crate) fn unpin_bookmark(&mut self, dir: &Path) {
        if let Some(pos) = self.bookmarks.iter().position(|p| p == dir) {
            self.bookmarks.remove(pos);
            save_bookmarks_to(&bookmarks_config_path(), &self.bookmarks);
            self.sync_sidebar_idx();
            self.status = "Removed bookmark from sidebar".into();
        }
    }

    pub(crate) fn request_empty_trash(&mut self) {
        if self.entries.is_empty() {
            self.status = "Trash is already empty".into();
        } else {
            self.confirm_empty_trash = true;
        }
    }

    pub(crate) fn is_selected(&self, idx: usize) -> bool {
        self.selected_indices.contains(&idx)
            || (self.selected_indices.is_empty() && self.selected_idx == Some(idx))
    }

    pub(crate) fn selected_count(&self) -> usize {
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

    pub(crate) fn selected_item(&self) -> Option<&FileItem> {
        self.selected_idx
            .filter(|&i| i < self.entries.len())
            .or_else(|| self.selected_indices.iter().next().copied().filter(|&i| i < self.entries.len()))
            .and_then(|i| self.entries.get(i))
    }

    pub(crate) fn selected_items(&self) -> Vec<FileItem> {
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

    pub(crate) fn select_single(&mut self, idx: usize) {
        self.selected_indices.clear();
        if idx < self.entries.len() {
            self.selected_indices.insert(idx);
            self.selected_idx = Some(idx);
        } else {
            self.selected_idx = None;
        }
    }

    pub(crate) fn toggle_select(&mut self, idx: usize) {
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

    pub(crate) fn select_range(&mut self, to: usize) {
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

    pub(crate) fn select_all(&mut self) {
        self.selected_indices = (0..self.entries.len()).collect();
        self.selected_idx = (!self.entries.is_empty()).then_some(0);
        self.update_selection_status();
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected_indices.clear();
        self.selected_idx = None;
        self.last_click = None;
    }

    pub(crate) fn update_selection_status(&mut self) {
        let items = self.selected_items();
        match items.len() {
            0 => {
                self.status = if self.in_trash {
                    format!("Trash — {} items", self.entries.len())
                } else if self.in_recent {
                    format!("Recent — {} items", self.entries.len())
                } else {
                    format!("{} — {} items", self.current_dir.display(), self.entries.len())
                };
            }
            1 => {
                let item = &items[0];
                if self.in_trash {
                    if let Some(ref orig) = item.trash_origin {
                        self.status = format!(
                            "{} — from {} ({})",
                            item.name,
                            orig.display(),
                            item.trash_deleted.as_deref().unwrap_or("")
                        );
                    } else {
                        self.status = format!("{} — in Trash (Restore or Empty Trash)", item.name);
                    }
                } else if let Some(ref target) = item.symlink_target {
                    let state = if item.is_broken_symlink { " [broken]" } else { "" };
                    self.status = format!("{} → {}{state}", item.name, target.display());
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

    pub(crate) fn ensure_selected_visible(&mut self) {
        let Some(idx) = self.selected_idx.filter(|&i| i < self.entries.len()) else {
            return;
        };
        let (w, h) = self.last_view_size;
        let pane = self.active_pane_rect(w, h);
        let (row, visible_rows) = if !self.list_mode {
            let (cols, _, _, vis) = Self::grid_metrics(pane.w, pane.h);
            (idx / cols.max(1), vis.max(1))
        } else {
            let vis = ((pane.h - 32.0) / 28.0).floor().max(1.0) as usize;
            (idx, vis)
        };
        if row < self.scroll_row {
            self.scroll_row = row;
        } else if row >= self.scroll_row + visible_rows {
            self.scroll_row = row + 1 - visible_rows;
        }
    }

    pub(crate) fn handle_item_click(&mut self, idx: usize) {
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

    pub(crate) fn set_sort(&mut self, field: SortField) {
        if self.sort_field == field {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_field = field;
            self.sort_asc = matches!(field, SortField::Name | SortField::Type);
        }
        self.reload_preserving_selection();
    }

    pub(crate) fn cycle_sort(&mut self) {
        let next = self.sort_field.next();
        self.sort_field = next;
        self.sort_asc = matches!(next, SortField::Name | SortField::Type);
        self.reload_preserving_selection();
    }

    pub(crate) fn push_undo(&mut self, act: UndoAction) {
        self.redo_stack.clear();
        self.undo_stack.push(act);
        if self.undo_stack.len() > 32 {
            self.undo_stack.remove(0);
        }
    }

    fn execute_undo_or_redo(&mut self, act: UndoAction, is_redo: bool) {
        let verb = if is_redo { "Redid" } else { "Undid" };
        let mut inverse: Option<UndoAction> = None;
        match act {
            UndoAction::Rename { old_path, new_path } => {
                match fs::rename(&new_path, &old_path) {
                    Ok(()) => {
                        inverse = Some(UndoAction::Rename {
                            old_path: new_path,
                            new_path: old_path.clone(),
                        });
                        self.reload();
                        if let Some(idx) = self.entries.iter().position(|e| e.path == old_path) {
                            self.select_single(idx);
                        }
                        self.status = format!(
                            "{verb} rename -> {}",
                            old_path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                        );
                    }
                    Err(e) => self.status = format!("Rename undo/redo failed: {e}"),
                }
            }
            UndoAction::BatchRename { pairs } => {
                let rev_pairs: Vec<(PathBuf, PathBuf)> =
                    pairs.into_iter().rev().map(|(old_p, new_p)| (new_p, old_p)).collect();
                match execute_rename_pairs(&rev_pairs) {
                    Ok(undone) => {
                        inverse = Some(UndoAction::BatchRename { pairs: undone.clone() });
                        self.reload_preserving_selection();
                        self.status = format!("{verb} batch rename ({} item(s))", undone.len());
                    }
                    Err(e) => self.status = format!("Batch rename undo/redo failed: {e}"),
                }
            }
            UndoAction::Move { pairs } => {
                let mut moved_pairs = Vec::new();
                for (orig, dst) in pairs.into_iter().rev() {
                    if !(dst.exists() || fs::symlink_metadata(&dst).is_ok()) || orig.exists() {
                        continue;
                    }
                    let res = fs::rename(&dst, &orig).or_else(|_| {
                        copy_path_recursive(&dst, &orig)?;
                        remove_existing_path(&dst).map_err(std::io::Error::other)
                    });
                    if res.is_ok() {
                        moved_pairs.push((dst, orig));
                    }
                }
                if !moved_pairs.is_empty() {
                    inverse = Some(UndoAction::Move { pairs: moved_pairs.clone() });
                }
                self.reload_preserving_selection();
                self.status = format!("{verb} move ({} item(s))", moved_pairs.len());
            }
            UndoAction::Trash { trash_paths } => {
                let trash = list_trash().unwrap_or_default();
                let mut restored_origs = Vec::new();
                for tp in trash_paths {
                    if let Some(entry) = trash.iter().find(|e| e.file_path == tp) {
                        if let Ok(orig) = restore_from_trash(entry) {
                            restored_origs.push(orig);
                        }
                    }
                }
                let n = restored_origs.len();
                if !restored_origs.is_empty() {
                    inverse = Some(UndoAction::Restore {
                        orig_paths: restored_origs,
                    });
                }
                self.reload_preserving_selection();
                self.status = format!("Restored {n} item(s) ({verb})");
            }
            UndoAction::Restore { orig_paths } => {
                let mut trash_paths = Vec::new();
                for p in orig_paths {
                    if let Ok(entry) = move_to_trash(&p) {
                        trash_paths.push(entry.file_path);
                    }
                }
                let n = trash_paths.len();
                if !trash_paths.is_empty() {
                    inverse = Some(UndoAction::Trash { trash_paths });
                }
                self.reload_preserving_selection();
                self.status = format!("{verb} move to Trash ({n} item(s))");
            }
            UndoAction::Created { paths } => {
                let mut trash_paths = Vec::new();
                for p in paths {
                    if p.exists() || fs::symlink_metadata(&p).is_ok() {
                        if let Ok(entry) = move_to_trash(&p) {
                            trash_paths.push(entry.file_path);
                        }
                    }
                }
                let n = trash_paths.len();
                if !trash_paths.is_empty() {
                    inverse = Some(UndoAction::Trash { trash_paths });
                }
                self.reload_preserving_selection();
                self.status = format!("{verb} creation ({n} item(s) moved to Trash)");
            }
            UndoAction::Symlink { link_path, target } => {
                if fs::symlink_metadata(&link_path).is_ok() {
                    if fs::remove_file(&link_path).is_ok() {
                        inverse = Some(UndoAction::Symlink { link_path, target });
                        self.reload_preserving_selection();
                        self.status = format!("{verb} symlink removal");
                    }
                } else if std::os::unix::fs::symlink(&target, &link_path).is_ok() {
                    inverse = Some(UndoAction::Symlink { link_path, target });
                    self.reload_preserving_selection();
                    self.status = format!("{verb} symlink creation");
                }
            }
        }
        if let Some(inv) = inverse {
            if is_redo {
                self.undo_stack.push(inv);
            } else {
                self.redo_stack.push(inv);
            }
        }
    }

    pub(crate) fn undo_last(&mut self) {
        let Some(act) = self.undo_stack.pop() else {
            self.status = "Nothing to undo".into();
            return;
        };
        self.execute_undo_or_redo(act, false);
    }

    pub(crate) fn redo_last(&mut self) {
        let Some(act) = self.redo_stack.pop() else {
            self.status = "Nothing to redo".into();
            return;
        };
        self.execute_undo_or_redo(act, true);
    }

    pub(crate) fn create_new_folder(&mut self) {
        if self.in_trash || self.in_recent {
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

    pub(crate) fn create_new_file(&mut self) {
        if self.in_trash || self.in_recent {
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

    pub(crate) fn copy_selected_to_clipboard(&mut self, cut: bool) {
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

    pub(crate) fn has_paste_clipboard(&self) -> bool {
        self.clipboard.is_some()
            || read_shared_file_clipboard().is_some()
            || clipboard_get_file_uris().is_some_and(|v| !v.is_empty())
    }

    pub(crate) fn resolve_clipboard_for_paste(&self) -> Option<ClipboardOp> {
        self.clipboard
            .clone()
            .or_else(read_shared_file_clipboard)
            .or_else(|| {
                clipboard_get_file_uris()
                    .filter(|v| !v.is_empty())
                    .map(ClipboardOp::Copy)
            })
    }

    pub(crate) fn dispatch_prepared_ops(
        &mut self,
        kind: FileOpKind,
        prep: PreparedFileOps,
        target_dir: PathBuf,
    ) {
        if prep.collisions.is_empty() {
            self.enqueue_or_start_file_op(kind, prep.ready, target_dir);
        } else {
            self.conflict_prompt = Some(ConflictPromptState {
                kind,
                target_dir,
                ready_ops: prep.ready,
                pending_collisions: prep.collisions,
                apply_all: false,
            });
        }
    }

    pub(crate) fn resolve_conflict_step(&mut self, choice: ConflictPolicy) {
        let Some(mut state) = self.conflict_prompt.take() else {
            return;
        };
        if state.apply_all {
            let remaining: Vec<PathBuf> = state
                .pending_collisions
                .into_iter()
                .map(|(src, _)| src)
                .collect();
            let resolved = prepare_file_ops(
                &remaining,
                &state.target_dir,
                state.kind == FileOpKind::Move,
                choice,
            );
            state.ready_ops.extend(resolved.ready);
            if !state.ready_ops.is_empty() {
                self.enqueue_or_start_file_op(state.kind, state.ready_ops, state.target_dir);
            } else {
                self.status = "Skipped conflicting items".into();
            }
            return;
        }
        if let Some((src, dst)) = state.pending_collisions.first().cloned() {
            state.pending_collisions.remove(0);
            match choice {
                ConflictPolicy::Replace => state.ready_ops.push((src, dst, true)),
                ConflictPolicy::Skip => {}
                ConflictPolicy::KeepBoth => {
                    let name = dst
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("item");
                    let alt = unique_dest_path(&state.target_dir, name);
                    state.ready_ops.push((src, alt, false));
                }
                ConflictPolicy::Ask => {}
            }
        }
        if state.pending_collisions.is_empty() {
            if !state.ready_ops.is_empty() {
                self.enqueue_or_start_file_op(state.kind, state.ready_ops, state.target_dir);
            } else {
                self.status = "Skipped conflicting items".into();
            }
        } else {
            self.conflict_prompt = Some(state);
        }
    }

    pub(crate) fn enqueue_or_start_file_op(
        &mut self,
        kind: FileOpKind,
        ops: Vec<(PathBuf, PathBuf, bool)>,
        target_dir: PathBuf,
    ) {
        if ops.is_empty() {
            return;
        }
        if self.file_op_job.is_some() || self.archive_job.is_some() {
            self.file_op_queue.push_back(QueuedFileOp {
                kind,
                ops,
                target_dir,
            });
            self.status = format!("Queued operation ({} pending)", self.file_op_queue.len());
            return;
        }
        self.start_file_op_job(kind, ops, target_dir);
    }

    pub(crate) fn start_file_op_job(
        &mut self,
        kind: FileOpKind,
        ops: Vec<(PathBuf, PathBuf, bool)>,
        target_dir: PathBuf,
    ) {
        if ops.is_empty() || self.file_op_job.is_some() || self.archive_job.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let total_bytes: u64 = ops
            .iter()
            .map(|(s, _, _)| measure_path_bytes(s))
            .sum::<u64>()
            .max(1);
        self.status = format!("{} {} item(s)...", kind.label(), ops.len());
        self.file_op_job = Some(FileOpJob {
            kind,
            cancel,
            rx,
            progress: 0.0,
            pct: 0,
            current_entry: String::new(),
            target_dir,
            started_at: Instant::now(),
            done_bytes: 0,
            total_bytes,
            speed_bps: 0.0,
            eta_secs: None,
        });
        std::thread::spawn(move || {
            let mut copied_bytes = 0u64;
            let mut done_pairs = Vec::with_capacity(ops.len());
            for (src, dst, overwrite) in ops {
                if cancel_bg.load(Ordering::Relaxed) {
                    let _ = tx.send(FileOpEvent::Finished {
                        pairs: done_pairs,
                        err: None,
                        canceled: true,
                    });
                    return;
                }
                if overwrite && src != dst {
                    if let Err(e) = remove_existing_path(&dst) {
                        let _ = tx.send(FileOpEvent::Finished {
                            pairs: done_pairs,
                            err: Some(e),
                            canceled: false,
                        });
                        return;
                    }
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
                        .and_then(|()| remove_existing_path(&src))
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

    pub(crate) fn cancel_file_op_job(&mut self) {
        self.file_op_queue.clear();
        if let Some(job) = &self.file_op_job {
            job.cancel.store(true, Ordering::Relaxed);
            self.status = format!("Canceling {}...", job.kind.label().to_ascii_lowercase());
        }
    }

    pub(crate) fn poll_file_op_job(&mut self) -> bool {
        let mut changed = false;
        let mut finished: Option<FinishedFileOp> = None;
        let q_len = self.file_op_queue.len();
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
                        job.done_bytes = done_bytes;
                        job.total_bytes = total_bytes;
                        let elapsed = job.started_at.elapsed().as_secs_f64().max(0.05);
                        job.speed_bps = done_bytes as f64 / elapsed;
                        job.eta_secs = if job.speed_bps > 1.0 && total_bytes > done_bytes {
                            Some(((total_bytes - done_bytes) as f64 / job.speed_bps).ceil() as u64)
                        } else {
                            None
                        };
                        if !entry.is_empty() {
                            job.current_entry = entry;
                        }
                        let q_suffix = if q_len > 0 {
                            format!(" [+{q_len} queued]")
                        } else {
                            String::new()
                        };
                        let eta_part = job
                            .eta_secs
                            .map(|s| format!(" • ETA {}", format_eta(s)))
                            .unwrap_or_default();
                        self.status = format!(
                            "{} {} — {}% ({} / {} • {}{eta_part}){q_suffix}",
                            job.kind.label(),
                            job.current_entry,
                            job.pct,
                            format_size(job.done_bytes),
                            format_size(job.total_bytes),
                            format_speed(job.speed_bps),
                        );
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
            if !self.in_trash && !self.in_recent && self.current_dir == target_dir {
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
            if let Some(ref mut sec) = self.secondary_pane {
                if !sec.in_trash && !sec.in_recent && sec.current_dir == target_dir {
                    sec.entries = read_directory_sorted_opts(&sec.current_dir, "", self.show_hidden);
                    sort_file_items(&mut sec.entries, sec.sort_field, sec.sort_asc);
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
            if let Some(next_job) = self.file_op_queue.pop_front() {
                self.start_file_op_job(next_job.kind, next_job.ops, next_job.target_dir);
            }
        }
        changed
    }

    pub(crate) fn duplicate_selected(&mut self) {
        if self.in_trash || self.in_recent {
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
            ops.push((item.path.clone(), dst, false));
        }
        self.enqueue_or_start_file_op(FileOpKind::Duplicate, ops, self.current_dir.clone());
    }

    pub(crate) fn paste_clipboard(&mut self) {
        if self.in_trash || self.in_recent {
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
        let prep = prepare_file_ops(
            &srcs,
            &self.current_dir,
            is_cut,
            if is_cut {
                ConflictPolicy::Ask
            } else {
                // Pasting a copy inside the same folder creates a copy cleanly; cross-folder checks conflicts
                let any_same_dir = srcs.iter().any(|s| s.parent() == Some(self.current_dir.as_path()));
                if any_same_dir {
                    ConflictPolicy::KeepBoth
                } else {
                    ConflictPolicy::Ask
                }
            },
        );
        if prep.ready.is_empty() && prep.collisions.is_empty() {
            if is_cut {
                self.clipboard = None;
                clear_shared_file_clipboard();
                self.status = "Item is already in this folder".into();
            }
            return;
        }
        self.dispatch_prepared_ops(
            if is_cut { FileOpKind::Move } else { FileOpKind::Copy },
            prep,
            self.current_dir.clone(),
        );
    }

    pub(crate) fn transfer_to_other_pane(&mut self, is_move: bool) {
        let Some(ref sec) = self.secondary_pane else {
            return;
        };
        if sec.in_trash || sec.in_recent {
            self.status = "Destination pane is read-only".into();
            return;
        }
        let target_dir = sec.current_dir.clone();
        let srcs: Vec<PathBuf> = self.selected_items().into_iter().map(|i| i.path).collect();
        if srcs.is_empty() {
            return;
        }
        let prep = prepare_file_ops(&srcs, &target_dir, is_move, ConflictPolicy::Ask);
        if prep.ready.is_empty() && prep.collisions.is_empty() {
            self.status = "Nothing to transfer".into();
            return;
        }
        self.dispatch_prepared_ops(
            if is_move { FileOpKind::Move } else { FileOpKind::Copy },
            prep,
            target_dir,
        );
    }

    pub(crate) fn commit_rename(&mut self) {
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

    pub(crate) fn trash_selected_item(&mut self) {
        if self.in_trash || self.in_recent {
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

    pub(crate) fn delete_selected_permanently(&mut self) {
        if self.in_trash || self.in_recent {
            return;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return;
        }
        let mut count = 0usize;
        let mut last_name = String::new();
        for item in &items {
            match remove_existing_path(&item.path) {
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

    pub(crate) fn restore_selected_trash_item(&mut self) {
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

    pub(crate) fn copy_selected_paths(&mut self) {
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

    pub(crate) fn properties_target_path(&self) -> PathBuf {
        self.selected_item()
            .map(|i| i.path.clone())
            .unwrap_or_else(|| self.current_dir.clone())
    }

    pub(crate) fn open_properties(&mut self) {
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

    pub(crate) fn commit_path_bar(&mut self) {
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

    pub(crate) fn try_launch_executable(&mut self, path: &Path) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        match launch_executable(path) {
            Ok(()) => self.status = format!("Launched {name}"),
            Err(e) if e == "NOT_EXECUTABLE" => {
                self.confirm_run_executable = Some(path.to_path_buf());
                self.status = format!("{name} does not have execute permission");
            }
            Err(err) => self.status = format!("Launch failed: {err}"),
        }
    }

    pub(crate) fn open_item(&mut self, item: FileItem) {
        if item.is_dir {
            self.navigate_dir(item.path);
        } else if is_archive_path(&item.path) {
            self.start_extract(item.path, false);
        } else if is_runnable_binary(&item.path) {
            self.try_launch_executable(&item.path);
        } else {
            open_file_path(&item.path);
            record_recent_file(&item.path);
            self.status = format!("Opened {}", item.name);
        }
    }

    pub(crate) fn start_compress_selected(&mut self) {
        self.start_compress_selected_format(ArchiveFormat::Zip);
    }

    pub(crate) fn start_compress_selected_format(&mut self, fmt: ArchiveFormat) {
        if self.in_trash || self.in_recent || self.archive_job.is_some() {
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
            let res = match fmt {
                ArchiveFormat::Zip => compress_to_zip(&paths, &dest_dir, &cancel_bg, |p| {
                    let _ = tx.send(ArchiveEvent::Progress(p));
                }),
                ArchiveFormat::TarGz => compress_to_tar_gz(&paths, &dest_dir, &cancel_bg, |p| {
                    let _ = tx.send(ArchiveEvent::Progress(p));
                }),
                ArchiveFormat::TarZst => compress_to_tar_zst(&paths, &dest_dir, &cancel_bg, |p| {
                    let _ = tx.send(ArchiveEvent::Progress(p));
                }),
            };
            let _ = tx.send(ArchiveEvent::Finished(res));
        });
    }

    pub(crate) fn start_extract(&mut self, archive_path: PathBuf, to_subfolder: bool) {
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
            let res = if to_subfolder {
                extract_archive_to_subfolder(&archive_path, &cancel_bg, |p| {
                    let _ = tx.send(ArchiveEvent::Progress(p));
                })
            } else {
                extract_archive(&archive_path, &cancel_bg, |p| {
                    let _ = tx.send(ArchiveEvent::Progress(p));
                })
            };
            let _ = tx.send(ArchiveEvent::Finished(res));
        });
    }

    pub(crate) fn cancel_archive_job(&mut self) {
        if let Some(job) = &self.archive_job {
            job.cancel.store(true, Ordering::Relaxed);
            self.status = format!("Canceling {}...", job.op_label.to_ascii_lowercase());
        }
    }

    pub(crate) fn poll_archive_job(&mut self) -> bool {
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
                    if !self.in_trash && !self.in_recent && self.current_dir == target_dir {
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

    pub(crate) fn navigate_dir(&mut self, dir: PathBuf) {
        self.in_trash = false;
        self.in_recent = false;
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

    pub(crate) fn cancel_dir_load_job(&mut self) {
        if let Some(job) = self.dir_load_job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn reload_entries(&mut self) {
        self.last_dir_poll = Instant::now();
        self.cancel_dir_load_job();
        if self.in_trash {
            if let Some(ref mut w) = self.dir_watcher {
                w.unwatch();
            }
            let trash = list_trash().unwrap_or_default();
            self.entries = trash
                .iter()
                .map(|t| {
                    let lmeta = fs::symlink_metadata(&t.file_path).ok();
                    let tmeta = fs::metadata(&t.file_path).ok();
                    let mut item = FileItem::from_path_meta(
                        t.name.clone(),
                        t.file_path.clone(),
                        lmeta.as_ref(),
                        tmeta.as_ref(),
                    );
                    item.trash_origin = Some(t.original_path.clone());
                    item.trash_deleted = Some(t.deletion_date.clone());
                    item
                })
                .collect();
            self.trash_entries = trash;
            sort_file_items(&mut self.entries, self.sort_field, self.sort_asc);
            self.dir_fingerprint = None;
            self.dir_space = None;
            self.status = format!("Trash — {} items", self.entries.len());
        } else if self.in_recent {
            if let Some(ref mut w) = self.dir_watcher {
                w.unwatch();
            }
            self.trash_entries.clear();
            let parsed = parse_search_query(&self.search);
            let recent = read_recent_files(100);
            self.entries = recent
                .into_iter()
                .filter_map(|r| {
                    let name = r
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| r.path.display().to_string());
                    let lmeta = fs::symlink_metadata(&r.path).ok();
                    let tmeta = fs::metadata(&r.path).ok();
                    let mut item =
                        FileItem::from_path_meta(name, r.path.clone(), lmeta.as_ref(), tmeta.as_ref());
                    item.modified_secs = r.modified_secs.max(item.modified_secs);
                    item.rel_path = r.path.parent().map(|p| p.display().to_string());
                    matches_search_filter(&item, &parsed, self.search_filter).then_some(item)
                })
                .collect();
            self.dir_fingerprint = None;
            self.dir_space = None;
            self.status = format!("Recent — {} items", self.entries.len());
        } else if self.search_recursive && !self.search.trim().is_empty() {
            if let Some(ref mut w) = self.dir_watcher {
                let _ = w.watch(&self.current_dir);
            }
            self.trash_entries.clear();
            self.entries.clear();
            self.dir_fingerprint = dir_fingerprint(&self.current_dir);
            self.dir_space = query_fs_space(&self.current_dir);
            self.dir_load_gen = self.dir_load_gen.wrapping_add(1);
            let gen = self.dir_load_gen;
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_bg = cancel.clone();
            let (tx, rx) = mpsc::channel();
            let root = self.current_dir.clone();
            let query = self.search.trim().to_string();
            let show_hidden = self.show_hidden;
            let filter_kind = self.search_filter;
            self.status = format!("Searching \"{query}\" recursively...");
            self.dir_load_job = Some(DirLoadJob {
                gen,
                cancel,
                rx,
                root: root.clone(),
                query: query.clone(),
            });
            std::thread::spawn(move || {
                let items = search_directory_recursive_filtered(
                    &root,
                    &query,
                    show_hidden,
                    filter_kind,
                    6,
                    400,
                    &cancel_bg,
                );
                if !cancel_bg.load(Ordering::Relaxed) {
                    let _ = tx.send(items);
                }
            });
        } else {
            if let Some(ref mut w) = self.dir_watcher {
                let _ = w.watch(&self.current_dir);
            }
            self.trash_entries.clear();
            self.entries = read_directory_filtered_opts(
                &self.current_dir,
                &self.search,
                self.show_hidden,
                self.search_filter,
            );
            sort_file_items(&mut self.entries, self.sort_field, self.sort_asc);
            self.dir_fingerprint = dir_fingerprint(&self.current_dir);
            self.dir_space = query_fs_space(&self.current_dir);
            self.status = format!(
                "{} — {} items",
                self.current_dir.display(),
                self.entries.len()
            );
        }
    }

    pub(crate) fn open_batch_rename(&mut self) {
        if self.in_trash || self.in_recent {
            return;
        }
        let targets: Vec<PathBuf> = self.selected_items().into_iter().map(|i| i.path).collect();
        if targets.len() < 2 {
            return;
        }
        self.renaming = None;
        self.path_bar = None;
        self.context_menu = None;
        self.batch_rename = Some(BatchRenameState {
            targets,
            pattern: "{name}_{nn}{ext}".into(),
        });
        self.pending_focus_input = Some("batch_rename_input".into());
        self.status = "Edit batch rename pattern and press Enter".into();
    }

    pub(crate) fn commit_batch_rename(&mut self) {
        let Some(batch) = self.batch_rename.clone() else {
            return;
        };
        let pairs = match plan_batch_rename(&batch.targets, &batch.pattern) {
            Ok(p) => p,
            Err(err) => {
                self.status = err;
                return;
            }
        };
        match execute_rename_pairs(&pairs) {
            Ok(renamed) if renamed.is_empty() => {
                self.batch_rename = None;
                self.status = "No filenames changed".into();
            }
            Ok(renamed) => {
                let count = renamed.len();
                self.batch_rename = None;
                self.push_undo(UndoAction::BatchRename { pairs: renamed });
                self.reload();
                self.status = format!("Batch renamed {count} item(s)");
            }
            Err(err) => {
                self.status = err;
            }
        }
    }

    pub(crate) fn start_mount_volume(&mut self, vol: UnmountedVolume) {
        if self.mount_job.is_some() {
            self.status = "A volume mount is already in progress...".into();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let dev = vol.device.clone();
        let label = vol.label.clone();
        self.status = format!("Mounting {label}...");
        self.mount_job = Some(MountJob { label, rx });
        std::thread::spawn(move || {
            let res = mount_volume(&dev);
            let _ = tx.send(res);
        });
    }

    pub(crate) fn reload(&mut self) {
        self.clear_selection();
        self.context_menu = None;
        self.scroll_row = 0;
        self.scroll_accum = 0.0;
        self.reload_entries();
    }

    pub(crate) fn reload_preserving_selection(&mut self) {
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

    pub(crate) fn breadcrumb_segments(&self) -> Vec<(String, PathBuf)> {
        if self.in_trash {
            return vec![("Trash".into(), ViewPlace::Trash.resolve_path())];
        }
        if self.in_recent {
            return vec![("Recent".into(), ViewPlace::Home.resolve_path())];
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

    fn snapshot_active_pane(&self) -> PaneState {
        PaneState {
            current_dir: self.current_dir.clone(),
            history: self.history.clone(),
            history_pos: self.history_pos,
            in_trash: self.in_trash,
            in_recent: self.in_recent,
            sort_field: self.sort_field,
            sort_asc: self.sort_asc,
            entries: self.entries.clone(),
            trash_entries: self.trash_entries.clone(),
            selected_idx: self.selected_idx,
            selected_indices: self.selected_indices.clone(),
            scroll_row: self.scroll_row,
            scroll_accum: self.scroll_accum,
            dir_fingerprint: self.dir_fingerprint,
        }
    }

    pub(crate) fn toggle_split_view(&mut self) {
        if self.secondary_pane.is_some() {
            if self.active_pane == 1 {
                self.focus_pane(0);
            }
            self.secondary_pane = None;
            if let Some(ref mut w) = self.secondary_watcher {
                w.unwatch();
            }
            self.status = "Split View closed".into();
        } else {
            let snap = self.snapshot_active_pane();
            if let Some(ref mut w) = self.secondary_watcher {
                if !snap.in_trash && !snap.in_recent {
                    let _ = w.watch(&snap.current_dir);
                }
            }
            self.secondary_pane = Some(snap);
            self.active_pane = 0;
            self.status = "Split View opened (F3 / Ctrl+\\ to toggle, F5 Copy, F6 Move)".into();
        }
    }

    pub(crate) fn focus_pane(&mut self, idx: usize) {
        if idx > 1 || idx == self.active_pane {
            return;
        }
        let Some(sec) = self.secondary_pane.take() else {
            return;
        };
        let old_active = self.snapshot_active_pane();
        self.current_dir = sec.current_dir;
        self.history = sec.history;
        self.history_pos = sec.history_pos;
        self.in_trash = sec.in_trash;
        self.in_recent = sec.in_recent;
        self.sort_field = sec.sort_field;
        self.sort_asc = sec.sort_asc;
        self.entries = sec.entries;
        self.trash_entries = sec.trash_entries;
        self.selected_idx = sec.selected_idx;
        self.selected_indices = sec.selected_indices;
        self.scroll_row = sec.scroll_row;
        self.scroll_accum = sec.scroll_accum;
        self.dir_fingerprint = sec.dir_fingerprint;
        self.renaming = None;
        self.path_bar = None;
        self.context_menu = None;
        self.secondary_pane = Some(old_active);
        self.active_pane = idx;
        if let Some(ref mut w) = self.dir_watcher {
            if !self.in_trash && !self.in_recent {
                let _ = w.watch(&self.current_dir);
            } else {
                w.unwatch();
            }
        }
        if let Some(ref mut w) = self.secondary_watcher {
            if let Some(ref s) = self.secondary_pane {
                if !s.in_trash && !s.in_recent {
                    let _ = w.watch(&s.current_dir);
                } else {
                    w.unwatch();
                }
            }
        }
        self.dir_space = (!self.in_trash && !self.in_recent)
            .then(|| query_fs_space(&self.current_dir))
            .flatten();
        self.sync_sidebar_idx();
        self.update_selection_status();
    }

    pub(crate) fn save_active_tab(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active_tab) {
            t.current_dir = self.current_dir.clone();
            t.history = self.history.clone();
            t.history_pos = self.history_pos;
            t.in_trash = self.in_trash;
            t.in_recent = self.in_recent;
            t.search = self.search.clone();
            t.scroll_row = self.scroll_row;
            t.scroll_accum = self.scroll_accum;
        }
    }

    pub(crate) fn switch_to_tab(&mut self, idx: usize) {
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
        self.in_recent = t.in_recent;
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

    pub(crate) fn open_new_tab(&mut self, dir: PathBuf) {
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
            in_recent: false,
            search: String::new(),
            scroll_row: 0,
            scroll_accum: 0.0,
        });
        let new_idx = self.tabs.len() - 1;
        self.switch_to_tab(new_idx);
    }

    pub(crate) fn close_tab(&mut self, idx: usize) {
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

    pub(crate) fn toggle_or_update_quick_preview(&mut self, toggle: bool) {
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

    pub(crate) fn apply_marquee_selection(
        &mut self,
        marquee: Rect,
        width: f32,
        height: f32,
        additive: bool,
    ) {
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

    pub(crate) fn poll_dir_load_job(&mut self) -> bool {
        let Some(ref job) = self.dir_load_job else {
            return false;
        };
        match job.rx.try_recv() {
            Ok(mut items) => {
                let job = self.dir_load_job.take().unwrap();
                if job.gen == self.dir_load_gen
                    && job.root == self.current_dir
                    && !self.in_trash
                {
                    sort_file_items(&mut items, self.sort_field, self.sort_asc);
                    self.entries = items;
                    self.status = format!(
                        "Found {} match(es) for \"{}\"",
                        self.entries.len(),
                        job.query
                    );
                    true
                } else {
                    false
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.dir_load_job = None;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    pub(crate) fn poll_mount_job(&mut self) -> bool {
        let Some(ref job) = self.mount_job else {
            return false;
        };
        match job.rx.try_recv() {
            Ok(res) => {
                let job = self.mount_job.take().unwrap();
                match res {
                    Ok(mount_path) => {
                        self.volumes = scan_mounted_volumes();
                        self.unmounted_volumes = scan_unmounted_volumes();
                        self.last_volume_poll = Instant::now();
                        self.navigate_dir(mount_path);
                        self.status = format!("Mounted {}", job.label);
                    }
                    Err(e) => {
                        self.status = format!("Mount failed: {e}");
                    }
                }
                true
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.mount_job = None;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    pub(crate) fn poll_unmount_job(&mut self) -> bool {
        let Some(ref job) = self.unmount_job else {
            return false;
        };
        match job.rx.try_recv() {
            Ok(res) => {
                let job = self.unmount_job.take().unwrap();
                match res {
                    Ok(()) => {
                        self.volumes = scan_mounted_volumes();
                        self.unmounted_volumes = scan_unmounted_volumes();
                        self.last_volume_poll = Instant::now();
                        if self.current_dir.starts_with(&job.mount) {
                            self.navigate_dir(ViewPlace::Home.resolve_path());
                        } else {
                            self.sync_sidebar_idx();
                        }
                        self.status = format!("Unmounted {}", job.label);
                    }
                    Err(e) => {
                        self.status = format!("Unmount failed: {e}");
                    }
                }
                true
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.unmount_job = None;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    pub(crate) fn poll_bg_worker(&mut self) -> bool {
        let Some(rx) = self.bg_poll_rx.take() else {
            return false;
        };
        let mut msgs = Vec::new();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(msg) => msgs.push(msg),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if disconnected {
            self.bg_poll_in_flight = false;
        } else {
            self.bg_poll_rx = Some(rx);
        }
        let mut dirty = false;
        for msg in msgs {
            match msg {
                BgPollResult::Volumes(vols, unmounted, spaces) => {
                    if vols != self.volumes
                        || unmounted != self.unmounted_volumes
                        || spaces != self.volume_spaces
                    {
                        self.volumes = vols;
                        self.unmounted_volumes = unmounted;
                        self.volume_spaces = spaces;
                        self.sync_sidebar_idx();
                        dirty = true;
                    }
                }
                BgPollResult::DirChanged(dir, fp, space) => {
                    if !self.in_trash
                        && !self.in_recent
                        && !self.search_recursive
                        && dir == self.current_dir
                    {
                        if space != self.dir_space {
                            self.dir_space = space;
                            dirty = true;
                        }
                        if fp != self.dir_fingerprint
                            && self.renaming.is_none()
                            && self.batch_rename.is_none()
                            && self.path_bar.is_none()
                            && self.drag_select.is_none()
                        {
                            self.reload_preserving_selection();
                            dirty = true;
                        }
                    }
                }
            }
        }
        dirty
    }

    pub(crate) fn update_scroll_from_pointer(&mut self, py: f32, width: f32, height: f32) -> bool {
        let pane = self.active_pane_rect(width, height);
        let max_scroll = self.current_max_scroll(width, height);
        if max_scroll == 0 {
            return false;
        }
        let (track_y, track_h) = if self.list_mode {
            (pane.y + 28.0, (pane.h - 32.0).max(20.0))
        } else {
            (pane.y, pane.h.max(20.0))
        };
        let frac = ((py - track_y) / track_h).clamp(0.0, 1.0);
        let new_row = ((frac * max_scroll as f32).round() as usize).min(max_scroll);
        if self.scroll_row != new_row {
            self.scroll_row = new_row;
        }
        self.scroll_accum = 0.0;
        true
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
        let pane = self.active_pane_rect(w, h);
        let row_w = (pane.w - 10.0) - 12.0;
        let row_h = 28.0_f32;
        let visible_rows = ((pane.h - 32.0) / row_h).floor().max(1.0) as usize;
        let new_row = self
            .entries
            .iter()
            .enumerate()
            .skip(self.scroll_row)
            .take(visible_rows)
            .find_map(|(i, _)| {
                let row_idx = i - self.scroll_row;
                let ry = pane.y + 30.0 + row_idx as f32 * row_h;
                let row_r = Rect::new(pane.x + 6.0, ry, row_w, row_h - 2.0);
                row_r.contains(px, py).then_some(i)
            });
        let changed = new_row != self.last_hover_list_row;
        self.last_hover_list_row = new_row;
        changed
    }

    fn custom_animating(&self) -> bool {
        self.archive_job.is_some()
            || self.file_op_job.is_some()
            || self.dir_load_job.is_some()
            || self.mount_job.is_some()
            || self.unmount_job.is_some()
    }

    fn has_pending_background(&self) -> bool {
        self.archive_job.is_some()
            || self.file_op_job.is_some()
            || self.dir_load_job.is_some()
            || self.mount_job.is_some()
            || self.unmount_job.is_some()
            || self.bg_poll_rx.is_some()
            || self.thumbs.has_pending()
            || !self.in_trash
    }

    fn poll_background(&mut self) -> bool {
        let mut dirty = self.poll_archive_job()
            | self.poll_file_op_job()
            | self.poll_dir_load_job()
            | self.poll_mount_job()
            | self.poll_unmount_job()
            | self.poll_bg_worker()
            | self.thumbs.poll();

        if !self.in_trash
            && !self.in_recent
            && !self.search_recursive
            && self.renaming.is_none()
            && self.batch_rename.is_none()
            && self.path_bar.is_none()
            && self.drag_select.is_none()
        {
            if let Some(ref mut watcher) = self.dir_watcher {
                if watcher.poll_changed() {
                    self.reload_preserving_selection();
                    dirty = true;
                }
            }
        }
        if let Some(ref mut sec_w) = self.secondary_watcher {
            if sec_w.poll_changed() {
                if let Some(ref mut sec) = self.secondary_pane {
                    if !sec.in_trash && !sec.in_recent {
                        sec.entries =
                            read_directory_sorted_opts(&sec.current_dir, "", self.show_hidden);
                        sort_file_items(&mut sec.entries, sec.sort_field, sec.sort_asc);
                        sec.dir_fingerprint = dir_fingerprint(&sec.current_dir);
                        dirty = true;
                    }
                }
            }
        }

        let need_vols = self.last_volume_poll.elapsed() >= Duration::from_millis(3000);
        let need_dir = self.dir_watcher.is_none()
            && !self.in_trash
            && !self.in_recent
            && !self.search_recursive
            && self.renaming.is_none()
            && self.batch_rename.is_none()
            && self.path_bar.is_none()
            && self.drag_select.is_none()
            && self.last_dir_poll.elapsed() >= Duration::from_millis(1000);

        if (need_vols || need_dir) && !self.bg_poll_in_flight {
            if need_vols {
                self.last_volume_poll = Instant::now();
            }
            if need_dir {
                self.last_dir_poll = Instant::now();
            }
            self.bg_poll_in_flight = true;
            let (tx, rx) = mpsc::channel();
            self.bg_poll_rx = Some(rx);
            let check_dir = need_dir.then(|| self.current_dir.clone());
            std::thread::spawn(move || {
                if need_vols {
                    let vols = scan_mounted_volumes();
                    let unmounted = scan_unmounted_volumes();
                    let mut spaces = HashMap::new();
                    for v in &vols {
                        if let Some(sp) = query_fs_space(&v.mount) {
                            spaces.insert(v.mount.clone(), sp);
                        }
                    }
                    let _ = tx.send(BgPollResult::Volumes(vols, unmounted, spaces));
                }
                if let Some(dir) = check_dir {
                    let fp = dir_fingerprint(&dir);
                    let space = query_fs_space(&dir);
                    let _ = tx.send(BgPollResult::DirChanged(dir, fp, space));
                }
            });
        }
        dirty
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.pending_focus_input.take()
    }

    fn take_dnd_start(&mut self) -> Option<OutgoingDnd> {
        self.pending_dnd_start.take()
    }

    fn on_external_dnd_enter(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        self.external_dnd_target = self.resolve_drop_target(px, py, &[], w, h, true);
        true
    }

    fn on_external_dnd_motion(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        let next = self.resolve_drop_target(px, py, &[], w, h, true);
        let changed = next.as_ref().map(|t| t.rect()) != self.external_dnd_target.as_ref().map(|t| t.rect());
        self.external_dnd_target = next;
        changed
    }

    fn on_external_dnd_leave(&mut self) -> bool {
        self.external_dnd_target.take().is_some()
    }

    fn on_external_dnd_drop(
        &mut self,
        paths: Vec<PathBuf>,
        px: f32,
        py: f32,
        w: f32,
        h: f32,
        is_move: bool,
    ) -> bool {
        self.execute_external_drop(paths, px, py, w, h, is_move)
    }

    fn on_outgoing_dnd_finished(&mut self, moved: bool) {
        self.item_drag = None;
        self.pending_dnd_start = None;
        if moved {
            self.reload_preserving_selection();
        }
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.build_view_widgets(ctx)
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        self.render_overlay(canvas, fonts, ui, width, height);
    }

    fn on_viewport_press(
        &mut self,
        px: f32,
        py: f32,
        button: u32,
        width: f32,
        height: f32,
    ) -> bool {
        self.handle_viewport_press(px, py, button, width, height)
    }

    fn on_viewport_motion(&mut self, px: f32, py: f32, width: f32, height: f32) -> bool {
        self.handle_viewport_motion(px, py, width, height)
    }

    fn on_viewport_release(
        &mut self,
        px: f32,
        py: f32,
        button: u32,
        width: f32,
        height: f32,
    ) -> bool {
        self.handle_viewport_release(px, py, button, width, height)
    }

    fn on_scroll(&mut self, delta_y: f64) {
        self.handle_scroll(delta_y);
    }

    fn on_scroll_at(&mut self, delta_y: f64, px: f32, py: f32) {
        self.handle_scroll_at(delta_y, px, py);
    }

    fn on_shortcut_key_ex(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        shift: bool,
        focused_input: Option<&str>,
    ) -> bool {
        self.handle_shortcut_key_ex(sym, ctrl, shift, focused_input)
    }

    fn on_action(&mut self, action: WidgetAction) {
        self.handle_action(action);
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        self.handle_text_input(input_id, key);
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
    let mut picker_accept_label: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--trash" => start_in_trash = true,
            "--properties" => properties_path = args.next().map(PathBuf::from),
            "--pick-file" => pick_mode = Some(picker::PickerMode::Open),
            "--pick-dir" => pick_mode = Some(picker::PickerMode::SelectDir),
            "--save-file" | "--save-files" => pick_mode = Some(picker::PickerMode::Save),
            "--multiple" => {}
            "--choice" => {
                let _ = args.next();
            }
            "--dir" => picker_dir = args.next().map(PathBuf::from),
            "--filter" => picker_filter = args.next(),
            "--name" => picker_name = args.next(),
            "--title" => picker_title = args.next(),
            "--accept-label" => picker_accept_label = args.next(),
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
            picker_accept_label,
        )? {
            println!("{}", chosen.display());
        }
        return Ok(());
    }
    if let Some(prop_path) = properties_path {
        return run_app(PropertiesApp::new(prop_path), 440, 460);
    }
    run_app(FilesApp::open(start_in_trash, initial_path), 828, 520)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rage_ui::ActionValue;
    use std::os::unix::fs::PermissionsExt;

    fn test_item(name: &str, path: PathBuf, is_dir: bool, size_bytes: u64, modified_secs: i64) -> FileItem {
        FileItem {
            name: name.into(),
            path,
            is_dir,
            size_bytes,
            modified_secs,
            is_symlink: false,
            is_broken_symlink: false,
            symlink_target: None,
            rel_path: None,
            trash_origin: None,
            trash_deleted: None,
        }
    }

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

        let dir_item = test_item("sub", base.join("sub"), true, 0, 0);
        let cal_txt = test_item("calendar.txt", base.join("calendar.txt"), false, 5, 0);
        let pic = test_item("vacation.jpg", base.join("vacation.jpg"), false, 10, 0);
        let vid = test_item("movie.mp4", base.join("movie.mp4"), false, 20, 0);
        assert_eq!(icon_for_file(&dir_item), IconKind::Folder);
        assert_eq!(icon_for_file(&cal_txt), IconKind::FileDoc);
        assert_eq!(icon_for_file(&pic), IconKind::Preview);
        assert_eq!(icon_for_file(&vid), IconKind::Player);

        let mut app = FilesApp::new(false);
        app.navigate_dir(base.clone());
        assert_eq!(app.entries.len(), 3);

        app.selected_idx = Some(0);
        assert!(app.on_viewport_press(410.0, 120.0, 0x111, 828.0, 520.0));
        assert!(app.on_viewport_release(410.0, 120.0, 0x111, 828.0, 520.0));
        assert_eq!(app.selected_idx, Some(1));
        assert!(app.context_menu.is_some());

        app.clipboard = Some(ClipboardOp::Cut(vec![base.join("calendar.txt")]));
        app.paste_clipboard();
        assert!(base.join("calendar.txt").exists());
        assert!(!base.join("calendar (1).txt").exists());
        assert!(app.clipboard.is_none());

        app.renaming = Some((base.join("calendar.txt"), "existing.txt".into()));
        app.commit_rename();
        assert!(app.renaming.is_some());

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
        assert!(menu_for_dir.contains(&"Compress to .tar.gz".to_string()));
        assert!(!menu_for_dir.contains(&"Extract Here".to_string()));
        assert!(!menu_for_dir.contains(&"New Folder".to_string()));
        assert!(!menu_for_dir.contains(&"New File".to_string()));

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
        assert!(menu_for_zip.contains(&"Extract to Subfolder".to_string()));
        assert!(menu_for_zip.contains(&"Compress to ZIP".to_string()));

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

        let elf_item = test_item("my_app", elf_path.clone(), false, 8, 0);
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

        assert!(launch_executable(&script_path).is_err());
        make_executable_and_launch(&script_path).unwrap();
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
            test_item("small.txt", PathBuf::from("small.txt"), false, 10, 100),
            test_item("folder", PathBuf::from("folder"), true, 0, 50),
            test_item("big.bin", PathBuf::from("big.bin"), false, 5000, 200),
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

        let ctx = app.context_menu_items();
        assert!(ctx.iter().any(|(l, _)| l == "~Rename"));

        app.duplicate_selected();
        finish_file_op(&mut app);
        assert!(base.join("a (1).txt").is_file());
        assert!(base.join("b (1).txt").is_file());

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

        assert_eq!(app.properties_target_path(), fs::canonicalize(&script).unwrap());
        let mut props = PropertiesApp::new(script.clone());
        assert!(!props.is_exec);
        props.on_action(WidgetAction {
            id: "props_exec".into(),
            value: ActionValue::Bool(true),
        });
        assert!(props.is_exec);
        assert!(has_exec_bit(&script));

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

        assert!(app.on_viewport_press(250.0, 100.0, 0x111, 828.0, 520.0));
        assert!(app.on_viewport_motion(420.0, 130.0, 828.0, 520.0));
        assert_eq!(app.selected_count(), 2);
        assert!(app.on_viewport_release(420.0, 130.0, 0x111, 828.0, 520.0));
        assert!(app.context_menu.is_none());
        assert_eq!(app.selected_count(), 2);

        assert!(app.on_viewport_press(400.0, 420.0, 0x110, 828.0, 520.0));
        assert_eq!(app.selected_count(), 0);
        assert!(app.on_viewport_motion(250.0, 110.0, 828.0, 520.0));
        assert_eq!(app.selected_count(), 2);
        assert!(app.on_viewport_release(250.0, 110.0, 0x110, 828.0, 520.0));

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
    fn background_copy_move_undo_and_redo_stack() {
        let base = std::env::temp_dir().join("rage_files_bg_undo_test");
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let dst_dir = base.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("note.txt"), b"hello undo").unwrap();

        let mut app = FilesApp::open(false, Some(src_dir.clone()));
        app.select_single(0);
        app.renaming = Some((src_dir.join("note.txt"), "renamed.txt".into()));
        app.commit_rename();
        assert!(src_dir.join("renamed.txt").is_file());
        assert!(app.on_shortcut_key_ex(Keysym::z, true, false, None));
        assert!(src_dir.join("note.txt").is_file());
        assert!(!src_dir.join("renamed.txt").is_file());

        // Redo rename with Ctrl+Shift+Z
        assert!(app.on_shortcut_key_ex(Keysym::z, true, true, None));
        assert!(src_dir.join("renamed.txt").is_file());
        // Undo rename back to note.txt
        assert!(app.on_shortcut_key_ex(Keysym::z, true, false, None));
        assert!(src_dir.join("note.txt").is_file());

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
    fn picker_filters_extensions_creates_folder_and_toggles_hidden() {
        let base = std::env::temp_dir().join("rage_files_picker_test");
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let img = base.join("photo.png");
        let note = base.join("notes.txt");
        let hidden = base.join(".secret");
        fs::write(&img, b"png").unwrap();
        fs::write(&note, b"txt").unwrap();
        fs::write(&hidden, b"hidden").unwrap();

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
        // Toggle hidden files via Ctrl+H
        assert!(!save_picker.entries.iter().any(|e| e.name == ".secret"));
        assert!(save_picker.on_shortcut_key_ex(Keysym::h, true, false, None));
        assert!(save_picker.entries.iter().any(|e| e.name == ".secret"));

        // Create folder in picker
        save_picker.creating_folder = Some("exports".into());
        save_picker.commit_new_folder();
        assert!(base.join("exports").is_dir());
        assert_eq!(save_picker.current_dir, base.join("exports"));

        save_picker.confirm();
        assert_eq!(out.lock().unwrap().as_ref(), Some(&base.join("exports/draft.md")));

        let dir_out = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut dir_picker = picker::FilePickerApp::new(
            picker::PickerMode::SelectDir,
            Some(base.clone()),
            None,
            None,
            None,
            dir_out.clone(),
        )
        .with_accept_label(Some("_Add Folder".into()));
        let widgets = dir_picker.view(&UiContext {
            width: 740.0,
            height: 480.0,
            titlebar_height: 38.0,
            titlebar_left_inset: 0.0,
            titlebar_right_inset: 0.0,
        });
        assert!(widgets.iter().any(|w| matches!(w, Widget::GlassButton { id, label, .. } if id == "pick_ok" && label == "Add Folder")));
        dir_picker.confirm();
        assert_eq!(dir_out.lock().unwrap().as_ref(), Some(&base));

        *dir_out.lock().unwrap() = None;
        assert!(dir_picker.on_viewport_press(240.0, 96.0, 0x110, 740.0, 480.0));
        dir_picker.confirm();
        assert_eq!(dir_out.lock().unwrap().as_ref(), Some(&base.join("exports")));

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

    #[test]
    fn batch_rename_supports_patterns_find_replace_and_rejects_collisions() {
        let base = std::env::temp_dir().join("rage_files_batch_rename_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let a = base.join("draft_one.txt");
        let b = base.join("draft_two.txt");
        fs::write(&a, "1").unwrap();
        fs::write(&b, "2").unwrap();

        let paths = vec![a.clone(), b.clone()];
        let templated = plan_batch_rename(&paths, "shot_{nn}{ext}").unwrap();
        assert_eq!(templated[0].1.file_name().unwrap(), "shot_01.txt");
        assert_eq!(templated[1].1.file_name().unwrap(), "shot_02.txt");

        let replaced = plan_batch_rename(&paths, "draft_->final_").unwrap();
        assert_eq!(replaced[0].1.file_name().unwrap(), "final_one.txt");
        assert_eq!(replaced[1].1.file_name().unwrap(), "final_two.txt");

        let renamed = execute_rename_pairs(&replaced).unwrap();
        assert_eq!(renamed.len(), 2);
        assert!(base.join("final_one.txt").is_file());
        assert!(base.join("final_two.txt").is_file());

        let swap = vec![
            (base.join("final_one.txt"), base.join("final_two.txt")),
            (base.join("final_two.txt"), base.join("final_one.txt")),
        ];
        execute_rename_pairs(&swap).unwrap();

        assert!(plan_batch_rename(&[base.join("final_one.txt"), base.join("final_two.txt")], "same.txt").is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recursive_search_finds_nested_files_and_respects_hidden() {
        let base = std::env::temp_dir().join("rage_files_recursive_search_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub/deep")).unwrap();
        fs::create_dir_all(base.join(".secret")).unwrap();
        fs::write(base.join("sub/deep/report_alpha.md"), "ok").unwrap();
        fs::write(base.join(".secret/report_hidden.md"), "no").unwrap();

        let cancel = AtomicBool::new(false);
        let visible = search_directory_recursive(&base, "report", false, 6, 50, &cancel);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "sub/deep/report_alpha.md");
        assert_eq!(visible[0].rel_path.as_deref(), Some("sub/deep"));

        let with_hidden = search_directory_recursive(&base, "report", true, 6, 50, &cancel);
        assert_eq!(with_hidden.len(), 2);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn measure_dir_stats_counts_nested_files_and_bytes() {
        let base = std::env::temp_dir().join("rage_files_dir_stats_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("a/b")).unwrap();
        fs::write(base.join("root.bin"), [1u8; 10]).unwrap();
        fs::write(base.join("a/mid.bin"), [2u8; 25]).unwrap();
        fs::write(base.join("a/b/leaf.bin"), [3u8; 7]).unwrap();

        let cancel = AtomicBool::new(false);
        let (items, bytes) = measure_dir_stats(&base, &cancel);
        assert_eq!(items, 5);
        assert_eq!(bytes, 42);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn split_view_conflict_resolution_and_symlinks_work() {
        let base = std::env::temp_dir().join("rage_files_split_conflict_test");
        let _ = fs::remove_dir_all(&base);
        let left = base.join("left");
        let right = base.join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        fs::write(left.join("doc.txt"), b"new content").unwrap();
        fs::write(right.join("doc.txt"), b"old").unwrap();

        let mut app = FilesApp::open(false, Some(left.clone()));
        app.toggle_split_view();
        assert!(app.secondary_pane.is_some());
        app.focus_pane(1);
        app.navigate_dir(right.clone());
        assert_eq!(app.active_pane, 1);
        app.focus_pane(0);
        assert_eq!(app.current_dir, left);
        assert_eq!(
            app.secondary_pane.as_ref().unwrap().current_dir,
            right
        );

        // F5 copy from left to right triggers conflict prompt for `doc.txt`
        app.select_single(0);
        assert!(app.on_shortcut_key_ex(Keysym::F5, false, false, None));
        assert!(app.conflict_prompt.is_some());
        app.on_action(WidgetAction {
            id: "conflict_replace".into(),
            value: ActionValue::Trigger,
        });
        finish_file_op(&mut app);
        assert_eq!(fs::read(right.join("doc.txt")).unwrap(), b"new content");

        // Create symlink and verify metadata + undo
        app.select_single(0);
        app.create_symlink_selected();
        assert!(app.entries.iter().any(|e| e.is_symlink && e.name.contains("(link)")));
        app.undo_last();
        assert!(!app.entries.iter().any(|e| e.is_symlink));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn path_completion_typeahead_and_search_filters() {
        let base = std::env::temp_dir().join("rage_files_typeahead_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("Projects")).unwrap();
        fs::write(base.join("alpha.png"), b"1").unwrap();
        fs::write(base.join("zeta.txt"), b"23456").unwrap();

        let prefix = format!("{}/Pro", base.display());
        let completed = complete_path_input(&prefix).unwrap();
        assert_eq!(completed, format!("{}/Projects/", base.display()));

        let mut app = FilesApp::open(false, Some(base.clone()));
        assert!(app.on_shortcut_key_ex(Keysym::z, false, false, None));
        assert_eq!(app.selected_item().map(|i| i.name.as_str()), Some("zeta.txt"));

        let q = parse_search_query("ext:png");
        let imgs = read_directory_filtered_opts(&base, "ext:png", false, SearchFilterKind::All);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].name, "alpha.png");
        assert_eq!(q.ext.as_deref(), Some("png"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn properties_rwx_and_sha256_work() {
        let base = std::env::temp_dir().join("rage_files_props_rwx_test");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let file = base.join("data.bin");
        fs::write(&file, b"abc").unwrap();

        let mut props = PropertiesApp::new(file.clone());
        let start = Instant::now();
        while props.has_pending_background() && start.elapsed() < Duration::from_secs(3) {
            props.poll_background();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            props.sha256_hash.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );

        props.on_action(WidgetAction {
            id: "props_perm_ux".into(),
            value: ActionValue::Bool(true),
        });
        assert!(has_exec_bit(&file));

        let _ = fs::remove_dir_all(&base);
    }
}
