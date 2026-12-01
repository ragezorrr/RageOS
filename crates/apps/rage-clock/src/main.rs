//! RageOS Clock (`rage-clock`): World Clock (analog + digital), Stopwatch with laps, and Countdown Timer.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rage_theme::{Color, RageTheme};
use rage_ui::{
    apply_theme_snapshot, run_app, ActionValue, Canvas, FontCache, IconKind, RageApp, Rect,
    ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

pub fn format_hms_tenths(dur: Duration) -> String {
    let total_ms = dur.as_millis();
    let mins = (total_ms / 60_000) % 60;
    let secs = (total_ms / 1_000) % 60;
    let tenths = (total_ms % 1_000) / 100;
    let hours = total_ms / 3_600_000;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}.{tenths}")
    } else {
        format!("{mins:02}:{secs:02}.{tenths}")
    }
}

pub fn format_countdown(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn utc_hms() -> (u32, u32, u32) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = (secs % 86_400) as u32;
    (day_secs / 3600, (day_secs % 3600) / 60, day_secs % 60)
}

const WORLD_CITIES: [(&str, i32); 4] = [
    ("UTC", 0),
    ("London", 0),
    ("New York", -5),
    ("Tokyo", 9),
];

struct ClockApp {
    theme: RageTheme,
    tab: usize, // 0 = World Clock, 1 = Stopwatch, 2 = Timer
    last_world_sec: u32,
    // Stopwatch
    sw_running: bool,
    sw_accum: Duration,
    sw_started: Option<Instant>,
    sw_laps: Vec<String>,
    // Timer
    timer_total_secs: u64,
    timer_remaining: Duration,
    timer_running: bool,
    timer_last_tick: Instant,
}

impl Default for ClockApp {
    fn default() -> Self {
        Self {
            theme: RageTheme::default(),
            tab: 0,
            last_world_sec: u32::MAX,
            sw_running: false,
            sw_accum: Duration::ZERO,
            sw_started: None,
            sw_laps: Vec::new(),
            timer_total_secs: 300,
            timer_remaining: Duration::from_secs(300),
            timer_running: false,
            timer_last_tick: Instant::now(),
        }
    }
}

impl ClockApp {
    fn stopwatch_elapsed(&self) -> Duration {
        if let Some(st) = self.sw_started {
            self.sw_accum + st.elapsed()
        } else {
            self.sw_accum
        }
    }

    fn tick_timer(&mut self) {
        let now = Instant::now();
        if self.timer_running {
            let dt = now.duration_since(self.timer_last_tick);
            if dt >= self.timer_remaining {
                self.timer_remaining = Duration::ZERO;
                self.timer_running = false;
            } else {
                self.timer_remaining -= dt;
            }
        }
        self.timer_last_tick = now;
    }

    fn set_timer_preset(&mut self, secs: u64) {
        self.timer_running = false;
        self.timer_total_secs = secs;
        self.timer_remaining = Duration::from_secs(secs);
    }
}

impl RageApp for ClockApp {
    fn title(&self) -> &str {
        "Clock"
    }

