//! Retained widget primitives matching the RageOS / rounded-glass aesthetic.

use std::{cell::RefCell, time::Instant};

use rage_theme::{Color, RageTheme, ThemeMode, WindowButtonsSide};

use crate::{
    animation::{AnimationState, Easing},
    canvas::{Canvas, FontCache},
    icons::{draw_glyph_icon, draw_squircle_icon, IconKind},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn inset(self, pad: f32) -> Self {
        Self {
            x: self.x + pad,
            y: self.y + pad,
            w: (self.w - pad * 2.0).max(0.0),
            h: (self.h - pad * 2.0).max(0.0),
        }
    }
}

/// Value emitted by interactive widgets.
#[derive(Debug, Clone, PartialEq)]
pub enum ActionValue {
    Trigger,
    Bool(bool),
    Float(f32),
    Index(usize),
    Text(String),
}

/// Action dispatched back to the host `RageApp`.
#[derive(Debug, Clone, PartialEq)]
pub struct WidgetAction {
    pub id: String,
    pub value: ActionValue,
}

/// Compositor window operations initiated by the CSD TitleBar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowOp {
    Move,
    Minimize,
    ToggleMaximize,
    Close,
}

/// Retained UI widget tree node.
#[derive(Debug, Clone)]
pub enum Widget {
    TitleBar {
        rect: Rect,
        title: String,
        split_sidebar: Option<f32>,
    },
    Card {
        rect: Rect,
        children: Vec<Widget>,
    },
    /// Clipped scrolling viewport container preventing scrolled children from painting or clicking outside `rect`.
    ScrollArea {
        rect: Rect,
        children: Vec<Widget>,
    },
    Sidebar {
        rect: Rect,
        id: String,
        items: Vec<String>,
        selected: usize,
    },
    SplitSidebar {
        rect: Rect,
        id: String,
        items: Vec<(String, IconKind)>,
        selected: usize,
    },
    ScrollBar {
        rect: Rect,
        ratio: f32,
        visible_fraction: f32,
    },
    Button {
        rect: Rect,
        id: String,
        label: String,
        primary: bool,
    },
    Toggle {
        rect: Rect,
        id: String,
        checked: bool,
    },
    Slider {
        rect: Rect,
        id: String,
        value: f32,
    },
    TextInput {
        rect: Rect,
        id: String,
        text: String,
        placeholder: String,
    },
    Label {
        rect: Rect,
        text: String,
        size: f32,
        secondary: bool,
    },
    Grid {
        rect: Rect,
        columns: usize,
        gap: f32,
        cell_height: f32,
        children: Vec<Widget>,
    },
    Popover {
        rect: Rect,
        children: Vec<Widget>,
    },
    Swatch {
        rect: Rect,
        id: String,
        color: Color,
        selected: bool,
    },
    ThemePreview {
        rect: Rect,
        id: String,
        label: String,
        dark: bool,
        selected: bool,
    },
    IconTile {
        rect: Rect,
        id: String,
        label: String,
        icon: IconKind,
        selected: bool,
    },
    SegmentedControl {
        rect: Rect,
        id: String,
        items: Vec<String>,
        selected: usize,
    },
    CheckBox {
        rect: Rect,
        id: String,
        label: String,
        checked: bool,
    },
    ComboBox {
        rect: Rect,
        id: String,
        options: Vec<String>,
        selected: usize,
        expanded: bool,
    },
    NavigationButtons {
        rect: Rect,
        id: String,
        can_back: bool,
        can_forward: bool,
    },
    ProgressBar {
        rect: Rect,
        value: f32,
    },
    Toast {
        rect: Rect,
        text: String,
    },
    ConfirmDialog {
        rect: Rect,
        id: String,
        title: String,
        message: String,
        confirm_label: String,
        cancel_label: String,
        destructive: bool,
    },
    /// Floating right-click context menu (`(label, is_destructive)`; `"---"` renders a separator).
    ContextMenu {
        rect: Rect,
        id: String,
        items: Vec<(String, bool)>,
    },
}

/// Pointer, focus, and animation state across frames.
#[derive(Debug)]
pub struct UiInteraction {
    pub pointer_x: f32,
    pub pointer_y: f32,
    pub hovered_id: Option<String>,
    pub pressed_id: Option<String>,
    pub active_slider_id: Option<String>,
    pub focused_input_id: Option<String>,
    pub focused_widget_id: Option<String>,
    pub active_window: bool,
    pub viewport_height: f32,
    pub now: Instant,
    pub anim: RefCell<AnimationState>,
}

impl Default for UiInteraction {
    fn default() -> Self {
        Self {
            pointer_x: -1.0,
            pointer_y: -1.0,
            hovered_id: None,
            pressed_id: None,
            active_slider_id: None,
            focused_input_id: None,
            focused_widget_id: None,
            active_window: true,
            viewport_height: 800.0,
            now: Instant::now(),
            anim: RefCell::new(AnimationState::default()),
        }
    }
}

impl UiInteraction {
    pub fn animate(&self, key: &str, target: f32, duration_ms: f32, easing: Easing) -> f32 {
        self.anim
            .borrow_mut()
            .track(key, target, duration_ms, easing, self.now)
    }

    pub fn any_animations_active(&self) -> bool {
        self.anim.borrow().any_active(self.now)
    }
}

/// Result of routing a pointer press or motion through the widget tree.
#[derive(Debug, Default)]
pub struct HitResult {
    pub window_op: Option<WindowOp>,
    pub action: Option<WidgetAction>,
    pub needs_redraw: bool,
}

impl Widget {
    /// Returns the outer bounding rectangle of this widget.
    pub fn rect_bounds(&self) -> Rect {
        match self {
            Self::TitleBar { rect, .. }
            | Self::Card { rect, .. }
            | Self::ScrollArea { rect, .. }
            | Self::Sidebar { rect, .. }
            | Self::SplitSidebar { rect, .. }
            | Self::ScrollBar { rect, .. }
            | Self::Button { rect, .. }
            | Self::Toggle { rect, .. }
            | Self::Slider { rect, .. }
            | Self::TextInput { rect, .. }
            | Self::Label { rect, .. }
            | Self::Grid { rect, .. }
            | Self::Popover { rect, .. }
            | Self::Swatch { rect, .. }
            | Self::ThemePreview { rect, .. }
            | Self::IconTile { rect, .. }
            | Self::SegmentedControl { rect, .. }
            | Self::CheckBox { rect, .. }
            | Self::ComboBox { rect, .. }
            | Self::NavigationButtons { rect, .. }
            | Self::ProgressBar { rect, .. }
            | Self::Toast { rect, .. }
            | Self::ConfirmDialog { rect, .. }
            | Self::ContextMenu { rect, .. } => *rect,
        }
    }

    fn set_rect(&mut self, new_rect: Rect) {
        match self {
            Self::TitleBar { rect, .. }
            | Self::Card { rect, .. }
            | Self::ScrollArea { rect, .. }
            | Self::Sidebar { rect, .. }
            | Self::SplitSidebar { rect, .. }
            | Self::ScrollBar { rect, .. }
            | Self::Button { rect, .. }
            | Self::Toggle { rect, .. }
            | Self::Slider { rect, .. }
            | Self::TextInput { rect, .. }
            | Self::Label { rect, .. }
            | Self::Grid { rect, .. }
            | Self::Popover { rect, .. }
            | Self::Swatch { rect, .. }
            | Self::ThemePreview { rect, .. }
            | Self::IconTile { rect, .. }
            | Self::SegmentedControl { rect, .. }
            | Self::CheckBox { rect, .. }
            | Self::ComboBox { rect, .. }
            | Self::NavigationButtons { rect, .. }
            | Self::ProgressBar { rect, .. }
            | Self::Toast { rect, .. }
            | Self::ConfirmDialog { rect, .. }
            | Self::ContextMenu { rect, .. } => *rect = new_rect,
        }
    }

