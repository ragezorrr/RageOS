//! Rasterizes crisp UI foreground textures (`MemoryRenderBuffer`) for adaptive TopBar,
//! dynamic Dock with raised-cosine magnification & arrow tooltips, multi-panel Control Center,
//! adaptive App Launcher with pagination & folders, Context/Global Menus, and unified LockScreen.

use std::{collections::HashSet, time::Instant};

use rage_sys::desktop_apps::DesktopEntry;
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    draw_animated_switch, draw_desktop_app_icon, draw_desktop_app_icon_cached,
    draw_glass_pill_lens, draw_glyph_icon, draw_squircle_icon_cached,
    render_auth_screen, AuthModel, Canvas, FontCache, IconKind, PremulImage, Rect, UiInteraction,
};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::Transform,
};

use crate::shell::{
    ActiveOsd, ActiveOverlay, ActiveScreenshotPreview, ControlCenterSubpanel, DockSlot,
    LauncherGridItem, NotificationHistoryItem, OsdKind, PolkitPromptState, PopupMenu, RegionHandle,
    ScreenshotSaveTarget, ScreenshotSelectMode, ScreenshotSelectState, ShellLayout, ShellModel,
};

/// Extra space above and around the Dock buffer reserved for magnification overhang, bounce lift, and tooltips.
pub const DOCK_TOOLTIP_HEADROOM: i32 = 96;
pub const DOCK_HORIZ_OVERHANG: i32 = 140;

/// Computed hitboxes inside TopBar for user menu, active app, Global Menu items, status icons & clock.
#[derive(Debug, Clone)]
pub struct TopBarRegions {
    pub user_btn: Rect,
    pub app_btn: Rect,
    pub menus: Vec<(String, Rect)>,
    pub tray_items: Vec<(usize, Rect)>,
    pub hidden_tray_indices: Vec<usize>,
    pub overflow_btn: Rect,
    pub kbd_btn: Rect,
    pub tray_cluster: Rect,
    pub batt_icon: Rect,
    pub wifi_icon: Rect,
    pub dnd_icon: Rect,
    pub search_icon: Rect,
    pub cc_icon: Rect,
    pub clock_btn: Rect,
}

impl TopBarRegions {
    pub fn compute(layout: &ShellLayout, fonts: &mut FontCache, model: &ShellModel) -> Self {
        let w = layout.topbar.size.w.max(1) as f32;
        let h = layout.topbar.size.h.max(1) as f32;
        let pill_h = (h - 8.0).max(18.0);
        let pill_y = 4.0;

        let user_btn = Rect::new(8.0, pill_y, 30.0, pill_h);

        let app_label = fonts.elide_text(&model.focused_app_name, 200.0, 13.5, true);
        let app_w = fonts.measure_width_bold(&app_label, 13.5);
        let app_btn = Rect::new(40.0, pill_y, app_w + 18.0, pill_h);

        let mut mx = app_btn.x + app_btn.w + 4.0;
        let mut menus = Vec::new();
        for name in ["File", "Edit", "View", "Window"] {
            let iw = fonts.measure_width_bold(name, 13.0);
            let r = Rect::new(mx, pill_y, iw + 18.0, pill_h);
            menus.push((name.to_string(), r));
            mx += r.w + 2.0;
        }

        let gap = 4.0_f32;
        let clock_w = fonts.measure_width_tabular(&model.clock_text, 13.0, true);
        let badge_extra_w = if model.notif_unread_count > 0 { 22.0 } else { 0.0 };
        let clock_btn = Rect::new(
            (w - clock_w - 26.0 - badge_extra_w).max(mx + 12.0),
            pill_y,
            clock_w + 18.0 + badge_extra_w,
            pill_h,
        );

        let cc_icon = Rect::new(clock_btn.x - 34.0 - gap, pill_y, 34.0, pill_h);
        let mut cursor_x = cc_icon.x;
        let search_icon = if model.show_search {
            cursor_x -= 34.0 + gap;
            Rect::new(cursor_x, pill_y, 34.0, pill_h)
        } else {
            Rect::new(cursor_x, pill_y, 0.0, 0.0)
        };
        let kbd_w = keyboard_pill_width(fonts, &model.keyboard_layout, model.show_input_name);
        cursor_x -= kbd_w + gap;
        let kbd_btn = Rect::new(cursor_x.max(mx + 8.0), pill_y, kbd_w, pill_h);
        cursor_x = kbd_btn.x;

        let dnd_icon = if model.dnd_enabled {
            cursor_x -= 32.0 + gap;
            Rect::new(cursor_x, pill_y, 32.0, pill_h)
        } else {
            Rect::new(cursor_x, pill_y, 0.0, 0.0)
        };
        let wifi_icon = if model.show_wifi || model.ethernet_connected {
            cursor_x -= 34.0 + gap;
            Rect::new(cursor_x, pill_y, 34.0, pill_h)
        } else {
            Rect::new(cursor_x, pill_y, 0.0, 0.0)
        };
        let batt_icon = if model.show_battery {
            let pct_w = if model.show_battery_pct {
                let pct_str = format!("{}%", model.battery_pct.min(100));
                fonts.measure_width_tabular(&pct_str, 11.5, true) + 5.0
            } else {
                0.0
            };
            let bw = (pct_w + 36.0).ceil();
            cursor_x -= bw + gap;
            Rect::new(cursor_x, pill_y, bw, pill_h)
        } else {
            Rect::new(cursor_x, pill_y, 0.0, 0.0)
        };
        let tray_x = cursor_x;
        let tray_cluster = Rect::new(tray_x, pill_y, (clock_btn.x - tray_x - gap).max(0.0), pill_h);

        let mut tray_items = Vec::new();
        let mut hidden_tray_indices = Vec::new();
        let total_tray = model.tray_items.len();
        let inline_cap = if model.tray_overflow_expanded || total_tray <= 4 {
            total_tray.min(10)
        } else {
            4
        };
        let mut tx = tray_cluster.x - 4.0;
        let badge_w = 28.0;
        for idx in 0..total_tray {
            if tray_items.len() >= inline_cap {
                hidden_tray_indices.extend(idx..total_tray);
                break;
            }
            let next_tx = tx - (badge_w + 2.0);
            let min_left = if idx + 1 < total_tray || model.tray_overflow_expanded {
                mx + 38.0
            } else {
                mx + 12.0
            };
            if next_tx <= min_left {
                hidden_tray_indices.extend(idx..total_tray);
                break;
            }
            tx = next_tx;
            tray_items.push((idx, Rect::new(tx, pill_y, badge_w, pill_h)));
        }

        let overflow_btn = if !hidden_tray_indices.is_empty()
            || (model.tray_overflow_expanded && total_tray > 4)
        {
            let ov_w = 24.0;
            let ov_x = (tx - ov_w - 2.0).max(mx + 8.0);
            if ov_x + ov_w <= tray_cluster.x {
                Rect::new(ov_x, pill_y, ov_w, pill_h)
            } else {
                Rect::new(cursor_x, pill_y, 0.0, 0.0)
            }
        } else {
            Rect::new(cursor_x, pill_y, 0.0, 0.0)
        };

        Self {
            user_btn,
            app_btn,
            menus,
            tray_items,
            hidden_tray_indices,
            overflow_btn,
            kbd_btn,
            tray_cluster,
            batt_icon,
            wifi_icon,
            dnd_icon,
            search_icon,
            cc_icon,
            clock_btn,
        }
    }
}

/// Optional 96px top protective scrim preventing bright/dark wallpaper areas from washing out bar ink.
pub fn render_topbar_scrim(width: i32, top_light_fg: bool) -> MemoryRenderBuffer {
    let w = width.max(1);
    let h = 96;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    const STOPS: [f32; 6] = [1.0, 0.896, 0.648, 0.352, 0.104, 0.0];
    let (rgb, max_a) = if top_light_fg {
        ((0u8, 0u8, 0u8), 0.34_f32)
    } else {
        ((255u8, 255u8, 255u8), 0.36_f32)
    };
    for y in 0..h {
        let t = (y as f32 / (h - 1) as f32) * 5.0;
        let i0 = (t.floor() as usize).min(4);
        let frac = t - i0 as f32;
        let curve = STOPS[i0] + (STOPS[i0 + 1] - STOPS[i0]) * frac;
        let a = (curve * max_a).clamp(0.0, 1.0);
        let b = (rgb.2 as f32 * a).round() as u8;
        let g = (rgb.1 as f32 * a).round() as u8;
        let r = (rgb.0 as f32 * a).round() as u8;
        let alpha = (a * 255.0).round() as u8;
        let row_off = (y * w * 4) as usize;
        for x in 0..(w as usize) {
            let idx = row_off + x * 4;
            pixels[idx] = b;
            pixels[idx + 1] = g;
            pixels[idx + 2] = r;
            pixels[idx + 3] = alpha;
        }
    }
    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None)
}

/// Draws double chevrons (`»` when collapsed / overflowing, `«` when expanded) inside `r`.
fn draw_topbar_overflow_chevrons(
    canvas: &mut Canvas<'_>,
    r: Rect,
    cy: f32,
    expanded: bool,
    fg: Color,
    shadow: Option<Color>,
) {
    let cx = (r.x + r.w * 0.5).round();
    let dy = 3.2_f32;
    let dx = 2.4_f32;
    let offsets = [-2.2_f32, 2.2_f32];
    let dir = if expanded { -1.0_f32 } else { 1.0_f32 };
    let draw_pair = |c: &mut Canvas<'_>, y_off: f32, col: Color| {
        let y0 = cy + y_off;
        for ox in offsets {
            let tip_x = cx + ox + dir * dx * 0.5;
            let tail_x = cx + ox - dir * dx * 0.5;
            c.draw_line(tail_x, y0 - dy, tip_x, y0, 1.4, col);
            c.draw_line(tip_x, y0, tail_x, y0 + dy, 1.4, col);
        }
    };
    if let Some(sh) = shadow {
        draw_pair(canvas, 1.0, sh);
    }
    draw_pair(canvas, 0.0, fg);
}

/// Maps compact XKB layout codes to readable display names for the TopBar and menu.
pub(crate) fn keyboard_layout_display_name(code: &str) -> &'static str {
    if code.eq_ignore_ascii_case("RU") {
        "Russian"
    } else {
        "U.S."
    }
}

fn keyboard_keycap_width(fonts: &mut FontCache, code: &str) -> f32 {
    let tw = fonts.measure_width_bold(code, 10.0);
    (tw + 8.0).round().clamp(21.0, 34.0)
}

fn keyboard_pill_width(fonts: &mut FontCache, code: &str, show_input_name: bool) -> f32 {
    let cap_w = keyboard_keycap_width(fonts, code);
    if show_input_name {
        let name_w = fonts.measure_width_bold(keyboard_layout_display_name(code), 12.5);
        (cap_w + 6.0 + name_w + 14.0).max(cap_w + 20.0)
    } else {
        (cap_w + 12.0).max(34.0)
    }
}

/// Draws a monochrome rounded keycap badge for the active keyboard layout with optional layout name.
#[allow(clippy::too_many_arguments)]
fn draw_topbar_keyboard_indicator(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    r: Rect,
    cy: f32,
    baseline: f32,
    code: &str,
    show_input_name: bool,
    fg: Color,
    shadow: Option<Color>,
) {
    let cap_w = keyboard_keycap_width(fonts, code);
    let cap_h = 14.0_f32;
    let cap_x = if show_input_name {
        (r.x + 7.0).round()
    } else {
        (r.x + (r.w - cap_w) * 0.5).round()
    };
    let cap_y = (cy - cap_h * 0.5).round();
    canvas.stroke_continuous_rect(cap_x, cap_y, cap_w, cap_h, 4.0, 1.4, fg);

    let code_tw = fonts.measure_width_bold(code, 10.0);
    let code_tx = (cap_x + (cap_w - code_tw) * 0.5).round();
    let code_by = cap_y + 10.5;
    canvas.draw_text_bold(fonts, code, code_tx, code_by, 10.0, fg);

    if show_input_name {
        let name = keyboard_layout_display_name(code);
        let nx = cap_x + cap_w + 6.0;
        if let Some(sh) = shadow {
            canvas.draw_text_bold(fonts, name, nx, baseline + 1.0, 12.5, sh);
        }
        canvas.draw_text_bold(fonts, name, nx, baseline, 12.5, fg);
    }
}

/// Draws the monochrome capsule battery with inset charge bar, terminal nub, and cutout bolt.
#[allow(clippy::too_many_arguments)]
fn draw_topbar_battery_capsule(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    r: Rect,
    cy: f32,
    baseline: f32,
    model: &ShellModel,
    fg: Color,
    shadow: Option<Color>,
) {
    let pct = model.battery_pct.min(100);
    let bw = 21.5_f32;
    let bh = 11.5_f32;
    let cap_y = (cy - bh * 0.5).round();
    let cap_x = if model.show_battery_pct {
        let pct_str = format!("{pct}%");
        let pct_w = fonts.measure_width_tabular(&pct_str, 11.5, true);
        let tx = r.x + 6.5;
        if let Some(sh) = shadow {
            canvas.draw_text_tabular(fonts, &pct_str, tx, baseline + 1.0, 11.5, sh, true);
        }
        canvas.draw_text_tabular(fonts, &pct_str, tx, baseline, 11.5, fg, true);
        (tx + pct_w + 4.0).round()
    } else {
        (r.x + (r.w - (bw + 2.3)) * 0.5).round()
    };

    let on_power = model.battery_charging || model.battery_ac_online;
    let low_discharging = !on_power && pct <= 20;
    let power_saver = model.power_profile.eq_ignore_ascii_case("power-saver");

    let fill_col = if low_discharging {
        Color::from_rgb_hex(0xFF3B30)
    } else if power_saver {
        if model.top_light_fg {
            Color::from_rgb_hex(0xFFD60A)
        } else {
            Color::from_rgb_hex(0xD99B00)
        }
    } else {
        fg
    };
    let shell_col = if low_discharging {
        fill_col.with_alpha(0.55)
    } else {
        fg.with_alpha(fg.a * 0.52)
    };
    let track_col = if low_discharging {
        Color::from_rgba8(255, 59, 48, 92)
    } else {
        fg.with_alpha(fg.a * 0.36)
    };

    canvas.draw_battery_glyph(
        cap_x,
        cap_y,
        bw,
        bh,
        pct as f32 / 100.0,
        on_power,
        shell_col,
        track_col,
        fill_col,
    );
}

/// Rasterizes the 32px TopBar with adaptive foreground contrast, user avatar, Global Menu,
/// right-side status capsules (overflow chevron, layout, pill battery, Wi-Fi/Ethernet, Focus,
/// Search, Control Center), and right-aligned tabular clock.
/// Renders the TopBar reusing caller-owned `scratch` ARGB8888 pixel storage.
#[allow(clippy::too_many_arguments)]
pub fn render_topbar_buffer_into(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    model: &ShellModel,
    overlay: ActiveOverlay,
    open_menu: Option<&PopupMenu>,
    user_avatar: Option<&PremulImage>,
    pointer_x: f32,
    pointer_y: f32,
    scratch: &mut Vec<u8>,
) -> (MemoryRenderBuffer, TopBarRegions) {
    let w = layout.topbar.size.w.max(1);
    let h = layout.topbar.size.h.max(1);
    let reg = rasterize_topbar_pixels_into(
        layout,
        theme,
        fonts,
        model,
        overlay,
        open_menu,
        user_avatar,
        pointer_x,
        pointer_y,
        scratch,
    );
    let buf = MemoryRenderBuffer::from_slice(scratch, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (buf, reg)
}

/// Rasterizes the 32px TopBar into a premultiplied ARGB8888 byte buffer alongside hitboxes.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_topbar_pixels(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    model: &ShellModel,
    overlay: ActiveOverlay,
    open_menu: Option<&PopupMenu>,
    user_avatar: Option<&PremulImage>,
    pointer_x: f32,
    pointer_y: f32,
) -> (Vec<u8>, TopBarRegions) {
    let mut pixels = Vec::new();
    let reg = rasterize_topbar_pixels_into(
        layout,
        theme,
        fonts,
        model,
        overlay,
        open_menu,
        user_avatar,
        pointer_x,
        pointer_y,
        &mut pixels,
    );
    (pixels, reg)
}

/// Rasterizes the 32px TopBar into caller-owned `pixels`, resizing and clearing in place.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_topbar_pixels_into(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    model: &ShellModel,
    overlay: ActiveOverlay,
    open_menu: Option<&PopupMenu>,
    user_avatar: Option<&PremulImage>,
    pointer_x: f32,
    pointer_y: f32,
    pixels: &mut Vec<u8>,
) -> TopBarRegions {
    let w = layout.topbar.size.w.max(1);
    let h = layout.topbar.size.h.max(1);
    let needed = (w * h * 4) as usize;
    pixels.resize(needed, 0);
    pixels.fill(0);
    let mut canvas = Canvas::new(w, h, pixels);
    let reg = TopBarRegions::compute(layout, fonts, model);

    let light_fg = model.top_light_fg;
    let fg = if light_fg {
        Color::from_rgb_hex(0xFFFFFF)
    } else {
        Color::from_rgba8(0, 0, 0, 217)
    };
    let dim_fg = fg.with_alpha(fg.a * 0.55);
    let shadow = if light_fg {
        Some(Color::from_rgba8(0, 0, 0, 64))
    } else {
        None
    };
    let pill_fill = if light_fg {
        Color::from_rgba8(255, 255, 255, 51)
    } else {
        Color::from_rgba8(0, 0, 0, 26)
    };

    let baseline = h as f32 * 0.5 + 4.5;
    let cy = h as f32 * 0.5;

    let menu_tag = open_menu.map(|m| m.tag.as_str());

    let draw_pill = |c: &mut Canvas<'_>, r: Rect, active: bool| {
        if active {
            c.fill_continuous_rect(r.x, r.y, r.w, r.h, r.h * 0.5, pill_fill);
        }
    };

    // 1. User Avatar (19x19 circular)
    draw_pill(&mut canvas, reg.user_btn, menu_tag == Some("user"));
    let ucx = reg.user_btn.x + reg.user_btn.w * 0.5;
    if let Some(av) = user_avatar {
        canvas.fill_image_circle(ucx, cy, 9.5, av);
    } else {
        canvas.fill_circle(ucx, cy, 9.5, rage_ui::auth_ui::user_fallback_color(&model.username));
        let init = model
            .username
            .chars()
            .next()
            .unwrap_or('R')
            .to_uppercase()
            .to_string();
        let iw = fonts.measure_width_bold(&init, 10.5);
        canvas.draw_text_bold(fonts, &init, ucx - iw * 0.5, cy + 3.6, 10.5, Color::from_rgb_hex(0xFFFFFF));
    }

    // 2. Bold Focused Application Name (elided to fit cleanly next to menus)
    draw_pill(&mut canvas, reg.app_btn, menu_tag == Some("app"));
    let app_label = fonts.elide_text(&model.focused_app_name, 200.0, 13.5, true);
    if let Some(sh) = shadow {
        canvas.draw_text_bold(fonts, &app_label, reg.app_btn.x + 9.0, baseline + 1.0, 13.5, sh);
    }
    canvas.draw_text_bold(fonts, &app_label, reg.app_btn.x + 9.0, baseline, 13.5, fg);

    // 3. Global Menu Items
    for (label, r) in &reg.menus {
        let tag = format!("menu:{label}");
        draw_pill(&mut canvas, *r, menu_tag == Some(tag.as_str()));
        if let Some(sh) = shadow {
            canvas.draw_text_bold(fonts, label, r.x + 9.0, baseline + 1.0, 13.0, sh);
        }
        canvas.draw_text_bold(fonts, label, r.x + 9.0, baseline, 13.0, fg);
    }

    let bar_hovered = pointer_y >= 0.0 && pointer_y <= h as f32;
    let draw_right_pill = |c: &mut Canvas<'_>, r: Rect, active: bool| {
        if r.w <= 0.0 {
            return;
        }
        let rad = r.h * 0.5;
        if active {
            c.fill_continuous_rect(r.x, r.y, r.w, r.h, rad, pill_fill);
        } else if bar_hovered && r.contains(pointer_x, pointer_y) {
            c.fill_continuous_rect(
                r.x,
                r.y,
                r.w,
                r.h,
                rad,
                pill_fill.with_alpha(pill_fill.a * 0.55),
            );
        }
    };

    // 3b. Overflow Chevron + StatusNotifier Tray Items + Keyboard Layout Pill
    if reg.overflow_btn.w > 0.0 {
        let ov_active = menu_tag == Some("tray_overflow")
            || (model.tray_overflow_expanded && reg.hidden_tray_indices.is_empty());
        draw_right_pill(&mut canvas, reg.overflow_btn, ov_active);
        let expanded_dir = model.tray_overflow_expanded && reg.hidden_tray_indices.is_empty();
        draw_topbar_overflow_chevrons(&mut canvas, reg.overflow_btn, cy, expanded_dir, fg, shadow);
    }

    for (idx, r) in &reg.tray_items {
        let Some(item) = model.tray_items.get(*idx) else {
            continue;
        };
        let tag = format!("tray:{}", item.service);
        draw_right_pill(&mut canvas, *r, menu_tag == Some(tag.as_str()));
        if let Some(img) = &item.icon_pixmap {
            let icon_px = 17.0_f32;
            let ix = (r.x + (r.w - icon_px) * 0.5).round();
            let iy = (r.y + (r.h - icon_px) * 0.5).round();
            canvas.blit_premul_bgra(ix, iy, icon_px, icon_px, img, 1.0);
        } else {
            let label = if !item.title.is_empty() {
                item.title.as_str()
            } else {
                item.id.as_str()
            };
            let lower = label.to_ascii_lowercase();
            let glyph = if lower.contains("wifi") || lower.contains("nm-") || lower.contains("network") {
                Some(IconKind::Wifi)
            } else if lower.contains("blue") || lower.contains("bt") {
                Some(IconKind::Bluetooth)
            } else if lower.contains("vol") || lower.contains("audio") || lower.contains("pulse") || lower.contains("pipewire") {
                Some(IconKind::Volume)
            } else if lower.contains("mic") {
                Some(IconKind::Mic)
            } else if lower.contains("batt") || lower.contains("power") {
                Some(IconKind::Battery)
            } else if lower.contains("media") || lower.contains("player") || lower.contains("music") {
                Some(IconKind::Player)
            } else {
                None
            };
            if let Some(kind) = glyph {
                draw_glyph_icon(&mut canvas, (r.x + r.w * 0.5).round(), cy.round(), 16.5, kind, fg);
            } else {
                let init = label
                    .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
                    .chars()
                    .next()
                    .unwrap_or('•')
                    .to_uppercase()
                    .to_string();
                let tw = fonts.measure_width_bold(&init, 10.5);
                canvas.draw_text_bold(
                    fonts,
                    &init,
                    r.x + (r.w - tw) * 0.5,
                    cy + 3.8,
                    10.5,
                    fg,
                );
            }
        }
    }

    draw_right_pill(&mut canvas, reg.kbd_btn, menu_tag == Some("kbd"));
    draw_topbar_keyboard_indicator(
        &mut canvas,
        fonts,
        reg.kbd_btn,
        cy,
        baseline,
        &model.keyboard_layout,
        model.show_input_name,
        fg,
        shadow,
    );

    // 4. Right Status Cluster (Battery Capsule, Wi-Fi/Ethernet, Focus/DND, Search, Control Center)
    let cc_open = overlay == ActiveOverlay::ControlCenter;
    let search_open = overlay == ActiveOverlay::Launcher;
    let notif_open = overlay == ActiveOverlay::NotificationCenter;

    let draw_icon = |c: &mut Canvas<'_>, r: Rect, kind: IconKind, size: f32, enabled: bool| {
        let col = if enabled { fg } else { dim_fg };
        let icx = (r.x + r.w * 0.5).round();
        draw_glyph_icon(c, icx, cy.round(), size, kind, col);
    };

    if model.show_battery {
        draw_right_pill(&mut canvas, reg.batt_icon, menu_tag == Some("battery"));
        draw_topbar_battery_capsule(&mut canvas, fonts, reg.batt_icon, cy, baseline, model, fg, shadow);
    }
    if model.show_wifi || model.ethernet_connected {
        draw_right_pill(&mut canvas, reg.wifi_icon, menu_tag == Some("wifi"));
        let net_kind = if model.ethernet_connected {
            IconKind::Ethernet
        } else {
            IconKind::wifi_for_signal(model.wifi_enabled, model.wifi_connected, model.wifi_signal_pct)
        };
        let net_enabled = model.ethernet_connected || model.wifi_enabled;
        draw_icon(&mut canvas, reg.wifi_icon, net_kind, 17.5, net_enabled);
    }
    if model.dnd_enabled {
        draw_right_pill(&mut canvas, reg.dnd_icon, false);
        draw_icon(&mut canvas, reg.dnd_icon, IconKind::DarkMode, 15.5, true);
    }
    if model.show_search {
        draw_right_pill(&mut canvas, reg.search_icon, search_open);
        draw_icon(&mut canvas, reg.search_icon, IconKind::Search, 16.5, true);
    }
    draw_right_pill(&mut canvas, reg.cc_icon, cc_open);
    draw_icon(&mut canvas, reg.cc_icon, IconKind::ControlCenter, 17.5, true);

    // 5. Tabular Clock on far right ("Thu Nov 26  11:32")
    draw_right_pill(&mut canvas, reg.clock_btn, notif_open || menu_tag == Some("clock"));
    if let Some(sh) = shadow {
        canvas.draw_text_tabular(fonts, &model.clock_text, reg.clock_btn.x + 9.0, baseline + 1.0, 13.0, sh, true);
    }
    canvas.draw_text_tabular(fonts, &model.clock_text, reg.clock_btn.x + 9.0, baseline, 13.0, fg, true);
    if model.notif_unread_count > 0 {
        let pal = theme.palette();
        let dot_col = if model.dnd_enabled {
            pal.text_secondary
        } else {
            pal.accent
        };
        let cnt_lbl = if model.notif_unread_count > 99 {
            "99+".to_string()
        } else {
            model.notif_unread_count.to_string()
        };
        let tw = fonts.measure_width_bold(&cnt_lbl, 9.5);
        let bw = (tw + 8.0).clamp(16.0, 26.0);
        let bx = reg.clock_btn.x + reg.clock_btn.w - bw - 5.0;
        let by = reg.clock_btn.y + (reg.clock_btn.h - 15.0) * 0.5;
        canvas.fill_rounded_rect(bx, by, bw, 15.0, 7.5, dot_col);
        canvas.draw_text_bold(
            fonts,
            &cnt_lbl,
            bx + (bw - tw) * 0.5,
            by + 11.0,
            9.5,
            Color::from_rgb_hex(0xFFFFFF),
        );
    }

    reg
}

