//! RageOS Calendar application with split sidebar, mini month, color calendars, Gregorian grid,
//! and local `.ics` (iCalendar) event storage.

use std::{fs, path::PathBuf};

use rage_theme::{Color, RageTheme};
use rage_ui::{
    apply_theme_snapshot, run_app, ActionValue, Canvas, FontCache, KeyInput, Keysym, RageApp,
    Rect, ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 30,
    }
}

/// Returns Monday=0 .. Sunday=6 for `(year, month, day)`.
pub fn weekday_mon0(year: i32, month: u32, day: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    if month < 3 {
        y -= 1;
    }
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[(month - 1) as usize] + day as i32).rem_euclid(7);
    ((sun0 + 6) % 7) as u32
}

struct CalSource {
    name: &'static str,
    color_hex: u32,
    visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalEvent {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub cal_idx: usize,
    pub time: String,
    pub title: String,
}

pub fn events_ics_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".local/share/rageos/events.ics")
}

pub fn serialize_ics(events: &[CalEvent]) -> String {
    let mut out = String::from("BEGIN:VCALENDAR\nVERSION:2.0\nPRODID:-//RageOS//Calendar//EN\n");
    for ev in events {
        out.push_str("BEGIN:VEVENT\n");
        out.push_str(&format!("DTSTART:{:04}{:02}{:02}\n", ev.year, ev.month, ev.day));
        out.push_str(&format!("X-RAGE-TIME:{}\n", ev.time));
        out.push_str(&format!("X-RAGE-CAL:{}\n", ev.cal_idx));
        out.push_str(&format!("SUMMARY:{}\n", ev.title.replace('\n', " ")));
        out.push_str("END:VEVENT\n");
    }
    out.push_str("END:VCALENDAR\n");
    out
}

pub fn parse_ics(text: &str) -> Vec<CalEvent> {
    let mut out = Vec::new();
    let mut in_ev = false;
    let (mut y, mut m, mut d, mut cal_idx) = (2026, 11, 1, 0);
    let mut time = String::from("All Day");
    let mut title = String::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line == "BEGIN:VEVENT" {
            in_ev = true;
            y = 2026;
            m = 11;
            d = 1;
            cal_idx = 0;
            time = "All Day".into();
            title.clear();
        } else if line == "END:VEVENT" && in_ev {
            if !title.is_empty() {
                out.push(CalEvent {
                    year: y,
                    month: m,
                    day: d,
                    cal_idx: cal_idx.min(3),
                    time: time.clone(),
                    title: title.clone(),
                });
            }
            in_ev = false;
        } else if in_ev {
            if let Some(dt) = line.strip_prefix("DTSTART:") {
                let digits: String = dt.chars().take(8).collect();
                if digits.len() == 8 && digits.is_ascii() {
                    if let (Ok(yy), Ok(mm), Ok(dd)) = (
                        digits[0..4].parse::<i32>(),
                        digits[4..6].parse::<u32>(),
                        digits[6..8].parse::<u32>(),
                    ) {
                        y = yy;
                        m = mm.clamp(1, 12);
                        d = dd.clamp(1, 31);
                    }
                }
            } else if let Some(t) = line.strip_prefix("X-RAGE-TIME:") {
                time = t.to_string();
            } else if let Some(c) = line.strip_prefix("X-RAGE-CAL:") {
                cal_idx = c.parse::<usize>().unwrap_or(0);
            } else if let Some(s) = line.strip_prefix("SUMMARY:") {
                title = s.to_string();
            }
        }
    }
    out
}

struct CalendarApp {
    theme: RageTheme,
    year: i32,
    month: u32,
    selected_day: u32,
    view_mode: usize, // 0 = Month, 1 = Agenda
    search: String,
    new_event_title: String,
    cals: Vec<CalSource>,
    events: Vec<CalEvent>,
}

