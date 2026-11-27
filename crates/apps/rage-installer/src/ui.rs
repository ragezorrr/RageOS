//! UI drawing primitives, text wrapping, and layout metrics for `rage-installer`.

use std::path::Path;

use rage_theme::{AccentPreset, Color, RageTheme, ThemeMode};
use rage_ui::{draw_glyph_icon, Canvas, FontCache, IconKind, Rect};

use crate::assets::AssetCache;

// Installer window, page, card, and control layout metrics.
pub const WINDOW_WIDTH: f32 = 880.0;
pub const WINDOW_HEIGHT: f32 = 560.0;
pub const WINDOW_MARGIN: f32 = 32.0;
pub const TOP_MARGIN: f32 = WINDOW_MARGIN;
pub const CONTENT_WIDTH: f32 = 480.0;
pub const WIDE_COLUMN_WIDTH: f32 = 720.0;
pub const CONTENT_GAP: f32 = 24.0;
pub const FOOTER_HEIGHT: f32 = 88.0;
pub const BUTTON_HEIGHT: f32 = 36.0;
pub const BUTTON_MIN_WIDTH: f32 = 112.0;
pub const BUTTON_SPACING: f32 = 12.0;
pub const ICON_SIZE: f32 = 64.0;
pub const LOGO_WIDTH: f32 = 168.0;
pub const LOGO_HEIGHT: f32 = 78.0;
pub const CARD_RADIUS: f32 = 12.0;
pub const CARD_INSET: f32 = 4.0;
pub const CARD_PADDING: f32 = 20.0;
pub const ROW_PICTURE_GAP: f32 = 12.0;
pub const ROW_TEXT_GAP: f32 = 2.0;
pub const CHECK_SIZE: f32 = 16.0;
pub const CHECK_GAP: f32 = 12.0;
pub const CHECK_OVERHANG: f32 = 2.0;

pub const CHOICE_HEIGHT: f32 = 44.0;
pub const CHOICE_TALL_HEIGHT: f32 = 60.0;
pub const LANGUAGE_ROWS_SHOWN: f32 = 5.5;
pub const TALL_ROWS_SHOWN: f32 = 3.5;

pub const MOST_TILES: usize = 4;
pub const TILE_WIDTH: f32 = 160.0;
pub const TILE_SPACING: f32 = 12.0;
pub const TILE_ICON: f32 = 72.0;
pub const TILE_PADDING: f32 = 20.0;
pub const TILE_TEXT_INSET: f32 = 16.0;
pub const TILE_ICON_GAP: f32 = 10.0;
pub const TILE_TEXT_GAP: f32 = 3.0;

pub const FIELD_HEIGHT: f32 = 36.0;
pub const FORM_ROW_HEIGHT: f32 = 44.0;
pub const FORM_CAPTION_GAP: f32 = 24.0;
pub const FORM_DIVIDER_GAP: f32 = 12.0;
pub const FORM_DIVIDER_INSET: f32 = 12.0;
pub const MESSAGE_GAP: f32 = 10.0;

pub const PICKER_INSET: f32 = 14.0;
pub const PICKER_PICTURE: f32 = 44.0;
pub const PICKER_SPACING: f32 = 12.0;
pub const PICKER_COLUMNS: usize = 5;
pub const PICKER_GAP: f32 = 8.0;

pub const SEARCH_GAP: f32 = 12.0;
pub const SUMMARY_GAP: f32 = 12.0;
pub const SUMMARY_HEIGHT: f32 = 60.0;
pub const SUMMARY_PICTURE_SIZE: f32 = 36.0;
pub const CALLOUT_PADDING: f32 = 16.0;
pub const CALLOUT_VERTICAL: f32 = 12.0;
pub const CALLOUT_SIGN: f32 = 16.0;
pub const CALLOUT_SIGN_GAP: f32 = 10.0;

pub const PROGRESS_WIDTH: f32 = 320.0;
pub const PROGRESS_HEIGHT: f32 = 6.0;
pub const PROGRESS_GAP: f32 = 12.0;
pub const BADGE_SIZE: f32 = 72.0;
pub const BADGE_GLYPH: f32 = 32.0;
pub const ERROR_PADDING: f32 = 16.0;

pub const PART_CONTENT_WIDTH: f32 = 720.0;
pub const PART_BAR_HEIGHT: f32 = 24.0;
pub const PART_BAR_RADIUS: f32 = 6.0;
pub const PART_ROW_HEIGHT: f32 = 40.0;
pub const PART_ROWS_SHOWN: usize = 5;
pub const PART_HEADER_HEIGHT: f32 = 18.0;
pub const PART_GAP: f32 = 12.0;
pub const PART_ACTION_HEIGHT: f32 = 30.0;
pub const PART_FS_COL: f32 = 214.0;
pub const PART_USE_COL: f32 = 394.0;
pub const PART_FORMAT_COL: f32 = 544.0;
pub const PART_FORMAT_WIDTH: f32 = 80.0;