/// Computed hitboxes and dynamic glass expansion for magnified Dock slots (desktop logical coords).
#[derive(Debug, Clone)]
pub struct DockMagLayout {
    pub slots: Vec<(f32, f32, f32)>, // (center_x, top_y, visual_size)
    pub left_expand: f32,
    pub right_expand: f32,
}

/// Computes magnification scale and horizontal displacement using an integral raised-cosine curve (`3.5` slots).
pub fn dock_slot_magnification(
    slots: &[DockSlot],
    dock_rect_x: f32,
    icon_sz: f32,
    gap: f32,
    mag_ramp: f32,
    focus_x: f32,
) -> Vec<(f32, f32)> {
    let pitch = icon_sz + gap;
    let radius = 3.2 * pitch;
    let peak = 1.52_f32.min(88.0 / icon_sz.max(36.0)).max(1.20);
    let slot_peak = (peak * icon_sz + gap) / pitch.max(1.0);
    let height = ((slot_peak - 1.0) * mag_ramp).max(0.0);

    let mut out = Vec::with_capacity(slots.len());
    for slot in slots {
        if height <= 0.001 {
            out.push((0.0, 1.0));
            continue;
        }
        let cx = (slot.rect.x - dock_rect_x) + slot.rect.w * 0.5;
        let d = cx - focus_x;
        let disp = if d.abs() >= radius {
            let sign = d.signum();
            sign * height * radius * 0.5
        } else {
            height * (d * 0.5 + (radius / (2.0 * std::f32::consts::PI)) * (std::f32::consts::PI * d / radius).sin())
        };
        let scale = if slot.is_divider || d.abs() >= radius {
            1.0
        } else {
            1.0 + (peak - 1.0) * mag_ramp * 0.5 * (1.0 + (std::f32::consts::PI * d / radius).cos())
        };
        out.push((disp, scale));
    }
    out
}

/// Computes world-space magnified icon positions and symmetrical Dock glass expansion bounds.
pub fn compute_dock_mag_layout(
    layout: &ShellLayout,
    theme: &RageTheme,
    slots: &[DockSlot],
    mag_ramp: f32,
    mag_focus_x: f32,
    bounce_lifts: &[f32],
    dock_hidden_offset: f32,
) -> DockMagLayout {
    let icon_sz = theme.shell.dock_icon_size as f32;
    let gap = (icon_sz * 16.0 / 54.0).round().max(8.0);
    let mag = dock_slot_magnification(
        slots,
        layout.dock.loc.x as f32,
        icon_sz,
        gap,
        mag_ramp,
        mag_focus_x,
    );

    let mut first_dx = None;
    let mut last_dx = 0.0_f32;
    let mut first_scale = 1.0_f32;
    let mut last_scale = 1.0_f32;
    for (idx, s) in slots.iter().enumerate() {
        if s.is_divider {
            continue;
        }
        let (dx, sc) = mag.get(idx).copied().unwrap_or((0.0, 1.0));
        if first_dx.is_none() {
            first_dx = Some(dx);
            first_scale = sc;
        }
        last_dx = dx;
        last_scale = sc;
    }
    let first_dx = first_dx.unwrap_or(0.0);
    let mid_dx = 0.5 * (first_dx + last_dx);
    let left_expand = (-(first_dx - mid_dx) + 0.5 * (first_scale - 1.0) * icon_sz).max(0.0);
    let right_expand = ((last_dx - mid_dx) + 0.5 * (last_scale - 1.0) * icon_sz).max(0.0);

    let mut out_slots = Vec::with_capacity(slots.len());
    for (idx, slot) in slots.iter().enumerate() {
        let (dx, scale) = mag.get(idx).copied().unwrap_or((0.0, 1.0));
        let shift = dx - mid_dx;
        let cx = slot.rect.x + slot.rect.w * 0.5 + shift;
        let size = slot.rect.w * scale;
        let bounce = bounce_lifts.get(idx).copied().unwrap_or(0.0);
        let lift = (scale - 1.0) * icon_sz * 0.28;
        let top_y = (slot.rect.y + slot.rect.h - size - lift - bounce) + dock_hidden_offset;
        out_slots.push((cx, top_y, size));
    }

    // Always center dividers geometrically between neighboring icons' visual edges during magnification
    for (idx, slot) in slots.iter().enumerate() {
        if slot.is_divider && idx > 0 && idx + 1 < out_slots.len() {
            let (prev_cx, _, prev_sz) = out_slots[idx - 1];
            let (next_cx, _, next_sz) = out_slots[idx + 1];
            let prev_right = prev_cx + prev_sz * 0.5;
            let next_left = next_cx - next_sz * 0.5;
            out_slots[idx].0 = 0.5 * (prev_right + next_left);
        }
    }

    DockMagLayout {
        slots: out_slots,
        left_expand,
        right_expand,
    }
}

/// Rasterizes a single Dock icon into transparent `raster_px x raster_px` BGRA (`Fourcc::Argb8888`) pixels for GPU caching.
pub fn rasterize_dock_icon_rgba(slot: &DockSlot, raster_px: i32) -> (i32, Vec<u8>) {
    let px = raster_px.max(8);
    let mut pixels = vec![0u8; (px * px * 4) as usize];
    let mut canvas = Canvas::new(px, px, &mut pixels);
    let pf = px as f32;
    if let Some(desk_icon) = slot.desktop_icon.as_deref() {
        draw_desktop_app_icon_cached(
            &mut canvas,
            Rect::new(0.0, 0.0, pf, pf),
            Some(desk_icon),
            &slot.tooltip,
            &slot.tooltip,
            px,
        );
    } else {
        draw_squircle_icon_cached(&mut canvas, Rect::new(0.0, 0.0, pf, pf), slot.icon, px);
    }
    (px, pixels)
}

#[allow(clippy::too_many_arguments)]
fn draw_dock_slots_pass(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    slots: &[DockSlot],
    mag_ramp: f32,
    mag_focus_x: f32,
    hovered_idx: Option<usize>,
    pressed_idx: Option<usize>,
    bounce_lifts: &[f32],
    dock_hidden_offset: f32,
    dock_light_fg: bool,
    draw_icons: bool,
    pixels: &mut Vec<u8>,
) -> MemoryRenderBuffer {
    let w = layout.dock.size.w.max(1) + DOCK_HORIZ_OVERHANG * 2;
    let h = layout.dock.size.h.max(1) + DOCK_TOOLTIP_HEADROOM;
    let needed = (w * h * 4) as usize;
    pixels.resize(needed, 0);
    pixels.fill(0);
    let mut canvas = Canvas::new(w, h, pixels);
    let palette = theme.palette();

    let buf_x0 = (layout.dock.loc.x - DOCK_HORIZ_OVERHANG) as f32;
    let buf_y0 = (layout.dock.loc.y - DOCK_TOOLTIP_HEADROOM) as f32;
    let mag_layout = compute_dock_mag_layout(
        layout,
        theme,
        slots,
        mag_ramp,
        mag_focus_x,
        bounce_lifts,
        dock_hidden_offset,
    );

    let mut hovered_tooltip: Option<(f32, f32, &str)> = None;
    let mag_raster_px = ((theme.shell.dock_icon_size as f32 * 1.65) * (64.0 / 56.0)).round() as i32;

    for (idx, slot) in slots.iter().enumerate() {
        let (cx_w, iy_w, size) = mag_layout.slots[idx];
        let cx = cx_w - buf_x0;
        let iy = iy_w - buf_y0;

        if slot.is_divider {
            let div_h = ((layout.dock.size.h as f32) * 44.0 / 86.0).round();
            let div_y = DOCK_TOOLTIP_HEADROOM as f32 + (layout.dock.size.h as f32 - div_h) * 0.5 + dock_hidden_offset;
            let div_col = if dock_light_fg {
                Color::from_rgba8(255, 255, 255, 115)
            } else {
                Color::from_rgba8(28, 32, 40, 82)
            };
            canvas.fill_rounded_rect(cx - 0.5, div_y, 1.0, div_h, 0.5, div_col);
            continue;
        }

        if hovered_idx == Some(idx) {
            hovered_tooltip = Some((cx, iy, slot.tooltip.as_str()));
        }

        let draw_sz = if slot.icon == IconKind::Trash {
            size
        } else {
            size * (64.0 / 56.0)
        };
        let ix = cx - draw_sz * 0.5;
        let press_shift = if pressed_idx == Some(idx) { 1.5 } else { 0.0 };
        let draw_iy = iy + press_shift - (draw_sz - size) * 0.5;
        if draw_icons {
            let raster_px = if mag_ramp > 0.001 {
                mag_raster_px
            } else {
                draw_sz.round() as i32
            };
            if let Some(desk_icon) = slot.desktop_icon.as_deref() {
                draw_desktop_app_icon_cached(
                    &mut canvas,
                    Rect::new(ix, draw_iy, draw_sz, draw_sz),
                    Some(desk_icon),
                    &slot.tooltip,
                    &slot.tooltip,
                    raster_px,
                );
            } else {
                draw_squircle_icon_cached(
                    &mut canvas,
                    Rect::new(ix, draw_iy, draw_sz, draw_sz),
                    slot.icon,
                    raster_px,
                );
            }
        }
        if pressed_idx == Some(idx) {
            canvas.fill_continuous_rect(
                cx - size * 0.5,
                iy + press_shift,
                size,
                size,
                (size * 0.225).max(4.0),
                Color::from_rgba8(0, 0, 0, 58),
            );
        }

        if slot.running && dock_hidden_offset < 18.0 {
            let dot_y = DOCK_TOOLTIP_HEADROOM as f32 + layout.dock.size.h as f32 - 6.5 + dock_hidden_offset;
            if dot_y < h as f32 - 2.0 {
                if dock_light_fg {
                    canvas.fill_circle(cx, dot_y, 2.8, Color::from_rgba8(0, 0, 0, 52));
                    canvas.fill_circle(cx, dot_y, 2.1, Color::from_rgba8(255, 255, 255, 232));
                } else {
                    canvas.fill_circle(cx, dot_y, 2.1, Color::from_rgba8(32, 34, 42, 210));
                }
            }
        }
    }

    if dock_hidden_offset < 4.0 {
        if let Some((cx, hovered_iy, label)) = hovered_tooltip {
            let tw = fonts.measure_width(label, 12.5);
            let pill_w = (tw + 22.0).max(40.0);
            let pill_h = 26.0;
            let rad = pill_h * 0.5;
            let px = (cx - pill_w * 0.5).clamp(6.0, (w as f32 - pill_w - 6.0).max(6.0));
            let py = (hovered_iy - pill_h - 10.0).clamp(2.0, (h as f32 - pill_h - 8.0).max(2.0));
            let is_dark = matches!(theme.mode, ThemeMode::Dark);
            let bg = if is_dark {
                Color::from_rgba8(42, 43, 48, 232)
            } else {
                Color::from_rgba8(245, 247, 250, 235)
            };
            canvas.draw_outer_pill_shadow(px, py, pill_w, pill_h, rad, 5, 2.0, 0.14, true);
            canvas.fill_rounded_rect(px, py, pill_w, pill_h, rad, bg);
            canvas.stroke_rounded_rect(
                px,
                py,
                pill_w,
                pill_h,
                rad,
                0.75,
                Color::from_rgba8(0, 0, 0, if is_dark { 50 } else { 18 }),
            );
            canvas.stroke_rounded_rect(
                px + 0.5,
                py + 0.5,
                pill_w - 1.0,
                pill_h - 1.0,
                rad - 0.5,
                0.75,
                Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.18 } else { 0.65 }),
            );
            let ax = cx.clamp(px + rad, px + pill_w - rad);
            canvas.fill_triangle(
                (ax - 6.0, py + pill_h - 0.5),
                (ax + 6.0, py + pill_h - 0.5),
                (ax, py + pill_h + 5.5),
                bg,
            );
            canvas.draw_text(fonts, label, px + 11.0, py + 17.5, 12.5, palette.text_primary);
        }
    }

    MemoryRenderBuffer::from_slice(pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None)
}

/// Rasterizes only the lightweight Dock overlay chrome (divider, running dots, pressed tint,
/// and hover tooltip) so icons can be composited cleanly from GPU-cached textures.
#[allow(clippy::too_many_arguments)]
pub fn render_dock_overlay_buffer_into(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    slots: &[DockSlot],
    mag_ramp: f32,
    mag_focus_x: f32,
    hovered_idx: Option<usize>,
    pressed_idx: Option<usize>,
    bounce_lifts: &[f32],
    dock_hidden_offset: f32,
    dock_light_fg: bool,
    pixels: &mut Vec<u8>,
) -> MemoryRenderBuffer {
    draw_dock_slots_pass(
        layout,
        theme,
        fonts,
        slots,
        mag_ramp,
        mag_focus_x,
        hovered_idx,
        pressed_idx,
        bounce_lifts,
        dock_hidden_offset,
        dock_light_fg,
        false,
        pixels,
    )
}

/// Interactive hitboxes inside Control Center (overlay-local coordinates).
#[derive(Debug, Clone)]
pub struct ControlCenterRegions {
    pub wifi_toggle: Rect,
    pub wifi_detail: Rect,
    pub bt_toggle: Rect,
    pub bt_detail: Rect,
    pub dark_mode: Rect,
    pub dnd: Rect,
    pub camera: Rect,
    pub mic: Rect,
    pub brightness_slider: Rect,
    pub volume_slider: Rect,
    pub media_prev: Rect,
    pub media_toggle: Rect,
    pub media_next: Rect,
    pub screenshot: Rect,
    pub settings: Rect,
    pub lock: Rect,
    pub power: Rect,
    pub sub_back: Rect,
    pub sub_primary_toggle: Rect,
    pub sub_open_settings: Rect,
}

impl ControlCenterRegions {
    pub fn compute(layout: &ShellLayout) -> Self {
        let w = layout.control_center.size.w as f32;
        let pad = 10.0;
        let gap = 10.0;
        let tile_w = (w - pad * 2.0 - gap) * 0.5;
        let tile_h = 56.0;

        let wifi_rect = Rect::new(pad, pad, tile_w, tile_h);
        let bt_rect = Rect::new(pad + tile_w + gap, pad, tile_w, tile_h);
        let split_x = 46.0;

        let dark_mode = Rect::new(pad, pad + tile_h + gap, tile_w, tile_h);
        let dnd = Rect::new(pad + tile_w + gap, pad + tile_h + gap, tile_w, tile_h);

        let camera = Rect::new(pad, pad + (tile_h + gap) * 2.0, tile_w, tile_h);
        let mic = Rect::new(pad + tile_w + gap, pad + (tile_h + gap) * 2.0, tile_w, tile_h);

        // Reference vertical order: 2x3 quick toggles -> Media card -> Display & Sound sliders
        let media_y = pad + (tile_h + gap) * 3.0;
        let btn_cy = media_y + 16.0;
        let media_prev = Rect::new(w - pad - 106.0, btn_cy, 28.0, 28.0);
        let media_toggle = Rect::new(w - pad - 72.0, btn_cy, 28.0, 28.0);
        let media_next = Rect::new(w - pad - 38.0, btn_cy, 28.0, 28.0);

        let slider_y = media_y + 70.0;
        let inner_w = w - pad * 2.0;
        let brightness_slider = Rect::new(pad + 12.0, slider_y + 22.0, inner_w - 24.0, 22.0);
        let volume_slider = Rect::new(pad + 12.0, slider_y + 78.0, inner_w - 24.0, 22.0);

        // Zero-sized footer rects (utility actions live in TopBar user menu per reference)
        let screenshot = Rect::new(-100.0, -100.0, 0.0, 0.0);
        let settings = Rect::new(-100.0, -100.0, 0.0, 0.0);
        let lock = Rect::new(-100.0, -100.0, 0.0, 0.0);
        let power = Rect::new(-100.0, -100.0, 0.0, 0.0);

        let sub_back = Rect::new(12.0, 12.0, 64.0, 28.0);
        let sub_primary_toggle = Rect::new(w - 78.0, 57.0, 62.0, 26.0);
        let sub_open_settings = Rect::new(14.0, 290.0, w - 28.0, 34.0);

        Self {
            wifi_toggle: Rect::new(wifi_rect.x, wifi_rect.y, split_x, tile_h),
            wifi_detail: Rect::new(wifi_rect.x + split_x, wifi_rect.y, (tile_w - split_x).max(20.0), tile_h),
            bt_toggle: Rect::new(bt_rect.x, bt_rect.y, split_x, tile_h),
            bt_detail: Rect::new(bt_rect.x + split_x, bt_rect.y, (tile_w - split_x).max(20.0), tile_h),
            dark_mode,
            dnd,
            camera,
            mic,
            brightness_slider,
            volume_slider,
            media_prev,
            media_toggle,
            media_next,
            screenshot,
            settings,
            lock,
            power,
            sub_back,
            sub_primary_toggle,
            sub_open_settings,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cc_tile(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    rect: Rect,
    icon: IconKind,
    title: &str,
    subtitle: &str,
    active: bool,
    has_chevron: bool,
    hovered: bool,
) {
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let tile_bg = if is_dark {
        Color::from_rgba8(255, 255, 255, if hovered { 34 } else { 22 })
    } else {
        Color::from_rgba8(255, 255, 255, if hovered { 148 } else { 108 })
    };
    canvas.fill_continuous_rect(rect.x, rect.y + 1.0, rect.w, rect.h, 12.0, Color::from_rgba8(0, 0, 0, if is_dark { 45 } else { 18 }));
    canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h, 12.0, tile_bg);
    let edge_col = Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 14 });
    let rim_col = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.14 } else { 0.52 });
    canvas.stroke_continuous_rect(rect.x, rect.y, rect.w, rect.h, 12.0, 0.75, edge_col);
    canvas.stroke_continuous_rect(rect.x + 0.5, rect.y + 0.5, rect.w - 1.0, rect.h - 1.0, 11.5, 0.75, rim_col);

    let badge_cx = rect.x + 24.0;
    let badge_cy = rect.y + rect.h * 0.5;
    let badge_bg = if active {
        palette.accent
    } else if is_dark {
        Color::from_rgba8(255, 255, 255, 36)
    } else {
        Color::from_rgba8(0, 0, 0, 22)
    };
    canvas.fill_circle(badge_cx, badge_cy, 14.0, badge_bg);
    canvas.stroke_circle(
        badge_cx,
        badge_cy,
        13.7,
        0.75,
        Color::from_rgb_hex(0xFFFFFF).with_alpha(if active { 0.30 } else if is_dark { 0.14 } else { 0.35 }),
    );

    let icon_fg = if active || is_dark {
        Color::from_rgb_hex(0xFFFFFF)
    } else {
        palette.text_primary
    };
    draw_glyph_icon(canvas, badge_cx, badge_cy, 15.0, icon, icon_fg);
    canvas.draw_text_bold(fonts, title, rect.x + 44.0, rect.y + 24.0, 12.0, palette.text_primary);
    canvas.draw_text(fonts, subtitle, rect.x + 44.0, rect.y + 41.0, 10.5, palette.text_secondary);

    if has_chevron && hovered {
        draw_glyph_icon(
            canvas,
            rect.x + rect.w - 13.0,
            badge_cy,
            11.0,
            IconKind::ChevronRight,
            palette.text_secondary,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_level_slider(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    rect: Rect,
    label: &str,
    icon: IconKind,
    value: f32,
    dragging: bool,
) {
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let v = value.clamp(0.0, 1.0);

    // Enclosing translucent card around slider label + 22px pill track
    let card_bg = if is_dark {
        Color::from_rgba8(255, 255, 255, 22)
    } else {
        Color::from_rgba8(255, 255, 255, 108)
    };
    canvas.fill_continuous_rect(rect.x - 12.0, rect.y - 22.0, rect.w + 24.0, 50.0, 14.0, card_bg);
    canvas.stroke_continuous_rect(
        rect.x - 12.0,
        rect.y - 22.0,
        rect.w + 24.0,
        50.0,
        14.0,
        0.75,
        Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 14 }),
    );
    canvas.stroke_continuous_rect(
        rect.x - 11.5,
        rect.y - 21.5,
        rect.w + 23.0,
        49.0,
        13.5,
        0.75,
        Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.14 } else { 0.52 }),
    );

    canvas.draw_text_bold(fonts, label, rect.x, rect.y - 7.0, 11.5, palette.text_primary);

    let r = rect.h * 0.5;
    let track_bg = Color::from_rgba8(0, 0, 0, if is_dark { 82 } else { 26 });
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, r, track_bg);

    let fill_w = (rect.w * v).max(rect.h);
    let fill_col = Color::from_rgb_hex(0xFFFFFF);
    canvas.fill_rounded_rect(rect.x, rect.y, fill_w, rect.h, r, fill_col);
    canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, r, 0.75, Color::from_rgba8(0, 0, 0, if is_dark { 64 } else { 24 }));

    let knob_w = (rect.h * 1.45).clamp(24.0, 34.0);
    let knob_h = (rect.h - 2.0).max(14.0);
    let knob_x = (rect.x + fill_w - knob_w + 1.0).clamp(rect.x + 1.0, rect.x + rect.w - knob_w - 1.0);
    let thumb_r = Rect::new(knob_x, rect.y + (rect.h - knob_h) * 0.5, knob_w, knob_h);
    draw_glass_pill_lens(canvas, thumb_r, if dragging { 1.0 } else { 0.0 }, is_dark);

    draw_glyph_icon(canvas, rect.x + r, rect.y + r, 13.0, icon, Color::from_rgb_hex(0x323238));
}

