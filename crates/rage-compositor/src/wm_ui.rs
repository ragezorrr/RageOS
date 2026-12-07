//! Pure-Rust Liquid Glass overlays for window switching, overview/workspaces,
//! clipboard history, unresponsive-client prompts, confirmation dialogs, and modals.

use std::sync::OnceLock;
use std::time::Instant;

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    draw_animated_switch, draw_desktop_app_icon, draw_glyph_icon, draw_radial_spinner,
    load_image_file, Canvas, FontCache, IconKind, PremulImage, Rect, UiInteraction,
};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::Transform,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherEntry {
    pub window_key: u64,
    pub title: String,
    pub app_id: Option<String>,
    pub icon: Option<String>,
    pub minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewCard {
    pub window_key: u64,
    pub title: String,
    pub app_name: String,
    pub app_id: Option<String>,
    pub icon: Option<String>,
    pub minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub text: String,
    pub preview: String,
    pub char_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotRespondingState {
    pub window_key: u64,
    pub pid: Option<i32>,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotCorner {
    TopLeft,
    BottomRight,
}

#[derive(Debug, Clone)]
pub struct SwitcherLayout {
    pub panel_rect: Rect,
    pub card_rects: Vec<Rect>,
    pub start_idx: usize,
}

impl SwitcherLayout {
    pub fn compute(output_w: f32, output_h: f32, total: usize, selected: usize) -> Self {
        let visible = total.clamp(1, 8);
        let max_w = (output_w - 48.0).max(220.0);
        let gap = 12.0;
        let pad_x = 20.0;
        let card_w = ((max_w - pad_x * 2.0 - gap * (visible.saturating_sub(1) as f32)) / visible as f32)
            .clamp(76.0, 108.0);
        let card_h = 112.0;
        let panel_w = (visible as f32 * card_w
            + visible.saturating_sub(1) as f32 * gap
            + pad_x * 2.0)
            .min(max_w);
        let panel_h = 166.0;
        let px = ((output_w - panel_w) * 0.5).max(16.0);
        let py = ((output_h - panel_h) * 0.44).max(40.0);

        let start_idx = if total > visible && selected >= visible {
            (selected + 1 - visible).min(total - visible)
        } else {
            0
        };
        let mut card_rects = Vec::with_capacity(visible);
        if total > 0 {
            for i in 0..visible.min(total - start_idx) {
                card_rects.push(Rect::new(
                    px + pad_x + i as f32 * (card_w + gap),
                    py + 16.0,
                    card_w,
                    card_h,
                ));
            }
        }
        Self {
            panel_rect: Rect::new(px, py, panel_w, panel_h),
            card_rects,
            start_idx,
        }
    }
}

pub fn render_switcher_buffer(
    output_w: f32,
    output_h: f32,
    entries: &[SwitcherEntry],
    selected: usize,
    hovered_idx: Option<usize>,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let layout = SwitcherLayout::compute(output_w, output_h, entries.len(), selected);
    let r = layout.panel_rect;
    let w = r.w.round().max(1.0) as i32;
    let h = r.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let accent = palette.accent;

    for (vis_i, card) in layout.card_rects.iter().enumerate() {
        let entry_idx = layout.start_idx + vis_i;
        let Some(entry) = entries.get(entry_idx) else {
            continue;
        };
        let lx = card.x - r.x;
        let ly = card.y - r.y;
        let is_sel = entry_idx == selected;
        let is_hov = hovered_idx == Some(entry_idx);
        if is_sel {
            canvas.fill_continuous_rect(lx, ly, card.w, card.h, 14.0, accent.with_alpha(0.26));
            canvas.stroke_continuous_rect(lx, ly, card.w, card.h, 14.0, 1.5, accent.with_alpha(0.92));
        } else if is_hov {
            canvas.fill_continuous_rect(lx, ly, card.w, card.h, 14.0, palette.control_hover);
        }

        let icon_sz = 54.0;
        let ix = lx + (card.w - icon_sz) * 0.5;
        let iy = ly + 12.0;
        let label_fallback = entry
            .app_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&entry.title);
        draw_desktop_app_icon(
            &mut canvas,
            Rect::new(ix, iy, icon_sz, icon_sz),
            entry.icon.as_deref(),
            entry.app_id.as_deref().unwrap_or(""),
            label_fallback,
        );

        let short_lbl = fonts.elide_text(label_fallback, card.w - 10.0, 11.5, is_sel);
        let lw = fonts.measure_width(&short_lbl, 11.5);
        canvas.draw_text(
            fonts,
            &short_lbl,
            lx + (card.w - lw) * 0.5,
            iy + icon_sz + 18.0,
            11.5,
            if entry.minimized { palette.text_muted } else { palette.text_primary },
        );
    }

    if let Some(sel_entry) = entries.get(selected) {
        let title = fonts.elide_text(&sel_entry.title, w as f32 - 36.0, 12.5, true);
        let tw = fonts.measure_width_bold(&title, 12.5);
        canvas.draw_text_bold(
            fonts,
            &title,
            ((w as f32 - tw) * 0.5).max(16.0),
            h as f32 - 14.0,
            12.5,
            palette.text_primary,
        );
    }

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (r, buf)
}

#[derive(Debug, Clone)]
pub struct OverviewLayout {
    pub workspace_pills: Vec<Rect>,
    pub cards: Vec<(Rect, Rect)>,
}

impl OverviewLayout {
    pub fn compute(output_w: f32, output_h: f32, workspace_count: usize, card_count: usize) -> Self {
        let ws_n = workspace_count.max(1);
        let pill_w = ((output_w - 64.0) / ws_n as f32).clamp(96.0, 134.0);
        let pill_h = 34.0;
        let ws_gap = 12.0;
        let strip_w = ws_n as f32 * pill_w + (ws_n.saturating_sub(1) as f32) * ws_gap;
        let sx = ((output_w - strip_w) * 0.5).max(16.0);
        let sy = 50.0;
        let workspace_pills = (0..ws_n)
            .map(|i| Rect::new(sx + i as f32 * (pill_w + ws_gap), sy, pill_w, pill_h))
            .collect();

        let mut cards = Vec::with_capacity(card_count);
        if card_count > 0 {
            let cols = match card_count {
                1 => 1,
                2 => 2,
                3..=6 => 3,
                _ => 4,
            }
            .min(if output_w < 860.0 { 2 } else { 4 });
            let rows = card_count.div_ceil(cols).max(1);
            let grid_x0 = 44.0;
            let grid_y0 = sy + pill_h + 28.0;
            let avail_w = (output_w - grid_x0 * 2.0).max(240.0);
            let avail_h = (output_h - grid_y0 - 44.0).max(160.0);
            let gap = 18.0;
            let cell_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32)
                .clamp(160.0, 320.0);
            let cell_h = ((avail_h - gap * (rows.saturating_sub(1) as f32)) / rows as f32)
                .clamp(124.0, 220.0);
            let total_w = cols as f32 * cell_w + (cols.saturating_sub(1) as f32) * gap;
            let total_h = rows as f32 * cell_h + (rows.saturating_sub(1) as f32) * gap;
            let start_x = ((output_w - total_w) * 0.5).max(16.0);
            let start_y = grid_y0 + ((avail_h - total_h) * 0.35).max(0.0);

            for idx in 0..card_count {
                let r = idx / cols;
                let c = idx % cols;
                let x = start_x + c as f32 * (cell_w + gap);
                let y = start_y + r as f32 * (cell_h + gap);
                let rect = Rect::new(x, y, cell_w, cell_h);
                let close_btn = Rect::new(x + cell_w - 30.0, y + 6.0, 22.0, 22.0);
                cards.push((rect, close_btn));
            }
        }

        Self {
            workspace_pills,
            cards,
        }
    }

    pub fn hover_target(&self, px: f32, py: f32) -> Option<usize> {
        for (ws, pill) in self.workspace_pills.iter().enumerate() {
            if pill.contains(px, py) {
                return Some(1 + ws);
            }
        }
        for (idx, (card, close_btn)) in self.cards.iter().enumerate() {
            if close_btn.contains(px, py) {
                return Some(1000 + idx);
            }
            if card.contains(px, py) {
                return Some(100 + idx);
            }
        }
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_overview_buffer(
    output_w: f32,
    output_h: f32,
    active_ws: usize,
    ws_counts: &[usize],
    cards: &[OverviewCard],
    selected_idx: Option<usize>,
    hovered_target: Option<usize>,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let w = output_w.round().max(1.0) as i32;
    let h = output_h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let accent = palette.accent;
    let white = rage_theme::Color::from_rgb_hex(0xFFFFFF);
    let layout = OverviewLayout::compute(output_w, output_h, ws_counts.len().max(1), cards.len());

    // Workspace selector strip
    for (ws, pill) in layout.workspace_pills.iter().enumerate() {
        let active = ws == active_ws;
        let hov = hovered_target == Some(1 + ws);
        let fill = if active {
            accent.with_alpha(0.82)
        } else if hov {
            white.with_alpha(0.24)
        } else {
            white.with_alpha(0.14)
        };
        canvas.fill_continuous_rect(pill.x, pill.y, pill.w, pill.h, 11.0, fill);
        canvas.stroke_continuous_rect(
            pill.x,
            pill.y,
            pill.w,
            pill.h,
            11.0,
            1.0,
            white.with_alpha(if active { 0.55 } else { 0.24 }),
        );
        let cnt = ws_counts.get(ws).copied().unwrap_or(0);
        let label = if cnt > 0 {
            format!("Desktop {} ({})", ws + 1, cnt)
        } else {
            format!("Desktop {}", ws + 1)
        };
        let lw = fonts.measure_width_bold(&label, 12.5);
        canvas.draw_text_bold(
            fonts,
            &label,
            pill.x + (pill.w - lw) * 0.5,
            pill.y + 21.5,
            12.5,
            white,
        );
    }

    if cards.is_empty() {
        let msg = format!("No open windows on Desktop {}", active_ws + 1);
        let mw = fonts.measure_width(&msg, 15.0);
        canvas.draw_text(
            fonts,
            &msg,
            (output_w - mw) * 0.5,
            output_h * 0.48,
            15.0,
            white.with_alpha(0.72),
        );
    } else {
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let card_bg = if is_dark {
            rage_theme::Color::from_rgba8(34, 38, 46, 206)
        } else {
            rage_theme::Color::from_rgba8(248, 250, 253, 218)
        };
        for (idx, ((card_r, close_r), item)) in layout.cards.iter().zip(cards.iter()).enumerate() {
            let is_sel = selected_idx == Some(idx);
            let hov_card = hovered_target == Some(100 + idx);
            let hov_close = hovered_target == Some(1000 + idx);

            canvas.fill_continuous_rect(card_r.x, card_r.y, card_r.w, card_r.h, 16.0, card_bg);
            let border = if is_sel || hov_card {
                accent.with_alpha(0.92)
            } else {
                palette.shell_border
            };
            canvas.stroke_continuous_rect(
                card_r.x,
                card_r.y,
                card_r.w,
                card_r.h,
                16.0,
                if is_sel || hov_card { 2.0 } else { 1.0 },
                border,
            );

            // Top card title strip
            let header = fonts.elide_text(&item.app_name, card_r.w - 48.0, 12.5, true);
            canvas.draw_text_bold(
                fonts,
                &header,
                card_r.x + 14.0,
                card_r.y + 21.5,
                12.5,
                palette.text_primary,
            );

            // Close button
            let close_bg = if hov_close {
                palette.destructive
            } else if hov_card {
                palette.control_hover
            } else {
                palette.control_bg
            };
            canvas.fill_circle(
                close_r.x + close_r.w * 0.5,
                close_r.y + close_r.h * 0.5,
                close_r.w * 0.5,
                close_bg,
            );
            draw_glyph_icon(
                &mut canvas,
                close_r.x + close_r.w * 0.5,
                close_r.y + close_r.h * 0.5,
                10.0,
                IconKind::Close,
                if hov_close { white } else { palette.text_primary },
            );

            // Centered app icon & window subtitle
            let icon_sz = 52.0;
            let ix = card_r.x + (card_r.w - icon_sz) * 0.5;
            let iy = card_r.y + (card_r.h - icon_sz) * 0.44;
            draw_desktop_app_icon(
                &mut canvas,
                Rect::new(ix, iy, icon_sz, icon_sz),
                item.icon.as_deref(),
                item.app_id.as_deref().unwrap_or(""),
                &item.app_name,
            );

            let sub = fonts.elide_text(&item.title, card_r.w - 24.0, 12.0, false);
            let sw = fonts.measure_width(&sub, 12.0);
            canvas.draw_text(
                fonts,
                &sub,
                card_r.x + (card_r.w - sw) * 0.5,
                card_r.y + card_r.h - 16.0,
                12.0,
                if item.minimized { palette.text_muted } else { palette.text_secondary },
            );
        }
    }

    let hint = "Esc: Close   ·   1–4 / Ctrl+Super+Left/Right: Switch Desktop";
    let hw = fonts.measure_width(hint, 12.0);
    canvas.draw_text(
        fonts,
        hint,
        ((output_w - hw) * 0.5).max(16.0),
        output_h - 18.0,
        12.0,
        white.with_alpha(0.62),
    );

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (Rect::new(0.0, 0.0, output_w, output_h), buf)
}

#[derive(Debug, Clone)]
pub struct ClipboardLayout {
    pub panel_rect: Rect,
    pub clear_btn: Rect,
    pub item_rects: Vec<Rect>,
}

impl ClipboardLayout {
    pub fn compute(output_w: f32, output_h: f32, item_count: usize) -> Self {
        let pw = (output_w - 32.0).clamp(260.0, 388.0);
        let visible = item_count.min(8);
        let rows_h = if visible == 0 {
            88.0
        } else {
            visible as f32 * 40.0 + (visible.saturating_sub(1) as f32) * 6.0
        };
        let ph = (rows_h + 68.0).min((output_h - 48.0).max(160.0));
        let px = ((output_w - pw) * 0.5).max(16.0);
        let py = ((output_h - ph) * 0.36).max(40.0);
        let clear_btn = Rect::new(px + pw - 74.0, py + 12.0, 58.0, 24.0);

        let mut item_rects = Vec::with_capacity(visible);
        for i in 0..visible {
            item_rects.push(Rect::new(px + 12.0, py + 50.0 + i as f32 * 46.0, pw - 24.0, 40.0));
        }

        Self {
            panel_rect: Rect::new(px, py, pw, ph),
            clear_btn,
            item_rects,
        }
    }
}

pub fn render_clipboard_buffer(
    output_w: f32,
    output_h: f32,
    entries: &[ClipboardEntry],
    selected: usize,
    hovered_target: Option<usize>,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let layout = ClipboardLayout::compute(output_w, output_h, entries.len());
    let r = layout.panel_rect;
    let w = r.w.round().max(1.0) as i32;
    let h = r.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let accent = palette.accent;

    canvas.draw_text_bold(fonts, "Clipboard History", 16.0, 29.0, 14.0, palette.text_primary);

    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let white = rage_theme::Color::from_rgb_hex(0xFFFFFF);
    let cr = layout.clear_btn;
    let clx = cr.x - r.x;
    let cly = cr.y - r.y;
    let clear_hov = hovered_target == Some(100);
    let clear_rad = cr.h * 0.5;
    let clear_bg = if is_dark {
        rage_theme::Color::from_rgba8(135, 135, 140, if clear_hov { 112 } else { 89 })
    } else if clear_hov {
        rage_theme::Color::from_rgba8(242, 242, 246, 196)
    } else {
        rage_theme::Color::from_rgba8(252, 252, 252, 168)
    };
    canvas.fill_rounded_rect(clx, cly, cr.w, cr.h, clear_rad, clear_bg);
    canvas.stroke_rounded_rect(
        clx,
        cly,
        cr.w,
        cr.h,
        clear_rad,
        0.75,
        rage_theme::Color::from_rgba8(0, 0, 0, if is_dark { 51 } else { 18 }),
    );
    canvas.stroke_rounded_rect(
        clx + 0.5,
        cly + 0.5,
        cr.w - 1.0,
        cr.h - 1.0,
        clear_rad - 0.5,
        0.75,
        white.with_alpha(if is_dark { 0.24 } else { 0.72 }),
    );
    let cw = fonts.measure_width("Clear", 12.0);
    canvas.draw_text(
        fonts,
        "Clear",
        clx + (cr.w - cw) * 0.5,
        cly + 16.0,
        12.0,
        palette.text_primary,
    );

    if entries.is_empty() {
        let empty = "Clipboard history is empty";
        let ew = fonts.measure_width(empty, 13.0);
        canvas.draw_text(
            fonts,
            empty,
            ((w as f32 - ew) * 0.5).max(16.0),
            98.0,
            13.0,
            palette.text_muted,
        );
    } else {
        for (idx, row_r) in layout.item_rects.iter().enumerate() {
            let Some(entry) = entries.get(idx) else {
                break;
            };
            let lx = row_r.x - r.x;
            let ly = row_r.y - r.y;
            let is_sel = idx == selected;
            let is_hov = hovered_target == Some(idx);
            let bg = if is_sel {
                accent.with_alpha(0.20)
            } else if is_hov {
                palette.control_hover
            } else {
                palette.control_bg
            };
            canvas.fill_continuous_rect(lx, ly, row_r.w, row_r.h, 10.0, bg);
            if is_sel {
                canvas.stroke_continuous_rect(lx, ly, row_r.w, row_r.h, 10.0, 1.2, accent.with_alpha(0.85));
            }
            let badge = format!("{} ch", entry.char_count);
            let bw = fonts.measure_width(&badge, 11.0);
            let text_max = (row_r.w - bw - 30.0).max(80.0);
            let line = fonts.elide_text(&entry.preview, text_max, 12.5, false);
            canvas.draw_text(fonts, &line, lx + 12.0, ly + 24.5, 12.5, palette.text_primary);
            canvas.draw_text(
                fonts,
                &badge,
                lx + row_r.w - bw - 10.0,
                ly + 24.0,
                11.0,
                palette.text_muted,
            );
        }
    }

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (r, buf)
}

#[derive(Debug, Clone)]
pub struct NotRespondingLayout {
    pub panel_rect: Rect,
    pub wait_btn: Rect,
    pub force_quit_btn: Rect,
}

impl NotRespondingLayout {
    pub fn compute(output_w: f32, output_h: f32) -> Self {
        let pw = (output_w - 32.0).clamp(280.0, 412.0);
        let ph = 172.0;
        let px = ((output_w - pw) * 0.5).max(16.0);
        let py = ((output_h - ph) * 0.40).max(40.0);
        let btn_w = ((pw - 52.0) * 0.5).max(100.0);
        let by = py + ph - 48.0;
        Self {
            panel_rect: Rect::new(px, py, pw, ph),
            wait_btn: Rect::new(px + 20.0, by, btn_w, 32.0),
            force_quit_btn: Rect::new(px + pw - 20.0 - btn_w, by, btn_w, 32.0),
        }
    }
}

pub fn render_not_responding_buffer(
    output_w: f32,
    output_h: f32,
    state: &NotRespondingState,
    hovered_btn: Option<u8>,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let layout = NotRespondingLayout::compute(output_w, output_h);
    let r = layout.panel_rect;
    let w = r.w.round().max(1.0) as i32;
    let h = r.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();

    let title_app = fonts.elide_text(&state.title, w as f32 - 140.0, 14.5, true);
    let heading = format!("\"{title_app}\" is not responding");
    canvas.draw_text_bold(fonts, &heading, 20.0, 38.0, 14.5, palette.text_primary);
    canvas.draw_text(
        fonts,
        "You can wait a bit longer or force close this application.",
        20.0,
        66.0,
        12.5,
        palette.text_secondary,
    );

    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let wr = layout.wait_btn;
    draw_frosted_action_pill(
        &mut canvas,
        fonts,
        Rect::new(wr.x - r.x, wr.y - r.y, wr.w, wr.h),
        "Wait",
        13.0,
        hovered_btn == Some(1),
        is_dark,
        palette.text_primary,
    );

    let fr = layout.force_quit_btn;
    draw_solid_action_pill(
        &mut canvas,
        fonts,
        Rect::new(fr.x - r.x, fr.y - r.y, fr.w, fr.h),
        "Force Quit",
        13.0,
        hovered_btn == Some(2),
        palette.destructive,
        true,
    );

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (r, buf)
}

#[allow(clippy::too_many_arguments)]
fn draw_frosted_action_pill(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    local: Rect,
    label: &str,
    font_size: f32,
    hovered: bool,
    is_dark: bool,
    text_color: Color,
) {
    let white = Color::from_rgb_hex(0xFFFFFF);
    let rad = local.h * 0.5;
    let bg = if is_dark {
        Color::from_rgba8(135, 135, 140, if hovered { 118 } else { 89 })
    } else if hovered {
        Color::from_rgba8(242, 242, 246, 206)
    } else {
        Color::from_rgba8(252, 252, 252, 168)
    };
    canvas.fill_rounded_rect(local.x, local.y, local.w, local.h, rad, bg);
    canvas.stroke_rounded_rect(
        local.x,
        local.y,
        local.w,
        local.h,
        rad,
        0.75,
        Color::from_rgba8(0, 0, 0, if is_dark { 51 } else { 18 }),
    );
    canvas.stroke_rounded_rect(
        local.x + 0.5,
        local.y + 0.5,
        local.w - 1.0,
        local.h - 1.0,
        (rad - 0.5).max(0.5),
        0.75,
        white.with_alpha(if is_dark { 0.24 } else { 0.72 }),
    );
    if !label.is_empty() {
        let lw = fonts.measure_width_bold(label, font_size);
        canvas.draw_text_bold(
            fonts,
            label,
            local.x + (local.w - lw) * 0.5,
            local.y + local.h * 0.5 + font_size * 0.36,
            font_size,
            text_color,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_solid_action_pill(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    local: Rect,
    label: &str,
    font_size: f32,
    hovered: bool,
    base_color: Color,
    enabled: bool,
) {
    let white = Color::from_rgb_hex(0xFFFFFF);
    let rad = local.h * 0.5;
    let fill = if !enabled {
        base_color.with_alpha(0.55)
    } else if hovered {
        base_color.with_alpha(0.90)
    } else {
        base_color
    };
    canvas.fill_rounded_rect(local.x, local.y, local.w, local.h, rad, fill);
    canvas.stroke_rounded_rect(
        local.x + 0.5,
        local.y + 0.5,
        local.w - 1.0,
        local.h - 1.0,
        (rad - 0.5).max(0.5),
        0.75,
        white.with_alpha(if enabled { 0.32 } else { 0.16 }),
    );
    let lw = fonts.measure_width_bold(label, font_size);
    canvas.draw_text_bold(
        fonts,
        label,
        local.x + (local.w - lw) * 0.5,
        local.y + local.h * 0.5 + font_size * 0.36,
        font_size,
        white.with_alpha(if enabled { 1.0 } else { 0.78 }),
    );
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
            split_at = i;
            break;
        }
    }
    if split_at == 0 {
        return (fonts.elide_text(text, max_w, size, false), String::new());
    }
    let rest = words[split_at..].join(" ");
    (l1, fonts.elide_text(&rest, max_w, size, false))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmDialogKind {
    Restart,
    PowerOff,
    Logout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDialogState {
    pub kind: ConfirmDialogKind,
}

impl ConfirmDialogState {
    pub fn title(&self) -> &'static str {
        match self.kind {
            ConfirmDialogKind::Restart => "Restart RageOS?",
            ConfirmDialogKind::PowerOff => "Shut Down RageOS?",
            ConfirmDialogKind::Logout => "Log Out?",
        }
    }

    pub fn description(&self) -> &'static str {
        match self.kind {
            ConfirmDialogKind::Restart => {
                "Your computer will restart now. Unsaved changes in open apps may be lost."
            }
            ConfirmDialogKind::PowerOff => {
                "Your computer will turn off now. Unsaved changes in open apps may be lost."
            }
            ConfirmDialogKind::Logout => {
                "You will be signed out of this session and open applications will close."
            }
        }
    }

    pub fn confirm_label(&self) -> &'static str {
        match self.kind {
            ConfirmDialogKind::Restart => "Restart",
            ConfirmDialogKind::PowerOff => "Shut Down",
            ConfirmDialogKind::Logout => "Log Out",
        }
    }

    pub fn is_destructive(&self) -> bool {
        matches!(self.kind, ConfirmDialogKind::PowerOff | ConfirmDialogKind::Logout)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ConfirmDialogLayout {
    pub panel_rect: Rect,
    pub cancel_btn: Rect,
    pub confirm_btn: Rect,
}

impl ConfirmDialogLayout {
    pub fn compute(output_w: f32, output_h: f32) -> Self {
        let pw = (output_w - 32.0).clamp(280.0, 324.0);
        let ph = 158.0;
        let px = ((output_w - pw) * 0.5).max(16.0);
        let py = ((output_h - ph) * 0.42).max(48.0);
        let pad = 20.0;
        let btn_h = 38.0;
        let gap = 10.0;
        let btn_w = ((pw - pad * 2.0 - gap) * 0.5).max(100.0);
        let by = py + ph - pad - btn_h;
        Self {
            panel_rect: Rect::new(px, py, pw, ph),
            cancel_btn: Rect::new(px + pad, by, btn_w, btn_h),
            confirm_btn: Rect::new(px + pw - pad - btn_w, by, btn_w, btn_h),
        }
    }
}

pub fn render_confirm_dialog_buffer(
    output_w: f32,
    output_h: f32,
    state: &ConfirmDialogState,
    hovered_btn: Option<u8>,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let layout = ConfirmDialogLayout::compute(output_w, output_h);
    let r = layout.panel_rect;
    let w = r.w.round().max(1.0) as i32;
    let h = r.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let white = Color::from_rgb_hex(0xFFFFFF);

    canvas.stroke_rounded_rect(
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        23.5,
        1.0,
        white.with_alpha(if is_dark { 0.16 } else { 0.42 }),
    );

    canvas.draw_text_bold(fonts, state.title(), 20.0, 36.0, 14.5, palette.text_primary);
    let (line1, line2) = wrap_two_lines(fonts, state.description(), w as f32 - 40.0, 12.5);
    canvas.draw_text(fonts, &line1, 20.0, 60.0, 12.5, palette.text_secondary);
    if !line2.is_empty() {
        canvas.draw_text(fonts, &line2, 20.0, 78.0, 12.5, palette.text_secondary);
    }

    let cr = layout.cancel_btn;
    draw_frosted_action_pill(
        &mut canvas,
        fonts,
        Rect::new(cr.x - r.x, cr.y - r.y, cr.w, cr.h),
        "Cancel",
        13.5,
        hovered_btn == Some(1),
        is_dark,
        palette.text_primary,
    );

    let ar = layout.confirm_btn;
    let action_col = if state.is_destructive() {
        palette.destructive
    } else {
        palette.accent
    };
    draw_solid_action_pill(
        &mut canvas,
        fonts,
        Rect::new(ar.x - r.x, ar.y - r.y, ar.w, ar.h),
        state.confirm_label(),
        13.5,
        hovered_btn == Some(2),
        action_col,
        true,
    );

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (r, buf)
}

#[derive(Debug, Clone)]
pub struct WifiPasswordState {
    pub ssid: String,
    pub security: String,
    pub password: String,
    pub show_password: bool,
    pub connecting: bool,
    pub error: Option<String>,
    pub shake_start: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
pub struct WifiModalLayout {
    pub panel_rect: Rect,
    pub close_btn: Rect,
    pub input_box: Rect,
    pub toggle_row: Rect,
    pub toggle_switch: Rect,
    pub cancel_btn: Rect,
    pub connect_btn: Rect,
}

impl WifiModalLayout {
    pub fn compute(output_w: f32, output_h: f32) -> Self {
        let pw = (output_w - 32.0).clamp(320.0, 456.0);
        let ph = 236.0;
        let px = ((output_w - pw) * 0.5).max(16.0);
        let py = ((output_h - ph) * 0.40).max(48.0);
        let pad = 22.0;
        let btn_h = 38.0;
        let gap = 10.0;
        let connect_w = 112.0;
        let cancel_w = 88.0;
        let by = py + ph - pad - btn_h;
        let connect_btn = Rect::new(px + pw - pad - connect_w, by, connect_w, btn_h);
        let cancel_btn = Rect::new(connect_btn.x - gap - cancel_w, by, cancel_w, btn_h);
        let toggle_row = Rect::new(px + pad, py + 132.0, pw - pad * 2.0, 28.0);
        let toggle_switch = Rect::new(
            toggle_row.x + toggle_row.w - 62.0,
            toggle_row.y + (toggle_row.h - 26.0) * 0.5,
            62.0,
            26.0,
        );
        Self {
            panel_rect: Rect::new(px, py, pw, ph),
            close_btn: Rect::new(px + pw - pad - 34.0, py + 16.0, 34.0, 34.0),
            input_box: Rect::new(px + pad, py + 80.0, pw - pad * 2.0, 40.0),
            toggle_row,
            toggle_switch,
            cancel_btn,
            connect_btn,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_wifi_modal_buffer(
    output_w: f32,
    output_h: f32,
    state: &WifiPasswordState,
    hovered_part: Option<u8>,
    caret_visible: bool,
    now: Instant,
    ui: &UiInteraction,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let layout = WifiModalLayout::compute(output_w, output_h);
    let r = layout.panel_rect;
    let w = r.w.round().max(1.0) as i32;
    let h = r.h.round().max(1.0) as i32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let white = Color::from_rgb_hex(0xFFFFFF);

    canvas.stroke_rounded_rect(
        0.5,
        0.5,
        w as f32 - 1.0,
        h as f32 - 1.0,
        25.5,
        1.0,
        white.with_alpha(if is_dark { 0.16 } else { 0.42 }),
    );

    let title_max = (w as f32 - 22.0 - 56.0).max(120.0);
    let title_text = fonts.elide_text(&format!("Join “{}”", state.ssid), title_max, 15.5, true);
    canvas.draw_text_bold(fonts, &title_text, 22.0, 39.0, 15.5, palette.text_primary);

    let cl = Rect::new(
        layout.close_btn.x - r.x,
        layout.close_btn.y - r.y,
        layout.close_btn.w,
        layout.close_btn.h,
    );
    draw_frosted_action_pill(
        &mut canvas,
        fonts,
        cl,
        "",
        13.0,
        hovered_part == Some(1),
        is_dark,
        palette.text_primary,
    );
    let cx = cl.x + cl.w * 0.5;
    let cy = cl.y + cl.h * 0.5;
    let arm = 5.0;
    let x_col = palette.text_primary.with_alpha(0.90);
    canvas.draw_line(cx - arm, cy - arm, cx + arm, cy + arm, 1.65, x_col);
    canvas.draw_line(cx - arm, cy + arm, cx + arm, cy - arm, 1.65, x_col);

    let (sub_text, sub_col) = if let Some(err) = &state.error {
        (fonts.elide_text(err, w as f32 - 44.0, 12.5, false), palette.destructive)
    } else {
        let sec = state.security.trim();
        let prompt = if sec.is_empty() || sec == "--" {
            "Enter Wi-Fi password".to_string()
        } else {
            format!("Enter password for {sec} network")
        };
        (fonts.elide_text(&prompt, w as f32 - 44.0, 12.5, false), palette.text_secondary)
    };
    canvas.draw_text(fonts, &sub_text, 22.0, 66.0, 12.5, sub_col);

    let shake_dx = state
        .shake_start
        .map(|s| {
            let t = now.saturating_duration_since(s).as_secs_f32();
            if t < 0.42 {
                (t * 42.0).sin() * 7.0 * (1.0 - t / 0.42)
            } else {
                0.0
            }
        })
        .unwrap_or(0.0);
    let ib = Rect::new(
        layout.input_box.x - r.x + shake_dx,
        layout.input_box.y - r.y,
        layout.input_box.w,
        layout.input_box.h,
    );
    let ib_r = ib.h * 0.5;
    let field_bg = if is_dark {
        Color::from_rgba8(255, 255, 255, 23)
    } else {
        Color::from_rgba8(255, 255, 255, 192)
    };
    let focus_ring = if state.error.is_some() {
        palette.destructive
    } else if is_dark {
        white.with_alpha(0.62)
    } else {
        palette.accent
    };
    canvas.fill_rounded_rect(ib.x, ib.y, ib.w, ib.h, ib_r, field_bg);
    canvas.stroke_rounded_rect(ib.x, ib.y, ib.w, ib.h, ib_r, 1.5, focus_ring);

    let caret_y = ib.y + 10.0;
    let caret_h = ib.h - 20.0;
    let text_x = ib.x + 16.0;
    let baseline_y = ib.y + ib.h * 0.5 + 13.5 * 0.36;
    if state.password.is_empty() {
        if caret_visible && !state.connecting {
            canvas.fill_rounded_rect(text_x, caret_y, 1.6, caret_h, 0.8, palette.text_primary);
        }
        canvas.draw_text(
            fonts,
            "Password",
            text_x + 3.0,
            baseline_y,
            13.5,
            palette.placeholder_text,
        );
    } else if state.show_password {
        let max_w = ib.w - 34.0;
        let chars: Vec<char> = state.password.chars().collect();
        let mut start = 0usize;
        let mut visible = state.password.as_str();
        while start < chars.len() && fonts.measure_width(visible, 13.5) > max_w {
            start += 1;
            let byte_off = state
                .password
                .char_indices()
                .nth(start)
                .map(|(i, _)| i)
                .unwrap_or(state.password.len());
            visible = &state.password[byte_off..];
        }
        canvas.draw_text(fonts, visible, text_x, baseline_y, 13.5, palette.text_primary);
        if caret_visible && !state.connecting {
            let tw = fonts.measure_width(visible, 13.5);
            canvas.fill_rounded_rect(
                text_x + tw + 1.5,
                caret_y,
                1.6,
                caret_h,
                0.8,
                palette.text_primary,
            );
        }
    } else {
        let max_dots = ((ib.w - 36.0) / 9.5).floor().max(1.0) as usize;
        let total = state.password.chars().count();
        let dots = total.min(max_dots);
        let mut dx = text_x + 3.0;
        for _ in 0..dots {
            canvas.fill_circle(dx, ib.y + ib.h * 0.5, 3.0, palette.text_primary);
            dx += 9.5;
        }
        if caret_visible && !state.connecting {
            canvas.fill_rounded_rect(dx - 3.0, caret_y, 1.6, caret_h, 0.8, palette.text_primary);
        }
    }

    let tr = layout.toggle_row;
    canvas.draw_text(
        fonts,
        "Show password",
        tr.x - r.x,
        (tr.y - r.y) + tr.h * 0.5 + 13.5 * 0.36,
        13.5,
        palette.text_primary,
    );
    let sw = Rect::new(
        layout.toggle_switch.x - r.x,
        layout.toggle_switch.y - r.y,
        layout.toggle_switch.w,
        layout.toggle_switch.h,
    );
    draw_animated_switch(
        &mut canvas,
        ui,
        "wifi_modal:show_pass",
        sw,
        state.show_password,
        is_dark,
        palette.accent,
        false,
    );

    let cancel_r = layout.cancel_btn;
    draw_frosted_action_pill(
        &mut canvas,
        fonts,
        Rect::new(cancel_r.x - r.x, cancel_r.y - r.y, cancel_r.w, cancel_r.h),
        "Cancel",
        13.5,
        hovered_part == Some(2),
        is_dark,
        palette.text_primary,
    );

    let conn_r = layout.connect_btn;
    let can_submit = !state.password.is_empty() && !state.connecting;
    let conn_label = if state.connecting { "Connecting..." } else { "Connect" };
    draw_solid_action_pill(
        &mut canvas,
        fonts,
        Rect::new(conn_r.x - r.x, conn_r.y - r.y, conn_r.w, conn_r.h),
        conn_label,
        13.5,
        hovered_part == Some(3),
        palette.accent,
        can_submit,
    );

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (r, buf)
}

#[derive(Debug, Clone)]
pub struct PowerSplashState {
    pub label: String,
    pub started_at: Instant,
}

fn load_plymouth_watermark() -> Option<&'static PremulImage> {
    static CACHE: OnceLock<Option<PremulImage>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            for path in [
                "/usr/share/plymouth/themes/rageos/watermark.png",
                "assets/plymouth/rageos/watermark.png",
            ] {
                if let Some(img) = load_image_file(std::path::Path::new(path), 0, 0, false) {
                    return Some(img);
                }
            }
            None
        })
        .as_ref()
}

/// Renders opaque `#0b0d12` ARGB8888 power/reboot splash pixels matching the Plymouth theme.
pub fn render_power_splash_pixels(
    w: i32,
    h: i32,
    state: &PowerSplashState,
    now: Instant,
    fonts: &mut FontCache,
) -> Vec<u8> {
    let w = w.max(1);
    let h = h.max(1);
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);
    let bg = Color::from_rgb_hex(0x0B0D12);
    let wf = w as f32;
    let hf = h as f32;
    canvas.fill_rounded_rect(0.0, 0.0, wf, hf, 0.0, bg);

    let cx = wf * 0.5;
    let mark_cy = hf * 0.42;
    if let Some(mark) = load_plymouth_watermark() {
        let mw = (mark.width as f32).min(wf * 0.65);
        let scale = mw / (mark.width.max(1) as f32);
        let mh = mark.height as f32 * scale;
        canvas.blit_premul_bgra(cx - mw * 0.5, mark_cy - mh * 0.5, mw, mh, mark, 1.0);
    } else {
        let blue = Color::from_rgb_hex(0x3385FF);
        let white = Color::from_rgb_hex(0xFFFFFF);
        canvas.fill_continuous_rect(cx - 42.0, mark_cy - 54.0, 84.0, 84.0, 22.0, blue);
        let rw = fonts.measure_width_bold("R", 46.0);
        canvas.draw_text_bold(fonts, "R", cx - rw * 0.5, mark_cy + 4.0, 46.0, white);
        let wm = "RageOS";
        let ww = fonts.measure_width_bold(wm, 20.0);
        canvas.draw_text_bold(fonts, wm, cx - ww * 0.5, mark_cy + 58.0, 20.0, white.with_alpha(0.92));
    }

    draw_radial_spinner(
        &mut canvas,
        cx,
        hf * 0.66,
        15.0,
        Color::from_rgb_hex(0x3385FF),
        now,
    );

    if !state.label.trim().is_empty() {
        let lw = fonts.measure_width(&state.label, 13.5);
        canvas.draw_text(
            fonts,
            &state.label,
            cx - lw * 0.5,
            hf * 0.74,
            13.5,
            Color::from_rgba8(224, 232, 244, 198),
        );
    }

    pixels
}

/// Renders an opaque fullscreen (`#0b0d12`) shutdown/reboot splash matching the Plymouth boot theme.
pub fn render_power_splash_buffer(
    output_w: f32,
    output_h: f32,
    state: &PowerSplashState,
    now: Instant,
    fonts: &mut FontCache,
) -> (Rect, MemoryRenderBuffer) {
    let w = output_w.round().max(1.0) as i32;
    let h = output_h.round().max(1.0) as i32;
    let pixels = render_power_splash_pixels(w, h, state, now, fonts);
    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (Rect::new(0.0, 0.0, w as f32, h as f32), buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wm_overlay_layouts_stay_within_screen_and_do_not_overlap() {
        let sw = SwitcherLayout::compute(1280.0, 800.0, 5, 2);
        assert!(sw.panel_rect.x >= 0.0 && sw.panel_rect.x + sw.panel_rect.w <= 1280.0);
        assert_eq!(sw.card_rects.len(), 5);
        for pair in sw.card_rects.windows(2) {
            assert!(pair[0].x + pair[0].w < pair[1].x);
        }

        let ov = OverviewLayout::compute(1280.0, 800.0, 4, 6);
        assert_eq!(ov.workspace_pills.len(), 4);
        assert_eq!(ov.cards.len(), 6);
        let (c0, close0) = ov.cards[0];
        assert_eq!(ov.hover_target(close0.x + 4.0, close0.y + 4.0), Some(1000));
        assert_eq!(ov.hover_target(c0.x + 20.0, c0.y + 40.0), Some(100));

        let cb = ClipboardLayout::compute(1280.0, 800.0, 4);
        assert_eq!(cb.item_rects.len(), 4);
        assert!(cb.clear_btn.y < cb.item_rects[0].y);

        let nr = NotRespondingLayout::compute(1280.0, 800.0);
        assert!(nr.wait_btn.x + nr.wait_btn.w < nr.force_quit_btn.x);

        let cd = ConfirmDialogLayout::compute(1280.0, 800.0);
        assert!(cd.cancel_btn.x + cd.cancel_btn.w < cd.confirm_btn.x);
        assert!(cd.confirm_btn.y + cd.confirm_btn.h < cd.panel_rect.y + cd.panel_rect.h);

        let wm = WifiModalLayout::compute(1280.0, 800.0);
        assert!(wm.close_btn.x > wm.panel_rect.x + wm.panel_rect.w * 0.5);
        assert!(wm.input_box.y + wm.input_box.h < wm.toggle_row.y);
        assert!(wm.toggle_row.y + wm.toggle_row.h < wm.cancel_btn.y);
        assert!(wm.cancel_btn.x + wm.cancel_btn.w < wm.connect_btn.x);
    }
}
