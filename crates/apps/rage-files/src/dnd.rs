//! Internal and cross-window Wayland Drag-and-Drop resolution and execution.

use std::path::PathBuf;

use rage_sys::trash::move_to_trash;
use rage_ui::{split_sidebar_hit_index, Rect};

use crate::{
    ops::{prepare_file_ops, ConflictPolicy, FileOpKind, SidebarEntry, UndoAction, ViewPlace},
    FilesApp,
};

#[derive(Debug, Clone)]
pub(crate) enum DropTarget {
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
    pub(crate) fn rect(&self) -> Rect {
        match self {
            Self::Folder { rect, .. } | Self::Trash { rect } => *rect,
        }
    }

    pub(crate) fn label(&self) -> &str {
        match self {
            Self::Folder { label, .. } => label,
            Self::Trash { .. } => "Trash",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ItemDrag {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) start_x: f32,
    pub(crate) start_y: f32,
    pub(crate) cur_x: f32,
    pub(crate) cur_y: f32,
    pub(crate) active: bool,
    pub(crate) wayland_started: bool,
    pub(crate) drop_target: Option<DropTarget>,
}

impl FilesApp {
    pub(crate) fn begin_item_drag_at(&mut self, idx: usize, sx: f32, sy: f32) {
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
                wayland_started: false,
                drop_target: None,
            });
        }
    }

    pub(crate) fn resolve_drop_target(
        &self,
        px: f32,
        py: f32,
        drag_paths: &[PathBuf],
        width: f32,
        height: f32,
        allow_active_dir_bg: bool,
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
                        SidebarEntry::Place(ViewPlace::Recent) => None,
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
                        SidebarEntry::UnmountedVolume(_) | SidebarEntry::Header(_) => None,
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

        if let Some(sec_rect) = self.secondary_pane_rect(width, height) {
            if sec_rect.contains(px, py) {
                if let Some(ref sec) = self.secondary_pane {
                    if !sec.in_trash && !sec.in_recent && !drag_paths.contains(&sec.current_dir) {
                        let lbl = sec
                            .current_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Pane")
                            .to_string();
                        return Some(DropTarget::Folder {
                            dir: sec.current_dir.clone(),
                            rect: sec_rect,
                            label: lbl,
                        });
                    }
                }
            }
        }

        if allow_active_dir_bg && !self.in_trash && !self.in_recent {
            let act_rect = self.active_pane_rect(width, height);
            if act_rect.contains(px, py) && !drag_paths.contains(&self.current_dir) {
                let lbl = self
                    .current_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Current Folder")
                    .to_string();
                return Some(DropTarget::Folder {
                    dir: self.current_dir.clone(),
                    rect: act_rect,
                    label: lbl,
                });
            }
        }

        None
    }

    pub(crate) fn execute_item_drop(&mut self, paths: Vec<PathBuf>, target: DropTarget) {
        self.execute_drop_with_mode(paths, target, self.ctrl_down);
    }

    pub(crate) fn execute_external_drop(
        &mut self,
        paths: Vec<PathBuf>,
        px: f32,
        py: f32,
        w: f32,
        h: f32,
        is_move: bool,
    ) -> bool {
        self.external_dnd_target = None;
        let Some(target) = self.resolve_drop_target(px, py, &paths, w, h, true) else {
            return false;
        };
        let copy_mode = !is_move || self.ctrl_down;
        self.execute_drop_with_mode(paths, target, copy_mode);
        true
    }

    fn execute_drop_with_mode(&mut self, paths: Vec<PathBuf>, target: DropTarget, is_copy: bool) {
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
                let kind = if is_copy {
                    FileOpKind::Copy
                } else {
                    FileOpKind::Move
                };
                let prep = prepare_file_ops(&paths, &dir, !is_copy, ConflictPolicy::Ask);
                if prep.ready.is_empty() && prep.collisions.is_empty() {
                    self.status = format!("Already in {label}");
                    return;
                }
                self.dispatch_prepared_ops(kind, prep, dir);
            }
        }
    }
}