impl Default for CalendarApp {
    fn default() -> Self {
        let loaded = fs::read_to_string(events_ics_path())
            .ok()
            .map(|txt| parse_ics(&txt))
            .filter(|v| !v.is_empty());
        let events = loaded.unwrap_or_else(|| {
            vec![
                CalEvent {
                    year: 2026,
                    month: 11,
                    day: 4,
                    cal_idx: 0,
                    time: "10:00".into(),
                    title: "Wayland Shell Design Review".into(),
                },
                CalEvent {
                    year: 2026,
                    month: 11,
                    day: 14,
                    cal_idx: 1,
                    time: "18:30".into(),
                    title: "Evening Run".into(),
                },
                CalEvent {
                    year: 2026,
                    month: 11,
                    day: 26,
                    cal_idx: 0,
                    time: "14:00".into(),
                    title: "RageOS Milestone".into(),
                },
                CalEvent {
                    year: 2026,
                    month: 11,
                    day: 26,
                    cal_idx: 1,
                    time: "19:00".into(),
                    title: "Dinner Plans".into(),
                },
                CalEvent {
                    year: 2026,
                    month: 11,
                    day: 28,
                    cal_idx: 3,
                    time: "All Day".into(),
                    title: "Release Freeze Window".into(),
                },
            ]
        });
        let (today_y, today_m, today_d, _, _, _) = rage_sys::system_info::current_local_ymd_hms();
        Self {
            theme: RageTheme::default(),
            year: today_y,
            month: today_m,
            selected_day: today_d,
            view_mode: 0,
            search: String::new(),
            new_event_title: String::new(),
            cals: vec![
                CalSource {
                    name: "Work",
                    color_hex: 0x3385FF,
                    visible: true,
                },
                CalSource {
                    name: "Personal",
                    color_hex: 0x35BF56,
                    visible: true,
                },
                CalSource {
                    name: "Birthdays",
                    color_hex: 0xFF5C6D,
                    visible: true,
                },
                CalSource {
                    name: "Holidays",
                    color_hex: 0xFEA042,
                    visible: true,
                },
            ],
            events,
        }
    }
}

