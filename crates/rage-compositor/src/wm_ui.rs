//! Pure-Rust Liquid Glass overlays for window switching, overview/workspaces,
//! clipboard history, and unresponsive-client prompts.

use rage_theme::{RageTheme, ThemeMode};
use rage_ui::{draw_desktop_app_icon, draw_glyph_icon, Canvas, FontCache, IconKind, Rect};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::Transform,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherEntry {
    pub window_key: u32,
    pub title: String,
    pub app_id: Option<String>,
    pub icon: Option<String>,
    pub minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewCard {
    pub window_key: u32,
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
    pub window_key: u32,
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
    let white = rage_theme::Color::from_rgb_hex(0xFFFFFF);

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
    let wr_rad = wr.h * 0.5;
    let wait_hov = hovered_btn == Some(1);
    let wait_bg = if is_dark {
        rage_theme::Color::from_rgba8(135, 135, 140, if wait_hov { 112 } else { 89 })
    } else if wait_hov {
        rage_theme::Color::from_rgba8(242, 242, 246, 196)
    } else {
        rage_theme::Color::from_rgba8(252, 252, 252, 168)
    };
    canvas.fill_rounded_rect(wr.x - r.x, wr.y - r.y, wr.w, wr.h, wr_rad, wait_bg);
    canvas.stroke_rounded_rect(
        wr.x - r.x,
        wr.y - r.y,
        wr.w,
        wr.h,
        wr_rad,
        0.75,
        rage_theme::Color::from_rgba8(0, 0, 0, if is_dark { 51 } else { 18 }),
    );
    canvas.stroke_rounded_rect(
        wr.x - r.x + 0.5,
        wr.y - r.y + 0.5,
        wr.w - 1.0,
        wr.h - 1.0,
        wr_rad - 0.5,
        0.75,
        white.with_alpha(if is_dark { 0.24 } else { 0.72 }),
    );
    let wlbl = fonts.measure_width_bold("Wait", 13.0);
    canvas.draw_text_bold(
        fonts,
        "Wait",
        (wr.x - r.x) + (wr.w - wlbl) * 0.5,
        (wr.y - r.y) + 20.5,
        13.0,
        palette.text_primary,
    );

    let fr = layout.force_quit_btn;
    let fr_rad = fr.h * 0.5;
    let red = if hovered_btn == Some(2) {
        palette.destructive.with_alpha(0.90)
    } else {
        palette.destructive
    };
    canvas.fill_rounded_rect(fr.x - r.x, fr.y - r.y, fr.w, fr.h, fr_rad, red);
    canvas.stroke_rounded_rect(
        fr.x - r.x + 0.5,
        fr.y - r.y + 0.5,
        fr.w - 1.0,
        fr.h - 1.0,
        fr_rad - 0.5,
        0.75,
        white.with_alpha(0.32),
    );
    let flbl = fonts.measure_width_bold("Force Quit", 13.0);
    canvas.draw_text_bold(
        fonts,
        "Force Quit",
        (fr.x - r.x) + (fr.w - flbl) * 0.5,
        (fr.y - r.y) + 20.5,
        13.0,
        white,
    );

    let buf = MemoryRenderBuffer::from_slice(&pixels, Fourcc::Argb8888, (w, h), 1, Transform::Normal, None);
    (r, buf)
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
    }
}