/// Adaptive App Launcher grid metrics matching reference resolution thresholds.
#[derive(Debug, Clone, Copy)]
pub struct LauncherGridMetrics {
    pub cols: usize,
    #[allow(dead_code)]
    pub rows: usize,
    pub per_page: usize,
    pub cell_w: f32,
    pub cell_h: f32,
    pub gap: f32,
    pub icon_sz: f32,
    pub start_x: f32,
    pub start_y: f32,
    pub search_rect: Rect,
    pub dots_y: f32,
    pub dot_size: f32,
    pub dot_step: f32,
}

impl LauncherGridMetrics {
    pub fn compute(w: f32, h: f32) -> Self {
        let cols: usize = if w < 720.0 {
            4
        } else if w < 1100.0 {
            5
        } else if w < 1500.0 {
            6
        } else {
            7
        };
        let rows: usize = if h < 420.0 {
            2
        } else if h < 620.0 {
            3
        } else {
            4
        };

        let search_w = (w * 0.22).min(h * 0.42).clamp(240.0, 380.0_f32.min((w - 48.0).max(240.0)));
        let search_px = (h * 0.017).clamp(12.0, 22.0);
        let search_h = (search_px * 2.3).round().max(38.0);
        let search_rect = Rect::new((w - search_w) * 0.5, 42.0, search_w, search_h);

        let dot_size = (h * 0.0115).clamp(9.0, 14.0);
        let dot_step = (dot_size * 1.4).round() + dot_size;
        let dots_y = (h - 24.0).max(search_rect.y + search_h + 60.0);

        let gw = (w * 0.86).max(240.0);
        let start_y = search_rect.y + search_h + (h * 0.035).clamp(16.0, 36.0);
        let gh = (dots_y - start_y - 22.0).max(120.0);

        let gap = 14.0;
        let cell_w = ((gw - (cols.saturating_sub(1) as f32) * gap) / cols as f32).max(74.0);
        let cell_h = ((gh - (rows.saturating_sub(1) as f32) * gap) / rows as f32).max(74.0);
        let grid_w = cols as f32 * cell_w + (cols.saturating_sub(1) as f32) * gap;
        let start_x = ((w - grid_w) * 0.5).max(16.0);

        let icon_sz = (cell_w * 0.48)
            .min((cell_h - 24.0) / 1.4)
            .clamp(38.0, 96.0);

        Self {
            cols,
            rows,
            per_page: cols * rows,
            cell_w,
            cell_h,
            gap,
            icon_sz,
            start_x,
            start_y,
            search_rect,
            dots_y,
            dot_size,
            dot_step,
        }
    }
}

/// Renders floating dropdown / context menu popup (`PopupMenu`).
pub fn render_popup_menu_buffer(
    menu: &PopupMenu,
    ui: &UiInteraction,
    theme: &RageTheme,
    fonts: &mut FontCache,
    pointer_x: f32,
    pointer_y: f32,
) -> MemoryRenderBuffer {
    let w = menu.rect.w.round().max(1.0) as i32;
    let h = menu.rect.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let hover_wash = if is_dark {
        Color::from_rgba8(255, 255, 255, 31)
    } else {
        Color::from_rgba8(0, 0, 0, 16)
    };
    let sep_color = if is_dark {
        Color::from_rgba8(255, 255, 255, 26)
    } else {
        Color::from_rgba8(0, 0, 0, 22)
    };

    let lx = pointer_x - menu.rect.x;
    let ly = pointer_y - menu.rect.y;
    let has_icons = menu.items.iter().any(|i| i.icon.is_some());
    let mut y = 6.0;
    for (idx, item) in menu.items.iter().enumerate() {
        let row_h = crate::shell::popup_item_height(item);
        if item.is_separator {
            canvas.fill_rounded_rect(12.0, (y + row_h * 0.5).floor(), w as f32 - 24.0, 1.0, 0.5, sep_color);
            y += row_h;
            continue;
        }
        let row_r = Rect::new(6.0, y, w as f32 - 12.0, row_h);
        if let Some(on) = item.toggle_state {
            let hov = !item.disabled && row_r.contains(lx, ly);
            if hov {
                canvas.fill_continuous_rect(row_r.x, row_r.y, row_r.w, row_r.h, 14.0, hover_wash);
            }
            let lbl = fonts.elide_text(&item.label, (row_r.w - 64.0).max(40.0), 13.5, true);
            canvas.draw_text_bold(fonts, &lbl, row_r.x + 11.0, row_r.y + row_r.h * 0.5 + 4.5, 13.5, palette.text_primary);

            let tw_track = 36.0_f32;
            let th_track = 20.0_f32;
            let tr_x = row_r.x + row_r.w - 10.0 - tw_track;
            let tr_y = row_r.y + (row_r.h - th_track) * 0.5;
            draw_animated_switch(
                &mut canvas,
                ui,
                &format!("popup:{}:{idx}", menu.tag),
                Rect::new(tr_x, tr_y, tw_track, th_track),
                on,
                is_dark,
                palette.accent,
                false,
            );
            y += row_h;
            continue;
        }
        let text_off = if has_icons { 30.0 } else { 11.0 };
        let max_lbl_w = (row_r.w - text_off - 10.0).max(40.0);
        if item.is_header {
            let lbl = fonts.elide_text(&item.label, (row_r.w - 20.0).max(40.0), 12.0, true);
            canvas.draw_text_bold(fonts, &lbl, row_r.x + 11.0, row_r.y + 17.5, 12.0, palette.text_secondary);
            y += row_h;
            continue;
        }
        let hov = !item.disabled && row_r.contains(lx, ly);
        if hov {
            canvas.fill_continuous_rect(row_r.x, row_r.y, row_r.w, row_r.h, 14.0, hover_wash);
        }
        let fg = if item.disabled {
            palette.text_secondary.with_alpha(0.45)
        } else if item.destructive {
            palette.destructive
        } else {
            palette.text_primary
        };
        if let Some(ic) = item.icon {
            draw_glyph_icon(&mut canvas, row_r.x + 16.0, row_r.y + row_r.h * 0.5, 13.5, ic, fg);
        }
        let lbl = fonts.elide_text(&item.label, max_lbl_w, 13.5, false);
        canvas.draw_text(fonts, &lbl, row_r.x + text_off, row_r.y + row_r.h * 0.5 + 4.5, 13.5, fg);
        y += row_h;
    }

    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None)
}

/// Interactive hitboxes inside the centered floating Polkit authentication dialog (`dialog-local coords`).
#[derive(Debug, Clone, Copy)]
pub struct PolkitDialogRegions {
    pub password_box: Rect,
    pub cancel_btn: Rect,
    pub auth_btn: Rect,
}

impl PolkitDialogRegions {
    pub fn compute(w: f32, h: f32) -> Self {
        let btn_h = 32.0;
        let pad = 20.0;
        let by = h - pad - btn_h;
        let auth_w = 122.0;
        let cancel_w = 92.0;
        let auth_btn = Rect::new(w - pad - auth_w, by, auth_w, btn_h);
        let cancel_btn = Rect::new(auth_btn.x - 10.0 - cancel_w, by, cancel_w, btn_h);
        let password_box = Rect::new(pad, h - pad - btn_h - 54.0, (w - pad * 2.0).max(120.0), 36.0);
        Self {
            password_box,
            cancel_btn,
            auth_btn,
        }
    }
}

/// Interactive hitboxes inside a floating notification toast (desktop logical coords).
/// Default width of floating desktop notification banners.
pub const TOAST_WIDTH: f32 = 340.0;

/// Formats notification age concisely (`"now"`, `"Xm ago"`, or fallback clock).
pub fn format_relative_notif_time(created_at: Instant, now: Instant, fallback_clock: &str) -> String {
    let secs = now.saturating_duration_since(created_at).as_secs();
    if secs < 45 {
        "now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else {
        fallback_clock.to_string()
    }
}

/// Word-wraps notification body text into at most `max_lines` lines, eliding overflow on the last line.
pub fn wrap_notification_body(
    fonts: &mut FontCache,
    text: &str,
    max_w: f32,
    size: f32,
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let clean_w = max_w.max(40.0);
    let mut lines: Vec<String> = Vec::new();
    let paragraphs: Vec<&str> = text.split('\n').collect();
    for (p_idx, para) in paragraphs.iter().enumerate() {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        let mut cur = String::new();
        let mut words = p.split_whitespace().peekable();
        while let Some(word) = words.next() {
            let cand = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if fonts.measure_width(&cand, size) <= clean_w {
                cur = cand;
            } else if cur.is_empty() {
                // Single long word without spaces
                if lines.len() + 1 == max_lines {
                    let rem = if words.peek().is_some() {
                        format!("{word} ...")
                    } else {
                        word.to_string()
                    };
                    lines.push(fonts.elide_text(&rem, clean_w, size, false));
                    return lines;
                }
                lines.push(fonts.elide_text(word, clean_w, size, false));
            } else {
                if lines.len() + 1 == max_lines {
                    let rest = format!(
                        "{cur} {word}{}",
                        if words.peek().is_some() { " ..." } else { "" }
                    );
                    lines.push(fonts.elide_text(&rest, clean_w, size, false));
                    return lines;
                }
                lines.push(cur);
                cur = word.to_string();
                if fonts.measure_width(&cur, size) > clean_w && lines.len() + 1 == max_lines {
                    lines.push(fonts.elide_text(&cur, clean_w, size, false));
                    return lines;
                }
            }
        }
        if !cur.is_empty() {
            let has_more_paras = p_idx + 1 < paragraphs.len()
                && paragraphs[p_idx + 1..].iter().any(|s| !s.trim().is_empty());
            if lines.len() + 1 == max_lines && has_more_paras {
                let tail = format!("{cur} ...");
                lines.push(fonts.elide_text(&tail, clean_w, size, false));
                return lines;
            }
            lines.push(fonts.elide_text(&cur, clean_w, size, false));
            if lines.len() >= max_lines {
                return lines;
            }
        }
    }
    lines
}

/// Computes wrapped `body_lines` and dynamic card height for either a floating toast or history card.
#[allow(clippy::too_many_arguments)]
pub fn compute_notification_body_and_height(
    fonts: &mut FontCache,
    card_w: f32,
    body: &str,
    action_count: usize,
    has_progress: bool,
    has_thumb: bool,
    max_body_lines: usize,
    _has_timer_bar: bool,
) -> (Vec<String>, f32) {
    let body_x_off = 60.0;
    let right_pad = if has_thumb { 64.0 } else { 14.0 };
    let body_w = (card_w - body_x_off - right_pad).max(60.0);
    let body_lines = wrap_notification_body(fonts, body, body_w, 12.0, max_body_lines);
    let line_count = body_lines.len().max(1);
    // Compact 2-tier card: row 1 bold title (y=23) + row 2 wrapped body (y=40.5 -> line_h 15.5)
    let mut h = 30.0 + line_count as f32 * 15.5 + 12.0;
    if has_thumb {
        h = h.max(74.0);
    }
    if has_progress {
        h += 16.0;
    }
    if action_count > 0 {
        h += 34.0;
    }
    (body_lines, h.clamp(62.0, 148.0).round())
}

/// Interactive hitboxes inside a notification card (toast or Notification Center item).
#[derive(Debug, Clone)]
pub struct ToastHitRegions {
    pub card: Rect,
    pub close_btn: Rect,
    pub thumb_rect: Option<Rect>,
    pub progress_rect: Option<Rect>,
    pub action_btns: Vec<Rect>,
}

impl ToastHitRegions {
    pub fn compute(
        rect: Rect,
        body_line_count: usize,
        action_count: usize,
        has_progress: bool,
        has_thumb: bool,
        _has_timer_bar: bool,
    ) -> Self {
        let close_btn = Rect::new(rect.x + rect.w - 26.0, rect.y + 8.0, 18.0, 18.0);
        let thumb_rect = has_thumb.then(|| Rect::new(rect.x + rect.w - 54.0, rect.y + 24.0, 42.0, 42.0));
        let lines_bottom = rect.y + 30.0 + body_line_count.max(1) as f32 * 15.5;

        let count = action_count.min(3);
        let mut action_btns = Vec::with_capacity(count);
        if count > 0 {
            let btn_y = rect.y + rect.h - 10.0 - 26.0;
            let gap = 6.0;
            let total_w = (rect.w - 24.0).max(60.0);
            let btn_w = ((total_w - gap * (count.saturating_sub(1) as f32)) / count as f32).max(40.0);
            let mut bx = rect.x + 12.0;
            for _ in 0..count {
                action_btns.push(Rect::new(bx, btn_y, btn_w, 26.0));
                bx += btn_w + gap;
            }
        }

        let progress_rect = has_progress.then(|| {
            let py = if let Some(first_btn) = action_btns.first() {
                (first_btn.y - 12.0).max(lines_bottom + 4.0)
            } else {
                (rect.y + rect.h - 16.0).max(lines_bottom + 4.0)
            };
            Rect::new(rect.x + 12.0, py, (rect.w - 60.0).max(60.0), 6.0)
        });

        Self {
            card: rect,
            close_btn,
            thumb_rect,
            progress_rect,
            action_btns,
        }
    }
}

/// Normalized application key used for grouping notifications in Notification Center.
pub fn notification_app_key(desktop_entry: &str, app_name: &str) -> String {
    let k = rage_theme::normalize_notif_app_key(desktop_entry);
    if !k.is_empty() {
        return k;
    }
    let a = rage_theme::normalize_notif_app_key(app_name);
    if !a.is_empty() {
        return a;
    }
    "system".into()
}

/// Display entry inside Notification Center after grouping consecutive/related app items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NcDisplayEntry {
    Single(usize),
    CollapsedStack {
        app_key: String,
        app_name: String,
        indices: Vec<usize>,
    },
    GroupHeader {
        app_key: String,
        app_name: String,
        count: usize,
    },
}

/// Groups Notification Center items by normalized application key while preserving recency order.
pub fn build_nc_display_entries(
    history: &[NotificationHistoryItem],
    expanded_groups: &HashSet<String>,
) -> Vec<NcDisplayEntry> {
    let mut order: Vec<(String, String, Vec<usize>)> = Vec::new();
    for (idx, item) in history.iter().enumerate() {
        let key = notification_app_key(&item.desktop_entry, &item.app_name);
        if let Some(pos) = order.iter().position(|(k, _, _)| k == &key) {
            order[pos].2.push(idx);
        } else {
            let disp = if item.app_name.trim().is_empty() {
                "Notifications".to_string()
            } else {
                item.app_name.clone()
            };
            order.push((key, disp, vec![idx]));
        }
    }
    let mut out = Vec::new();
    for (key, disp, indices) in order {
        if indices.len() <= 1 {
            out.push(NcDisplayEntry::Single(indices[0]));
        } else if expanded_groups.contains(&key) {
            out.push(NcDisplayEntry::GroupHeader {
                app_key: key,
                app_name: disp,
                count: indices.len(),
            });
            for idx in indices {
                out.push(NcDisplayEntry::Single(idx));
            }
        } else {
            out.push(NcDisplayEntry::CollapsedStack {
                app_key: key,
                app_name: disp,
                indices,
            });
        }
    }
    out
}

/// Interactive entry inside Notification Center after scroll & stack layout.
#[derive(Debug, Clone)]
pub enum NcRegionEntry {
    Single {
        hist_idx: usize,
        card: Rect,
        close_btn: Rect,
        action_btns: Vec<Rect>,
    },
    CollapsedStack {
        app_key: String,
        indices: Vec<usize>,
        card: Rect,
        close_btn: Rect,
    },
    GroupHeader {
        app_key: String,
        app_name: String,
        count: usize,
        row: Rect,
        collapse_btn: Rect,
        clear_btn: Rect,
    },
}

/// Interactive hitboxes inside Notification Center (overlay-local coords).
#[derive(Debug, Clone)]
pub struct NotificationCenterRegions {
    pub dnd_btn: Rect,
    pub calendar_btn: Rect,
    pub clock_btn: Rect,
    pub clear_btn: Rect,
    pub dnd_banner_btn: Option<Rect>,
    pub list_rect: Rect,
    pub content_h: f32,
    pub max_scroll: f32,
    pub scroll_y: f32,
    pub entries: Vec<NcRegionEntry>,
}

impl NotificationCenterRegions {
    pub fn compute(
        layout: &ShellLayout,
        dnd_enabled: bool,
        history: &[NotificationHistoryItem],
        expanded_groups: &HashSet<String>,
        requested_scroll_y: f32,
    ) -> Self {
        let nc_rect = layout.notification_center_rect_for(dnd_enabled, history, expanded_groups);
        let wf = nc_rect.size.w as f32;
        let hf = nc_rect.size.h as f32;

        let dnd_btn = Rect::new(wf - 216.0, 12.0, 44.0, 24.0);
        let calendar_btn = Rect::new(wf - 168.0, 12.0, 60.0, 24.0);
        let clock_btn = Rect::new(wf - 104.0, 12.0, 46.0, 24.0);
        let clear_btn = Rect::new(wf - 54.0, 12.0, 42.0, 24.0);
        let dnd_banner_btn = dnd_enabled.then(|| Rect::new(12.0, 49.0, (wf - 24.0).max(120.0), 26.0));

        let list_y = if dnd_enabled { 84.0 } else { 52.0 };
        let list_h = (hf - list_y - 10.0).max(60.0);
        let list_rect = Rect::new(8.0, list_y, (wf - 16.0).max(180.0), list_h);

        let grouped = build_nc_display_entries(history, expanded_groups);
        let mut content_h = 0.0_f32;
        for (i, ent) in grouped.iter().enumerate() {
            if i > 0 {
                content_h += 8.0;
            }
            content_h += match ent {
                NcDisplayEntry::Single(idx) => history[*idx].card_h.max(62.0),
                NcDisplayEntry::CollapsedStack { indices, .. } => history[indices[0]].card_h.max(62.0) + 10.0,
                NcDisplayEntry::GroupHeader { .. } => 26.0,
            };
        }

        let max_scroll = (content_h - list_rect.h).max(0.0);
        let scroll_y = requested_scroll_y.clamp(0.0, max_scroll);
        let card_w = (wf - 28.0).max(180.0);

        let mut entries = Vec::with_capacity(grouped.len());
        let mut cy = list_rect.y - scroll_y;
        for (i, ent) in grouped.into_iter().enumerate() {
            if i > 0 {
                cy += 8.0;
            }
            match ent {
                NcDisplayEntry::Single(hist_idx) => {
                    let ch = history[hist_idx].card_h.max(62.0);
                    let card = Rect::new(12.0, cy, card_w, ch);
                    let item = &history[hist_idx];
                    let toast_reg = ToastHitRegions::compute(
                        card,
                        item.body_lines.len(),
                        item.actions.len(),
                        item.progress.is_some(),
                        item.thumbnail.is_some(),
                        false,
                    );
                    entries.push(NcRegionEntry::Single {
                        hist_idx,
                        card,
                        close_btn: toast_reg.close_btn,
                        action_btns: toast_reg.action_btns,
                    });
                    cy += ch;
                }
                NcDisplayEntry::CollapsedStack { app_key, indices, .. } => {
                    let ch = history[indices[0]].card_h.max(62.0);
                    let card = Rect::new(12.0, cy, card_w, ch);
                    let close_btn = Rect::new(card.x + card.w - 26.0, card.y + 8.0, 18.0, 18.0);
                    entries.push(NcRegionEntry::CollapsedStack {
                        app_key,
                        indices,
                        card,
                        close_btn,
                    });
                    cy += ch + 10.0;
                }
                NcDisplayEntry::GroupHeader { app_key, app_name, count } => {
                    let row = Rect::new(12.0, cy, card_w, 26.0);
                    let collapse_btn = Rect::new(row.x + row.w - 114.0, row.y + 2.0, 62.0, 22.0);
                    let clear_btn = Rect::new(row.x + row.w - 48.0, row.y + 2.0, 44.0, 22.0);
                    entries.push(NcRegionEntry::GroupHeader {
                        app_key,
                        app_name,
                        count,
                        row,
                        collapse_btn,
                        clear_btn,
                    });
                    cy += 26.0;
                }
            }
        }

        Self {
            dnd_btn,
            calendar_btn,
            clock_btn,
            clear_btn,
            dnd_banner_btn,
            list_rect,
            content_h,
            max_scroll,
            scroll_y,
            entries,
        }
    }
}

