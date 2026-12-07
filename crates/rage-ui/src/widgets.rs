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
    /// Centered optical glass modal dialog with backdrop scrim, title, close button, and nested children.
    Modal {
        rect: Rect,
        id: String,
        title: String,
        children: Vec<Widget>,
    },
    /// Bottom-anchored sliding glass sheet with backdrop scrim, grab handle, title, and nested children.
    Sheet {
        rect: Rect,
        id: String,
        title: String,
        children: Vec<Widget>,
    },
    /// Floating right-click context menu (`(label, is_destructive)`; `"---"` renders a separator).
    ContextMenu {
        rect: Rect,
        id: String,
        items: Vec<(String, bool)>,
    },
    /// Capsule glass action button with optional icon, custom tint, destructive styling, or spinner.
    GlassButton {
        rect: Rect,
        id: String,
        label: String,
        tint: Option<Color>,
        icon: Option<IconKind>,
        destructive: bool,
        loading: bool,
    },
    /// Capsule navigation tab bar with icon+label tabs and lifting glass selection pill.
    TabBar {
        rect: Rect,
        id: String,
        items: Vec<(String, IconKind)>,
        selected: usize,
    },
    /// Dual-button capsule stepper (`-` | `+`) emitting `Bool(false)` on decrement and `Bool(true)` on increment.
    Stepper {
        rect: Rect,
        id: String,
        value: i32,
        min: i32,
        max: i32,
    },
    /// Radio button group in vertical or horizontal layout emitting `ActionValue::Index(idx)`.
    RadioGroup {
        rect: Rect,
        id: String,
        options: Vec<String>,
        selected: usize,
        horizontal: bool,
    },
    /// Radial spoke activity indicator animated via `UiInteraction::now`.
    Spinner {
        rect: Rect,
    },
}

/// Interactive press/drag tracking for an optical capsule switch.
#[derive(Debug, Clone)]
pub struct SwitchDragState {
    pub id: String,
    pub track_rect: Rect,
    pub initial_checked: bool,
    pub start_x: f32,
    pub current_pos: f32,
    pub dragged: bool,
}

/// Pointer, focus, and animation state across frames.
#[derive(Debug)]
pub struct UiInteraction {
    pub pointer_x: f32,
    pub pointer_y: f32,
    pub hovered_id: Option<String>,
    pub pressed_id: Option<String>,
    pub active_slider_id: Option<String>,
    pub active_switch: Option<SwitchDragState>,
    pub focused_input_id: Option<String>,
    pub focused_widget_id: Option<String>,
    pub keyboard_focus: bool,
    pub active_window: bool,
    pub scale_factor: i32,
    pub viewport_height: f32,
    pub now: Instant,
    pub caret_epoch: Instant,
    pub anim: RefCell<AnimationState>,
}

impl Default for UiInteraction {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            pointer_x: -1.0,
            pointer_y: -1.0,
            hovered_id: None,
            pressed_id: None,
            active_slider_id: None,
            active_switch: None,
            focused_input_id: None,
            focused_widget_id: None,
            keyboard_focus: false,
            active_window: true,
            scale_factor: 1,
            viewport_height: 800.0,
            now,
            caret_epoch: now,
            anim: RefCell::new(AnimationState::default()),
        }
    }
}

const CARET_BLINK_HALF_MS: u128 = 530;
const CARET_BLINK_PERIOD_MS: u128 = CARET_BLINK_HALF_MS * 2;

/// Returns whether a focused text caret should be visible for `(now, epoch)`.
pub fn caret_blink_visible(now: Instant, epoch: Instant) -> bool {
    (now.saturating_duration_since(epoch).as_millis() % CARET_BLINK_PERIOD_MS) < CARET_BLINK_HALF_MS
}

/// Returns milliseconds remaining until the next caret visibility toggle.
pub fn millis_until_caret_toggle_at(now: Instant, epoch: Instant) -> u64 {
    let phase = (now.saturating_duration_since(epoch).as_millis() % CARET_BLINK_PERIOD_MS) as u64;
    let half = CARET_BLINK_HALF_MS as u64;
    half - (phase % half)
}

/// Returns `true` when a text input represents a search/filter/find field regardless of UI language.
pub fn is_search_field(id: &str, placeholder: &str) -> bool {
    let id_low = id.to_ascii_lowercase();
    if id_low == "search"
        || id_low == "find"
        || id_low.ends_with("_search")
        || id_low.starts_with("search_")
    {
        return true;
    }
    let ph = placeholder.to_lowercase();
    ph.contains("search")
        || ph.contains("filter")
        || ph.contains("find")
        || ph.contains("поиск")
        || ph.contains("пошук")
        || ph.contains("фильтр")
}

impl UiInteraction {
    pub fn animate(&self, key: &str, target: f32, duration_ms: f32, easing: Easing) -> f32 {
        self.anim
            .borrow_mut()
            .track(key, target, duration_ms, easing, self.now)
    }

    pub fn set_anim_immediate(&self, key: &str, value: f32) {
        self.anim.borrow_mut().set_immediate(key, value, self.now);
    }

    pub fn begin_switch_drag(&mut self, id: &str, track_rect: Rect, checked: bool, px: f32) {
        self.now = Instant::now();
        self.pressed_id = Some(id.to_string());
        self.active_switch = Some(SwitchDragState {
            id: id.to_string(),
            track_rect,
            initial_checked: checked,
            start_x: px,
            current_pos: if checked { 1.0 } else { 0.0 },
            dragged: false,
        });
    }

    pub fn update_switch_drag(&mut self, px: f32) -> bool {
        let Some(sw) = &mut self.active_switch else {
            return false;
        };
        let dx = px - sw.start_x;
        if dx.abs() >= 3.0 {
            sw.dragged = true;
        }
        let thumb_w = switch_thumb_w(sw.track_rect);
        let travel = (sw.track_rect.w - 4.0 - thumb_w).max(1.0);
        let base = if sw.initial_checked { 1.0 } else { 0.0 };
        sw.current_pos = rubber_band_unit(base + dx / travel);
        let id = sw.id.clone();
        let pos = sw.current_pos;
        let dragged = sw.dragged;
        self.now = Instant::now();
        if dragged {
            self.set_anim_immediate(&format!("sw_pos:{id}"), pos);
        }
        true
    }

    /// Completes an active switch drag/tap and returns `(id, new_checked, changed)`.
    pub fn finish_switch_drag(&mut self) -> Option<(String, bool, bool)> {
        let sw = self.active_switch.take()?;
        self.now = Instant::now();
        if self.pressed_id.as_deref() == Some(sw.id.as_str()) {
            self.pressed_id = None;
        }
        let new_checked = if sw.dragged {
            sw.current_pos >= 0.5
        } else {
            !sw.initial_checked
        };
        let changed = new_checked != sw.initial_checked;
        Some((sw.id, new_checked, changed))
    }

    pub fn any_animations_active(&self) -> bool {
        self.anim.borrow().any_active(self.now)
    }

    pub fn reset_caret_blink(&mut self) {
        let now = Instant::now();
        self.now = now;
        self.caret_epoch = now;
    }

    pub fn caret_visible(&self) -> bool {
        self.active_window && caret_blink_visible(self.now, self.caret_epoch)
    }

    pub fn millis_until_caret_toggle(&self) -> u64 {
        millis_until_caret_toggle_at(self.now, self.caret_epoch)
    }
}

/// Result of routing a pointer press or motion through the widget tree.
#[derive(Debug, Default)]
pub struct HitResult {
    pub window_op: Option<WindowOp>,
    pub action: Option<WidgetAction>,
    pub needs_redraw: bool,
}

pub fn switch_thumb_w(track_rect: Rect) -> f32 {
    let thumb_h = (track_rect.h - 4.0).max(12.0);
    (track_rect.w * 0.597)
        .round()
        .clamp(thumb_h, (track_rect.w - 6.0).max(thumb_h))
}

fn rubber_band_unit(raw: f32) -> f32 {
    if (0.0..=1.0).contains(&raw) {
        return raw;
    }
    let clamped = raw.clamp(0.0, 1.0);
    let over = raw - clamped;
    clamped + over.signum() * (over.abs() * 0.24 / (1.0 + over.abs() * 1.4))
}

fn lens_expanded_rect(rect: Rect, lift_t: f32, opaque_rest: bool) -> Rect {
    let lift = lift_t.clamp(0.0, 1.0);
    let grow = if opaque_rest { 0.385 } else { 0.16 };
    let w = rect.w * (1.0 + grow * lift);
    let h = rect.h * (1.0 + grow * lift);
    Rect::new(
        rect.x - (w - rect.w) * 0.5,
        rect.y - (h - rect.h) * 0.5,
        w,
        h,
    )
}

fn toggle_visual_rect(rect: Rect) -> Rect {
    let sh = rect.h.clamp(26.0, 28.0);
    let sw = (sh * (160.0 / 67.0)).round().max(rect.w);
    let sx = if sw > rect.w {
        rect.x + rect.w - sw
    } else {
        rect.x + (rect.w - sw) * 0.5
    };
    let sy = rect.y + (rect.h - sh) * 0.5;
    Rect::new(sx, sy, sw, sh)
}

fn paint_pill_lens(canvas: &mut Canvas<'_>, rect: Rect, lift_t: f32, is_dark: bool, opaque_rest: bool) {
    let lift = lift_t.clamp(0.0, 1.0);
    let lens = lens_expanded_rect(rect, lift, opaque_rest);
    let (x, y, w, h) = (lens.x, lens.y, lens.w, lens.h);
    let r = h * 0.5;

    let clear_shadow = !opaque_rest || lift > 0.04;
    let sh_spread = if opaque_rest {
        (6.0 + 7.0 * lift).round() as i32
    } else {
        (8.0 * lift).round() as i32
    };
    let sh_alpha = if opaque_rest {
        0.18 + 0.05 * lift
    } else {
        0.16 * lift
    };
    canvas.draw_outer_pill_shadow(x, y, w, h, r, sh_spread, 1.8 + 2.8 * lift, sh_alpha, clear_shadow);

    let white = Color::from_rgb_hex(0xFFFFFF);
    if opaque_rest {
        let face_alpha = (1.0 - 0.94 * lift).clamp(0.06, 1.0);
        canvas.fill_rounded_rect(x, y, w, h, r, white.with_alpha(face_alpha));
    }

    if lift > 0.02 {
        if !opaque_rest {
            let wash_a = if is_dark { 0.10 * lift } else { 0.09 * lift };
            if wash_a > 0.005 {
                canvas.fill_rounded_rect(x, y, w, h, r, white.with_alpha(wash_a));
            }
        }
        canvas.fill_rounded_gradient(
            x,
            y,
            w,
            h,
            r,
            white.with_alpha(0.14 * lift),
            white.with_alpha(0.01 * lift),
        );
        // Subtle inner bottom gleam + crisp 1.45px specular bevel rim
        canvas.stroke_rounded_rect(
            x + 1.0,
            y + 1.0,
            (w - 2.0).max(1.0),
            (h - 2.0).max(1.0),
            (r - 1.0).max(1.0),
            0.9,
            white.with_alpha(0.32 * lift),
        );
        canvas.stroke_rounded_rect(
            x,
            y,
            w,
            h,
            r,
            1.45,
            white.with_alpha(0.86 * lift),
        );
    } else if opaque_rest && is_dark {
        canvas.stroke_rounded_rect(x, y, w, h, r, 0.75, white.with_alpha(0.45));
    }
}

/// Renders a thumb pill that smoothly morphs from opaque white at rest (`lift_t = 0.0`)
/// into a clear specular glass lens (`lift_t = 1.0`) letting underlying track shine through.
pub fn draw_glass_pill_lens(canvas: &mut Canvas<'_>, rect: Rect, lift_t: f32, is_dark: bool) {
    paint_pill_lens(canvas, rect, lift_t, is_dark, true);
}

/// Renders an elongated capsule switch with press-and-hold lens lift, magnified track
/// refraction, horizontal drag rubber-banding, live midpoint color crossfade, and spring settle.
#[allow(clippy::too_many_arguments)]
pub fn draw_animated_switch(
    canvas: &mut Canvas<'_>,
    ui: &UiInteraction,
    id: &str,
    track_rect: Rect,
    checked: bool,
    is_dark: bool,
    accent: Color,
    focused: bool,
) {
    let (sx, sy, sw, sh) = (track_rect.x, track_rect.y, track_rect.w, track_rect.h);
    let dragging_pos = ui
        .active_switch
        .as_ref()
        .filter(|s| s.id == id && s.dragged)
        .map(|s| s.current_pos);
    let is_dragging = ui.active_switch.as_ref().is_some_and(|s| s.id == id);
    let held = is_dragging || ui.pressed_id.as_deref() == Some(id);
    let lift_t = ui.animate(
        &format!("sw_lift:{id}"),
        if held { 1.0 } else { 0.0 },
        if held { 110.0 } else { 200.0 },
        Easing::SpringSnappy,
    );
    let pos_t = if let Some(dpos) = dragging_pos {
        dpos
    } else {
        ui.animate(
            &format!("sw_pos:{id}"),
            if checked { 1.0 } else { 0.0 },
            220.0,
            Easing::Spring,
        )
    };
    let col_target = if dragging_pos.is_some() {
        if pos_t >= 0.5 { 1.0 } else { 0.0 }
    } else if checked {
        1.0
    } else {
        0.0
    };
    let col_t = ui.animate(&format!("sw_col:{id}"), col_target, 150.0, Easing::InOutCubic);

    let off_col = if is_dark {
        Color::from_rgba8(235, 235, 245, 76)
    } else {
        Color::from_rgba8(120, 120, 128, 72)
    };
    let on_col = Color::from_rgb_hex(if is_dark { 0x30D158 } else { 0x34C759 });
    let track = Color {
        r: off_col.r + (on_col.r - off_col.r) * col_t,
        g: off_col.g + (on_col.g - off_col.g) * col_t,
        b: off_col.b + (on_col.b - off_col.b) * col_t,
        a: off_col.a + (on_col.a - off_col.a) * col_t,
    };

    let thumb_h = (sh - 4.0).max(12.0);
    let thumb_w = switch_thumb_w(track_rect);
    let travel = (sw - 4.0 - thumb_w).max(0.0);
    let thumb_x = sx + 2.0 + travel * pos_t.clamp(-0.15, 1.15);
    let thumb_y = sy + (sh - thumb_h) * 0.5;
    let thumb_r = Rect::new(thumb_x, thumb_y, thumb_w, thumb_h);

    if lift_t > 0.02 {
        let lens = lens_expanded_rect(thumb_r, lift_t, true);
        let ex_alpha = (lift_t * 1.4).clamp(0.0, 1.0);
        canvas.fill_rounded_rect_excluding_pill(
            sx,
            sy,
            sw,
            sh,
            sh * 0.5,
            lens.x,
            lens.y,
            lens.w,
            lens.h,
            lens.h * 0.5,
            ex_alpha,
            track,
        );
        let mag_w = sw * (0.86 + 0.08 * lift_t);
        let mag_h = sh * (0.46 + 0.24 * lift_t);
        let mag_x = sx + (sw - mag_w) * 0.5;
        let mag_y = sy + (sh - mag_h) * 0.5;
        let clip_w = (lens.w - 2.4).max(1.0);
        let clip_h = (lens.h - 2.4).max(1.0);
        canvas.fill_pill_clipped_pill(
            mag_x,
            mag_y,
            mag_w,
            mag_h,
            mag_h * 0.5,
            lens.x + 1.2,
            lens.y + 1.2,
            clip_w,
            clip_h,
            (clip_h * 0.5).max(1.0),
            track.with_alpha((track.a * lift_t).clamp(0.0, 1.0)),
        );
    } else {
        canvas.fill_rounded_rect(sx, sy, sw, sh, sh * 0.5, track);
    }

    draw_glass_pill_lens(canvas, thumb_r, lift_t, is_dark);

    if focused {
        let ring = if is_dark {
            Color::from_rgb_hex(0xFFFFFF).with_alpha(0.50)
        } else {
            accent.with_alpha(0.55)
        };
        canvas.stroke_rounded_rect(sx - 2.0, sy - 2.0, sw + 4.0, sh + 4.0, sh * 0.5 + 2.0, 2.0, ring);
    }
}

