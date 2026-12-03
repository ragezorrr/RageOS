//! RageOS Terminal Emulator powered by POSIX PTY (`libc::openpty`), full VT100/xterm-256color
//! cell-grid emulation (supporting `vim`, `htop`, `less`, `tmux`), alternate screen buffer, and multi-tab shells.

use std::{
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, RawFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, run_app, ActionValue, Canvas, FontCache, KeyInput, Keysym, RageApp,
    Rect, ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

const MAX_SCROLLBACK: usize = 600;
const DEFAULT_COLS: usize = 80;
const DEFAULT_ROWS: usize = 24;
const DEFAULT_WIN_W: f32 = 780.0;
const DEFAULT_WIN_H: f32 = 480.0;

fn row_is_blank(row: &[TermCell]) -> bool {
    row.iter()
        .all(|c| c.ch == ' ' && c.bg.is_none() && !c.inverse)
}

fn line_height_for_font(font_size: f32) -> f32 {
    (font_size * 1.42).round().max(14.0)
}

fn grid_dims_for_viewport(
    width: f32,
    height: f32,
    titlebar_height: f32,
    cell_w: f32,
    line_h: f32,
) -> (u16, u16) {
    let top = titlebar_height + 1.0;
    let rows = (((height - top - 20.0).max(60.0)) / line_h) as u16;
    let cols = (((width - 28.0).max(160.0)) / cell_w) as u16;
    (cols.max(20), rows.max(4))
}

/// Computes terminal scrollbar track and thumb geometry when scrollback is non-empty.
fn scrollbar_geometry(
    width: f32,
    height: f32,
    top: f32,
    vis_rows: usize,
    sb_len: usize,
    scroll_back: usize,
) -> Option<(f32, f32, f32, f32, f32)> {
    if sb_len == 0 {
        return None;
    }
    let term_h = (height - top).max(1.0);
    let sb_y = top + 10.0;
    let sb_h = (term_h - 20.0).max(20.0);
    let total = sb_len + vis_rows.max(1);
    let vis = (vis_rows as f32 / total as f32).clamp(0.12, 1.0);
    let thumb_h = (sb_h * vis).max(24.0);
    let ratio = 1.0 - (scroll_back.min(sb_len) as f32 / sb_len as f32);
    let thumb_y = sb_y + (sb_h - thumb_h) * ratio;
    Some((width - 8.0, sb_y, sb_h, thumb_y, thumb_h))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EscState {
    #[default]
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCell {
    pub ch: char,
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub bold: bool,
    pub inverse: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: None,
            bg: None,
            bold: false,
            inverse: false,
        }
    }
}

/// Full VT100 / xterm-256color cell-grid terminal state with scrollback and alternate screen.
pub struct TermBuffer {
    pub cols: usize,
    pub rows: usize,
    pub grid: Vec<Vec<TermCell>>,
    pub scrollback: Vec<Vec<TermCell>>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub in_alt_screen: bool,
    pub window_title: Option<String>,
    alt_saved_grid: Option<Vec<Vec<TermCell>>>,
    alt_saved_cursor: (usize, usize),
    saved_cursor: (usize, usize),
    scroll_top: usize,
    scroll_bottom: usize,
    esc: EscState,
    csi_buf: String,
    osc_buf: String,
    utf8_pending: Vec<u8>,
    cur_fg: Option<u32>,
    cur_bg: Option<u32>,
    cur_bold: bool,
    cur_inverse: bool,
}

impl Default for TermBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_COLS, DEFAULT_ROWS)
    }
}

fn ansi_16_color(idx: u32) -> u32 {
    match idx {
        0 => 0x2E3440,
        1 => 0xFF5C6D,
        2 => 0x35BF56,
        3 => 0xFEA042,
        4 => 0x3385FF,
        5 => 0xCA64AC,
        6 => 0x36CFC9,
        7 => 0xEAECEF,
        8 => 0x6C7582,
        9 => 0xFF8592,
        10 => 0x63D87D,
        11 => 0xFFB86C,
        12 => 0x69A8FF,
        13 => 0xE084C8,
        14 => 0x66E3DD,
        _ => 0xFFFFFF,
    }
}

fn ansi_256_color(n: u32) -> u32 {
    if n < 16 {
        return ansi_16_color(n);
    }
    if n < 232 {
        let v = n - 16;
        let r = (v / 36) % 6;
        let g = (v / 6) % 6;
        let b = v % 6;
        let map = |c: u32| if c == 0 { 0 } else { 55 + c * 40 };
        return (map(r) << 16) | (map(g) << 8) | map(b);
    }
    let gray = 8 + (n.min(255) - 232) * 10;
    (gray << 16) | (gray << 8) | gray
}

impl TermBuffer {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(10);
        let rows = rows.max(4);
        Self {
            cols,
            rows,
            grid: vec![vec![TermCell::default(); cols]; rows],
            scrollback: Vec::new(),
            cursor_row: 0,
            cursor_col: 0,
            in_alt_screen: false,
            window_title: None,
            alt_saved_grid: None,
            alt_saved_cursor: (0, 0),
            saved_cursor: (0, 0),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            esc: EscState::Ground,
            csi_buf: String::new(),
            osc_buf: String::new(),
            utf8_pending: Vec::new(),
            cur_fg: None,
            cur_bg: None,
            cur_bold: false,
            cur_inverse: false,
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(10);
        let rows = rows.max(4);
        if cols == self.cols && rows == self.rows {
            return;
        }
        for line in &mut self.grid {
            line.resize(cols, TermCell::default());
        }
        while self.grid.len() < rows {
            self.grid.push(vec![TermCell::default(); cols]);
        }
        while self.grid.len() > rows {
            if !self.in_alt_screen {
                // Trim unused blank rows below the cursor before pushing history into scrollback.
                if self.grid.len() - 1 > self.cursor_row
                    && self.grid.last().is_some_and(|r| row_is_blank(r))
                {
                    self.grid.pop();
                } else {
                    let top = self.grid.remove(0);
                    self.push_scrollback(top);
                    self.cursor_row = self.cursor_row.saturating_sub(1);
                }
            } else {
                self.grid.pop();
            }
        }
        self.cols = cols;
        self.rows = rows;
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.cursor_row = self.cursor_row.min(rows - 1);
        self.cursor_col = self.cursor_col.min(cols - 1);
    }