impl CalendarApp {
    fn save_events(&self) {
        let path = events_ics_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, serialize_ics(&self.events));
    }

    fn add_event(&mut self) {
        let title = self.new_event_title.trim().to_string();
        if title.is_empty() {
            return;
        }
        self.events.push(CalEvent {
            year: self.year,
            month: self.month,
            day: self.selected_day,
            cal_idx: 0,
            time: "12:00".into(),
            title,
        });
        self.new_event_title.clear();
        self.save_events();
    }
    fn month_name(&self) -> &'static str {
        MONTH_NAMES.get((self.month - 1) as usize).copied().unwrap_or("")
    }

    fn shift_month(&mut self, delta: i32) {
        if delta < 0 {
            if self.month == 1 {
                self.month = 12;
                self.year -= 1;
            } else {
                self.month -= 1;
            }
        } else if self.month == 12 {
            self.month = 1;
            self.year += 1;
        } else {
            self.month += 1;
        }
        self.selected_day = self.selected_day.min(days_in_month(self.year, self.month));
    }

    fn events_for_day(&self, day: u32) -> Vec<&CalEvent> {
        let q = self.search.trim().to_ascii_lowercase();
        self.events
            .iter()
            .filter(|e| {
                e.year == self.year
                    && e.month == self.month
                    && e.day == day
                    && self.cals.get(e.cal_idx).is_some_and(|c| c.visible)
                    && (q.is_empty() || e.title.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }
}

impl RageApp for CalendarApp {
    fn title(&self) -> &str {
        ""
    }

    fn app_id(&self) -> &str {
        "org.rageos.Calendar"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(220.0)
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let sb_w = 220.0;
        let right_margin = ctx.titlebar_right_inset.max(16.0);
        let today_x = (ctx.width - 76.0 - right_margin).max(sb_w + 306.0);
        let nav_x = today_x - 62.0;
        let add_x = nav_x - 68.0;
        let mode_w = 136.0;
        let input_x = sb_w + mode_w + 18.0;
        let input_w = (add_x - input_x - 8.0).max(0.0);

        let accent = self.theme.palette().accent;
        let mut widgets = vec![
            Widget::SegmentedControl {
                rect: Rect::new(sb_w + 12.0, 6.0, mode_w, 28.0),
                id: "mode".into(),
                items: vec!["Month".into(), "Agenda".into()],
                selected: self.view_mode,
            },
            Widget::GlassButton {
                rect: Rect::new(add_x, 6.0, 62.0, 28.0),
                id: "add_event".into(),
                label: "+ Add".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::NavigationButtons {
                rect: Rect::new(nav_x, 6.0, 56.0, 28.0),
                id: "nav_month".into(),
                can_back: true,
                can_forward: true,
            },
            Widget::GlassButton {
                rect: Rect::new(today_x, 6.0, 76.0, 28.0),
                id: "today".into(),
                label: "Today".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::TextInput {
                rect: Rect::new(12.0, ctx.titlebar_height + 6.0, sb_w - 24.0, 28.0),
                id: "cal_search".into(),
                text: self.search.clone(),
                placeholder: "Search events...".into(),
            },
        ];
        if input_w >= 84.0 {
            widgets.push(Widget::TextInput {
                rect: Rect::new(input_x, 6.0, input_w, 28.0),
                id: "new_event".into(),
                text: self.new_event_title.clone(),
                placeholder: format!("Add event on {} {}...", self.month_name(), self.selected_day),
            });
        }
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
        let sb_w = 220.0;
        let white = Color::from_rgb_hex(0xFFFFFF);

        // Sidebar Mini-Month Card
        let mini = Rect::new(12.0, self.theme.geometry.titlebar_height + 44.0, sb_w - 24.0, 188.0);
        canvas.fill_continuous_rect(mini.x, mini.y, mini.w, mini.h, 10.0, palette.elevated_bg);
        canvas.stroke_continuous_rect(mini.x, mini.y, mini.w, mini.h, 10.0, 1.0, palette.separator);
        canvas.draw_text_bold(
            fonts,
            &format!("{} {}", self.month_name(), self.year),
            mini.x + 12.0,
            mini.y + 22.0,
            12.5,
            palette.text_primary,
        );
        let lead = weekday_mon0(self.year, self.month, 1) as usize;
        let days = days_in_month(self.year, self.month);
        let cw = (mini.w - 20.0) / 7.0;
        for (ci, d) in ["M", "T", "W", "T", "F", "S", "S"].iter().enumerate() {
            canvas.draw_text(
                fonts,
                d,
                mini.x + 12.0 + ci as f32 * cw + 5.0,
                mini.y + 42.0,
                10.5,
                palette.text_secondary,
            );
        }
        for day in 1..=days {
            let slot = lead + (day as usize - 1);
            let r = slot / 7;
            let c = slot % 7;
            let cx = mini.x + 12.0 + c as f32 * cw + cw * 0.45;
            let cy = mini.y + 56.0 + r as f32 * 21.0;
            let sel = day == self.selected_day;
            if sel {
                canvas.fill_circle(cx, cy - 3.5, 9.0, palette.accent);
            }
            let lbl = day.to_string();
            let tw = fonts.measure_width_tabular(&lbl, 11.0, sel);
            canvas.draw_text_tabular(
                fonts,
                &lbl,
                cx - tw * 0.5,
                cy,
                11.0,
                if sel { white } else { palette.text_primary },
                sel,
            );
        }

        // Sidebar Calendars Card with 16x16 color checkboxes
        let cal_y = mini.y + mini.h + 16.0;
        canvas.draw_text_bold(fonts, "Calendars", 16.0, cal_y, 12.0, palette.text_secondary);
        let cal_card = Rect::new(12.0, cal_y + 10.0, sb_w - 24.0, self.cals.len() as f32 * 32.0 + 10.0);
        canvas.fill_continuous_rect(cal_card.x, cal_card.y, cal_card.w, cal_card.h, 10.0, palette.elevated_bg);
        canvas.stroke_continuous_rect(cal_card.x, cal_card.y, cal_card.w, cal_card.h, 10.0, 1.0, palette.separator);
        for (i, cal) in self.cals.iter().enumerate() {
            let ry = cal_card.y + 8.0 + i as f32 * 32.0;
            let col = Color::from_rgb_hex(cal.color_hex);
            let bx = cal_card.x + 12.0;
            let by = ry + 6.0;
            if cal.visible {
                canvas.fill_continuous_rect(bx, by, 16.0, 16.0, 5.0, col);
            } else {
                canvas.stroke_continuous_rect(bx, by, 16.0, 16.0, 5.0, 1.5, col);
            }
            canvas.draw_text(fonts, cal.name, bx + 26.0, ry + 18.0, 12.5, palette.text_primary);
        }

        // Selected Day Events preview at bottom of sidebar
        let ev_y = cal_card.y + cal_card.h + 18.0;
        if ev_y + 40.0 < height {
            canvas.draw_text_bold(
                fonts,
                &format!("{} {}", self.month_name(), self.selected_day),
                16.0,
                ev_y,
                12.5,
                palette.text_primary,
            );
            for (i, ev) in self.events_for_day(self.selected_day).into_iter().take(4).enumerate() {
                let y = ev_y + 16.0 + i as f32 * 26.0;
                if y + 20.0 > height {
                    break;
                }
                let col = Color::from_rgb_hex(self.cals[ev.cal_idx].color_hex);
                canvas.fill_rounded_rect(14.0, y, 3.0, 16.0, 1.5, col);
                let txt = fonts.elide_text(&format!("{} {}", ev.time, ev.title), sb_w - 34.0, 11.5, false);
                canvas.draw_text(fonts, &txt, 22.0, y + 12.5, 11.5, palette.text_secondary);
            }
        }

        // Main Calendar Grid / Agenda View
        let mx = sb_w + 16.0;
        let my = self.theme.geometry.titlebar_height + 10.0;
        let mw = (width - mx - 16.0).max(260.0);
        let mh = (height - my - 16.0).max(240.0);

        canvas.draw_text_bold(
            fonts,
            &format!("{} {}", self.month_name(), self.year),
            mx + 4.0,
            my + 22.0,
            20.0,
            palette.text_primary,
        );

        let board = Rect::new(mx, my + 36.0, mw, (mh - 36.0).max(200.0));
        canvas.fill_continuous_rect(board.x, board.y, board.w, board.h, 12.0, palette.elevated_bg);
        canvas.stroke_continuous_rect(board.x, board.y, board.w, board.h, 12.0, 1.0, palette.separator);

        if self.view_mode == 0 {
            let col_w = board.w / 7.0;
            let header_h = 28.0;
            for (c, name) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].iter().enumerate() {
                let is_wknd = c >= 5;
                canvas.draw_text_bold(
                    fonts,
                    name,
                    board.x + c as f32 * col_w + 10.0,
                    board.y + 19.0,
                    12.0,
                    if is_wknd {
                        palette.text_secondary
                    } else {
                        palette.text_primary
                    },
                );
            }
            let total_rows = ((lead + days as usize).div_ceil(7)).max(5);
            let row_h = ((board.h - header_h) / total_rows as f32).max(40.0);

            for r in 1..total_rows {
                let ly = board.y + header_h + r as f32 * row_h;
                canvas.fill_rounded_rect(board.x, ly, board.w, 1.0, 0.0, palette.separator);
            }
            for c in 1..7 {
                let lx = board.x + c as f32 * col_w;
                canvas.fill_rounded_rect(lx, board.y + header_h, 1.0, board.h - header_h, 0.0, palette.separator);
            }
            canvas.fill_rounded_rect(board.x, board.y + header_h, board.w, 1.0, 0.0, palette.separator);

            for day in 1..=days {
                let slot = lead + (day as usize - 1);
                let r = slot / 7;
                let c = slot % 7;
                let cell = Rect::new(
                    board.x + c as f32 * col_w,
                    board.y + header_h + r as f32 * row_h,
                    col_w,
                    row_h,
                );
                let sel = day == self.selected_day;
                let hov = cell.contains(ui.pointer_x, ui.pointer_y);
                if hov && !sel {
                    canvas.fill_rounded_rect(
                        cell.x + 2.0,
                        cell.y + 2.0,
                        cell.w - 4.0,
                        cell.h - 4.0,
                        6.0,
                        palette.separator,
                    );
                }
                let bx = cell.x + cell.w - 20.0;
                let by = cell.y + 16.0;
                if sel {
                    canvas.fill_circle(bx, by - 4.0, 11.0, palette.accent);
                }
                let lbl = day.to_string();
                let lw = fonts.measure_width_tabular(&lbl, 12.5, sel);
                canvas.draw_text_tabular(
                    fonts,
                    &lbl,
                    bx - lw * 0.5,
                    by,
                    12.5,
                    if sel { white } else { palette.text_primary },
                    sel,
                );

                for (ei, ev) in self.events_for_day(day).into_iter().take(2).enumerate() {
                    let ey = cell.y + 28.0 + ei as f32 * 18.0;
                    if ey + 14.0 > cell.y + cell.h {
                        break;
                    }
                    let col = Color::from_rgb_hex(self.cals[ev.cal_idx].color_hex);
                    canvas.fill_rounded_rect(cell.x + 6.0, ey, cell.w - 12.0, 15.0, 4.0, col.with_alpha(0.18));
                    let short = fonts.elide_text(&ev.title, (cell.w - 18.0).max(12.0), 10.5, false);
                    canvas.draw_text(fonts, &short, cell.x + 9.0, ey + 11.0, 10.5, col);
                }
            }
        } else {
            // Agenda List View
            let q = self.search.trim().to_ascii_lowercase();
            let mut y = board.y + 18.0;
            for ev in &self.events {
                if !self.cals[ev.cal_idx].visible {
                    continue;
                }
                if !q.is_empty() && !ev.title.to_ascii_lowercase().contains(&q) {
                    continue;
                }
                let col = Color::from_rgb_hex(self.cals[ev.cal_idx].color_hex);
                canvas.fill_continuous_rect(board.x + 14.0, y, board.w - 28.0, 44.0, 8.0, palette.alt_surface_bg);
                canvas.fill_rounded_rect(board.x + 18.0, y + 8.0, 4.0, 28.0, 2.0, col);
                canvas.draw_text_bold(fonts, &ev.title, board.x + 32.0, y + 20.0, 13.0, palette.text_primary);
                let ev_month = MONTH_NAMES
                    .get(ev.month.saturating_sub(1) as usize)
                    .copied()
                    .unwrap_or("");
                canvas.draw_text(
                    fonts,
                    &format!("{ev_month} {}, {}  •  {}  •  {}", ev.day, ev.year, ev.time, self.cals[ev.cal_idx].name),
                    board.x + 32.0,
                    y + 36.0,
                    11.5,
                    palette.text_secondary,
                );
                y += 52.0;
                if y + 48.0 > board.y + board.h {
                    break;
                }
            }
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, _button: u32, width: f32, height: f32) -> bool {
        let sb_w = 220.0;
        let cal_y = self.theme.geometry.titlebar_height + 44.0 + 188.0 + 16.0;
        let cal_card = Rect::new(12.0, cal_y + 10.0, sb_w - 24.0, self.cals.len() as f32 * 32.0 + 10.0);
        if cal_card.contains(px, py) {
            let idx = ((py - cal_card.y - 8.0) / 32.0).floor() as usize;
            if let Some(cal) = self.cals.get_mut(idx) {
                cal.visible = !cal.visible;
                return true;
            }
        }

        if self.view_mode == 0 && px > sb_w {
            let mx = sb_w + 16.0;
            let my = self.theme.geometry.titlebar_height + 10.0;
            let mw = (width - mx - 16.0).max(260.0);
            let mh = (height - my - 16.0).max(240.0);
            let board = Rect::new(mx, my + 36.0, mw, (mh - 36.0).max(200.0));
            let header_h = 28.0;
            if board.contains(px, py) && py >= board.y + header_h {
                let lead = weekday_mon0(self.year, self.month, 1) as usize;
                let days = days_in_month(self.year, self.month);
                let total_rows = ((lead + days as usize).div_ceil(7)).max(5);
                let col_w = board.w / 7.0;
                let row_h = ((board.h - header_h) / total_rows as f32).max(40.0);
                let c = ((px - board.x) / col_w).floor() as usize;
                let r = ((py - board.y - header_h) / row_h).floor() as usize;
                let slot = r * 7 + c;
                if slot >= lead {
                    let day = (slot - lead + 1) as u32;
                    if day >= 1 && day <= days {
                        self.selected_day = day;
                        return true;
                    }
                }
            }
        }
        false
    }

    fn on_shortcut_key(&mut self, sym: Keysym, _ctrl: bool) -> bool {
        match sym {
            Keysym::Left => {
                self.shift_month(-1);
                true
            }
            Keysym::Right => {
                self.shift_month(1);
                true
            }
            Keysym::Escape if !self.search.is_empty() => {
                self.search.clear();
                true
            }
            _ => false,
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id == "new_event" {
            match key {
                KeyInput::Char(c) => self.new_event_title.push(c),
                KeyInput::Backspace => {
                    self.new_event_title.pop();
                }
                KeyInput::Enter => self.add_event(),
            }
            return;
        }
        if input_id != "cal_search" {
            return;
        }
        match key {
            KeyInput::Char(c) => self.search.push(c),
            KeyInput::Backspace => {
                self.search.pop();
            }
            KeyInput::Enter => {}
        }
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("cal_search", ActionValue::Text(t)) => self.search = t,
            ("add_event", ActionValue::Trigger) => self.add_event(),
            ("mode", ActionValue::Index(i)) => self.view_mode = i,
            ("nav_month", ActionValue::Index(0)) => self.shift_month(-1),
            ("nav_month", ActionValue::Index(1)) => self.shift_month(1),
            ("today", ActionValue::Trigger) => {
                let (y, m, d, _, _, _) = rage_sys::system_info::current_local_ymd_hms();
                self.year = y;
                self.month = m;
                self.selected_day = d;
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(CalendarApp::default(), 900, 600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_leap_years_and_weekdays() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(weekday_mon0(2026, 11, 26), 3);
    }

    #[test]
    fn roundtrips_ics_events() {
        let evs = vec![CalEvent {
            year: 2026,
            month: 11,
            day: 26,
            cal_idx: 1,
            time: "15:30".into(),
            title: "Ship Phase 6".into(),
        }];
        let ics = serialize_ics(&evs);
        let parsed = parse_ics(&ics);
        assert_eq!(parsed, evs);
    }
}