/// Interactive HUD toolbar geometry for the native fullscreen screenshot overlay.
#[derive(Debug, Clone, Copy)]
pub struct ScreenshotToolbarRegions {
    pub bar: Rect,
    pub close_pill: Rect,
    pub mode_track: Rect,
    pub fullscreen_btn: Rect,
    pub window_btn: Rect,
    pub region_btn: Rect,
    pub options_btn: Rect,
    pub capture_btn: Rect,
    pub cancel_btn: Rect,
}

impl ScreenshotToolbarRegions {
    pub fn compute(screen_w: f32, screen_h: f32) -> Self {
        let bar_h = 44.0_f32;
        let close_d = 44.0_f32;
        let pill_gap = 10.0_f32;
        let max_total = (screen_w - 24.0).max(320.0);
        let bar_w = 346.0_f32.min((max_total - close_d - pill_gap).max(264.0));
        let total_w = bar_w + pill_gap + close_d;
        let bx = ((screen_w - total_w) * 0.5).max(12.0);
        let by = (screen_h - 92.0).max(56.0);

        let pad = 5.0_f32;
        let btn_h = bar_h - pad * 2.0;
        let div = 11.0_f32;
        let avail = (bar_w - pad * 2.0 - div * 2.0).max(180.0);
        let raw_sum = 136.0_f32 + 94.0 + 84.0;
        let s = avail / raw_sum;
        let track_w = (136.0 * s).round();
        let opt_w = (94.0 * s).round();

        let y0 = by + pad;
        let mut x = bx + pad;
        let mode_track = Rect::new(x, y0, track_w, btn_h);
        let m_pad = 3.0_f32;
        let m_gap = 2.0_f32;
        let mw = ((track_w - m_pad * 2.0 - m_gap * 2.0) / 3.0).max(24.0);
        let fullscreen_btn = Rect::new(x + m_pad, y0, mw, btn_h);
        let window_btn = Rect::new(x + m_pad + mw + m_gap, y0, mw, btn_h);
        let region_btn = Rect::new(
            x + m_pad + (mw + m_gap) * 2.0,
            y0,
            (x + track_w - m_pad - (x + m_pad + (mw + m_gap) * 2.0)).max(24.0),
            btn_h,
        );
        x += track_w + div;
        let options_btn = Rect::new(x, y0, opt_w, btn_h);
        x += opt_w + div;
        let capture_btn = Rect::new(x, y0, (bx + bar_w - pad - x).max(52.0), btn_h);
        let close_pill = Rect::new(bx + bar_w + pill_gap, by, close_d, close_d);

        Self {
            bar: Rect::new(bx, by, bar_w, bar_h),
            close_pill,
            mode_track,
            fullscreen_btn,
            window_btn,
            region_btn,
            options_btn,
            capture_btn,
            cancel_btn: close_pill,
        }
    }
}

/// Interactive action triggered by a row in the screenshot Options popover menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotOptionAction {
    SaveTarget(ScreenshotSaveTarget),
    Timer(u8),
    ToggleFloatingThumbnail,
    ToggleRememberSelection,
    ToggleShowPointer,
}

#[derive(Debug, Clone)]
pub struct ScreenshotOptionEntry {
    pub row_rect: Rect,
    pub label: &'static str,
    pub checked: bool,
    pub is_header: bool,
    pub is_separator: bool,
    pub action: Option<ScreenshotOptionAction>,
}

/// Computed layout and rows for the floating Liquid Glass screenshot Options menu.
#[derive(Debug, Clone)]
pub struct ScreenshotOptionsMenu {
    pub rect: Rect,
    pub entries: Vec<ScreenshotOptionEntry>,
}