    pub fn draw(&self, canvas: &mut Canvas<'_>, fonts: &mut FontCache, theme: &RageTheme, ui: &UiInteraction) {
        let palette = theme.palette();
        let geom = theme.geometry;
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let fill_shape = |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, col: Color| {
            if geom.continuous_corners {
                c.fill_continuous_rect(x, y, w, h, r, col);
            } else {
                c.fill_rounded_rect(x, y, w, h, r, col);
            }
        };
        let stroke_shape = |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, col: Color| {
            if geom.continuous_corners {
                c.stroke_continuous_rect(x, y, w, h, r, bw, col);
            } else {
                c.stroke_rounded_rect(x, y, w, h, r, bw, col);
            }
        };

        match self {
            Self::TitleBar {
                rect,
                title,
                split_sidebar,
            } => {
                if split_sidebar.is_none() {
                    let tb_bg = if is_dark {
                        Color::from_rgb_hex(0x2C2C2D)
                    } else {
                        Color::from_rgb_hex(0xFFFFFF)
                    };
                    fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.window_radius, tb_bg);
                    canvas.fill_rounded_rect(
                        rect.x,
                        rect.y + rect.h * 0.5,
                        rect.w,
                        rect.h * 0.5,
                        0.0,
                        tb_bg,
                    );
                    canvas.fill_rounded_rect(rect.x, rect.y + rect.h - 1.0, rect.w, 1.0, 0.0, palette.header_separator);
                }

                let btns = titlebar_button_centers(
                    *rect,
                    theme.shell.buttons_side,
                    geom.window_button_size,
                    geom.colored_window_controls,
                );
                let r_hit = geom.window_button_size * 0.5;
                let any_hovered = btns.iter().any(|(cx, cy, _)| {
                    ((ui.pointer_x - cx).powi(2) + (ui.pointer_y - cy).powi(2)).sqrt() <= r_hit + 2.0
                });

                for (cx, cy, op) in btns {
                    let dot_col = match op {
                        WindowOp::Close => Color::from_rgb_hex(0xEE5A6A),
                        WindowOp::Minimize => Color::from_rgb_hex(0xF4B63F),
                        WindowOp::ToggleMaximize => Color::from_rgb_hex(0x3CC68A),
                        WindowOp::Move => Color::from_rgb_hex(0xEE5A6A),
                    };
                    let hovered = ((ui.pointer_x - cx).powi(2) + (ui.pointer_y - cy).powi(2)).sqrt() <= r_hit + 1.0;
                    let glyph = match op {
                        WindowOp::Close => IconKind::Close,
                        WindowOp::Minimize => IconKind::Minimize,
                        WindowOp::ToggleMaximize => IconKind::Maximize,
                        WindowOp::Move => IconKind::Close,
                    };
                    if geom.colored_window_controls {
                        let dot_r = 7.0;
                        let fill = if ui.active_window || any_hovered {
                            dot_col
                        } else {
                            palette.text_primary.with_alpha(if is_dark { 0.30 } else { 0.20 })
                        };
                        canvas.fill_circle(cx, cy, dot_r, fill);
                        canvas.stroke_circle(cx, cy, dot_r, 0.5, Color::from_rgba8(0, 0, 0, 31));
                        if any_hovered {
                            draw_glyph_icon(canvas, cx, cy, 12.0, glyph, Color::from_rgba8(0, 0, 0, 153));
                        }
                    } else {
                        canvas.fill_glass_circle(cx, cy, r_hit, is_dark, hovered, false);
                        let ink = if is_dark {
                            Color::from_rgb_hex(0xFFFFFF)
                        } else {
                            Color::from_rgb_hex(0x0C0C0C)
                        }
                        .with_alpha(if ui.active_window || hovered { 1.0 } else { 0.5 });
                        draw_glyph_icon(canvas, cx, cy, 13.0, glyph, ink);
                    }
                }

                let right_btns = matches!(theme.shell.buttons_side, WindowButtonsSide::Right);
                let (min_x, max_x) = match split_sidebar {
                    Some(sb_w) => (
                        rect.x + *sb_w + 76.0,
                        rect.x + rect.w - if right_btns { 94.0 } else { 14.0 },
                    ),
                    None => (
                        rect.x + if right_btns { 16.0 } else { 94.0 },
                        rect.x + rect.w - if right_btns { 94.0 } else { 16.0 },
                    ),
                };
                let title_area_w = (max_x - min_x).max(24.0);
                let title_col = if ui.active_window {
                    palette.text_primary
                } else {
                    palette.text_secondary
                };
                let elided = fonts.elide_text(title, title_area_w, 13.0, true);
                let text_w = fonts.measure_width_bold(&elided, 13.0);
                let full_center_x = match split_sidebar {
                    Some(sb_w) => rect.x + *sb_w + (rect.w - *sb_w - text_w) * 0.5,
                    None => rect.x + (rect.w - text_w) * 0.5,
                };
                let tx = full_center_x.clamp(min_x, (max_x - text_w).max(min_x));
                let ty = rect.y + rect.h * 0.62;
                canvas.draw_text_bold(fonts, &elided, tx, ty, 13.0, title_col);
            }
            Self::Card { rect, children } => {
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.card_radius, palette.surface_bg);
                stroke_shape(
                    canvas,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    geom.card_radius,
                    geom.border_width,
                    palette.separator,
                );
                for child in children {
                    child.draw(canvas, fonts, theme, ui);
                }
            }
            Self::ScrollArea { rect, children } => {
                let prev = canvas.push_clip(rect.x, rect.y, rect.w, rect.h);
                for child in children {
                    child.draw(canvas, fonts, theme, ui);
                }
                canvas.restore_clip(prev);
            }
            Self::Sidebar {
                rect,
                items,
                selected,
                ..
            } => {
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.card_radius, palette.elevated_bg);
                stroke_shape(
                    canvas,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    geom.card_radius,
                    geom.border_width,
                    palette.separator,
                );
                let item_h = 34.0;
                let pad = 8.0;
                for (idx, item) in items.iter().enumerate() {
                    let iy = rect.y + pad + idx as f32 * (item_h + 4.0);
                    let item_rect = Rect::new(rect.x + pad, iy, (rect.w - pad * 2.0).max(0.0), item_h);
                    let is_sel = idx == *selected;
                    let is_hover = item_rect.contains(ui.pointer_x, ui.pointer_y);

                    if is_sel {
                        fill_shape(
                            canvas,
                            item_rect.x,
                            item_rect.y,
                            item_rect.w,
                            item_rect.h,
                            geom.control_radius,
                            palette.accent.with_alpha(0.16),
                        );
                    } else if is_hover {
                        fill_shape(
                            canvas,
                            item_rect.x,
                            item_rect.y,
                            item_rect.w,
                            item_rect.h,
                            geom.control_radius,
                            palette.separator,
                        );
                    }
                    let txt_col = if is_sel { palette.accent } else { palette.text_primary };
                    canvas.draw_text(fonts, item, item_rect.x + 12.0, item_rect.y + 22.0, 13.0, txt_col);
                }
            }
            Self::SplitSidebar {
                rect,
                items,
                selected,
                ..
            } => {
                let item_h = 34.0;
                let pad_x = 10.0;
                let pad_y = 6.0;
                for (idx, (label, icon)) in items.iter().enumerate() {
                    let iy = rect.y + pad_y + idx as f32 * (item_h + 3.0);
                    if iy + item_h > rect.y + rect.h {
                        break;
                    }
                    let item_rect = Rect::new(rect.x + pad_x, iy, (rect.w - pad_x * 2.0).max(0.0), item_h);
                    let is_sel = idx == *selected;
                    let is_hover = item_rect.contains(ui.pointer_x, ui.pointer_y);

                    if is_sel {
                        fill_shape(
                            canvas,
                            item_rect.x,
                            item_rect.y,
                            item_rect.w,
                            item_rect.h,
                            geom.control_radius,
                            palette.accent,
                        );
                    } else if is_hover {
                        fill_shape(
                            canvas,
                            item_rect.x,
                            item_rect.y,
                            item_rect.w,
                            item_rect.h,
                            geom.control_radius,
                            palette.separator,
                        );
                    }
                    let fg = if is_sel {
                        Color::from_rgb_hex(0xFFFFFF)
                    } else {
                        palette.text_primary
                    };
                    let icon_col = if is_sel {
                        Color::from_rgb_hex(0xFFFFFF)
                    } else {
                        palette.text_secondary
                    };
                    draw_glyph_icon(
                        canvas,
                        item_rect.x + 17.0,
                        item_rect.y + item_rect.h * 0.5,
                        14.0,
                        *icon,
                        icon_col,
                    );
                    if is_sel {
                        canvas.draw_text_bold(fonts, label, item_rect.x + 34.0, item_rect.y + 22.0, 13.0, fg);
                    } else {
                        canvas.draw_text(fonts, label, item_rect.x + 34.0, item_rect.y + 22.0, 13.0, fg);
                    }
                }
            }
            Self::ScrollBar {
                rect,
                ratio,
                visible_fraction,
            } => {
                let vis = visible_fraction.clamp(0.12, 1.0);
                if vis < 0.999 {
                    let thumb_h = (rect.h * vis).max(32.0);
                    let max_y = (rect.h - thumb_h).max(0.0);
                    let thumb_y = rect.y + max_y * ratio.clamp(0.0, 1.0);
                    let w = rect.w.clamp(4.0, 6.0);
                    let thumb_col = if is_dark {
                        Color::from_rgba8(255, 255, 255, 128)
                    } else {
                        Color::from_rgba8(0, 0, 0, 102)
                    };
                    canvas.fill_rounded_rect(rect.x, thumb_y, w, thumb_h, w * 0.5, thumb_col);
                }
            }
            Self::Button {
                rect,
                id,
                label,
                primary,
            } => {
                let hovered = rect.contains(ui.pointer_x, ui.pointer_y);
                let pressed = ui.pressed_id.as_deref() == Some(id.as_str());
                let focused = ui.focused_widget_id.as_deref() == Some(id.as_str());
                let bg = if *primary {
                    if pressed {
                        palette.accent.with_alpha(0.82)
                    } else if hovered {
                        palette.accent.with_alpha(0.92)
                    } else {
                        palette.accent
                    }
                } else if pressed {
                    if is_dark { Color::from_rgb_hex(0x424243) } else { Color::from_rgb_hex(0xCACBCC) }
                } else if hovered {
                    if is_dark { Color::from_rgb_hex(0x484849) } else { Color::from_rgb_hex(0xDCDEDF) }
                } else {
                    palette.alt_surface_bg
                };
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.medium_radius, bg);
                if focused {
                    stroke_shape(
                        canvas,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        geom.medium_radius,
                        1.5,
                        palette.accent.with_alpha(0.55),
                    );
                }
                let elided = fonts.elide_text(label, (rect.w - 12.0).max(16.0), 12.5, false);
                let tw = fonts.measure_width(&elided, 12.5);
                let tx = rect.x + (rect.w - tw) * 0.5;
                let ty = rect.y + rect.h * 0.5 + 12.5 * 0.36;
                let fg = if *primary {
                    Color::from_rgb_hex(0xFFFFFF)
                } else {
                    palette.text_primary
                };
                canvas.draw_text(fonts, &elided, tx, ty, 12.5, fg);
            }
            Self::Toggle { rect, id, checked } => {
                // Exact 38x20 Switch with animated 16px handle (250ms OutSine) & track blend (125ms InOutCubic)
                let sw = 38.0_f32.min(rect.w.max(24.0));
                let sh = 20.0_f32.min(rect.h.max(14.0));
                let sx = rect.x + (rect.w - sw) * 0.5;
                let sy = rect.y + (rect.h - sh) * 0.5;
                let target = if *checked { 1.0 } else { 0.0 };
                let pos_t = ui.animate(&format!("sw_pos:{id}"), target, 250.0, Easing::OutSine);
                let col_t = ui.animate(&format!("sw_col:{id}"), target, 125.0, Easing::InOutCubic);

                let off_col = if is_dark {
                    Color::from_rgba8(255, 255, 255, 51)
                } else {
                    Color::from_rgba8(50, 50, 56, 51)
                };
                let track = Color {
                    r: off_col.r + (palette.accent.r - off_col.r) * col_t,
                    g: off_col.g + (palette.accent.g - off_col.g) * col_t,
                    b: off_col.b + (palette.accent.b - off_col.b) * col_t,
                    a: off_col.a + (palette.accent.a - off_col.a) * col_t,
                };
                canvas.fill_rounded_rect(sx, sy, sw, sh, sh * 0.5, track);
                let knob_r = (sh - 4.0) * 0.5;
                let travel = (sw - 4.0 - knob_r * 2.0).max(0.0);
                let knob_cx = sx + 2.0 + knob_r + travel * pos_t;
                let knob_cy = sy + sh * 0.5;
                canvas.fill_circle(knob_cx, knob_cy + 1.0, knob_r + 0.5, Color::from_rgba8(0, 0, 0, 32));
                canvas.fill_circle(knob_cx, knob_cy, knob_r, Color::from_rgb_hex(0xFFFFFF));

                if ui.focused_widget_id.as_deref() == Some(id.as_str()) {
                    canvas.stroke_rounded_rect(
                        sx - 2.5,
                        sy - 2.5,
                        sw + 5.0,
                        sh + 5.0,
                        sh * 0.5 + 2.5,
                        2.0,
                        palette.accent.with_alpha(0.4),
                    );
                }
            }
            Self::Slider { rect, id, value } => {
                let v = value.clamp(0.0, 1.0);
                let track_h = 4.0;
                let track_y = rect.y + (rect.h - track_h) * 0.5;
                let track_off = if is_dark {
                    Color::from_rgba8(255, 255, 255, 76)
                } else {
                    Color::from_rgba8(0, 0, 0, 26)
                };
                canvas.fill_rounded_rect(rect.x, track_y, rect.w, track_h, 2.0, track_off);
                canvas.fill_rounded_rect(rect.x, track_y, rect.w * v, track_h, 2.0, palette.accent);

                let knob_r = 10.5;
                let knob_x = rect.x + knob_r + (rect.w - knob_r * 2.0).max(0.0) * v;
                let knob_y = rect.y + rect.h * 0.5;
                let pressed = ui.active_slider_id.as_deref() == Some(id.as_str());
                canvas.fill_circle(
                    knob_x,
                    knob_y + 2.5,
                    knob_r + 1.0,
                    Color::from_rgba8(0, 0, 0, if pressed { 60 } else { 36 }),
                );
                canvas.fill_circle(
                    knob_x,
                    knob_y,
                    knob_r,
                    if pressed {
                        Color::from_rgb_hex(0xFAFAFA)
                    } else {
                        Color::from_rgb_hex(0xFFFFFF)
                    },
                );
                canvas.stroke_circle(knob_x, knob_y, knob_r, 0.75, Color::from_rgba8(0, 0, 0, 14));
            }
            Self::TextInput {
                rect,
                id,
                text,
                placeholder,
            } => {
                let focused = ui.focused_input_id.as_deref() == Some(id.as_str())
                    || ui.focused_widget_id.as_deref() == Some(id.as_str());
                let is_search = placeholder.to_lowercase().contains("search")
                    || placeholder.to_lowercase().contains("filter");
                let radius = if is_search { rect.h * 0.5 } else { geom.control_radius };
                let fill = if is_search { palette.surface_bg } else { palette.alt_surface_bg };
                if is_search {
                    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, fill);
                } else {
                    fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, radius, fill);
                }

                if focused {
                    if is_search {
                        canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, 1.2, palette.accent);
                        canvas.stroke_rounded_rect(
                            rect.x - 2.0,
                            rect.y - 2.0,
                            rect.w + 4.0,
                            rect.h + 4.0,
                            radius + 2.0,
                            2.0,
                            palette.accent.with_alpha(0.25),
                        );
                    } else {
                        stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, radius, 1.2, palette.accent);
                        stroke_shape(
                            canvas,
                            rect.x - 2.0,
                            rect.y - 2.0,
                            rect.w + 4.0,
                            rect.h + 4.0,
                            radius + 2.0,
                            2.0,
                            palette.accent.with_alpha(0.25),
                        );
                    }
                } else if is_search {
                    canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, 1.0, palette.separator);
                }

                let col = if text.is_empty() {
                    palette.placeholder_text
                } else {
                    palette.text_primary
                };
                let text_x = if is_search {
                    draw_glyph_icon(
                        canvas,
                        rect.x + 17.0,
                        rect.y + rect.h * 0.5,
                        14.0,
                        IconKind::Search,
                        palette.text_secondary,
                    );
                    if !text.is_empty() {
                        draw_glyph_icon(
                            canvas,
                            rect.x + rect.w - 17.0,
                            rect.y + rect.h * 0.5,
                            14.0,
                            IconKind::Clear,
                            palette.text_secondary,
                        );
                    }
                    rect.x + 32.0
                } else {
                    rect.x + 12.0
                };
                let pad_right = if is_search && !text.is_empty() { 30.0 } else { 10.0 };
                let max_text_w = (rect.x + rect.w - pad_right - text_x).max(16.0);
                let visible_text = if text.is_empty() {
                    fonts.elide_text(placeholder, max_text_w, 12.5, false)
                } else {
                    // Keep tail of text visible while typing so it never overflows the field
                    let mut start_idx = 0usize;
                    let chars: Vec<(usize, char)> = text.char_indices().collect();
                    while start_idx < chars.len()
                        && fonts.measure_width(&text[chars[start_idx].0..], 12.5) > max_text_w
                    {
                        start_idx += 1;
                    }
                    if start_idx < chars.len() {
                        text[chars[start_idx].0..].to_string()
                    } else {
                        String::new()
                    }
                };
                let baseline_y = rect.y + rect.h * 0.5 + 12.5 * 0.36;
                canvas.draw_text(fonts, &visible_text, text_x, baseline_y, 12.5, col);
                if focused {
                    let caret_x = (text_x + 1.0 + fonts.measure_width(&visible_text, 12.5))
                        .min(rect.x + rect.w - pad_right);
                    let caret_h = 16.0_f32.min((rect.h - 8.0).max(8.0));
                    canvas.fill_rounded_rect(
                        caret_x,
                        rect.y + (rect.h - caret_h) * 0.5,
                        1.5,
                        caret_h,
                        0.5,
                        palette.accent,
                    );
                }
            }
            Self::Label {
                rect,
                text,
                size,
                secondary,
            } => {
                let col = if *secondary {
                    palette.text_secondary
                } else {
                    palette.text_primary
                };
                let is_bold = *size >= 16.0 && !*secondary;
                let elided = fonts.elide_text(text, rect.w.max(16.0), *size, is_bold);
                let baseline = rect.y + *size;
                if is_bold {
                    canvas.draw_text_bold(fonts, &elided, rect.x, baseline, *size, col);
                } else {
                    canvas.draw_text(fonts, &elided, rect.x, baseline, *size, col);
                }
            }
            Self::Grid {
                rect,
                columns,
                gap,
                cell_height,
                children,
            } => {
                let cols = (*columns).max(1);
                let cell_w = ((rect.w - *gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(1.0);
                for (i, child) in children.iter().enumerate() {
                    let r = i / cols;
                    let c = i % cols;
                    let mut cloned = child.clone();
                    cloned.set_rect(Rect::new(
                        rect.x + c as f32 * (cell_w + *gap),
                        rect.y + r as f32 * (*cell_height + *gap),
                        cell_w,
                        *cell_height,
                    ));
                    cloned.draw(canvas, fonts, theme, ui);
                }
            }
            Self::Popover { rect, children } => {
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, geom.card_radius, 8);
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.card_radius, palette.elevated_bg);
                stroke_shape(
                    canvas,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    geom.card_radius,
                    1.0,
                    palette.shell_border,
                );
                for child in children {
                    child.draw(canvas, fonts, theme, ui);
                }
            }
            Self::Swatch {
                rect,
                color,
                selected,
                ..
            } => {
                let cx = rect.x + rect.w * 0.5;
                let cy = rect.y + rect.h * 0.5;
                let r = (rect.w.min(rect.h) * 0.44).max(6.0);
                canvas.fill_circle(cx, cy, r, *color);
                if *selected {
                    canvas.stroke_circle(cx, cy, r + 3.0, 2.0, *color);
                    let w = Color::from_rgb_hex(0xFFFFFF);
                    canvas.draw_line(cx - 4.2, cy + 0.2, cx - 1.2, cy + 3.3, 1.8, w);
                    canvas.draw_line(cx - 1.2, cy + 3.3, cx + 4.5, cy - 3.2, 1.8, w);
                }
            }
            Self::ThemePreview {
                rect,
                label,
                dark,
                selected,
                ..
            } => {
                let preview_h = (rect.h - 24.0).max(36.0);
                let is_auto = label.eq_ignore_ascii_case("auto");
                if is_auto {
                    let half = rect.w * 0.5;
                    canvas.fill_continuous_gradient(
                        rect.x,
                        rect.y,
                        rect.w,
                        preview_h,
                        10.0,
                        Color::from_rgb_hex(0xC5E1F5),
                        Color::from_rgb_hex(0x9CC4E8),
                    );
                    fill_shape(
                        canvas,
                        rect.x + half,
                        rect.y,
                        half,
                        preview_h,
                        10.0,
                        Color::from_rgb_hex(0x181B24),
                    );
                    canvas.fill_rounded_rect(rect.x + half, rect.y, 10.0, preview_h, 0.0, Color::from_rgb_hex(0x181B24));
                    fill_shape(
                        canvas,
                        rect.x + 14.0,
                        rect.y + 18.0,
                        half - 14.0,
                        preview_h - 18.0,
                        6.0,
                        Color::from_rgb_hex(0xF5F6FA),
                    );
                    fill_shape(
                        canvas,
                        rect.x + half,
                        rect.y + 18.0,
                        half - 10.0,
                        preview_h - 18.0,
                        6.0,
                        Color::from_rgb_hex(0x141416),
                    );
                    for i in 0..3 {
                        canvas.fill_circle(
                            rect.x + 22.0 + i as f32 * 7.5,
                            rect.y + 26.0,
                            2.2,
                            Color::from_rgb_hex(0xC6C8CE),
                        );
                    }
                } else {
                    let (top_bg, bot_bg, win_bg, dot_col) = if *dark {
                        (
                            Color::from_rgb_hex(0x3B4658),
                            Color::from_rgb_hex(0x212733),
                            Color::from_rgb_hex(0x161618),
                            Color::from_rgb_hex(0x5A5C63),
                        )
                    } else {
                        (
                            Color::from_rgb_hex(0xBDDDF5),
                            Color::from_rgb_hex(0xE8D8C8),
                            Color::from_rgb_hex(0xF6F7FA),
                            Color::from_rgb_hex(0xC8CAD0),
                        )
                    };
                    canvas.fill_continuous_gradient(rect.x, rect.y, rect.w, preview_h, 10.0, top_bg, bot_bg);
                    fill_shape(
                        canvas,
                        rect.x + 16.0,
                        rect.y + 18.0,
                        rect.w - 16.0,
                        preview_h - 18.0,
                        7.0,
                        win_bg,
                    );
                    for i in 0..3 {
                        canvas.fill_circle(
                            rect.x + 25.0 + i as f32 * 8.0,
                            rect.y + 27.0,
                            2.3,
                            dot_col,
                        );
                    }
                }

                let border_col = if *selected { palette.accent } else { palette.separator };
                let border_w = if *selected { 2.5 } else { 1.0 };
                stroke_shape(canvas, rect.x, rect.y, rect.w, preview_h, 10.0, border_w, border_col);

                let tw = fonts.measure_width(label, 12.5);
                let tx = rect.x + (rect.w - tw) * 0.5;
                let tc = if *selected { palette.accent } else { palette.text_primary };
                canvas.draw_text(fonts, label, tx, rect.y + preview_h + 18.0, 12.5, tc);
            }
            Self::IconTile {
                rect,
                label,
                icon,
                selected,
                ..
            } => {
                if *selected {
                    fill_shape(
                        canvas,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        geom.control_radius,
                        palette.accent.with_alpha(0.16),
                    );
                    stroke_shape(
                        canvas,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        geom.control_radius,
                        1.5,
                        palette.accent,
                    );
                } else if rect.contains(ui.pointer_x, ui.pointer_y) {
                    fill_shape(
                        canvas,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        geom.control_radius,
                        palette.separator,
                    );
                }
                let icon_sz = (rect.h - 26.0).clamp(24.0, 48.0);
                let ix = rect.x + (rect.w - icon_sz) * 0.5;
                let iy = rect.y + 6.0;
                draw_squircle_icon(canvas, Rect::new(ix, iy, icon_sz, icon_sz), *icon);

                let short = fonts.elide_text(label, rect.w - 8.0, 11.5, false);
                let tw = fonts.measure_width(&short, 11.5);
                let tx = rect.x + (rect.w - tw) * 0.5;
                canvas.draw_text(fonts, &short, tx, rect.y + rect.h - 6.0, 11.5, palette.text_primary);
            }
            Self::SegmentedControl {
                rect,
                id,
                items,
                selected,
            } => {
                if items.is_empty() {
                    return;
                }
                let r = rect.h * 0.5;
                let track_col = if is_dark {
                    Color::from_rgba8(255, 255, 255, 16)
                } else {
                    Color::from_rgba8(0, 0, 0, 12)
                };
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, r, track_col);
                let count = items.len();
                let seg_w = (rect.w - 4.0) / count as f32;
                let sel_idx = (*selected).min(count - 1);
                let glide_idx = ui.animate(&format!("seg:{id}"), sel_idx as f32, 240.0, Easing::OutCubic);

                let plate_x = rect.x + 2.0 + glide_idx * seg_w;
                let plate_y = rect.y + 2.0;
                let plate_h = (rect.h - 4.0).max(8.0);
                let plate_col = if is_dark {
                    Color::from_rgb_hex(0x58585A)
                } else {
                    Color::from_rgb_hex(0xFFFFFF)
                };
                canvas.fill_rounded_rect(
                    plate_x,
                    plate_y + 1.0,
                    seg_w,
                    plate_h,
                    plate_h * 0.5,
                    Color::from_rgba8(0, 0, 0, if is_dark { 46 } else { 30 }),
                );
                canvas.fill_rounded_rect(plate_x, plate_y, seg_w, plate_h, plate_h * 0.5, plate_col);

                for (i, label) in items.iter().enumerate() {
                    let sx = rect.x + 2.0 + i as f32 * seg_w;
                    let is_sel = i == sel_idx;
                    let elided = fonts.elide_text(label, (seg_w - 10.0).max(12.0), 12.5, is_sel);
                    let tw = if is_sel {
                        fonts.measure_width_bold(&elided, 12.5)
                    } else {
                        fonts.measure_width(&elided, 12.5)
                    };
                    let tx = sx + (seg_w - tw) * 0.5;
                    let ty = rect.y + rect.h * 0.5 + 12.5 * 0.36;
                    if is_sel {
                        canvas.draw_text_bold(fonts, &elided, tx, ty, 12.5, palette.text_primary);
                    } else {
                        canvas.draw_text(fonts, &elided, tx, ty, 12.5, palette.text_secondary);
                    }
                }
            }
            Self::CheckBox {
                rect,
                id,
                label,
                checked,
            } => {
                let box_sz = 20.0;
                let bx = rect.x + 4.0;
                let by = rect.y + (rect.h - box_sz) * 0.5;
                let anim_t = ui.animate(
                    &format!("chk:{id}"),
                    if *checked { 1.0 } else { 0.0 },
                    140.0,
                    Easing::InOutCubic,
                );
                let fill = Color {
                    r: palette.surface_bg.r + (palette.accent.r - palette.surface_bg.r) * anim_t,
                    g: palette.surface_bg.g + (palette.accent.g - palette.surface_bg.g) * anim_t,
                    b: palette.surface_bg.b + (palette.accent.b - palette.surface_bg.b) * anim_t,
                    a: 1.0,
                };
                fill_shape(canvas, bx, by, box_sz, box_sz, 6.0, fill);
                let rim = if *checked { palette.accent } else { palette.control_border };
                stroke_shape(canvas, bx, by, box_sz, box_sz, 6.0, 1.0, rim);
                if anim_t > 0.25 {
                    draw_glyph_icon(
                        canvas,
                        bx + box_sz * 0.5,
                        by + box_sz * 0.5,
                        13.0,
                        IconKind::Check,
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(anim_t),
                    );
                }
                if ui.focused_widget_id.as_deref() == Some(id.as_str()) {
                    stroke_shape(
                        canvas,
                        bx - 3.0,
                        by - 3.0,
                        box_sz + 6.0,
                        box_sz + 6.0,
                        9.0,
                        2.0,
                        palette.accent.with_alpha(0.35),
                    );
                }
                canvas.draw_text(fonts, label, bx + box_sz + 9.0, rect.y + rect.h * 0.65, 13.0, palette.text_primary);
            }
            Self::ComboBox {
                rect,
                options,
                selected,
                expanded,
                ..
            } => {
                let hovered = rect.contains(ui.pointer_x, ui.pointer_y);
                let bg = if hovered {
                    if is_dark { Color::from_rgb_hex(0x464648) } else { Color::from_rgb_hex(0xE6E8EA) }
                } else {
                    palette.alt_surface_bg
                };
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.control_radius, bg);
                if *expanded {
                    stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.control_radius, 1.2, palette.accent);
                }
                let current_txt = options.get(*selected).map(String::as_str).unwrap_or("");
                let elided = fonts.elide_text(current_txt, (rect.w - 36.0).max(20.0), 12.5, false);
                canvas.draw_text(
                    fonts,
                    &elided,
                    rect.x + 12.0,
                    rect.y + rect.h * 0.5 + 12.5 * 0.36,
                    12.5,
                    palette.text_primary,
                );
                draw_glyph_icon(
                    canvas,
                    rect.x + rect.w - 15.0,
                    rect.y + rect.h * 0.5,
                    12.0,
                    IconKind::ChevronDown,
                    palette.text_secondary,
                );
            }
            Self::NavigationButtons {
                rect,
                can_back,
                can_forward,
                ..
            } => {
                let r = rect.h * 0.5;
                let bg = palette.alt_surface_bg;
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, r, bg);
                canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, r, 0.75, palette.separator);
                let half = rect.w * 0.5;
                canvas.fill_rounded_rect(rect.x + half - 0.5, rect.y + 6.0, 1.0, (rect.h - 12.0).max(4.0), 0.5, palette.separator);
                let c_back = if *can_back { palette.text_primary } else { palette.text_secondary.with_alpha(0.35) };
                let c_fwd = if *can_forward { palette.text_primary } else { palette.text_secondary.with_alpha(0.35) };
                draw_glyph_icon(canvas, rect.x + half * 0.5, rect.y + rect.h * 0.5, 13.0, IconKind::ArrowLeft, c_back);
                draw_glyph_icon(canvas, rect.x + half * 1.5, rect.y + rect.h * 0.5, 13.0, IconKind::ArrowRight, c_fwd);
            }
            Self::ProgressBar { rect, value } => {
                let h = 6.0_f32.min(rect.h);
                let y = rect.y + (rect.h - h) * 0.5;
                let r = h * 0.5;
                canvas.fill_rounded_rect(rect.x, y, rect.w, h, r, palette.alt_surface_bg);
                let fill_w = (rect.w * value.clamp(0.0, 1.0)).max(h);
                if *value > 0.01 {
                    canvas.fill_rounded_rect(rect.x, y, fill_w.min(rect.w), h, r, palette.accent);
                }
            }
            Self::Toast { rect, text } => {
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, geom.medium_radius, 10);
                fill_shape(
                    canvas,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    geom.medium_radius,
                    palette.window_bg.with_alpha(0.92),
                );
                stroke_shape(
                    canvas,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    geom.medium_radius,
                    1.0,
                    palette.shell_border,
                );
                let tw = fonts.measure_width(text, 12.5);
                canvas.draw_text(
                    fonts,
                    text,
                    rect.x + (rect.w - tw) * 0.5,
                    rect.y + rect.h * 0.64,
                    12.5,
                    palette.text_primary,
                );
            }
            Self::ConfirmDialog {
                rect,
                title,
                message,
                confirm_label,
                cancel_label,
                destructive,
                ..
            } => {
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, geom.window_radius, 14);
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.window_radius, palette.elevated_bg);
                stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, geom.window_radius, 1.0, palette.shell_border);

                canvas.draw_text_bold(fonts, title, rect.x + 20.0, rect.y + 34.0, 14.5, palette.text_primary);
                canvas.draw_text(fonts, message, rect.x + 20.0, rect.y + 58.0, 12.5, palette.text_secondary);

                let btn_h = 30.0;
                let btn_w = ((rect.w - 48.0) * 0.5).max(80.0);
                let by = rect.y + rect.h - btn_h - 16.0;
                fill_shape(canvas, rect.x + 16.0, by, btn_w, btn_h, geom.control_radius, palette.alt_surface_bg);
                let cw = fonts.measure_width(cancel_label, 12.5);
                canvas.draw_text(fonts, cancel_label, rect.x + 16.0 + (btn_w - cw) * 0.5, by + 20.0, 12.5, palette.text_primary);

                let act_col = if *destructive { palette.destructive } else { palette.accent };
                let ax = rect.x + rect.w - 16.0 - btn_w;
                fill_shape(canvas, ax, by, btn_w, btn_h, geom.control_radius, act_col);
                let aw = fonts.measure_width_bold(confirm_label, 12.5);
                canvas.draw_text_bold(fonts, confirm_label, ax + (btn_w - aw) * 0.5, by + 20.0, 12.5, Color::from_rgb_hex(0xFFFFFF));
            }
            Self::ContextMenu { .. } => {}
        }
    }

    /// Second-pass popup renderer so expanded ComboBox dropdowns always appear on top of all widgets and overlays.
    pub fn draw_popups(
        &self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        theme: &RageTheme,
        ui: &UiInteraction,
    ) {
        let palette = theme.palette();
        let geom = theme.geometry;
        let fill_shape = |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, col: Color| {
            if geom.continuous_corners {
                c.fill_continuous_rect(x, y, w, h, r, col);
            } else {
                c.fill_rounded_rect(x, y, w, h, r, col);
            }
        };
        let stroke_shape =
            |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, col: Color| {
                if geom.continuous_corners {
                    c.stroke_continuous_rect(x, y, w, h, r, bw, col);
                } else {
                    c.stroke_rounded_rect(x, y, w, h, r, bw, col);
                }
            };

        match self {
            Self::ComboBox {
                rect,
                options,
                selected,
                expanded,
                ..
            } if *expanded && !options.is_empty() => {
                let row_h = 28.0;
                let pop_rect = combobox_popup_rect(*rect, options.len(), canvas.height as f32);
                canvas.draw_shadow(pop_rect.x, pop_rect.y, pop_rect.w, pop_rect.h, geom.card_radius, 8);
                fill_shape(canvas, pop_rect.x, pop_rect.y, pop_rect.w, pop_rect.h, geom.card_radius, palette.elevated_bg);
                stroke_shape(canvas, pop_rect.x, pop_rect.y, pop_rect.w, pop_rect.h, geom.card_radius, 1.0, palette.shell_border);
                for (i, opt) in options.iter().enumerate() {
                    let ry = pop_rect.y + 5.0 + i as f32 * row_h;
                    let r = Rect::new(pop_rect.x + 5.0, ry, (pop_rect.w - 10.0).max(8.0), row_h);
                    let item_hov = r.contains(ui.pointer_x, ui.pointer_y);
                    if i == *selected || item_hov {
                        fill_shape(
                            canvas,
                            r.x,
                            r.y,
                            r.w,
                            r.h,
                            geom.control_radius - 1.0,
                            if item_hov { palette.accent } else { palette.separator },
                        );
                    }
                    let fg = if item_hov { Color::from_rgb_hex(0xFFFFFF) } else { palette.text_primary };
                    let elided = fonts.elide_text(opt, (r.w - 20.0).max(16.0), 12.5, false);
                    canvas.draw_text(fonts, &elided, r.x + 10.0, r.y + 18.5, 12.5, fg);
                }
            }
            Self::ContextMenu { rect, items, .. } if !items.is_empty() => {
                let total_h: f32 = 12.0
                    + items
                        .iter()
                        .map(|(l, _)| if l == "---" { 9.0 } else { 28.0 })
                        .sum::<f32>();
                let pop_h = total_h.max(rect.h);
                canvas.draw_shadow(rect.x, rect.y, rect.w, pop_h, geom.card_radius, 10);
                fill_shape(canvas, rect.x, rect.y, rect.w, pop_h, geom.card_radius, palette.elevated_bg);
                stroke_shape(canvas, rect.x, rect.y, rect.w, pop_h, geom.card_radius, 1.0, palette.shell_border);
                let mut y = rect.y + 6.0;
                for (label, destructive) in items {
                    if label == "---" {
                        canvas.fill_rounded_rect(rect.x + 10.0, y + 4.0, (rect.w - 20.0).max(8.0), 1.0, 0.0, palette.separator);
                        y += 9.0;
                        continue;
                    }
                    let r = Rect::new(rect.x + 5.0, y, (rect.w - 10.0).max(8.0), 28.0);
                    let hov = r.contains(ui.pointer_x, ui.pointer_y);
                    if hov {
                        let bg = if *destructive { palette.destructive } else { palette.accent };
                        fill_shape(canvas, r.x, r.y, r.w, r.h, geom.control_radius - 1.0, bg);
                    }
                    let fg = if hov {
                        Color::from_rgb_hex(0xFFFFFF)
                    } else if *destructive {
                        palette.destructive
                    } else {
                        palette.text_primary
                    };
                    let elided = fonts.elide_text(label, (r.w - 20.0).max(16.0), 12.5, false);
                    canvas.draw_text(fonts, &elided, r.x + 10.0, r.y + 18.5, 12.5, fg);
                    y += 28.0;
                }
            }
            Self::Card { children, .. }
            | Self::ScrollArea { children, .. }
            | Self::Grid { children, .. }
            | Self::Popover { children, .. } => {
                for c in children {
                    c.draw_popups(canvas, fonts, theme, ui);
                }
            }
            _ => {}
        }
    }
}

