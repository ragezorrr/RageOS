//! Unified pure-Rust Lock Screen & Login Greeter (`AuthView`) matching the reference layout:
//! Top-right status bar, top `20px` Date + `84px` Clock, bottom `248px` pod with `64px` Avatar,
//! `38px` optical glass pill PasswordField with horizontal shake on failure, and User Grid switcher.

use std::time::{Duration, Instant};

use rage_theme::Color;

use crate::{
    canvas::{Canvas, FontCache},
    icons::{draw_glyph_icon, IconKind},
    media::{load_image_file, resolve_asset_path, PremulImage},
    widgets::Rect,
};

const AVATAR_NAMES: [&str; 10] = [
    "mountain-peak.jpg",
    "autumn-lake.jpg",
    "beach-waves.jpg",
    "blue-building.jpg",
    "city-night.jpg",
    "dandelion.jpg",
    "green-valley.jpg",
    "harbour-boat.jpg",
    "sky-bridge.jpg",
    "white-bird.jpg",
];

#[derive(Debug, Clone)]
pub struct AuthModel {
    pub username: String,
    pub password: String,
    pub users: Vec<String>,
    pub selecting_user: bool,
    pub date_text: String,
    pub time_text: String,
    pub battery_pct: u8,
    pub wifi_on: bool,
    pub keyboard_layout: String,
    pub error_message: Option<String>,
    pub hint_text: Option<String>,
    pub is_greeter: bool,
    pub show_session_pill: bool,
    pub session_name: String,
    pub shake_start: Option<Instant>,
    pub backdrop_glass_pill: bool,
    avatar_cache: Vec<(String, Option<PremulImage>)>,
}

impl AuthModel {
    pub fn new(username: String, users: Vec<String>, is_greeter: bool) -> Self {
        Self {
            username,
            password: String::new(),
            users,
            selecting_user: false,
            date_text: "Thu Nov 26".into(),
            time_text: "12:00".into(),
            battery_pct: 100,
            wifi_on: true,
            keyboard_layout: "US".into(),
            error_message: None,
            hint_text: None,
            is_greeter,
            show_session_pill: is_greeter,
            session_name: "RageOS Wayland".into(),
            shake_start: None,
            backdrop_glass_pill: false,
            avatar_cache: Vec::new(),
        }
    }

    pub fn trigger_error_shake(&mut self, msg: impl Into<String>) {
        self.error_message = Some(msg.into());
        self.password.clear();
        self.shake_start = Some(Instant::now());
    }

    pub fn clear_sensitive(&mut self) {
        self.password.clear();
        self.error_message = None;
        self.shake_start = None;
        self.selecting_user = false;
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        self.shake_start
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(400))
    }

    pub fn shake_offset_x(&self, now: Instant) -> f32 {
        let Some(start) = self.shake_start else {
            return 0.0;
        };
        let ms = now.saturating_duration_since(start).as_secs_f32() * 1000.0;
        if ms >= 400.0 {
            return 0.0;
        }
        let phase = (ms / 400.0) * std::f32::consts::TAU * 2.0;
        -8.0 * phase.sin() * (1.0 - ms / 400.0)
    }

    pub fn avatar_for_user(&mut self, user: &str, px: i32) -> Option<&PremulImage> {
        let key = format!("{user}:{px}");
        if let Some(pos) = self.avatar_cache.iter().position(|(k, _)| k == &key) {
            return self.avatar_cache[pos].1.as_ref();
        }
        let idx = user.bytes().fold(0usize, |acc, b| acc.wrapping_add(b as usize)) % AVATAR_NAMES.len();
        let img = resolve_asset_path("avatars", AVATAR_NAMES[idx])
            .and_then(|p| load_image_file(&p, px, px, true));
        self.avatar_cache.push((key, img));
        self.avatar_cache.last().and_then(|(_, v)| v.as_ref())
    }
}

pub fn user_fallback_color(user: &str) -> Color {
    const PALETTE: [u32; 6] = [0x3385FF, 0x35BF56, 0x8266FF, 0xCA64AC, 0xFEA042, 0xFF5C6D];
    let idx = user.bytes().fold(0usize, |acc, b| acc.wrapping_add(b as usize)) % PALETTE.len();
    Color::from_rgb_hex(PALETTE[idx])
}