impl ScreenshotOptionsMenu {
    pub fn compute(screen_w: f32, tb: &ScreenshotToolbarRegions, sel: &ScreenshotSelectState) -> Self {
        enum Spec {
            Header(&'static str),
            Sep,
            Item(&'static str, bool, ScreenshotOptionAction),
        }

        let specs = [
            Spec::Header("Save to"),
            Spec::Item(
                "Screenshots & Clipboard",
                sel.save_target == ScreenshotSaveTarget::FileAndClipboard,
                ScreenshotOptionAction::SaveTarget(ScreenshotSaveTarget::FileAndClipboard),
            ),
            Spec::Item(
                "Screenshots Folder",
                sel.save_target == ScreenshotSaveTarget::FileOnly,
                ScreenshotOptionAction::SaveTarget(ScreenshotSaveTarget::FileOnly),
            ),
            Spec::Item(
                "Clipboard",
                sel.save_target == ScreenshotSaveTarget::ClipboardOnly,
                ScreenshotOptionAction::SaveTarget(ScreenshotSaveTarget::ClipboardOnly),
            ),
            Spec::Sep,
            Spec::Header("Timer"),
            Spec::Item("None", sel.delay_secs == 0, ScreenshotOptionAction::Timer(0)),
            Spec::Item(
                "3 Seconds",
                sel.delay_secs == 3,
                ScreenshotOptionAction::Timer(3),
            ),
            Spec::Item(
                "5 Seconds",
                sel.delay_secs == 5,
                ScreenshotOptionAction::Timer(5),
            ),
            Spec::Item(
                "10 Seconds",
                sel.delay_secs == 10,
                ScreenshotOptionAction::Timer(10),
            ),
            Spec::Sep,
            Spec::Header("Options"),
            Spec::Item(
                "Show Floating Thumbnail",
                sel.show_floating_thumbnail,
                ScreenshotOptionAction::ToggleFloatingThumbnail,
            ),
            Spec::Item(
                "Remember Last Selection",
                sel.remember_selection,
                ScreenshotOptionAction::ToggleRememberSelection,
            ),
            Spec::Item(
                "Show Mouse Pointer",
                sel.include_pointer,
                ScreenshotOptionAction::ToggleShowPointer,
            ),
        ];

        let w = 248.0_f32.min((screen_w - 24.0).max(196.0));
        let pad = 6.0_f32;
        let mut content_h = pad * 2.0;
        for sp in &specs {
            content_h += match sp {
                Spec::Header(_) => 22.0,
                Spec::Sep => 9.0,
                Spec::Item(..) => 28.0,
            };
        }
        let x = (tb.options_btn.x + tb.options_btn.w * 0.5 - w * 0.5)
            .clamp(12.0, (screen_w - w - 12.0).max(12.0));
        let y = (tb.bar.y - 10.0 - content_h).max(12.0);

        let mut entries = Vec::with_capacity(specs.len());
        let mut cy = y + pad;
        for sp in specs {
            let h = match sp {
                Spec::Header(_) => 22.0,
                Spec::Sep => 9.0,
                Spec::Item(..) => 28.0,
            };
            let row_rect = Rect::new(x + pad, cy, w - pad * 2.0, h);
            match sp {
                Spec::Header(label) => entries.push(ScreenshotOptionEntry {
                    row_rect,
                    label,
                    checked: false,
                    is_header: true,
                    is_separator: false,
                    action: None,
                }),
                Spec::Sep => entries.push(ScreenshotOptionEntry {
                    row_rect,
                    label: "",
                    checked: false,
                    is_header: false,
                    is_separator: true,
                    action: None,
                }),
                Spec::Item(label, checked, action) => entries.push(ScreenshotOptionEntry {
                    row_rect,
                    label,
                    checked,
                    is_header: false,
                    is_separator: false,
                    action: Some(action),
                }),
            }
            cy += h;
        }
        Self {
            rect: Rect::new(x, y, w, content_h),
            entries,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<(usize, ScreenshotOptionAction)> {
        if !self.rect.contains(px, py) {
            return None;
        }
        self.entries.iter().enumerate().find_map(|(i, e)| {
            e.action
                .filter(|_| e.row_rect.contains(px, py))
                .map(|act| (i, act))
        })
    }
}

/// Returns the 8 resize handle hitboxes around a locked Region rectangle.
pub fn region_handle_rects(r: Rect) -> [(RegionHandle, Rect); 8] {
    let hs = 14.0_f32;
    let half = hs * 0.5;
    let mx = r.x + r.w * 0.5;
    let my = r.y + r.h * 0.5;
    let rx = r.x + r.w;
    let by = r.y + r.h;
    [
        (RegionHandle::TopLeft, Rect::new(r.x - half, r.y - half, hs, hs)),
        (RegionHandle::Top, Rect::new(mx - half, r.y - half, hs, hs)),
        (RegionHandle::TopRight, Rect::new(rx - half, r.y - half, hs, hs)),
        (RegionHandle::Left, Rect::new(r.x - half, my - half, hs, hs)),
        (RegionHandle::Right, Rect::new(rx - half, my - half, hs, hs)),
        (RegionHandle::BottomLeft, Rect::new(r.x - half, by - half, hs, hs)),
        (RegionHandle::Bottom, Rect::new(mx - half, by - half, hs, hs)),
        (RegionHandle::BottomRight, Rect::new(rx - half, by - half, hs, hs)),
    ]
}

/// Hit-tests the 8 resize handles first, then the region interior for move.
pub fn hit_test_region_handle(r: Rect, px: f32, py: f32) -> Option<RegionHandle> {
    for (kind, hr) in region_handle_rects(r) {
        if hr.contains(px, py) {
            return Some(kind);
        }
    }
    if r.contains(px, py) {
        Some(RegionHandle::Move)
    } else {
        None
    }
}

/// Quick confirm pill placed right next to the locked Region dimensions badge.
pub fn region_capture_pill_rect(r: Rect, wf: f32, hf: f32) -> Rect {
    let w = 86.0_f32;
    let h = 24.0_f32;
    let px = (r.x + r.w - w).clamp(10.0, (wf - w - 10.0).max(10.0));
    let py = if r.y >= h + 10.0 {
        r.y - h - 6.0
    } else if r.y + r.h + h + 10.0 <= hf {
        r.y + r.h + 8.0
    } else {
        (r.y + 8.0).min(hf - h - 10.0)
    };
    Rect::new(px, py, w, h)
}

/// Interactive hit regions inside the bottom-right Quick Screenshot Preview Card.
#[derive(Debug, Clone, Copy)]
pub struct ScreenshotPreviewRegions {
    pub thumb: Rect,
    pub close_btn: Rect,
    pub copy_btn: Rect,
    pub edit_btn: Rect,
    pub folder_btn: Rect,
    pub delete_btn: Rect,
}

impl ScreenshotPreviewRegions {
    pub fn compute(card: Rect) -> Self {
        let pad = 12.0_f32;
        let thumb_h = (card.h - 62.0).max(80.0);
        let thumb = Rect::new(card.x + pad, card.y + pad, card.w - pad * 2.0, thumb_h);
        let close_btn = Rect::new(card.x + card.w - 32.0, card.y + 16.0, 22.0, 22.0);
        let btn_y = thumb.y + thumb.h + 10.0;
        let btn_h = 28.0_f32;
        let gap = 6.0_f32;
        let bw = ((card.w - pad * 2.0 - gap * 3.0) / 4.0).max(40.0);
        let mut bx = card.x + pad;
        let copy_btn = Rect::new(bx, btn_y, bw, btn_h);
        bx += bw + gap;
        let edit_btn = Rect::new(bx, btn_y, bw, btn_h);
        bx += bw + gap;
        let folder_btn = Rect::new(bx, btn_y, bw, btn_h);
        bx += bw + gap;
        let delete_btn = Rect::new(bx, btn_y, (card.x + card.w - pad - bx).max(40.0), btn_h);
        Self {
            thumb,
            close_btn,
            copy_btn,
            edit_btn,
            folder_btn,
            delete_btn,
        }
    }
}

/// Rasterizes active overlay foreground (`ControlCenter`, `NotificationCenter`, `Launcher`,
/// `PolkitAuth`, `LockScreen`, or `ScreenshotSelect`).
#[allow(clippy::too_many_arguments)]
pub fn render_overlay_buffer(
    overlay: ActiveOverlay,
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    model: &ShellModel,
    subpanel: ControlCenterSubpanel,
    launcher_items: &[LauncherGridItem],
    launcher_page: usize,
    launcher_folder_open: Option<usize>,
    auth_model: &mut AuthModel,
    polkit_prompt: Option<&PolkitPromptState>,
    _screenshot_select: Option<&ScreenshotSelectState>,
    notif_history: &[NotificationHistoryItem],
    nc_expanded_groups: &HashSet<String>,
    nc_scroll_y: f32,
    ui: &UiInteraction,
    now: Instant,
) -> Option<(Rect, MemoryRenderBuffer)> {
    match overlay {
        ActiveOverlay::None => None,
        ActiveOverlay::ControlCenter => {
            let w = layout.control_center.size.w.max(1);
            let h = layout.control_center.size.h.max(1);
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let mut canvas = Canvas::new(w, h, &mut pixels);
            let palette = theme.palette();
            let reg = ControlCenterRegions::compute(layout);
            let lx = ui.pointer_x - layout.control_center.loc.x as f32;
            let ly = ui.pointer_y - layout.control_center.loc.y as f32;

            if subpanel != ControlCenterSubpanel::Main {
                let is_dark = matches!(theme.mode, ThemeMode::Dark);
                let title = match subpanel {
                    ControlCenterSubpanel::Wifi => "Wi-Fi",
                    ControlCenterSubpanel::Bluetooth => "Bluetooth",
                    ControlCenterSubpanel::Sound => "Sound",
                    ControlCenterSubpanel::Main => "",
                };
                let br = reg.sub_back.h * 0.5;
                let back_hov = reg.sub_back.contains(lx, ly);
                let back_bg = if is_dark {
                    Color::from_rgba8(255, 255, 255, if back_hov { 46 } else { 26 })
                } else {
                    Color::from_rgba8(255, 255, 255, if back_hov { 196 } else { 142 })
                };
                canvas.fill_rounded_rect(reg.sub_back.x, reg.sub_back.y, reg.sub_back.w, reg.sub_back.h, br, back_bg);
                canvas.stroke_rounded_rect(
                    reg.sub_back.x,
                    reg.sub_back.y,
                    reg.sub_back.w,
                    reg.sub_back.h,
                    br,
                    0.75,
                    Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 16 }),
                );
                canvas.stroke_rounded_rect(
                    reg.sub_back.x + 0.5,
                    reg.sub_back.y + 0.5,
                    reg.sub_back.w - 1.0,
                    reg.sub_back.h - 1.0,
                    br - 0.5,
                    0.75,
                    Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.18 } else { 0.62 }),
                );
                let back_fg = palette.text_primary;
                draw_glyph_icon(&mut canvas, reg.sub_back.x + 15.0, reg.sub_back.y + 14.0, 12.0, IconKind::ArrowLeft, back_fg);
                canvas.draw_text_bold(fonts, "Back", reg.sub_back.x + 24.0, reg.sub_back.y + 18.5, 12.0, back_fg);
                canvas.draw_text_bold(fonts, title, 140.0, 31.0, 14.5, palette.text_primary);

                let card_y = 50.0;
                let card_bg = if is_dark {
                    Color::from_rgba8(255, 255, 255, 22)
                } else {
                    Color::from_rgba8(255, 255, 255, 112)
                };
                canvas.fill_continuous_rect(12.0, card_y, w as f32 - 24.0, 224.0, 12.0, card_bg);
                canvas.stroke_continuous_rect(
                    12.0,
                    card_y,
                    w as f32 - 24.0,
                    224.0,
                    12.0,
                    0.75,
                    Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 14 }),
                );
                canvas.stroke_continuous_rect(
                    12.5,
                    card_y + 0.5,
                    w as f32 - 25.0,
                    223.0,
                    11.5,
                    0.75,
                    Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.14 } else { 0.52 }),
                );
                let (toggle_lbl, enabled, hint) = match subpanel {
                    ControlCenterSubpanel::Wifi => (
                        "Wi-Fi Radio",
                        model.wifi_enabled,
                        if model.wifi_enabled { "Connected via NetworkManager" } else { "Wireless hardware off" },
                    ),
                    ControlCenterSubpanel::Bluetooth => (
                        "Bluetooth Adapter",
                        model.bluetooth_enabled,
                        if model.bluetooth_enabled { "Discoverable / BlueZ ready" } else { "Adapter powered off" },
                    ),
                    _ => (
                        "Audio Output",
                        model.volume > 0.01,
                        "Default Sink (Control volume slider)",
                    ),
                };
                canvas.draw_text_bold(fonts, toggle_lbl, 24.0, card_y + 26.0, 13.0, palette.text_primary);
                canvas.draw_text(fonts, hint, 24.0, card_y + 48.0, 11.5, palette.text_secondary);

                let tr = reg.sub_primary_toggle;
                draw_animated_switch(
                    &mut canvas,
                    ui,
                    &format!("cc_sub:{subpanel:?}"),
                    tr,
                    enabled,
                    is_dark,
                    palette.accent,
                    false,
                );

                let sr = reg.sub_open_settings.h * 0.5;
                let s_hov = reg.sub_open_settings.contains(lx, ly);
                let s_bg = if is_dark {
                    Color::from_rgba8(255, 255, 255, if s_hov { 46 } else { 24 })
                } else {
                    Color::from_rgba8(255, 255, 255, if s_hov { 190 } else { 132 })
                };
                canvas.fill_rounded_rect(
                    reg.sub_open_settings.x,
                    reg.sub_open_settings.y,
                    reg.sub_open_settings.w,
                    reg.sub_open_settings.h,
                    sr,
                    s_bg,
                );
                canvas.stroke_rounded_rect(
                    reg.sub_open_settings.x,
                    reg.sub_open_settings.y,
                    reg.sub_open_settings.w,
                    reg.sub_open_settings.h,
                    sr,
                    0.75,
                    Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 16 }),
                );
                canvas.stroke_rounded_rect(
                    reg.sub_open_settings.x + 0.5,
                    reg.sub_open_settings.y + 0.5,
                    reg.sub_open_settings.w - 1.0,
                    reg.sub_open_settings.h - 1.0,
                    sr - 0.5,
                    0.75,
                    Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.16 } else { 0.58 }),
                );
                let s_lbl = format!("Open {title} Settings...");
                let sw = fonts.measure_width(&s_lbl, 12.5);
                canvas.draw_text(
                    fonts,
                    &s_lbl,
                    reg.sub_open_settings.x + (reg.sub_open_settings.w - sw) * 0.5,
                    reg.sub_open_settings.y + 21.5,
                    12.5,
                    palette.text_primary,
                );
            } else {
                let wifi_rect = Rect::new(
                    reg.wifi_toggle.x,
                    reg.wifi_toggle.y,
                    reg.wifi_toggle.w + reg.wifi_detail.w,
                    reg.wifi_toggle.h,
                );
                draw_cc_tile(
                    &mut canvas,
                    fonts,
                    theme,
                    wifi_rect,
                    IconKind::Wifi,
                    "Wi-Fi",
                    if model.wifi_enabled { "Connected" } else { "Off" },
                    model.wifi_enabled,
                    true,
                    wifi_rect.contains(lx, ly),
                );
                let bt_rect = Rect::new(
                    reg.bt_toggle.x,
                    reg.bt_toggle.y,
                    reg.bt_toggle.w + reg.bt_detail.w,
                    reg.bt_toggle.h,
                );
                draw_cc_tile(
                    &mut canvas,
                    fonts,
                    theme,
                    bt_rect,
                    IconKind::Bluetooth,
                    "Bluetooth",
                    if model.bluetooth_enabled { "Active" } else { "Off" },
                    model.bluetooth_enabled,
                    true,
                    bt_rect.contains(lx, ly),
                );
                let is_dark = matches!(theme.mode, ThemeMode::Dark);
                draw_cc_tile(
                    &mut canvas,
                    fonts,
                    theme,
                    reg.dark_mode,
                    IconKind::DarkMode,
                    "Dark Mode",
                    if is_dark { "On" } else { "Light" },
                    is_dark,
                    false,
                    reg.dark_mode.contains(lx, ly),
                );
                draw_cc_tile(
                    &mut canvas,
                    fonts,
                    theme,
                    reg.dnd,
                    IconKind::DoNotDisturb,
                    "Do Not Disturb",
                    if model.dnd_enabled { "Silent" } else { "Off" },
                    model.dnd_enabled,
                    false,
                    reg.dnd.contains(lx, ly),
                );
                draw_cc_tile(
                    &mut canvas,
                    fonts,
                    theme,
                    reg.camera,
                    IconKind::Camera,
                    "Camera",
                    if model.camera_enabled { "Ready" } else { "Muted" },
                    model.camera_enabled,
                    false,
                    reg.camera.contains(lx, ly),
                );
                draw_cc_tile(
                    &mut canvas,
                    fonts,
                    theme,
                    reg.mic,
                    IconKind::Mic,
                    "Microphone",
                    if model.mic_enabled { "Ready" } else { "Muted" },
                    model.mic_enabled,
                    false,
                    reg.mic.contains(lx, ly),
                );

                // Media tile (60px height, 36x36 album art, Prev / Play-Pause / Next circular buttons)
                let media_y = reg.media_toggle.y - 16.0;
                let media_bg = if is_dark {
                    Color::from_rgba8(255, 255, 255, 22)
                } else {
                    Color::from_rgba8(255, 255, 255, 112)
                };
                canvas.fill_continuous_rect(10.0, media_y, w as f32 - 20.0, 60.0, 12.0, media_bg);
                canvas.stroke_continuous_rect(
                    10.0,
                    media_y,
                    w as f32 - 20.0,
                    60.0,
                    12.0,
                    0.75,
                    Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 14 }),
                );
                canvas.stroke_continuous_rect(
                    10.5,
                    media_y + 0.5,
                    w as f32 - 21.0,
                    59.0,
                    11.5,
                    0.75,
                    Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.14 } else { 0.52 }),
                );
                canvas.fill_continuous_gradient(
                    22.0,
                    media_y + 12.0,
                    36.0,
                    36.0,
                    8.0,
                    palette.accent,
                    Color::from_rgb_hex(0x8266FF),
                );
                draw_glyph_icon(&mut canvas, 40.0, media_y + 30.0, 18.0, IconKind::Volume, Color::from_rgb_hex(0xFFFFFF));
                let media_t = fonts.elide_text(&model.media_title, 155.0, 12.0, true);
                canvas.draw_text_bold(fonts, &media_t, 66.0, media_y + 26.0, 12.0, palette.text_primary);
                canvas.draw_text(
                    fonts,
                    if model.media_playing { "Playing" } else { "Paused" },
                    66.0,
                    media_y + 42.0,
                    10.5,
                    palette.text_secondary,
                );

                for (r, ic, is_play) in [
                    (reg.media_prev, IconKind::ArrowLeft, false),
                    (reg.media_toggle, IconKind::Player, true),
                    (reg.media_next, IconKind::ArrowRight, false),
                ] {
                    let hov = r.contains(lx, ly);
                    let active_play = is_play && model.media_playing;
                    let btn_bg = if active_play {
                        palette.accent
                    } else if is_dark {
                        Color::from_rgba8(255, 255, 255, if hov { 48 } else { 28 })
                    } else {
                        Color::from_rgba8(255, 255, 255, if hov { 208 } else { 148 })
                    };
                    canvas.fill_circle(r.x + 14.0, r.y + 14.0, 14.0, btn_bg);
                    canvas.stroke_circle(
                        r.x + 14.0,
                        r.y + 14.0,
                        13.7,
                        0.75,
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(if active_play { 0.30 } else if is_dark { 0.16 } else { 0.56 }),
                    );
                    let fg = if active_play {
                        Color::from_rgb_hex(0xFFFFFF)
                    } else {
                        palette.text_primary
                    };
                    draw_glyph_icon(&mut canvas, r.x + 14.0, r.y + 14.0, 14.0, ic, fg);
                }

                // Sliders (Display + Sound) with glass lens thumb when dragging
                draw_level_slider(
                    &mut canvas,
                    fonts,
                    theme,
                    reg.brightness_slider,
                    "Display",
                    IconKind::Brightness,
                    model.brightness,
                    ui.active_slider_id.as_deref() == Some("cc_brightness"),
                );
                draw_level_slider(
                    &mut canvas,
                    fonts,
                    theme,
                    reg.volume_slider,
                    "Sound",
                    IconKind::volume_for_level(model.volume),
                    model.volume,
                    ui.active_slider_id.as_deref() == Some("cc_volume"),
                );
            }

            let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
            Some((
                Rect::new(
                    layout.control_center.loc.x as f32,
                    layout.control_center.loc.y as f32,
                    w as f32,
                    h as f32,
                ),
                buf,
            ))
        }
        ActiveOverlay::Launcher => {
            let w = layout.launcher.size.w.max(1);
            let h = layout.launcher.size.h.max(1);
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let mut canvas = Canvas::new(w, h, &mut pixels);
            let m = LauncherGridMetrics::compute(w as f32, h as f32);
            let white = Color::from_rgb_hex(0xFFFFFF);

            // Search Pill (circular capsule with inner depth gradient, clear badge, and specular rim)
            let sr = m.search_rect;
            let s_rad = sr.h * 0.5;
            let fill_a = if model.launcher_query.is_empty() { 0.22 } else { 0.30 };
            canvas.draw_outer_pill_shadow(sr.x, sr.y, sr.w, sr.h, s_rad, 5, 1.5, 0.14, true);
            canvas.fill_rounded_rect(sr.x, sr.y, sr.w, sr.h, s_rad, white.with_alpha(fill_a));
            canvas.fill_rounded_gradient(
                sr.x,
                sr.y,
                sr.w,
                sr.h,
                s_rad,
                Color::from_rgba8(0, 0, 0, 22),
                white.with_alpha(0.10),
            );
            canvas.stroke_rounded_rect(sr.x, sr.y, sr.w, sr.h, s_rad, 0.75, Color::from_rgba8(0, 0, 0, 44));
            canvas.stroke_rounded_rect(
                sr.x + 0.5,
                sr.y + 0.5,
                sr.w - 1.0,
                sr.h - 1.0,
                s_rad - 0.5,
                0.85,
                white.with_alpha(0.50),
            );
            let cy = sr.y + sr.h * 0.5;
            draw_glyph_icon(&mut canvas, sr.x + 21.5, cy, 15.0, IconKind::Search, white.with_alpha(0.75));
            let text_x = sr.x + 37.0;
            let right_pad = if model.launcher_query.is_empty() { 14.0 } else { 32.0 };
            let max_text_w = (sr.w - (text_x - sr.x) - right_pad).max(16.0);
            let (disp, dcol) = if model.launcher_query.is_empty() {
                ("Search".to_string(), white.with_alpha(0.66))
            } else {
                (fonts.elide_text(&model.launcher_query, max_text_w, 13.5, false), white)
            };
            canvas.draw_text(fonts, &disp, text_x, cy + 13.5 * 0.36, 13.5, dcol);
            let caret_x = if model.launcher_query.is_empty() {
                text_x
            } else {
                (text_x + 1.0 + fonts.measure_width(&disp, 13.5)).min(sr.x + sr.w - right_pad)
            };
            if rage_ui::caret_blink_visible(now, ui.caret_epoch) {
                canvas.fill_rounded_rect(
                    caret_x,
                    sr.y + (sr.h - 17.0) * 0.5,
                    1.5,
                    17.0,
                    0.5,
                    theme.palette().accent,
                );
            }
            if !model.launcher_query.is_empty() {
                draw_glyph_icon(
                    &mut canvas,
                    sr.x + sr.w - 20.0,
                    cy,
                    14.0,
                    IconKind::Clear,
                    white.with_alpha(0.55),
                );
            }

            if let Some(folder_idx) = launcher_folder_open {
                if let Some(LauncherGridItem::Folder { title, entries }) = launcher_items.get(folder_idx) {
                    canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, 0.0, Color::from_rgba8(0, 0, 0, 76));
                    let fcols = m.cols.clamp(2, 4);
                    let frows = entries.len().div_ceil(fcols).max(1);
                    let fw = (fcols as f32 * 112.0 + 48.0).min(w as f32 - 48.0);
                    let fh = (frows as f32 * 104.0 + 92.0).min(h as f32 - 120.0);
                    let fx = (w as f32 - fw) * 0.5;
                    let fy = (h as f32 - fh) * 0.5;
                    let tw = fonts.measure_width_bold(title, 18.0);
                    canvas.draw_text_bold(fonts, title, fx + (fw - tw) * 0.5, fy + 38.0, 18.0, white);
                    for (idx, app) in entries.iter().enumerate() {
                        let r = idx / fcols;
                        let c = idx % fcols;
                        let cell_x = fx + 24.0 + c as f32 * 112.0;
                        let cell_y = fy + 64.0 + r as f32 * 104.0;
                        draw_launcher_app_cell(&mut canvas, fonts, cell_x, cell_y, 108.0, 98.0, m.icon_sz.min(56.0), app, ui);
                    }
                    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
                    return Some((Rect::new(0.0, 0.0, w as f32, h as f32), buf));
                }
            }

            let total_pages = launcher_items.len().div_ceil(m.per_page).max(1);
            let cur_page = launcher_page.min(total_pages - 1);
            let start = cur_page * m.per_page;

            if launcher_items.is_empty() {
                let msg = "No matching applications";
                let mw = fonts.measure_width(msg, 15.0);
                canvas.draw_text(fonts, msg, (w as f32 - mw) * 0.5, h as f32 * 0.45, 15.0, white.with_alpha(0.65));
            } else {
                for (i, item) in launcher_items.iter().skip(start).take(m.per_page).enumerate() {
                    let r = i / m.cols;
                    let c = i % m.cols;
                    let tx = m.start_x + c as f32 * (m.cell_w + m.gap);
                    let ty = m.start_y + r as f32 * (m.cell_h + m.gap);
                    match item {
                        LauncherGridItem::App(entry) => {
                            draw_launcher_app_cell(&mut canvas, fonts, tx, ty, m.cell_w, m.cell_h, m.icon_sz, entry, ui);
                        }
                        LauncherGridItem::Folder { title, entries } => {
                            let hovered = ui.pointer_x >= tx
                                && ui.pointer_x <= tx + m.cell_w
                                && ui.pointer_y >= ty
                                && ui.pointer_y <= ty + m.cell_h;
                            let isz = if hovered { m.icon_sz * 1.07 } else { m.icon_sz };
                            let ix = tx + (m.cell_w - isz) * 0.5;
                            let iy = ty + 8.0;
                            canvas.fill_continuous_rect(ix, iy, isz, isz, isz * 0.22, white.with_alpha(if hovered { 0.30 } else { 0.22 }));
                            canvas.stroke_continuous_rect(ix, iy, isz, isz, isz * 0.22, 1.0, white.with_alpha(0.32));
                            let pad = isz * 0.14;
                            let mgap = (isz * 0.04).max(1.5);
                            let mini = ((isz - pad * 2.0 - mgap * 2.0) / 3.0).max(8.0);
                            for (mi, sub) in entries.iter().take(9).enumerate() {
                                let mr = mi / 3;
                                let mc = mi % 3;
                                let mx = ix + pad + mc as f32 * (mini + mgap);
                                let my = iy + pad + mr as f32 * (mini + mgap);
                                draw_desktop_app_icon(
                                    &mut canvas,
                                    Rect::new(mx, my, mini, mini),
                                    sub.icon.as_deref(),
                                    &sub.id,
                                    &sub.name,
                                );
                            }
                            let lw = fonts.measure_width(title, 12.5);
                            canvas.draw_text(fonts, title, tx + (m.cell_w - lw) * 0.5, iy + isz + 18.0, 12.5, white);
                        }
                    }
                }
            }

            // Pagination dots
            if total_pages > 1 {
                let total_dots_w = total_pages as f32 * m.dot_size + (total_pages - 1) as f32 * (m.dot_step - m.dot_size);
                let dx0 = (w as f32 - total_dots_w) * 0.5;
                for p in 0..total_pages {
                    let cx = dx0 + p as f32 * m.dot_step + m.dot_size * 0.5;
                    let a = if p == cur_page { 1.0 } else { 0.45 };
                    canvas.fill_circle(cx, m.dots_y, m.dot_size * 0.5, white.with_alpha(a));
                }
            }

            let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
            Some((Rect::new(0.0, 0.0, w as f32, h as f32), buf))
        }
        ActiveOverlay::LockScreen => {
            let w = layout.fullscreen.size.w.max(1);
            let h = layout.fullscreen.size.h.max(1);
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let mut canvas = Canvas::new(w, h, &mut pixels);
            render_auth_screen(
                &mut canvas,
                fonts,
                auth_model,
                w as f32,
                h as f32,
                ui.pointer_x,
                ui.pointer_y,
                now,
            );
            let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
            Some((Rect::new(0.0, 0.0, w as f32, h as f32), buf))
        }
        ActiveOverlay::PolkitAuth => {
            let prompt = polkit_prompt?;
            let r = layout.polkit_dialog;
            let w = r.size.w.max(1);
            let h = r.size.h.max(1);
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let mut canvas = Canvas::new(w, h, &mut pixels);
            let palette = theme.palette();
            let is_dark = matches!(theme.mode, ThemeMode::Dark);
            let wf = w as f32;
            let hf = h as f32;
            let reg = PolkitDialogRegions::compute(wf, hf);
            let lx = ui.pointer_x - r.loc.x as f32;
            let ly = ui.pointer_y - r.loc.y as f32;

            // Lock badge + Title
            canvas.fill_continuous_rect(20.0, 20.0, 36.0, 36.0, 10.0, palette.accent);
            draw_glyph_icon(&mut canvas, 38.0, 38.0, 18.0, IconKind::Lock, Color::from_rgb_hex(0xFFFFFF));
            canvas.draw_text_bold(fonts, "Authentication Required", 68.0, 36.0, 14.5, palette.text_primary);
            let sub = fonts.elide_text(
                &format!("User: {}  •  {}", prompt.user, prompt.action_id),
                wf - 88.0,
                11.5,
                false,
            );
            canvas.draw_text(fonts, &sub, 68.0, 54.0, 11.5, palette.text_secondary);

            // Wrapped prompt message (up to 2 lines)
            let max_msg_w = wf - 40.0;
            let (line1, line2) = wrap_two_lines(fonts, &prompt.message, max_msg_w, 12.5);
            canvas.draw_text(fonts, &line1, 20.0, 82.0, 12.5, palette.text_primary);
            if !line2.is_empty() {
                canvas.draw_text(fonts, &line2, 20.0, 100.0, 12.5, palette.text_primary);
            }

            // Password field with optional error shake
            let shake_dx = prompt
                .shake_start
                .map(|s| {
                    let t = now.duration_since(s).as_secs_f32();
                    if t < 0.42 {
                        (t * 42.0).sin() * 7.0 * (1.0 - t / 0.42)
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);
            let pb = Rect::new(
                reg.password_box.x + shake_dx,
                reg.password_box.y,
                reg.password_box.w,
                reg.password_box.h,
            );
            let field_bg = if is_dark {
                Color::from_rgba8(110, 110, 110, 89)
            } else {
                Color::from_rgba8(244, 244, 246, 238)
            };
            let rim_col = if prompt.error.is_some() {
                palette.destructive
            } else {
                palette.accent
            };
            let pb_r = pb.h * 0.5;
            canvas.fill_rounded_rect(pb.x, pb.y, pb.w, pb.h, pb_r, field_bg);
            canvas.fill_rounded_gradient(
                pb.x,
                pb.y,
                pb.w,
                pb.h,
                pb_r,
                Color::from_rgba8(0, 0, 0, if is_dark { 18 } else { 8 }),
                Color::from_rgba8(255, 255, 255, if is_dark { 12 } else { 28 }),
            );
            canvas.stroke_rounded_rect(pb.x, pb.y, pb.w, pb.h, pb_r, 1.3, rim_col);
            if prompt.password.is_empty() {
                canvas.draw_text(
                    fonts,
                    "Enter administrator password...",
                    pb.x + 14.0,
                    pb.y + pb.h * 0.5 + 12.5 * 0.36,
                    12.5,
                    palette.placeholder_text,
                );
            } else {
                let dots_count = prompt.password.chars().count().min(32);
                let dot_col = palette.text_primary;
                let mut dx = pb.x + 15.0;
                for _ in 0..dots_count {
                    if dx > pb.x + pb.w - 14.0 {
                        break;
                    }
                    canvas.fill_circle(dx, pb.y + pb.h * 0.5, 3.2, dot_col);
                    dx += 10.0;
                }
            }

            if let Some(err) = &prompt.error {
                let err_txt = fonts.elide_text(err, wf - 40.0, 11.5, false);
                canvas.draw_text(fonts, &err_txt, 20.0, reg.password_box.y - 6.0, 11.5, palette.destructive);
            }

            // Cancel & Authenticate glass capsules
            let cancel_hov = reg.cancel_btn.contains(lx, ly);
            let cancel_bg = if is_dark {
                Color::from_rgba8(135, 135, 140, if cancel_hov { 110 } else { 89 })
            } else if cancel_hov {
                Color::from_rgba8(242, 242, 246, 196)
            } else {
                Color::from_rgba8(252, 252, 252, 168)
            };
            let cancel_r = reg.cancel_btn.h * 0.5;
            canvas.fill_rounded_rect(reg.cancel_btn.x, reg.cancel_btn.y, reg.cancel_btn.w, reg.cancel_btn.h, cancel_r, cancel_bg);
            canvas.stroke_rounded_rect(
                reg.cancel_btn.x,
                reg.cancel_btn.y,
                reg.cancel_btn.w,
                reg.cancel_btn.h,
                cancel_r,
                0.75,
                Color::from_rgba8(0, 0, 0, if is_dark { 51 } else { 18 }),
            );
            canvas.stroke_rounded_rect(
                reg.cancel_btn.x + 0.5,
                reg.cancel_btn.y + 0.5,
                reg.cancel_btn.w - 1.0,
                reg.cancel_btn.h - 1.0,
                cancel_r - 0.5,
                0.75,
                Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.24 } else { 0.72 }),
            );
            let cw = fonts.measure_width("Cancel", 12.5);
            canvas.draw_text(
                fonts,
                "Cancel",
                reg.cancel_btn.x + (reg.cancel_btn.w - cw) * 0.5,
                reg.cancel_btn.y + 20.5,
                12.5,
                palette.text_primary,
            );

            let auth_hov = reg.auth_btn.contains(lx, ly);
            let auth_bg = if prompt.submitting {
                palette.accent.with_alpha(0.65)
            } else if auth_hov {
                palette.accent.with_alpha(0.92)
            } else {
                palette.accent
            };
            let auth_r = reg.auth_btn.h * 0.5;
            canvas.fill_rounded_rect(reg.auth_btn.x, reg.auth_btn.y, reg.auth_btn.w, reg.auth_btn.h, auth_r, auth_bg);
            canvas.stroke_rounded_rect(
                reg.auth_btn.x + 0.5,
                reg.auth_btn.y + 0.5,
                reg.auth_btn.w - 1.0,
                reg.auth_btn.h - 1.0,
                auth_r - 0.5,
                0.75,
                Color::from_rgb_hex(0xFFFFFF).with_alpha(0.32),
            );
            let auth_lbl = if prompt.submitting { "Verifying..." } else { "Authenticate" };
            let aw = fonts.measure_width_bold(auth_lbl, 12.5);
            canvas.draw_text_bold(
                fonts,
                auth_lbl,
                reg.auth_btn.x + (reg.auth_btn.w - aw) * 0.5,
                reg.auth_btn.y + 20.5,
                12.5,
                Color::from_rgb_hex(0xFFFFFF),
            );

            let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
            Some((Rect::new(r.loc.x as f32, r.loc.y as f32, wf, hf), buf))
        }
        ActiveOverlay::NotificationCenter => {
            let r = layout.notification_center_rect_for(model.dnd_enabled, notif_history, nc_expanded_groups);
            let w = r.size.w.max(1);
            let h = r.size.h.max(1);
            let wf = w as f32;
            let hf = h as f32;
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let mut canvas = Canvas::new(w, h, &mut pixels);
            let palette = theme.palette();
            let is_dark = matches!(theme.mode, ThemeMode::Dark);
            let title_ink = if is_dark {
                palette.text_primary
            } else {
                Color::from_rgb_hex(0x1D1E22)
            };
            let muted_ink = if is_dark {
                Color::from_rgb_hex(0xD0D5DE)
            } else {
                Color::from_rgb_hex(0x3E414A)
            };
            let reg = NotificationCenterRegions::compute(
                layout,
                model.dnd_enabled,
                notif_history,
                nc_expanded_groups,
                nc_scroll_y,
            );
            let lx = ui.pointer_x - r.loc.x as f32;
            let ly = ui.pointer_y - r.loc.y as f32;

            canvas.draw_text_bold(fonts, "Notifications", 14.0, 28.5, 14.0, title_ink);

            let draw_pill = |canvas: &mut Canvas, fonts: &mut FontCache, rect: Rect, label: &str, active: bool| {
                let hov = rect.contains(lx, ly);
                let bg = if active {
                    palette.accent
                } else if is_dark {
                    Color::from_rgba8(255, 255, 255, if hov { 48 } else { 28 })
                } else {
                    Color::from_rgba8(255, 255, 255, if hov { 200 } else { 156 })
                };
                let pr = rect.h * 0.5;
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, pr, bg);
                if active {
                    canvas.stroke_rounded_rect(
                        rect.x + 0.5,
                        rect.y + 0.5,
                        rect.w - 1.0,
                        rect.h - 1.0,
                        pr - 0.5,
                        0.75,
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(0.32),
                    );
                } else {
                    canvas.stroke_rounded_rect(
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        pr,
                        0.75,
                        Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 18 }),
                    );
                    canvas.stroke_rounded_rect(
                        rect.x + 0.5,
                        rect.y + 0.5,
                        rect.w - 1.0,
                        rect.h - 1.0,
                        pr - 0.5,
                        0.75,
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.16 } else { 0.68 }),
                    );
                }
                let fg = if active { Color::from_rgb_hex(0xFFFFFF) } else { title_ink };
                let tw = fonts.measure_width(label, 11.0);
                canvas.draw_text(fonts, label, rect.x + (rect.w - tw) * 0.5, rect.y + 15.5, 11.0, fg);
            };
            draw_pill(&mut canvas, fonts, reg.dnd_btn, "DND", model.dnd_enabled);
            draw_pill(&mut canvas, fonts, reg.calendar_btn, "Calendar", false);
            draw_pill(&mut canvas, fonts, reg.clock_btn, "Clock", false);
            draw_pill(&mut canvas, fonts, reg.clear_btn, "Clear", !notif_history.is_empty());

            let div_col = if is_dark {
                Color::from_rgba8(255, 255, 255, 26)
            } else {
                Color::from_rgba8(0, 0, 0, 22)
            };
            canvas.fill_rounded_rect(12.0, 43.0, (wf - 24.0).max(1.0), 1.0, 0.0, div_col);

            let card_bg = if is_dark {
                Color::from_rgba8(255, 255, 255, 26)
            } else {
                Color::from_rgba8(255, 255, 255, 156)
            };
            let card_edge = Color::from_rgba8(0, 0, 0, if is_dark { 48 } else { 18 });
            let card_rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.16 } else { 0.68 });

            if let Some(br) = reg.dnd_banner_btn {
                let bhov = br.contains(lx, ly);
                let bcol = if is_dark {
                    Color::from_rgba8(255, 255, 255, if bhov { 44 } else { 26 })
                } else {
                    Color::from_rgba8(255, 255, 255, if bhov { 200 } else { 156 })
                };
                canvas.fill_continuous_rect(br.x, br.y, br.w, br.h, 8.0, bcol);
                canvas.stroke_continuous_rect(br.x, br.y, br.w, br.h, 8.0, 0.75, card_edge);
                canvas.stroke_continuous_rect(br.x + 0.5, br.y + 0.5, br.w - 1.0, br.h - 1.0, 7.5, 0.75, card_rim);
                canvas.draw_text(
                    fonts,
                    "Do Not Disturb active — click to resume alerts",
                    br.x + 10.0,
                    br.y + 17.0,
                    11.0,
                    muted_ink,
                );
            }

            if notif_history.is_empty() {
                let body_mid_y = (44.0 + hf) * 0.5;
                draw_glyph_icon(
                    &mut canvas,
                    wf * 0.5,
                    body_mid_y - 12.0,
                    26.0,
                    IconKind::Notifications,
                    muted_ink,
                );
                let empty = "No Notifications";
                let ew = fonts.measure_width(empty, 13.0);
                canvas.draw_text(fonts, empty, (wf - ew) * 0.5, body_mid_y + 16.0, 13.0, muted_ink);
            } else {
                let clip = canvas.push_clip(
                    0.0,
                    reg.list_rect.y,
                    wf,
                    (reg.list_rect.h + 4.0).max(1.0),
                );
                for entry in &reg.entries {
                    match entry {
                        NcRegionEntry::GroupHeader {
                            app_name,
                            count,
                            row,
                            collapse_btn,
                            clear_btn,
                            ..
                        } => {
                            if row.y + row.h < reg.list_rect.y || row.y > reg.list_rect.y + reg.list_rect.h {
                                continue;
                            }
                            let hdr = format!("{app_name} ({count})");
                            canvas.draw_text_bold(fonts, &hdr, row.x + 4.0, row.y + 17.0, 11.5, title_ink);
                            draw_pill(&mut canvas, fonts, *collapse_btn, "Collapse", false);
                            draw_pill(&mut canvas, fonts, *clear_btn, "Clear", false);
                        }
                        NcRegionEntry::CollapsedStack {
                            indices,
                            card,
                            close_btn,
                            ..
                        } => {
                            if card.y + card.h + 10.0 < reg.list_rect.y
                                || card.y > reg.list_rect.y + reg.list_rect.h
                            {
                                continue;
                            }
                            // Stacked back cards hinting folded group depth
                            let stack_bg_2 = if is_dark {
                                Color::from_rgba8(255, 255, 255, 16)
                            } else {
                                Color::from_rgba8(255, 255, 255, 96)
                            };
                            let stack_bg_1 = if is_dark {
                                Color::from_rgba8(255, 255, 255, 20)
                            } else {
                                Color::from_rgba8(255, 255, 255, 124)
                            };
                            canvas.fill_continuous_rect(
                                card.x + 16.0,
                                card.y + card.h - 4.0,
                                (card.w - 32.0).max(40.0),
                                12.0,
                                8.0,
                                stack_bg_2,
                            );
                            canvas.fill_continuous_rect(
                                card.x + 8.0,
                                card.y + card.h - 6.0,
                                (card.w - 16.0).max(40.0),
                                11.0,
                                9.0,
                                stack_bg_1,
                            );
                            canvas.fill_continuous_rect(card.x, card.y, card.w, card.h, 12.0, card_bg);
                            canvas.stroke_continuous_rect(card.x, card.y, card.w, card.h, 12.0, 0.75, card_edge);
                            canvas.stroke_continuous_rect(
                                card.x + 0.5,
                                card.y + 0.5,
                                card.w - 1.0,
                                card.h - 1.0,
                                11.5,
                                0.75,
                                card_rim,
                            );
                            let item = &notif_history[indices[0]];
                            let hov_card = reg.list_rect.contains(lx, ly) && card.contains(lx, ly);
                            let rel_time = format_relative_notif_time(item.created_at, now, &item.time_label);
                            let stack_lbl = format!("+{} more", indices.len() - 1);
                            let card_reg = ToastHitRegions::compute(
                                *card,
                                item.body_lines.len(),
                                0,
                                false,
                                item.thumbnail.is_some(),
                                false,
                            );
                            draw_toast_card_contents(
                                &mut canvas,
                                fonts,
                                theme,
                                *card,
                                &card_reg,
                                &item.app_name,
                                &item.app_icon,
                                &item.desktop_entry,
                                &item.summary,
                                &item.body_lines,
                                &[],
                                item.urgency,
                                None,
                                item.thumbnail.as_deref(),
                                hov_card,
                                None,
                                hov_card && close_btn.contains(lx, ly),
                                Some(&rel_time),
                                Some(&stack_lbl),
                                false,
                                None,
                            );
                        }
                        NcRegionEntry::Single {
                            hist_idx,
                            card,
                            close_btn,
                            action_btns,
                        } => {
                            if card.y + card.h < reg.list_rect.y
                                || card.y > reg.list_rect.y + reg.list_rect.h
                            {
                                continue;
                            }
                            let item = &notif_history[*hist_idx];
                            canvas.fill_continuous_rect(card.x, card.y, card.w, card.h, 12.0, card_bg);
                            canvas.stroke_continuous_rect(card.x, card.y, card.w, card.h, 12.0, 0.75, card_edge);
                            canvas.stroke_continuous_rect(
                                card.x + 0.5,
                                card.y + 0.5,
                                card.w - 1.0,
                                card.h - 1.0,
                                11.5,
                                0.75,
                                card_rim,
                            );
                            let hov_card = reg.list_rect.contains(lx, ly) && card.contains(lx, ly);
                            let hov_act = if hov_card {
                                action_btns.iter().position(|ab| ab.contains(lx, ly))
                            } else {
                                None
                            };
                            let rel_time = format_relative_notif_time(item.created_at, now, &item.time_label);
                            let card_reg = ToastHitRegions::compute(
                                *card,
                                item.body_lines.len(),
                                item.actions.len(),
                                item.progress.is_some(),
                                item.thumbnail.is_some(),
                                false,
                            );
                            draw_toast_card_contents(
                                &mut canvas,
                                fonts,
                                theme,
                                *card,
                                &card_reg,
                                &item.app_name,
                                &item.app_icon,
                                &item.desktop_entry,
                                &item.summary,
                                &item.body_lines,
                                &item.actions,
                                item.urgency,
                                item.progress,
                                item.thumbnail.as_deref(),
                                hov_card,
                                hov_act,
                                hov_card && close_btn.contains(lx, ly),
                                Some(&rel_time),
                                None,
                                false,
                                None,
                            );
                        }
                    }
                }
                canvas.restore_clip(clip);

                if reg.max_scroll > 0.5 {
                    let ratio = reg.scroll_y / reg.max_scroll.max(1.0);
                    let vis = (reg.list_rect.h / reg.content_h.max(1.0)).clamp(0.14, 1.0);
                    let th = (reg.list_rect.h * vis).max(28.0);
                    let ty = reg.list_rect.y + (reg.list_rect.h - th) * ratio;
                    let thumb_col = if is_dark {
                        Color::from_rgba8(255, 255, 255, 110)
                    } else {
                        Color::from_rgba8(0, 0, 0, 88)
                    };
                    canvas.fill_rounded_rect(wf - 7.0, ty, 3.5, th, 1.75, thumb_col);
                }
            }

            let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
            Some((Rect::new(r.loc.x as f32, r.loc.y as f32, wf, hf), buf))
        }
        ActiveOverlay::ScreenshotSelect
        | ActiveOverlay::WindowSwitcher
        | ActiveOverlay::Overview
        | ActiveOverlay::ClipboardHistory
        | ActiveOverlay::NotResponding
        | ActiveOverlay::ConfirmDialog
        | ActiveOverlay::WifiPassword
        | ActiveOverlay::PowerSplash => None,
    }
}