fn titlebar_button_centers(
    rect: Rect,
    side: WindowButtonsSide,
    btn_size: f32,
    colored_dots: bool,
) -> [(f32, f32, WindowOp); 3] {
    let cy = rect.y + rect.h * 0.5;
    let spacing = if colored_dots {
        btn_size + 1.0
    } else {
        btn_size + 6.0
    };
    let inset_x = 9.0 + btn_size * 0.5;
    let ops = match side {
        WindowButtonsSide::Left => [WindowOp::Close, WindowOp::Minimize, WindowOp::ToggleMaximize],
        WindowButtonsSide::Right => [WindowOp::Minimize, WindowOp::ToggleMaximize, WindowOp::Close],
    };
    let start_x = match side {
        WindowButtonsSide::Left => rect.x + inset_x,
        WindowButtonsSide::Right => rect.x + rect.w - inset_x - spacing * 2.0,
    };
    [
        (start_x, cy, ops[0]),
        (start_x + spacing, cy, ops[1]),
        (start_x + spacing * 2.0, cy, ops[2]),
    ]
}

/// Collects interactive widget IDs in tree order for keyboard `Tab` focus cycling.
pub fn collect_focusable_ids(widgets: &[Widget], out: &mut Vec<String>) {
    for w in widgets {
        match w {
            Widget::Button { id, .. }
            | Widget::Toggle { id, .. }
            | Widget::TextInput { id, .. }
            | Widget::SegmentedControl { id, .. }
            | Widget::CheckBox { id, .. }
            | Widget::ComboBox { id, .. } => out.push(id.clone()),
            Widget::Card { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. } => collect_focusable_ids(children, out),
            _ => {}
        }
    }
}

