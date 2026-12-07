//! Layout geometry, widget tree construction (`view`), and custom overlay rendering (`paint_overlay`).

use rage_theme::{Color, ThemeMode};
use rage_ui::{
    draw_glyph_icon, draw_squircle_icon, Canvas, FontCache, Rect, UiContext, UiInteraction,
    Widget,
};

use crate::{
    ops::{
        format_modified, format_size, icon_for_file, is_runnable_binary, item_kind_label,
        plan_batch_rename, SearchFilterKind, SidebarEntry, SortField,
    },
    thumbs::is_thumbnail_supported,
    FilesApp,
};

impl FilesApp {
    pub(crate) fn tab_bar_height(&self) -> f32 {
        if self.tabs.len() > 1 { 34.0 } else { 0.0 }
    }

    pub(crate) fn search_bar_pills_height(&self) -> f32 {
        if !self.search.is_empty() && !self.in_trash {
            30.0
        } else {
            0.0
        }
    }

    pub(crate) fn split_header_height(&self) -> f32 {
        if self.secondary_pane.is_some() { 26.0 } else { 0.0 }
    }

    pub(crate) fn content_layout(&self, width: f32, height: f32) -> (f32, f32, f32, f32, f32) {
        let sidebar_w = 220.0;
        let top = self.theme.geometry.titlebar_height + 6.0;
        let content_x = sidebar_w + 16.0;
        let content_w = (width - content_x - 16.0).max(240.0);
        let grid_y = top
            + 40.0
            + self.tab_bar_height()
            + self.search_bar_pills_height()
            + self.split_header_height();
        let grid_h = (height - grid_y - 32.0).max(120.0);
        (sidebar_w, content_x, content_w, grid_y, grid_h)
    }

    pub(crate) fn pane_slots(&self, width: f32, height: f32) -> (Rect, Option<Rect>) {
        let (_, content_x, content_w, grid_y, grid_h) = self.content_layout(width, height);
        if self.secondary_pane.is_none() {
            return (Rect::new(content_x, grid_y, content_w, grid_h), None);
        }
        let gap = 10.0;
        let pane_w = ((content_w - gap) * 0.5).max(120.0);
        let left_r = Rect::new(content_x, grid_y, pane_w, grid_h);
        let right_r = Rect::new(content_x + pane_w + gap, grid_y, pane_w, grid_h);
        if self.active_pane == 0 {
            (left_r, Some(right_r))
        } else {
            (right_r, Some(left_r))
        }
    }

    pub(crate) fn active_pane_rect(&self, width: f32, height: f32) -> Rect {
        self.pane_slots(width, height).0
    }

    pub(crate) fn secondary_pane_rect(&self, width: f32, height: f32) -> Option<Rect> {
        self.pane_slots(width, height).1
    }

    pub(crate) fn grid_metrics(content_w: f32, grid_h: f32) -> (usize, f32, f32, usize) {
        let cols = ((content_w - 10.0) / 112.0).floor().clamp(2.0, 7.0) as usize;
        let cell_h = 88.0;
        let gap = 10.0;
        let visible_rows = ((grid_h + gap) / (cell_h + gap)).floor().max(1.0) as usize;
        (cols, cell_h, gap, visible_rows)
    }

    pub(crate) fn current_max_scroll(&self, width: f32, height: f32) -> usize {
        let pane = self.active_pane_rect(width, height);
        if !self.list_mode {
            let (cols, _, _, visible_rows) = Self::grid_metrics(pane.w, pane.h);
            self.entries.len().div_ceil(cols).saturating_sub(visible_rows)
        } else {
            let visible_rows = ((pane.h - 32.0) / 28.0).floor().max(1.0) as usize;
            self.entries.len().saturating_sub(visible_rows)
        }
    }

