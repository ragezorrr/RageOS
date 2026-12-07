//! Context menu construction and action dispatch for `rage-files`.

use std::{fs, path::PathBuf, sync::mpsc};

use rage_sys::{
    archive::is_archive_path,
    desktop_apps::{apps_for_mime, guess_mime_type, scan_applications},
    system_info::{eject_volume, unmount_volume},
};
use rage_ui::{clipboard_set, ctx_menu_disabled};

use crate::{
    ops::{
        has_exec_bit, is_runnable_binary, is_shebang_script, make_executable, unique_dest_path,
        ArchiveFormat, SidebarEntry, UndoAction,
    },
    pane::{OpenWithState, UnmountJob},
    FilesApp,
};

impl FilesApp {
    pub(crate) fn sidebar_ctx_items(entry: &SidebarEntry) -> Vec<(String, bool)> {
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
            SidebarEntry::UnmountedVolume(_) => vec![
                ("Mount".into(), false),
                ("Copy Device Path".into(), false),
            ],
            _ => Vec::new(),
        }
    }

    pub(crate) fn context_menu_items(&self) -> Vec<(String, bool)> {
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
        let redo_entry = match self.redo_stack.last() {
            Some(act) => (format!("Redo {}", act.label()), false),
            None => ctx_menu_disabled("Redo"),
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
                if !item.is_dir {
                    items.push(("Open With...".into(), false));
                }
                if self.in_recent || (self.search_recursive && !self.search.trim().is_empty()) {
                    items.push(("Open Containing Folder".into(), false));
                }
                if item.is_dir {
                    items.push(("Open in New Tab".into(), false));
                }
                if is_archive {
                    items.push(("Extract Here".into(), false));
                    items.push(("Extract to Subfolder".into(), false));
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
            if count == 1 && !self.in_recent {
                items.push(("Create Symlink".into(), false));
            }
            items.push(undo_entry);
            items.push(redo_entry);
            items.push(if count == 1 {
                ("Rename".into(), false)
            } else {
                ctx_menu_disabled("Rename")
            });
            if count > 1 {
                items.push((format!("Batch Rename ({count})..."), false));
            }
            items.push(("Copy Path".into(), false));
            items.push(("Compress to ZIP".into(), false));
            items.push(("Compress to .tar.gz".into(), false));
            items.push(("Compress to .tar.zst".into(), false));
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
                redo_entry,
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

    pub(crate) fn handle_sidebar_context_action(&mut self, entry: SidebarEntry, label: &str) {
        match (entry, label) {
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
                if self.unmount_job.is_some() {
                    self.status = "An unmount is already in progress...".into();
                    return;
                }
                let eject = label == "Eject";
                let (tx, rx) = mpsc::channel();
                let mount = vol.mount.clone();
                let device = vol.device.clone();
                let lbl = vol.label.clone();
                self.status = format!(
                    "{} {}...",
                    if eject { "Ejecting" } else { "Unmounting" },
                    lbl
                );
                self.unmount_job = Some(UnmountJob {
                    label: lbl,
                    mount: mount.clone(),
                    rx,
                });
                std::thread::spawn(move || {
                    let res = if eject {
                        eject_volume(&mount, &device)
                    } else {
                        unmount_volume(&mount, &device)
                    };
                    let _ = tx.send(res);
                });
            }
            (SidebarEntry::UnmountedVolume(vol), "Mount") => {
                self.start_mount_volume(vol);
            }
            (SidebarEntry::UnmountedVolume(vol), "Copy Device Path") => {
                clipboard_set(&vol.device);
                self.status = format!("Copied device: {}", vol.device);
            }
            _ => {}
        }
    }

    pub(crate) fn handle_context_menu_action(&mut self, label: &str) {
        match label {
            "Restore" => self.restore_selected_trash_item(),
            "Empty Trash" => self.request_empty_trash(),
            "Run" => {
                if let Some(item) = self.selected_item().cloned() {
                    self.try_launch_executable(&item.path);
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
            "Open With..." => {
                if let Some(item) = self.selected_item().cloned() {
                    self.open_with_modal_for(item.path);
                }
            }
            "Open Containing Folder" => {
                if let Some(item) = self.selected_item().cloned() {
                    if let Some(parent) = item.path.parent() {
                        let target = item.path.clone();
                        self.navigate_dir(parent.to_path_buf());
                        if let Some(idx) = self.entries.iter().position(|e| e.path == target) {
                            self.select_single(idx);
                            self.update_selection_status();
                            self.ensure_selected_visible();
                        }
                    }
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
                    self.start_extract(item.path, false);
                }
            }
            "Extract to Subfolder" => {
                if let Some(item) = self.selected_item().cloned() {
                    self.start_extract(item.path, true);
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
            "Create Symlink" => self.create_symlink_selected(),
            l if l.starts_with("Undo ") || l == "Undo" => self.undo_last(),
            l if l.starts_with("Redo ") || l == "Redo" => self.redo_last(),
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
            s if !self.in_trash && s.starts_with("Batch Rename (") => {
                self.open_batch_rename();
            }
            "Copy Path" => self.copy_selected_paths(),
            "Compress to ZIP" => self.start_compress_selected_format(ArchiveFormat::Zip),
            "Compress to .tar.gz" => self.start_compress_selected_format(ArchiveFormat::TarGz),
            "Compress to .tar.zst" => self.start_compress_selected_format(ArchiveFormat::TarZst),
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

    pub(crate) fn create_symlink_selected(&mut self) {
        if self.in_trash || self.in_recent {
            return;
        }
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        let dst = unique_dest_path(&self.current_dir, &format!("{} (link)", item.name));
        match std::os::unix::fs::symlink(&item.path, &dst) {
            Ok(()) => {
                self.push_undo(UndoAction::Symlink {
                    link_path: dst.clone(),
                    target: item.path.clone(),
                });
                self.reload();
                if let Some(idx) = self.entries.iter().position(|e| e.path == dst) {
                    self.select_single(idx);
                }
                self.status = format!(
                    "Created symlink {}",
                    dst.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                );
            }
            Err(e) => self.status = format!("Symlink failed: {e}"),
        }
    }

    pub(crate) fn open_with_modal_for(&mut self, target: PathBuf) {
        let mime = guess_mime_type(&target);
        let all_apps = scan_applications();
        let matching = apps_for_mime(&all_apps, &mime);
        let mut ordered: Vec<_> = matching.into_iter().cloned().collect();
        for app in all_apps {
            if !ordered.iter().any(|existing| existing.id == app.id) {
                ordered.push(app);
            }
        }
        if ordered.is_empty() {
            self.status = "No applications found".into();
            return;
        }
        self.open_with = Some(OpenWithState {
            target,
            mime,
            apps: ordered,
            selected_idx: 0,
            set_default: false,
        });
    }
}

#[allow(dead_code)]
fn _keep_fs_import(_: &fs::Metadata, _: &PathBuf) {}