/// Interactive hit regions computed in screen coordinates.
#[derive(Debug, Clone)]
pub struct AuthHitRegions {
    pub layout_pill: Rect,
    pub avatar_circle: Rect,
    pub password_pill: Rect,
    pub submit_btn: Rect,
    pub power_btn: Rect,
    pub restart_btn: Rect,
    pub user_tiles: Vec<(String, Rect)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthClickAction {
    None,
    SwitchLayout,
    Submit,
    ToggleUserGrid,
    SelectUser(String),
    Restart,
    PowerOff,
}

impl AuthHitRegions {
    pub fn layout_pill_rect(width: f32) -> Rect {
        Rect::new((width - 154.0).max(8.0), 5.0, 36.0, 22.0)
    }

    pub fn compute(width: f32, height: f32, model: &AuthModel) -> Self {
        let layout_pill = Self::layout_pill_rect(width);
        let pod_w = (width - 48.0).clamp(160.0, 248.0);
        let pod_x = (width - pod_w) * 0.5;
        let pod_h = if model.is_greeter { 182.0 } else { 158.0 };
        let pod_y = (height - 64.0 - pod_h).max(200.0);

        let avatar_cx = width * 0.5;
        let avatar_r = 32.0;
        let avatar_circle = Rect::new(avatar_cx - avatar_r, pod_y, 64.0, 64.0);

        let pill_y = pod_y + 64.0 + 10.0 + 22.0 + 12.0;
        let password_pill = Rect::new(pod_x, pill_y, pod_w, 38.0);
        let submit_btn = Rect::new(pod_x + pod_w - 33.0, pill_y + 5.0, 28.0, 28.0);

        let restart_btn = Rect::new(width - 178.0, height - 42.0, 76.0, 26.0);
        let power_btn = Rect::new(width - 94.0, height - 42.0, 78.0, 26.0);

        let mut user_tiles = Vec::new();
        if model.selecting_user && !model.users.is_empty() {
            let tile_w = 96.0;
            let gap = 8.0;
            let total_w = model.users.len() as f32 * tile_w
                + model.users.len().saturating_sub(1) as f32 * gap;
            let sx = ((width - total_w) * 0.5).max(24.0);
            let ty = (height - 64.0 - 110.0).max(210.0);
            for (i, u) in model.users.iter().enumerate() {
                user_tiles.push((
                    u.clone(),
                    Rect::new(sx + i as f32 * (tile_w + gap), ty, tile_w, 102.0),
                ));
            }
        }

        Self {
            layout_pill,
            avatar_circle,
            password_pill,
            submit_btn,
            power_btn,
            restart_btn,
            user_tiles,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32, model: &AuthModel) -> AuthClickAction {
        if self.layout_pill.contains(px, py) {
            return AuthClickAction::SwitchLayout;
        }
        if model.selecting_user {
            for (u, r) in &self.user_tiles {
                if r.contains(px, py) {
                    return AuthClickAction::SelectUser(u.clone());
                }
            }
            return AuthClickAction::ToggleUserGrid;
        }
        if model.is_greeter {
            if self.power_btn.contains(px, py) {
                return AuthClickAction::PowerOff;
            }
            if self.restart_btn.contains(px, py) {
                return AuthClickAction::Restart;
            }
        }
        if self.submit_btn.contains(px, py) {
            return AuthClickAction::Submit;
        }
        if self.avatar_circle.contains(px, py) && (model.users.len() > 1 || model.is_greeter) {
            return AuthClickAction::ToggleUserGrid;
        }
        AuthClickAction::None
    }

    pub fn hover_code(&self, px: f32, py: f32, model: &AuthModel) -> u8 {
        match self.hit_test(px, py, model) {
            AuthClickAction::SwitchLayout => 1,
            AuthClickAction::Submit => 2,
            AuthClickAction::ToggleUserGrid => {
                if model.selecting_user {
                    6
                } else {
                    3
                }
            }
            AuthClickAction::Restart => 4,
            AuthClickAction::PowerOff => 5,
            AuthClickAction::SelectUser(u) => {
                let idx = model.users.iter().position(|x| x == &u).unwrap_or(0);
                10 + (idx.min(200) as u8)
            }
            AuthClickAction::None => 0,
        }
    }
}

/// Renders the exact reference Lock/Login AuthView onto `canvas`.
#[allow(clippy::too_many_arguments)]
pub fn render_auth_screen(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    model: &mut AuthModel,
    width: f32,
    height: f32,
    pointer_x: f32,
    pointer_y: f32,
    now: Instant,
) {
    let white = Color::from_rgb_hex(0xFFFFFF);
    let shadow = Color::from_rgba8(0, 0, 0, 76);
    let regions = AuthHitRegions::compute(width, height, model);

    // 1. Top-right status bar (Keyboard layout + Wifi + Battery % inside top 32px, aligned with TopBar)
    let lp = regions.layout_pill;
    let lp_hov = lp.contains(pointer_x, pointer_y);
    canvas.fill_continuous_rect(
        lp.x,
        lp.y,
        lp.w,
        lp.h,
        7.0,
        white.with_alpha(if lp_hov { 0.30 } else { 0.16 }),
    );
    canvas.stroke_continuous_rect(lp.x, lp.y, lp.w, lp.h, 7.0, 1.0, white.with_alpha(0.30));
    let kw = fonts.measure_width_bold(&model.keyboard_layout, 11.5);
    let kx = lp.x + (lp.w - kw) * 0.5;
    let ky = lp.y + 15.0;
    canvas.draw_text_bold(fonts, &model.keyboard_layout, kx, ky + 1.0, 11.5, shadow);
    canvas.draw_text_bold(fonts, &model.keyboard_layout, kx, ky, 11.5, white);

    let batt_label = format!("{}%", model.battery_pct);
    let bw = fonts.measure_width_tabular(&batt_label, 12.5, true);
    let bar_cy = 16.0;
    let batt_txt_x = width - 16.0 - bw;
    canvas.draw_text_tabular(fonts, &batt_label, batt_txt_x, 20.5 + 1.0, 12.5, shadow, true);
    canvas.draw_text_tabular(fonts, &batt_label, batt_txt_x, 20.5, 12.5, white, true);
    draw_glyph_icon(canvas, batt_txt_x - 18.0, bar_cy + 1.0, 18.0, IconKind::Battery, shadow);
    draw_glyph_icon(canvas, batt_txt_x - 18.0, bar_cy, 18.0, IconKind::Battery, white);
    if model.wifi_on {
        draw_glyph_icon(canvas, batt_txt_x - 46.0, bar_cy + 1.0, 17.0, IconKind::Wifi, shadow);
        draw_glyph_icon(canvas, batt_txt_x - 46.0, bar_cy, 17.0, IconKind::Wifi, white);
    }

    // 2. Large top clock & date (Date 20px @ y=56, Time 84px below)
    let dw = fonts.measure_width_bold(&model.date_text, 20.0);
    let dx = (width - dw) * 0.5;
    canvas.draw_text_bold(fonts, &model.date_text, dx, 76.0 + 1.5, 20.0, shadow);
    canvas.draw_text_bold(fonts, &model.date_text, dx, 76.0, 20.0, white.with_alpha(0.95));

    let tw = fonts.measure_width_tabular(&model.time_text, 84.0, true);
    let tx = (width - tw) * 0.5;
    canvas.draw_text_tabular(fonts, &model.time_text, tx, 154.0 + 2.0, 84.0, shadow, true);
    canvas.draw_text_tabular(fonts, &model.time_text, tx, 154.0, 84.0, white, true);

    // 3. Bottom Auth Pod OR User Switcher Grid
    if model.selecting_user && !regions.user_tiles.is_empty() {
        let user_tiles = &regions.user_tiles;
        for (uname, tile_r) in user_tiles {
            let cx = tile_r.x + tile_r.w * 0.5;
            let cy = tile_r.y + 38.0;
            let hov = tile_r.contains(pointer_x, pointer_y);
            let is_cur = uname == &model.username;
            if hov || is_cur {
                let halo_a = if hov { 0.24 } else { 0.12 };
                canvas.fill_circle(cx, cy, 38.0, white.with_alpha(halo_a));
            }
            if let Some(av) = model.avatar_for_user(uname, 64) {
                canvas.fill_image_circle(cx, cy, 32.0, av);
            } else {
                canvas.fill_circle(cx, cy, 32.0, user_fallback_color(uname));
                let init = uname.chars().next().unwrap_or('U').to_uppercase().to_string();
                let iw = fonts.measure_width_bold(&init, 24.0);
                canvas.draw_text_bold(fonts, &init, cx - iw * 0.5, cy + 8.0, 24.0, white);
            }
            let nw = fonts.measure_width_bold(uname, 13.0);
            canvas.draw_text_bold(fonts, uname, cx - nw * 0.5, cy + 52.0, 13.0, white);
        }
        return;
    }

    // 64x64 User Avatar
    let av_cx = regions.avatar_circle.x + 32.0;
    let av_cy = regions.avatar_circle.y + 32.0;
    let av_hov = regions.avatar_circle.contains(pointer_x, pointer_y)
        && (model.users.len() > 1 || model.is_greeter);
    canvas.fill_circle(av_cx, av_cy + 1.5, 33.0, Color::from_rgba8(0, 0, 0, 64));
    let cur_user = model.username.clone();
    if let Some(av) = model.avatar_for_user(&cur_user, 64) {
        canvas.fill_image_circle(av_cx, av_cy, 32.0, av);
    } else {
        canvas.fill_circle(av_cx, av_cy, 32.0, user_fallback_color(&cur_user));
        let init = cur_user.chars().next().unwrap_or('U').to_uppercase().to_string();
        let iw = fonts.measure_width_bold(&init, 24.0);
        canvas.draw_text_bold(fonts, &init, av_cx - iw * 0.5, av_cy + 8.5, 24.0, white);
    }
    canvas.stroke_circle(av_cx, av_cy, 32.0, 1.0, white.with_alpha(if av_hov { 0.75 } else { 0.35 }));

    // 16px Display Name
    let uw = fonts.measure_width_bold(&model.username, 16.0);
    let uy = av_cy + 32.0 + 24.0;
    canvas.draw_text_bold(fonts, &model.username, (width - uw) * 0.5, uy + 1.0, 16.0, shadow);
    canvas.draw_text_bold(fonts, &model.username, (width - uw) * 0.5, uy, 16.0, white);

    // 38px Optical Glass Capsule Password Box + horizontal shake
    let shake = model.shake_offset_x(now);
    let pr = Rect::new(
        regions.password_pill.x + shake,
        regions.password_pill.y,
        regions.password_pill.w,
        regions.password_pill.h,
    );
    let pr_r = pr.h * 0.5;
    canvas.draw_outer_pill_shadow(pr.x, pr.y, pr.w, pr.h, pr_r, 8, 2.0, 0.22, true);
    if !model.backdrop_glass_pill {
        canvas.fill_rounded_rect(pr.x, pr.y, pr.w, pr.h, pr_r, Color::from_rgba8(116, 118, 124, 92));
        canvas.fill_rounded_gradient(
            pr.x,
            pr.y,
            pr.w,
            pr.h,
            pr_r,
            Color::from_rgba8(0, 0, 0, 16),
            Color::from_rgba8(255, 255, 255, 24),
        );
        canvas.stroke_rounded_rect(pr.x, pr.y, pr.w, pr.h, pr_r, 0.75, Color::from_rgba8(0, 0, 0, 56));
    }
    canvas.stroke_rounded_rect(
        pr.x + 0.75,
        pr.y + 0.75,
        (pr.w - 1.5).max(1.0),
        (pr.h - 1.5).max(1.0),
        (pr_r - 0.75).max(1.0),
        0.75,
        white.with_alpha(if model.backdrop_glass_pill { 0.30 } else { 0.36 }),
    );

    if model.password.is_empty() {
        canvas.draw_text(
            fonts,
            "Enter Password",
            pr.x + 16.0,
            pr.y + pr.h * 0.5 + 13.5 * 0.36,
            13.5,
            white.with_alpha(0.72),
        );
    } else {
        let mut dx = pr.x + 18.0;
        let max_dx = pr.x + pr.w - 44.0;
        for _ in 0..model.password.chars().count().min(28) {
            if dx > max_dx {
                break;
            }
            canvas.fill_circle(dx, pr.y + pr.h * 0.5, 3.2, white);
            dx += 10.0;
        }
        let caret_h = 18.0;
        canvas.fill_rounded_rect(
            (dx - 3.0).min(max_dx + 2.0),
            pr.y + (pr.h - caret_h) * 0.5,
            1.5,
            caret_h,
            0.75,
            white.with_alpha(0.78),
        );
    }

    // 28x28 circular Go button inside right edge
    let go_r = regions.submit_btn.w * 0.5;
    let go_cx = regions.submit_btn.x + go_r + shake;
    let go_cy = regions.submit_btn.y + regions.submit_btn.h * 0.5;
    let go_hov = regions.submit_btn.contains(pointer_x, pointer_y);
    let go_alpha = if model.password.is_empty() && model.hint_text.is_none() {
        0.12
    } else if go_hov {
        0.34
    } else {
        0.22
    };
    canvas.fill_circle(go_cx, go_cy, go_r, white.with_alpha(go_alpha));
    canvas.stroke_circle(go_cx, go_cy, go_r, 0.75, white.with_alpha(0.28));
    draw_glyph_icon(
        canvas,
        go_cx,
        go_cy,
        14.0,
        IconKind::ArrowRight,
        white.with_alpha(if model.password.is_empty() { 0.62 } else { 1.0 }),
    );

    // Error label or hint
    let cap_y = pr.y + pr.h + 20.0;
    if let Some(err) = &model.error_message {
        let ew = fonts.measure_width(err, 12.5);
        let err_col = Color::from_rgb_hex(0xFFB8B8);
        canvas.draw_text(fonts, err, (width - ew) * 0.5, cap_y + 1.0, 12.5, shadow);
        canvas.draw_text(fonts, err, (width - ew) * 0.5, cap_y, 12.5, err_col);
    } else if let Some(hint) = &model.hint_text {
        let hw = fonts.measure_width(hint, 12.5);
        canvas.draw_text(fonts, hint, (width - hw) * 0.5, cap_y, 12.5, white.with_alpha(0.78));
    }

    // Greeter bottom-left session pill & bottom-right power pills
    if model.is_greeter {
        if model.show_session_pill {
            let sw = fonts.measure_width(&model.session_name, 12.5) + 28.0;
            canvas.fill_rounded_rect(18.0, height - 42.0, sw, 26.0, 13.0, white.with_alpha(0.18));
            canvas.stroke_rounded_rect(18.0, height - 42.0, sw, 26.0, 13.0, 0.75, white.with_alpha(0.28));
            canvas.draw_text(fonts, &model.session_name, 32.0, height - 24.5, 12.5, white);
        }
        for (rect, label) in [(regions.restart_btn, "Restart"), (regions.power_btn, "Shut Down")] {
            let hov = rect.contains(pointer_x, pointer_y);
            canvas.fill_rounded_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                rect.h * 0.5,
                white.with_alpha(if hov { 0.30 } else { 0.18 }),
            );
            canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, rect.h * 0.5, 0.75, white.with_alpha(0.28));
            let lw = fonts.measure_width(label, 12.0);
            canvas.draw_text(fonts, label, rect.x + (rect.w - lw) * 0.5, rect.y + 17.5, 12.0, white);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_pill_hit_returns_switch_layout() {
        let mut model = AuthModel::new("alice".into(), vec!["alice".into()], true);
        let reg = AuthHitRegions::compute(1280.0, 800.0, &model);
        let lp = AuthHitRegions::layout_pill_rect(1280.0);
        assert_eq!(reg.layout_pill, lp);
        assert_eq!(
            reg.hit_test(lp.x + 10.0, lp.y + 10.0, &model),
            AuthClickAction::SwitchLayout
        );

        model.selecting_user = true;
        let reg_selecting = AuthHitRegions::compute(1280.0, 800.0, &model);
        assert_eq!(
            reg_selecting.hit_test(lp.x + 10.0, lp.y + 10.0, &model),
            AuthClickAction::SwitchLayout
        );
    }
}