    pub fn plain_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for row in &self.grid {
            let s: String = row.iter().map(|c| c.ch).collect();
            out.push(s.trim_end().to_string());
        }
        while out.len() > 1 && out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out
    }

    fn blank_row(&self) -> Vec<TermCell> {
        vec![TermCell::default(); self.cols]
    }

    fn push_scrollback(&mut self, row: Vec<TermCell>) {
        if self.in_alt_screen {
            return;
        }
        self.scrollback.push(row);
        if self.scrollback.len() > MAX_SCROLLBACK {
            self.scrollback.remove(0);
        }
    }

    fn scroll_up_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        if top > bottom {
            return;
        }
        for _ in 0..count {
            let removed = self.grid.remove(top);
            if top == 0 {
                self.push_scrollback(removed);
            }
            self.grid.insert(bottom, self.blank_row());
        }
    }

    fn scroll_down_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        if top > bottom {
            return;
        }
        for _ in 0..count {
            self.grid.remove(bottom);
            self.grid.insert(top, self.blank_row());
        }
    }

    fn line_feed(&mut self) {
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up_region(1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn put_char(&mut self, ch: char) {
        if self.cursor_col >= self.cols {
            self.cursor_col = 0;
            self.line_feed();
        }
        self.grid[self.cursor_row][self.cursor_col] = TermCell {
            ch,
            fg: self.cur_fg,
            bg: self.cur_bg,
            bold: self.cur_bold,
            inverse: self.cur_inverse,
        };
        self.cursor_col += 1;
    }

    fn enter_alt_screen(&mut self) {
        if self.in_alt_screen {
            return;
        }
        self.alt_saved_grid = Some(std::mem::replace(
            &mut self.grid,
            vec![vec![TermCell::default(); self.cols]; self.rows],
        ));
        self.alt_saved_cursor = (self.cursor_row, self.cursor_col);
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.in_alt_screen = true;
    }

    fn leave_alt_screen(&mut self) {
        if !self.in_alt_screen {
            return;
        }
        if let Some(mut saved) = self.alt_saved_grid.take() {
            for row in &mut saved {
                row.resize(self.cols, TermCell::default());
            }
            saved.resize(self.rows, self.blank_row());
            self.grid = saved;
        }
        self.cursor_row = self.alt_saved_cursor.0.min(self.rows - 1);
        self.cursor_col = self.alt_saved_cursor.1.min(self.cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.in_alt_screen = false;
    }

    fn apply_sgr(&mut self, params: &[u32]) {
        if params.is_empty() {
            self.cur_fg = None;
            self.cur_bg = None;
            self.cur_bold = false;
            self.cur_inverse = false;
            return;
        }
        let mut i = 0;
        while i < params.len() {
            match params[i] {
                0 => {
                    self.cur_fg = None;
                    self.cur_bg = None;
                    self.cur_bold = false;
                    self.cur_inverse = false;
                }
                1 => self.cur_bold = true,
                7 => self.cur_inverse = true,
                22 => self.cur_bold = false,
                27 => self.cur_inverse = false,
                30..=37 => self.cur_fg = Some(ansi_16_color(params[i] - 30)),
                39 => self.cur_fg = None,
                40..=47 => self.cur_bg = Some(ansi_16_color(params[i] - 40)),
                49 => self.cur_bg = None,
                90..=97 => self.cur_fg = Some(ansi_16_color(params[i] - 90 + 8)),
                100..=107 => self.cur_bg = Some(ansi_16_color(params[i] - 100 + 8)),
                38 if i + 2 < params.len() && params[i + 1] == 5 => {
                    self.cur_fg = Some(ansi_256_color(params[i + 2]));
                    i += 2;
                }
                48 if i + 2 < params.len() && params[i + 1] == 5 => {
                    self.cur_bg = Some(ansi_256_color(params[i + 2]));
                    i += 2;
                }
                38 if i + 4 < params.len() && params[i + 1] == 2 => {
                    let rgb = ((params[i + 2].min(255)) << 16)
                        | ((params[i + 3].min(255)) << 8)
                        | params[i + 4].min(255);
                    self.cur_fg = Some(rgb);
                    i += 4;
                }
                48 if i + 4 < params.len() && params[i + 1] == 2 => {
                    let rgb = ((params[i + 2].min(255)) << 16)
                        | ((params[i + 3].min(255)) << 8)
                        | params[i + 4].min(255);
                    self.cur_bg = Some(rgb);
                    i += 4;
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn apply_csi(&mut self, final_ch: char) {
        let raw = self.csi_buf.clone();
        self.csi_buf.clear();
        let private = raw.starts_with('?');
        let trimmed = raw.trim_start_matches(['?', '>', '!']);
        let params: Vec<u32> = if trimmed.is_empty() {
            Vec::new()
        } else {
            trimmed
                .split(';')
                .map(|p| p.parse::<u32>().unwrap_or(0))
                .collect()
        };
        let p0 = params.first().copied().unwrap_or(0);
        let p0_nz = p0.max(1) as usize;
        let p1_nz = params.get(1).copied().unwrap_or(1).max(1) as usize;

        if private {
            match final_ch {
                'h' if params.iter().any(|&p| p == 1049 || p == 1047 || p == 47) => {
                    self.enter_alt_screen();
                }
                'l' if params.iter().any(|&p| p == 1049 || p == 1047 || p == 47) => {
                    self.leave_alt_screen();
                }
                _ => {}
            }
            return;
        }

        match final_ch {
            'm' => self.apply_sgr(&params),
            'H' | 'f' => {
                self.cursor_row = p0_nz.saturating_sub(1).min(self.rows - 1);
                self.cursor_col = p1_nz.saturating_sub(1).min(self.cols - 1);
            }
            'A' => self.cursor_row = self.cursor_row.saturating_sub(p0_nz),
            'B' => self.cursor_row = (self.cursor_row + p0_nz).min(self.rows - 1),
            'C' => self.cursor_col = (self.cursor_col + p0_nz).min(self.cols - 1),
            'D' => self.cursor_col = self.cursor_col.saturating_sub(p0_nz),
            'G' => self.cursor_col = p0_nz.saturating_sub(1).min(self.cols - 1),
            'd' => self.cursor_row = p0_nz.saturating_sub(1).min(self.rows - 1),
            'J' => match p0 {
                0 => {
                    for c in self.cursor_col.min(self.cols)..self.cols {
                        self.grid[self.cursor_row][c] = TermCell::default();
                    }
                    for r in (self.cursor_row + 1)..self.rows {
                        self.grid[r] = self.blank_row();
                    }
                }
                1 => {
                    for r in 0..self.cursor_row {
                        self.grid[r] = self.blank_row();
                    }
                    for c in 0..=self.cursor_col.min(self.cols - 1) {
                        self.grid[self.cursor_row][c] = TermCell::default();
                    }
                }
                2 | 3 => {
                    for r in 0..self.rows {
                        self.grid[r] = self.blank_row();
                    }
                }
                _ => {}
            },
            'K' => match p0 {
                0 => {
                    for c in self.cursor_col.min(self.cols)..self.cols {
                        self.grid[self.cursor_row][c] = TermCell::default();
                    }
                }
                1 => {
                    for c in 0..=self.cursor_col.min(self.cols - 1) {
                        self.grid[self.cursor_row][c] = TermCell::default();
                    }
                }
                2 => {
                    self.grid[self.cursor_row] = self.blank_row();
                }
                _ => {}
            },
            'L' => {
                let n = p0_nz.min(self.rows);
                let top = self.scroll_top.min(self.rows - 1);
                let bottom = self.scroll_bottom.min(self.rows - 1);
                if self.cursor_row >= top && self.cursor_row <= bottom {
                    for _ in 0..n {
                        self.grid.remove(bottom);
                        self.grid.insert(self.cursor_row, self.blank_row());
                    }
                }
            }
            'M' => {
                let n = p0_nz.min(self.rows);
                let top = self.scroll_top.min(self.rows - 1);
                let bottom = self.scroll_bottom.min(self.rows - 1);
                if self.cursor_row >= top && self.cursor_row <= bottom {
                    for _ in 0..n {
                        self.grid.remove(self.cursor_row);
                        self.grid.insert(bottom, self.blank_row());
                    }
                }
            }
            'P' => {
                let n = p0_nz.min(self.cols);
                let row = &mut self.grid[self.cursor_row];
                let col = self.cursor_col.min(self.cols);
                for _ in 0..n {
                    if col < row.len() {
                        row.remove(col);
                        row.push(TermCell::default());
                    }
                }
            }
            '@' => {
                let n = p0_nz.min(self.cols);
                let row = &mut self.grid[self.cursor_row];
                let col = self.cursor_col.min(self.cols);
                for _ in 0..n {
                    if col < row.len() {
                        row.pop();
                        row.insert(col, TermCell::default());
                    }
                }
            }
            'S' => self.scroll_up_region(p0_nz.min(self.rows)),
            'T' => self.scroll_down_region(p0_nz.min(self.rows)),
            'r' => {
                let top = params.first().copied().unwrap_or(1).max(1) as usize - 1;
                let bot = params
                    .get(1)
                    .copied()
                    .filter(|&v| v > 0)
                    .map(|v| v as usize - 1)
                    .unwrap_or(self.rows - 1);
                if top < bot && bot < self.rows {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_row = 0;
                self.cursor_col = 0;
            }
            's' => self.saved_cursor = (self.cursor_row, self.cursor_col),
            'u' => {
                self.cursor_row = self.saved_cursor.0.min(self.rows - 1);
                self.cursor_col = self.saved_cursor.1.min(self.cols - 1);
            }
            _ => {}
        }
    }

    fn apply_osc(&mut self) {
        let raw = std::mem::take(&mut self.osc_buf);
        if let Some((code, rest)) = raw.split_once(';') {
            if matches!(code, "0" | "2") {
                let title = rest.trim();
                self.window_title = if title.is_empty() {
                    None
                } else {
                    Some(title.to_string())
                };
            }
        }
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) {
        self.utf8_pending.extend_from_slice(bytes);
        let mut decoded = String::new();
        let mut cursor = 0;
        while cursor < self.utf8_pending.len() {
            match std::str::from_utf8(&self.utf8_pending[cursor..]) {
                Ok(valid) => {
                    decoded.push_str(valid);
                    cursor = self.utf8_pending.len();
                }
                Err(e) => {
                    let valid_len = e.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(s) = std::str::from_utf8(&self.utf8_pending[cursor..cursor + valid_len]) {
                            decoded.push_str(s);
                        }
                        cursor += valid_len;
                    }
                    if let Some(err_len) = e.error_len() {
                        decoded.push('\u{FFFD}');
                        cursor += err_len;
                    } else {
                        break; // Incomplete multi-byte sequence at tail; wait for next read()
                    }
                }
            }
        }
        self.utf8_pending.drain(..cursor);
        for ch in decoded.chars() {
            match self.esc {
                EscState::Ground => match ch {
                    '\x1b' => self.esc = EscState::Esc,
                    '\r' => self.cursor_col = 0,
                    '\n' | '\x0b' | '\x0c' => self.line_feed(),
                    '\t' => {
                        let next_stop = ((self.cursor_col / 8) + 1) * 8;
                        self.cursor_col = next_stop.min(self.cols - 1);
                    }
                    '\x08' => {
                        self.cursor_col = self.cursor_col.saturating_sub(1);
                    }
                    c if !c.is_control() => self.put_char(c),
                    _ => {}
                },
                EscState::Esc => {
                    self.csi_buf.clear();
                    match ch {
                        '[' => self.esc = EscState::Csi,
                        ']' => {
                            self.osc_buf.clear();
                            self.esc = EscState::Osc;
                        }
                        'M' => {
                            if self.cursor_row == self.scroll_top {
                                self.scroll_down_region(1);
                            } else {
                                self.cursor_row = self.cursor_row.saturating_sub(1);
                            }
                            self.esc = EscState::Ground;
                        }
                        '7' => {
                            self.saved_cursor = (self.cursor_row, self.cursor_col);
                            self.esc = EscState::Ground;
                        }
                        '8' => {
                            self.cursor_row = self.saved_cursor.0.min(self.rows - 1);
                            self.cursor_col = self.saved_cursor.1.min(self.cols - 1);
                            self.esc = EscState::Ground;
                        }
                        'c' => {
                            *self = Self::new(self.cols, self.rows);
                        }
                        _ => self.esc = EscState::Ground,
                    }
                }
                EscState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.apply_csi(ch);
                        self.esc = EscState::Ground;
                    } else {
                        self.csi_buf.push(ch);
                    }
                }
                EscState::Osc => {
                    if ch == '\x07' {
                        self.apply_osc();
                        self.esc = EscState::Ground;
                    } else if ch == '\x1b' {
                        self.esc = EscState::OscEsc;
                    } else if self.osc_buf.len() < 160 && !ch.is_control() {
                        self.osc_buf.push(ch);
                    }
                }
                EscState::OscEsc => {
                    if ch == '\\' {
                        self.apply_osc();
                    } else {
                        self.osc_buf.clear();
                    }
                    self.esc = EscState::Ground;
                }
            }
        }
    }
}

fn spawn_pty_shell(cols: u16, rows: u16) -> Option<(File, File, libc::pid_t)> {
    // Prepare all heap allocations and C strings BEFORE fork() so child only calls async-signal-safe libc APIs.
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    let c_shell = CString::new(shell).unwrap_or_else(|_| CString::new("/bin/sh").unwrap());
    let term_key = CString::new("TERM").ok()?;
    let term_val = CString::new("xterm-256color").ok()?;

    let mut master: RawFd = -1;
    let mut slave: RawFd = -1;
    let mut initial_ws = libc::winsize {
        ws_row: rows.max(4),
        ws_col: cols.max(20),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut initial_ws,
        )
    };
    if rc != 0 {
        return None;
    }

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        unsafe {
            libc::close(master);
            libc::close(slave);
        }
        return None;
    }
    if pid == 0 {
        unsafe {
            libc::close(master);
            libc::setsid();
            libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave, 0);
            libc::dup2(slave, 1);
            libc::dup2(slave, 2);
            if slave > 2 {
                libc::close(slave);
            }
            libc::setenv(term_key.as_ptr(), term_val.as_ptr(), 1);
            let argv = [c_shell.as_ptr(), std::ptr::null()];
            libc::execvp(c_shell.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }

    unsafe {
        libc::close(slave);
    }
    let reader = unsafe { File::from_raw_fd(master) };
    let writer = reader.try_clone().ok()?;
    Some((reader, writer, pid))
}

#[derive(Clone, Copy)]
struct TermPalettePreset {
    name: &'static str,
    bg_hex: u32,
    surface_hex: u32,
    fg_hex: u32,
    dark: bool,
}

const TERM_PALETTES: [TermPalettePreset; 3] = [
    TermPalettePreset {
        name: "Graphite",
        bg_hex: 0x16171A,
        surface_hex: 0x212328,
        fg_hex: 0xEAECEF,
        dark: true,
    },
    TermPalettePreset {
        name: "Nord",
        bg_hex: 0x1E2430,
        surface_hex: 0x2B3342,
        fg_hex: 0xE5E9F0,
        dark: true,
    },
    TermPalettePreset {
        name: "Paper",
        bg_hex: 0xF7F8FA,
        surface_hex: 0xEAECF0,
        fg_hex: 0x1D1E22,
        dark: false,
    },
];

struct TermTab {
    title: String,
    buffer: Arc<Mutex<TermBuffer>>,
    dirty: Arc<AtomicBool>,
    pty_writer: Option<File>,
    child_pid: Option<libc::pid_t>,
    last_dims: (u16, u16),
    scroll_back: usize,
}

impl Drop for TermTab {
    fn drop(&mut self) {
        if let Some(pid) = self.child_pid {
            unsafe {
                libc::kill(pid, libc::SIGHUP);
                let mut status: libc::c_int = 0;
                libc::waitpid(pid, &mut status, libc::WNOHANG);
            }
        }
    }
}

impl TermTab {
    fn spawn(idx: usize, cols: u16, rows: u16) -> Self {
        let cols = cols.max(20);
        let rows = rows.max(4);
        let buffer = Arc::new(Mutex::new(TermBuffer::new(cols as usize, rows as usize)));
        let dirty = Arc::new(AtomicBool::new(true));
        let pty = spawn_pty_shell(cols, rows);
        let (pty_writer, child_pid) = if let Some((mut reader, writer, pid)) = pty {
            let buf_ref = buffer.clone();
            let dirty_ref = dirty.clone();
            std::thread::spawn(move || {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = reader.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = buf_ref.lock() {
                        guard.push_bytes(&tmp[..n]);
                    }
                    dirty_ref.store(true, Ordering::Release);
                }
                unsafe {
                    let mut status: libc::c_int = 0;
                    libc::waitpid(pid, &mut status, 0);
                }
            });
            (Some(writer), Some(pid))
        } else {
            if let Ok(mut g) = buffer.lock() {
                g.push_bytes(b"\x1b[33mRageOS Terminal: PTY unavailable\x1b[0m\r\n");
            }
            (None, None)
        };
        Self {
            title: format!("Shell {idx}"),
            buffer,
            dirty,
            pty_writer,
            child_pid,
            last_dims: (cols, rows),
            scroll_back: 0,
        }
    }

    fn sync_pty_winsize(&mut self, cols: u16, rows: u16) {
        if (cols, rows) == self.last_dims {
            return;
        }
        self.last_dims = (cols, rows);
        if let Ok(mut guard) = self.buffer.lock() {
            guard.resize(cols as usize, rows as usize);
        }
        self.clamp_scroll_back();
        if let Some(w) = &self.pty_writer {
            let ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            unsafe {
                libc::ioctl(w.as_raw_fd(), libc::TIOCSWINSZ, &ws);
            }
        }
    }

    fn max_scrollback(&self) -> usize {
        if let Ok(guard) = self.buffer.lock() {
            if guard.in_alt_screen {
                0
            } else {
                guard.scrollback.len().min(MAX_SCROLLBACK)
            }
        } else {
            0
        }
    }

    fn clamp_scroll_back(&mut self) {
        let max_sb = self.max_scrollback();
        self.scroll_back = self.scroll_back.min(max_sb);
    }

    fn write_pty(&mut self, data: &[u8]) {
        if let Some(w) = &mut self.pty_writer {
            let _ = w.write_all(data);
            let _ = w.flush();
        }
        self.scroll_back = 0;
    }

    fn snapshot_visible_rows(&self) -> (Vec<Vec<TermCell>>, (usize, usize), usize, bool) {
        let guard = self.buffer.lock().expect("term buffer");
        let vis_rows = guard.rows;
        let sb = if guard.in_alt_screen {
            0
        } else {
            self.scroll_back.min(guard.scrollback.len())
        };
        let mut combined: Vec<Vec<TermCell>> = Vec::with_capacity(vis_rows);
        if sb > 0 {
            let sb_start = guard.scrollback.len().saturating_sub(sb);
            for r in &guard.scrollback[sb_start..] {
                if combined.len() < vis_rows {
                    combined.push(r.clone());
                }
            }
        }
        for r in &guard.grid {
            if combined.len() < vis_rows {
                combined.push(r.clone());
            }
        }
        (
            combined,
            (guard.cursor_row, guard.cursor_col),
            guard.scrollback.len(),
            guard.in_alt_screen,
        )
    }

    fn display_title(&self) -> String {
        if let Ok(guard) = self.buffer.lock() {
            if let Some(title) = &guard.window_title {
                let t = title.trim();
                if !t.is_empty() {
                    return t.chars().take(24).collect();
                }
            }
        }
        self.title.clone()
    }
}

fn normalize_selection(a: (usize, usize), b: (usize, usize)) -> ((usize, usize), (usize, usize)) {
    if a.0 < b.0 || (a.0 == b.0 && a.1 <= b.1) {
        (a, b)
    } else {
        (b, a)
    }
}

fn cell_in_selection(
    row: usize,
    col: usize,
    sel: Option<((usize, usize), (usize, usize))>,
) -> bool {
    let Some(((r0, c0), (r1, c1))) = sel else {
        return false;
    };
    if row < r0 || row > r1 {
        return false;
    }
    if r0 == r1 {
        col >= c0 && col <= c1
    } else if row == r0 {
        col >= c0
    } else if row == r1 {
        col <= c1
    } else {
        true
    }
}

fn extract_selected_text_from_rows(
    rows: &[Vec<TermCell>],
    a: (usize, usize),
    b: (usize, usize),
) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let ((r0, c0), (r1, c1)) = normalize_selection(a, b);
    let r_end = r1.min(rows.len() - 1);
    let mut lines = Vec::new();
    for (r_idx, row) in rows.iter().enumerate().take(r_end + 1).skip(r0.min(r_end)) {
        if row.is_empty() {
            lines.push(String::new());
            continue;
        }
        let max_c = row.len() - 1;
        let start_c = if r_idx == r0 { c0.min(max_c) } else { 0 };
        let end_c = if r_idx == r1 { c1.min(max_c) } else { max_c };
        if start_c <= end_c {
            let line: String = row[start_c..=end_c].iter().map(|c| c.ch).collect();
            lines.push(line.trim_end().to_string());
        } else {
            lines.push(String::new());
        }
    }
    lines.join("\n").trim_end().to_string()
}

struct TerminalApp {
    theme: RageTheme,
    tabs: Vec<TermTab>,
    active_tab: usize,
    palette_idx: usize,
    user_overrode_palette: bool,
    font_size: f32,
    measured_cell_w: f32,
    current_dims: (u16, u16),
    context_menu: Option<(f32, f32)>,
    selection: Option<((usize, usize), (usize, usize))>,
    selecting: bool,
    scrollbar_dragging: bool,
}

impl TerminalApp {
    fn new() -> Self {
        let theme = RageTheme {
            mode: ThemeMode::Dark,
            ..RageTheme::default()
        };
        let font_size = 13.5_f32;
        let mut fonts = FontCache::new();
        let sampled_w = fonts.measure_width_mono("MMMMMMMMMM", font_size) / 10.0;
        let measured_cell_w = if sampled_w > 1.0 { sampled_w } else { font_size * 0.61 };
        let line_h = line_height_for_font(font_size);
        let init_dims = grid_dims_for_viewport(
            DEFAULT_WIN_W,
            DEFAULT_WIN_H,
            theme.geometry.titlebar_height,
            measured_cell_w.max(6.5),
            line_h,
        );
        Self {
            theme,
            tabs: vec![TermTab::spawn(1, init_dims.0, init_dims.1)],
            active_tab: 0,
            palette_idx: 0,
            user_overrode_palette: false,
            font_size,
            measured_cell_w,
            current_dims: init_dims,
            context_menu: None,
            selection: None,
            selecting: false,
            scrollbar_dragging: false,
        }
    }

    fn current_tab_mut(&mut self) -> Option<&mut TermTab> {
        self.tabs.get_mut(self.active_tab)
    }

    fn cell_metrics(&self) -> (f32, f32) {
        let cell_w = self.measured_cell_w.max(6.5);
        let line_h = line_height_for_font(self.font_size);
        (cell_w, line_h)
    }

    fn update_scroll_from_pointer(&mut self, py: f32, width: f32, height: f32) -> bool {
        let top = self.theme.geometry.titlebar_height + 1.0;
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return false;
        };
        let (vis_rows, sb_len, in_alt) = if let Ok(g) = tab.buffer.lock() {
            (g.rows, g.scrollback.len().min(MAX_SCROLLBACK), g.in_alt_screen)
        } else {
            return false;
        };
        if in_alt || sb_len == 0 {
            tab.scroll_back = 0;
            return false;
        }
        let Some((_, sb_y, sb_h, _, thumb_h)) =
            scrollbar_geometry(width, height, top, vis_rows, sb_len, tab.scroll_back)
        else {
            return false;
        };
        let travel = (sb_h - thumb_h).max(1.0);
        let ratio = ((py - thumb_h * 0.5 - sb_y) / travel).clamp(0.0, 1.0);
        let next = ((1.0 - ratio) * sb_len as f32).round() as usize;
        let clamped = next.min(sb_len);
        if clamped != tab.scroll_back {
            tab.scroll_back = clamped;
            true
        } else {
            false
        }
    }

    fn sync_palette_theme(&mut self) {
        self.theme.mode = if TERM_PALETTES[self.palette_idx].dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
    }

    fn new_tab(&mut self) {
        let next_idx = self.tabs.len() + 1;
        let (cols, rows) = self.current_dims;
        self.tabs.push(TermTab::spawn(next_idx, cols, rows));
        self.active_tab = self.tabs.len() - 1;
        self.selection = None;
        self.selecting = false;
        self.scrollbar_dragging = false;
    }

    fn close_active_tab(&mut self) {
        if self.tabs.len() > 1 {
            self.tabs.remove(self.active_tab);
            self.active_tab = self.active_tab.min(self.tabs.len() - 1);
            self.selection = None;
            self.selecting = false;
        }
    }

    fn clear_terminal(&mut self) {
        self.selection = None;
        if let Some(tab) = self.current_tab_mut() {
            tab.write_pty(b"\x1b[2J\x1b[3J\x1b[H");
        }
    }

    fn paste_clipboard(&mut self) {
        if let Some(clip) = rage_ui::clipboard_get() {
            self.selection = None;
            if let Some(tab) = self.current_tab_mut() {
                tab.write_pty(clip.as_bytes());
            }
        }
    }

    fn copy_selection_or_visible(&self) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let text = if let Some((a, b)) = self.selection {
            let (rows, _, _, _) = tab.snapshot_visible_rows();
            extract_selected_text_from_rows(&rows, a, b)
        } else if let Ok(guard) = tab.buffer.lock() {
            guard
                .grid
                .iter()
                .map(|r| r.iter().map(|c| c.ch).collect::<String>().trim_end().to_string())
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        } else {
            String::new()
        };
        if !text.is_empty() {
            rage_ui::clipboard_set(&text);
        }
    }

    fn cycle_palette(&mut self) {
        self.user_overrode_palette = true;
        self.palette_idx = (self.palette_idx + 1) % TERM_PALETTES.len();
        self.sync_palette_theme();
    }

    fn zoom_by(&mut self, delta: f32) {
        self.font_size = (self.font_size + delta).clamp(10.0, 24.0);
        self.selection = None;
    }

    fn reset_zoom(&mut self) {
        self.font_size = 13.5;
        self.selection = None;
    }

    fn write_pty_and_clear(&mut self, data: &[u8]) {
        self.selection = None;
        self.selecting = false;
        if let Some(tab) = self.current_tab_mut() {
            tab.write_pty(data);
        }
    }

    fn viewport_pos_to_cell(&self, px: f32, py: f32) -> (usize, usize) {
        let (cell_w, line_h) = self.cell_metrics();
        let pad_x = 14.0;
        let pad_y = self.theme.geometry.titlebar_height + 11.0;
        let raw_c = ((px - pad_x).max(0.0) / cell_w).floor() as usize;
        let raw_r = ((py - pad_y).max(0.0) / line_h).floor() as usize;
        let (max_r, max_c) = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| {
                t.buffer
                    .lock()
                    .ok()
                    .map(|g| (g.rows.saturating_sub(1), g.cols.saturating_sub(1)))
            })
            .unwrap_or((DEFAULT_ROWS - 1, DEFAULT_COLS - 1));
        (raw_r.min(max_r), raw_c.min(max_c))
    }
}

