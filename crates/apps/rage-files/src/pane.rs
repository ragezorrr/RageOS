//! Pane, tab, modal, and background job state types for `rage-files`.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{atomic::AtomicBool, mpsc, Arc},
};

use rage_sys::{
    desktop_apps::DesktopEntry,
    system_info::{FsSpaceInfo, MountedVolume, UnmountedVolume},
    trash::TrashEntry,
};
use rage_ui::Rect;

use crate::ops::{FileItem, FileOpKind, SortField};

#[derive(Debug, Clone, Copy)]
pub(crate) struct DragSelect {
    pub(crate) button: u32,
    pub(crate) start_x: f32,
    pub(crate) start_y: f32,
    pub(crate) cur_x: f32,
    pub(crate) cur_y: f32,
    pub(crate) active: bool,
    pub(crate) additive: bool,
}

impl DragSelect {
    pub(crate) fn rect(self) -> Rect {
        let x0 = self.start_x.min(self.cur_x);
        let y0 = self.start_y.min(self.cur_y);
        let x1 = self.start_x.max(self.cur_x);
        let y1 = self.start_y.max(self.cur_y);
        Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
    }
}

pub(crate) fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
}

#[derive(Debug, Clone)]
pub(crate) struct TabState {
    pub(crate) current_dir: PathBuf,
    pub(crate) history: Vec<PathBuf>,
    pub(crate) history_pos: usize,
    pub(crate) in_trash: bool,
    pub(crate) in_recent: bool,
    pub(crate) search: String,
    pub(crate) scroll_row: usize,
    pub(crate) scroll_accum: f32,
}

/// Snapshot of a split-view pane so primary/secondary panes can swap cleanly on focus.
#[derive(Debug, Clone)]
pub(crate) struct PaneState {
    pub(crate) current_dir: PathBuf,
    pub(crate) history: Vec<PathBuf>,
    pub(crate) history_pos: usize,
    pub(crate) in_trash: bool,
    pub(crate) in_recent: bool,
    pub(crate) sort_field: SortField,
    pub(crate) sort_asc: bool,
    pub(crate) entries: Vec<FileItem>,
    pub(crate) trash_entries: Vec<TrashEntry>,
    pub(crate) selected_idx: Option<usize>,
    pub(crate) selected_indices: BTreeSet<usize>,
    pub(crate) scroll_row: usize,
    pub(crate) scroll_accum: f32,
    pub(crate) dir_fingerprint: Option<(i64, usize)>,
}

#[derive(Debug, Clone)]
pub(crate) struct BatchRenameState {
    pub(crate) targets: Vec<PathBuf>,
    pub(crate) pattern: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ConflictPromptState {
    pub(crate) kind: FileOpKind,
    pub(crate) target_dir: PathBuf,
    pub(crate) ready_ops: Vec<(PathBuf, PathBuf, bool)>,
    pub(crate) pending_collisions: Vec<(PathBuf, PathBuf)>,
    pub(crate) apply_all: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct OpenWithState {
    pub(crate) target: PathBuf,
    pub(crate) mime: String,
    pub(crate) apps: Vec<DesktopEntry>,
    pub(crate) selected_idx: usize,
    pub(crate) set_default: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct QueuedFileOp {
    pub(crate) kind: FileOpKind,
    pub(crate) ops: Vec<(PathBuf, PathBuf, bool)>,
    pub(crate) target_dir: PathBuf,
}

pub(crate) struct DirLoadJob {
    pub(crate) gen: u64,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) rx: mpsc::Receiver<Vec<FileItem>>,
    pub(crate) root: PathBuf,
    pub(crate) query: String,
}

pub(crate) struct MountJob {
    pub(crate) label: String,
    pub(crate) rx: mpsc::Receiver<Result<PathBuf, String>>,
}

pub(crate) struct UnmountJob {
    pub(crate) label: String,
    pub(crate) mount: PathBuf,
    pub(crate) rx: mpsc::Receiver<Result<(), String>>,
}

pub(crate) enum BgPollResult {
    Volumes(
        Vec<MountedVolume>,
        Vec<UnmountedVolume>,
        HashMap<PathBuf, FsSpaceInfo>,
    ),
    DirChanged(PathBuf, Option<(i64, usize)>, Option<FsSpaceInfo>),
}