/// Dispatches a pointer press across a slice of widgets (front-to-back order by reverse iteration).
pub fn handle_pointer_press(
    widgets: &[Widget],
    theme: &RageTheme,
    ui: &mut UiInteraction,
    px: f32,
    py: f32,
) -> HitResult {
    ui.pointer_x = px;
    ui.pointer_y = py;
    let mut res = HitResult::default();
    ui.focused_input_id = None;
    ui.focused_widget_id = None;

    for w in widgets.iter().rev() {
        if hit_press_popups(w, ui.viewport_height, px, py, &mut res) {
            return res;
        }
    }
    for w in widgets.iter().rev() {
        if hit_press_node(w, theme, ui, px, py, &mut res) {
            return res;
        }
    }
    res
}

fn combobox_popup_rect(rect: Rect, option_count: usize, viewport_h: f32) -> Rect {
    let row_h = 28.0;
    let pop_h = option_count as f32 * row_h + 10.0;
    let fits_below = rect.y + rect.h + 4.0 + pop_h <= viewport_h - 8.0;
    let pop_y = if !fits_below && rect.y - 4.0 - pop_h >= 8.0 {
        rect.y - 4.0 - pop_h
    } else {
        rect.y + rect.h + 4.0
    };
    Rect::new(rect.x, pop_y, rect.w, pop_h)
}