pub const SLIDE_DISTANCE: f32 = 40.0;

/// Resolved installer surface and accent colors.
#[derive(Debug, Clone, Copy)]
pub struct InstallerColors {
    pub dark: bool,
    pub window_bg: Color,
    pub card_bg: Color,
    pub alt_bg: Color,
    pub text: Color,
    pub disabled_text: Color,
    pub placeholder: Color,
    pub separator: Color,
    pub highlight: Color,
    pub accent_red: Color,
    pub accent_green: Color,
    pub accent_orange: Color,
    pub accent_purple: Color,
    pub accent_pink: Color,
    pub dialog_btn_bg: Color,
    pub dialog_btn_pressed: Color,
    pub dialog_btn_text: Color,
    pub dialog_btn_destructive: Color,
    pub continuous_corners: bool,
    pub window_radius: f32,
}

impl InstallerColors {
    pub fn from_theme(theme: &RageTheme) -> Self {
        let dark = matches!(theme.mode, ThemeMode::Dark);
        let p = theme.palette();
        // `SecondBackground` is the installer window's background (`#FFFFFF` light / `#2C2C2D` dark).
        let window_bg = if dark {
            Color::from_rgb_hex(0x2C2C2D)
        } else {
            Color::from_rgb_hex(0xFFFFFF)
        };
        // `cardColor()` mixes 60% from `secondBackground` towards `alternateBackground` (dark) or `background` (light).
        let plate = if dark {
            Color::from_rgb_hex(0x3C3C3D)
        } else {
            Color::from_rgb_hex(0xF5F6FA)
        };
        let card_bg = lerp_color(window_bg, plate, 0.6);
        let disabled_text = if dark {
            Color::from_rgb_hex(0x888888)
        } else {
            Color::from_rgb_hex(0x64646E)
        };
        let separator = disabled_text.with_alpha(if dark { 0.30 } else { 0.10 });
        let bw_base = if dark {
            Color::from_rgb_hex(0xFFFFFF)
        } else {
            Color::from_rgb_hex(0x000000)
        };
        Self {
            dark,
            window_bg,
            card_bg,
            alt_bg: if dark {
                Color::from_rgb_hex(0x3C3C3D)
            } else {
                Color::from_rgb_hex(0xF2F4F5)
            },
            text: p.text_primary,
            disabled_text,
            placeholder: p.text_primary.with_alpha(0.40),
            separator,
            highlight: p.accent,
            accent_red: AccentPreset::Red.color(),
            accent_green: AccentPreset::Green.color(),
            accent_orange: AccentPreset::Orange.color(),
            accent_purple: AccentPreset::Purple.color(),
            accent_pink: AccentPreset::Pink.color(),
            dialog_btn_bg: bw_base.with_alpha(0.0756),
            dialog_btn_pressed: bw_base.with_alpha(0.165),
            dialog_btn_text: bw_base.with_alpha(0.847),
            dialog_btn_destructive: if dark {
                Color::from_rgb_hex(0xEC544C)
            } else {
                Color::from_rgb_hex(0xEB4C46)
            },
            continuous_corners: theme.geometry.continuous_corners,
            window_radius: theme.geometry.window_radius,
        }
    }

    pub fn pressed_accent(&self, base: Color) -> Color {
        let target = if self.dark {
            Color::from_rgb_hex(0xFFFFFF)
        } else {
            Color::from_rgb_hex(0x000000)
        };
        lerp_color(base, target, 0.10)
    }
}

pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub fn with_opacity(c: Color, opacity: f32) -> Color {
    c.with_alpha((c.a * opacity).clamp(0.0, 1.0))
}

pub fn fill_shaped(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    radius: f32,
    continuous: bool,
    color: Color,
) {
    if continuous {
        canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h, radius, color);
    } else {
        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, color);
    }
}

pub fn stroke_shaped(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    radius: f32,
    width: f32,
    continuous: bool,
    color: Color,
) {
    if continuous {
        canvas.stroke_continuous_rect(rect.x, rect.y, rect.w, rect.h, radius, width, color);
    } else {
        canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, width, color);
    }
}

/// Line height estimate matching Inter/Noto UI metrics.
pub fn line_height(px_size: f32) -> f32 {
    (px_size * 1.36).ceil()
}

/// Baseline offset inside a `line_h` box.
pub fn baseline_in(y: f32, box_h: f32, px_size: f32) -> f32 {
    y + box_h * 0.5 + px_size * 0.35
}