/// Computes the hovered HUD toolbar button index (`0..=5`) for cheap cache invalidation.
pub fn screenshot_hud_hover_index(layout: &ShellLayout, px: f32, py: f32) -> Option<u8> {
    let wf = layout.fullscreen.size.w.max(1) as f32;
    let hf = layout.fullscreen.size.h.max(1) as f32;
    let tb = ScreenshotToolbarRegions::compute(wf, hf);
    let rects = [
        tb.fullscreen_btn,
        tb.window_btn,
        tb.region_btn,
        tb.options_btn,
        tb.capture_btn,
        tb.close_pill,
    ];
    rects.iter().position(|r| r.contains(px, py)).map(|i| i as u8)
}

fn draw_screenshot_mode_icon(
    canvas: &mut Canvas<'_>,
    cx: f32,
    cy: f32,
    mode: ScreenshotSelectMode,
    col: Color,
) {
    match mode {
        ScreenshotSelectMode::Fullscreen => {
            canvas.stroke_rounded_rect(cx - 8.0, cy - 6.0, 16.0, 11.0, 2.2, 1.4, col);
            canvas.draw_line(cx, cy + 5.0, cx, cy + 7.2, 1.4, col);
            canvas.draw_line(cx - 4.0, cy + 7.2, cx + 4.0, cy + 7.2, 1.4, col);
        }
        ScreenshotSelectMode::Window => {
            canvas.stroke_rounded_rect(cx - 8.0, cy - 6.0, 16.0, 12.0, 2.4, 1.4, col);
            canvas.draw_line(cx - 7.0, cy - 2.2, cx + 7.0, cy - 2.2, 1.1, col.with_alpha(0.75));
            canvas.fill_circle(cx - 4.8, cy - 4.0, 0.9, col);
            canvas.fill_circle(cx - 2.2, cy - 4.0, 0.9, col);
        }
        ScreenshotSelectMode::Region => {
            let (l, r, t, b) = (cx - 7.5, cx + 7.5, cy - 5.5, cy + 5.5);
            let arm = 3.5;
            for (x0, y0, x1, y1) in [
                (l, t, l + arm, t),
                (l, t, l, t + arm),
                (r - arm, t, r, t),
                (r, t, r, t + arm),
                (l, b, l + arm, b),
                (l, b - arm, l, b),
                (r - arm, b, r, b),
                (r, b - arm, r, b),
                (cx - 1.5, t, cx + 1.5, t),
                (cx - 1.5, b, cx + 1.5, b),
                (l, cy - 1.2, l, cy + 1.2),
                (r, cy - 1.2, r, cy + 1.2),
            ] {
                canvas.draw_line(x0, y0, x1, y1, 1.5, col);
            }
        }
    }
}

fn draw_chevron_down(canvas: &mut Canvas<'_>, cx: f32, cy: f32, col: Color) {
    canvas.draw_line(cx - 3.2, cy - 1.4, cx, cy + 1.8, 1.4, col);
    canvas.draw_line(cx, cy + 1.8, cx + 3.2, cy - 1.4, 1.4, col);
}

fn draw_close_x(canvas: &mut Canvas<'_>, cx: f32, cy: f32, r: f32, col: Color) {
    canvas.draw_line(cx - r, cy - r, cx + r, cy + r, 1.6, col);
    canvas.draw_line(cx + r, cy - r, cx - r, cy + r, 1.6, col);
}

/// Rasterizes the transparent foreground of the floating Liquid Glass screenshot HUD capsules + hint pill.
pub fn render_screenshot_hud_buffer(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    sel_state: &ScreenshotSelectState,
    ui: &UiInteraction,
) -> Option<(Rect, MemoryRenderBuffer)> {
    if sel_state.countdown_until.is_some() {
        return None;
    }
    let wf = layout.fullscreen.size.w.max(1) as f32;
    let hf = layout.fullscreen.size.h.max(1) as f32;
    let active_rect = match sel_state.mode {
        ScreenshotSelectMode::Fullscreen => None,
        ScreenshotSelectMode::Region => sel_state.active_region_rect(wf, hf),
        ScreenshotSelectMode::Window => sel_state.hovered_window_rect.map(|r| {
            let x0 = r.x.clamp(0.0, wf);
            let y0 = r.y.clamp(0.0, hf);
            let x1 = (r.x + r.w).clamp(x0, wf);
            let y1 = (r.y + r.h).clamp(y0, hf);
            Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
        }),
    };
    let tb = ScreenshotToolbarRegions::compute(wf, hf);
    let dragging_over_bar = (sel_state.drag_start.is_some() || sel_state.active_handle.is_some())
        && active_rect.is_some_and(|r| r.y + r.h > tb.bar.y - 10.0);
    if dragging_over_bar {
        return None;
    }

    let hov_idx = screenshot_hud_hover_index(layout, ui.pointer_x, ui.pointer_y);
    let show_hint = !sel_state.options_open
        && sel_state.drag_start.is_none()
        && sel_state.active_handle.is_none();
    let hint = if show_hint {
        Some(match hov_idx {
            Some(0) => "Capture Entire Screen",
            Some(1) => "Capture Selected Window",
            Some(2) => "Capture Selected Portion",
            Some(3) => "Options (Save To, Timer, Selection)",
            Some(5) => "Close (Esc)",
            _ => match (sel_state.mode, sel_state.locked_rect.is_some()) {
                (ScreenshotSelectMode::Fullscreen, _) => {
                    "Click anywhere or press Capture for full screen · Esc to cancel"
                }
                (ScreenshotSelectMode::Window, _) => {
                    "Click any window to capture cleanly · Esc to cancel"
                }
                (ScreenshotSelectMode::Region, false) => "Drag to select region · Esc to cancel",
                (ScreenshotSelectMode::Region, true) => {
                    "Drag handles to adjust · Arrows to nudge · Enter or Capture"
                }
            },
        })
    } else {
        None
    };

    let hint_box = hint.map(|h_str| {
        let hw = fonts.measure_width(h_str, 11.5);
        let hx = (tb.bar.x + tb.bar.w * 0.5 - (hw + 24.0) * 0.5)
            .clamp(12.0, (wf - hw - 36.0).max(12.0));
        let hy = (tb.bar.y - 34.0).max(12.0);
        (h_str, Rect::new(hx, hy, hw + 24.0, 24.0))
    });

    let mut x0 = tb.bar.x - 4.0;
    let mut x1 = tb.close_pill.x + tb.close_pill.w + 4.0;
    let mut y0 = tb.bar.y - 4.0;
    let y1 = (tb.bar.y + tb.bar.h + 4.0).min(hf);
    if let Some((_, hr)) = &hint_box {
        x0 = x0.min(hr.x - 4.0);
        x1 = x1.max(hr.x + hr.w + 4.0);
        y0 = y0.min(hr.y - 4.0);
    }
    x0 = x0.max(0.0).floor();
    y0 = y0.max(0.0).floor();
    let bw = (x1.min(wf) - x0).ceil().max(1.0) as i32;
    let bh = (y1 - y0).ceil().max(1.0) as i32;

    let mut pixels = vec![0u8; (bw * bh * 4) as usize];
    let mut canvas = Canvas::new(bw, bh, &mut pixels);
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let white = Color::from_rgb_hex(0xFFFFFF);
    let fg = if is_dark {
        Color::from_rgba8(245, 247, 252, 244)
    } else {
        Color::from_rgba8(22, 24, 32, 238)
    };
    let hover_wash = if is_dark {
        Color::from_rgba8(255, 255, 255, 34)
    } else {
        Color::from_rgba8(0, 0, 0, 18)
    };

    // Segmented mode capsule track & active pill thumb.
    let track_r = tb.mode_track.h * 0.5;
    canvas.fill_rounded_rect(
        tb.mode_track.x - x0,
        tb.mode_track.y - y0,
        tb.mode_track.w,
        tb.mode_track.h,
        track_r,
        if is_dark {
            Color::from_rgba8(255, 255, 255, 18)
        } else {
            Color::from_rgba8(0, 0, 0, 14)
        },
    );
    for (idx, (rect, mode)) in [
        (tb.fullscreen_btn, ScreenshotSelectMode::Fullscreen),
        (tb.window_btn, ScreenshotSelectMode::Window),
        (tb.region_btn, ScreenshotSelectMode::Region),
    ]
    .into_iter()
    .enumerate()
    {
        let active = sel_state.mode == mode;
        let hov = hov_idx == Some(idx as u8);
        let rx = rect.x - x0;
        let ry = rect.y - y0 + 3.0;
        let rh = rect.h - 6.0;
        let rr = rh * 0.5;
        if active {
            canvas.fill_rounded_rect(
                rx,
                ry,
                rect.w,
                rh,
                rr,
                if is_dark {
                    Color::from_rgba8(255, 255, 255, 58)
                } else {
                    Color::from_rgba8(255, 255, 255, 224)
                },
            );
            canvas.stroke_rounded_rect(
                rx + 0.5,
                ry + 0.5,
                rect.w - 1.0,
                rh - 1.0,
                rr - 0.5,
                0.75,
                white.with_alpha(if is_dark { 0.34 } else { 0.72 }),
            );
        } else if hov {
            canvas.fill_rounded_rect(rx, ry, rect.w, rh, rr, hover_wash);
        }
        let icon_col = if active { fg } else { fg.with_alpha(0.76) };
        draw_screenshot_mode_icon(
            &mut canvas,
            rx + rect.w * 0.5,
            ry + rh * 0.5,
            mode,
            icon_col,
        );
    }

    // Internal vertical hairline dividers.
    let div_col = fg.with_alpha(0.16);
    let div1_x = (tb.mode_track.x + tb.mode_track.w + tb.options_btn.x) * 0.5 - x0;
    let div2_x = (tb.options_btn.x + tb.options_btn.w + tb.capture_btn.x) * 0.5 - x0;
    canvas.draw_line(div1_x, tb.bar.y - y0 + 11.0, div1_x, tb.bar.y - y0 + tb.bar.h - 11.0, 1.0, div_col);
    canvas.draw_line(div2_x, tb.bar.y - y0 + 11.0, div2_x, tb.bar.y - y0 + tb.bar.h - 11.0, 1.0, div_col);

    // Options ▾ button.
    let opt_rx = tb.options_btn.x - x0;
    let opt_ry = tb.options_btn.y - y0;
    let opt_hov = sel_state.options_open || hov_idx == Some(3);
    if opt_hov {
        canvas.fill_rounded_rect(
            opt_rx,
            opt_ry,
            tb.options_btn.w,
            tb.options_btn.h,
            tb.options_btn.h * 0.5,
            if sel_state.options_open {
                if is_dark {
                    Color::from_rgba8(255, 255, 255, 52)
                } else {
                    Color::from_rgba8(0, 0, 0, 24)
                }
            } else {
                hover_wash
            },
        );
    }
    let opt_lbl = "Options";
    let olw = fonts.measure_width_bold(opt_lbl, 12.0);
    let ox = opt_rx + (tb.options_btn.w - (olw + 13.0)) * 0.5;
    canvas.draw_text_bold(fonts, opt_lbl, ox, opt_ry + 21.0, 12.0, fg);
    draw_chevron_down(&mut canvas, ox + olw + 8.0, opt_ry + 17.5, fg.with_alpha(0.8));
    if sel_state.delay_secs > 0 || sel_state.include_pointer {
        canvas.fill_circle(
            opt_rx + tb.options_btn.w - 8.0,
            opt_ry + 8.0,
            2.6,
            palette.accent,
        );
    }

    // Primary Capture pill.
    let can_capture = match sel_state.mode {
        ScreenshotSelectMode::Fullscreen => true,
        ScreenshotSelectMode::Region => sel_state.locked_rect.is_some(),
        ScreenshotSelectMode::Window => sel_state.hovered_window_rect.is_some(),
    };
    let cap_rx = tb.capture_btn.x - x0;
    let cap_ry = tb.capture_btn.y - y0;
    let cap_r = tb.capture_btn.h * 0.5;
    let cap_bg = if !can_capture {
        if is_dark {
            Color::from_rgba8(255, 255, 255, 20)
        } else {
            Color::from_rgba8(0, 0, 0, 14)
        }
    } else if hov_idx == Some(4) {
        Color::from_rgba8(
            ((palette.accent.r * 255.0) + 14.0).min(255.0) as u8,
            ((palette.accent.g * 255.0) + 14.0).min(255.0) as u8,
            ((palette.accent.b * 255.0) + 14.0).min(255.0) as u8,
            255,
        )
    } else {
        palette.accent
    };
    canvas.fill_rounded_rect(cap_rx, cap_ry, tb.capture_btn.w, tb.capture_btn.h, cap_r, cap_bg);
    let cap_lbl = "Capture";
    let clw = fonts.measure_width_bold(cap_lbl, 12.0);
    canvas.draw_text_bold(
        fonts,
        cap_lbl,
        cap_rx + (tb.capture_btn.w - clw) * 0.5,
        cap_ry + 21.0,
        12.0,
        if can_capture { white } else { fg.with_alpha(0.38) },
    );

    // Detached circular close capsule foreground (`✕`).
    let cx = tb.close_pill.x - x0 + tb.close_pill.w * 0.5;
    let cy = tb.close_pill.y - y0 + tb.close_pill.h * 0.5;
    if hov_idx == Some(5) {
        canvas.fill_circle(cx, cy, tb.close_pill.w * 0.5 - 3.0, hover_wash);
    }
    draw_close_x(&mut canvas, cx, cy, 4.8, fg.with_alpha(0.92));

    if let Some((h_str, hr)) = hint_box {
        let hx = hr.x - x0;
        let hy = hr.y - y0;
        canvas.fill_rounded_rect(
            hx,
            hy,
            hr.w,
            hr.h,
            12.0,
            Color::from_rgba8(18, 20, 28, 198),
        );
        canvas.stroke_rounded_rect(
            hx + 0.5,
            hy + 0.5,
            hr.w - 1.0,
            hr.h - 1.0,
            11.5,
            0.75,
            white.with_alpha(0.22),
        );
        canvas.draw_text(fonts, h_str, hx + 12.0, hy + 16.0, 11.5, white.with_alpha(0.92));
    }

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (bw, bh), 1, Transform::Normal, None);
    Some((Rect::new(x0, y0, bw as f32, bh as f32), buf))
}

