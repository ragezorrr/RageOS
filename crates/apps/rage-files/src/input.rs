//! Pointer, scroll, keyboard shortcut, and widget action handling for `rage-files`.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    time::{Duration, Instant},
};

use rage_sys::{
    desktop_apps::{launch_desktop_entry, set_default_app_for_mime},
    recent::record_recent_file,
    trash::empty_trash,
};
use rage_ui::{split_sidebar_hit_index, ActionValue, KeyInput, Keysym, Rect, WidgetAction};

use crate::{
    ops::{
        complete_path_input, make_executable_and_launch, ConflictPolicy, SearchFilterKind,
        SidebarEntry, SortField, ViewPlace,
    },
    pane::DragSelect,
    FilesApp,
};

fn keysym_to_typeahead_char(sym: Keysym) -> Option<char> {
    let raw = sym.raw();
    if (0x21..=0x7e).contains(&raw) {
        Some((raw as u8 as char).to_ascii_lowercase())
    } else {
        None
    }
}

impl FilesApp {
    pub(crate) fn handle_viewport_press(
        &mut self,
        px: f32,
        py: f32,
        button: u32,
        width: f32,
        height: f32,
    ) -> bool {
        self.last_pointer = (px, py);
        if self.batch_rename.is_some()
            || self.conflict_prompt.is_some()
            || self.open_with.is_some()
        {
            return false;
        }
        if self.quick_preview.is_some() {
            self.quick_preview = None;
            return true;
        }
        let (sidebar_w, _, _, _, _) = self.content_layout(width, height);
        let top = self.theme.geometry.titlebar_height + 6.0;

        // If Split View is active and user clicked inside the inactive pane, switch focus first!
        if let Some(sec_r) = self.secondary_pane_rect(width, height) {
            let hit_sec = px >= sec_r.x
                && px <= sec_r.x + sec_r.w
                && py >= sec_r.y - 26.0
                && py <= sec_r.y + sec_r.h;
            if hit_sec {
                let target_pane = 1 - self.active_pane;
                self.focus_pane(target_pane);
            }
        }

        let pane = self.active_pane_rect(width, height);
        let content_x = pane.x;
        let content_w = pane.w;
        let grid_y = pane.y;
        let grid_h = pane.h;

        if button == 0x110
            && px >= pane.x + pane.w - 16.0
            && px <= pane.x + pane.w
            && py >= grid_y
            && py <= grid_y + grid_h
            && self.current_max_scroll(width, height) > 0
        {
            self.scrollbar_drag = true;
            return self.update_scroll_from_pointer(py, width, height);
        }

        if button == 0x112 {
            if px < sidebar_w && py >= top {
                let sb_rect = Rect::new(0.0, top, sidebar_w, (height - top - 8.0).max(180.0));
                let sb_items = self.sidebar_widget_items();
                if let Some(idx) = split_sidebar_hit_index(sb_rect, &sb_items, px, py) {
                    if let Some(entry) = self.build_sidebar_entries().get(idx).cloned() {
                        match entry {
                            SidebarEntry::Place(p) if !matches!(p, ViewPlace::Trash | ViewPlace::Recent) => {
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
            if px >= content_x && px <= content_x + content_w && py >= grid_y && py <= grid_y + grid_h {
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
        } else if px >= content_x
            && px <= content_x + content_w - 10.0
            && py >= grid_y + 30.0
            && py <= grid_y + grid_h
        {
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

    pub(crate) fn handle_viewport_motion(
        &mut self,
        px: f32,
        py: f32,
        width: f32,
        height: f32,
    ) -> bool {
        self.last_pointer = (px, py);
        if self.scrollbar_drag {
            return self.update_scroll_from_pointer(py, width, height);
        }
        if let Some(mut item_drag) = self.item_drag.take() {
            item_drag.cur_x = px;
            item_drag.cur_y = py;
            if !item_drag.active && (px - item_drag.start_x).hypot(py - item_drag.start_y) >= 8.0 {
                item_drag.active = true;
                if !item_drag.wayland_started {
                    item_drag.wayland_started = true;
                    self.pending_dnd_start = Some(rage_ui::OutgoingDnd {
                        paths: item_drag.paths.clone(),
                        allow_move: true,
                    });
                }
            }
            let active = item_drag.active;
            if active {
                item_drag.drop_target =
                    self.resolve_drop_target(px, py, &item_drag.paths, width, height, false);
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

    pub(crate) fn handle_viewport_release(
        &mut self,
        px: f32,
        py: f32,
        button: u32,
        width: f32,
        height: f32,
    ) -> bool {
        if button == 0x110 && self.scrollbar_drag {
            self.scrollbar_drag = false;
            return true;
        }
        if button == 0x110 {
            if let Some(drag) = self.item_drag.take() {
                if drag.active {
                    let target = self
                        .resolve_drop_target(px, py, &drag.paths, width, height, false)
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

    pub(crate) fn handle_scroll_at(&mut self, delta_y: f64, px: f32, py: f32) {
        if let Some(sec_r) = self.secondary_pane_rect(self.last_view_size.0, self.last_view_size.1) {
            if sec_r.contains(px, py) {
                if let Some(ref mut sec) = self.secondary_pane {
                    sec.scroll_accum += delta_y as f32;
                    while sec.scroll_accum >= 16.0 {
                        sec.scroll_row = sec.scroll_row.saturating_add(1);
                        sec.scroll_accum -= 16.0;
                    }
                    while sec.scroll_accum <= -16.0 {
                        sec.scroll_row = sec.scroll_row.saturating_sub(1);
                        sec.scroll_accum += 16.0;
                    }
                    let vis = ((sec_r.h - 8.0) / 28.0).floor().max(1.0) as usize;
                    let max_s = sec.entries.len().saturating_sub(vis);
                    sec.scroll_row = sec.scroll_row.min(max_s);
                }
                return;
            }
        }
        self.handle_scroll(delta_y);
    }

    pub(crate) fn handle_scroll(&mut self, delta_y: f64) {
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

    pub(crate) fn handle_shortcut_key_ex(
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
            if self.conflict_prompt.take().is_some() {
                self.status = "Operation canceled".into();
                return true;
            }
            if self.open_with.take().is_some() {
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
            if self.confirm_run_executable.take().is_some() {
                return true;
            }
            if self.batch_rename.take().is_some() {
                self.status = "Batch rename canceled".into();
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
                self.search_filter = SearchFilterKind::All;
                self.reload();
                return true;
            }
        }

        if sym == Keysym::Tab && !ctrl && focused_input == Some("path_input") {
            if let Some(ref cur) = self.path_bar {
                if let Some(completed) = complete_path_input(cur) {
                    self.path_bar = Some(completed);
                    return true;
                }
            }
        }

        if let Some(ref mut ow) = self.open_with {
            match sym {
                Keysym::Up => {
                    ow.selected_idx = ow.selected_idx.saturating_sub(1);
                    return true;
                }
                Keysym::Down => {
                    if !ow.apps.is_empty() {
                        ow.selected_idx = (ow.selected_idx + 1).min(ow.apps.len() - 1);
                    }
                    return true;
                }
                Keysym::Return => {
                    self.confirm_open_with();
                    return true;
                }
                _ => {}
            }
        }

        if ctrl {
            if sym == Keysym::f || sym == Keysym::F {
                if shift {
                    self.search_recursive = !self.search_recursive;
                    if !self.search.trim().is_empty() {
                        self.reload();
                    } else {
                        self.status = if self.search_recursive {
                            "Recursive search enabled (Ctrl+Shift+F)".into()
                        } else {
                            "Folder-only search enabled (Ctrl+Shift+F)".into()
                        };
                    }
                }
                self.pending_focus_input = Some("search".into());
                return true;
            }
            if (sym == Keysym::z || sym == Keysym::Z) && focused_input.is_none() {
                if shift {
                    self.redo_last();
                } else {
                    self.undo_last();
                }
                return true;
            }
            if (sym == Keysym::y || sym == Keysym::Y) && focused_input.is_none() {
                self.redo_last();
                return true;
            }
            if sym == Keysym::backslash && focused_input.is_none() {
                self.toggle_split_view();
                return true;
            }
            if (sym == Keysym::l || sym == Keysym::L) && !self.in_trash && !self.in_recent {
                self.renaming = None;
                self.path_bar = Some(self.current_dir.display().to_string());
                self.pending_focus_input = Some("path_input".into());
                return true;
            }
            if (sym == Keysym::a || sym == Keysym::A) && focused_input.is_none() {
                self.select_all();
                return true;
            }
            if (sym == Keysym::c || sym == Keysym::C)
                && focused_input.is_none()
                && self.selected_count() > 0
            {
                self.copy_selected_to_clipboard(false);
                return true;
            }
            if (sym == Keysym::x || sym == Keysym::X)
                && focused_input.is_none()
                && self.selected_count() > 0
            {
                self.copy_selected_to_clipboard(true);
                return true;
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
            if (sym == Keysym::w || sym == Keysym::W) && self.tabs.len() > 1 {
                self.close_tab(self.active_tab);
                return true;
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
        if sym == Keysym::F3 && focused_input.is_none() {
            self.toggle_split_view();
            return true;
        }
        if sym == Keysym::F5 {
            if self.secondary_pane.is_some() && !self.in_trash {
                self.transfer_to_other_pane(false);
            } else {
                self.reload_preserving_selection();
                self.status = "Refreshed".into();
            }
            return true;
        }
        if sym == Keysym::F6 && self.secondary_pane.is_some() && !self.in_trash {
            self.transfer_to_other_pane(true);
            return true;
        }
        if focused_input.is_some()
            || self.batch_rename.is_some()
            || self.conflict_prompt.is_some()
            || self.open_with.is_some()
            || self.confirm_delete_permanent
            || self.confirm_empty_trash
            || self.confirm_run_executable.is_some()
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
        if sym == Keysym::BackSpace && !self.in_trash && !self.in_recent && self.renaming.is_none() {
            if let Some(parent) = self.current_dir.parent() {
                self.navigate_dir(parent.to_path_buf());
                return true;
            }
        }
        if sym == Keysym::F2 && !self.in_trash && !self.in_recent {
            if self.selected_count() > 1 {
                self.open_batch_rename();
                return true;
            } else if let Some(item) = self.selected_item().cloned() {
                self.path_bar = None;
                self.renaming = Some((item.path, item.name));
                self.pending_focus_input = Some("rename_input".into());
                return true;
            }
        }
        if sym == Keysym::Delete
            && !self.in_trash
            && !self.in_recent
            && self.renaming.is_none()
            && self.selected_count() > 0
        {
            if shift {
                self.confirm_delete_permanent = true;
            } else {
                self.trash_selected_item();
            }
            return true;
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
            let pane = self.active_pane_rect(self.last_view_size.0, self.last_view_size.1);
            let cols = if self.list_mode {
                1
            } else {
                Self::grid_metrics(pane.w, pane.h).0.max(1)
            };
            let len = self.entries.len();
            let cur = self.selected_idx.unwrap_or(0).min(len - 1);
            let next = if self.selected_idx.is_none() {
                match sym {
                    Keysym::End => len - 1,
                    _ => 0,
                }
            } else if self.quick_preview.is_some() {
                match sym {
                    Keysym::Left | Keysym::Up => cur.saturating_sub(1),
                    Keysym::Right | Keysym::Down => (cur + 1).min(len - 1),
                    Keysym::Home => 0,
                    Keysym::End => len - 1,
                    _ => cur,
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
            if shift && self.quick_preview.is_none() {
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
        if !ctrl && self.renaming.is_none() {
            if let Some(ch) = keysym_to_typeahead_char(sym) {
                if self.typeahead_at.elapsed() > Duration::from_millis(900) {
                    self.typeahead_buf.clear();
                }
                self.typeahead_buf.push(ch);
                self.typeahead_at = Instant::now();
                let needle = self.typeahead_buf.clone();
                if let Some(idx) = self
                    .entries
                    .iter()
                    .position(|e| e.name.to_ascii_lowercase().starts_with(&needle))
                {
                    self.select_single(idx);
                    self.ensure_selected_visible();
                    self.status = format!("Jump: {needle} ({})", self.entries[idx].name);
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn handle_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("search", ActionValue::Text(t)) => {
                self.search = t;
                self.reload();
            }
            ("view_mode", ActionValue::Index(i)) => {
                self.list_mode = i == 1;
                self.scroll_row = 0;
            }
            ("nav", ActionValue::Index(0)) if !self.in_trash && !self.in_recent && self.history_pos > 0 => {
                self.history_pos -= 1;
                self.current_dir = self.history[self.history_pos].clone();
                self.sync_sidebar_idx();
                self.reload();
            }
            ("nav", ActionValue::Index(1))
                if !self.in_trash && !self.in_recent && self.history_pos + 1 < self.history.len() =>
            {
                self.history_pos += 1;
                self.current_dir = self.history[self.history_pos].clone();
                self.sync_sidebar_idx();
                self.reload();
            }
            (id, ActionValue::Trigger) if id.starts_with("crumb_") => {
                if let Ok(idx) = id[6..].parse::<usize>() {
                    if let Some((_, path)) = self.breadcrumb_segments().get(idx).cloned() {
                        if path != self.current_dir || self.in_trash || self.in_recent {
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
                    self.confirm_run_executable = None;
                    match entry {
                        SidebarEntry::Place(place) => {
                            self.in_trash = place == ViewPlace::Trash;
                            self.in_recent = place == ViewPlace::Recent;
                            let dir = place.resolve_path();
                            if !self.in_trash && !self.in_recent {
                                self.navigate_dir(dir);
                            } else {
                                self.current_dir = dir;
                                self.sync_sidebar_idx();
                                self.reload();
                            }
                        }
                        SidebarEntry::Bookmark(dir) => self.navigate_dir(dir),
                        SidebarEntry::Root => self.navigate_dir(PathBuf::from("/")),
                        SidebarEntry::Volume(vol) => self.navigate_dir(vol.mount),
                        SidebarEntry::UnmountedVolume(vol) => self.start_mount_volume(vol),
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
                    self.handle_sidebar_context_action(entry, &label);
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
                self.handle_context_menu_action(&label);
            }
            ("new_folder", ActionValue::Trigger) => self.create_new_folder(),
            ("refresh", ActionValue::Trigger) => {
                self.reload_preserving_selection();
                self.status = "Refreshed".into();
            }
            ("toggle_split", ActionValue::Trigger) => self.toggle_split_view(),
            ("sort_cycle", ActionValue::Trigger) => self.cycle_sort(),
            ("search_deep", ActionValue::Trigger) => {
                self.search_recursive = !self.search_recursive;
                if !self.search.trim().is_empty() {
                    self.reload();
                } else {
                    self.status = if self.search_recursive {
                        "Recursive search enabled".into()
                    } else {
                        "Folder-only search enabled".into()
                    };
                }
            }
            (id, ActionValue::Trigger) if id.starts_with("search_filter_") => {
                let tag = &id[14..];
                if let Some(kind) = SearchFilterKind::ALL
                    .iter()
                    .copied()
                    .find(|k| k.label().eq_ignore_ascii_case(tag))
                {
                    self.search_filter = kind;
                    self.reload();
                }
            }
            ("conflict_apply_all", ActionValue::Bool(v)) => {
                if let Some(ref mut c) = self.conflict_prompt {
                    c.apply_all = v;
                }
            }
            ("conflict_cancel" | "conflict_modal", ActionValue::Trigger) => {
                self.conflict_prompt = None;
                self.status = "Operation canceled".into();
            }
            ("conflict_replace", ActionValue::Trigger) => {
                self.resolve_conflict_step(ConflictPolicy::Replace);
            }
            ("conflict_skip", ActionValue::Trigger) => {
                self.resolve_conflict_step(ConflictPolicy::Skip);
            }
            ("conflict_keep_both", ActionValue::Trigger) => {
                self.resolve_conflict_step(ConflictPolicy::KeepBoth);
            }
            (id, ActionValue::Trigger) if id.starts_with("open_with_row_") => {
                if let Ok(idx) = id[14..].parse::<usize>() {
                    if let Some(ref mut ow) = self.open_with {
                        if idx < ow.apps.len() {
                            ow.selected_idx = idx;
                        }
                    }
                }
            }
            ("open_with_default", ActionValue::Bool(v)) => {
                if let Some(ref mut ow) = self.open_with {
                    ow.set_default = v;
                }
            }
            ("open_with_cancel" | "open_with_modal", ActionValue::Trigger) => {
                self.open_with = None;
            }
            ("open_with_open", ActionValue::Trigger) => self.confirm_open_with(),
            ("batch_rename_modal" | "batch_rename_cancel", ActionValue::Trigger) => {
                self.batch_rename = None;
                self.status = "Batch rename canceled".into();
            }
            ("batch_rename_apply", ActionValue::Trigger) => self.commit_batch_rename(),
            ("copy", ActionValue::Trigger) => self.copy_selected_to_clipboard(false),
            ("paste", ActionValue::Trigger) => self.paste_clipboard(),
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
                    self.try_launch_executable(&item.path);
                }
            }
            ("compress_selected", ActionValue::Trigger) => {
                self.start_compress_selected();
            }
            ("extract_selected", ActionValue::Trigger) => {
                if let Some(item) = self.selected_item().cloned() {
                    self.start_extract(item.path, false);
                }
            }
            ("cancel_archive", ActionValue::Trigger) => self.cancel_archive_job(),
            ("cancel_file_op", ActionValue::Trigger) => self.cancel_file_op_job(),
            ("up", ActionValue::Trigger) => {
                if !self.in_trash && !self.in_recent {
                    if let Some(parent) = self.current_dir.parent() {
                        self.navigate_dir(parent.to_path_buf());
                    }
                }
            }
            ("trash_selected", ActionValue::Trigger) => self.trash_selected_item(),
            ("restore_trash", ActionValue::Trigger) => self.restore_selected_trash_item(),
            ("empty_trash", ActionValue::Trigger) if self.in_trash => self.request_empty_trash(),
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
            ("confirm_run_exec", ActionValue::Bool(confirmed)) => {
                if let Some(path) = self.confirm_run_executable.take() {
                    if confirmed {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("file")
                            .to_string();
                        match make_executable_and_launch(&path) {
                            Ok(()) => self.status = format!("Launched {name}"),
                            Err(err) => self.status = format!("Launch failed: {err}"),
                        }
                    }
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

    pub(crate) fn handle_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id == "batch_rename_input" {
            if let Some(ref mut batch) = self.batch_rename {
                match key {
                    KeyInput::Char(c) => batch.pattern.push(c),
                    KeyInput::Backspace => {
                        batch.pattern.pop();
                    }
                    KeyInput::Enter => self.commit_batch_rename(),
                }
            }
            return;
        }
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

    fn confirm_open_with(&mut self) {
        let Some(ow) = self.open_with.take() else {
            return;
        };
        let Some(entry) = ow.apps.get(ow.selected_idx) else {
            return;
        };
        if ow.set_default {
            let desktop_id = entry
                .desktop_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&entry.id);
            let _ = set_default_app_for_mime(&ow.mime, desktop_id);
        }
        match launch_desktop_entry(entry, std::slice::from_ref(&ow.target)) {
            Ok(()) => {
                record_recent_file(&ow.target);
                self.status = format!("Opened with {}", entry.name);
            }
            Err(e) => self.status = format!("Launch failed: {e}"),
        }
    }
}
