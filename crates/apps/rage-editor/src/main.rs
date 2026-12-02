//! RageOS Code & Plain Text Editor (`rage-editor`) with syntax highlighting, gutter, and cursor editing.

use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{self, TryRecvError},
};

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, run_app, spawn_open_file_picker, spawn_save_file_picker, ActionValue,
    Canvas, FontCache, KeyInput, Keysym, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction,
    Widget, WidgetAction,
};

#[derive(Clone)]
struct EditSnapshot {
    lines: Vec<String>,
    cursor_row: usize,
    cursor_col: usize,
}

pub struct EditorBuffer {
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub dirty: bool,
    undo_stack: Vec<EditSnapshot>,
    redo_stack: Vec<EditSnapshot>,
}

impl Default for EditorBuffer {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
            dirty: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }
}

impl EditorBuffer {
    pub fn from_text(text: &str) -> Self {
        let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        Self {
            lines,
            cursor_row: 0,
            cursor_col: 0,
            dirty: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(EditSnapshot {
            lines: self.lines.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        });
        if self.undo_stack.len() > 200 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(EditSnapshot {
            lines: self.lines.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        });
        self.lines = prev.lines;
        self.cursor_row = prev.cursor_row;
        self.cursor_col = prev.cursor_col;
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(EditSnapshot {
            lines: self.lines.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        });
        self.lines = next.lines;
        self.cursor_row = next.cursor_row;
        self.cursor_col = next.cursor_col;
        self.dirty = true;
        true
    }

    pub fn find_next(&mut self, query: &str) -> bool {
        if query.is_empty() {
            return false;
        }
        let q = query.to_lowercase();
        let total = self.lines.len();
        for offset in 0..=total {
            let r = (self.cursor_row + offset) % total;
            let start_col = if offset == 0 { self.cursor_col + 1 } else { 0 };
            let line_lc = self.lines[r].to_lowercase();
            let start_byte = Self::byte_idx_at_char_col(&line_lc, start_col);
            if let Some(pos) = line_lc[start_byte..].find(&q) {
                let char_col = line_lc[..start_byte + pos].chars().count();
                self.cursor_row = r;
                self.cursor_col = char_col;
                return true;
            }
        }
        false
    }

    fn byte_idx_at_char_col(line: &str, col: usize) -> usize {
        line.char_indices()
            .nth(col)
            .map(|(idx, _)| idx)
            .unwrap_or(line.len())
    }

    pub fn insert_char(&mut self, ch: char) {
        self.push_undo();
        if let Some(line) = self.lines.get_mut(self.cursor_row) {
            let b = Self::byte_idx_at_char_col(line, self.cursor_col);
            line.insert(b, ch);
            self.cursor_col += 1;
            self.dirty = true;
        }
    }

    pub fn newline(&mut self) {
        self.push_undo();
        if let Some(line) = self.lines.get_mut(self.cursor_row) {
            let b = Self::byte_idx_at_char_col(line, self.cursor_col);
            let tail = line.split_off(b);
            self.cursor_row += 1;
            self.cursor_col = 0;
            self.lines.insert(self.cursor_row, tail);
            self.dirty = true;
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor_col == 0 && self.cursor_row == 0 {
            return;
        }
        self.push_undo();
        if self.cursor_col > 0 {
            if let Some(line) = self.lines.get_mut(self.cursor_row) {
                let end = Self::byte_idx_at_char_col(line, self.cursor_col);
                let start = Self::byte_idx_at_char_col(line, self.cursor_col - 1);
                line.replace_range(start..end, "");
                self.cursor_col -= 1;
                self.dirty = true;
            }
        } else if self.cursor_row > 0 {
            let cur = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            let prev_chars = self.lines[self.cursor_row].chars().count();
            self.lines[self.cursor_row].push_str(&cur);
            self.cursor_col = prev_chars;
            self.dirty = true;
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].chars().count();
        }
    }

    pub fn move_right(&mut self) {
        let len = self.lines[self.cursor_row].chars().count();
        if self.cursor_col < len {
            self.cursor_col += 1;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor_row > 0 {
            self.cursor_row -= 1;
            let len = self.lines[self.cursor_row].chars().count();
            self.cursor_col = self.cursor_col.min(len);
        }
    }

    pub fn move_down(&mut self) {
        if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            let len = self.lines[self.cursor_row].chars().count();
            self.cursor_col = self.cursor_col.min(len);
        }
    }

    pub fn to_text(&self) -> String {
        self.lines.join("\n")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorPickerKind {
    Open,
    SaveAs,
}

struct PendingPicker {
    kind: EditorPickerKind,
    rx: mpsc::Receiver<Option<PathBuf>>,
}

struct EditorApp {
    theme: RageTheme,
    file_path: Option<PathBuf>,
    buffer: EditorBuffer,
    status: String,
    scroll_row: usize,
    scroll_to_cursor: bool,
    font_size: f32,
    measured_char_w: f32,
    find_query: String,
    context_menu: Option<(f32, f32)>,
    picker: Option<PendingPicker>,
}

impl EditorApp {
    fn open(path: Option<PathBuf>) -> Self {
        let (buffer, status) = match &path {
            Some(p) => match fs::read_to_string(p) {
                Ok(txt) => (EditorBuffer::from_text(&txt), p.display().to_string()),
                Err(_) => (EditorBuffer::default(), format!("New: {}", p.display())),
            },
            None => (EditorBuffer::default(), "Untitled".into()),
        };
        Self {
            theme: RageTheme::default(),
            file_path: path,
            buffer,
            status,
            scroll_row: 0,
            scroll_to_cursor: false,
            font_size: 13.5,
            measured_char_w: 13.5 * 0.60,
            find_query: String::new(),
            context_menu: None,
            picker: None,
        }
    }

    fn load_file(&mut self, path: PathBuf) {
        match fs::read_to_string(&path) {
            Ok(txt) => {
                self.buffer = EditorBuffer::from_text(&txt);
                self.file_path = Some(path.clone());
                self.scroll_row = 0;
                self.scroll_to_cursor = true;
                self.status = path.display().to_string();
            }
            Err(err) => self.status = format!("Open error: {err}"),
        }
    }

    fn save_to(&mut self, target: PathBuf) {
        match fs::write(&target, self.buffer.to_text()) {
            Ok(()) => {
                self.buffer.dirty = false;
                self.file_path = Some(target.clone());
                self.status = format!("Saved {}", target.display());
            }
            Err(err) => self.status = format!("Save error: {err}"),
        }
    }

    fn request_open_file(&mut self) {
        let dir = self.file_path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        self.picker = Some(PendingPicker {
            kind: EditorPickerKind::Open,
            rx: spawn_open_file_picker(dir.as_deref(), None, Some("Open File")),
        });
    }

    fn request_save_as(&mut self) {
        let dir = self.file_path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        let default_name = self
            .file_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("note.txt");
        self.picker = Some(PendingPicker {
            kind: EditorPickerKind::SaveAs,
            rx: spawn_save_file_picker(dir.as_deref(), Some(default_name), Some("Save File As")),
        });
    }

    fn save(&mut self) {
        if let Some(target) = self.file_path.clone() {
            self.save_to(target);
        } else {
            self.request_save_as();
        }
    }

    fn language_label(&self) -> &'static str {
        match self.file_path.as_ref().and_then(|p| p.extension()).and_then(|e| e.to_str()) {
            Some("rs") => "Rust",
            Some("toml") => "TOML",
            Some("md") => "Markdown",
            Some("json") => "JSON",
            Some("sh") | Some("bash") => "Shell",
            _ => "Plain Text",
        }
    }

    fn ensure_cursor_visible(&mut self, max_lines: usize) {
        if self.buffer.cursor_row < self.scroll_row {
            self.scroll_row = self.buffer.cursor_row;
        } else if self.buffer.cursor_row >= self.scroll_row + max_lines.max(1) {
            self.scroll_row = self.buffer.cursor_row - max_lines.max(1) + 1;
        }
    }
}

fn syntax_line_color(line: &str, dark: bool, default_fg: Color) -> Color {
    let trim = line.trim_start();
    if trim.starts_with("//") || trim.starts_with('#') {
        return Color::from_rgb_hex(if dark { 0x6A9955 } else { 0x4E7A44 });
    }
    if trim.starts_with("fn ")
        || trim.starts_with("pub ")
        || trim.starts_with("struct ")
        || trim.starts_with("enum ")
        || trim.starts_with("impl ")
        || trim.starts_with("use ")
        || trim.starts_with("let ")
        || trim.starts_with("match ")
    {
        return Color::from_rgb_hex(if dark { 0x7AB8FF } else { 0x2060D8 });
    }
    if trim.contains('"') {
        return Color::from_rgb_hex(if dark { 0xE5A978 } else { 0xB34A12 });
    }
    default_fg
}

impl RageApp for EditorApp {
    fn title(&self) -> &str {
        if self.buffer.dirty {
            "Text Editor •"
        } else {
            "Text Editor"
        }
    }

    fn app_id(&self) -> &str {
        "org.rageos.Editor"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn has_pending_background(&self) -> bool {
        self.picker.is_some()
    }

    fn poll_background(&mut self) -> bool {
        let Some(p) = self.picker.take() else {
            return false;
        };
        match p.rx.try_recv() {
            Ok(Some(path)) => {
                match p.kind {
                    EditorPickerKind::Open => self.load_file(path),
                    EditorPickerKind::SaveAs => self.save_to(path),
                }
                true
            }
            Ok(None) | Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => {
                self.picker = Some(p);
                false
            }
        }
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 8.0;
        let w = (ctx.width - 28.0).max(200.0);
        let zoom_pct = ((self.font_size / 13.5) * 100.0).round() as u32;

        let next_w = 56.0;
        let find_x = (ctx.width - 14.0 - next_w - 6.0 - 150.0).max(372.0);
        let find_w = ((ctx.width - 14.0 - next_w - 6.0) - find_x).clamp(60.0, 160.0);
        let next_x = find_x + find_w + 6.0;
        let show_undo = find_x > 362.0;

        let accent = self.theme.palette().accent;
        let mut widgets = vec![
            Widget::GlassButton {
                rect: Rect::new(14.0, top, 52.0, 28.0),
                id: "new".into(),
                label: "New".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(72.0, top, 58.0, 28.0),
                id: "open".into(),
                label: "Open".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(136.0, top, 58.0, 28.0),
                id: "save".into(),
                label: "Save".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Stepper {
                rect: Rect::new(200.0, top, 68.0, 28.0),
                id: "zoom_step".into(),
                value: (self.font_size * 2.0).round() as i32,
                min: 20,
                max: 44,
            },
        ];
        if show_undo {
            widgets.push(Widget::GlassButton {
                rect: Rect::new(274.0, top, 42.0, 28.0),
                id: "undo".into(),
                label: "Undo".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            });
            widgets.push(Widget::GlassButton {
                rect: Rect::new(320.0, top, 42.0, 28.0),
                id: "redo".into(),
                label: "Redo".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            });
        }
        widgets.extend([
            Widget::TextInput {
                rect: Rect::new(find_x, top, find_w, 28.0),
                id: "find".into(),
                text: self.find_query.clone(),
                placeholder: "Find (Ctrl+F)...".into(),
            },
            Widget::GlassButton {
                rect: Rect::new(next_x, top, next_w, 28.0),
                id: "find_next".into(),
                label: "Next".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Label {
                rect: Rect::new(16.0, ctx.height - 24.0, (w - 196.0).max(80.0), 18.0),
                text: format!(
                    "Ln {}, Col {}  •  {} lines  •  {}",
                    self.buffer.cursor_row + 1,
                    self.buffer.cursor_col + 1,
                    self.buffer.lines.len(),
                    self.status
                ),
                size: 11.5,
                secondary: true,
            },
            Widget::Label {
                rect: Rect::new((ctx.width - 196.0).max(110.0), ctx.height - 24.0, 180.0, 18.0),
                text: format!("{}  •  UTF-8  •  {zoom_pct}%", self.language_label()),
                size: 11.5,
                secondary: true,
            },
        ]);
        if let Some((mx, my)) = self.context_menu {
            let menu_w = 186.0;
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(mx, my, menu_w, 0.0),
                id: "ed_ctx".into(),
                items: vec![
                    ("Open... (Ctrl+O)".into(), false),
                    ("Save (Ctrl+S)".into(), false),
                    ("Save As... (Ctrl+Shift+S)".into(), false),
                    ("New File".into(), false),
                    ("---".into(), false),
                    ("Undo (Ctrl+Z)".into(), false),
                    ("Redo (Ctrl+Y)".into(), false),
                ],
            });
        }
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        _ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let dark = matches!(self.theme.mode, ThemeMode::Dark);
        let palette = self.theme.palette();
        let top = self.theme.geometry.titlebar_height + 44.0;
        let area = Rect::new(14.0, top, (width - 28.0).max(200.0), (height - top - 34.0).max(120.0));
        let bg = palette.surface_bg;
        let gutter_bg = palette.alt_surface_bg;

        canvas.fill_continuous_rect(area.x, area.y, area.w, area.h, 12.0, bg);
        canvas.fill_continuous_rect(area.x, area.y, 48.0, area.h, 10.0, gutter_bg);
        canvas.fill_rounded_rect(area.x + 48.0, area.y + 4.0, 1.0, area.h - 8.0, 0.0, palette.separator);
        canvas.stroke_continuous_rect(area.x, area.y, area.w, area.h, 12.0, 1.0, palette.separator);

        let sample_w = fonts.measure_width_mono("MMMMMMMMMM", self.font_size) / 10.0;
        if sample_w > 1.0 {
            self.measured_char_w = sample_w;
        }
        let area_clip = canvas.push_clip(area.x + 2.0, area.y + 2.0, (area.w - 4.0).max(1.0), (area.h - 4.0).max(1.0));
        let line_h = (self.font_size * 1.48).round();
        let max_lines = (((area.h - 20.0).max(40.0)) / line_h) as usize;
        if self.scroll_to_cursor {
            self.ensure_cursor_visible(max_lines);
            self.scroll_to_cursor = false;
        }

        let visible = self
            .buffer
            .lines
            .iter()
            .enumerate()
            .skip(self.scroll_row)
            .take(max_lines);

        for (line_idx, text) in visible {
            let row = line_idx - self.scroll_row;
            let row_y = area.y + 10.0 + row as f32 * line_h;
            let baseline_y = row_y + line_h * 0.72;
            let is_cur = line_idx == self.buffer.cursor_row;

            if is_cur {
                canvas.fill_rounded_rect(
                    area.x + 49.0,
                    row_y,
                    area.w - 53.0,
                    line_h,
                    4.0,
                    palette.accent.with_alpha(if dark { 0.14 } else { 0.09 }),
                );
            }

            let num_s = format!("{:>3}", line_idx + 1);
            let num_col = if is_cur {
                palette.text_primary
            } else {
                palette.text_secondary
            };
            canvas.draw_text_tabular(fonts, &num_s, area.x + 12.0, baseline_y, 11.5, num_col, is_cur);

            let line_col = syntax_line_color(text, dark, palette.text_primary);
            canvas.draw_text_mono(fonts, text, area.x + 60.0, baseline_y, self.font_size, line_col);

            if is_cur {
                let prefix: String = text.chars().take(self.buffer.cursor_col).collect();
                let cx = area.x + 60.0 + fonts.measure_width_mono(&prefix, self.font_size);
                if cx < area.x + area.w - 10.0 {
                    canvas.fill_rounded_rect(cx, row_y + 2.0, 2.0, line_h - 4.0, 1.0, palette.accent);
                }
            }
        }
        canvas.restore_clip(area_clip);
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        if button == 0x111 {
            self.context_menu = Some((px, py));
            return true;
        }
        let top = self.theme.geometry.titlebar_height + 44.0;
        let area = Rect::new(14.0, top, (width - 28.0).max(200.0), (height - top - 34.0).max(120.0));
        if !area.contains(px, py) {
            return false;
        }
        let line_h = (self.font_size * 1.48).round();
        let row = ((py - area.y - 10.0).max(0.0) / line_h).floor() as usize;
        let target_row = (self.scroll_row + row).min(self.buffer.lines.len().saturating_sub(1));
        self.buffer.cursor_row = target_row;
        let char_est = ((px - area.x - 60.0).max(0.0) / self.measured_char_w.max(6.0)).round() as usize;
        self.buffer.cursor_col = char_est.min(self.buffer.lines[target_row].chars().count());
        true
    }

    fn on_scroll(&mut self, delta_y: f64) {
        if delta_y > 0.0 {
            self.scroll_row = (self.scroll_row + 2).min(self.buffer.lines.len().saturating_sub(1));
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
        if ctrl && (sym == Keysym::o || sym == Keysym::O) {
            self.request_open_file();
            return true;
        }
        if ctrl && (sym == Keysym::s || sym == Keysym::S) {
            if shift {
                self.request_save_as();
            } else {
                self.save();
            }
            return true;
        }
        if ctrl && (sym == Keysym::z || sym == Keysym::Z) {
            if self.buffer.undo() {
                self.status = "Undo".into();
            }
            return true;
        }
        if ctrl && (sym == Keysym::y || sym == Keysym::Y) {
            if self.buffer.redo() {
                self.status = "Redo".into();
            }
            return true;
        }
        if ctrl && (sym == Keysym::f || sym == Keysym::F) {
            if !self.find_query.is_empty() && !self.buffer.find_next(&self.find_query) {
                self.status = format!("Not found: {}", self.find_query);
            }
            return true;
        }
        if focused_input.is_some() {
            return false;
        }
        if sym == Keysym::Tab {
            for _ in 0..4 {
                self.buffer.insert_char(' ');
            }
            self.scroll_to_cursor = true;
            return true;
        }
        if ctrl && (sym == Keysym::c || sym == Keysym::C) {
            if let Some(line) = self.buffer.lines.get(self.buffer.cursor_row) {
                rage_ui::clipboard_set(line);
                self.status = "Copied current line".into();
            }
            return true;
        }
        if ctrl && (sym == Keysym::v || sym == Keysym::V) {
            if let Some(clip) = rage_ui::clipboard_get() {
                for ch in clip.chars() {
                    if ch == '\n' {
                        self.buffer.newline();
                    } else if !ch.is_control() {
                        self.buffer.insert_char(ch);
                    }
                }
                self.scroll_to_cursor = true;
                self.status = "Pasted from clipboard".into();
            }
            return true;
        }
        match sym {
            Keysym::Delete => {
                let line_len = self.buffer.lines[self.buffer.cursor_row].chars().count();
                if self.buffer.cursor_col < line_len {
                    self.buffer.move_right();
                    self.buffer.backspace();
                } else if self.buffer.cursor_row + 1 < self.buffer.lines.len() {
                    self.buffer.move_right();
                    self.buffer.backspace();
                }
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Page_Up => {
                self.buffer.cursor_row = self.buffer.cursor_row.saturating_sub(15);
                let max_col = self.buffer.lines[self.buffer.cursor_row].chars().count();
                self.buffer.cursor_col = self.buffer.cursor_col.min(max_col);
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Page_Down => {
                self.buffer.cursor_row =
                    (self.buffer.cursor_row + 15).min(self.buffer.lines.len().saturating_sub(1));
                let max_col = self.buffer.lines[self.buffer.cursor_row].chars().count();
                self.buffer.cursor_col = self.buffer.cursor_col.min(max_col);
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Left => {
                self.buffer.move_left();
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Right => {
                self.buffer.move_right();
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Up => {
                self.buffer.move_up();
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Down => {
                self.buffer.move_down();
                self.scroll_to_cursor = true;
                true
            }
            Keysym::Home => {
                self.buffer.cursor_col = 0;
                self.scroll_to_cursor = true;
                true
            }
            Keysym::End => {
                self.buffer.cursor_col = self.buffer.lines[self.buffer.cursor_row].chars().count();
                self.scroll_to_cursor = true;
                true
            }
            _ => false,
        }
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("ed_ctx", ActionValue::Bool(false)) => self.context_menu = None,
            ("ed_ctx", ActionValue::Index(i)) => {
                self.context_menu = None;
                match i {
                    0 => self.request_open_file(),
                    1 => self.save(),
                    2 => self.request_save_as(),
                    3 => {
                        self.file_path = None;
                        self.buffer = EditorBuffer::default();
                        self.scroll_row = 0;
                        self.status = "Untitled".into();
                    }
                    5 => {
                        self.buffer.undo();
                    }
                    6 => {
                        self.buffer.redo();
                    }
                    _ => {}
                }
            }
            ("new", ActionValue::Trigger) => {
                self.file_path = None;
                self.buffer = EditorBuffer::default();
                self.scroll_row = 0;
                self.status = "Untitled".into();
            }
            ("open", ActionValue::Trigger) => self.request_open_file(),
            ("save", ActionValue::Trigger) => self.save(),
            ("undo", ActionValue::Trigger) => {
                self.buffer.undo();
            }
            ("redo", ActionValue::Trigger) => {
                self.buffer.redo();
            }
            ("find", ActionValue::Text(t)) => {
                self.find_query = t;
            }
            ("find_next", ActionValue::Trigger) => {
                if !self.buffer.find_next(&self.find_query) {
                    self.status = format!("Not found: {}", self.find_query);
                }
            }
            ("zoom_in", ActionValue::Trigger) => self.font_size = (self.font_size + 1.5).min(22.0),
            ("zoom_out", ActionValue::Trigger) => self.font_size = (self.font_size - 1.5).max(10.0),
            ("zoom_step", ActionValue::Bool(inc)) => {
                let delta = if inc { 1.5 } else { -1.5 };
                self.font_size = (self.font_size + delta).clamp(10.0, 22.0);
            }
            _ => {}
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id == "find" {
            match key {
                KeyInput::Char(c) => self.find_query.push(c),
                KeyInput::Backspace => {
                    self.find_query.pop();
                }
                KeyInput::Enter => {
                    self.buffer.find_next(&self.find_query);
                }
            }
            return;
        }
        match key {
            KeyInput::Char(c) => {
                self.buffer.insert_char(c);
                self.scroll_to_cursor = true;
            }
            KeyInput::Backspace => {
                self.buffer.backspace();
                self.scroll_to_cursor = true;
            }
            KeyInput::Enter => {
                self.buffer.newline();
                self.scroll_to_cursor = true;
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args().nth(1).map(PathBuf::from);
    run_app(EditorApp::open(arg), 900, 640)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_multiline_text_buffer() {
        let mut buf = EditorBuffer::default();
        buf.insert_char('R');
        buf.insert_char('O');
        buf.newline();
        buf.insert_char('S');
        buf.backspace();
        buf.backspace();
        assert_eq!(buf.to_text(), "RO");
        assert!(buf.undo());
        assert!(buf.redo());
        let mut search_buf = EditorBuffer::from_text("hello world\nrage os");
        assert!(search_buf.find_next("rage"));
        assert_eq!((search_buf.cursor_row, search_buf.cursor_col), (1, 0));
    }
}