/// Rasterizes the transparent foreground of the floating Liquid Glass screenshot Options popover menu.
pub fn render_screenshot_options_buffer(
    menu: &ScreenshotOptionsMenu,
    theme: &RageTheme,
    fonts: &mut FontCache,
    hovered_idx: Option<usize>,
) -> (Rect, MemoryRenderBuffer) {
    let w = menu.rect.w.round().max(1.0) as i32;
    let h = menu.rect.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let hover_wash = if is_dark {
        Color::from_rgba8(255, 255, 255, 28)
    } else {
        Color::from_rgba8(0, 0, 0, 16)
    };
    let sep_col = if is_dark {
        Color::from_rgba8(255, 255, 255, 24)
    } else {
        Color::from_rgba8(0, 0, 0, 18)
    };

    for (idx, entry) in menu.entries.iter().enumerate() {
        let rx = entry.row_rect.x - menu.rect.x;
        let ry = entry.row_rect.y - menu.rect.y;
        let rw = entry.row_rect.w;
        let rh = entry.row_rect.h;
        if entry.is_separator {
            canvas.fill_rounded_rect(
                rx + 8.0,
                (ry + rh * 0.5).floor(),
                (rw - 16.0).max(8.0),
                1.0,
                0.5,
                sep_col,
            );
            continue;
        }
        if entry.is_header {
            canvas.draw_text_bold(
                fonts,
                entry.label,
                rx + 10.0,
                ry + 15.0,
                11.5,
                palette.text_secondary,
            );
            continue;
        }
        if hovered_idx == Some(idx) {
            canvas.fill_continuous_rect(rx, ry, rw, rh, 10.0, hover_wash);
        }
        if entry.checked {
            let cx = rx + 13.0;
            let cy = ry + rh * 0.5;
            canvas.draw_line(cx - 3.5, cy + 0.3, cx - 1.0, cy + 3.0, 1.6, palette.accent);
            canvas.draw_line(cx - 1.0, cy + 3.0, cx + 4.2, cy - 2.8, 1.6, palette.accent);
        }
        let lbl = fonts.elide_text(entry.label, (rw - 36.0).max(40.0), 13.0, false);
        canvas.draw_text(
            fonts,
            &lbl,
            rx + 26.0,
            ry + rh * 0.5 + 4.5,
            13.0,
            palette.text_primary,
        );
    }

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (menu.rect, buf)
}

/// Rasterizes the compact floating thumbnail preview dragged from the Quick Preview Card into drop targets.
pub fn render_screenshot_dnd_ghost(
    thumbnail: Option<&PremulImage>,
    pointer_x: f32,
    pointer_y: f32,
    accepted: bool,
    theme: &RageTheme,
) -> (Rect, MemoryRenderBuffer) {
    let bw = 128_i32;
    let bh = 88_i32;
    let mut pixels = vec![0u8; (bw * bh * 4) as usize];
    let mut canvas = Canvas::new(bw, bh, &mut pixels);
    let palette = theme.palette();
    let white = Color::from_rgb_hex(0xFFFFFF);

    let (ix, iy, iw, ih) = (10.0_f32, 10.0_f32, 104.0_f32, 64.0_f32);
    canvas.draw_outer_pill_shadow(ix, iy, iw, ih, 8.0, 8, 3.0, 0.34, true);
    let (tw, th) = (iw as i32, ih as i32);
    let mut thumb_px = vec![0u8; (tw * th * 4) as usize];
    {
        let mut tc = Canvas::new(tw, th, &mut thumb_px);
        tc.fill_rounded_rect(0.0, 0.0, iw, ih, 0.0, Color::from_rgba8(24, 28, 36, 235));
        if let Some(img) = thumbnail {
            let sw = img.width.max(1) as f32;
            let sh = img.height.max(1) as f32;
            let s = (iw / sw).min(ih / sh);
            let dw = (sw * s).max(1.0);
            let dh = (sh * s).max(1.0);
            tc.blit_premul_bgra((iw - dw) * 0.5, (ih - dh) * 0.5, dw, dh, img, 0.96);
        }
        tc.clip_to_window_shape(8.0, true);
    }
    let thumb_img = PremulImage {
        width: tw,
        height: th,
        data: thumb_px,
    };
    canvas.blit_premul_bgra(ix, iy, iw, ih, &thumb_img, 0.96);
    canvas.stroke_rounded_rect(ix + 0.5, iy + 0.5, iw - 1.0, ih - 1.0, 8.0, 1.25, white.with_alpha(0.75));

    // Drop readiness badge (+ inside accent green/blue pill).
    let (bcx, bcy) = (ix + iw - 4.0, iy + ih - 4.0);
    let badge_col = if accepted {
        Color::from_rgb_hex(0x30D158)
    } else {
        palette.accent
    };
    canvas.fill_circle(bcx, bcy, 9.0, badge_col);
    canvas.stroke_circle(bcx, bcy, 9.0, 1.2, white);
    canvas.draw_line(bcx - 3.5, bcy, bcx + 3.5, bcy, 1.6, white);
    canvas.draw_line(bcx, bcy - 3.5, bcx, bcy + 3.5, 1.6, white);

    let ox = pointer_x + 14.0 - ix;
    let oy = pointer_y + 14.0 - iy;
    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (bw, bh), 1, Transform::Normal, None);
    (Rect::new(ox, oy, bw as f32, bh as f32), buf)
}

/// Rasterizes ONLY the small live `W × H` badge (+ optional `"Capture ↵"` pill, or countdown badge)
/// in tight local buffers (~15 KB) so dragging stays GPU-bound at full display refresh rate.
pub fn render_screenshot_select_badges(
    layout: &ShellLayout,
    theme: &RageTheme,
    fonts: &mut FontCache,
    sel_state: &ScreenshotSelectState,
    ui: &UiInteraction,
    now: Instant,
) -> (Option<(Rect, MemoryRenderBuffer)>, Option<(Rect, MemoryRenderBuffer)>) {
    let wf = layout.fullscreen.size.w.max(1) as f32;
    let hf = layout.fullscreen.size.h.max(1) as f32;
    let palette = theme.palette();
    let white = Color::from_rgb_hex(0xFFFFFF);

    if let Some(deadline) = sel_state.countdown_until {
        let bw = 112_i32;
        let bh = 112_i32;
        let mut pixels = vec![0u8; (bw * bh * 4) as usize];
        let mut canvas = Canvas::new(bw, bh, &mut pixels);
        let ox = (wf - 88.0) * 0.5;
        let oy = (hf - 88.0) * 0.5;
        let x0 = (ox - 12.0).max(0.0).floor();
        let y0 = (oy - 12.0).max(0.0).floor();
        let cx = ox - x0;
        let cy = oy - y0;
        canvas.draw_outer_pill_shadow(cx, cy, 88.0, 88.0, 44.0, 10, 4.0, 0.30, true);
        canvas.fill_circle(cx + 44.0, cy + 44.0, 42.0, Color::from_rgba8(22, 25, 34, 224));
        canvas.stroke_circle(cx + 44.0, cy + 44.0, 40.0, 2.5, palette.accent);
        let rem_s = deadline.saturating_duration_since(now).as_secs_f32().ceil().max(1.0) as u32;
        let txt = rem_s.to_string();
        let tw = fonts.measure_width_bold(&txt, 34.0);
        canvas.draw_text_bold(fonts, &txt, cx + 44.0 - tw * 0.5, cy + 56.0, 34.0, white);
        let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (bw, bh), 1, Transform::Normal, None);
        return (Some((Rect::new(x0, y0, bw as f32, bh as f32), buf)), None);
    }

    let active_rect = match sel_state.mode {
        ScreenshotSelectMode::Fullscreen => None,
        ScreenshotSelectMode::Region => sel_state.active_region_rect(wf, hf),
        ScreenshotSelectMode::Window => sel_state.hovered_window_rect.map(|r| {
            let x0 = r.x.clamp(0.0, wf);
            let y0 = r.y.clamp(0.0, hf);
            let x1 = (r.x + r.w).clamp(x0, wf);
            let y1 = (r.y + r.h).clamp(y0, hf);
            Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
        }),
    };
    let Some(r) = active_rect else {
        return (None, None);
    };

    let dim_text = match (sel_state.mode, sel_state.hovered_window_title.as_deref()) {
        (ScreenshotSelectMode::Window, Some(t)) if !t.is_empty() => {
            let short = fonts.elide_text(t, 180.0, 12.0, true);
            format!("{short} · {} × {}", r.w.round() as i32, r.h.round() as i32)
        }
        _ => format!("{} × {}", r.w.round() as i32, r.h.round() as i32),
    };
    let tw = fonts.measure_width_bold(&dim_text, 12.0);
    let pill_w = tw + 18.0;
    let pill_h = 24.0;
    let px = r.x.clamp(10.0, (wf - pill_w - 10.0).max(10.0));
    let py = if r.y >= pill_h + 10.0 {
        r.y - pill_h - 6.0
    } else {
        (r.y + 8.0).min(hf - pill_h - 10.0)
    };
    let bx = (px - 2.0).max(0.0).floor();
    let by = (py - 2.0).max(0.0).floor();
    let bw = (pill_w + 4.0).ceil().max(1.0) as i32;
    let bh = (pill_h + 4.0).ceil().max(1.0) as i32;
    let mut b_pixels = vec![0u8; (bw * bh * 4) as usize];
    let mut b_canvas = Canvas::new(bw, bh, &mut b_pixels);
    let pill_r = pill_h * 0.5;
    b_canvas.fill_rounded_rect(px - bx, py - by, pill_w, pill_h, pill_r, Color::from_rgba8(20, 22, 30, 218));
    b_canvas.stroke_rounded_rect(px - bx, py - by, pill_w, pill_h, pill_r, 0.75, white.with_alpha(0.30));
    b_canvas.draw_text_bold(fonts, &dim_text, (px - bx) + 9.0, (py - by) + 16.0, 12.0, white);
    let badge_buf = MemoryRenderBuffer::from_slice(&b_pixels, Fourcc::Argb8888, (bw, bh), 1, Transform::Normal, None);
    let badge = Some((Rect::new(bx, by, bw as f32, bh as f32), badge_buf));

    let mut cap = None;
    if sel_state.mode == ScreenshotSelectMode::Region && sel_state.locked_rect.is_some() {
        let cap_r = region_capture_pill_rect(r, wf, hf);
        if cap_r.x >= px + pill_w + 6.0 || (cap_r.y - py).abs() > pill_h {
            let cx0 = (cap_r.x - 2.0).max(0.0).floor();
            let cy0 = (cap_r.y - 2.0).max(0.0).floor();
            let cw = (cap_r.w + 4.0).ceil().max(1.0) as i32;
            let ch = (cap_r.h + 4.0).ceil().max(1.0) as i32;
            let mut c_pixels = vec![0u8; (cw * ch * 4) as usize];
            let mut c_canvas = Canvas::new(cw, ch, &mut c_pixels);
            let hov = cap_r.contains(ui.pointer_x, ui.pointer_y);
            let cap_col = if hov {
                Color::from_rgba8(
                    ((palette.accent.r * 255.0) + 18.0).min(255.0) as u8,
                    ((palette.accent.g * 255.0) + 18.0).min(255.0) as u8,
                    ((palette.accent.b * 255.0) + 18.0).min(255.0) as u8,
                    255,
                )
            } else {
                palette.accent
            };
            c_canvas.fill_rounded_rect(cap_r.x - cx0, cap_r.y - cy0, cap_r.w, cap_r.h, 12.0, cap_col);
            let lbl = "Capture ↵";
            let lw = fonts.measure_width_bold(lbl, 11.5);
            c_canvas.draw_text_bold(fonts, lbl, (cap_r.x - cx0) + (cap_r.w - lw) * 0.5, (cap_r.y - cy0) + 16.0, 11.5, white);
            let c_buf = MemoryRenderBuffer::from_slice(&c_pixels, Fourcc::Argb8888, (cw, ch), 1, Transform::Normal, None);
            cap = Some((Rect::new(cx0, cy0, cw as f32, ch as f32), c_buf));
        }
    }

    (badge, cap)
}

fn wrap_two_lines(fonts: &mut FontCache, text: &str, max_w: f32, size: f32) -> (String, String) {
    if fonts.measure_width(text, size) <= max_w {
        return (text.to_string(), String::new());
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut l1 = String::new();
    let mut split_at = words.len();
    for (i, w) in words.iter().enumerate() {
        let cand = if l1.is_empty() {
            (*w).to_string()
        } else {
            format!("{l1} {w}")
        };
        if fonts.measure_width(&cand, size) <= max_w {
            l1 = cand;
        } else {
            if l1.is_empty() {
                l1 = fonts.elide_text(w, max_w, size, false);
                split_at = i + 1;
            } else {
                split_at = i;
            }
            break;
        }
    }
    let rest = words[split_at..].join(" ");
    let l2 = if rest.is_empty() {
        String::new()
    } else {
        fonts.elide_text(&rest, max_w, size, false)
    };
    (l1, l2)
}

#[allow(clippy::too_many_arguments)]
fn draw_launcher_app_cell(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    tx: f32,
    ty: f32,
    cell_w: f32,
    cell_h: f32,
    base_icon: f32,
    app: &DesktopEntry,
    ui: &UiInteraction,
) {
    let white = Color::from_rgb_hex(0xFFFFFF);
    let hovered = ui.pointer_x >= tx
        && ui.pointer_x <= tx + cell_w
        && ui.pointer_y >= ty
        && ui.pointer_y <= ty + cell_h;
    if hovered {
        let plate = (base_icon * 1.44).min(cell_w - 6.0);
        canvas.fill_continuous_rect(
            tx + (cell_w - plate) * 0.5,
            ty + 2.0,
            plate,
            cell_h - 4.0,
            base_icon * 0.2,
            white.with_alpha(0.20),
        );
    }
    let icon_sz = if hovered { base_icon * 1.07 } else { base_icon };
    let ix = tx + (cell_w - icon_sz) * 0.5;
    let iy = ty + 8.0 - if hovered { 2.0 } else { 0.0 };
    draw_desktop_app_icon(
        canvas,
        Rect::new(ix, iy, icon_sz, icon_sz),
        app.icon.as_deref(),
        &app.id,
        &app.name,
    );

    let label = fonts.elide_text(&app.name, cell_w - 8.0, 12.5, false);
    let lw = fonts.measure_width(&label, 12.5);
    canvas.draw_text(fonts, &label, tx + (cell_w - lw) * 0.5, iy + icon_sz + 18.0, 12.5, white);
}

/// Resolves the compact 2-tier notification title and body without repeating the app name.
fn resolve_notification_card_text<'a>(
    app_name: &'a str,
    summary: &'a str,
    body_lines: &'a [String],
) -> (&'a str, &'a [String]) {
    let clean_sum = summary.trim();
    if !clean_sum.is_empty() {
        (clean_sum, body_lines)
    } else if let Some((first, rest)) = body_lines.split_first() {
        (first.as_str(), rest)
    } else {
        let clean_app = app_name.trim();
        (if clean_app.is_empty() { "Notification" } else { clean_app }, &[])
    }
}

/// Shared renderer for toast banners and Notification Center cards including close & action pills.
#[allow(clippy::too_many_arguments)]
fn draw_toast_card_contents(
    canvas: &mut Canvas,
    fonts: &mut FontCache,
    theme: &RageTheme,
    card: Rect,
    reg: &ToastHitRegions,
    app_name: &str,
    app_icon: &str,
    desktop_entry: &str,
    summary: &str,
    body_lines: &[String],
    actions: &[(String, String)],
    _urgency: u8,
    progress: Option<u8>,
    thumbnail: Option<&PremulImage>,
    card_hovered: bool,
    hovered_action: Option<usize>,
    hovered_close: bool,
    time_label: Option<&str>,
    stack_badge: Option<&str>,
    _is_toast: bool,
    _timer_fraction: Option<f32>,
) {
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let title_ink = if is_dark {
        palette.text_primary
    } else {
        Color::from_rgb_hex(0x1D1E22)
    };
    let body_ink = if is_dark {
        Color::from_rgb_hex(0xD0D5DE)
    } else {
        Color::from_rgb_hex(0x3E414A)
    };
    let micro_ink = if is_dark {
        Color::from_rgb_hex(0x9BA3B4)
    } else {
        Color::from_rgb_hex(0x5E636E)
    };

    let icon_r = Rect::new(card.x + 12.0, card.y + 12.0, 38.0, 38.0);
    let icon_hint = (!app_icon.trim().is_empty()).then_some(app_icon);
    let app_id_hint = if desktop_entry.is_empty() {
        app_name
    } else {
        desktop_entry
    };
    draw_desktop_app_icon(canvas, icon_r, icon_hint, app_id_hint, app_name);

    let show_close = !_is_toast || card_hovered || hovered_close;
    let close_cx = reg.close_btn.x + reg.close_btn.w * 0.5;
    let close_cy = reg.close_btn.y + reg.close_btn.h * 0.5;
    if show_close {
        let close_bg = if is_dark {
            Color::from_rgba8(255, 255, 255, if hovered_close { 58 } else { 30 })
        } else {
            Color::from_rgba8(255, 255, 255, if hovered_close { 216 } else { 156 })
        };
        canvas.fill_circle(close_cx, close_cy, 9.0, close_bg);
        canvas.stroke_circle(
            close_cx,
            close_cy,
            8.6,
            0.75,
            Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.22 } else { 0.62 }),
        );
        draw_glyph_icon(canvas, close_cx, close_cy, 9.0, IconKind::Close, title_ink);
    }

    // Right-aligned top metadata: timestamp + optional collapsed stack pill + hover close button
    let ts_str = time_label.unwrap_or("");
    let ts_w = if ts_str.is_empty() {
        0.0
    } else {
        fonts.measure_width(ts_str, 10.5)
    };
    let header_right = if show_close {
        reg.close_btn.x - 6.0
    } else {
        card.x + card.w - 12.0
    };
    if ts_w > 0.0 {
        canvas.draw_text(
            fonts,
            ts_str,
            header_right - ts_w,
            card.y + 21.5,
            10.5,
            micro_ink,
        );
    }

    let (title_txt, effective_body) = resolve_notification_card_text(app_name, summary, body_lines);
    let stack_str = stack_badge.unwrap_or("");
    let stack_w = if stack_str.is_empty() {
        0.0
    } else {
        fonts.measure_width_bold(stack_str, 9.0) + 12.0
    };

    if !stack_str.is_empty() {
        let sb_x = header_right - ts_w - if ts_w > 0.0 { 6.0 } else { 0.0 } - stack_w;
        let sb_y = card.y + 11.5;
        canvas.fill_rounded_rect(sb_x, sb_y, stack_w, 14.0, 7.0, palette.accent.with_alpha(0.18));
        let sw = fonts.measure_width_bold(stack_str, 9.0);
        canvas.draw_text_bold(fonts, stack_str, sb_x + (stack_w - sw) * 0.5, sb_y + 10.5, 9.0, palette.accent);
    }

    // Optional right-side preview thumbnail
    if let (Some(tr), Some(img)) = (reg.thumb_rect, thumbnail) {
        canvas.fill_image_rounded(tr.x, tr.y, tr.w, tr.h, 9.0, img, 1.0);
        canvas.stroke_rounded_rect(
            tr.x + 0.5,
            tr.y + 0.5,
            tr.w - 1.0,
            tr.h - 1.0,
            8.5,
            0.75,
            Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.22 } else { 0.60 }),
        );
    }

    // Compact 2-tier text: bold title + wrapped body lines
    let header_meta_left = header_right
        - ts_w
        - if ts_w > 0.0 { 8.0 } else { 0.0 }
        - if stack_w > 0.0 { stack_w + 6.0 } else { 0.0 };
    let title_max = (header_meta_left - (card.x + 60.0)).max(50.0);
    let sum_elided = fonts.elide_text(title_txt, title_max, 13.0, true);
    canvas.draw_text_bold(fonts, &sum_elided, card.x + 60.0, card.y + 23.0, 13.0, title_ink);

    let text_right = if let Some(tr) = reg.thumb_rect {
        tr.x - 10.0
    } else {
        card.x + card.w - 14.0
    };
    let body_max = (text_right - (card.x + 60.0)).max(50.0);
    for (li, line) in effective_body.iter().enumerate() {
        let elided = fonts.elide_text(line, body_max, 12.0, false);
        canvas.draw_text(
            fonts,
            &elided,
            card.x + 60.0,
            card.y + 40.5 + li as f32 * 15.5,
            12.0,
            body_ink,
        );
    }

    // Optional Progress Bar
    if let (Some(pr), Some(pct)) = (reg.progress_rect, progress) {
        let track_col = if is_dark {
            Color::from_rgba8(255, 255, 255, 36)
        } else {
            Color::from_rgba8(0, 0, 0, 26)
        };
        canvas.fill_rounded_rect(pr.x, pr.y, pr.w, pr.h, pr.h * 0.5, track_col);
        let fill_w = (pr.w * (f32::from(pct.min(100)) / 100.0)).max(if pct > 0 { pr.h } else { 0.0 });
        if fill_w > 0.0 {
            canvas.fill_rounded_rect(pr.x, pr.y, fill_w, pr.h, pr.h * 0.5, palette.accent);
        }
        let pct_lbl = format!("{pct}%");
        let pw = fonts.measure_width(&pct_lbl, 10.5);
        canvas.draw_text(
            fonts,
            &pct_lbl,
            card.x + card.w - 12.0 - pw,
            pr.y + 6.0,
            10.5,
            micro_ink,
        );
    }

    // Full-width Bottom Action Strip (1-3 translucent micro-glass pills)
    for (ai, (ab, (_, lbl))) in reg.action_btns.iter().zip(actions.iter()).enumerate() {
        let hov = hovered_action == Some(ai);
        let primary = ai == 0;
        let bg = if is_dark {
            Color::from_rgba8(
                255,
                255,
                255,
                if hov {
                    58
                } else if primary {
                    40
                } else {
                    26
                },
            )
        } else {
            Color::from_rgba8(
                255,
                255,
                255,
                if hov {
                    228
                } else if primary {
                    188
                } else {
                    148
                },
            )
        };
        let ar = ab.h * 0.5;
        canvas.fill_rounded_rect(ab.x, ab.y, ab.w, ab.h, ar, bg);
        if !is_dark {
            canvas.stroke_rounded_rect(
                ab.x,
                ab.y,
                ab.w,
                ab.h,
                ar,
                0.75,
                Color::from_rgba8(0, 0, 0, 18),
            );
        }
        let rim_alpha = if is_dark {
            if hov {
                0.40
            } else if primary {
                0.28
            } else {
                0.20
            }
        } else if hov {
            0.90
        } else {
            0.78
        };
        canvas.stroke_rounded_rect(
            ab.x + 0.5,
            ab.y + 0.5,
            ab.w - 1.0,
            ab.h - 1.0,
            ar - 0.5,
            0.75,
            Color::from_rgb_hex(0xFFFFFF).with_alpha(rim_alpha),
        );
        let elided = fonts.elide_text(lbl, (ab.w - 12.0).max(16.0), 11.5, primary);
        let lw = if primary {
            fonts.measure_width_bold(&elided, 11.5)
        } else {
            fonts.measure_width(&elided, 11.5)
        };
        if primary {
            canvas.draw_text_bold(
                fonts,
                &elided,
                ab.x + (ab.w - lw) * 0.5,
                ab.y + 17.0,
                11.5,
                title_ink,
            );
        } else {
            canvas.draw_text(
                fonts,
                &elided,
                ab.x + (ab.w - lw) * 0.5,
                ab.y + 17.0,
                11.5,
                title_ink,
            );
        }
    }
}