/// Renders an 8-spoke radial spinner centered at `(cx, cy)`.
/// Draws an 8-blade clockwise radial activity spinner matching native shell/app glass surfaces.
pub fn draw_radial_spinner(canvas: &mut Canvas<'_>, cx: f32, cy: f32, radius: f32, color: Color, now: Instant) {
    static SPINNER_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let epoch = *SPINNER_EPOCH.get_or_init(Instant::now);
    let elapsed_ms = now.saturating_duration_since(epoch).as_millis() as usize;

    let spokes = 8_usize;
    let step = (elapsed_ms / 100) % spokes;
    let r_in = (radius * 0.40).max(2.0);
    let r_out = (radius * 0.88).max(r_in + 2.0);
    let stroke = (radius * 0.22).clamp(1.6, 3.8);
    for i in 0..spokes {
        let ang = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::TAU / spokes as f32;
        let age = (spokes + step - i) % spokes;
        let t = 1.0 - (age as f32 / (spokes - 1) as f32);
        let alpha = 0.16 + 0.84 * t * t;
        canvas.draw_line(
            cx + ang.cos() * r_in,
            cy + ang.sin() * r_in,
            cx + ang.cos() * r_out,
            cy + ang.sin() * r_out,
            stroke,
            color.with_alpha(color.a * alpha),
        );
    }
}