    fn app_id(&self) -> &str {
        "org.rageos.Clock"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn custom_animating(&self) -> bool {
        self.sw_running
            || self.timer_running
            || (self.tab == 0
                && rage_sys::system_info::current_local_ymd_hms().5 != self.last_world_sec)
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.tick_timer();
        let accent = self.theme.palette().accent;
        let top = ctx.titlebar_height + 8.0;
        let w = (ctx.width - 28.0).max(240.0);

        let mut widgets = vec![Widget::TabBar {
            rect: Rect::new(14.0, top, w, 44.0),
            id: "tab".into(),
            items: vec![
                ("World Clock".into(), IconKind::Clock),
                ("Stopwatch".into(), IconKind::Stopwatch),
                ("Timer".into(), IconKind::Timer),
            ],
            selected: self.tab,
        }];

        match self.tab {
            1 => {
                let btn_y = ctx.height - 54.0;
                let bw = ((w - 20.0) / 3.0).max(80.0);
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(14.0, btn_y, bw, 36.0),
                    id: "sw_toggle".into(),
                    label: if self.sw_running { "Pause" } else { "Start" }.into(),
                    tint: Some(accent),
                    icon: None,
                    destructive: false,
                    loading: false,
                });
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(24.0 + bw, btn_y, bw, 36.0),
                    id: "sw_lap".into(),
                    label: "Lap".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                });
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(34.0 + bw * 2.0, btn_y, bw, 36.0),
                    id: "sw_reset".into(),
                    label: "Reset".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                });
            }
            2 => {
                let preset_y = ctx.height - 102.0;
                let pw = ((w - 24.0) / 4.0).max(60.0);
                for (i, (id, lbl)) in [
                    ("t_1m", "1 min"),
                    ("t_5m", "5 min"),
                    ("t_10m", "10 min"),
                    ("t_25m", "25 min"),
                ]
                .into_iter()
                .enumerate()
                {
                    widgets.push(Widget::GlassButton {
                        rect: Rect::new(14.0 + i as f32 * (pw + 8.0), preset_y, pw, 32.0),
                        id: id.into(),
                        label: lbl.into(),
                        tint: None,
                        icon: None,
                        destructive: false,
                        loading: false,
                    });
                }
                let btn_y = ctx.height - 54.0;
                let bw = ((w - 10.0) / 2.0).max(100.0);
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(14.0, btn_y, bw, 36.0),
                    id: "t_toggle".into(),
                    label: if self.timer_running { "Pause" } else { "Start" }.into(),
                    tint: Some(accent),
                    icon: None,
                    destructive: false,
                    loading: false,
                });
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(24.0 + bw, btn_y, bw, 36.0),
                    id: "t_reset".into(),
                    label: "Reset".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                });
            }
            _ => {}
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
        self.tick_timer();
        let palette = self.theme.palette();
        let top = self.theme.geometry.titlebar_height + 58.0;
        let w = (width - 28.0).max(240.0);

        match self.tab {
            0 => {
                let (uh, um, us) = utc_hms();
                let (_, _, _, lh, lm, ls) = rage_sys::system_info::current_local_ymd_hms();
                self.last_world_sec = ls;
                let local_label = format!("{lh:02}:{lm:02}:{ls:02}");
                let card = Rect::new(14.0, top, w, 196.0);
                canvas.fill_continuous_rect(card.x, card.y, card.w, card.h, 14.0, palette.elevated_bg);
                canvas.stroke_continuous_rect(card.x, card.y, card.w, card.h, 14.0, 1.0, palette.separator);

                // Analog Clock Face (local time matching the digital readout)
                let cx = card.x + 104.0;
                let cy = card.y + 98.0;
                let r = 68.0;
                canvas.fill_circle(cx, cy, r, palette.alt_surface_bg);
                canvas.stroke_circle(cx, cy, r, 1.5, palette.separator);
                for tick in 0..12 {
                    let ang = (tick as f32 / 12.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                    let r0 = r - 10.0;
                    let r1 = r - 4.0;
                    canvas.draw_line(
                        cx + ang.cos() * r0,
                        cy + ang.sin() * r0,
                        cx + ang.cos() * r1,
                        cy + ang.sin() * r1,
                        if tick % 3 == 0 { 2.2 } else { 1.2 },
                        palette.text_secondary,
                    );
                }
                let h_ang = (((lh % 12) as f32 + lm as f32 / 60.0) / 12.0) * std::f32::consts::TAU
                    - std::f32::consts::FRAC_PI_2;
                let m_ang = ((lm as f32 + ls as f32 / 60.0) / 60.0) * std::f32::consts::TAU
                    - std::f32::consts::FRAC_PI_2;
                let s_ang = (ls as f32 / 60.0) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                canvas.draw_line(cx, cy, cx + h_ang.cos() * 36.0, cy + h_ang.sin() * 36.0, 3.2, palette.text_primary);
                canvas.draw_line(cx, cy, cx + m_ang.cos() * 50.0, cy + m_ang.sin() * 50.0, 2.2, palette.text_primary);
                canvas.draw_line(cx, cy, cx + s_ang.cos() * 54.0, cy + s_ang.sin() * 54.0, 1.3, palette.accent);
                canvas.fill_circle(cx, cy, 3.5, palette.accent);

                let digital_px = if card.w < 380.0 { 24.0 } else { 34.0 };
                let digital_x = (card.x + 206.0).min(card.x + card.w - 110.0);
                canvas.draw_text_bold(fonts, &local_label, digital_x, card.y + 92.0, digital_px, palette.text_primary);
                canvas.draw_text(
                    fonts,
                    &format!("UTC {:02}:{:02}:{:02}", uh, um, us),
                    digital_x + 2.0,
                    card.y + 122.0,
                    14.0,
                    palette.text_secondary,
                );

                // World cities grid
                let cy0 = card.y + card.h + 14.0;
                let cw = (w - 12.0) * 0.5;
                for (i, (city, off)) in WORLD_CITIES.iter().enumerate() {
                    let col = (i % 2) as f32;
                    let row = (i / 2) as f32;
                    let cr = Rect::new(14.0 + col * (cw + 12.0), cy0 + row * 68.0, cw, 58.0);
                    if cr.y + cr.h > height - 10.0 {
                        break;
                    }
                    canvas.fill_continuous_rect(cr.x, cr.y, cr.w, cr.h, 12.0, palette.elevated_bg);
                    canvas.stroke_continuous_rect(cr.x, cr.y, cr.w, cr.h, 12.0, 1.0, palette.separator);
                    let ch = (uh as i32 + *off).rem_euclid(24);
                    canvas.draw_text_bold(fonts, city, cr.x + 14.0, cr.y + 26.0, 13.5, palette.text_primary);
                    canvas.draw_text(
                        fonts,
                        &format!("UTC{:+}", off),
                        cr.x + 14.0,
                        cr.y + 44.0,
                        11.5,
                        palette.text_secondary,
                    );
                    let t_str = format!("{ch:02}:{um:02}");
                    let tw = fonts.measure_width_tabular(&t_str, 18.0, true);
                    canvas.draw_text_tabular(fonts, &t_str, cr.x + cr.w - tw - 14.0, cr.y + 36.0, 18.0, palette.accent, true);
                }
            }
            1 => {
                let elapsed_str = format_hms_tenths(self.stopwatch_elapsed());
                let tw = fonts.measure_width_tabular(&elapsed_str, 46.0, true);
                canvas.draw_text_tabular(
                    fonts,
                    &elapsed_str,
                    (width - tw) * 0.5,
                    top + 88.0,
                    46.0,
                    palette.text_primary,
                    true,
                );
                let list_r = Rect::new(14.0, top + 116.0, w, (height - top - 184.0).max(60.0));
                canvas.fill_continuous_rect(list_r.x, list_r.y, list_r.w, list_r.h, 12.0, palette.elevated_bg);
                canvas.stroke_continuous_rect(list_r.x, list_r.y, list_r.w, list_r.h, 12.0, 1.0, palette.separator);
                if self.sw_laps.is_empty() {
                    canvas.draw_text(fonts, "Press Lap to record splits", list_r.x + 16.0, list_r.y + 28.0, 13.0, palette.text_secondary);
                } else {
                    for (idx, lap) in self.sw_laps.iter().rev().take(6).enumerate() {
                        let y = list_r.y + 28.0 + idx as f32 * 26.0;
                        if y + 10.0 > list_r.y + list_r.h {
                            break;
                        }
                        let n = self.sw_laps.len() - idx;
                        canvas.draw_text_bold(fonts, &format!("Lap {n}"), list_r.x + 16.0, y, 13.0, palette.text_secondary);
                        let lw = fonts.measure_width_tabular(lap, 13.5, false);
                        canvas.draw_text_tabular(fonts, lap, list_r.x + list_r.w - lw - 16.0, y, 13.5, palette.text_primary, false);
                    }
                }
            }
            _ => {
                let rem_secs = self.timer_remaining.as_secs();
                let ratio = if self.timer_total_secs > 0 {
                    (self.timer_remaining.as_secs_f32() / self.timer_total_secs as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let rem_str = format_countdown(rem_secs);
                let tw = fonts.measure_width_tabular(&rem_str, 48.0, true);
                canvas.draw_text_tabular(
                    fonts,
                    &rem_str,
                    (width - tw) * 0.5,
                    top + 96.0,
                    48.0,
                    if rem_secs == 0 {
                        Color::from_rgb_hex(0xFF5C6D)
                    } else {
                        palette.text_primary
                    },
                    true,
                );
                let bar_y = top + 128.0;
                canvas.fill_continuous_rect(36.0, bar_y, w - 44.0, 10.0, 5.0, palette.alt_surface_bg);
                let fill_w = (w - 44.0) * ratio;
                if fill_w > 1.0 {
                    canvas.fill_continuous_rect(36.0, bar_y, fill_w, 10.0, 5.0, palette.accent);
                }
            }
        }
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("tab", ActionValue::Index(i)) => self.tab = i,
            ("sw_toggle", ActionValue::Trigger) => {
                if self.sw_running {
                    if let Some(st) = self.sw_started.take() {
                        self.sw_accum += st.elapsed();
                    }
                    self.sw_running = false;
                } else {
                    self.sw_started = Some(Instant::now());
                    self.sw_running = true;
                }
            }
            ("sw_lap", ActionValue::Trigger) => {
                let s = format_hms_tenths(self.stopwatch_elapsed());
                self.sw_laps.push(s);
            }
            ("sw_reset", ActionValue::Trigger) => {
                self.sw_running = false;
                self.sw_accum = Duration::ZERO;
                self.sw_started = None;
                self.sw_laps.clear();
            }
            ("t_1m", ActionValue::Trigger) => self.set_timer_preset(60),
            ("t_5m", ActionValue::Trigger) => self.set_timer_preset(300),
            ("t_10m", ActionValue::Trigger) => self.set_timer_preset(600),
            ("t_25m", ActionValue::Trigger) => self.set_timer_preset(1500),
            ("t_toggle", ActionValue::Trigger) => {
                if self.timer_remaining.is_zero() {
                    self.timer_remaining = Duration::from_secs(self.timer_total_secs);
                }
                self.timer_last_tick = Instant::now();
                self.timer_running = !self.timer_running;
            }
            ("t_reset", ActionValue::Trigger) => {
                self.timer_running = false;
                self.timer_remaining = Duration::from_secs(self.timer_total_secs);
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(ClockApp::default(), 540, 480)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_stopwatch_and_countdown() {
        assert_eq!(format_hms_tenths(Duration::from_millis(65_400)), "01:05.4");
        assert_eq!(format_countdown(305), "05:05");
    }
}