impl RageApp for TerminalApp {
    fn title(&self) -> &str {
        ""
    }

    fn app_id(&self) -> &str {
        "org.rageos.Terminal"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
        if !self.user_overrode_palette {
            self.palette_idx = if snap.dark_mode { 0 } else { 2 };
        }
        self.sync_palette_theme();
    }

    fn custom_animating(&self) -> bool {
        self.tabs
            .get(self.active_tab)
            .is_some_and(|t| t.dirty.swap(false, Ordering::AcqRel))
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let (cell_w, line_h) = self.cell_metrics();
        let (cols, rows) = grid_dims_for_viewport(
            ctx.width,
            ctx.height,
            ctx.titlebar_height,
            cell_w,
            line_h,
        );
        self.current_dims = (cols, rows);
        if let Some(tab) = self.current_tab_mut() {
            tab.sync_pty_winsize(cols, rows);
        }

        let tab_x = ctx.titlebar_left_inset + 6.0;
        let max_tab_strip = (ctx.width - ctx.titlebar_right_inset - tab_x - 38.0).max(80.0);
        let tab_names: Vec<String> = self.tabs.iter().map(TermTab::display_title).collect();
        let tab_w = ((tab_names.len() as f32) * 118.0)
            .min(max_tab_strip)
            .max(76.0);
        let mut widgets = vec![
            Widget::SegmentedControl {
                rect: Rect::new(tab_x, 6.0, tab_w, 28.0),
                id: "tabs".into(),
                items: tab_names,
                selected: self.active_tab,
            },
            Widget::GlassButton {
                rect: Rect::new(tab_x + tab_w + 6.0, 6.0, 28.0, 28.0),
                id: "new_tab".into(),
                label: "+".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
        ];

        if let Some((mx, my)) = self.context_menu {
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(mx, my, 196.0, 0.0),
                id: "term_ctx".into(),
                items: vec![
                    ("Copy (Ctrl+Shift+C)".into(), false),
                    ("Paste (Ctrl+Shift+V)".into(), false),
                    ("---".into(), false),
                    ("Clear Terminal".into(), false),
                    ("New Tab (Ctrl+Shift+T)".into(), false),
                    ("Close Tab (Ctrl+Shift+W)".into(), false),
                    ("---".into(), false),
                    ("Zoom In".into(), false),
                    ("Zoom Out".into(), false),
                    ("Reset Zoom".into(), false),
                    ("---".into(), false),
                    (format!("Theme: {}", TERM_PALETTES[self.palette_idx].name), false),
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
        let preset = TERM_PALETTES[self.palette_idx];
        let titlebar_h = self.theme.geometry.titlebar_height;
        let top = titlebar_h + 1.0;
        let term_h = (height - top).max(1.0);
        canvas.fill_rounded_rect(
            0.0,
            titlebar_h,
            width,
            1.0,
            0.0,
            Color::from_rgb_hex(preset.surface_hex),
        );
        canvas.fill_rounded_rect(
            0.0,
            top,
            width,
            term_h,
            0.0,
            Color::from_rgb_hex(preset.bg_hex),
        );

        let sample_w = fonts.measure_width_mono("MMMMMMMMMM", self.font_size) / 10.0;
        if sample_w > 1.0 {
            self.measured_cell_w = sample_w;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let term_clip = canvas.push_clip(0.0, top, width, term_h);
        let (cell_w, line_h) = self.cell_metrics();
        let (rows_snap, cursor_pos, sb_len, in_alt) = tab.snapshot_visible_rows();

        let def_fg = Color::from_rgb_hex(preset.fg_hex);
        let def_bg = Color::from_rgb_hex(preset.bg_hex);
        let sel_bg = self.theme.palette().accent.with_alpha(0.32);
        let pad_x = 14.0;
        let pad_y = top + 10.0;
        let mut ch_buf = [0u8; 4];
        let norm_sel = self.selection.map(|(a, b)| normalize_selection(a, b));
        let effective_sb = if in_alt { 0 } else { tab.scroll_back.min(sb_len) };
        let cursor_visible = effective_sb == 0 || in_alt;
        let max_col = rows_snap.first().map(|r| r.len().saturating_sub(1)).unwrap_or(0);
        let cur_r = cursor_pos.0.min(rows_snap.len().saturating_sub(1));
        let cur_c = cursor_pos.1.min(max_col);

        for (r_idx, row) in rows_snap.iter().enumerate() {
            let cell_y = pad_y + r_idx as f32 * line_h;
            let baseline_y = cell_y + self.font_size * 0.92;
            for (c_idx, cell) in row.iter().enumerate() {
                let cx = pad_x + c_idx as f32 * cell_w;
                let mut fg = cell.fg.map(Color::from_rgb_hex).unwrap_or(def_fg);
                let mut bg = cell.bg.map(Color::from_rgb_hex);
                if cell.inverse {
                    let old_fg = fg;
                    fg = bg.unwrap_or(def_bg);
                    bg = Some(old_fg);
                }
                if let Some(bg_col) = bg {
                    canvas.fill_rounded_rect(cx, cell_y, cell_w + 0.5, line_h, 0.0, bg_col);
                }
                if cell_in_selection(r_idx, c_idx, norm_sel) {
                    canvas.fill_rounded_rect(cx, cell_y, cell_w + 0.5, line_h, 0.0, sel_bg);
                }
                if cursor_visible && r_idx == cur_r && c_idx == cur_c {
                    canvas.fill_rounded_rect(
                        cx,
                        cell_y + 1.0,
                        cell_w.max(7.0),
                        line_h - 2.0,
                        2.0,
                        self.theme.palette().accent.with_alpha(0.85),
                    );
                    fg = Color::from_rgb_hex(0xFFFFFF);
                }
                if cell.ch != ' ' {
                    let s = cell.ch.encode_utf8(&mut ch_buf);
                    canvas.draw_text_mono(fonts, s, cx, baseline_y, self.font_size, fg);
                }
            }
        }

        if !in_alt {
            if let Some((thumb_x, _, _, thumb_y, thumb_h)) =
                scrollbar_geometry(width, height, top, rows_snap.len(), sb_len, tab.scroll_back)
            {
                canvas.fill_rounded_rect(
                    thumb_x,
                    thumb_y,
                    4.0,
                    thumb_h,
                    2.0,
                    def_fg.with_alpha(0.35),
                );
            }
        }
        canvas.restore_clip(term_clip);
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, w: f32, h: f32) -> bool {
        if button == 0x111 {
            self.context_menu = Some((px, py));
            return true;
        }
        if button == 0x110 {
            self.context_menu = None;
            let top = self.theme.geometry.titlebar_height + 1.0;
            let has_scrollbar = self
                .tabs
                .get(self.active_tab)
                .and_then(|t| t.buffer.lock().ok().map(|g| !g.in_alt_screen && !g.scrollback.is_empty()))
                .unwrap_or(false);
            if has_scrollbar && px >= (w - 16.0).max(0.0) && py >= top {
                self.scrollbar_dragging = true;
                self.selection = None;
                self.selecting = false;
                let _ = self.update_scroll_from_pointer(py, w, h);
                return true;
            }
            let cell = self.viewport_pos_to_cell(px, py);
            self.selection = Some((cell, cell));
            self.selecting = true;
            return true;
        }
        false
    }

    fn on_viewport_motion(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        if self.scrollbar_dragging {
            return self.update_scroll_from_pointer(py, w, h);
        }
        if !self.selecting {
            return false;
        }
        let cell = self.viewport_pos_to_cell(px, py);
        if let Some((start, end)) = &mut self.selection {
            if *end != cell {
                *end = cell;
                let _ = *start;
                return true;
            }
        }
        false
    }

    fn on_viewport_release(&mut self, _px: f32, _py: f32, button: u32, _w: f32, _h: f32) -> bool {
        if button == 0x110 && self.scrollbar_dragging {
            self.scrollbar_dragging = false;
            return true;
        }
        if button == 0x110 && self.selecting {
            self.selecting = false;
            if self.selection.is_some_and(|(a, b)| a == b) {
                self.selection = None;
            }
            return true;
        }
        false
    }

    fn on_scroll(&mut self, delta_y: f64) {
        if let Some(tab) = self.current_tab_mut() {
            let max_sb = tab.max_scrollback();
            if delta_y < 0.0 {
                tab.scroll_back = (tab.scroll_back + 3).min(max_sb);
            } else if delta_y > 0.0 {
                tab.scroll_back = tab.scroll_back.saturating_sub(3).min(max_sb);
            }
        }
    }

    fn on_shortcut_key_ex(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        shift: bool,
        _focused_input: Option<&str>,
    ) -> bool {
        if ctrl {
            if sym == Keysym::equal || sym == Keysym::plus {
                self.zoom_by(1.0);
                return true;
            }
            if sym == Keysym::minus {
                self.zoom_by(-1.0);
                return true;
            }
            if sym == Keysym::_0 {
                self.reset_zoom();
                return true;
            }
            if shift && (sym == Keysym::T || sym == Keysym::t) {
                self.new_tab();
                return true;
            }
            if shift && (sym == Keysym::W || sym == Keysym::w) {
                self.close_active_tab();
                return true;
            }
            if shift && (sym == Keysym::V || sym == Keysym::v) {
                self.paste_clipboard();
                return true;
            }
            if shift && (sym == Keysym::C || sym == Keysym::c) {
                self.copy_selection_or_visible();
                return true;
            }
            let ctrl_special = match sym {
                Keysym::bracketleft => Some(0x1b_u8),
                Keysym::backslash => Some(0x1c_u8),
                Keysym::bracketright => Some(0x1d_u8),
                Keysym::asciicircum => Some(0x1e_u8),
                Keysym::underscore => Some(0x1f_u8),
                Keysym::space => Some(0x00_u8),
                _ => None,
            };
            if let Some(b) = ctrl_special {
                self.write_pty_and_clear(&[b]);
                return true;
            }
            if let Some(ch) = sym.key_char() {
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let ctrl_byte = (lower as u8) - b'a' + 1;
                    self.write_pty_and_clear(&[ctrl_byte]);
                    return true;
                }
            }
        }
        let seq: Option<&[u8]> = match sym {
            Keysym::Up => Some(b"\x1b[A"),
            Keysym::Down => Some(b"\x1b[B"),
            Keysym::Right => Some(b"\x1b[C"),
            Keysym::Left => Some(b"\x1b[D"),
            Keysym::Home => Some(b"\x1b[H"),
            Keysym::End => Some(b"\x1b[F"),
            Keysym::Page_Up => Some(b"\x1b[5~"),
            Keysym::Page_Down => Some(b"\x1b[6~"),
            Keysym::Delete => Some(b"\x1b[3~"),
            Keysym::Insert => Some(b"\x1b[2~"),
            Keysym::F1 => Some(b"\x1bOP"),
            Keysym::F2 => Some(b"\x1bOQ"),
            Keysym::F3 => Some(b"\x1bOR"),
            Keysym::F4 => Some(b"\x1bOS"),
            Keysym::F5 => Some(b"\x1b[15~"),
            Keysym::F6 => Some(b"\x1b[17~"),
            Keysym::F7 => Some(b"\x1b[18~"),
            Keysym::F8 => Some(b"\x1b[19~"),
            Keysym::F9 => Some(b"\x1b[20~"),
            Keysym::F10 => Some(b"\x1b[21~"),
            Keysym::F11 => Some(b"\x1b[23~"),
            Keysym::F12 => Some(b"\x1b[24~"),
            Keysym::Tab => Some(b"\t"),
            Keysym::Escape => Some(b"\x1b"),
            _ => None,
        };
        if let Some(bytes) = seq {
            self.write_pty_and_clear(bytes);
            return true;
        }
        false
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("term_ctx", ActionValue::Bool(false)) => self.context_menu = None,
            ("term_ctx", ActionValue::Index(i)) => {
                self.context_menu = None;
                match i {
                    0 => self.copy_selection_or_visible(),
                    1 => self.paste_clipboard(),
                    3 => self.clear_terminal(),
                    4 => self.new_tab(),
                    5 => self.close_active_tab(),
                    7 => self.zoom_by(1.0),
                    8 => self.zoom_by(-1.0),
                    9 => self.reset_zoom(),
                    11 => self.cycle_palette(),
                    _ => {}
                }
            }
            ("tabs", ActionValue::Index(i)) if i < self.tabs.len() => {
                self.active_tab = i;
                self.selection = None;
                self.selecting = false;
            }
            ("new_tab", ActionValue::Trigger) => self.new_tab(),
            _ => {}
        }
    }

    fn on_text_input(&mut self, _input_id: &str, key: KeyInput) {
        match key {
            KeyInput::Char(c) => {
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                self.write_pty_and_clear(s.as_bytes());
            }
            KeyInput::Backspace => self.write_pty_and_clear(b"\x7f"),
            KeyInput::Enter => self.write_pty_and_clear(b"\r"),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(TerminalApp::new(), DEFAULT_WIN_W as u32, DEFAULT_WIN_H as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_sequences_and_tracks_lines() {
        let mut buf = TermBuffer::new(40, 10);
        buf.push_bytes(b"\x1b[32mhello\x1b[0m\r\nworld");
        assert_eq!(buf.plain_lines(), vec!["hello", "world"]);
        assert_eq!(buf.grid[0][0].fg, Some(0x35BF56));
    }

    #[test]
    fn supports_cursor_positioning_and_alt_screen() {
        let mut buf = TermBuffer::new(20, 6);
        buf.push_bytes(b"main");
        buf.push_bytes(b"\x1b[?1049h\x1b[2;4Hhtop");
        assert!(buf.in_alt_screen);
        assert_eq!(buf.grid[1][3].ch, 'h');
        buf.push_bytes(b"\x1b[?1049l");
        assert!(!buf.in_alt_screen);
        assert_eq!(buf.grid[0][0].ch, 'm');
    }

    #[test]
    fn parses_osc_titles_and_extracts_selected_text() {
        let mut buf = TermBuffer::new(24, 4);
        buf.push_bytes(b"\x1b]0;~/RageOS\x07cargo test\r\nall good");
        assert_eq!(buf.window_title.as_deref(), Some("~/RageOS"));
        assert_eq!(
            extract_selected_text_from_rows(&buf.grid, (0, 6), (1, 2)),
            "test\nall"
        );
    }

    #[test]
    fn resize_shrink_trims_trailing_blanks_without_spurious_scrollback() {
        let mut buf = TermBuffer::new(80, 24);
        buf.push_bytes(b"[user@host ~]$ ");
        buf.resize(91, 22);
        assert_eq!(buf.rows, 22);
        assert!(buf.scrollback.is_empty());
        assert_eq!(buf.cursor_row, 0);
        assert_eq!(buf.plain_lines()[0], "[user@host ~]$");

        // When non-blank lines reach below target height, top lines do move to scrollback.
        for i in 0..22 {
            buf.push_bytes(format!("\r\nline {i}").as_bytes());
        }
        buf.resize(91, 10);
        assert_eq!(buf.rows, 10);
        assert!(!buf.scrollback.is_empty());
    }

    #[test]
    fn empty_scrollback_keeps_scroll_offset_zero() {
        let tab = TermTab {
            title: "Shell 1".into(),
            buffer: Arc::new(Mutex::new(TermBuffer::new(80, 22))),
            dirty: Arc::new(AtomicBool::new(false)),
            pty_writer: None,
            child_pid: None,
            last_dims: (80, 22),
            scroll_back: 5,
        };
        let mut tab = tab;
        assert_eq!(tab.max_scrollback(), 0);
        tab.clamp_scroll_back();
        assert_eq!(tab.scroll_back, 0);
    }
}
