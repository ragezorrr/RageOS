//! Native Open / Save File Picker mode (`--pick-file` / `--save-file`) for RageOS applications.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rage_sys::system_info::{scan_mounted_volumes, MountedVolume};
use rage_theme::{Color, RageTheme};
use rage_ui::{
    apply_theme_snapshot, draw_squircle_icon, draw_glyph_icon, image_dimensions, run_app,
    ActionValue, Canvas, FontCache, IconKind, KeyInput, Keysym, RageApp, Rect, ThemeSnapshot,
    UiContext, UiInteraction, Widget, WidgetAction, WindowOp,
};

use crate::{
    ops::{
        bookmarks_config_path, format_size, icon_for_file, load_bookmarks_from,
        read_directory_sorted_opts, FileItem, ViewPlace,
    },
    thumbs::{is_thumbnail_supported, ThumbnailCache},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerMode {
    Open,
    SelectDir,
    Save,
}

fn sanitize_accept_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

pub(crate) fn filter_picker_items(
    items: Vec<FileItem>,
    filter_exts: &[String],
) -> Vec<FileItem> {
    if filter_exts.is_empty() {
        return items;
    }
    items
        .into_iter()
        .filter(|item| {
            if item.is_dir {
                return true;
            }
            let ext = Path::new(&item.name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            filter_exts.iter().any(|allowed| allowed == &ext)
        })
        .collect()
}

pub(crate) struct FilePickerApp {
    theme: RageTheme,
    mode: PickerMode,
    title: String,
    accept_label: Option<String>,
    pub(crate) current_dir: PathBuf,
    bookmarks: Vec<PathBuf>,
    volumes: Vec<MountedVolume>,
    sidebar_idx: usize,
    pub(crate) entries: Vec<FileItem>,
    pub(crate) selected_idx: Option<usize>,
    pub(crate) search: String,
    pub(crate) show_hidden: bool,
    pub(crate) creating_folder: Option<String>,
    pub(crate) pending_focus_input: Option<String>,
    pub(crate) save_name: String,
    filter_exts: Vec<String>,
    scroll_row: usize,
    last_click: Option<(usize, Instant)>,
    last_view_size: (f32, f32),
    pending_op: Option<WindowOp>,
    thumbs: ThumbnailCache,
    chosen_out: Arc<Mutex<Option<PathBuf>>>,
}

impl FilePickerApp {
    pub(crate) fn new(
        mode: PickerMode,
        start_dir: Option<PathBuf>,
        default_name: Option<String>,
        filter: Option<String>,
        title: Option<String>,
        chosen_out: Arc<Mutex<Option<PathBuf>>>,
    ) -> Self {
        let dir = start_dir
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| ViewPlace::Home.resolve_path());
        let filter_exts: Vec<String> = filter
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let title_str = title.unwrap_or_else(|| match mode {
            PickerMode::Open => "Open File".into(),
            PickerMode::SelectDir => "Select Folder".into(),
            PickerMode::Save => "Save File".into(),
        });
        let bookmarks = load_bookmarks_from(&bookmarks_config_path());
        let volumes = scan_mounted_volumes();
        let mut app = Self {
            theme: RageTheme::default(),
            mode,
            title: title_str,
            accept_label: None,
            current_dir: dir,
            bookmarks,
            volumes,
            sidebar_idx: usize::MAX,
            entries: Vec::new(),
            selected_idx: None,
            search: String::new(),
            show_hidden: false,
            creating_folder: None,
            pending_focus_input: None,
            save_name: default_name.unwrap_or_else(|| "untitled.txt".into()),
            filter_exts,
            scroll_row: 0,
            last_click: None,
            last_view_size: (740.0, 480.0),
            pending_op: None,
            thumbs: ThumbnailCache::new(),
            chosen_out,
        };
        app.reload();
        app
    }

    pub(crate) fn with_accept_label(mut self, label: Option<String>) -> Self {
        self.accept_label = label
            .map(|s| sanitize_accept_label(&s))
            .filter(|s| !s.is_empty());
        self
    }

    fn effective_selected_dir(&self) -> PathBuf {
        self.selected_idx
            .and_then(|i| self.entries.get(i))
            .filter(|item| item.is_dir)
            .map(|item| item.path.clone())
            .unwrap_or_else(|| self.current_dir.clone())
    }

    fn preview_active(&self) -> bool {
        self.mode == PickerMode::Open
            && self
                .selected_idx
                .and_then(|i| self.entries.get(i))
                .is_some_and(|item| !item.is_dir && is_thumbnail_supported(&item.path))
    }

    fn list_width(&self, width: f32) -> f32 {
        let cx = 196.0 + 12.0;
        let full_cw = (width - cx - 14.0).max(200.0);
        if self.preview_active() && full_cw >= 380.0 {
            full_cw - 172.0
        } else {
            full_cw
        }
    }

    fn sidebar_targets(&self) -> Vec<(String, IconKind, Option<PathBuf>)> {
        let mut out = vec![("##FAVORITES".into(), IconKind::Home, None)];
        for p in ViewPlace::ALL {
            if !matches!(p, ViewPlace::Trash | ViewPlace::Recent) {
                out.push((p.label().into(), p.icon(), Some(p.resolve_path())));
            }
        }
        for bm in &self.bookmarks {
            let lbl = bm
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Folder")
                .to_string();
            out.push((lbl, IconKind::Folder, Some(bm.clone())));
        }
        out.push(("##LOCATIONS".into(), IconKind::Disks, None));
        out.push(("Root (/)".into(), IconKind::Disks, Some(PathBuf::from("/"))));
        for v in &self.volumes {
            let icon = if v.removable {
                IconKind::DriveRemovable
            } else {
                IconKind::Disks
            };
            out.push((v.label.clone(), icon, Some(v.mount.clone())));
        }
        out
    }

    pub(crate) fn reload(&mut self) {
        self.selected_idx = None;
        self.scroll_row = 0;
        let raw = read_directory_sorted_opts(&self.current_dir, &self.search, self.show_hidden);
        self.entries = if self.mode == PickerMode::SelectDir {
            raw.into_iter().filter(|item| item.is_dir).collect()
        } else {
            filter_picker_items(raw, &self.filter_exts)
        };
        let targets = self.sidebar_targets();
        self.sidebar_idx = targets
            .iter()
            .position(|(_, _, p)| p.as_ref() == Some(&self.current_dir))
            .unwrap_or(usize::MAX);
    }

    fn navigate_to(&mut self, dir: PathBuf) {
        if dir.is_dir() {
            self.current_dir = dir;
            self.reload();
        }
    }

    pub(crate) fn commit_new_folder(&mut self) {
        let Some(raw) = self.creating_folder.take() else {
            return;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains('/') {
            return;
        }
        let target = self.current_dir.join(trimmed);
        if fs::create_dir(&target).is_ok() {
            self.navigate_to(target);
        }
    }

    pub(crate) fn confirm(&mut self) {
        let chosen = match self.mode {
            PickerMode::Open => {
                let Some(item) = self.selected_idx.and_then(|i| self.entries.get(i)).cloned() else {
                    return;
                };
                if item.is_dir {
                    self.navigate_to(item.path);
                    return;
                }
                item.path
            }
            PickerMode::SelectDir => self.effective_selected_dir(),
            PickerMode::Save => {
                let name = self.save_name.trim();
                if name.is_empty() || name.contains('/') {
                    return;
                }
                self.current_dir.join(name)
            }
        };
        if let Ok(mut g) = self.chosen_out.lock() {
            *g = Some(chosen);
        }
        self.pending_op = Some(WindowOp::Close);
    }

    fn cancel(&mut self) {
        if let Ok(mut g) = self.chosen_out.lock() {
            *g = None;
        }
        self.pending_op = Some(WindowOp::Close);
    }

    fn hit_row(&self, px: f32, py: f32, width: f32, height: f32) -> Option<usize> {
        let sb_w = 196.0;
        let top = self.theme.geometry.titlebar_height + 8.0;
        let cx = sb_w + 12.0;
        let cw = self.list_width(width);
        let list_y = top + if self.creating_folder.is_some() { 74.0 } else { 38.0 };
        let list_h = (height - list_y - 54.0).max(100.0);
        if px < cx || px > cx + cw || py < list_y || py > list_y + list_h {
            return None;
        }
        let row_h = 28.0;
        let vis = (list_h / row_h).floor().max(1.0) as usize;
        let row_idx = ((py - list_y) / row_h).floor() as usize;
        if row_idx >= vis {
            return None;
        }
        let idx = self.scroll_row + row_idx;
        (idx < self.entries.len()).then_some(idx)
    }
}

impl RageApp for FilePickerApp {
    fn title(&self) -> &str {
        &self.title
    }

    fn app_id(&self) -> &str {
        "org.rageos.Files.Picker"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(196.0)
    }

    fn take_window_op(&mut self) -> Option<WindowOp> {
        self.pending_op.take()
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.pending_focus_input.take()
    }

    fn has_pending_background(&self) -> bool {
        self.thumbs.has_pending()
    }

    fn poll_background(&mut self) -> bool {
        self.thumbs.poll()
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.last_view_size = (ctx.width, ctx.height);
        let sb_w = 196.0;
        let top = ctx.titlebar_height + 8.0;
        let cx = sb_w + 12.0;
        let full_cw = (ctx.width - cx - 14.0).max(200.0);
        let list_w = self.list_width(ctx.width);
        let accent = self.theme.palette().accent;
        let sb_items: Vec<(String, IconKind)> = self
            .sidebar_targets()
            .into_iter()
            .map(|(l, i, _)| (l, i))
            .collect();
        let list_y = top + if self.creating_folder.is_some() { 74.0 } else { 38.0 };
        let list_h = (ctx.height - list_y - 54.0).max(100.0);

        let search_w = (full_cw - 208.0).max(90.0);
        let mut widgets = vec![
            Widget::SplitSidebar {
                rect: Rect::new(0.0, top, sb_w, (ctx.height - top - 8.0).max(140.0)),
                id: "pick_places".into(),
                items: sb_items,
                selected: self.sidebar_idx,
            },
            Widget::TextInput {
                rect: Rect::new(cx, top, search_w, 30.0),
                id: "pick_search".into(),
                text: self.search.clone(),
                placeholder: format!("Filter in {}...", self.current_dir.display()),
            },
            Widget::GlassButton {
                rect: Rect::new(cx + search_w + 6.0, top, 42.0, 30.0),
                id: "pick_up".into(),
                label: "Up".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(cx + search_w + 54.0, top, 84.0, 30.0),
                id: "pick_new_folder".into(),
                label: "+ Folder".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(cx + search_w + 144.0, top, 64.0, 30.0),
                id: "pick_hidden".into(),
                label: if self.show_hidden { "Dot:On" } else { "Dot:Off" }.into(),
                tint: self.show_hidden.then_some(accent),
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Card {
                rect: Rect::new(cx, list_y, list_w, list_h),
                children: Vec::new(),
            },
        ];

        if let Some(ref folder_name) = self.creating_folder {
            widgets.push(Widget::TextInput {
                rect: Rect::new(cx, top + 38.0, (full_cw - 156.0).max(120.0), 30.0),
                id: "pick_new_folder_input".into(),
                text: folder_name.clone(),
                placeholder: "New folder name (Enter to create)...".into(),
            });
            widgets.push(Widget::GlassButton {
                rect: Rect::new(cx + full_cw - 148.0, top + 38.0, 72.0, 30.0),
                id: "pick_new_folder_ok".into(),
                label: "Create".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            });
            widgets.push(Widget::GlassButton {
                rect: Rect::new(cx + full_cw - 70.0, top + 38.0, 70.0, 30.0),
                id: "pick_new_folder_cancel".into(),
                label: "Cancel".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            });
        }

        if list_w < full_cw {
            let px = cx + list_w + 10.0;
            let pw = full_cw - list_w - 10.0;
            widgets.push(Widget::Card {
                rect: Rect::new(px, list_y, pw, list_h),
                children: Vec::new(),
            });
        }

        let bot_y = ctx.height - 42.0;
        let ok_label: String = self.accept_label.clone().unwrap_or_else(|| match self.mode {
            PickerMode::Open => "Open".into(),
            PickerMode::SelectDir => "Select Folder".into(),
            PickerMode::Save => "Save".into(),
        });
        let ok_w = (ok_label.chars().count() as f32 * 8.2 + 28.0).clamp(82.0, 176.0);
        let ok_x = ctx.width - ok_w - 14.0;
        let cancel_x = ok_x - 82.0;
        if self.mode == PickerMode::Save {
            widgets.push(Widget::TextInput {
                rect: Rect::new(cx, bot_y, (cancel_x - cx - 10.0).max(120.0), 30.0),
                id: "save_name".into(),
                text: self.save_name.clone(),
                placeholder: "File name...".into(),
            });
        } else {
            let status_path = if self.mode == PickerMode::SelectDir {
                self.effective_selected_dir()
            } else {
                self.current_dir.clone()
            };
            widgets.push(Widget::Label {
                rect: Rect::new(cx, bot_y + 6.0, (cancel_x - cx - 10.0).max(100.0), 20.0),
                text: status_path.display().to_string(),
                size: 12.0,
                secondary: true,
            });
        }
        widgets.push(Widget::GlassButton {
            rect: Rect::new(cancel_x, bot_y, 74.0, 30.0),
            id: "pick_cancel".into(),
            label: "Cancel".into(),
            tint: None,
            icon: None,
            destructive: false,
            loading: false,
        });
        widgets.push(Widget::GlassButton {
            rect: Rect::new(ok_x, bot_y, ok_w, 30.0),
            id: "pick_ok".into(),
            label: ok_label,
            tint: Some(accent),
            icon: None,
            destructive: false,
            loading: false,
        });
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
        let sb_w = 196.0;
        let top = self.theme.geometry.titlebar_height + 8.0;
        let cx = sb_w + 12.0;
        let full_cw = (width - cx - 14.0).max(200.0);
        let cw = self.list_width(width);
        let list_y = top + if self.creating_folder.is_some() { 74.0 } else { 38.0 };
        let list_h = (height - list_y - 54.0).max(100.0);
        let row_h = 28.0;
        let vis = (list_h / row_h).floor().max(1.0) as usize;
        let white = Color::from_rgb_hex(0xFFFFFF);

        for (i, item) in self
            .entries
            .iter()
            .enumerate()
            .skip(self.scroll_row)
            .take(vis)
        {
            let row_idx = i - self.scroll_row;
            let ry = list_y + 4.0 + row_idx as f32 * row_h;
            let r = Rect::new(cx + 6.0, ry, cw - 12.0, row_h - 2.0);
            let sel = self.selected_idx == Some(i);
            let hov = r.contains(ui.pointer_x, ui.pointer_y);
            if sel {
                canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 7.0, palette.accent);
            } else if hov {
                canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 7.0, palette.separator);
            }
            let icon = icon_for_file(item);
            if sel {
                draw_glyph_icon(canvas, r.x + 14.0, r.y + r.h * 0.5, 16.0, icon, white);
            } else {
                draw_squircle_icon(canvas, Rect::new(r.x + 6.0, r.y + 4.0, 18.0, 18.0), icon);
            }
            let fg = if sel { white } else { palette.text_primary };
            let sec = if sel { white.with_alpha(0.85) } else { palette.text_secondary };
            let name = fonts.elide_text(&item.name, (r.w - 110.0).max(60.0), 12.5, false);
            canvas.draw_text(fonts, &name, r.x + 30.0, r.y + 18.0, 12.5, fg);
            let sz = if item.is_dir {
                "Folder".into()
            } else {
                format_size(item.size_bytes)
            };
            canvas.draw_text_tabular(fonts, &sz, r.x + r.w - 72.0, r.y + 18.0, 12.0, sec, false);
        }

        if cw < full_cw {
            if let Some(item) = self.selected_idx.and_then(|i| self.entries.get(i)) {
                let px = cx + cw + 18.0;
                let pw = full_cw - cw - 26.0;
                if let Some(img) = self.thumbs.request_or_get(&item.path, item.modified_secs) {
                    let max_h = (list_h - 76.0).max(64.0);
                    let scale = (pw / img.width.max(1) as f32)
                        .min(max_h / img.height.max(1) as f32)
                        .min(1.0);
                    let dw = (img.width as f32 * scale).max(24.0);
                    let dh = (img.height as f32 * scale).max(24.0);
                    let dx = px + (pw - dw) * 0.5;
                    let dy = list_y + 14.0;
                    canvas.fill_image_rounded(dx, dy, dw, dh, 8.0, &img, 1.0);
                }
                let lbl_name = fonts.elide_text(&item.name, pw, 12.0, true);
                canvas.draw_text_bold(
                    fonts,
                    &lbl_name,
                    px,
                    list_y + list_h - 42.0,
                    12.0,
                    palette.text_primary,
                );
                let dims = image_dimensions(&item.path)
                    .map(|(w, h)| format!("{w}×{h} • "))
                    .unwrap_or_default();
                let info = format!("{dims}{}", format_size(item.size_bytes));
                let el_info = fonts.elide_text(&info, pw, 11.5, false);
                canvas.draw_text(
                    fonts,
                    &el_info,
                    px,
                    list_y + list_h - 22.0,
                    11.5,
                    palette.text_secondary,
                );
            }
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        if button != 0x110 {
            return false;
        }
        let Some(idx) = self.hit_row(px, py, width, height) else {
            let sb_w = 196.0;
            let top = self.theme.geometry.titlebar_height + 8.0;
            let cx = sb_w + 12.0;
            let cw = self.list_width(width);
            let list_y = top + if self.creating_folder.is_some() { 74.0 } else { 38.0 };
            let list_h = (height - list_y - 54.0).max(100.0);
            if px >= cx && px <= cx + cw && py >= list_y && py <= list_y + list_h && self.selected_idx.take().is_some() {
                return true;
            }
            return false;
        };
        let Some(item) = self.entries.get(idx).cloned() else {
            return false;
        };
        let is_dbl = self
            .last_click
            .is_some_and(|(prev, t)| prev == idx && t.elapsed() <= Duration::from_millis(380));
        self.last_click = Some((idx, Instant::now()));
        if is_dbl {
            self.last_click = None;
            if item.is_dir {
                self.navigate_to(item.path);
            } else {
                self.selected_idx = Some(idx);
                if self.mode == PickerMode::Save {
                    self.save_name = item.name;
                }
                self.confirm();
            }
            return true;
        }
        self.selected_idx = Some(idx);
        if self.mode == PickerMode::Save && !item.is_dir {
            self.save_name = item.name;
        }
        true
    }

    fn on_scroll(&mut self, delta_y: f64) {
        let (_, height) = self.last_view_size;
        let top = self.theme.geometry.titlebar_height + 8.0;
        let list_y = top + if self.creating_folder.is_some() { 74.0 } else { 38.0 };
        let list_h = (height - list_y - 54.0).max(100.0);
        let vis = (list_h / 28.0).floor().max(1.0) as usize;
        let max_s = self.entries.len().saturating_sub(vis);
        if delta_y > 0.0 {
            self.scroll_row = (self.scroll_row + 2).min(max_s);
        } else if delta_y < 0.0 {
            self.scroll_row = self.scroll_row.saturating_sub(2);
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
            if self.creating_folder.take().is_some() {
                return true;
            }
            self.cancel();
            return true;
        }
        if ctrl && (sym == Keysym::h || sym == Keysym::H) {
            self.show_hidden = !self.show_hidden;
            self.reload();
            return true;
        }
        if ctrl && shift && (sym == Keysym::n || sym == Keysym::N) {
            self.creating_folder = Some("New Folder".into());
            self.pending_focus_input = Some("pick_new_folder_input".into());
            return true;
        }
        if ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.pending_focus_input = Some("pick_search".into());
            return true;
        }
        if sym == Keysym::Return && focused_input.is_none() {
            self.confirm();
            return true;
        }
        false
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("pick_places", ActionValue::Index(i)) => {
                if let Some((_, _, Some(dir))) = self.sidebar_targets().into_iter().nth(i) {
                    self.navigate_to(dir);
                }
            }
            ("pick_up", ActionValue::Trigger) => {
                if let Some(parent) = self.current_dir.parent() {
                    self.navigate_to(parent.to_path_buf());
                }
            }
            ("pick_new_folder", ActionValue::Trigger) => {
                self.creating_folder = Some("New Folder".into());
                self.pending_focus_input = Some("pick_new_folder_input".into());
            }
            ("pick_new_folder_ok", ActionValue::Trigger) => self.commit_new_folder(),
            ("pick_new_folder_cancel", ActionValue::Trigger) => {
                self.creating_folder = None;
            }
            ("pick_hidden", ActionValue::Trigger) => {
                self.show_hidden = !self.show_hidden;
                self.reload();
            }
            ("pick_cancel", ActionValue::Trigger) => self.cancel(),
            ("pick_ok", ActionValue::Trigger) => self.confirm(),
            ("pick_search", ActionValue::Text(t)) => {
                self.search = t;
                self.reload();
            }
            ("pick_new_folder_input", ActionValue::Text(t)) => {
                self.creating_folder = Some(t);
            }
            ("save_name", ActionValue::Text(t)) => {
                self.save_name = t;
            }
            _ => {}
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        match input_id {
            "pick_search" => match key {
                KeyInput::Char(c) => {
                    self.search.push(c);
                    self.reload();
                }
                KeyInput::Backspace => {
                    self.search.pop();
                    self.reload();
                }
                KeyInput::Enter => self.confirm(),
            },
            "pick_new_folder_input" => {
                if let Some(ref mut name) = self.creating_folder {
                    match key {
                        KeyInput::Char(c) => name.push(c),
                        KeyInput::Backspace => {
                            name.pop();
                        }
                        KeyInput::Enter => self.commit_new_folder(),
                    }
                }
            }
            "save_name" => match key {
                KeyInput::Char(c) => self.save_name.push(c),
                KeyInput::Backspace => {
                    self.save_name.pop();
                }
                KeyInput::Enter => self.confirm(),
            },
            _ => {}
        }
    }
}

pub fn run_picker(
    mode: PickerMode,
    start_dir: Option<PathBuf>,
    default_name: Option<String>,
    filter: Option<String>,
    title: Option<String>,
    accept_label: Option<String>,
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let chosen_out = Arc::new(Mutex::new(None));
    let app = FilePickerApp::new(mode, start_dir, default_name, filter, title, chosen_out.clone())
        .with_accept_label(accept_label);
    run_app(app, 740, 480)?;
    Ok(chosen_out.lock().ok().and_then(|g| g.clone()))
}