/// Rasterizes foreground text/icon layer for a dynamic-height floating notification banner over optical glass.
#[allow(clippy::too_many_arguments)]
pub fn render_notification_toast(
    app_name: &str,
    app_icon: &str,
    desktop_entry: &str,
    summary: &str,
    body_lines: &[String],
    actions: &[(String, String)],
    urgency: u8,
    progress: Option<u8>,
    thumbnail: Option<&PremulImage>,
    time_label: &str,
    card_w: f32,
    card_h: f32,
    card_hovered: bool,
    hovered_action: Option<usize>,
    hovered_close: bool,
    timer_fraction: Option<f32>,
    fade_alpha: f32,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> MemoryRenderBuffer {
    let w = card_w.round().max(180.0) as i32;
    let h = card_h.round().max(62.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let local_card = Rect::new(0.0, 0.0, w as f32, h as f32);
    let reg = ToastHitRegions::compute(
        local_card,
        body_lines.len(),
        actions.len(),
        progress.is_some(),
        thumbnail.is_some(),
        timer_fraction.is_some(),
    );
    draw_toast_card_contents(
        &mut canvas,
        fonts,
        theme,
        local_card,
        &reg,
        app_name,
        app_icon,
        desktop_entry,
        summary,
        body_lines,
        actions,
        urgency,
        progress,
        thumbnail,
        card_hovered,
        hovered_action,
        hovered_close,
        Some(time_label),
        None,
        true,
        timer_fraction,
    );

    let a = fade_alpha.clamp(0.0, 1.0);
    if a < 0.995 {
        for px in pixels.as_chunks_mut::<4>().0 {
            px[0] = (px[0] as f32 * a).round() as u8;
            px[1] = (px[1] as f32 * a).round() as u8;
            px[2] = (px[2] as f32 * a).round() as u8;
            px[3] = (px[3] as f32 * a).round() as u8;
        }
    }

    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None)
}

/// Computes dynamic logical capsule dimensions `(width, height)` for the active OSD pill.
pub fn osd_capsule_size(osd: &ActiveOsd, fonts: &mut FontCache) -> (i32, i32) {
    match &osd.kind {
        OsdKind::Meter { .. } => (236, 46),
        OsdKind::Layout { .. } => (156, 44),
        OsdKind::Workspace { total, .. } => {
            let lbl_w = fonts.measure_width_bold(&osd.label, 12.5);
            let dots_w = (*total as f32) * 10.0 + 18.0;
            let w = (lbl_w + 52.0 + dots_w).ceil() as i32;
            (w.clamp(168, 288), 42)
        }
        OsdKind::Status => {
            let lbl_w = fonts.measure_width_bold(&osd.label, 12.5);
            let w = (lbl_w + 54.0).ceil() as i32;
            (w.clamp(136, 296), 42)
        }
    }
}

fn draw_osd_wave_arc(
    canvas: &mut Canvas<'_>,
    cx: f32,
    cy: f32,
    radius: f32,
    half_angle: f32,
    thickness: f32,
    color: Color,
) {
    let steps = 4usize;
    for i in 0..steps {
        let a0 = -half_angle + (2.0 * half_angle) * (i as f32 / steps as f32);
        let a1 = -half_angle + (2.0 * half_angle) * ((i + 1) as f32 / steps as f32);
        canvas.draw_line(
            cx + a0.cos() * radius,
            cy + a0.sin() * radius,
            cx + a1.cos() * radius,
            cy + a1.sin() * radius,
            thickness,
            color,
        );
    }
}

fn draw_osd_speaker_icon(
    canvas: &mut Canvas<'_>,
    cx: f32,
    cy: f32,
    level: f32,
    muted: bool,
    color: Color,
) {
    let stroke = 1.75_f32;
    // Hollow outlined speaker body + flared cone
    let x0 = cx - 9.0;
    let x1 = cx - 5.2;
    let x2 = cx - 0.8;
    canvas.draw_line(x0, cy - 3.4, x0, cy + 3.4, stroke, color);
    canvas.draw_line(x0, cy - 3.4, x1, cy - 3.4, stroke, color);
    canvas.draw_line(x0, cy + 3.4, x1, cy + 3.4, stroke, color);
    canvas.draw_line(x1, cy - 3.4, x2, cy - 7.0, stroke, color);
    canvas.draw_line(x1, cy + 3.4, x2, cy + 7.0, stroke, color);
    canvas.draw_line(x2, cy - 7.0, x2, cy + 7.0, stroke, color);

    if muted || level <= 0.005 {
        canvas.draw_line(cx + 2.4, cy - 3.2, cx + 8.6, cy + 3.2, 1.75, color);
        canvas.draw_line(cx + 8.6, cy - 3.2, cx + 2.4, cy + 3.2, 1.75, color);
    } else {
        draw_osd_wave_arc(canvas, cx - 0.6, cy, 4.4, 0.72, 1.65, color);
        if level > 0.34 {
            draw_osd_wave_arc(canvas, cx - 0.6, cy, 7.6, 0.78, 1.65, color);
        }
        if level > 0.68 {
            draw_osd_wave_arc(canvas, cx - 0.6, cy, 10.6, 0.80, 1.6, color);
        }
    }
}

fn draw_osd_brightness_icon(canvas: &mut Canvas<'_>, cx: f32, cy: f32, color: Color) {
    canvas.stroke_circle(cx, cy, 4.5, 1.7, color);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::FRAC_PI_4;
        canvas.draw_line(
            cx + a.cos() * 7.0,
            cy + a.sin() * 7.0,
            cx + a.cos() * 9.5,
            cy + a.sin() * 9.5,
            1.65,
            color,
        );
    }
}

/// Rasterizes foreground content for a crystal-glass floating OSD capsule pill.
pub fn render_osd_capsule(
    osd: &ActiveOsd,
    size: (i32, i32),
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> MemoryRenderBuffer {
    let w = size.0.max(120);
    let h = size.1.max(36);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let wf = w as f32;
    let hf = h as f32;
    let radius = hf * 0.5;

    let fg_primary = if is_dark {
        Color::from_rgb_hex(0xFFFFFF)
    } else {
        Color::from_rgb_hex(0x111827)
    };
    let fg_muted = if is_dark {
        Color::from_rgba8(255, 255, 255, 132)
    } else {
        Color::from_rgba8(17, 24, 39, 124)
    };

    // Subtle specular hairline contour inside the capsule edge.
    let rim_col = if is_dark {
        Color::from_rgba8(255, 255, 255, 48)
    } else {
        Color::from_rgba8(255, 255, 255, 140)
    };
    canvas.stroke_rounded_rect(0.75, 0.75, wf - 1.5, hf - 1.5, radius - 0.75, 1.0, rim_col);

    match &osd.kind {
        OsdKind::Meter {
            display_value,
            muted,
            ..
        } => {
            if matches!(osd.icon, IconKind::Brightness) {
                draw_osd_brightness_icon(&mut canvas, 27.0, hf * 0.5, fg_primary);
            } else {
                let icon_col = if *muted { fg_muted } else { fg_primary };
                draw_osd_speaker_icon(&mut canvas, 27.0, hf * 0.5, *display_value, *muted, icon_col);
            }

            let bar_x = 52.0_f32;
            let bar_h = 4.6_f32;
            let bar_y = (hf - bar_h) * 0.5;
            let bar_w = (wf - bar_x - 18.0).max(60.0);
            let seg_count = 16_usize;
            let gap = 2.0_f32;
            let seg_w = (bar_w - (seg_count - 1) as f32 * gap) / seg_count as f32;
            let seg_r = bar_h * 0.5;
            let inactive_col = if is_dark {
                Color::from_rgba8(255, 255, 255, 68)
            } else {
                Color::from_rgba8(17, 24, 39, 44)
            };
            let filled = if *muted {
                0.0
            } else {
                display_value.clamp(0.0, 1.0) * seg_count as f32
            };

            for i in 0..seg_count {
                let sx = bar_x + i as f32 * (seg_w + gap);
                canvas.fill_rounded_rect(sx, bar_y, seg_w, bar_h, seg_r, inactive_col);
                let frac = (filled - i as f32).clamp(0.0, 1.0);
                if frac >= 0.99 {
                    canvas.fill_rounded_rect(sx, bar_y, seg_w, bar_h, seg_r, fg_primary);
                } else if frac > 0.05 {
                    let fw = (seg_w * frac).max(bar_h * 0.65);
                    canvas.fill_rounded_rect(sx, bar_y, fw, bar_h, seg_r, fg_primary);
                }
            }
        }
        OsdKind::Layout { active_idx, .. } => {
            draw_glyph_icon(&mut canvas, 24.0, hf * 0.5, 17.0, IconKind::Input, fg_primary);

            let seg_w = 92.0_f32;
            let seg_h = 28.0_f32;
            let seg_x = wf - seg_w - 10.0;
            let seg_y = (hf - seg_h) * 0.5;
            let seg_rail = if is_dark {
                Color::from_rgba8(255, 255, 255, 26)
            } else {
                Color::from_rgba8(17, 24, 39, 18)
            };
            canvas.fill_rounded_rect(seg_x, seg_y, seg_w, seg_h, seg_h * 0.5, seg_rail);

            let half_w = seg_w * 0.5;
            let thumb_w = half_w - 2.0;
            let thumb_h = seg_h - 4.0;
            let thumb_x = if *active_idx == 0 {
                seg_x + 2.0
            } else {
                seg_x + half_w
            };
            let thumb_y = seg_y + 2.0;
            let thumb_bg = if is_dark {
                Color::from_rgba8(255, 255, 255, 62)
            } else {
                Color::from_rgba8(255, 255, 255, 235)
            };
            let thumb_rim = if is_dark {
                Color::from_rgba8(255, 255, 255, 95)
            } else {
                Color::from_rgba8(0, 0, 0, 22)
            };
            canvas.fill_rounded_rect(thumb_x, thumb_y, thumb_w, thumb_h, thumb_h * 0.5, thumb_bg);
            canvas.stroke_rounded_rect(thumb_x, thumb_y, thumb_w, thumb_h, thumb_h * 0.5, 0.85, thumb_rim);

            for (i, code) in ["US", "RU"].iter().enumerate() {
                let tw = fonts.measure_width_bold(code, 12.0);
                let slot_cx = seg_x + if i == 0 { half_w * 0.5 } else { half_w * 1.5 };
                let col = if i == *active_idx { fg_primary } else { fg_muted };
                canvas.draw_text_bold(fonts, code, slot_cx - tw * 0.5, seg_y + 18.2, 12.0, col);
            }
        }
        OsdKind::Workspace { active, total } => {
            draw_glyph_icon(&mut canvas, 22.0, hf * 0.5, 16.0, IconKind::Desktop, fg_primary);

            canvas.draw_text_bold(fonts, &osd.label, 38.0, hf * 0.5 + 4.3, 12.5, fg_primary);

            let count = (*total).max(1);
            let active_dot_w = 14.0_f32;
            let idle_dot_w = 4.6_f32;
            let gap = 5.0_f32;
            let total_dots_w = active_dot_w
                + (count.saturating_sub(1) as f32) * idle_dot_w
                + (count.saturating_sub(1) as f32) * gap;
            let mut dx = wf - 14.0 - total_dots_w;
            let dy = (hf - idle_dot_w) * 0.5;
            let idle_col = if is_dark {
                Color::from_rgba8(255, 255, 255, 72)
            } else {
                Color::from_rgba8(17, 24, 39, 46)
            };
            for i in 0..count {
                if i == *active {
                    canvas.fill_rounded_rect(dx, dy, active_dot_w, idle_dot_w, idle_dot_w * 0.5, fg_primary);
                    dx += active_dot_w + gap;
                } else {
                    canvas.fill_circle(dx + idle_dot_w * 0.5, hf * 0.5, idle_dot_w * 0.5, idle_col);
                    dx += idle_dot_w + gap;
                }
            }
        }
        OsdKind::Status => {
            draw_glyph_icon(&mut canvas, 22.0, hf * 0.5, 16.0, osd.icon, fg_primary);
            canvas.draw_text_bold(fonts, &osd.label, 38.0, hf * 0.5 + 4.3, 12.5, fg_primary);
        }
    }

    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None)
}

/// Rasterizes foreground thumbnail, status pill and action buttons for the Quick Screenshot Preview Card.
pub fn render_screenshot_preview_card(
    preview: &ActiveScreenshotPreview,
    card_size: (i32, i32),
    ui: &UiInteraction,
    theme: &RageTheme,
    fonts: &mut FontCache,
    now: Instant,
) -> MemoryRenderBuffer {
    let (w, h) = (card_size.0.max(240), card_size.1.max(150));
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let reg = ScreenshotPreviewRegions::compute(Rect::new(0.0, 0.0, w as f32, h as f32));

    let thumb_w = reg.thumb.w.round().max(1.0) as i32;
    let thumb_h = reg.thumb.h.round().max(1.0) as i32;
    let mut thumb_px = vec![0u8; (thumb_w * thumb_h * 4) as usize];
    {
        let mut tc = Canvas::new(thumb_w, thumb_h, &mut thumb_px);
        tc.fill_rounded_rect(
            0.0,
            0.0,
            thumb_w as f32,
            thumb_h as f32,
            0.0,
            if is_dark {
                Color::from_rgba8(24, 28, 36, 235)
            } else {
                Color::from_rgba8(226, 232, 240, 235)
            },
        );
        if let Some(img) = &preview.thumbnail {
            let iw = img.width.max(1) as f32;
            let ih = img.height.max(1) as f32;
            let tw = thumb_w as f32;
            let th = thumb_h as f32;
            let scale = (tw / iw).min(th / ih);
            let dw = (iw * scale).max(1.0);
            let dh = (ih * scale).max(1.0);
            tc.blit_premul_bgra((tw - dw) * 0.5, (th - dh) * 0.5, dw, dh, img, 1.0);
        } else {
            draw_glyph_icon(
                &mut tc,
                thumb_w as f32 * 0.5,
                thumb_h as f32 * 0.5,
                28.0,
                IconKind::Screenshot,
                palette.accent,
            );
        }
        tc.clip_to_window_shape(9.0, true);
    }
    let thumb_img = PremulImage {
        width: thumb_w,
        height: thumb_h,
        data: thumb_px,
    };
    canvas.blit_premul_bgra(
        reg.thumb.x,
        reg.thumb.y,
        reg.thumb.w,
        reg.thumb.h,
        &thumb_img,
        1.0,
    );
    canvas.stroke_rounded_rect(
        reg.thumb.x + 0.5,
        reg.thumb.y + 0.5,
        reg.thumb.w - 1.0,
        reg.thumb.h - 1.0,
        9.0,
        1.0,
        if is_dark {
            Color::from_rgba8(255, 255, 255, 36)
        } else {
            Color::from_rgba8(0, 0, 0, 28)
        },
    );

    let recently_copied = preview
        .copied_at
        .is_some_and(|t| now.saturating_duration_since(t) <= std::time::Duration::from_secs(3));
    if recently_copied {
        let badge = "Copied";
        let bw = fonts.measure_width_bold(badge, 10.5) + 16.0;
        let bx = reg.thumb.x + 8.0;
        let by = reg.thumb.y + 8.0;
        canvas.fill_rounded_rect(bx, by, bw, 20.0, 10.0, Color::from_rgba8(48, 209, 88, 220));
        canvas.draw_text_bold(fonts, badge, bx + 8.0, by + 13.5, 10.5, Color::from_rgb_hex(0x0B1F10));
    } else if let Some((dw, dh)) = preview.dims {
        let badge = format!("{dw}×{dh}");
        let bw = fonts.measure_width(&badge, 10.0) + 12.0;
        let bx = reg.thumb.x + 8.0;
        let by = reg.thumb.y + 8.0;
        canvas.fill_rounded_rect(bx, by, bw, 18.0, 9.0, Color::from_rgba8(14, 16, 22, 175));
        canvas.draw_text(fonts, &badge, bx + 6.0, by + 12.5, 10.0, Color::from_rgb_hex(0xF5F7FA));
    }

    // Close button on top-right of thumbnail.
    let close_hov = reg.close_btn.contains(ui.pointer_x, ui.pointer_y);
    let close_bg = if close_hov {
        Color::from_rgba8(20, 22, 28, 225)
    } else {
        Color::from_rgba8(16, 18, 24, 172)
    };
    let cr = reg.close_btn.w * 0.5;
    let ccx = reg.close_btn.x + cr;
    let ccy = reg.close_btn.y + cr;
    canvas.fill_circle(ccx, ccy, cr, close_bg);
    canvas.stroke_circle(ccx, ccy, cr - 0.5, 0.8, Color::from_rgba8(255, 255, 255, 64));
    let x_col = Color::from_rgb_hex(0xFFFFFF);
    canvas.draw_line(ccx - 3.8, ccy - 3.8, ccx + 3.8, ccy + 3.8, 1.5, x_col);
    canvas.draw_line(ccx + 3.8, ccy - 3.8, ccx - 3.8, ccy + 3.8, 1.5, x_col);

    // Bottom 4 quick action buttons: Copy, Edit, Folder, Delete.
    let buttons = [
        (
            reg.copy_btn,
            if recently_copied { "Copied" } else { "Copy" },
            false,
            recently_copied,
        ),
        (reg.edit_btn, "Edit", false, true),
        (reg.folder_btn, "Folder", false, false),
        (reg.delete_btn, "Delete", true, false),
    ];
    for (rect, label, is_danger, is_primary) in buttons {
        let hov = rect.contains(ui.pointer_x, ui.pointer_y);
        let bg = if is_danger && hov {
            Color::from_rgba8(255, 69, 58, 210)
        } else if is_primary && hov {
            palette.accent
        } else if is_primary && !is_danger {
            palette.accent.with_alpha(if is_dark { 0.82 } else { 0.88 })
        } else if hov {
            if is_dark {
                Color::from_rgba8(255, 255, 255, 48)
            } else {
                Color::from_rgba8(0, 0, 0, 26)
            }
        } else if is_dark {
            Color::from_rgba8(255, 255, 255, 22)
        } else {
            Color::from_rgba8(0, 0, 0, 14)
        };
        let fg = if (is_primary && !is_danger) || (is_danger && hov) {
            Color::from_rgb_hex(0xFFFFFF)
        } else if is_danger {
            Color::from_rgb_hex(0xFF5A4E)
        } else {
            palette.text_primary
        };
        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 8.0, bg);
        let tw = fonts.measure_width_bold(label, 11.0);
        canvas.draw_text_bold(
            fonts,
            label,
            rect.x + (rect.w - tw) * 0.5,
            rect.y + 18.0,
            11.0,
            fg,
        );
    }

    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_card_text_uses_compact_two_tier_layout() {
        let body = vec!["You have a new message".to_string(), "Line 2".to_string()];
        assert_eq!(
            resolve_notification_card_text("Google Chrome", "Новые задачи ОТР GSM!", &body),
            ("Новые задачи ОТР GSM!", body.as_slice())
        );
        assert_eq!(
            resolve_notification_card_text("Telegram Desktop", "", &body),
            ("You have a new message", &body[1..])
        );
        assert_eq!(
            resolve_notification_card_text("Messenger", "", &[]),
            ("Messenger", &[][..])
        );
    }

    #[test]
    fn screenshot_preview_card_renders_scaled_thumbnails_without_panic() {
        let theme = RageTheme::default();
        let mut fonts = FontCache::new();
        let ui = UiInteraction::default();
        let now = Instant::now();
        for (iw, ih) in [(552, 268), (552, 100), (120, 268)] {
            let preview = ActiveScreenshotPreview {
                path: std::path::PathBuf::from("/tmp/test-shot.png"),
                copied_at: Some(now),
                dims: Some((1920, 1080)),
                thumbnail: Some(rage_ui::PremulImage {
                    width: iw,
                    height: ih,
                    data: vec![200u8; (iw * ih * 4) as usize],
                }),
                created_at: now,
                hovered: false,
            };
            let _buf = render_screenshot_preview_card(&preview, (300, 196), &ui, &theme, &mut fonts, now);
        }
    }
}