fn hit_press_popups(
    widget: &Widget,
    viewport_h: f32,
    px: f32,
    py: f32,
    res: &mut HitResult,
) -> bool {
    match widget {
        Widget::ContextMenu { rect, id, items } if !items.is_empty() => {
            let total_h: f32 = 12.0
                + items
                    .iter()
                    .map(|(l, _)| if l == "---" { 9.0 } else { 28.0 })
                    .sum::<f32>();
            let pop_rect = Rect::new(rect.x, rect.y, rect.w, total_h.max(rect.h));
            if pop_rect.contains(px, py) {
                let mut y = pop_rect.y + 6.0;
                for (idx, (label, _)) in items.iter().enumerate() {
                    if label == "---" {
                        y += 9.0;
                        continue;
                    }
                    if py >= y && py < y + 28.0 {
                        res.action = Some(WidgetAction {
                            id: id.clone(),
                            value: ActionValue::Index(idx),
                        });
                        res.needs_redraw = true;
                        return true;
                    }
                    y += 28.0;
                }
                res.needs_redraw = true;
                return true;
            }
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Bool(false),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::ComboBox {
            rect,
            id,
            options,
            expanded,
            ..
        } if *expanded && !options.is_empty() => {
            let row_h = 28.0;
            let pop_rect = combobox_popup_rect(*rect, options.len(), viewport_h);
            if pop_rect.contains(px, py) {
                let rel_y = py - (pop_rect.y + 5.0);
                if rel_y >= 0.0 {
                    let idx = (rel_y / row_h).floor() as usize;
                    if idx < options.len() {
                        res.action = Some(WidgetAction {
                            id: id.clone(),
                            value: ActionValue::Index(idx),
                        });
                        res.needs_redraw = true;
                        return true;
                    }
                }
                res.needs_redraw = true;
                return true;
            }
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Bool(false),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::ScrollArea { children, .. }
        | Widget::Card { children, .. }
        | Widget::Grid { children, .. }
        | Widget::Popover { children, .. } => {
            for c in children.iter().rev() {
                if hit_press_popups(c, viewport_h, px, py, res) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// Dispatches pointer drag motion and tracks the currently hovered interactive widget.
pub fn handle_pointer_motion(
    widgets: &[Widget],
    ui: &mut UiInteraction,
    px: f32,
    py: f32,
) -> Option<WidgetAction> {
    ui.pointer_x = px;
    ui.pointer_y = py;
    ui.hovered_id = detect_hovered_widget(widgets, ui.viewport_height, px, py);
    let active = ui.active_slider_id.as_deref()?;
    find_slider_value(widgets, active, px)
}

fn detect_hovered_widget(
    widgets: &[Widget],
    viewport_h: f32,
    px: f32,
    py: f32,
) -> Option<String> {
    for w in widgets.iter().rev() {
        if let Some(id) = hover_node_target(w, viewport_h, px, py) {
            return Some(id);
        }
    }
    None
}

fn hover_node_target(w: &Widget, viewport_h: f32, px: f32, py: f32) -> Option<String> {
    match w {
        Widget::ContextMenu { rect, id, items } if !items.is_empty() => {
            let total_h: f32 = 12.0
                + items
                    .iter()
                    .map(|(l, _)| if l == "---" { 9.0 } else { 28.0 })
                    .sum::<f32>();
            let pop_rect = Rect::new(rect.x, rect.y, rect.w, total_h.max(rect.h));
            if pop_rect.contains(px, py) {
                let mut y = pop_rect.y + 6.0;
                for (idx, (label, _)) in items.iter().enumerate() {
                    let h = if label == "---" { 9.0 } else { 28.0 };
                    if label != "---" && py >= y && py < y + h {
                        return Some(format!("{id}#{idx}"));
                    }
                    y += h;
                }
                return Some(id.clone());
            }
            None
        }
        Widget::ComboBox {
            rect,
            id,
            options,
            expanded,
            ..
        } => {
            if *expanded && !options.is_empty() {
                let pop_rect = combobox_popup_rect(*rect, options.len(), viewport_h);
                if pop_rect.contains(px, py) {
                    let rel_y = py - (pop_rect.y + 5.0);
                    if rel_y >= 0.0 {
                        let idx = ((rel_y / 28.0).floor() as usize).min(options.len() - 1);
                        return Some(format!("{id}#opt{idx}"));
                    }
                    return Some(id.clone());
                }
            }
            rect.contains(px, py).then(|| id.clone())
        }
        Widget::TitleBar { rect, .. } if rect.contains(px, py) => {
            // Track traffic-light button region vs drag region cleanly.
            let near_left = (px - rect.x) <= 96.0;
            let near_right = (rect.x + rect.w - px) <= 120.0;
            if near_left || near_right {
                let bx = ((px - rect.x) / 14.0).floor() as i32;
                Some(format!("__titlebar__:{bx}"))
            } else {
                Some("__titlebar__".into())
            }
        }
        Widget::ScrollArea { children, .. }
        | Widget::Card { children, .. }
        | Widget::Grid { children, .. }
        | Widget::Popover { children, .. } => {
            for c in children.iter().rev() {
                if let Some(id) = hover_node_target(c, viewport_h, px, py) {
                    return Some(id);
                }
            }
            None
        }
        Widget::Button { rect, id, .. }
        | Widget::Swatch { rect, id, .. }
        | Widget::ThemePreview { rect, id, .. }
        | Widget::IconTile { rect, id, .. }
        | Widget::Toggle { rect, id, .. }
        | Widget::CheckBox { rect, id, .. }
        | Widget::Slider { rect, id, .. }
        | Widget::TextInput { rect, id, .. }
        | Widget::NavigationButtons { rect, id, .. }
        | Widget::ConfirmDialog { rect, id, .. }
            if rect.contains(px, py) =>
        {
            Some(id.clone())
        }
        Widget::SegmentedControl { rect, id, items, .. } if rect.contains(px, py) && !items.is_empty() => {
            let seg_w = (rect.w - 4.0).max(1.0) / items.len() as f32;
            let idx = (((px - rect.x - 2.0) / seg_w).floor().max(0.0) as usize).min(items.len() - 1);
            Some(format!("{id}#seg{idx}"))
        }
        Widget::Sidebar { rect, id, .. } if rect.contains(px, py) => {
            let idx = ((py - rect.y - 8.0) / 38.0).floor().max(0.0) as usize;
            Some(format!("{id}#row{idx}"))
        }
        _ => None,
    }
}

fn slider_ratio_from_x(rect: Rect, px: f32) -> f32 {
    let knob_r = 10.5_f32;
    let span = (rect.w - knob_r * 2.0).max(1.0);
    ((px - (rect.x + knob_r)) / span).clamp(0.0, 1.0)
}

fn find_slider_value(widgets: &[Widget], target_id: &str, px: f32) -> Option<WidgetAction> {
    for w in widgets {
        match w {
            Widget::Slider { rect, id, .. } if id == target_id => {
                return Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Float(slider_ratio_from_x(*rect, px)),
                });
            }
            Widget::Card { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Popover { children, .. } => {
                if let Some(a) = find_slider_value(children, target_id, px) {
                    return Some(a);
                }
            }
            Widget::Grid {
                rect,
                columns,
                gap,
                cell_height,
                children,
            } => {
                let cols = (*columns).max(1);
                let cell_w = ((rect.w - *gap * (cols as f32 - 1.0)) / cols as f32).max(16.0);
                for (i, child) in children.iter().enumerate() {
                    let col = (i % cols) as f32;
                    let row = (i / cols) as f32;
                    let cell_rect = Rect::new(
                        rect.x + col * (cell_w + *gap),
                        rect.y + row * (*cell_height + *gap),
                        cell_w,
                        *cell_height,
                    );
                    if let Widget::Slider { id, .. } = child {
                        if id == target_id {
                            return Some(WidgetAction {
                                id: id.clone(),
                                value: ActionValue::Float(slider_ratio_from_x(cell_rect, px)),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn hit_press_node(
    widget: &Widget,
    theme: &RageTheme,
    ui: &mut UiInteraction,
    px: f32,
    py: f32,
    res: &mut HitResult,
) -> bool {
    match widget {
        Widget::TitleBar { rect, .. } if rect.contains(px, py) => {
            let btns = titlebar_button_centers(
                *rect,
                theme.shell.buttons_side,
                theme.geometry.window_button_size,
                theme.geometry.colored_window_controls,
            );
            let r = if theme.geometry.colored_window_controls {
                10.0_f32
            } else {
                theme.geometry.window_button_size * 0.5 + 1.0
            };
            for (cx, cy, op) in btns {
                if ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() <= r {
                    res.window_op = Some(op);
                    res.needs_redraw = true;
                    return true;
                }
            }
            res.window_op = Some(WindowOp::Move);
            return true;
        }
        Widget::Button { rect, id, .. }
        | Widget::Swatch { rect, id, .. }
        | Widget::ThemePreview { rect, id, .. }
        | Widget::IconTile { rect, id, .. }
            if rect.contains(px, py) =>
        {
            ui.pressed_id = Some(id.clone());
            ui.focused_widget_id = Some(id.clone());
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Trigger,
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::Toggle { rect, id, checked } if rect.contains(px, py) => {
            ui.focused_widget_id = Some(id.clone());
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Bool(!checked),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::CheckBox { rect, id, checked, .. } if rect.contains(px, py) => {
            ui.focused_widget_id = Some(id.clone());
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Bool(!checked),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::SegmentedControl { rect, id, items, .. } if rect.contains(px, py) && !items.is_empty() => {
            ui.focused_widget_id = Some(id.clone());
            let seg_w = (rect.w - 4.0).max(1.0) / items.len() as f32;
            let idx = (((px - rect.x - 2.0) / seg_w).floor().max(0.0) as usize).min(items.len() - 1);
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Index(idx),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::ComboBox {
            rect,
            id,
            options,
            expanded,
            ..
        } => {
            if *expanded && !options.is_empty() {
                let row_h = 28.0;
                let pop_rect = combobox_popup_rect(*rect, options.len(), ui.viewport_height);
                if pop_rect.contains(px, py) {
                    let rel_y = py - pop_rect.y - 5.0;
                    if rel_y >= 0.0 {
                        let idx = (rel_y / row_h) as usize;
                        if idx < options.len() {
                            res.action = Some(WidgetAction {
                                id: id.clone(),
                                value: ActionValue::Index(idx),
                            });
                            res.needs_redraw = true;
                            return true;
                        }
                    }
                }
            }
            if rect.contains(px, py) {
                ui.focused_widget_id = Some(id.clone());
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Bool(!expanded),
                });
                res.needs_redraw = true;
                return true;
            }
        }
        Widget::NavigationButtons {
            rect,
            id,
            can_back,
            can_forward,
        } if rect.contains(px, py) => {
            let is_back = px < rect.x + rect.w * 0.5;
            if (is_back && *can_back) || (!is_back && *can_forward) {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Index(if is_back { 0 } else { 1 }),
                });
                res.needs_redraw = true;
            }
            return true;
        }
        Widget::ConfirmDialog { rect, id, .. } if rect.contains(px, py) => {
            let btn_h = 30.0;
            let btn_w = ((rect.w - 48.0) * 0.5).max(80.0);
            let by = rect.y + rect.h - btn_h - 16.0;
            let cancel_r = Rect::new(rect.x + 16.0, by, btn_w, btn_h);
            let confirm_r = Rect::new(rect.x + rect.w - 16.0 - btn_w, by, btn_w, btn_h);
            if confirm_r.contains(px, py) {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Bool(true),
                });
                res.needs_redraw = true;
            } else if cancel_r.contains(px, py) {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Bool(false),
                });
                res.needs_redraw = true;
            }
            return true;
        }
        Widget::Slider { rect, id, .. } if rect.contains(px, py) => {
            ui.active_slider_id = Some(id.clone());
            let ratio = slider_ratio_from_x(*rect, px);
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Float(ratio),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::TextInput { rect, id, text, placeholder } if rect.contains(px, py) => {
            let is_search = placeholder.to_lowercase().contains("search")
                || placeholder.to_lowercase().contains("filter");
            if is_search && !text.is_empty() && px >= rect.x + rect.w - 30.0 {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Text(String::new()),
                });
            }
            ui.focused_input_id = Some(id.clone());
            ui.focused_widget_id = Some(id.clone());
            res.needs_redraw = true;
            return true;
        }
        Widget::Sidebar {
            rect, id, items, ..
        } if rect.contains(px, py) => {
            let rel_y = py - rect.y - 8.0;
            if rel_y >= 0.0 {
                let idx = (rel_y / 38.0) as usize;
                if idx < items.len() {
                    res.action = Some(WidgetAction {
                        id: id.clone(),
                        value: ActionValue::Index(idx),
                    });
                    res.needs_redraw = true;
                    return true;
                }
            }
            return true;
        }
        Widget::SplitSidebar {
            rect, id, items, ..
        } if rect.contains(px, py) => {
            let rel_y = py - rect.y - 6.0;
            if rel_y >= 0.0 {
                let idx = (rel_y / 37.0) as usize;
                let item_bottom = rect.y + 6.0 + idx as f32 * 37.0 + 34.0;
                if idx < items.len() && item_bottom <= rect.y + rect.h {
                    res.action = Some(WidgetAction {
                        id: id.clone(),
                        value: ActionValue::Index(idx),
                    });
                    res.needs_redraw = true;
                    return true;
                }
            }
            return true;
        }
        Widget::ScrollArea { rect, children } if rect.contains(px, py) => {
            for c in children.iter().rev() {
                if hit_press_node(c, theme, ui, px, py, res) {
                    return true;
                }
            }
            return false;
        }
        Widget::Card { rect, children } | Widget::Popover { rect, children }
            if rect.contains(px, py) =>
        {
            for c in children.iter().rev() {
                if hit_press_node(c, theme, ui, px, py, res) {
                    return true;
                }
            }
            return true;
        }
        Widget::Grid {
            rect,
            columns,
            gap,
            cell_height,
            children,
        } if rect.contains(px, py) => {
            let cols = (*columns).max(1);
            let cell_w = ((rect.w - *gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(1.0);
            for (i, c) in children.iter().enumerate() {
                let mut cloned = c.clone();
                let r = i / cols;
                let col = i % cols;
                cloned.set_rect(Rect::new(
                    rect.x + col as f32 * (cell_w + *gap),
                    rect.y + r as f32 * (*cell_height + *gap),
                    cell_w,
                    *cell_height,
                ));
                if hit_press_node(&cloned, theme, ui, px, py, res) {
                    return true;
                }
            }
            return true;
        }
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatches_button_toggle_and_titlebar_hits() {
        let theme = RageTheme::default();
        let mut ui = UiInteraction::default();
        let tree = vec![
            Widget::TitleBar {
                rect: Rect::new(0.0, 0.0, 600.0, 40.0),
                title: "Settings".into(),
                split_sidebar: None,
            },
            Widget::Toggle {
                rect: Rect::new(20.0, 60.0, 42.0, 24.0),
                id: "dark_mode".into(),
                checked: false,
            },
        ];

        // Close button center is at x = 9 + 11 = 20, y = 20
        let hit_close = handle_pointer_press(&tree, &theme, &mut ui, 20.0, 20.0);
        assert_eq!(hit_close.window_op, Some(WindowOp::Close));

        let hit_toggle = handle_pointer_press(&tree, &theme, &mut ui, 35.0, 72.0);
        assert_eq!(
            hit_toggle.action,
            Some(WidgetAction {
                id: "dark_mode".into(),
                value: ActionValue::Bool(true),
            })
        );
    }

    #[test]
    fn combobox_flips_upward_near_bottom_and_dismisses_outside() {
        let theme = RageTheme::default();
        let mut ui = UiInteraction::default();
        ui.viewport_height = 240.0;
        let combo_rect = Rect::new(20.0, 190.0, 180.0, 32.0);
        let options = vec!["Alpha".into(), "Beta".into(), "Gamma".into()];
        let pop = combobox_popup_rect(combo_rect, options.len(), ui.viewport_height);
        // Should open upward above combo_rect when below would exceed viewport_height = 240
        assert!(pop.y + pop.h <= combo_rect.y);

        let tree = vec![Widget::ScrollArea {
            rect: Rect::new(0.0, 0.0, 400.0, 240.0),
            children: vec![Widget::ComboBox {
                rect: combo_rect,
                id: "tz".into(),
                options,
                selected: 0,
                expanded: true,
            }],
        }];

        // Clicking an item inside the upward-flipped popup selects Index(1)
        let pick = handle_pointer_press(&tree, &theme, &mut ui, 50.0, pop.y + 5.0 + 28.0 + 10.0);
        assert_eq!(
            pick.action,
            Some(WidgetAction {
                id: "tz".into(),
                value: ActionValue::Index(1),
            })
        );

        // Clicking outside dismisses expanded ComboBox inside ScrollArea with Bool(false)
        let dismiss = handle_pointer_press(&tree, &theme, &mut ui, 10.0, 10.0);
        assert_eq!(
            dismiss.action,
            Some(WidgetAction {
                id: "tz".into(),
                value: ActionValue::Bool(false),
            })
        );
    }
}
