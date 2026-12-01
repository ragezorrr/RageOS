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
    alt_saved_grid: Option<Vec<Vec<TermCell>>>,
    alt_saved_cursor: (usize, usize),
    saved_cursor: (usize, usize),
    scroll_top: usize,
    scroll_bottom: usize,
    esc: EscState,
    csi_buf: String,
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
            alt_saved_grid: None,
            alt_saved_cursor: (0, 0),
            saved_cursor: (0, 0),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            esc: EscState::Ground,
            csi_buf: String::new(),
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
                let top = self.grid.remove(0);
                self.push_scrollback(top);
                self.cursor_row = self.cursor_row.saturating_sub(1);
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
                        ']' => self.esc = EscState::Osc,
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
                        self.esc = EscState::Ground;
                    } else if ch == '\x1b' {
                        self.esc = EscState::OscEsc;
                    }
                }
                EscState::OscEsc => {
                    self.esc = EscState::Ground;
                }
            }
        }
    }
}

fn spawn_pty_shell() -> Option<(File, File, libc::pid_t)> {
    // Prepare all heap allocations and C strings BEFORE fork() so child only calls async-signal-safe libc APIs.
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    let c_shell = CString::new(shell).unwrap_or_else(|_| CString::new("/bin/sh").unwrap());
    let term_key = CString::new("TERM").ok()?;
    let term_val = CString::new("xterm-256color").ok()?;

    let mut master: RawFd = -1;
    let mut slave: RawFd = -1;
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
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
    fn spawn(idx: usize) -> Self {
        let buffer = Arc::new(Mutex::new(TermBuffer::default()));
        let dirty = Arc::new(AtomicBool::new(true));
        let pty = spawn_pty_shell();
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
            last_dims: (0, 0),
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

    fn write_pty(&mut self, data: &[u8]) {
        if let Some(w) = &mut self.pty_writer {
            let _ = w.write_all(data);
            let _ = w.flush();
        }
        self.scroll_back = 0;
    }
}

struct TerminalApp {
    theme: RageTheme,
    tabs: Vec<TermTab>,
    active_tab: usize,
    palette_idx: usize,
    user_overrode_palette: bool,
    font_size: f32,
    measured_cell_w: f32,
    context_menu: Option<(f32, f32)>,
}

impl TerminalApp {
    fn new() -> Self {
        let mut theme = RageTheme::default();
        theme.mode = ThemeMode::Dark;
        Self {
            theme,
            tabs: vec![TermTab::spawn(1)],
            active_tab: 0,
            palette_idx: 0,
            user_overrode_palette: false,
            font_size: 13.5,
            measured_cell_w: 13.5 * 0.61,
            context_menu: None,
        }
    }

    fn current_tab_mut(&mut self) -> Option<&mut TermTab> {
        self.tabs.get_mut(self.active_tab)
    }

    fn cell_metrics(&self) -> (f32, f32) {
        let cell_w = self.measured_cell_w.max(6.5);
        let line_h = (self.font_size * 1.42).round().max(14.0);
        (cell_w, line_h)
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
        self.theme.mode = if TERM_PALETTES[self.palette_idx].dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
    }

    fn custom_animating(&self) -> bool {
        self.tabs
            .get(self.active_tab)
            .is_some_and(|t| t.dirty.swap(false, Ordering::AcqRel))
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 6.0;
        let (cell_w, line_h) = self.cell_metrics();
        let rows = (((ctx.height - top - 58.0).max(60.0)) / line_h) as u16;
        let cols = (((ctx.width - 44.0).max(160.0)) / cell_w) as u16;
        if let Some(tab) = self.current_tab_mut() {
            tab.sync_pty_winsize(cols.max(20), rows.max(4));
        }

        let tab_x = ctx.titlebar_left_inset + 6.0;
        let max_tab_strip = (ctx.width - ctx.titlebar_right_inset - tab_x - 38.0).max(80.0);
        let tab_names: Vec<String> = self.tabs.iter().map(|t| t.title.clone()).collect();
        let tab_w = ((tab_names.len() as f32) * 86.0)
            .min(max_tab_strip)
            .max(68.0);
        let clear_x = (ctx.width - 98.0).max(200.0);
        let pal_x = (clear_x - 112.0).max(88.0);
        let status_w = (pal_x - 24.0).max(40.0);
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
            Widget::GlassButton {
                rect: Rect::new(pal_x, ctx.height - 34.0, 102.0, 26.0),
                id: "cycle_palette".into(),
                label: TERM_PALETTES[self.palette_idx].name.into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(clear_x, ctx.height - 34.0, 84.0, 26.0),
                id: "clear".into(),
                label: "Clear".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
        ];

        let mode_lbl = self
            .tabs
            .get(self.active_tab)
            .and_then(|t| t.buffer.lock().ok().map(|b| if b.in_alt_screen { "ALT" } else { "VT100" }))
            .unwrap_or("VT100");
        widgets.push(Widget::Label {
            rect: Rect::new(16.0, ctx.height - 28.0, status_w, 18.0),
            text: format!("{} × {}  •  {mode_lbl}  •  xterm-256color", cols.max(20), rows.max(4)),
            size: 11.5,
            secondary: true,
        });
        if let Some((mx, my)) = self.context_menu {
            let menu_w = 176.0;
            let x = mx.clamp(8.0, (ctx.width - menu_w - 8.0).max(8.0));
            let y = my.clamp(ctx.titlebar_height + 4.0, (ctx.height - 170.0).max(ctx.titlebar_height + 4.0));
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(x, y, menu_w, 0.0),
                id: "term_ctx".into(),
                items: vec![
                    ("New Tab".into(), false),
                    ("Close Tab".into(), false),
                    ("Clear Terminal".into(), false),
                    ("---".into(), false),
                    ("Paste (Ctrl+Shift+V)".into(), false),
                    ("Copy Visible".into(), false),
                    ("---".into(), false),
                    ("Zoom In".into(), false),
                    ("Zoom Out".into(), false),
                    ("Switch Palette".into(), false),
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
        let top = self.theme.geometry.titlebar_height + 6.0;
        let term_r = Rect::new(
            10.0,
            top,
            (width - 20.0).max(160.0),
            (height - top - 42.0).max(100.0),
        );
        canvas.fill_continuous_rect(
            term_r.x,
            term_r.y,
            term_r.w,
            term_r.h,
            10.0,
            Color::from_rgb_hex(preset.bg_hex),
        );
        canvas.stroke_continuous_rect(
            term_r.x,
            term_r.y,
            term_r.w,
            term_r.h,
            10.0,
            1.0,
            Color::from_rgb_hex(preset.surface_hex),
        );

        let sample_w = fonts.measure_width_mono("MMMMMMMMMM", self.font_size) / 10.0;
        if sample_w > 1.0 {
            self.measured_cell_w = sample_w;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let term_clip = canvas.push_clip(
            term_r.x + 2.0,
            term_r.y + 2.0,
            (term_r.w - 4.0).max(1.0),
            (term_r.h - 4.0).max(1.0),
        );
        let (cell_w, line_h) = self.cell_metrics();
        let (rows_snap, cursor_pos, sb_len, in_alt) = {
            let guard = tab.buffer.lock().expect("term buffer");
            let vis_rows = guard.rows;
            let sb = if guard.in_alt_screen { 0 } else { tab.scroll_back.min(guard.scrollback.len()) };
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
        };

        let def_fg = Color::from_rgb_hex(preset.fg_hex);
        let def_bg = Color::from_rgb_hex(preset.bg_hex);
        let pad_x = term_r.x + 12.0;
        let pad_y = term_r.y + 10.0;
        let mut ch_buf = [0u8; 4];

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
                if cell.ch != ' ' {
                    let s = cell.ch.encode_utf8(&mut ch_buf);
                    canvas.draw_text_mono(fonts, s, cx, baseline_y, self.font_size, fg);
                }
            }
        }

        if tab.scroll_back == 0 || in_alt {
            let max_col = rows_snap.first().map(|r| r.len().saturating_sub(1)).unwrap_or(0);
            let cur_x = pad_x + cursor_pos.1.min(max_col) as f32 * cell_w;
            let cur_y = pad_y + cursor_pos.0.min(rows_snap.len().saturating_sub(1)) as f32 * line_h;
            canvas.fill_rounded_rect(
                cur_x,
                cur_y + 1.0,
                cell_w.max(7.0),
                line_h - 2.0,
                2.0,
                self.theme.palette().accent.with_alpha(0.65),
            );
        }

        if !in_alt && sb_len > 0 {
            let total = sb_len + rows_snap.len();
            let vis = (rows_snap.len() as f32 / total as f32).clamp(0.12, 1.0);
            let ratio = 1.0 - (tab.scroll_back.min(sb_len) as f32 / sb_len as f32);
            let sb_h = (term_r.h - 20.0).max(20.0);
            let thumb_h = (sb_h * vis).max(24.0);
            let thumb_y = term_r.y + 10.0 + (sb_h - thumb_h) * ratio;
            canvas.fill_rounded_rect(
                term_r.x + term_r.w - 8.0,
                thumb_y,
                4.0,
                thumb_h,
                2.0,
                def_fg.with_alpha(0.35),
            );
        }
        canvas.restore_clip(term_clip);
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, _w: f32, _h: f32) -> bool {
        if button == 0x111 {
            self.context_menu = Some((px, py));
            return true;
        }
        false
    }

    fn on_scroll(&mut self, delta_y: f64) {
        if let Some(tab) = self.current_tab_mut() {
            if delta_y < 0.0 {
                tab.scroll_back = (tab.scroll_back + 3).min(MAX_SCROLLBACK);
            } else if delta_y > 0.0 {
                tab.scroll_back = tab.scroll_back.saturating_sub(3);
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
                self.font_size = (self.font_size + 1.0).min(24.0);
                return true;
            }
            if sym == Keysym::minus {
                self.font_size = (self.font_size - 1.0).max(10.0);
                return true;
            }
            if shift && (sym == Keysym::V || sym == Keysym::v) {
                if let Some(clip) = rage_ui::clipboard_get() {
                    if let Some(tab) = self.current_tab_mut() {
                        tab.write_pty(clip.as_bytes());
                    }
                }
                return true;
            }
            if shift && (sym == Keysym::C || sym == Keysym::c) {
                if let Some(tab) = self.tabs.get(self.active_tab) {
                    if let Ok(guard) = tab.buffer.lock() {
                        let text: String = guard
                            .grid
                            .iter()
                            .map(|r| r.iter().map(|c| c.ch).collect::<String>().trim_end().to_string())
                            .collect::<Vec<_>>()
                            .join("\n");
                        rage_ui::clipboard_set(text.trim());
                    }
                }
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
                if let Some(tab) = self.current_tab_mut() {
                    tab.write_pty(&[b]);
                }
                return true;
            }
            if let Some(ch) = sym.key_char() {
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let ctrl_byte = (lower as u8) - b'a' + 1;
                    if let Some(tab) = self.current_tab_mut() {
                        tab.write_pty(&[ctrl_byte]);
                    }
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
            if let Some(tab) = self.current_tab_mut() {
                tab.write_pty(bytes);
            }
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
                    0 => {
                        let next_idx = self.tabs.len() + 1;
                        self.tabs.push(TermTab::spawn(next_idx));
                        self.active_tab = self.tabs.len() - 1;
                    }
                    1 => {
                        if self.tabs.len() > 1 {
                            self.tabs.remove(self.active_tab);
                            self.active_tab = self.active_tab.min(self.tabs.len() - 1);
                        }
                    }
                    2 => {
                        if let Some(tab) = self.current_tab_mut() {
                            tab.write_pty(b"clear\n");
                        }
                    }
                    4 => {
                        if let Some(clip) = rage_ui::clipboard_get() {
                            if let Some(tab) = self.current_tab_mut() {
                                tab.write_pty(clip.as_bytes());
                            }
                        }
                    }
                    5 => {
                        if let Some(tab) = self.tabs.get(self.active_tab) {
                            if let Ok(guard) = tab.buffer.lock() {
                                let text: String = guard
                                    .grid
                                    .iter()
                                    .map(|r| r.iter().map(|c| c.ch).collect::<String>().trim_end().to_string())
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                rage_ui::clipboard_set(text.trim());
                            }
                        }
                    }
                    7 => self.font_size = (self.font_size + 1.0).min(24.0),
                    8 => self.font_size = (self.font_size - 1.0).max(10.0),
                    9 => {
                        self.user_overrode_palette = true;
                        self.palette_idx = (self.palette_idx + 1) % TERM_PALETTES.len();
                        self.theme.mode = if TERM_PALETTES[self.palette_idx].dark {
                            ThemeMode::Dark
                        } else {
                            ThemeMode::Light
                        };
                    }
                    _ => {}
                }
            }
            ("tabs", ActionValue::Index(i)) if i < self.tabs.len() => {
                self.active_tab = i;
            }
            ("new_tab", ActionValue::Trigger) => {
                let next_idx = self.tabs.len() + 1;
                self.tabs.push(TermTab::spawn(next_idx));
                self.active_tab = self.tabs.len() - 1;
            }
            ("cycle_palette", ActionValue::Trigger) => {
                self.user_overrode_palette = true;
                self.palette_idx = (self.palette_idx + 1) % TERM_PALETTES.len();
                self.theme.mode = if TERM_PALETTES[self.palette_idx].dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
            }
            ("clear", ActionValue::Trigger) => {
                if let Some(tab) = self.current_tab_mut() {
                    tab.write_pty(b"clear\n");
                }
            }
            _ => {}
        }
    }

    fn on_text_input(&mut self, _input_id: &str, key: KeyInput) {
        let Some(tab) = self.current_tab_mut() else {
            return;
        };
        match key {
            KeyInput::Char(c) => {
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                tab.write_pty(s.as_bytes());
            }
            KeyInput::Backspace => tab.write_pty(b"\x7f"),
            KeyInput::Enter => tab.write_pty(b"\r"),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(TerminalApp::new(), 780, 480)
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
}