    pub(crate) fn hit_item_at(&self, px: f32, py: f32, width: f32, height: f32) -> Option<usize> {
        let pane = self.active_pane_rect(width, height);
        let content_x = pane.x;
        let content_w = pane.w;
        let grid_y = pane.y;
        let grid_h = pane.h;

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

    pub(crate) fn item_rect_at(&self, idx: usize, width: f32, height: f32) -> Option<Rect> {
        if idx >= self.entries.len() {
            return None;
        }
        let pane = self.active_pane_rect(width, height);
        let content_x = pane.x;
        let content_w = pane.w;
        let grid_y = pane.y;
        let grid_h = pane.h;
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

    pub(crate) fn build_view_widgets(&mut self, ctx: &UiContext) -> Vec<Widget> {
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
            if !self.in_recent {
                toolbar_specs.push((
                    "new_folder".into(),
                    if wide { "+ Folder" } else { "+" }.into(),
                    if wide { 72.0 } else { 34.0 },
                    false,
                ));
            }
            toolbar_specs.push((
                "refresh".into(),
                if wide { "Refresh" } else { "Ref" }.into(),
                if wide { 62.0 } else { 40.0 },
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
                            if wide { 46.0 } else { 36.0 },
                            true,
                        ));
                    } else if !item.is_dir && rage_sys::archive::is_archive_path(&item.path) {
                        toolbar_specs.push((
                            "extract_selected".into(),
                            if wide { "Unzip" } else { "Ext" }.into(),
                            if wide { 54.0 } else { 38.0 },
                            true,
                        ));
                    }
                }
            }
            toolbar_specs.push((
                "toggle_split".into(),
                if wide { "Split" } else { "||" }.into(),
                if wide { 48.0 } else { 32.0 },
                self.secondary_pane.is_some(),
            ));
            toolbar_specs.push((
                "search_deep".into(),
                if wide { "Deep" } else { "Rec" }.into(),
                if wide { 48.0 } else { 34.0 },
                self.search_recursive,
            ));
            toolbar_specs.push(("sort_cycle".into(), sort_lbl, if wide { 72.0 } else { 54.0 }, false));
            if sel_count > 0 && !self.in_recent {
                toolbar_specs.push((
                    "trash_selected".into(),
                    if wide { "Trash" } else { "Tr" }.into(),
                    if wide { 56.0 } else { 36.0 },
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
                can_back: !self.in_trash && !self.in_recent && self.history_pos > 0,
                can_forward: !self.in_trash
                    && !self.in_recent
                    && self.history_pos + 1 < self.history.len(),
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
                id: if self.path_bar.is_some() {
                    "path_input"
                } else {
                    "search"
                }
                .into(),
                text: self
                    .path_bar
                    .clone()
                    .unwrap_or_else(|| self.search.clone()),
                placeholder: if self.path_bar.is_some() {
                    "Enter path (Tab to complete, Enter to open, Esc to cancel)..."
                } else if self.search_recursive {
                    "Recursive search (ext:rs type:image size:>1M)..."
                } else {
                    "Search files... (Ctrl+L for path)"
                }
                .into(),
            },
        ];

        // Clickable breadcrumbs in TitleBar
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
                } else if self.tabs[i].in_recent {
                    "Recent".into()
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

        if !self.search.is_empty() && !self.in_trash {
            let py = top + 38.0 + self.tab_bar_height();
            let mut px = content_x;
            for kind in SearchFilterKind::ALL {
                let pw = 58.0;
                if px + pw > content_x + content_w {
                    break;
                }
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(px, py, pw, 24.0),
                    id: format!("search_filter_{}", kind.label().to_ascii_lowercase()),
                    label: kind.label().into(),
                    tint: (self.search_filter == kind).then_some(accent),
                    icon: None,
                    destructive: false,
                    loading: false,
                });
                px += pw + 6.0;
            }
        }

        let (pane, sec_pane_rect) = self.pane_slots(ctx.width, ctx.height);
        let grid_y = pane.y;
        let grid_h = pane.h;

        if !self.list_mode {
            let (cols, cell_h, gap, visible_rows) = Self::grid_metrics(pane.w, grid_h);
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
                .map(|(i, item)| {
                    let is_renaming = self
                        .renaming
                        .as_ref()
                        .is_some_and(|(rp, _)| rp == &item.path);
                    Widget::IconTile {
                        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                        id: format!("item_{i}"),
                        label: if is_renaming {
                            String::new()
                        } else {
                            item.name.clone()
                        },
                        icon: icon_for_file(item),
                        selected: self.is_selected(i),
                    }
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
                rect: Rect::new(pane.x, grid_y, pane.w - 12.0, grid_h),
                columns: cols,
                gap,
                cell_height: cell_h,
                children: grid_children,
            });
            widgets.push(Widget::ScrollBar {
                rect: Rect::new(pane.x + pane.w - 6.0, grid_y, 4.0, grid_h),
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
                rect: Rect::new(pane.x, grid_y, pane.w - 10.0, grid_h),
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
                rect: Rect::new(pane.x + pane.w - 6.0, grid_y + 28.0, 4.0, (grid_h - 32.0).max(20.0)),
                ratio: scroll_ratio,
                visible_fraction: visible_frac,
            });
        }

        if let Some(sec_r) = sec_pane_rect {
            widgets.push(Widget::Card {
                rect: Rect::new(sec_r.x, sec_r.y, sec_r.w - 4.0, sec_r.h),
                children: vec![],
            });
        }

        if let Some((ref target_path, ref new_name)) = self.renaming {
            let rename_rect = self
                .entries
                .iter()
                .position(|e| &e.path == target_path)
                .and_then(|idx| self.item_rect_at(idx, ctx.width, ctx.height))
                .map(|r| {
                    if self.list_mode {
                        Rect::new(
                            r.x + 28.0,
                            r.y + 1.0,
                            (r.w - 34.0).clamp(140.0, 320.0),
                            (r.h - 2.0).max(22.0),
                        )
                    } else {
                        Rect::new(r.x + 2.0, r.y + r.h - 28.0, (r.w - 4.0).max(96.0), 26.0)
                    }
                })
                .unwrap_or_else(|| Rect::new(pane.x, grid_y, 260.0, 28.0));
            widgets.push(Widget::TextInput {
                rect: rename_rect,
                id: "rename_input".into(),
                text: new_name.clone(),
                placeholder: "New name...".into(),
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
            text: self.status_with_space(),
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
                rect: Rect::new(mx, my, 214.0, 0.0),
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
        if let Some(ref exe_path) = self.confirm_run_executable {
            let dw = 340.0_f32.min((ctx.width - 32.0).max(240.0));
            let dh = 152.0;
            let name = exe_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            widgets.push(Widget::ConfirmDialog {
                rect: Rect::new((ctx.width - dw) * 0.5, (ctx.height - dh) * 0.5, dw, dh),
                id: "confirm_run_exec".into(),
                title: "Make Executable & Run?".into(),
                message: format!(
                    "\"{name}\" is not marked executable. Grant execute permission and run it?"
                ),
                confirm_label: "Allow & Run".into(),
                cancel_label: "Cancel".into(),
                destructive: false,
            });
        }
        if let Some(ref batch) = self.batch_rename {
            let mw = 420.0_f32.min((ctx.width - 32.0).max(280.0));
            let mh = 266.0;
            let mx = (ctx.width - mw) * 0.5;
            let my = (ctx.height - mh) * 0.5;
            let mut children = vec![
                Widget::Label {
                    rect: Rect::new(mx + 20.0, my + 48.0, mw - 40.0, 18.0),
                    text: "Pattern: {name}, {ext}, {n}, {nn} or old->new".into(),
                    size: 11.5,
                    secondary: true,
                },
                Widget::TextInput {
                    rect: Rect::new(mx + 20.0, my + 70.0, mw - 40.0, 30.0),
                    id: "batch_rename_input".into(),
                    text: batch.pattern.clone(),
                    placeholder: "{name}_{nn}{ext} or old->new".into(),
                },
            ];
            match plan_batch_rename(&batch.targets, &batch.pattern) {
                Ok(pairs) => {
                    for (i, (src, dst)) in pairs.iter().take(4).enumerate() {
                        let sname = src.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        let dname = dst.file_name().and_then(|n| n.to_str()).unwrap_or("");
                        children.push(Widget::Label {
                            rect: Rect::new(mx + 20.0, my + 110.0 + i as f32 * 22.0, mw - 40.0, 18.0),
                            text: format!("{sname}  ->  {dname}"),
                            size: 11.5,
                            secondary: i > 0,
                        });
                    }
                    if pairs.len() > 4 {
                        children.push(Widget::Label {
                            rect: Rect::new(mx + 20.0, my + 198.0, mw - 40.0, 16.0),
                            text: format!("... and {} more item(s)", pairs.len() - 4),
                            size: 11.0,
                            secondary: true,
                        });
                    }
                }
                Err(err) => {
                    children.push(Widget::Label {
                        rect: Rect::new(mx + 20.0, my + 114.0, mw - 40.0, 20.0),
                        text: err,
                        size: 12.0,
                        secondary: false,
                    });
                }
            }
            children.push(Widget::GlassButton {
                rect: Rect::new(mx + mw - 196.0, my + mh - 44.0, 84.0, 30.0),
                id: "batch_rename_cancel".into(),
                label: "Cancel".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            });
            children.push(Widget::GlassButton {
                rect: Rect::new(mx + mw - 104.0, my + mh - 44.0, 84.0, 30.0),
                id: "batch_rename_apply".into(),
                label: "Rename".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            });
            widgets.push(Widget::Modal {
                rect: Rect::new(mx, my, mw, mh),
                id: "batch_rename_modal".into(),
                title: format!("Batch Rename ({} items)", batch.targets.len()),
                children,
            });
        }
        if let Some(ref conflict) = self.conflict_prompt {
            if let Some((src, dst)) = conflict.pending_collisions.first() {
                let mw = 440.0_f32.min((ctx.width - 32.0).max(300.0));
                let mh = 236.0;
                let mx = (ctx.width - mw) * 0.5;
                let my = (ctx.height - mh) * 0.5;
                let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("item");
                let src_meta = std::fs::symlink_metadata(src).ok();
                let dst_meta = std::fs::symlink_metadata(dst).ok();
                let src_sz = src_meta.as_ref().map(|m| if m.is_dir() { "Folder".into() } else { format_size(m.len()) }).unwrap_or_default();
                let dst_sz = dst_meta.as_ref().map(|m| if m.is_dir() { "Folder".into() } else { format_size(m.len()) }).unwrap_or_default();
                let src_dt = format_modified(crate::ops::metadata_modified_secs(src_meta.as_ref()));
                let dst_dt = format_modified(crate::ops::metadata_modified_secs(dst_meta.as_ref()));
                let children = vec![
                    Widget::Label {
                        rect: Rect::new(mx + 20.0, my + 48.0, mw - 40.0, 20.0),
                        text: format!("\"{name}\" already exists in destination."),
                        size: 13.0,
                        secondary: false,
                    },
                    Widget::Label {
                        rect: Rect::new(mx + 20.0, my + 76.0, mw - 40.0, 18.0),
                        text: format!("Source:   {src_sz}  •  {src_dt}"),
                        size: 12.0,
                        secondary: true,
                    },
                    Widget::Label {
                        rect: Rect::new(mx + 20.0, my + 98.0, mw - 40.0, 18.0),
                        text: format!("Existing: {dst_sz}  •  {dst_dt}"),
                        size: 12.0,
                        secondary: true,
                    },
                    Widget::Label {
                        rect: Rect::new(mx + 20.0, my + 132.0, mw - 96.0, 22.0),
                        text: format!(
                            "Apply to all remaining ({})",
                            conflict.pending_collisions.len()
                        ),
                        size: 12.5,
                        secondary: false,
                    },
                    Widget::Toggle {
                        rect: Rect::new(mx + mw - 68.0, my + 130.0, 48.0, 24.0),
                        id: "conflict_apply_all".into(),
                        checked: conflict.apply_all,
                    },
                    Widget::GlassButton {
                        rect: Rect::new(mx + 20.0, my + mh - 44.0, 76.0, 30.0),
                        id: "conflict_cancel".into(),
                        label: "Cancel".into(),
                        tint: None,
                        icon: None,
                        destructive: false,
                        loading: false,
                    },
                    Widget::GlassButton {
                        rect: Rect::new(mx + mw - 274.0, my + mh - 44.0, 72.0, 30.0),
                        id: "conflict_skip".into(),
                        label: "Skip".into(),
                        tint: None,
                        icon: None,
                        destructive: false,
                        loading: false,
                    },
                    Widget::GlassButton {
                        rect: Rect::new(mx + mw - 196.0, my + mh - 44.0, 90.0, 30.0),
                        id: "conflict_keep_both".into(),
                        label: "Keep Both".into(),
                        tint: None,
                        icon: None,
                        destructive: false,
                        loading: false,
                    },
                    Widget::GlassButton {
                        rect: Rect::new(mx + mw - 100.0, my + mh - 44.0, 80.0, 30.0),
                        id: "conflict_replace".into(),
                        label: "Replace".into(),
                        tint: Some(accent),
                        icon: None,
                        destructive: true,
                        loading: false,
                    },
                ];
                widgets.push(Widget::Modal {
                    rect: Rect::new(mx, my, mw, mh),
                    id: "conflict_modal".into(),
                    title: "File Conflict".into(),
                    children,
                });
            }
        }
        if let Some(ref ow) = self.open_with {
            let mw = 400.0_f32.min((ctx.width - 32.0).max(280.0));
            let vis = ow.apps.len().min(6);
            let mh = 152.0 + vis as f32 * 30.0;
            let mx = (ctx.width - mw) * 0.5;
            let my = (ctx.height - mh) * 0.5;
            let mut children = vec![Widget::Label {
                rect: Rect::new(mx + 20.0, my + 44.0, mw - 40.0, 18.0),
                text: format!("Type: {}", ow.mime),
                size: 11.5,
                secondary: true,
            }];
            for (i, app) in ow.apps.iter().take(vis).enumerate() {
                children.push(Widget::Button {
                    rect: Rect::new(mx + 20.0, my + 68.0 + i as f32 * 30.0, mw - 40.0, 26.0),
                    id: format!("open_with_row_{i}"),
                    label: app.name.clone(),
                    primary: i == ow.selected_idx,
                });
            }
            let foot_y = my + mh - 80.0;
            children.push(Widget::Label {
                rect: Rect::new(mx + 20.0, foot_y + 2.0, mw - 96.0, 20.0),
                text: "Always open this file type with selected app".into(),
                size: 12.0,
                secondary: false,
            });
            children.push(Widget::Toggle {
                rect: Rect::new(mx + mw - 68.0, foot_y, 48.0, 24.0),
                id: "open_with_default".into(),
                checked: ow.set_default,
            });
            children.push(Widget::GlassButton {
                rect: Rect::new(mx + mw - 196.0, my + mh - 42.0, 84.0, 30.0),
                id: "open_with_cancel".into(),
                label: "Cancel".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            });
            children.push(Widget::GlassButton {
                rect: Rect::new(mx + mw - 104.0, my + mh - 42.0, 84.0, 30.0),
                id: "open_with_open".into(),
                label: "Open".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            });
            widgets.push(Widget::Modal {
                rect: Rect::new(mx, my, mw, mh),
                id: "open_with_modal".into(),
                title: "Open With".into(),
                children,
            });
        }
        widgets
    }

    pub(crate) fn render_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let palette = self.theme.palette();
        let (sidebar_w, _, _, _, _) = self.content_layout(width, height);
        let top = self.theme.geometry.titlebar_height + 6.0;

        // Sidebar volume space usage bars
        let sb_entries = self.build_sidebar_entries();
        for (idx, entry) in sb_entries.iter().enumerate() {
            if let SidebarEntry::Volume(v) = entry {
                if let Some(space) = self.volume_spaces.get(&v.mount) {
                    let row_y = top + 6.0 + idx as f32 * 34.0;
                    if row_y + 34.0 < height - 12.0 {
                        let bar_x = 38.0;
                        let bar_w = (sidebar_w - 52.0).max(40.0);
                        let bar_y = row_y + 29.0;
                        let ratio = space.used_ratio();
                        canvas.fill_rounded_rect(bar_x, bar_y, bar_w, 2.5, 1.25, palette.separator);
                        let fill_col = if ratio > 0.90 {
                            Color::from_rgb_hex(0xE05353)
                        } else {
                            palette.accent
                        };
                        canvas.fill_rounded_rect(
                            bar_x,
                            bar_y,
                            (bar_w * ratio).max(2.0),
                            2.5,
                            1.25,
                            fill_col,
                        );
                    }
                }
            }
        }

        let (pane, sec_pane_rect) = self.pane_slots(width, height);
        let content_x = pane.x;
        let content_w = pane.w;
        let grid_y = pane.y;
        let grid_h = pane.h;

        // Split view header bars + divider
        if let Some(sec_r) = sec_pane_rect {
            let left_r = if self.active_pane == 0 { pane } else { sec_r };
            let right_r = if self.active_pane == 0 { sec_r } else { pane };
            let div_x = left_r.x + left_r.w + 5.0;
            canvas.fill_rounded_rect(div_x, grid_y - 24.0, 1.0, grid_h + 24.0, 0.0, palette.separator);

            let draw_pane_hdr = |canvas: &mut Canvas<'_>, fonts: &mut FontCache, r: Rect, active: bool, title: &str| {
                let hy = r.y - 24.0;
                if active {
                    canvas.fill_rounded_rect(r.x, hy + 19.0, r.w - 4.0, 2.0, 1.0, palette.accent);
                }
                let elided = fonts.elide_text(title, r.w - 16.0, 11.5, active);
                let col = if active { palette.text_primary } else { palette.text_secondary };
                canvas.draw_text_bold(fonts, &elided, r.x + 6.0, hy + 14.0, 11.5, col);
            };
            let act_title = if self.in_trash {
                "Trash".to_string()
            } else if self.in_recent {
                "Recent".to_string()
            } else {
                self.current_dir.display().to_string()
            };
            let sec_title = self
                .secondary_pane
                .as_ref()
                .map(|s| {
                    if s.in_trash {
                        "Trash".to_string()
                    } else if s.in_recent {
                        "Recent".to_string()
                    } else {
                        s.current_dir.display().to_string()
                    }
                })
                .unwrap_or_default();
            if self.active_pane == 0 {
                draw_pane_hdr(canvas, fonts, left_r, true, &act_title);
                draw_pane_hdr(canvas, fonts, right_r, false, &sec_title);
            } else {
                draw_pane_hdr(canvas, fonts, left_r, false, &sec_title);
                draw_pane_hdr(canvas, fonts, right_r, true, &act_title);
            }

            // Render secondary pane items
            if let Some(ref sec) = self.secondary_pane {
                let clip = canvas.push_clip(sec_r.x, sec_r.y, sec_r.w - 6.0, sec_r.h);
                let row_h = 28.0;
                let vis = (sec_r.h / row_h).floor().max(1.0) as usize;
                for (i, item) in sec.entries.iter().enumerate().skip(sec.scroll_row).take(vis) {
                    let row_idx = i - sec.scroll_row;
                    let ry = sec_r.y + 4.0 + row_idx as f32 * row_h;
                    let row_r = Rect::new(sec_r.x + 6.0, ry, sec_r.w - 16.0, row_h - 2.0);
                    if sec.selected_indices.contains(&i) || sec.selected_idx == Some(i) {
                        canvas.fill_continuous_rect(
                            row_r.x,
                            row_r.y,
                            row_r.w,
                            row_r.h,
                            6.0,
                            palette.accent.with_alpha(0.32),
                        );
                    }
                    draw_squircle_icon(
                        canvas,
                        Rect::new(row_r.x + 6.0, row_r.y + 4.0, 18.0, 18.0),
                        icon_for_file(item),
                    );
                    let name = fonts.elide_text(&item.name, (row_r.w - 92.0).max(40.0), 12.0, false);
                    canvas.draw_text(fonts, &name, row_r.x + 30.0, row_r.y + 17.0, 12.0, palette.text_primary);
                    let sz = if item.is_dir { "—".into() } else { format_size(item.size_bytes) };
                    canvas.draw_text_tabular(
                        fonts,
                        &sz,
                        row_r.x + row_r.w - 58.0,
                        row_r.y + 17.0,
                        11.5,
                        palette.text_secondary,
                        false,
                    );
                }
                canvas.restore_clip(clip);
            }
        }

        if !self.list_mode {
            let (cols, cell_h, _gap, visible_rows) = Self::grid_metrics(content_w, grid_h);
            let start_idx = self.scroll_row * cols;
            let visible_count = visible_rows * cols;
            let max_i = (start_idx + visible_count).min(self.entries.len());
            for i in start_idx..max_i {
                let item = &self.entries[i];
                let Some(r) = self.item_rect_at(i, width, height) else {
                    continue;
                };
                if !item.is_dir && is_thumbnail_supported(&item.path) {
                    if let Some(img) = self.thumbs.request_or_get(&item.path, item.modified_secs) {
                        let icon_sz = (cell_h - 26.0).clamp(24.0, 48.0);
                        let bg_cover = Rect::new(
                            r.x + (r.w - icon_sz - 6.0) * 0.5,
                            r.y + 4.0,
                            icon_sz + 6.0,
                            icon_sz + 4.0,
                        );
                        canvas.fill_rounded_rect(
                            bg_cover.x,
                            bg_cover.y,
                            bg_cover.w,
                            bg_cover.h,
                            6.0,
                            palette.window_bg,
                        );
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
                }
                if item.is_symlink {
                    let bx = r.x + r.w * 0.5 + 12.0;
                    let by = r.y + 38.0;
                    let badge_col = if item.is_broken_symlink {
                        Color::from_rgb_hex(0xE05353)
                    } else {
                        palette.accent
                    };
                    canvas.fill_rounded_rect(bx, by, 14.0, 14.0, 4.0, badge_col);
                    canvas.draw_text_bold(
                        fonts,
                        if item.is_broken_symlink { "!" } else { "↗" },
                        bx + 3.0,
                        by + 11.0,
                        10.5,
                        Color::from_rgb_hex(0xFFFFFF),
                    );
                }
            }
        } else {
            let list_w = content_w - 10.0;
            let show_mod = list_w >= 540.0;
            let mod_x = content_x + list_w - 310.0;
            let type_x = content_x + list_w - 175.0;
            let size_x = content_x + list_w - 86.0;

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
                let col2 = if self.in_trash { "Deleted" } else { "Modified" };
                canvas.draw_text_bold(
                    fonts,
                    &hdr_lbl(SortField::Modified, col2),
                    mod_x,
                    grid_y + 19.0,
                    12.0,
                    hdr_col(SortField::Modified),
                );
            }
            let col3 = if self.in_trash { "Original Location" } else { "Type" };
            canvas.draw_text_bold(
                fonts,
                &hdr_lbl(SortField::Type, col3),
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
            canvas.fill_rounded_rect(
                content_x + 8.0,
                grid_y + 26.0,
                list_w - 16.0,
                1.0,
                0.0,
                palette.separator,
            );

            let row_h = 28.0;
            let visible_rows = ((grid_h - 32.0) / row_h).floor().max(1.0) as usize;
            let white = Color::from_rgb_hex(0xFFFFFF);
            let name_max_w = if show_mod {
                (list_w - 360.0).max(80.0)
            } else {
                (list_w - 230.0).max(80.0)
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
                let row_r = Rect::new(content_x + 6.0, ry, list_w - 12.0, row_h - 2.0);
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
                if item.is_symlink {
                    let bcol = if item.is_broken_symlink {
                        Color::from_rgb_hex(0xE05353)
                    } else {
                        palette.accent
                    };
                    canvas.fill_rounded_rect(row_r.x + 17.0, row_r.y + 15.0, 9.0, 9.0, 2.5, bcol);
                }

                let fg = if sel { white } else { palette.text_primary };
                let sec_fg = if sel { white.with_alpha(0.85) } else { palette.text_secondary };
                let is_renaming = self
                    .renaming
                    .as_ref()
                    .is_some_and(|(rp, _)| rp == &item.path);
                if !is_renaming {
                    let display_name = if let Some(ref rel) = item.rel_path {
                        let base = item
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| item.name.clone());
                        format!("{base}  ({rel})")
                    } else {
                        item.name.clone()
                    };
                    let name = fonts.elide_text(&display_name, name_max_w, 12.5, false);
                    canvas.draw_text(fonts, &name, row_r.x + 30.0, row_r.y + 18.0, 12.5, fg);
                }
                if show_mod {
                    let mod_str = if self.in_trash {
                        item.trash_deleted
                            .clone()
                            .unwrap_or_else(|| format_modified(item.modified_secs))
                    } else {
                        format_modified(item.modified_secs)
                    };
                    canvas.draw_text_tabular(fonts, &mod_str, mod_x, row_r.y + 18.0, 11.5, sec_fg, false);
                }
                let kind_or_origin = if self.in_trash {
                    item.trash_origin
                        .as_ref()
                        .and_then(|p| p.parent())
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| item_kind_label(item).to_string())
                } else {
                    item_kind_label(item).to_string()
                };
                let el_kind = fonts.elide_text(&kind_or_origin, (size_x - type_x - 8.0).max(40.0), 12.0, false);
                canvas.draw_text(fonts, &el_kind, type_x, row_r.y + 18.0, 12.0, sec_fg);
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

        if let Some(ref ext_target) = self.external_dnd_target {
            let tr = ext_target.rect();
            canvas.fill_continuous_rect(
                tr.x,
                tr.y,
                tr.w,
                tr.h,
                8.0,
                palette.accent.with_alpha(0.18),
            );
            canvas.stroke_continuous_rect(tr.x, tr.y, tr.w, tr.h, 8.0, 1.5, palette.accent);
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
}