/// Draws a native text input or optical glass Search Field capsule with clear badge and keyboard-only focus ring.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_field(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    ui: &UiInteraction,
    rect: Rect,
    id: &str,
    text: &str,
    placeholder: &str,
    opacity: f32,
) {
    let palette = theme.palette();
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let focused = ui.focused_input_id.as_deref() == Some(id)
        || ui.focused_widget_id.as_deref() == Some(id);
    let is_search = is_search_field(id, placeholder);
    let radius = rect.h * 0.5;
    let cy = rect.y + rect.h * 0.5;
    let alpha_scale = opacity.clamp(0.0, 1.0);
    let scale_a = |c: Color| c.with_alpha(c.a * alpha_scale);

    if is_search {
        if alpha_scale >= 0.99 {
            canvas.draw_outer_pill_shadow(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                radius,
                4,
                1.0,
                if is_dark { 0.14 } else { 0.08 },
                true,
            );
            let tint = if is_dark {
                Color::from_rgba8(110, 110, 110, if focused { 112 } else { 89 })
            } else {
                Color::from_rgba8(255, 255, 255, if focused { 244 } else { 224 })
            };
            canvas.fill_glass_surface(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                radius,
                false,
                tint,
                is_dark,
                if is_dark { 0.52 } else { 0.24 },
                Some((ui.pointer_x, ui.pointer_y)),
            );
        } else {
            let fill = if is_dark {
                Color::from_rgba8(110, 110, 110, if focused { 112 } else { 89 })
            } else {
                Color::from_rgba8(255, 255, 255, if focused { 244 } else { 226 })
            };
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, scale_a(fill));
        }

        canvas.fill_rounded_gradient(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            radius,
            scale_a(Color::from_rgba8(0, 0, 0, if is_dark { 14 } else { 4 })),
            scale_a(Color::from_rgba8(255, 255, 255, if is_dark { 10 } else { 22 })),
        );
        let inner_rim = scale_a(Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.22 } else { 0.85 }));
        canvas.stroke_rounded_rect(
            rect.x + 0.75,
            rect.y + 0.75,
            (rect.w - 1.5).max(1.0),
            (rect.h - 1.5).max(1.0),
            (radius - 0.75).max(1.0),
            0.75,
            inner_rim,
        );
        let outer = scale_a(Color::from_rgba8(0, 0, 0, if is_dark { 72 } else { 22 }));
        canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, 0.75, outer);

        if focused && ui.keyboard_focus {
            let ring = scale_a(if is_dark {
                Color::from_rgba8(255, 255, 255, 128)
            } else {
                Color::from_rgba8(0, 0, 0, 102)
            });
            canvas.stroke_rounded_rect(
                rect.x - 2.0,
                rect.y - 2.0,
                rect.w + 4.0,
                rect.h + 4.0,
                radius + 2.0,
                2.0,
                ring,
            );
        }
    } else {
        let fill = if is_dark {
            Color::from_rgba8(110, 110, 110, if focused { 102 } else { 89 })
        } else {
            Color::from_rgba8(244, 244, 246, if focused { 250 } else { 240 })
        };
        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, scale_a(fill));
        canvas.fill_rounded_gradient(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            radius,
            scale_a(Color::from_rgba8(0, 0, 0, if is_dark { 18 } else { 8 })),
            scale_a(Color::from_rgba8(255, 255, 255, if is_dark { 12 } else { 32 })),
        );
        if focused {
            canvas.stroke_rounded_rect(
                rect.x - 2.0,
                rect.y - 2.0,
                rect.w + 4.0,
                rect.h + 4.0,
                radius + 2.0,
                2.2,
                scale_a(palette.accent.with_alpha(0.30)),
            );
            canvas.stroke_rounded_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                radius,
                1.35,
                scale_a(palette.accent),
            );
        } else {
            let inner_rim = scale_a(Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.16 } else { 0.58 }));
            canvas.stroke_rounded_rect(
                rect.x + 0.75,
                rect.y + 0.75,
                (rect.w - 1.5).max(1.0),
                (rect.h - 1.5).max(1.0),
                (radius - 0.75).max(1.0),
                0.75,
                inner_rim,
            );
            let outer = scale_a(Color::from_rgba8(0, 0, 0, if is_dark { 64 } else { 24 }));
            canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, 0.75, outer);
        }
    }

    let ph_col = scale_a(if is_search {
        if is_dark {
            Color::from_rgba8(255, 255, 255, 168)
        } else {
            Color::from_rgba8(0, 0, 0, 128)
        }
    } else {
        palette.placeholder_text
    });
    let fg_col = scale_a(if is_search {
        if is_dark {
            Color::from_rgb_hex(0xFFFFFF)
        } else {
            Color::from_rgba8(0, 0, 0, 224)
        }
    } else {
        palette.text_primary
    });
    let left_pad = (rect.h * 0.35).clamp(12.0, 16.0);
    let text_x = if is_search {
        draw_glyph_icon(
            canvas,
            rect.x + left_pad + 7.5,
            cy,
            15.0,
            IconKind::Search,
            ph_col,
        );
        if !text.is_empty() {
            let hov_clear = rect.contains(ui.pointer_x, ui.pointer_y)
                && ui.pointer_x >= rect.x + rect.w - 32.0;
            let clear_col = scale_a(if is_dark {
                Color::from_rgba8(255, 255, 255, if hov_clear { 216 } else { 140 })
            } else {
                Color::from_rgba8(0, 0, 0, if hov_clear { 200 } else { 128 })
            });
            draw_glyph_icon(
                canvas,
                rect.x + rect.w - left_pad - 6.0,
                cy,
                14.0,
                IconKind::Clear,
                clear_col,
            );
        }
        rect.x + left_pad + 23.0
    } else {
        rect.x + 14.0
    };
    let font_px = if is_search && rect.h >= 36.0 { 13.5 } else { 12.5 };
    let pad_right = if is_search && !text.is_empty() {
        (left_pad + 18.0).max(32.0)
    } else {
        14.0
    };
    let max_text_w = (rect.x + rect.w - pad_right - text_x).max(16.0);
    let visible_text = if text.is_empty() {
        fonts.elide_text(placeholder, max_text_w, font_px, false)
    } else {
        let mut start_idx = 0usize;
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        while start_idx < chars.len()
            && fonts.measure_width(&text[chars[start_idx].0..], font_px) > max_text_w
        {
            start_idx += 1;
        }
        if start_idx < chars.len() {
            text[chars[start_idx].0..].to_string()
        } else {
            String::new()
        }
    };
    let baseline_y = cy + font_px * 0.36;
    canvas.draw_text(
        fonts,
        &visible_text,
        text_x,
        baseline_y,
        font_px,
        if text.is_empty() { ph_col } else { fg_col },
    );
    if focused && ui.caret_visible() {
        let caret_x = if text.is_empty() {
            text_x
        } else {
            (text_x + 1.0 + fonts.measure_width(&visible_text, font_px))
                .min(rect.x + rect.w - pad_right)
        };
        let caret_h = (font_px + 3.5).min((rect.h - 8.0).max(8.0));
        canvas.fill_rounded_rect(
            caret_x,
            rect.y + (rect.h - caret_h) * 0.5,
            1.5,
            caret_h,
            0.5,
            scale_a(palette.accent),
        );
    }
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
            | Self::Modal { rect, .. }
            | Self::Sheet { rect, .. }
            | Self::ContextMenu { rect, .. }
            | Self::GlassButton { rect, .. }
            | Self::TabBar { rect, .. }
            | Self::Stepper { rect, .. }
            | Self::RadioGroup { rect, .. }
            | Self::Spinner { rect } => *rect,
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
            | Self::Modal { rect, .. }
            | Self::Sheet { rect, .. }
            | Self::ContextMenu { rect, .. }
            | Self::GlassButton { rect, .. }
            | Self::TabBar { rect, .. }
            | Self::Stepper { rect, .. }
            | Self::RadioGroup { rect, .. }
            | Self::Spinner { rect } => *rect = new_rect,
        }
    }

    pub fn draw(&self, canvas: &mut Canvas<'_>, fonts: &mut FontCache, theme: &RageTheme, ui: &UiInteraction) {
        let palette = theme.palette();
        let geom = theme.geometry;
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let fill_shape = |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, col: Color| {
            let is_capsule = r >= w.min(h) * 0.5 - 0.5;
            if geom.continuous_corners && !is_capsule {
                c.fill_continuous_rect(x, y, w, h, r, col);
            } else {
                c.fill_rounded_rect(x, y, w, h, r, col);
            }
        };
        let stroke_shape = |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, col: Color| {
            let is_capsule = r >= w.min(h) * 0.5 - 0.5;
            if geom.continuous_corners && !is_capsule {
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
                    let tb_bg = palette.surface_bg;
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
                            draw_glyph_icon(canvas, cx, cy, 8.5, glyph, Color::from_rgba8(0, 0, 0, 165));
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
                let scrolled_top = children.iter().any(|c| c.rect_bounds().y < rect.y - 1.0);
                let has_more_bottom = children
                    .iter()
                    .any(|c| c.rect_bounds().y + c.rect_bounds().h > rect.y + rect.h + 1.0);
                let prev = canvas.push_clip(rect.x, rect.y, rect.w, rect.h);
                for child in children {
                    child.draw(canvas, fonts, theme, ui);
                }
                if scrolled_top {
                    // Layered scroll-edge fade bands matching reference gradient feather
                    for (band_h, a) in [(22.0_f32, 0.14_f32), (14.0, 0.22), (8.0, 0.34), (4.0, 0.46)] {
                        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, band_h, 0.0, palette.window_bg.with_alpha(a));
                    }
                    canvas.fill_rounded_rect(rect.x + 6.0, rect.y, (rect.w - 12.0).max(0.0), 0.75, 0.0, palette.separator);
                }
                if has_more_bottom {
                    for (band_h, a) in [(16.0_f32, 0.12_f32), (10.0, 0.20), (5.0, 0.32)] {
                        let fy = (rect.y + rect.h - band_h).max(rect.y);
                        canvas.fill_rounded_rect(rect.x, fy, rect.w, band_h, 0.0, palette.window_bg.with_alpha(a));
                    }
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
                for (idx, item_rect, is_hdr) in split_sidebar_rows(*rect, items) {
                    let (label, icon) = &items[idx];
                    if is_hdr {
                        let title = label.strip_prefix("##").unwrap_or(label);
                        let elided = fonts.elide_text(title, (item_rect.w - 16.0).max(32.0), 11.5, true);
                        canvas.draw_text_bold(
                            fonts,
                            &elided,
                            item_rect.x + 10.0,
                            item_rect.y + 15.0,
                            11.5,
                            palette.text_secondary.with_alpha(0.72),
                        );
                        continue;
                    }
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
                        palette.accent
                    };
                    draw_glyph_icon(
                        canvas,
                        item_rect.x + 18.0,
                        item_rect.y + item_rect.h * 0.5,
                        16.0,
                        *icon,
                        icon_col,
                    );
                    let elided = fonts.elide_text(label, (item_rect.w - 44.0).max(32.0), 13.0, is_sel);
                    if is_sel {
                        canvas.draw_text_bold(fonts, &elided, item_rect.x + 36.0, item_rect.y + 22.0, 13.0, fg);
                    } else {
                        canvas.draw_text(fonts, &elided, item_rect.x + 36.0, item_rect.y + 22.0, 13.0, fg);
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
                let lift = ui.animate(
                    &format!("btn_s:{id}"),
                    if pressed { 1.0 } else if hovered { 0.35 } else { 0.0 },
                    200.0,
                    Easing::SpringSnappy,
                );
                let bx = rect.x - 1.4 * lift;
                let by = rect.y - 0.8 * lift;
                let bw = rect.w + 2.8 * lift;
                let bh = rect.h + 1.6 * lift;
                let radius = bh * 0.5;
                let bg = if *primary {
                    if pressed {
                        palette.accent.with_alpha(0.84)
                    } else if hovered {
                        palette.accent.with_alpha(0.92)
                    } else {
                        palette.accent
                    }
                } else if pressed {
                    if is_dark { Color::from_rgba8(150, 150, 150, 102) } else { Color::from_rgba8(236, 236, 240, 204) }
                } else if hovered {
                    if is_dark { Color::from_rgba8(135, 135, 140, 96) } else { Color::from_rgba8(242, 242, 246, 184) }
                } else if is_dark {
                    Color::from_rgba8(110, 110, 110, 89)
                } else {
                    Color::from_rgba8(252, 252, 252, 168)
                };
                if lift > 0.05 {
                    fill_shape(
                        canvas,
                        bx,
                        by + 1.5,
                        bw,
                        bh,
                        radius,
                        Color::from_rgba8(0, 0, 0, (22.0 * lift) as u8),
                    );
                }
                fill_shape(canvas, bx, by, bw, bh, radius, bg);
                if !*primary {
                    let rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.24 } else { 0.72 });
                    let outline = if is_dark { Color::from_rgba8(0, 0, 0, 51) } else { Color::from_rgba8(0, 0, 0, 18) };
                    stroke_shape(canvas, bx, by, bw, bh, radius, 0.75, outline);
                    stroke_shape(canvas, bx + 0.5, by + 0.5, (bw - 1.0).max(1.0), (bh - 1.0).max(1.0), (radius - 0.5).max(1.0), 0.75, rim);
                }
                if focused {
                    stroke_shape(
                        canvas,
                        bx - 1.5,
                        by - 1.5,
                        bw + 3.0,
                        bh + 3.0,
                        radius + 1.5,
                        1.5,
                        palette.accent.with_alpha(0.55),
                    );
                }
                let elided = fonts.elide_text(label, (bw - 14.0).max(16.0), 12.5, *primary);
                let tw = if *primary {
                    fonts.measure_width_bold(&elided, 12.5)
                } else {
                    fonts.measure_width(&elided, 12.5)
                };
                let tx = bx + (bw - tw) * 0.5;
                let ty = by + bh * 0.5 + 12.5 * 0.36;
                let fg = if *primary {
                    Color::from_rgb_hex(0xFFFFFF)
                } else {
                    palette.text_primary
                };
                if *primary {
                    canvas.draw_text_bold(fonts, &elided, tx, ty, 12.5, fg);
                } else {
                    canvas.draw_text(fonts, &elided, tx, ty, 12.5, fg);
                }
            }
            Self::Toggle { rect, id, checked } => {
                let sw_rect = toggle_visual_rect(*rect);
                let focused = ui.focused_widget_id.as_deref() == Some(id.as_str());
                draw_animated_switch(
                    canvas,
                    ui,
                    id,
                    sw_rect,
                    *checked,
                    is_dark,
                    palette.accent,
                    focused,
                );
            }
            Self::Slider { rect, id, value } => {
                let v = value.clamp(0.0, 1.0);
                let track_h = 6.0;
                let track_y = rect.y + (rect.h - track_h) * 0.5;
                let track_off = if is_dark {
                    Color::from_rgba8(255, 255, 255, 26)
                } else {
                    Color::from_rgba8(0, 0, 0, 26)
                };
                canvas.fill_rounded_rect(rect.x, track_y, rect.w, track_h, 3.0, track_off);
                let knob_w = slider_thumb_w(*rect);
                let half_kw = knob_w * 0.5;
                let knob_cx = rect.x + half_kw + (rect.w - knob_w).max(0.0) * v;
                let fill_end = knob_cx.max(rect.x + track_h);
                canvas.fill_rounded_rect(rect.x, track_y, fill_end - rect.x, track_h, 3.0, palette.accent);

                let knob_h = 24.0_f32.min(rect.h.max(18.0));
                let pressed = ui.active_slider_id.as_deref() == Some(id.as_str());
                let lift_t = ui.animate(
                    &format!("sl_lift:{id}"),
                    if pressed { 1.0 } else { 0.0 },
                    220.0,
                    Easing::Spring,
                );
                let thumb_r = Rect::new(
                    knob_cx - half_kw,
                    rect.y + (rect.h - knob_h) * 0.5,
                    knob_w,
                    knob_h,
                );

                if lift_t > 0.02 {
                    // Clear magnified interior + 1.5x thickened track inside the lifted lens
                    let lens = lens_expanded_rect(thumb_r, lift_t, true);
                    let mag_h = track_h + 3.5 * lift_t;
                    let mag_y = rect.y + (rect.h - mag_h) * 0.5;
                    canvas.fill_rect_clipped_rounded(
                        lens.x,
                        lens.y,
                        lens.w,
                        lens.h,
                        lens.x,
                        lens.y,
                        lens.w,
                        lens.h,
                        lens.h * 0.5,
                        false,
                        palette.surface_bg.with_alpha(0.75 * lift_t),
                    );
                    if knob_cx < rect.x + rect.w {
                        canvas.fill_rect_clipped_rounded(
                            knob_cx,
                            mag_y,
                            (rect.x + rect.w - knob_cx).max(0.0),
                            mag_h,
                            lens.x,
                            lens.y,
                            lens.w,
                            lens.h,
                            lens.h * 0.5,
                            false,
                            track_off,
                        );
                    }
                    canvas.fill_rect_clipped_rounded(
                        rect.x,
                        mag_y,
                        (knob_cx - rect.x).max(0.0),
                        mag_h,
                        lens.x,
                        lens.y,
                        lens.w,
                        lens.h,
                        lens.h * 0.5,
                        false,
                        palette.accent,
                    );
                }

                draw_glass_pill_lens(canvas, thumb_r, lift_t, is_dark);
            }
            Self::TextInput {
                rect,
                id,
                text,
                placeholder,
            } => {
                draw_text_field(canvas, fonts, theme, ui, *rect, id, text, placeholder, 1.0);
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
                    Color::from_rgba8(255, 255, 255, 28)
                } else {
                    Color::from_rgba8(118, 118, 128, 31)
                };
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, track_col);
                let rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.14 } else { 0.45 });
                stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, 0.75, rim);

                let count = items.len();
                let seg_w = (rect.w - 4.0) / count as f32;
                let sel_idx = (*selected).min(count - 1);
                let glide_idx = ui.animate(&format!("seg:{id}"), sel_idx as f32, 240.0, Easing::Spring);
                let pressed = ui.pressed_id.as_deref() == Some(id.as_str());
                let lift_t = ui.animate(
                    &format!("seg_lift:{id}"),
                    if pressed { 1.0 } else { 0.0 },
                    220.0,
                    Easing::Spring,
                );

                let plate_x = rect.x + 2.0 + glide_idx.clamp(-0.08, count as f32 - 0.92) * seg_w;
                let plate_y = rect.y + 2.0;
                let plate_h = (rect.h - 4.0).max(8.0);
                let plate_rect = Rect::new(plate_x, plate_y, seg_w, plate_h);

                if lift_t < 0.85 {
                    let fade = (1.0 - lift_t).clamp(0.0, 1.0);
                    let plate_col = if is_dark {
                        Color::from_rgba8(235, 235, 245, (77.0 * fade) as u8)
                    } else {
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(fade)
                    };
                    if !is_dark {
                        fill_shape(
                            canvas,
                            plate_x,
                            plate_y + 1.0,
                            seg_w,
                            plate_h,
                            plate_h * 0.5,
                            Color::from_rgba8(0, 0, 0, (18.0 * fade) as u8),
                        );
                    }
                    fill_shape(canvas, plate_x, plate_y, seg_w, plate_h, plate_h * 0.5, plate_col);
                }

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

                if lift_t >= 0.05 {
                    paint_pill_lens(canvas, plate_rect, lift_t, is_dark, false);
                }
            }
            Self::CheckBox {
                rect,
                id,
                label,
                checked,
            } => {
                let hovered = rect.contains(ui.pointer_x, ui.pointer_y);
                let box_sz = 20.0;
                let bx = rect.x + 4.0;
                let by = rect.y + (rect.h - box_sz) * 0.5;
                let anim_t = ui.animate(
                    &format!("chk:{id}"),
                    if *checked { 1.0 } else { 0.0 },
                    140.0,
                    Easing::InOutCubic,
                );
                let glass_base = if is_dark {
                    Color::from_rgba8(110, 110, 110, if hovered { 124 } else { 96 })
                } else {
                    Color::from_rgba8(252, 252, 252, if hovered { 220 } else { 188 })
                };
                let fill = Color {
                    r: glass_base.r + (palette.accent.r - glass_base.r) * anim_t,
                    g: glass_base.g + (palette.accent.g - glass_base.g) * anim_t,
                    b: glass_base.b + (palette.accent.b - glass_base.b) * anim_t,
                    a: glass_base.a + (1.0 - glass_base.a) * anim_t,
                };
                fill_shape(canvas, bx, by, box_sz, box_sz, 6.0, fill);
                let outline = if *checked {
                    palette.accent
                } else if is_dark {
                    Color::from_rgba8(0, 0, 0, 56)
                } else {
                    Color::from_rgba8(0, 0, 0, 26)
                };
                stroke_shape(canvas, bx, by, box_sz, box_sz, 6.0, 0.85, outline);
                let rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if *checked {
                    0.32
                } else if is_dark {
                    0.22
                } else {
                    0.70
                });
                stroke_shape(canvas, bx + 0.5, by + 0.5, box_sz - 1.0, box_sz - 1.0, 5.5, 0.75, rim);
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
                    if is_dark {
                        Color::from_rgba8(135, 135, 140, 96)
                    } else {
                        Color::from_rgba8(242, 242, 246, 184)
                    }
                } else if is_dark {
                    Color::from_rgba8(110, 110, 110, 89)
                } else {
                    Color::from_rgba8(252, 252, 252, 168)
                };
                let r = rect.h * 0.5;
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, bg);
                if *expanded {
                    stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, 1.35, palette.accent);
                } else {
                    let outline = if is_dark { Color::from_rgba8(0, 0, 0, 51) } else { Color::from_rgba8(0, 0, 0, 18) };
                    let rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.24 } else { 0.72 });
                    stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, 0.75, outline);
                    stroke_shape(
                        canvas,
                        rect.x + 0.5,
                        rect.y + 0.5,
                        (rect.w - 1.0).max(1.0),
                        (rect.h - 1.0).max(1.0),
                        (r - 0.5).max(1.0),
                        0.75,
                        rim,
                    );
                }
                let current_txt = options.get(*selected).map(String::as_str).unwrap_or("");
                let elided = fonts.elide_text(current_txt, (rect.w - 36.0).max(20.0), 12.5, false);
                canvas.draw_text(
                    fonts,
                    &elided,
                    rect.x + 14.0,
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
                let half = rect.w * 0.5;
                let bg = if is_dark {
                    Color::from_rgba8(110, 110, 110, 89)
                } else {
                    Color::from_rgba8(252, 252, 252, 168)
                };
                let hov_fill = if is_dark {
                    Color::from_rgba8(255, 255, 255, 28)
                } else {
                    Color::from_rgba8(0, 0, 0, 14)
                };
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, bg);
                if *can_back && Rect::new(rect.x, rect.y, half, rect.h).contains(ui.pointer_x, ui.pointer_y) {
                    fill_shape(canvas, rect.x + 1.0, rect.y + 1.0, half - 1.5, rect.h - 2.0, r - 1.0, hov_fill);
                } else if *can_forward && Rect::new(rect.x + half, rect.y, half, rect.h).contains(ui.pointer_x, ui.pointer_y) {
                    fill_shape(canvas, rect.x + half + 0.5, rect.y + 1.0, half - 1.5, rect.h - 2.0, r - 1.0, hov_fill);
                }
                let outline = if is_dark { Color::from_rgba8(0, 0, 0, 51) } else { Color::from_rgba8(0, 0, 0, 18) };
                let rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.24 } else { 0.72 });
                stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, 0.75, outline);
                stroke_shape(
                    canvas,
                    rect.x + 0.5,
                    rect.y + 0.5,
                    (rect.w - 1.0).max(1.0),
                    (rect.h - 1.0).max(1.0),
                    (r - 0.5).max(1.0),
                    0.75,
                    rim,
                );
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
                fill_shape(canvas, rect.x, y, rect.w, h, r, palette.alt_surface_bg);
                let fill_w = (rect.w * value.clamp(0.0, 1.0)).max(h);
                if *value > 0.01 {
                    fill_shape(canvas, rect.x, y, fill_w.min(rect.w), h, r, palette.accent);
                }
            }
            Self::Toast { rect, text } => {
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, geom.medium_radius, 10);
                let glass_tint = palette.elevated_bg.with_alpha(if is_dark { 0.56 } else { 0.64 });
                canvas.fill_glass_surface(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    geom.medium_radius,
                    geom.continuous_corners,
                    glass_tint,
                    is_dark,
                    0.55,
                    None,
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
            Self::ConfirmDialog { .. } | Self::Modal { .. } | Self::Sheet { .. } => {}
            Self::GlassButton {
                rect,
                id,
                label,
                tint,
                icon,
                destructive,
                loading,
            } => {
                let hovered = rect.contains(ui.pointer_x, ui.pointer_y) && !*loading;
                let pressed = ui.pressed_id.as_deref() == Some(id.as_str()) && !*loading;
                let lift = ui.animate(
                    &format!("gbtn:{id}"),
                    if pressed { 1.0 } else if hovered { 0.4 } else { 0.0 },
                    210.0,
                    Easing::SpringSnappy,
                );
                let bx = rect.x - 1.5 * lift;
                let by = rect.y - 0.8 * lift;
                let bw = rect.w + 3.0 * lift;
                let bh = rect.h + 1.6 * lift;
                let rad = bh * 0.5;
                let tinted = *destructive || tint.is_some();
                let bg = if *destructive {
                    let b = palette.destructive;
                    if pressed { b.with_alpha(0.84) } else if hovered { b.with_alpha(0.92) } else { b }
                } else if let Some(t) = tint {
                    if pressed { t.with_alpha((t.a * 0.84).max(0.22)) } else if hovered { t.with_alpha((t.a * 0.92).max(0.28)) } else { *t }
                } else if pressed {
                    if is_dark { Color::from_rgba8(150, 150, 150, 102) } else { Color::from_rgba8(236, 236, 240, 204) }
                } else if hovered {
                    if is_dark { Color::from_rgba8(135, 135, 140, 96) } else { Color::from_rgba8(242, 242, 246, 184) }
                } else if is_dark {
                    Color::from_rgba8(110, 110, 110, 89)
                } else {
                    Color::from_rgba8(252, 252, 252, 168)
                };
                if lift > 0.05 {
                    fill_shape(canvas, bx, by + 1.5, bw, bh, rad, Color::from_rgba8(0, 0, 0, (22.0 * lift) as u8));
                }
                fill_shape(canvas, bx, by, bw, bh, rad, bg);
                let white = Color::from_rgb_hex(0xFFFFFF);
                if tinted {
                    stroke_shape(
                        canvas,
                        bx + 0.5,
                        by + 0.5,
                        (bw - 1.0).max(1.0),
                        (bh - 1.0).max(1.0),
                        (rad - 0.5).max(1.0),
                        0.75,
                        white.with_alpha(0.32),
                    );
                } else {
                    let outline = if is_dark { Color::from_rgba8(0, 0, 0, 51) } else { Color::from_rgba8(0, 0, 0, 18) };
                    let rim = white.with_alpha(if is_dark { 0.24 } else { 0.72 });
                    stroke_shape(canvas, bx, by, bw, bh, rad, 0.75, outline);
                    stroke_shape(
                        canvas,
                        bx + 0.5,
                        by + 0.5,
                        (bw - 1.0).max(1.0),
                        (bh - 1.0).max(1.0),
                        (rad - 0.5).max(1.0),
                        0.75,
                        rim,
                    );
                }
                let fg = if *destructive || tint.is_some() {
                    white
                } else {
                    palette.text_primary
                };
                let cy = by + bh * 0.5;
                if *loading {
                    draw_radial_spinner(canvas, bx + bw * 0.5, cy, (bh * 0.28).clamp(5.0, 9.0), fg, ui.now);
                } else if label.is_empty() {
                    if let Some(ic) = icon {
                        draw_glyph_icon(canvas, bx + bw * 0.5, cy, (bh * 0.45).clamp(12.0, 18.0), *ic, fg);
                    }
                } else {
                    let tw = fonts.measure_width(label, 12.5);
                    if let Some(ic) = icon {
                        let gap = 6.0;
                        let ic_sz = 14.0;
                        let total = ic_sz + gap + tw;
                        let sx = bx + (bw - total) * 0.5;
                        draw_glyph_icon(canvas, sx + ic_sz * 0.5, cy, ic_sz, *ic, fg);
                        canvas.draw_text(fonts, label, sx + ic_sz + gap, cy + 4.4, 12.5, fg);
                    } else {
                        canvas.draw_text(fonts, label, bx + (bw - tw) * 0.5, cy + 4.4, 12.5, fg);
                    }
                }
            }
            Self::TabBar {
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
                    Color::from_rgba8(28, 30, 36, 140)
                } else {
                    Color::from_rgba8(248, 250, 252, 135)
                };
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, r, 10);
                canvas.fill_glass_surface(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    r,
                    false,
                    track_col,
                    is_dark,
                    0.28,
                    Some((ui.pointer_x, ui.pointer_y)),
                );

                let count = items.len();
                let tab_w = (rect.w - 6.0).max(1.0) / count as f32;
                let sel_idx = (*selected).min(count - 1);
                let glide = ui.animate(&format!("tab:{id}"), sel_idx as f32, 240.0, Easing::Spring);
                let pressed = ui.pressed_id.as_deref() == Some(id.as_str());
                let lift_t = ui.animate(
                    &format!("tab_lift:{id}"),
                    if pressed { 1.0 } else { 0.0 },
                    220.0,
                    Easing::Spring,
                );
                let pill_rect = Rect::new(
                    rect.x + 3.0 + glide.clamp(-0.08, count as f32 - 0.92) * tab_w,
                    rect.y + 3.0,
                    tab_w,
                    (rect.h - 6.0).max(12.0),
                );
                if lift_t < 0.85 {
                    let fade = (1.0 - lift_t).clamp(0.0, 1.0);
                    let pill_r = pill_rect.h * 0.5;
                    if !is_dark {
                        fill_shape(
                            canvas,
                            pill_rect.x,
                            pill_rect.y + 1.0,
                            pill_rect.w,
                            pill_rect.h,
                            pill_r,
                            Color::from_rgba8(0, 0, 0, (20.0 * fade) as u8),
                        );
                    }
                    let pill_bg = if is_dark {
                        Color::from_rgba8(235, 235, 245, (56.0 * fade) as u8)
                    } else {
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(fade)
                    };
                    fill_shape(canvas, pill_rect.x, pill_rect.y, pill_rect.w, pill_rect.h, pill_r, pill_bg);
                    stroke_shape(
                        canvas,
                        pill_rect.x + 0.5,
                        pill_rect.y + 0.5,
                        (pill_rect.w - 1.0).max(1.0),
                        (pill_rect.h - 1.0).max(1.0),
                        (pill_r - 0.5).max(1.0),
                        0.75,
                        Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.14 * fade } else { 0.70 * fade }),
                    );
                }

                for (i, (label, icon)) in items.iter().enumerate() {
                    let sx = rect.x + 3.0 + i as f32 * tab_w;
                    let is_sel = i == sel_idx;
                    let fg = if is_sel { palette.accent } else { palette.text_primary };
                    let cx = sx + tab_w * 0.5;
                    let icon_y = rect.y + rect.h * 0.36;
                    draw_glyph_icon(canvas, cx, icon_y, 16.0, *icon, fg);
                    let short = fonts.elide_text(label, (tab_w - 8.0).max(16.0), 10.5, is_sel);
                    let tw = if is_sel {
                        fonts.measure_width_bold(&short, 10.5)
                    } else {
                        fonts.measure_width(&short, 10.5)
                    };
                    if is_sel {
                        canvas.draw_text_bold(fonts, &short, cx - tw * 0.5, rect.y + rect.h - 7.0, 10.5, fg);
                    } else {
                        canvas.draw_text(fonts, &short, cx - tw * 0.5, rect.y + rect.h - 7.0, 10.5, fg);
                    }
                }
                if lift_t >= 0.05 {
                    paint_pill_lens(canvas, pill_rect, lift_t, is_dark, false);
                }
            }
            Self::Stepper {
                rect,
                value,
                min,
                max,
                ..
            } => {
                let r = rect.h * 0.5;
                let half = rect.w * 0.5;
                let bg = if is_dark {
                    Color::from_rgba8(110, 110, 110, 89)
                } else {
                    Color::from_rgba8(252, 252, 252, 168)
                };
                let hov_fill = if is_dark {
                    Color::from_rgba8(255, 255, 255, 28)
                } else {
                    Color::from_rgba8(0, 0, 0, 14)
                };
                fill_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, bg);
                let can_dec = *value > *min;
                let can_inc = *value < *max;
                if can_dec && Rect::new(rect.x, rect.y, half, rect.h).contains(ui.pointer_x, ui.pointer_y) {
                    fill_shape(canvas, rect.x + 1.0, rect.y + 1.0, half - 1.5, rect.h - 2.0, r - 1.0, hov_fill);
                } else if can_inc && Rect::new(rect.x + half, rect.y, half, rect.h).contains(ui.pointer_x, ui.pointer_y) {
                    fill_shape(canvas, rect.x + half + 0.5, rect.y + 1.0, half - 1.5, rect.h - 2.0, r - 1.0, hov_fill);
                }
                let outline = if is_dark { Color::from_rgba8(0, 0, 0, 51) } else { Color::from_rgba8(0, 0, 0, 18) };
                let rim = Color::from_rgb_hex(0xFFFFFF).with_alpha(if is_dark { 0.24 } else { 0.72 });
                stroke_shape(canvas, rect.x, rect.y, rect.w, rect.h, r, 0.75, outline);
                stroke_shape(
                    canvas,
                    rect.x + 0.5,
                    rect.y + 0.5,
                    (rect.w - 1.0).max(1.0),
                    (rect.h - 1.0).max(1.0),
                    (r - 0.5).max(1.0),
                    0.75,
                    rim,
                );
                canvas.fill_rounded_rect(rect.x + half - 0.5, rect.y + 6.0, 1.0, (rect.h - 12.0).max(4.0), 0.5, palette.separator);
                let cy = rect.y + rect.h * 0.5;
                let c_dec = if can_dec { palette.text_primary } else { palette.text_secondary.with_alpha(0.35) };
                let c_inc = if can_inc { palette.text_primary } else { palette.text_secondary.with_alpha(0.35) };
                let lx = rect.x + half * 0.5;
                let rx = rect.x + half * 1.5;
                canvas.draw_line(lx - 4.5, cy, lx + 4.5, cy, 1.6, c_dec);
                canvas.draw_line(rx - 4.5, cy, rx + 4.5, cy, 1.6, c_inc);
                canvas.draw_line(rx, cy - 4.5, rx, cy + 4.5, 1.6, c_inc);
            }
            Self::RadioGroup {
                rect,
                options,
                selected,
                horizontal,
                ..
            } => {
                if options.is_empty() {
                    return;
                }
                let n = options.len();
                for (i, label) in options.iter().enumerate() {
                    let row_r = if *horizontal {
                        let cw = rect.w / n as f32;
                        Rect::new(rect.x + i as f32 * cw, rect.y, cw, rect.h)
                    } else {
                        Rect::new(rect.x, rect.y + i as f32 * 28.0, rect.w, 28.0)
                    };
                    let cx = row_r.x + 12.0;
                    let cy = row_r.y + row_r.h * 0.5;
                    let hovered = row_r.contains(ui.pointer_x, ui.pointer_y);
                    let is_sel = i == *selected;
                    let white = Color::from_rgb_hex(0xFFFFFF);
                    if is_sel {
                        canvas.fill_circle(cx, cy, 9.0, palette.accent);
                        canvas.stroke_circle(cx, cy, 8.6, 0.75, white.with_alpha(0.32));
                        canvas.fill_circle(cx, cy, 3.6, white);
                    } else {
                        let fill = if is_dark {
                            Color::from_rgba8(110, 110, 110, if hovered { 128 } else { 96 })
                        } else {
                            Color::from_rgba8(252, 252, 252, if hovered { 224 } else { 190 })
                        };
                        let outline = if is_dark {
                            Color::from_rgba8(0, 0, 0, 56)
                        } else {
                            Color::from_rgba8(0, 0, 0, 26)
                        };
                        canvas.fill_circle(cx, cy, 9.0, fill);
                        canvas.stroke_circle(cx, cy, 9.0, 0.85, outline);
                        canvas.stroke_circle(
                            cx,
                            cy,
                            8.4,
                            0.75,
                            white.with_alpha(if is_dark { 0.22 } else { 0.70 }),
                        );
                    }
                    let max_w = (row_r.w - 30.0).max(16.0);
                    let elided = fonts.elide_text(label, max_w, 12.5, false);
                    canvas.draw_text(fonts, &elided, row_r.x + 27.0, cy + 4.3, 12.5, palette.text_primary);
                }
            }
            Self::Spinner { rect } => {
                let rad = (rect.w.min(rect.h) * 0.44).max(6.0);
                draw_radial_spinner(
                    canvas,
                    rect.x + rect.w * 0.5,
                    rect.y + rect.h * 0.5,
                    rad,
                    palette.text_secondary,
                    ui.now,
                );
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
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let fill_shape = |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, col: Color| {
            let is_capsule = r >= w.min(h) * 0.5 - 0.5;
            if geom.continuous_corners && !is_capsule {
                c.fill_continuous_rect(x, y, w, h, r, col);
            } else {
                c.fill_rounded_rect(x, y, w, h, r, col);
            }
        };
        let stroke_shape =
            |c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, r: f32, bw: f32, col: Color| {
                let is_capsule = r >= w.min(h) * 0.5 - 0.5;
                if geom.continuous_corners && !is_capsule {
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
                let row_h = COMBO_ROW_H;
                let pop_r = geom.card_radius.max(20.0);
                let hover_wash = if is_dark {
                    Color::from_rgba8(235, 235, 245, 34)
                } else {
                    Color::from_rgba8(60, 60, 67, 24)
                };
                let pop_rect = combobox_popup_rect(*rect, options.len(), canvas.logical_height());
                canvas.draw_shadow(pop_rect.x, pop_rect.y, pop_rect.w, pop_rect.h, pop_r, 10);
                let glass_tint = palette.elevated_bg.with_alpha(if is_dark { 0.56 } else { 0.64 });
                canvas.fill_glass_surface(
                    pop_rect.x,
                    pop_rect.y,
                    pop_rect.w,
                    pop_rect.h,
                    pop_r,
                    geom.continuous_corners,
                    glass_tint,
                    is_dark,
                    0.62,
                    Some((ui.pointer_x, ui.pointer_y)),
                );
                for (i, opt) in options.iter().enumerate() {
                    let ry = pop_rect.y + COMBO_PAD_Y + i as f32 * row_h;
                    let r = Rect::new(pop_rect.x + 6.0, ry, (pop_rect.w - 12.0).max(8.0), row_h);
                    let item_hov = r.contains(ui.pointer_x, ui.pointer_y);
                    let is_sel = i == *selected;
                    if item_hov || is_sel {
                        let bg = if item_hov { hover_wash } else { palette.separator.with_alpha(0.35) };
                        fill_shape(canvas, r.x, r.y, r.w, r.h, r.h * 0.5, bg);
                    }
                    if is_sel {
                        draw_glyph_icon(canvas, r.x + 14.0, r.y + r.h * 0.5, 11.5, IconKind::Check, palette.text_primary);
                    }
                    let elided = fonts.elide_text(opt, (r.w - 34.0).max(16.0), 12.5, is_sel);
                    canvas.draw_text(fonts, &elided, r.x + 26.0, r.y + 19.0, 12.5, palette.text_primary);
                }
            }
            Self::ContextMenu { rect, items, .. } if !items.is_empty() => {
                let pop_h = context_menu_total_h(items).max(rect.h);
                let pop_r = MENU_OUTER_RADIUS;
                canvas.draw_shadow(rect.x, rect.y, rect.w, pop_h, pop_r, 12);
                let glass_tint = palette.elevated_bg.with_alpha(if is_dark { 0.56 } else { 0.64 });
                canvas.fill_glass_surface(
                    rect.x,
                    rect.y,
                    rect.w,
                    pop_h,
                    pop_r,
                    geom.continuous_corners,
                    glass_tint,
                    is_dark,
                    0.62,
                    Some((ui.pointer_x, ui.pointer_y)),
                );
                draw_context_menu_items(canvas, fonts, theme, rect.x, rect.y, rect.w, items, ui.pointer_x, ui.pointer_y);
            }
            Self::ConfirmDialog {
                rect,
                id,
                title,
                message,
                confirm_label,
                cancel_label,
                destructive,
            } => {
                let white = Color::from_rgb_hex(0xFFFFFF);
                let scrim = Color::from_rgba8(0, 0, 0, if is_dark { 108 } else { 52 });
                canvas.fill_rounded_rect(0.0, 0.0, canvas.logical_width(), canvas.logical_height(), 0.0, scrim);

                let card_r = geom.window_radius.max(28.0);
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, card_r, 16);
                let glass_tint = palette.elevated_bg.with_alpha(if is_dark { 0.54 } else { 0.62 });
                canvas.fill_glass_surface(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    card_r,
                    geom.continuous_corners,
                    glass_tint,
                    is_dark,
                    0.72,
                    Some((ui.pointer_x, ui.pointer_y)),
                );

                canvas.draw_text_bold(fonts, title, rect.x + 22.0, rect.y + 34.0, 14.5, palette.text_primary);
                canvas.draw_text(fonts, message, rect.x + 22.0, rect.y + 58.0, 12.5, palette.text_secondary);

                let btn_h = 36.0;
                let btn_r = btn_h * 0.5;
                let btn_w = ((rect.w - 48.0) * 0.5).max(80.0);
                let by = rect.y + rect.h - btn_h - 16.0;

                let cancel_r = Rect::new(rect.x + 16.0, by, btn_w, btn_h);
                let c_hov = cancel_r.contains(ui.pointer_x, ui.pointer_y);
                let c_press = ui.pressed_id.as_deref() == Some(format!("{id}#cancel").as_str());
                let cancel_bg = if c_press {
                    if is_dark { Color::from_rgba8(150, 150, 150, 108) } else { Color::from_rgba8(232, 232, 238, 212) }
                } else if c_hov {
                    if is_dark { Color::from_rgba8(135, 135, 140, 102) } else { Color::from_rgba8(242, 242, 246, 196) }
                } else if is_dark {
                    Color::from_rgba8(110, 110, 110, 89)
                } else {
                    Color::from_rgba8(252, 252, 252, 168)
                };
                fill_shape(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, btn_r, cancel_bg);
                let outline = if is_dark { Color::from_rgba8(0, 0, 0, 51) } else { Color::from_rgba8(0, 0, 0, 18) };
                stroke_shape(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, btn_r, 0.75, outline);
                stroke_shape(
                    canvas,
                    cancel_r.x + 0.5,
                    cancel_r.y + 0.5,
                    cancel_r.w - 1.0,
                    cancel_r.h - 1.0,
                    btn_r - 0.5,
                    0.75,
                    white.with_alpha(if is_dark { 0.24 } else { 0.72 }),
                );
                let cw = fonts.measure_width(cancel_label, 12.5);
                canvas.draw_text(
                    fonts,
                    cancel_label,
                    cancel_r.x + (cancel_r.w - cw) * 0.5,
                    cancel_r.y + 22.5,
                    12.5,
                    palette.text_primary,
                );

                let confirm_r = Rect::new(rect.x + rect.w - 16.0 - btn_w, by, btn_w, btn_h);
                let a_hov = confirm_r.contains(ui.pointer_x, ui.pointer_y);
                let a_press = ui.pressed_id.as_deref() == Some(format!("{id}#confirm").as_str());
                let base_act = if *destructive { palette.destructive } else { palette.accent };
                let act_col = if a_press {
                    base_act.with_alpha(0.84)
                } else if a_hov {
                    base_act.with_alpha(0.92)
                } else {
                    base_act
                };
                fill_shape(canvas, confirm_r.x, confirm_r.y, confirm_r.w, confirm_r.h, btn_r, act_col);
                stroke_shape(
                    canvas,
                    confirm_r.x + 0.5,
                    confirm_r.y + 0.5,
                    confirm_r.w - 1.0,
                    confirm_r.h - 1.0,
                    btn_r - 0.5,
                    0.75,
                    white.with_alpha(0.32),
                );
                let aw = fonts.measure_width_bold(confirm_label, 12.5);
                canvas.draw_text_bold(
                    fonts,
                    confirm_label,
                    confirm_r.x + (confirm_r.w - aw) * 0.5,
                    confirm_r.y + 22.5,
                    12.5,
                    white,
                );
            }
            Self::Modal {
                rect,
                title,
                children,
                ..
            }
            | Self::Sheet {
                rect,
                title,
                children,
                ..
            } => {
                let is_sheet = matches!(self, Self::Sheet { .. });
                let white = Color::from_rgb_hex(0xFFFFFF);
                let scrim = Color::from_rgba8(0, 0, 0, if is_dark { 108 } else { 52 });
                canvas.fill_rounded_rect(0.0, 0.0, canvas.logical_width(), canvas.logical_height(), 0.0, scrim);

                let card_r = geom.window_radius.max(26.0);
                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, card_r, 16);
                let glass_tint = palette.elevated_bg.with_alpha(if is_dark { 0.54 } else { 0.62 });
                canvas.fill_glass_surface(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    card_r,
                    geom.continuous_corners,
                    glass_tint,
                    is_dark,
                    0.72,
                    Some((ui.pointer_x, ui.pointer_y)),
                );

                if is_sheet {
                    canvas.fill_rounded_rect(
                        rect.x + (rect.w - 36.0) * 0.5,
                        rect.y + 8.0,
                        36.0,
                        4.0,
                        2.0,
                        Color::from_rgba8(128, 128, 136, 110),
                    );
                }

                if !title.is_empty() {
                    let ty = if is_sheet { rect.y + 34.0 } else { rect.y + 30.0 };
                    let short = fonts.elide_text(title, (rect.w - 64.0).max(40.0), 14.5, true);
                    canvas.draw_text_bold(fonts, &short, rect.x + 20.0, ty, 14.5, palette.text_primary);
                }

                let close_r = Rect::new(rect.x + rect.w - 36.0, rect.y + 12.0, 24.0, 24.0);
                let close_hov = close_r.contains(ui.pointer_x, ui.pointer_y);
                let close_bg = if is_dark {
                    Color::from_rgba8(255, 255, 255, if close_hov { 46 } else { 26 })
                } else {
                    Color::from_rgba8(0, 0, 0, if close_hov { 28 } else { 14 })
                };
                let cx = close_r.x + 12.0;
                let cy = close_r.y + 12.0;
                canvas.fill_circle(cx, cy, 12.0, close_bg);
                canvas.stroke_circle(
                    cx,
                    cy,
                    11.5,
                    0.75,
                    white.with_alpha(if is_dark { 0.18 } else { 0.52 }),
                );
                draw_glyph_icon(canvas, cx, cy, 10.0, IconKind::Close, palette.text_primary);

                for c in children {
                    c.draw(canvas, fonts, theme, ui);
                }
                for c in children {
                    c.draw_popups(canvas, fonts, theme, ui);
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

/// Returns `true` when a `SplitSidebar` row represents a non-interactive section heading (`##` prefix).
pub fn is_sidebar_section_header(label: &str) -> bool {
    label.starts_with("##")
}

fn split_sidebar_rows(rect: Rect, items: &[(String, IconKind)]) -> Vec<(usize, Rect, bool)> {
    let mut out = Vec::with_capacity(items.len());
    let mut y = rect.y + 6.0;
    for (idx, (label, _)) in items.iter().enumerate() {
        let is_header = is_sidebar_section_header(label);
        if is_header {
            if idx > 0 {
                y += 8.0;
            }
            let h = 22.0;
            if y + h > rect.y + rect.h {
                break;
            }
            out.push((idx, Rect::new(rect.x + 10.0, y, (rect.w - 20.0).max(0.0), h), true));
            y += h + 2.0;
        } else {
            let h = 34.0;
            if y + h > rect.y + rect.h {
                break;
            }
            out.push((idx, Rect::new(rect.x + 10.0, y, (rect.w - 20.0).max(0.0), h), false));
            y += h + 3.0;
        }
    }
    out
}

/// Returns the interactive `SplitSidebar` item index under `(px, py)`, skipping section headers.
pub fn split_sidebar_hit_index(
    rect: Rect,
    items: &[(String, IconKind)],
    px: f32,
    py: f32,
) -> Option<usize> {
    if !rect.contains(px, py) {
        return None;
    }
    split_sidebar_rows(rect, items)
        .into_iter()
        .find(|(_, r, is_hdr)| !*is_hdr && r.contains(px, py))
        .map(|(idx, _, _)| idx)
}

/// Collects interactive widget IDs in tree order for keyboard `Tab` focus cycling.
pub fn collect_focusable_ids(widgets: &[Widget], out: &mut Vec<String>) {
    for w in widgets {
        match w {
            Widget::Button { id, .. }
            | Widget::GlassButton { id, .. }
            | Widget::Toggle { id, .. }
            | Widget::TextInput { id, .. }
            | Widget::SegmentedControl { id, .. }
            | Widget::TabBar { id, .. }
            | Widget::Stepper { id, .. }
            | Widget::RadioGroup { id, .. }
            | Widget::CheckBox { id, .. }
            | Widget::ComboBox { id, .. } => out.push(id.clone()),
            Widget::Card { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. }
            | Widget::Modal { children, .. }
            | Widget::Sheet { children, .. } => collect_focusable_ids(children, out),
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
        if hit_press_popups(w, theme, ui, px, py, &mut res) {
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

const COMBO_ROW_H: f32 = 30.0;
const COMBO_PAD_Y: f32 = 6.0;
const MENU_ROW_H: f32 = 34.0;
const MENU_SEP_H: f32 = 14.0;
const MENU_PAD_Y: f32 = 6.0;
const MENU_PAD_X: f32 = 6.0;
const MENU_OUTER_RADIUS: f32 = 20.0;
const MENU_HOVER_RADIUS: f32 = 14.0;

/// Returns `true` when a context menu item represents a horizontal divider.
pub fn is_context_menu_separator(label: &str) -> bool {
    label == "---" || label.is_empty()
}

/// Returns `true` when a context menu item is marked non-interactive (`~` prefix).
pub fn is_context_menu_disabled(label: &str) -> bool {
    label.starts_with('~')
}

/// Formats a non-interactive (disabled) entry for `Widget::ContextMenu`.
pub fn ctx_menu_disabled(label: &str) -> (String, bool) {
    (format!("~{label}"), false)
}

fn combobox_popup_rect(rect: Rect, option_count: usize, viewport_h: f32) -> Rect {
    let pop_h = option_count as f32 * COMBO_ROW_H + COMBO_PAD_Y * 2.0;
    let fits_below = rect.y + rect.h + 4.0 + pop_h <= viewport_h - 8.0;
    let pop_y = if !fits_below && rect.y - 4.0 - pop_h >= 8.0 {
        rect.y - 4.0 - pop_h
    } else {
        rect.y + rect.h + 4.0
    };
    Rect::new(rect.x, pop_y, rect.w, pop_h)
}

pub(crate) fn context_menu_total_height(items: &[(String, bool)]) -> f32 {
    context_menu_total_h(items)
}

pub(crate) fn hit_test_context_menu(
    items: &[(String, bool)],
    width: f32,
    local_x: f32,
    local_y: f32,
) -> Option<usize> {
    if local_x < MENU_PAD_X || local_x > (width - MENU_PAD_X).max(MENU_PAD_X) {
        return None;
    }
    let mut y = MENU_PAD_Y;
    for (idx, (label, _)) in items.iter().enumerate() {
        let sep = is_context_menu_separator(label);
        let h = if sep { MENU_SEP_H } else { MENU_ROW_H };
        if local_y >= y && local_y < y + h {
            return if sep || is_context_menu_disabled(label) {
                None
            } else {
                Some(idx)
            };
        }
        y += h;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn draw_context_menu_items(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    items: &[(String, bool)],
    pointer_x: f32,
    pointer_y: f32,
) {
    let hovered_idx = hit_test_context_menu(items, width, pointer_x - origin_x, pointer_y - origin_y);
    draw_context_menu_items_hovered(canvas, fonts, theme, origin_x, origin_y, width, items, hovered_idx);
}

/// Renders context menu items using a precomputed hovered item index.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_context_menu_items_hovered(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    items: &[(String, bool)],
    hovered_idx: Option<usize>,
) {
    let palette = theme.palette();
    let geom = theme.geometry;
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
    let mut y = origin_y + MENU_PAD_Y;
    for (idx, (label, destructive)) in items.iter().enumerate() {
        if is_context_menu_separator(label) {
            canvas.fill_rounded_rect(
                origin_x + 12.0,
                (y + MENU_SEP_H * 0.5).floor(),
                (width - 24.0).max(8.0),
                1.0,
                0.5,
                sep_color,
            );
            y += MENU_SEP_H;
            continue;
        }
        let disabled = is_context_menu_disabled(label);
        let display_label = label.strip_prefix('~').unwrap_or(label);
        let r = Rect::new(
            origin_x + MENU_PAD_X,
            y,
            (width - MENU_PAD_X * 2.0).max(8.0),
            MENU_ROW_H,
        );
        if !disabled && hovered_idx == Some(idx) {
            if geom.continuous_corners {
                canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, MENU_HOVER_RADIUS, hover_wash);
            } else {
                canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, MENU_HOVER_RADIUS, hover_wash);
            }
        }
        let fg = if disabled {
            palette.text_secondary.with_alpha(0.45)
        } else if *destructive {
            palette.destructive
        } else {
            palette.text_primary
        };
        let elided = fonts.elide_text(display_label, (r.w - 22.0).max(16.0), 13.5, false);
        canvas.draw_text(fonts, &elided, r.x + 11.0, r.y + r.h * 0.5 + 4.5, 13.5, fg);
        y += MENU_ROW_H;
    }
}

/// Renders the static drop shadow, card background, and rim border for an `xdg_popup` context menu.
pub(crate) fn draw_context_menu_shell(
    canvas: &mut Canvas<'_>,
    theme: &RageTheme,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    items: &[(String, bool)],
) {
    let pop_h = context_menu_total_h(items);
    let pop_r = MENU_OUTER_RADIUS;
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let geom = theme.geometry;

    canvas.draw_soft_shadow(
        origin_x,
        origin_y,
        width,
        pop_h,
        pop_r,
        14,
        5.0,
        if is_dark { 0.028 } else { 0.011 },
    );
    let card_bg = if is_dark {
        Color::from_rgba8(30, 32, 38, 184)
    } else {
        Color::from_rgba8(255, 255, 255, 224)
    };
    if geom.continuous_corners {
        canvas.fill_continuous_rect(origin_x, origin_y, width, pop_h, pop_r, card_bg);
    } else {
        canvas.fill_rounded_rect(origin_x, origin_y, width, pop_h, pop_r, card_bg);
    }
    let rim = if is_dark {
        Color::from_rgba8(255, 255, 255, 42)
    } else {
        Color::from_rgba8(0, 0, 0, 18)
    };
    if geom.continuous_corners {
        canvas.stroke_continuous_rect(
            origin_x + 0.5,
            origin_y + 0.5,
            (width - 1.0).max(1.0),
            (pop_h - 1.0).max(1.0),
            (pop_r - 0.5).max(0.0),
            1.0,
            rim,
        );
    } else {
        canvas.stroke_rounded_rect(
            origin_x + 0.5,
            origin_y + 0.5,
            (width - 1.0).max(1.0),
            (pop_h - 1.0).max(1.0),
            (pop_r - 0.5).max(0.0),
            1.0,
            rim,
        );
    }
}

/// Renders a standalone floating context menu card with soft drop shadow for `xdg_popup` surfaces.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn draw_context_menu_popup(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    origin_x: f32,
    origin_y: f32,
    width: f32,
    items: &[(String, bool)],
    pointer_x: f32,
    pointer_y: f32,
) {
    draw_context_menu_shell(canvas, theme, origin_x, origin_y, width, items);
    draw_context_menu_items(canvas, fonts, theme, origin_x, origin_y, width, items, pointer_x, pointer_y);
}

fn context_menu_total_h(items: &[(String, bool)]) -> f32 {
    MENU_PAD_Y * 2.0
        + items
            .iter()
            .map(|(l, _)| if is_context_menu_separator(l) { MENU_SEP_H } else { MENU_ROW_H })
            .sum::<f32>()
}

/// Finds the topmost `Widget::TextInput` under `(px, py)`, returning `(id, current_text)`.
pub(crate) fn find_text_input_at(widgets: &[Widget], px: f32, py: f32) -> Option<(String, String)> {
    for w in widgets.iter().rev() {
        match w {
            Widget::Modal { children, .. } | Widget::Sheet { children, .. } => {
                return find_text_input_at(children, px, py);
            }
            Widget::ScrollArea { rect, children } => {
                if rect.contains(px, py) {
                    if let Some(hit) = find_text_input_at(children, px, py) {
                        return Some(hit);
                    }
                }
            }
            Widget::Card { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. } => {
                if let Some(hit) = find_text_input_at(children, px, py) {
                    return Some(hit);
                }
            }
            Widget::TextInput { rect, id, text, .. } if rect.contains(px, py) => {
                return Some((id.clone(), text.clone()));
            }
            _ => {}
        }
    }
    None
}

/// Looks up the current text of a `Widget::TextInput` by `id`.
pub(crate) fn find_text_input_text_by_id(widgets: &[Widget], target_id: &str) -> Option<String> {
    for w in widgets.iter().rev() {
        match w {
            Widget::Modal { children, .. }
            | Widget::Sheet { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Card { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. } => {
                if let Some(t) = find_text_input_text_by_id(children, target_id) {
                    return Some(t);
                }
            }
            Widget::TextInput { id, text, .. } if id == target_id => return Some(text.clone()),
            _ => {}
        }
    }
    None
}

/// Looks up the logical bounding rectangle of a `Widget::TextInput` by `id`.
pub(crate) fn find_text_input_rect_by_id(widgets: &[Widget], target_id: &str) -> Option<Rect> {
    for w in widgets.iter().rev() {
        match w {
            Widget::Modal { children, .. }
            | Widget::Sheet { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Card { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. } => {
                if let Some(r) = find_text_input_rect_by_id(children, target_id) {
                    return Some(r);
                }
            }
            Widget::TextInput { id, rect, .. } if id == target_id => return Some(*rect),
            _ => {}
        }
    }
    None
}

fn context_menu_item_at(rect: Rect, items: &[(String, bool)], px: f32, py: f32) -> Option<usize> {
    let pop_rect = Rect::new(rect.x, rect.y, rect.w, context_menu_total_h(items).max(rect.h));
    if !pop_rect.contains(px, py) {
        return None;
    }
    hit_test_context_menu(items, rect.w, px - rect.x, py - rect.y)
}

fn hit_press_popups(
    widget: &Widget,
    theme: &RageTheme,
    ui: &mut UiInteraction,
    px: f32,
    py: f32,
    res: &mut HitResult,
) -> bool {
    let viewport_h = ui.viewport_height;
    match widget {
        Widget::Modal { rect, id, children, .. } | Widget::Sheet { rect, id, children, .. } => {
            for c in children.iter().rev() {
                if hit_press_popups(c, theme, ui, px, py, res) {
                    return true;
                }
            }
            let close_r = Rect::new(rect.x + rect.w - 36.0, rect.y + 12.0, 24.0, 24.0);
            if close_r.contains(px, py) || !rect.contains(px, py) {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Trigger,
                });
                res.needs_redraw = true;
                return true;
            }
            for c in children.iter().rev() {
                if hit_press_node(c, theme, ui, px, py, res) {
                    return true;
                }
            }
            true
        }
        Widget::ConfirmDialog { rect, id, .. } => {
            let btn_h = 36.0;
            let btn_w = ((rect.w - 48.0) * 0.5).max(80.0);
            let by = rect.y + rect.h - btn_h - 16.0;
            let cancel_r = Rect::new(rect.x + 16.0, by, btn_w, btn_h);
            let confirm_r = Rect::new(rect.x + rect.w - 16.0 - btn_w, by, btn_w, btn_h);
            if confirm_r.contains(px, py) {
                ui.pressed_id = Some(format!("{id}#confirm"));
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Bool(true),
                });
                res.needs_redraw = true;
            } else if cancel_r.contains(px, py) {
                ui.pressed_id = Some(format!("{id}#cancel"));
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Bool(false),
                });
                res.needs_redraw = true;
            }
            true
        }
        Widget::ContextMenu { rect, id, items } if !items.is_empty() => {
            let pop_rect = Rect::new(rect.x, rect.y, rect.w, context_menu_total_h(items).max(rect.h));
            if pop_rect.contains(px, py) {
                if let Some(idx) = context_menu_item_at(*rect, items, px, py) {
                    res.action = Some(WidgetAction {
                        id: id.clone(),
                        value: ActionValue::Index(idx),
                    });
                }
                res.needs_redraw = true;
                return true;
            }
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Bool(false),
            });
            res.needs_redraw = true;
            true
        }
        Widget::ComboBox {
            rect,
            id,
            options,
            expanded,
            ..
        } if *expanded && !options.is_empty() => {
            let pop_rect = combobox_popup_rect(*rect, options.len(), viewport_h);
            if pop_rect.contains(px, py) {
                let rel_y = py - (pop_rect.y + COMBO_PAD_Y);
                if rel_y >= 0.0 {
                    let idx = (rel_y / COMBO_ROW_H).floor() as usize;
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
            true
        }
        Widget::ScrollArea { children, .. }
        | Widget::Card { children, .. }
        | Widget::Grid { children, .. }
        | Widget::Popover { children, .. } => {
            for c in children.iter().rev() {
                if hit_press_popups(c, theme, ui, px, py, res) {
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
    ui.update_switch_drag(px);
    ui.hovered_id = detect_hovered_widget(widgets, ui.viewport_height, px, py);
    let active = ui.active_slider_id.as_deref()?;
    find_slider_value(widgets, active, px)
}

/// Completes pointer press/drag interactions and emits delayed toggle commits on release.
pub fn handle_pointer_release(ui: &mut UiInteraction) -> Option<WidgetAction> {
    ui.pressed_id = None;
    ui.active_slider_id = None;
    let (id, new_checked, changed) = ui.finish_switch_drag()?;
    changed.then_some(WidgetAction {
        id,
        value: ActionValue::Bool(new_checked),
    })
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
            let pop_rect = Rect::new(rect.x, rect.y, rect.w, context_menu_total_h(items).max(rect.h));
            if pop_rect.contains(px, py) {
                if let Some(idx) = context_menu_item_at(*rect, items, px, py) {
                    return Some(format!("{id}#{idx}"));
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
                    let rel_y = py - (pop_rect.y + COMBO_PAD_Y);
                    if rel_y >= 0.0 {
                        let idx = ((rel_y / COMBO_ROW_H).floor() as usize).min(options.len() - 1);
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
        Widget::Modal { rect, id, children, .. } | Widget::Sheet { rect, id, children, .. } => {
            let close_r = Rect::new(rect.x + rect.w - 36.0, rect.y + 12.0, 24.0, 24.0);
            if close_r.contains(px, py) {
                return Some(format!("{id}#close"));
            }
            for c in children.iter().rev() {
                if let Some(cid) = hover_node_target(c, viewport_h, px, py) {
                    return Some(cid);
                }
            }
            Some(id.clone())
        }
        Widget::ConfirmDialog { rect, id, .. } => {
            let btn_h = 36.0;
            let btn_w = ((rect.w - 48.0) * 0.5).max(80.0);
            let by = rect.y + rect.h - btn_h - 16.0;
            let cancel_r = Rect::new(rect.x + 16.0, by, btn_w, btn_h);
            let confirm_r = Rect::new(rect.x + rect.w - 16.0 - btn_w, by, btn_w, btn_h);
            if confirm_r.contains(px, py) {
                Some(format!("{id}#confirm"))
            } else if cancel_r.contains(px, py) {
                Some(format!("{id}#cancel"))
            } else {
                Some(id.clone())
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
        Widget::Toggle { rect, id, .. } if toggle_visual_rect(*rect).contains(px, py) => Some(id.clone()),
        Widget::Button { rect, id, .. }
        | Widget::GlassButton { rect, id, .. }
        | Widget::Swatch { rect, id, .. }
        | Widget::ThemePreview { rect, id, .. }
        | Widget::IconTile { rect, id, .. }
        | Widget::CheckBox { rect, id, .. }
        | Widget::Slider { rect, id, .. }
        | Widget::TextInput { rect, id, .. }
        | Widget::NavigationButtons { rect, id, .. }
        | Widget::Stepper { rect, id, .. }
            if rect.contains(px, py) =>
        {
            Some(id.clone())
        }
        Widget::SegmentedControl { rect, id, items, .. } if rect.contains(px, py) && !items.is_empty() => {
            let seg_w = (rect.w - 4.0).max(1.0) / items.len() as f32;
            let idx = (((px - rect.x - 2.0) / seg_w).floor().max(0.0) as usize).min(items.len() - 1);
            Some(format!("{id}#seg{idx}"))
        }
        Widget::TabBar { rect, id, items, .. } if rect.contains(px, py) && !items.is_empty() => {
            let tab_w = (rect.w - 6.0).max(1.0) / items.len() as f32;
            let idx = (((px - rect.x - 3.0) / tab_w).floor().max(0.0) as usize).min(items.len() - 1);
            Some(format!("{id}#tab{idx}"))
        }
        Widget::RadioGroup { rect, id, options, horizontal, .. } if rect.contains(px, py) && !options.is_empty() => {
            let idx = if *horizontal {
                let cw = (rect.w / options.len() as f32).max(1.0);
                (((px - rect.x) / cw).floor().max(0.0) as usize).min(options.len() - 1)
            } else {
                (((py - rect.y) / 28.0).floor().max(0.0) as usize).min(options.len() - 1)
            };
            Some(format!("{id}#rad{idx}"))
        }
        Widget::Sidebar { rect, id, .. } if rect.contains(px, py) => {
            let idx = ((py - rect.y - 8.0) / 38.0).floor().max(0.0) as usize;
            Some(format!("{id}#row{idx}"))
        }
        _ => None,
    }
}

fn slider_thumb_w(rect: Rect) -> f32 {
    36.0_f32.min((rect.w * 0.34).max(24.0))
}

fn slider_ratio_from_x(rect: Rect, px: f32) -> f32 {
    let thumb_w = slider_thumb_w(rect);
    let half_kw = thumb_w * 0.5;
    let span = (rect.w - thumb_w).max(1.0);
    ((px - (rect.x + half_kw)) / span).clamp(0.0, 1.0)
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
            | Widget::Popover { children, .. }
            | Widget::Modal { children, .. }
            | Widget::Sheet { children, .. } => {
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
        Widget::GlassButton { rect, id, loading, .. } if rect.contains(px, py) => {
            if !*loading {
                ui.pressed_id = Some(id.clone());
                ui.focused_widget_id = Some(id.clone());
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Trigger,
                });
                res.needs_redraw = true;
            }
            return true;
        }
        Widget::Toggle { rect, id, checked } if toggle_visual_rect(*rect).contains(px, py) => {
            ui.begin_switch_drag(id, toggle_visual_rect(*rect), *checked, px);
            ui.focused_widget_id = Some(id.clone());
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
            ui.pressed_id = Some(id.clone());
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
        Widget::TabBar { rect, id, items, .. } if rect.contains(px, py) && !items.is_empty() => {
            ui.pressed_id = Some(id.clone());
            ui.focused_widget_id = Some(id.clone());
            let tab_w = (rect.w - 6.0).max(1.0) / items.len() as f32;
            let idx = (((px - rect.x - 3.0) / tab_w).floor().max(0.0) as usize).min(items.len() - 1);
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Index(idx),
            });
            res.needs_redraw = true;
            return true;
        }
        Widget::Stepper { rect, id, value, min, max } if rect.contains(px, py) => {
            let is_inc = px >= rect.x + rect.w * 0.5;
            if (!is_inc && *value > *min) || (is_inc && *value < *max) {
                ui.pressed_id = Some(id.clone());
                ui.focused_widget_id = Some(id.clone());
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Bool(is_inc),
                });
                res.needs_redraw = true;
            }
            return true;
        }
        Widget::RadioGroup { rect, id, options, horizontal, .. } if rect.contains(px, py) && !options.is_empty() => {
            ui.focused_widget_id = Some(id.clone());
            let idx = if *horizontal {
                let cw = (rect.w / options.len() as f32).max(1.0);
                (((px - rect.x) / cw).floor().max(0.0) as usize).min(options.len() - 1)
            } else {
                (((py - rect.y) / 28.0).floor().max(0.0) as usize).min(options.len() - 1)
            };
            res.action = Some(WidgetAction {
                id: id.clone(),
                value: ActionValue::Index(idx),
            });
            res.needs_redraw = true;
        }
        Widget::ComboBox {
            rect,
            id,
            options,
            expanded,
            ..
        } => {
            if *expanded && !options.is_empty() {
                let pop_rect = combobox_popup_rect(*rect, options.len(), ui.viewport_height);
                if pop_rect.contains(px, py) {
                    let rel_y = py - pop_rect.y - COMBO_PAD_Y;
                    if rel_y >= 0.0 {
                        let idx = (rel_y / COMBO_ROW_H) as usize;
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
            if is_search_field(id, placeholder) && !text.is_empty() && px >= rect.x + rect.w - 32.0 {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Text(String::new()),
                });
            }
            ui.focused_input_id = Some(id.clone());
            ui.focused_widget_id = Some(id.clone());
            ui.reset_caret_blink();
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
            if let Some(idx) = split_sidebar_hit_index(*rect, items, px, py) {
                res.action = Some(WidgetAction {
                    id: id.clone(),
                    value: ActionValue::Index(idx),
                });
                res.needs_redraw = true;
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

        // Press lifts toggle lens without changing checked state until pointer release
        let hit_toggle = handle_pointer_press(&tree, &theme, &mut ui, 35.0, 72.0);
        assert!(hit_toggle.needs_redraw);
        assert!(hit_toggle.action.is_none());
        assert!(ui.active_switch.is_some());
        let release_toggle = handle_pointer_release(&mut ui);
        assert_eq!(
            release_toggle,
            Some(WidgetAction {
                id: "dark_mode".into(),
                value: ActionValue::Bool(true),
            })
        );
    }

    #[test]
    fn switch_press_drag_rubberband_and_midpoint_commit() {
        let theme = RageTheme::default();
        let mut ui = UiInteraction::default();
        let track = Rect::new(20.0, 60.0, 62.0, 26.0);
        let tree = vec![Widget::Toggle {
            rect: track,
            id: "wifi".into(),
            checked: false,
        }];

        // 1. Stationary press -> release toggles false -> true
        handle_pointer_press(&tree, &theme, &mut ui, 30.0, 73.0);
        assert_eq!(ui.pressed_id.as_deref(), Some("wifi"));
        assert_eq!(
            handle_pointer_release(&mut ui),
            Some(WidgetAction {
                id: "wifi".into(),
                value: ActionValue::Bool(true),
            })
        );

        // 2. Drag past midpoint -> stays true on release; drag far past edge applies rubber-banding
        handle_pointer_press(&tree, &theme, &mut ui, 26.0, 73.0);
        handle_pointer_motion(&tree, &mut ui, 68.0, 73.0);
        let dragged_pos = ui.active_switch.as_ref().unwrap().current_pos;
        assert!(dragged_pos > 1.0 && dragged_pos < 1.2, "expected rubber-band overshoot, got {dragged_pos}");
        assert_eq!(
            handle_pointer_release(&mut ui),
            Some(WidgetAction {
                id: "wifi".into(),
                value: ActionValue::Bool(true),
            })
        );

        // 3. Dragging past midpoint and back below 0.5 before release cancels toggle
        handle_pointer_press(&tree, &theme, &mut ui, 26.0, 73.0);
        handle_pointer_motion(&tree, &mut ui, 44.0, 73.0);
        assert!(ui.active_switch.as_ref().unwrap().dragged);
        assert!(ui.active_switch.as_ref().unwrap().current_pos >= 0.5);
        handle_pointer_motion(&tree, &mut ui, 28.0, 73.0);
        assert!(ui.active_switch.as_ref().unwrap().current_pos < 0.5);
        assert_eq!(handle_pointer_release(&mut ui), None);
    }

    #[test]
    fn combobox_flips_upward_near_bottom_and_dismisses_outside() {
        let theme = RageTheme::default();
        let mut ui = UiInteraction {
            viewport_height: 240.0,
            ..UiInteraction::default()
        };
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

    #[test]
    fn tab_bar_stepper_radio_and_glass_controls_render_and_dispatch() {
        let theme = RageTheme::default();
        let mut ui = UiInteraction::default();
        let tree = vec![
            Widget::TabBar {
                rect: Rect::new(20.0, 10.0, 240.0, 48.0),
                id: "tabs".into(),
                items: vec![
                    ("Home".into(), IconKind::Home),
                    ("Search".into(), IconKind::Search),
                    ("Files".into(), IconKind::Folder),
                ],
                selected: 0,
            },
            Widget::Stepper {
                rect: Rect::new(20.0, 70.0, 88.0, 32.0),
                id: "qty".into(),
                value: 2,
                min: 0,
                max: 5,
            },
            Widget::RadioGroup {
                rect: Rect::new(20.0, 112.0, 180.0, 56.0),
                id: "rad".into(),
                options: vec!["One".into(), "Two".into()],
                selected: 0,
                horizontal: false,
            },
            Widget::GlassButton {
                rect: Rect::new(20.0, 180.0, 110.0, 34.0),
                id: "busy".into(),
                label: "Wait".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: true,
            },
        ];

        let mut pixels = vec![0u8; 300 * 240 * 4];
        let mut canvas = Canvas::new(300, 240, &mut pixels);
        let mut fonts = FontCache::new();
        ui.active_slider_id = Some("qty".into());
        for w in &tree {
            w.draw(&mut canvas, &mut fonts, &theme, &ui);
        }

        let hit_tab = handle_pointer_press(&tree, &theme, &mut ui, 220.0, 32.0);
        assert_eq!(
            hit_tab.action,
            Some(WidgetAction {
                id: "tabs".into(),
                value: ActionValue::Index(2),
            })
        );
        let hit_inc = handle_pointer_press(&tree, &theme, &mut ui, 88.0, 85.0);
        assert_eq!(
            hit_inc.action,
            Some(WidgetAction {
                id: "qty".into(),
                value: ActionValue::Bool(true),
            })
        );
        let hit_rad = handle_pointer_press(&tree, &theme, &mut ui, 40.0, 150.0);
        assert_eq!(
            hit_rad.action,
            Some(WidgetAction {
                id: "rad".into(),
                value: ActionValue::Index(1),
            })
        );
        // Loading GlassButton ignores clicks while showing radial spinner
        let hit_busy = handle_pointer_press(&tree, &theme, &mut ui, 60.0, 196.0);
        assert_eq!(hit_busy.action, None);
    }

    #[test]
    fn confirm_dialog_and_modal_sheet_hit_testing() {
        let theme = RageTheme::default();
        let mut ui = UiInteraction::default();
        let dlg = vec![Widget::ConfirmDialog {
            rect: Rect::new(40.0, 40.0, 280.0, 150.0),
            id: "del_confirm".into(),
            title: "Delete Item?".into(),
            message: "This cannot be undone.".into(),
            confirm_label: "Delete".into(),
            cancel_label: "Cancel".into(),
            destructive: true,
        }];
        // btn_h = 36, by = 40 + 150 - 36 - 16 = 138; btn_w = 116
        let hit_cancel = handle_pointer_press(&dlg, &theme, &mut ui, 80.0, 156.0);
        assert_eq!(
            hit_cancel.action,
            Some(WidgetAction {
                id: "del_confirm".into(),
                value: ActionValue::Bool(false),
            })
        );
        let hit_ok = handle_pointer_press(&dlg, &theme, &mut ui, 260.0, 156.0);
        assert_eq!(
            hit_ok.action,
            Some(WidgetAction {
                id: "del_confirm".into(),
                value: ActionValue::Bool(true),
            })
        );

        let modal_and_sheet = vec![
            Widget::Button {
                rect: Rect::new(10.0, 10.0, 80.0, 30.0),
                id: "behind".into(),
                label: "Behind".into(),
                primary: false,
            },
            Widget::Modal {
                rect: Rect::new(60.0, 50.0, 260.0, 160.0),
                id: "info_modal".into(),
                title: "Details".into(),
                children: vec![Widget::GlassButton {
                    rect: Rect::new(90.0, 140.0, 120.0, 32.0),
                    id: "modal_ok".into(),
                    label: "OK".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                }],
            },
            Widget::Sheet {
                rect: Rect::new(40.0, 120.0, 300.0, 140.0),
                id: "share_sheet".into(),
                title: "Export".into(),
                children: vec![Widget::GlassButton {
                    rect: Rect::new(80.0, 190.0, 120.0, 32.0),
                    id: "sheet_go".into(),
                    label: "Go".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                }],
            },
        ];
        // Child button inside top Sheet fires child action
        let hit_child = handle_pointer_press(&modal_and_sheet, &theme, &mut ui, 120.0, 204.0);
        assert_eq!(
            hit_child.action,
            Some(WidgetAction {
                id: "sheet_go".into(),
                value: ActionValue::Trigger,
            })
        );
        // Clicking an scrim outside top Sheet triggers Sheet dismiss without hitting underlying "behind" button
        let hit_scrim = handle_pointer_press(&modal_and_sheet, &theme, &mut ui, 20.0, 20.0);
        assert_eq!(
            hit_scrim.action,
            Some(WidgetAction {
                id: "share_sheet".into(),
                value: ActionValue::Trigger,
            })
        );
    }

    #[test]
    fn radial_spinner_rotates_across_timestamps() {
        let mut p1 = vec![0u8; 48 * 48 * 4];
        let mut p2 = vec![0u8; 48 * 48 * 4];
        let t0 = Instant::now();
        let t1 = t0 + std::time::Duration::from_millis(225);
        {
            let mut c1 = Canvas::new(48, 48, &mut p1);
            draw_radial_spinner(&mut c1, 24.0, 24.0, 14.0, Color::from_rgb_hex(0x6C727F), t0);
        }
        {
            let mut c2 = Canvas::new(48, 48, &mut p2);
            draw_radial_spinner(&mut c2, 24.0, 24.0, 14.0, Color::from_rgb_hex(0x6C727F), t1);
        }
        assert!(p1.iter().any(|&b| b != 0), "spinner must render visible pixels");
        assert_ne!(p1, p2, "spinner blades must advance rotation over time");
    }

    #[test]
    fn search_field_detects_localized_placeholders_and_clears_via_badge() {
        assert!(is_search_field("store_search", "Поиск в pacman и AUR..."));
        assert!(is_search_field("store_search", "Пошук у pacman та AUR..."));
        assert!(is_search_field("find", "Find (Ctrl+F)..."));
        assert!(!is_search_field("wifi_pass", "Password"));
        assert!(!is_search_field("new_event", "Add event on Dec 1..."));

        let theme = RageTheme::default();
        let mut ui = UiInteraction::default();
        let widgets = vec![Widget::TextInput {
            rect: Rect::new(20.0, 20.0, 220.0, 36.0),
            id: "store_search".into(),
            text: "firefox".into(),
            placeholder: "Поиск в pacman и AUR...".into(),
        }];
        let clear_hit = handle_pointer_press(&widgets, &theme, &mut ui, 224.0, 38.0);
        assert_eq!(
            clear_hit.action,
            Some(WidgetAction {
                id: "store_search".into(),
                value: ActionValue::Text(String::new()),
            })
        );
        assert_eq!(ui.focused_input_id.as_deref(), Some("store_search"));
        assert!(!ui.keyboard_focus);
    }

    #[test]
    fn caret_blinks_on_half_second_cadence_and_hides_when_inactive() {
        let t0 = Instant::now();
        assert!(caret_blink_visible(t0, t0));
        assert!(caret_blink_visible(t0 + std::time::Duration::from_millis(520), t0));
        assert!(!caret_blink_visible(t0 + std::time::Duration::from_millis(530), t0));
        assert!(!caret_blink_visible(t0 + std::time::Duration::from_millis(1050), t0));
        assert!(caret_blink_visible(t0 + std::time::Duration::from_millis(1060), t0));

        let mut ui = UiInteraction {
            caret_epoch: t0,
            now: t0 + std::time::Duration::from_millis(200),
            ..UiInteraction::default()
        };
        assert!(ui.caret_visible());
        ui.now = t0 + std::time::Duration::from_millis(600);
        assert!(!ui.caret_visible());
        ui.now = t0 + std::time::Duration::from_millis(200);
        ui.active_window = false;
        assert!(!ui.caret_visible());
    }

    #[test]
    fn switch_lifted_lens_punches_out_track_and_renders_clear_glass_ring() {
        let w = 140_i32;
        let h = 72_i32;
        let track = Rect::new(39.0, 23.0, 62.0, 26.0);
        let accent = Color::from_rgb_hex(0x0A84FF);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for py in 0..h {
            for px in 0..w {
                let i = ((py * w + px) * 4) as usize;
                // Dark blue backdrop in BGRA
                buf[i] = 110;
                buf[i + 1] = 52;
                buf[i + 2] = 28;
                buf[i + 3] = 255;
            }
        }
        let mut ui = UiInteraction::default();
        ui.set_anim_immediate("sw_lift:sw", 1.0);
        ui.set_anim_immediate("sw_pos:sw", 1.0);
        ui.set_anim_immediate("sw_col:sw", 1.0);
        ui.pressed_id = Some("sw".into());
        {
            let mut canvas = Canvas::new(w, h, &mut buf);
            draw_animated_switch(&mut canvas, &ui, "sw", track, true, true, accent, false);
        }
        let px_bgr = |x: i32, y: i32| {
            let i = ((y * w + x) * 4) as usize;
            (buf[i], buf[i + 1], buf[i + 2])
        };
        // Center of inner refracted capsule (around x=78, y=36) stays distinctly green (#30D158)
        let (cb, cg, cr) = px_bgr(78, 36);
        assert!(cg > cb + 35 && cg > cr + 60, "expected vivid green inner pill, got BGR=({cb},{cg},{cr})");

        // Top clear glass ring inside lifted lens (y=24, above inner pill top y=26.9 and below rim) shows blue backdrop
        let (rb, rg, rr) = px_bgr(78, 24);
        assert!(rb > rg + 10 && rb > rr + 20, "expected clear blue backdrop in glass ring gap, got BGR=({rb},{rg},{rr})");

        if let Ok(path) = std::env::var("RAGE_DUMP_SWITCH_PNG") {
            let cw = 140_i32;
            let ch = 72_i32;
            let scale = 3_i32;
            let gap = 6_i32;
            let states = [
                ("ON rest", true, false, false),
                ("ON held", true, true, false),
                ("ON drag mid", true, true, true),
                ("OFF focus", false, false, false),
            ];
            let out_w = cw * scale;
            let out_h = (ch * states.len() as i32 + gap * (states.len() as i32 - 1)) * scale;
            let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];
            for c in rgba.as_chunks_mut::<4>().0 {
                c.copy_from_slice(&[20, 20, 24, 255]);
            }
            for (idx, (_, checked, held, mid)) in states.iter().enumerate() {
                let mut cell = vec![0u8; (cw * ch * 4) as usize];
                for py in 0..ch {
                    for px in 0..cw {
                        let diag = (px as f32 * 0.7 + py as f32) / (cw as f32 * 0.7 + ch as f32);
                        let i = ((py * cw + px) * 4) as usize;
                        // Diagonal teal/blue gradient backdrop
                        let r = (36.0 + 38.0 * (1.0 - diag)) as u8;
                        let g = (140.0 * (1.0 - diag) + 66.0 * diag) as u8;
                        let b = (105.0 * (1.0 - diag) + 128.0 * diag) as u8;
                        cell[i] = b;
                        cell[i + 1] = g;
                        cell[i + 2] = r;
                        cell[i + 3] = 255;
                    }
                }
                let mut sui = UiInteraction::default();
                let target = if *mid { 0.45 } else if *checked { 1.0 } else { 0.0 };
                sui.set_anim_immediate("sw_lift:d", if *held { 1.0 } else { 0.0 });
                sui.set_anim_immediate("sw_pos:d", target);
                sui.set_anim_immediate("sw_col:d", if target >= 0.5 { 1.0 } else { 0.0 });
                if *held {
                    sui.pressed_id = Some("d".into());
                }
                let focused = !*checked && !*held;
                {
                    let mut c = Canvas::new(cw, ch, &mut cell);
                    draw_animated_switch(&mut c, &sui, "d", Rect::new(39.0, 23.0, 62.0, 26.0), *checked, true, accent, focused);
                }
                let y_off = idx as i32 * (ch + gap) * scale;
                for sy in 0..ch {
                    for sx in 0..cw {
                        let si = ((sy * cw + sx) * 4) as usize;
                        let px_rgba = [cell[si + 2], cell[si + 1], cell[si], 255];
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let di = (((y_off + sy * scale + dy) * out_w + (sx * scale + dx)) * 4) as usize;
                                rgba[di..di + 4].copy_from_slice(&px_rgba);
                            }
                        }
                    }
                }
            }
            let _ = crate::media::save_rgba_png(std::path::Path::new(&path), out_w as u32, out_h as u32, &rgba, false);
        }
    }

    #[test]
    fn context_menu_layout_disabled_and_hover_neutral_fill() {
        let items = vec![
            ("Cut".into(), false),
            ("Copy".into(), false),
            ctx_menu_disabled("Paste"),
            ("---".into(), false),
            ("Delete".into(), true),
        ];
        // 6 + 34 + 34 + 34 + 14 + 34 + 6 = 162
        assert!((context_menu_total_height(&items) - 162.0).abs() < 0.01);
        assert_eq!(hit_test_context_menu(&items, 200.0, 20.0, 6.0 + 10.0), Some(0));
        assert_eq!(hit_test_context_menu(&items, 200.0, 20.0, 6.0 + 34.0 + 10.0), Some(1));
        assert_eq!(hit_test_context_menu(&items, 200.0, 20.0, 6.0 + 68.0 + 10.0), None);
        assert_eq!(hit_test_context_menu(&items, 200.0, 20.0, 6.0 + 102.0 + 5.0), None);
        assert_eq!(hit_test_context_menu(&items, 200.0, 20.0, 6.0 + 116.0 + 10.0), Some(4));

        // Verify destructive hovered row renders neutral hover background (not red tint)
        let mut fonts = FontCache::new();
        let w = 240_i32;
        let h = 210_i32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let light_theme = RageTheme {
            mode: ThemeMode::Light,
            ..RageTheme::default()
        };
        {
            let mut canvas = Canvas::new(w, h, &mut buf);
            canvas.clear(Color::from_rgba8(245, 245, 248, 255));
            draw_context_menu_popup(
                &mut canvas,
                &mut fonts,
                &light_theme,
                20.0,
                20.0,
                200.0,
                &items,
                40.0,
                20.0 + 6.0 + 116.0 + 10.0,
            );
        }
        // Sample inside destructive hovered row far right (x=200, y=148) away from text
        let px = ((148 * w + 200) * 4) as usize;
        let (b, g, r) = (buf[px], buf[px + 1], buf[px + 2]);
        assert!(
            (r as i32 - g as i32).abs() <= 6 && (g as i32 - b as i32).abs() <= 6,
            "expected neutral hover wash without red tint, got RGB=({r},{g},{b})"
        );

        if let Ok(path) = std::env::var("RAGE_DUMP_CTX_PNG") {
            let cw = 256_i32;
            let ch = 224_i32;
            let out_w = cw * 2;
            let mut out = vec![0u8; (out_w * ch * 4) as usize];
            for (col, dark) in [(0, false), (1, true)] {
                let mut cell = vec![0u8; (cw * ch * 4) as usize];
                if dark {
                    for py in 0..ch {
                        for px in 0..cw {
                            let u = px as f32 / cw as f32;
                            let v = py as f32 / ch as f32;
                            let idx = ((py * cw + px) * 4) as usize;
                            let r = (224.0 * (1.0 - u) + 34.0 * u * (1.0 - v) + 84.0 * v).clamp(0.0, 255.0) as u8;
                            let g = (108.0 * (1.0 - u) + 30.0 * v + 42.0 * (1.0 - v)).clamp(0.0, 255.0) as u8;
                            let b = (28.0 * (1.0 - u) + 88.0 * u * (1.0 - v) + 64.0 * v).clamp(0.0, 255.0) as u8;
                            cell[idx] = b;
                            cell[idx + 1] = g;
                            cell[idx + 2] = r;
                            cell[idx + 3] = 255;
                        }
                    }
                } else {
                    let mut bg_c = Canvas::new(cw, ch, &mut cell);
                    bg_c.clear(Color::from_rgba8(245, 245, 248, 255));
                }
                let t = RageTheme {
                    mode: if dark { ThemeMode::Dark } else { ThemeMode::Light },
                    ..RageTheme::default()
                };
                let hover_y = if dark { 24.0 + 6.0 + 10.0 } else { 24.0 + 6.0 + 116.0 + 10.0 };
                {
                    let mut c = Canvas::new(cw, ch, &mut cell);
                    draw_context_menu_popup(&mut c, &mut fonts, &t, 28.0, 24.0, 200.0, &items, 64.0, hover_y);
                }
                for y in 0..ch {
                    for x in 0..cw {
                        let si = ((y * cw + x) * 4) as usize;
                        let di = ((y * out_w + col * cw + x) * 4) as usize;
                        out[di..di + 4].copy_from_slice(&[cell[si + 2], cell[si + 1], cell[si], 255]);
                    }
                }
            }
            let _ = crate::media::save_rgba_png(std::path::Path::new(&path), out_w as u32, ch as u32, &out, false);
        }
    }

    #[test]
    fn find_text_input_at_handles_containers_and_modals() {
        let widgets = vec![
            Widget::ScrollArea {
                rect: Rect::new(0.0, 40.0, 400.0, 300.0),
                children: vec![Widget::Card {
                    rect: Rect::new(20.0, 60.0, 360.0, 100.0),
                    children: vec![Widget::TextInput {
                        rect: Rect::new(30.0, 80.0, 200.0, 32.0),
                        id: "search".into(),
                        text: "hello".into(),
                        placeholder: String::new(),
                    }],
                }],
            },
        ];
        assert_eq!(
            find_text_input_at(&widgets, 50.0, 95.0),
            Some(("search".into(), "hello".into()))
        );
        assert_eq!(find_text_input_at(&widgets, 50.0, 20.0), None);

        let with_modal = vec![
            widgets[0].clone(),
            Widget::Modal {
                rect: Rect::new(100.0, 100.0, 300.0, 200.0),
                id: "dlg".into(),
                title: "Modal".into(),
                children: vec![Widget::TextInput {
                    rect: Rect::new(120.0, 180.0, 220.0, 32.0),
                    id: "modal_in".into(),
                    text: "world".into(),
                    placeholder: String::new(),
                }],
            },
        ];
        // Background input blocked when modal is open; modal input resolves cleanly
        assert_eq!(find_text_input_at(&with_modal, 50.0, 95.0), None);
        assert_eq!(
            find_text_input_at(&with_modal, 150.0, 195.0),
            Some(("modal_in".into(), "world".into()))
        );
    }

    #[test]
    fn split_sidebar_hit_index_skips_section_headers() {
        let rect = Rect::new(0.0, 40.0, 220.0, 400.0);
        let items = vec![
            ("##FAVORITES".into(), IconKind::Home),
            ("Home".into(), IconKind::Home),
            ("##LOCATIONS".into(), IconKind::Disks),
            ("USB".into(), IconKind::Disks),
        ];
        // Header 0 occupies y=46..68 -> ignored
        assert_eq!(split_sidebar_hit_index(rect, &items, 40.0, 56.0), None);
        // Item 1 ("Home") starts at y=70..104 -> index 1
        assert_eq!(split_sidebar_hit_index(rect, &items, 40.0, 82.0), Some(1));
        // Header 2 occupies y=107+8=115..137 -> ignored
        assert_eq!(split_sidebar_hit_index(rect, &items, 40.0, 124.0), None);
        // Item 3 ("USB") starts at y=139..173 -> index 3
        assert_eq!(split_sidebar_hit_index(rect, &items, 40.0, 150.0), Some(3));
    }

    #[test]
    fn context_menu_shell_and_hovered_items_render_distinct_hover_states() {
        let items = vec![
            ("Open".into(), false),
            ("---".into(), false),
            ("Delete".into(), true),
        ];
        let theme = RageTheme::default();
        let mut fonts = FontCache::new();
        let w = 220;
        let h = 120;
        let mut render_state = |hovered_idx: Option<usize>| {
            let mut buf = vec![0u8; w * h * 4];
            let mut canvas = Canvas::new(w as i32, h as i32, &mut buf);
            draw_context_menu_shell(&mut canvas, &theme, 16.0, 16.0, 180.0, &items);
            draw_context_menu_items_hovered(
                &mut canvas,
                &mut fonts,
                &theme,
                16.0,
                16.0,
                180.0,
                &items,
                hovered_idx,
            );
            buf
        };
        let none_buf = render_state(None);
        let hov0_buf = render_state(Some(0));
        let hov2_buf = render_state(Some(2));
        assert!(none_buf.iter().any(|&b| b != 0), "expected non-empty menu pixels");
        assert_ne!(none_buf, hov0_buf, "hovering item 0 must highlight its row");
        assert_ne!(hov0_buf, hov2_buf, "moving hover to item 2 must update row highlight");
    }
}