/// Word-wraps `text` into at most `max_lines` (eliding the final line when truncated).
pub fn wrap_text(
    fonts: &mut FontCache,
    text: &str,
    max_width: f32,
    px_size: f32,
    bold: bool,
    max_lines: Option<usize>,
    wrap_anywhere: bool,
) -> Vec<String> {
    if text.is_empty() || max_width <= 8.0 {
        return Vec::new();
    }
    let measure = |s: &str, f: &mut FontCache| -> f32 {
        if bold {
            f.measure_width_bold(s, px_size)
        } else {
            f.measure_width(s, px_size)
        }
    };

    let mut lines = Vec::new();
    for para in text.split('\n') {
        if para.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in para.split(' ') {
            if current.is_empty() {
                if measure(word, fonts) <= max_width || !wrap_anywhere {
                    current.push_str(word);
                } else {
                    for ch in word.chars() {
                        let mut next = current.clone();
                        next.push(ch);
                        if !current.is_empty() && measure(&next, fonts) > max_width {
                            lines.push(std::mem::take(&mut current));
                        }
                        current.push(ch);
                    }
                }
            } else {
                let candidate = format!("{current} {word}");
                if measure(&candidate, fonts) <= max_width {
                    current = candidate;
                } else {
                    lines.push(std::mem::take(&mut current));
                    if measure(word, fonts) <= max_width || !wrap_anywhere {
                        current.push_str(word);
                    } else {
                        for ch in word.chars() {
                            let mut next = current.clone();
                            next.push(ch);
                            if !current.is_empty() && measure(&next, fonts) > max_width {
                                lines.push(std::mem::take(&mut current));
                            }
                            current.push(ch);
                        }
                    }
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }

    if let Some(limit) = max_lines {
        if lines.len() > limit && limit > 0 {
            let overflow = lines[limit - 1..].join(" ");
            lines.truncate(limit - 1);
            lines.push(fonts.elide_text(&overflow, max_width, px_size, bold));
        }
    }
    lines
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
}

#[allow(clippy::too_many_arguments)]
pub fn draw_wrapped_text(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    lines: &[String],
    rect: Rect,
    px_size: f32,
    bold: bool,
    align: TextAlign,
    color: Color,
) {
    let lh = line_height(px_size);
    for (idx, line) in lines.iter().enumerate() {
        let ly = rect.y + idx as f32 * lh;
        let tw = if bold {
            fonts.measure_width_bold(line, px_size)
        } else {
            fonts.measure_width(line, px_size)
        };
        let tx = match align {
            TextAlign::Left => rect.x,
            TextAlign::Center => rect.x + (rect.w - tw) * 0.5,
        };
        let by = baseline_in(ly, lh, px_size);
        if bold {
            canvas.draw_text_bold(fonts, line, tx, by, px_size, color);
        } else {
            canvas.draw_text(fonts, line, tx, by, px_size, color);
        }
    }
}

/// Measured header + content layout for a `Task` or `Hero` page matching `Page::layout()`.
#[derive(Debug, Clone)]
pub struct PageLayout {
    pub shows_icon: bool,
    pub icon_rect: Rect,
    pub title_lines: Vec<String>,
    pub title_rect: Rect,
    pub subtitle_lines: Vec<String>,
    pub subtitle_rect: Rect,
    pub content_rect: Rect,
}

#[allow(clippy::too_many_arguments)]
pub fn compute_page_layout(
    fonts: &mut FontCache,
    hero: bool,
    icon_size: Option<(f32, f32)>,
    title: &str,
    subtitle: &str,
    content_width: f32,
    content_height: f32,
    dx: f32,
) -> PageLayout {
    let icon_gap = if hero { 24.0 } else { 16.0 };
    let title_gap = if hero { 8.0 } else { 4.0 };
    let title_px = if hero { 32.0 } else { 28.0 };
    let subtitle_px = 14.0;
    let bottom = (WINDOW_HEIGHT - FOOTER_HEIGHT).max(0.0);
    let available = (WINDOW_WIDTH - 2.0 * WINDOW_MARGIN).max(0.0);
    let cw = content_width.min(available);

    let mut shows_icon = icon_size.is_some();
    let (iw, ih) = icon_size.unwrap_or((0.0, 0.0));

    let measure = |fonts: &mut FontCache, col: f32, with_icon: bool| {
        let col_w = col.min(available);
        let t_lines = wrap_text(fonts, title, col_w, title_px, true, None, false);
        let t_h = (t_lines.len().max(1) as f32) * line_height(title_px);
        let s_lines = if subtitle.is_empty() {
            Vec::new()
        } else {
            wrap_text(fonts, subtitle, col_w, subtitle_px, false, None, false)
        };
        let s_h = (s_lines.len() as f32) * line_height(subtitle_px);
        let mut header = t_h;
        if with_icon {
            header += ih + icon_gap;
        }
        if s_h > 0.0 {
            header += title_gap + s_h;
        }
        (col_w, t_lines, t_h, s_lines, s_h, header)
    };

    let (mut col_w, mut t_lines, mut t_h, mut s_lines, mut s_h, mut header) =
        measure(fonts, CONTENT_WIDTH, shows_icon);
    if t_lines.len() > 1 || s_lines.len() > 1 {
        let widened = measure(fonts, WIDE_COLUMN_WIDTH, shows_icon);
        col_w = widened.0;
        t_lines = widened.1;
        t_h = widened.2;
        s_lines = widened.3;
        s_h = widened.4;
        header = widened.5;
    }

    let below = if content_height > 0.0 {
        CONTENT_GAP + content_height
    } else {
        0.0
    };
    if TOP_MARGIN + header + below > bottom && shows_icon {
        shows_icon = false;
        let shrunk = measure(fonts, col_w, false);
        t_lines = shrunk.1;
        t_h = shrunk.2;
        s_lines = shrunk.3;
        s_h = shrunk.4;
        header = shrunk.5;
    }

    let left = ((WINDOW_WIDTH - col_w) * 0.5).round() + dx;
    let mut y = if hero {
        TOP_MARGIN.max(((bottom - (header + below)) * 0.5).round())
    } else {
        TOP_MARGIN
    };

    let icon_rect = if shows_icon {
        let r = Rect::new(((WINDOW_WIDTH - iw) * 0.5).round() + dx, y, iw, ih);
        y += ih + icon_gap;
        r
    } else {
        Rect::new(0.0, 0.0, 0.0, 0.0)
    };

    let title_rect = Rect::new(left, y, col_w, t_h);
    y += t_h;

    let subtitle_rect = if s_h > 0.0 {
        y += title_gap;
        let r = Rect::new(left, y, col_w, s_h);
        y += s_h;
        r
    } else {
        Rect::new(0.0, 0.0, 0.0, 0.0)
    };

    if content_height > 0.0 {
        y += CONTENT_GAP;
    }
    if !hero {
        y += (((bottom - y) - content_height) * 0.5).max(0.0).round();
    }
    let content_rect = Rect::new(
        ((WINDOW_WIDTH - cw) * 0.5).round() + dx,
        y,
        cw,
        content_height,
    );

    PageLayout {
        shows_icon,
        icon_rect,
        title_lines: t_lines,
        title_rect,
        subtitle_lines: s_lines,
        subtitle_rect,
        content_rect,
    }
}

/// Draws a flat pill-shaped dialog button.
#[allow(clippy::too_many_arguments)]
pub fn draw_dialog_button(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    colors: &InstallerColors,
    rect: Rect,
    label: &str,
    primary: bool,
    destructive: bool,
    enabled: bool,
    hovered: bool,
    pressed: bool,
) {
    let alpha = if enabled { 1.0 } else { 0.5 };
    let radius = rect.h * 0.5;
    let active_press = enabled && pressed;
    let active_hover = enabled && hovered;

    let bg = if destructive {
        let base = colors.dialog_btn_destructive;
        if active_press {
            colors.pressed_accent(base)
        } else if active_hover {
            lerp_color(base, Color::from_rgb_hex(0xFFFFFF), if colors.dark { 0.06 } else { 0.04 })
        } else {
            base
        }
    } else if primary {
        let base = colors.highlight;
        if active_press {
            colors.pressed_accent(base)
        } else if active_hover {
            lerp_color(base, Color::from_rgb_hex(0xFFFFFF), if colors.dark { 0.06 } else { 0.04 })
        } else {
            base
        }
    } else if active_press {
        colors.dialog_btn_pressed
    } else if active_hover {
        let base = if colors.dark {
            Color::from_rgb_hex(0xFFFFFF)
        } else {
            Color::from_rgb_hex(0x000000)
        };
        base.with_alpha(0.11)
    } else {
        colors.dialog_btn_bg
    };

    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, with_opacity(bg, alpha));

    let fg = if destructive || primary {
        Color::from_rgb_hex(0xFFFFFF)
    } else {
        colors.dialog_btn_text
    };
    let elided = fonts.elide_text(label, (rect.w - 16.0).max(16.0), 13.0, false);
    let tw = fonts.measure_width(&elided, 13.0);
    let tx = rect.x + (rect.w - tw) * 0.5;
    let ty = baseline_in(rect.y, rect.h, 13.0);
    canvas.draw_text(fonts, &elided, tx, ty, 13.0, with_opacity(fg, alpha));
}

pub fn dialog_button_width(fonts: &mut FontCache, label: &str, min_w: f32) -> f32 {
    (fonts.measure_width(label, 13.0) + 32.0).ceil().max(min_w)
}

/// Draws a rounded `Card` surface (`cardColor()` + optional row separator hairlines).
pub fn draw_card(
    canvas: &mut Canvas<'_>,
    colors: &InstallerColors,
    rect: Rect,
    row_separator_h: Option<f32>,
    opacity: f32,
) {
    fill_shaped(
        canvas,
        rect,
        CARD_RADIUS,
        colors.continuous_corners,
        with_opacity(colors.card_bg, opacity),
    );
    if let Some(step) = row_separator_h {
        let mut y = step;
        while y + 1.0 < rect.h {
            canvas.fill_rounded_rect(
                rect.x + CARD_PADDING,
                rect.y + y - 1.0,
                (rect.w - 2.0 * CARD_PADDING).max(0.0),
                1.0,
                0.0,
                with_opacity(colors.separator, opacity),
            );
            y += step;
        }
    }
}

/// Draws one selectable choice row inside a scrollable card.
#[allow(clippy::too_many_arguments)]
pub fn draw_choice_row(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    assets: &mut AssetCache,
    colors: &InstallerColors,
    card_rect: Rect,
    row_rect: Rect,
    icon_name: Option<&str>,
    title: &str,
    detail: Option<&str>,
    selected: bool,
    enabled: bool,
    pressed: bool,
    separator: bool,
    opacity: f32,
) {
    let eff_op = opacity * if enabled { 1.0 } else { 0.5 };
    if pressed && enabled {
        let press_col = colors
            .text
            .with_alpha(if colors.dark { 0.05 } else { 0.15 });
        canvas.fill_rect_clipped_rounded(
            row_rect.x,
            row_rect.y,
            row_rect.w,
            row_rect.h,
            card_rect.x,
            card_rect.y,
            card_rect.w,
            card_rect.h,
            CARD_RADIUS,
            colors.continuous_corners,
            with_opacity(press_col, eff_op),
        );
    } else if separator {
        let sep_left = if icon_name.is_some() {
            CARD_PADDING + SUMMARY_PICTURE_SIZE + ROW_PICTURE_GAP
        } else {
            CARD_PADDING
        };
        canvas.fill_rounded_rect(
            row_rect.x + sep_left,
            row_rect.y + row_rect.h - 1.0,
            (row_rect.w - CARD_PADDING - sep_left).max(0.0),
            1.0,
            0.0,
            with_opacity(colors.separator, eff_op),
        );
    }

    if let Some(name) = icon_name {
        if let Some(img) = assets.theme_icon(name, SUMMARY_PICTURE_SIZE as i32) {
            let iy = row_rect.y + ((row_rect.h - SUMMARY_PICTURE_SIZE) * 0.5).round();
            canvas.blit_premul_bgra(
                row_rect.x + CARD_PADDING,
                iy,
                SUMMARY_PICTURE_SIZE,
                SUMMARY_PICTURE_SIZE,
                &img,
                eff_op,
            );
        }
    }

    let check_left = row_rect.x + row_rect.w - CARD_PADDING + CHECK_OVERHANG - CHECK_SIZE;
    if selected {
        if let Some(chk) = assets.tinted_glyph("check", CHECK_SIZE as i32, colors.highlight) {
            let cy = row_rect.y + ((row_rect.h - CHECK_SIZE) * 0.5).round();
            canvas.blit_premul_bgra(check_left, cy, CHECK_SIZE, CHECK_SIZE, chk, eff_op);
        }
    }

    let left = row_rect.x
        + if icon_name.is_some() {
            CARD_PADDING + SUMMARY_PICTURE_SIZE + ROW_PICTURE_GAP
        } else {
            CARD_PADDING
        };
    let text_w = (check_left - CHECK_GAP - left).max(16.0);
    let has_detail = detail.is_some_and(|d| !d.is_empty());

    if !has_detail {
        let elided = fonts.elide_text(title, text_w, 14.0, false);
        let by = baseline_in(row_rect.y, row_rect.h, 14.0);
        canvas.draw_text(
            fonts,
            &elided,
            left,
            by,
            14.0,
            with_opacity(colors.text, eff_op),
        );
    } else {
        let det = detail.unwrap_or("");
        let th = line_height(14.0);
        let dh = line_height(12.0);
        let top = row_rect.y + ((row_rect.h - (th + ROW_TEXT_GAP + dh)) * 0.5).round();
        let elided_t = fonts.elide_text(title, text_w, 14.0, true);
        let elided_d = fonts.elide_text(det, text_w, 12.0, false);
        canvas.draw_text_bold(
            fonts,
            &elided_t,
            left,
            baseline_in(top, th, 14.0),
            14.0,
            with_opacity(colors.text, eff_op),
        );
        canvas.draw_text(
            fonts,
            &elided_d,
            left,
            baseline_in(top + th + ROW_TEXT_GAP, dh, 12.0),
            12.0,
            with_opacity(colors.disabled_text, eff_op),
        );
    }
}

/// Draws a circular account avatar image (with hover/press overlay and optional selection ring).
#[allow(clippy::too_many_arguments)]
pub fn draw_account_picture(
    canvas: &mut Canvas<'_>,
    assets: &mut AssetCache,
    colors: &InstallerColors,
    rect: Rect,
    path: Option<&Path>,
    interactive: bool,
    hovered: bool,
    pressed: bool,
    selected: bool,
    opacity: f32,
) {
    let radius = rect.w.min(rect.h) * 0.5;
    let cx = rect.x + rect.w * 0.5;
    let cy = rect.y + rect.h * 0.5;

    let drew_img = if let Some(p) = path {
        if let Some(img) = assets.avatar(p, rect.w.round() as i32) {
            if opacity >= 0.99 {
                canvas.fill_image_circle(cx, cy, radius, img);
            } else {
                canvas.fill_image_rounded(rect.x, rect.y, rect.w, rect.h, radius, img, opacity);
            }
            true
        } else {
            false
        }
    } else {
        false
    };
    if !drew_img {
        if let Some(img) = assets.theme_icon("preferences-desktop-user", rect.w.round() as i32) {
            canvas.blit_premul_bgra(rect.x, rect.y, rect.w, rect.h, &img, opacity);
        } else {
            canvas.fill_circle(
                cx,
                cy,
                radius,
                with_opacity(colors.text.with_alpha(0.08), opacity),
            );
        }
    }
    if interactive && (pressed || hovered) {
        let a = if pressed { 0.20 } else { 0.10 };
        canvas.fill_circle(
            cx,
            cy,
            radius,
            with_opacity(Color::from_rgb_hex(0x000000).with_alpha(a), opacity),
        );
    }
    if selected {
        canvas.stroke_circle(
            cx,
            cy,
            radius + 3.0,
            2.0,
            with_opacity(colors.highlight, opacity),
        );
    }
}

/// Draws a pill-shaped search input field with search and clear glyphs.
#[allow(clippy::too_many_arguments)]
pub fn draw_search_field(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    colors: &InstallerColors,
    rect: Rect,
    text: &str,
    placeholder: &str,
    focused: bool,
    opacity: f32,
) {
    let radius = rect.h * 0.5;
    canvas.fill_rounded_rect(
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        radius,
        with_opacity(colors.card_bg, opacity),
    );
    if focused {
        canvas.stroke_rounded_rect(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            radius,
            1.2,
            with_opacity(colors.highlight, opacity),
        );
        canvas.stroke_rounded_rect(
            rect.x - 2.0,
            rect.y - 2.0,
            rect.w + 4.0,
            rect.h + 4.0,
            radius + 2.0,
            2.0,
            with_opacity(colors.highlight.with_alpha(0.25), opacity),
        );
    }

    draw_glyph_icon(
        canvas,
        rect.x + 17.0,
        rect.y + rect.h * 0.5,
        14.0,
        IconKind::Search,
        with_opacity(colors.disabled_text, opacity),
    );
    if !text.is_empty() {
        draw_glyph_icon(
            canvas,
            rect.x + rect.w - 17.0,
            rect.y + rect.h * 0.5,
            14.0,
            IconKind::Clear,
            with_opacity(colors.disabled_text, opacity),
        );
    }

    let text_x = rect.x + 34.0;
    let right_pad = if text.is_empty() { 14.0 } else { 34.0 };
    let max_w = (rect.w - (text_x - rect.x) - right_pad).max(16.0);
    let by = baseline_in(rect.y, rect.h, 13.5);
    if text.is_empty() {
        let elided = fonts.elide_text(placeholder, max_w, 13.5, false);
        canvas.draw_text(
            fonts,
            &elided,
            text_x,
            by,
            13.5,
            with_opacity(colors.placeholder, opacity),
        );
        if focused {
            canvas.fill_rounded_rect(
                text_x,
                rect.y + 9.0,
                1.5,
                rect.h - 18.0,
                0.75,
                with_opacity(colors.highlight, opacity),
            );
        }
    } else {
        let visible = tail_fit_text(fonts, text, max_w, 13.5);
        canvas.draw_text(
            fonts,
            &visible,
            text_x,
            by,
            13.5,
            with_opacity(colors.text, opacity),
        );
        if focused {
            let cx = text_x + fonts.measure_width(&visible, 13.5) + 1.0;
            canvas.fill_rounded_rect(
                cx.min(rect.x + rect.w - right_pad),
                rect.y + 9.0,
                1.5,
                rect.h - 18.0,
                0.75,
                with_opacity(colors.highlight, opacity),
            );
        }
    }
}

/// Draws a borderless inline text field used inside the account form card.
#[allow(clippy::too_many_arguments)]
pub fn draw_borderless_field(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    colors: &InstallerColors,
    rect: Rect,
    display_text: &str,
    placeholder: &str,
    focused: bool,
    opacity: f32,
) {
    let max_w = rect.w.max(12.0);
    let by = baseline_in(rect.y, rect.h, 14.0);
    if display_text.is_empty() {
        let elided = fonts.elide_text(placeholder, max_w, 14.0, false);
        canvas.draw_text(
            fonts,
            &elided,
            rect.x,
            by,
            14.0,
            with_opacity(colors.placeholder, opacity),
        );
        if focused {
            canvas.fill_rounded_rect(
                rect.x,
                rect.y + 9.0,
                1.5,
                rect.h - 18.0,
                0.75,
                with_opacity(colors.highlight, opacity),
            );
        }
    } else {
        let visible = tail_fit_text(fonts, display_text, max_w - 3.0, 14.0);
        canvas.draw_text(
            fonts,
            &visible,
            rect.x,
            by,
            14.0,
            with_opacity(colors.text, opacity),
        );
        if focused {
            let cx = rect.x + fonts.measure_width(&visible, 14.0) + 1.0;
            canvas.fill_rounded_rect(
                cx.min(rect.x + max_w - 2.0),
                rect.y + 9.0,
                1.5,
                rect.h - 18.0,
                0.75,
                with_opacity(colors.highlight, opacity),
            );
        }
    }
}

/// Keeps the trailing portion of text visible inside single-line input fields.
pub fn tail_fit_text(fonts: &mut FontCache, text: &str, max_w: f32, px: f32) -> String {
    if fonts.measure_width(text, px) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut start = 0usize;
    while start < chars.len() {
        let slice: String = chars[start..].iter().collect();
        if fonts.measure_width(&slice, px) <= max_w {
            return slice;
        }
        start += 1;
    }
    String::new()
}

/// Computes the height of a summary callout box for `width`.
pub fn callout_height(fonts: &mut FontCache, text: &str, width: f32, warning: bool) -> f32 {
    let left = if warning {
        CALLOUT_PADDING + CALLOUT_SIGN + CALLOUT_SIGN_GAP
    } else {
        0.0
    };
    let right = if warning { CALLOUT_PADDING } else { 0.0 };
    let text_w = (width - left - right).max(16.0);
    let lines = wrap_text(fonts, text, text_w, 12.0, false, None, false);
    let text_h = (lines.len().max(1) as f32) * line_height(12.0);
    text_h + 2.0 * CALLOUT_VERTICAL
}

/// Draws `Callout` (red warning box with triangle icon, or centered muted text).
#[allow(clippy::too_many_arguments)]
pub fn draw_callout(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    assets: &mut AssetCache,
    colors: &InstallerColors,
    rect: Rect,
    text: &str,
    warning: bool,
    opacity: f32,
) {
    if warning {
        let tint = colors
            .accent_red
            .with_alpha(if colors.dark { 0.20 } else { 0.12 });
        fill_shaped(
            canvas,
            rect,
            CARD_RADIUS,
            colors.continuous_corners,
            with_opacity(tint, opacity),
        );
    }
    let left = if warning {
        CALLOUT_PADDING + CALLOUT_SIGN + CALLOUT_SIGN_GAP
    } else {
        0.0
    };
    let right = if warning { CALLOUT_PADDING } else { 0.0 };
    let text_w = (rect.w - left - right).max(16.0);
    let lines = wrap_text(fonts, text, text_w, 12.0, false, None, false);
    let lh = line_height(12.0);
    let text_h = (lines.len().max(1) as f32) * lh;
    let ty = rect.y + ((rect.h - text_h) * 0.5).round();

    if warning {
        if let Some(sign) = assets.tinted_glyph("warning", CALLOUT_SIGN as i32, colors.accent_red) {
            let sy = ty + ((lh - CALLOUT_SIGN) * 0.5).round();
            canvas.blit_premul_bgra(
                rect.x + CALLOUT_PADDING,
                sy,
                CALLOUT_SIGN,
                CALLOUT_SIGN,
                sign,
                opacity,
            );
        }
    }

    let col = if warning {
        colors.text
    } else {
        colors.disabled_text
    };
    draw_wrapped_text(
        canvas,
        fonts,
        &lines,
        Rect::new(rect.x + left, ty, text_w, text_h),
        12.0,
        false,
        if warning {
            TextAlign::Left
        } else {
            TextAlign::Center
        },
        with_opacity(col, opacity),
    );
}

/// Computes the wrapped height of one summary row for `width`.
pub fn summary_item_height(fonts: &mut FontCache, title: &str, detail: &str, width: f32) -> f32 {
    let left = CARD_PADDING + SUMMARY_PICTURE_SIZE + ROW_PICTURE_GAP;
    let text_w = (width - left - CARD_PADDING).max(16.0);
    let t_lines = wrap_text(fonts, title, text_w, 14.0, true, None, false);
    let d_lines = wrap_text(fonts, detail, text_w, 12.0, false, None, false);
    let one_line = line_height(14.0) + ROW_TEXT_GAP + line_height(12.0);
    let text_h = (t_lines.len().max(1) as f32) * line_height(14.0)
        + ROW_TEXT_GAP
        + (d_lines.len().max(1) as f32) * line_height(12.0);
    (SUMMARY_HEIGHT - one_line + text_h).max(SUMMARY_HEIGHT)
}

/// Draws a thin pill-shaped progress bar.
pub fn draw_progress_bar(
    canvas: &mut Canvas<'_>,
    colors: &InstallerColors,
    rect: Rect,
    value: f32,
    opacity: f32,
) {
    let r = rect.w.min(rect.h) * 0.5;
    canvas.fill_rounded_rect(
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        r,
        with_opacity(colors.alt_bg, opacity),
    );
    let v = value.clamp(0.0, 1.0);
    if v > 0.0 {
        let w = (rect.w * v).max(rect.h).min(rect.w);
        canvas.fill_rounded_rect(
            rect.x,
            rect.y,
            w,
            rect.h,
            r,
            with_opacity(colors.highlight, opacity),
        );
    }
}

/// Draws a `72×72` circular result badge with a white `32×32` glyph.
pub fn draw_badge(
    canvas: &mut Canvas<'_>,
    assets: &mut AssetCache,
    rect: Rect,
    glyph_kind: &str,
    bg: Color,
    opacity: f32,
) {
    let r = rect.w.min(rect.h) * 0.5;
    canvas.fill_circle(
        rect.x + rect.w * 0.5,
        rect.y + rect.h * 0.5,
        r,
        with_opacity(bg, opacity),
    );
    if let Some(glyph) =
        assets.tinted_glyph(glyph_kind, BADGE_GLYPH as i32, Color::from_rgb_hex(0xFFFFFF))
    {
        canvas.blit_premul_bgra(
            rect.x + ((rect.w - BADGE_GLYPH) * 0.5).round(),
            rect.y + ((rect.h - BADGE_GLYPH) * 0.5).round(),
            BADGE_GLYPH,
            BADGE_GLYPH,
            glyph,
            opacity,
        );
    }
}

/// Draws the outer rounded window surface (`SecondBackground`) + crisp edge ring.
pub fn draw_window_frame(canvas: &mut Canvas<'_>, colors: &InstallerColors, w: f32, h: f32) {
    let r = colors.window_radius;
    fill_shaped(
        canvas,
        Rect::new(0.0, 0.0, w, h),
        r,
        colors.continuous_corners,
        colors.window_bg,
    );
}

/// Draws the window's top border highlight & outer hairline after content so edges stay crisp.
pub fn draw_window_border(canvas: &mut Canvas<'_>, colors: &InstallerColors, w: f32, h: f32) {
    let r = colors.window_radius;
    let outer = if colors.dark {
        Color::from_rgba8(0, 0, 0, 178)
    } else {
        Color::from_rgba8(0, 0, 0, 28)
    };
    let inner = Color::from_rgba8(255, 255, 255, if colors.dark { 51 } else { 38 });
    stroke_shaped(
        canvas,
        Rect::new(1.0, 1.0, (w - 2.0).max(1.0), (h - 2.0).max(1.0)),
        (r - 1.0).max(0.0),
        1.0,
        colors.continuous_corners,
        inner,
    );
    stroke_shaped(
        canvas,
        Rect::new(0.0, 0.0, w, h),
        r,
        1.0,
        colors.continuous_corners,
        outer,
    );
}

/// Color assigned to each partition bar segment and list swatch by mount point.
pub fn partition_color(colors: &InstallerColors, mount_point: Option<&str>) -> Color {
    match mount_point {
        None => colors
            .text
            .with_alpha(if colors.dark { 0.16 } else { 0.08 }),
        Some("/") => colors.highlight,
        Some("/home") => colors.accent_green,
        Some("/boot/efi") => colors.accent_orange,
        Some("swap") => colors.accent_purple,
        Some(mp) if !mp.is_empty() => colors.accent_pink,
        Some(_) => Color::from_rgb_hex(0x9AA3B2),
    }
}
