//! Compositor-drawn Server-Side Decorations (SSD) for Wayland `xdg-decoration`
//! and XWayland windows that request system titlebars and borders.

use std::collections::HashMap;

use rage_theme::{Color, RageTheme, ThemeMode, WindowButtonsSide};
use rage_ui::{draw_glyph_icon, Canvas, FontCache, IconKind};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    utils::{Logical, Physical, Point, Rectangle, Transform},
};
use wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;

use crate::{cursor::CursorShape, shell::ShellRenderElement};

/// Height in logical pixels of the native compositor-drawn SSD titlebar.
pub const SSD_TITLEBAR_H: i32 = 36;
/// Invisible outer resize grab margin in logical pixels around non-maximized SSD frames.
pub const SSD_RESIZE_BORDER: i32 = 6;

/// Interactive window control button inside an SSD titlebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SsdButton {
    Close,
    Minimize,
    Maximize,
}

/// Interactive region hit-tested inside an SSD window frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsdPart {
    Button(SsdButton),
    TitleBar,
    ResizeEdge(ResizeEdge),
}

/// Tracked pointer hover state over compositor SSD chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SsdHoverState {
    pub window_key: u64,
    pub part: SsdPart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SsdCacheKey {
    width: i32,
    active: bool,
    maximized: bool,
    dark: bool,
    buttons_right: bool,
    colored_controls: bool,
    radius_x10: i32,
    button_size_x10: i32,
    hovered_btn: Option<SsdButton>,
    title: String,
}

struct CachedSsdTitlebar {
    key: SsdCacheKey,
    buffer: MemoryRenderBuffer,
}

/// Per-window cached rasterized SSD titlebar buffers owned by [`crate::state::RageState`].
#[derive(Default)]
pub struct SsdTitlebarCache {
    entries: HashMap<u64, CachedSsdTitlebar>,
}

/// Returns the logical titlebar rectangle directly above `client_geo`.
pub fn ssd_titlebar_rect(client_geo: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        Point::from((client_geo.loc.x, client_geo.loc.y - SSD_TITLEBAR_H)),
        (client_geo.size.w.max(1), SSD_TITLEBAR_H).into(),
    )
}

/// Returns the outer window frame rectangle including the SSD titlebar when enabled.
pub fn ssd_frame_rect(
    client_geo: Rectangle<i32, Logical>,
    has_ssd: bool,
) -> Rectangle<i32, Logical> {
    if !has_ssd {
        return client_geo;
    }
    Rectangle::new(
        Point::from((client_geo.loc.x, client_geo.loc.y - SSD_TITLEBAR_H)),
        (
            client_geo.size.w,
            client_geo.size.h.saturating_add(SSD_TITLEBAR_H),
        )
            .into(),
    )
}

/// Computes local `(cx, cy, button)` centers inside the `width x SSD_TITLEBAR_H` bar.
pub fn ssd_button_centers(
    width: i32,
    side: WindowButtonsSide,
    btn_size: f32,
    colored: bool,
) -> [(f32, f32, SsdButton); 3] {
    let wf = width.max(120) as f32;
    let cy = SSD_TITLEBAR_H as f32 * 0.5;
    let step = if colored {
        btn_size + 1.0
    } else {
        btn_size + 6.0
    };
    let start = 9.0 + btn_size * 0.5;
    match side {
        WindowButtonsSide::Left => [
            (start, cy, SsdButton::Close),
            (start + step, cy, SsdButton::Minimize),
            (start + step * 2.0, cy, SsdButton::Maximize),
        ],
        WindowButtonsSide::Right => {
            let right_edge = wf - start;
            [
                (right_edge - step * 2.0, cy, SsdButton::Minimize),
                (right_edge - step, cy, SsdButton::Maximize),
                (right_edge, cy, SsdButton::Close),
            ]
        }
    }
}

/// Hit-tests SSD resize borders, control buttons, and titlebar drag zone around `client_geo`.
pub fn hit_test_ssd_window(
    pos: Point<f64, Logical>,
    client_geo: Rectangle<i32, Logical>,
    maximized: bool,
    theme: &RageTheme,
) -> Option<SsdPart> {
    if client_geo.size.w <= 0 || client_geo.size.h <= 0 {
        return None;
    }

    let tb = ssd_titlebar_rect(client_geo);
    let frame = ssd_frame_rect(client_geo, true);
    let b = SSD_RESIZE_BORDER as f64;
    let fx = frame.loc.x as f64;
    let fy = frame.loc.y as f64;
    let fr = (frame.loc.x + frame.size.w) as f64;
    let fb = (frame.loc.y + frame.size.h) as f64;

    // Client surface itself handles internal pointer events once outside resize borders.
    let cx = client_geo.loc.x as f64;
    let cy_top = client_geo.loc.y as f64;
    let cr = (client_geo.loc.x + client_geo.size.w) as f64;
    let cb = (client_geo.loc.y + client_geo.size.h) as f64;
    if pos.x >= cx && pos.x < cr && pos.y >= cy_top && pos.y < cb {
        return None;
    }

    if !maximized {
        let within_outer_x = pos.x >= fx - b && pos.x < fr + b;
        let within_outer_y = pos.y >= fy - b && pos.y < fb + b;
        if within_outer_x && within_outer_y {
            let in_left = pos.x < fx;
            let in_right = pos.x >= fr;
            let in_top = pos.y < fy + 4.0;
            let in_bottom = pos.y >= fb;
            if in_top {
                if pos.x < fx + b {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::TopLeft));
                }
                if pos.x >= fr - b {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::TopRight));
                }
                return Some(SsdPart::ResizeEdge(ResizeEdge::Top));
            }
            if in_bottom {
                if pos.x < fx + b {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::BottomLeft));
                }
                if pos.x >= fr - b {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::BottomRight));
                }
                return Some(SsdPart::ResizeEdge(ResizeEdge::Bottom));
            }
            if in_left {
                if pos.y < fy + 10.0 {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::TopLeft));
                }
                if pos.y >= fb - 10.0 {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::BottomLeft));
                }
                return Some(SsdPart::ResizeEdge(ResizeEdge::Left));
            }
            if in_right {
                if pos.y < fy + 10.0 {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::TopRight));
                }
                if pos.y >= fb - 10.0 {
                    return Some(SsdPart::ResizeEdge(ResizeEdge::BottomRight));
                }
                return Some(SsdPart::ResizeEdge(ResizeEdge::Right));
            }
        }
    }

    let tb_x0 = tb.loc.x as f64;
    let tb_y0 = tb.loc.y as f64;
    let tb_x1 = (tb.loc.x + tb.size.w) as f64;
    let tb_y1 = (tb.loc.y + tb.size.h) as f64;
    if pos.x >= tb_x0 && pos.x < tb_x1 && pos.y >= tb_y0 && pos.y < tb_y1 {
        let local_x = (pos.x - tb_x0) as f32;
        let local_y = (pos.y - tb_y0) as f32;
        let geom = &theme.geometry;
        let r_hit = if geom.colored_window_controls {
            9.0
        } else {
            geom.window_button_size * 0.5 + 2.0
        };
        for (bx, by, btn) in ssd_button_centers(
            tb.size.w,
            theme.shell.buttons_side,
            geom.window_button_size,
            geom.colored_window_controls,
        ) {
            let dist = ((local_x - bx).powi(2) + (local_y - by).powi(2)).sqrt();
            if dist <= r_hit {
                return Some(SsdPart::Button(btn));
            }
        }
        return Some(SsdPart::TitleBar);
    }

    None
}

/// Maps an SSD chrome hit part to the matching compositor cursor icon.
pub fn cursor_shape_for_ssd_part(part: SsdPart) -> CursorShape {
    match part {
        SsdPart::Button(_) => CursorShape::Pointer,
        SsdPart::TitleBar => CursorShape::Default,
        SsdPart::ResizeEdge(edge) => match edge {
            ResizeEdge::Left | ResizeEdge::Right => CursorShape::ResizeEW,
            ResizeEdge::Top | ResizeEdge::Bottom => CursorShape::ResizeNS,
            ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorShape::ResizeNWSE,
            ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorShape::ResizeNESW,
            _ => CursorShape::Default,
        },
    }
}

fn rasterize_ssd_titlebar_buffer(
    width: i32,
    title: &str,
    active: bool,
    maximized: bool,
    hovered_btn: Option<SsdButton>,
    theme: &RageTheme,
    fonts: &mut FontCache,
) -> MemoryRenderBuffer {
    let w = width.max(1);
    let h = SSD_TITLEBAR_H;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w, h, &mut pixels);

    let wf = w as f32;
    let hf = h as f32;
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    let palette = theme.palette();
    let geom = &theme.geometry;
    let radius = if maximized { 0.0 } else { geom.window_radius };

    if geom.continuous_corners && radius > 0.0 {
        canvas.fill_continuous_rect(0.0, 0.0, wf, hf, radius, palette.surface_bg);
    } else {
        canvas.fill_rounded_rect(0.0, 0.0, wf, hf, radius, palette.surface_bg);
    }
    canvas.fill_rounded_rect(0.0, hf * 0.5, wf, hf * 0.5, 0.0, palette.surface_bg);

    if radius > 0.0 {
        let top_highlight = Color::from_rgba8(255, 255, 255, if is_dark { 46 } else { 38 });
        let span = (wf - radius * 1.2).max(0.0);
        if span > 0.0 {
            canvas.fill_rounded_rect(radius * 0.6, 0.0, span, 1.0, 0.0, top_highlight);
        }
    }
    canvas.fill_rounded_rect(0.0, hf - 1.0, wf, 1.0, 0.0, palette.header_separator);

    let btns = ssd_button_centers(
        w,
        theme.shell.buttons_side,
        geom.window_button_size,
        geom.colored_window_controls,
    );
    let any_hovered = hovered_btn.is_some();
    let r_hit = geom.window_button_size * 0.5;

    for (cx, cy, btn) in btns {
        let dot_col = match btn {
            SsdButton::Close => Color::from_rgb_hex(0xEE5A6A),
            SsdButton::Minimize => Color::from_rgb_hex(0xF4B63F),
            SsdButton::Maximize => Color::from_rgb_hex(0x3CC68A),
        };
        let is_hovered = hovered_btn == Some(btn);
        let glyph = match btn {
            SsdButton::Close => IconKind::Close,
            SsdButton::Minimize => IconKind::Minimize,
            SsdButton::Maximize => IconKind::Maximize,
        };
        if geom.colored_window_controls {
            let dot_r = 6.5;
            let fill = if active || any_hovered {
                dot_col
            } else {
                palette
                    .text_primary
                    .with_alpha(if is_dark { 0.30 } else { 0.20 })
            };
            canvas.fill_circle(cx, cy, dot_r, fill);
            canvas.stroke_circle(cx, cy, dot_r, 0.5, Color::from_rgba8(0, 0, 0, 31));
            if any_hovered {
                draw_glyph_icon(
                    &mut canvas,
                    cx,
                    cy,
                    8.5,
                    glyph,
                    Color::from_rgba8(0, 0, 0, 170),
                );
            }
        } else {
            canvas.fill_glass_circle(cx, cy, r_hit, is_dark, is_hovered, false);
            let ink = if is_dark {
                Color::from_rgb_hex(0xFFFFFF)
            } else {
                Color::from_rgb_hex(0x0C0C0C)
            }
            .with_alpha(if active || is_hovered { 1.0 } else { 0.5 });
            draw_glyph_icon(&mut canvas, cx, cy, 13.0, glyph, ink);
        }
    }

    let right_btns = matches!(theme.shell.buttons_side, WindowButtonsSide::Right);
    let min_x = if right_btns { 16.0 } else { 88.0 };
    let max_x = wf - if right_btns { 88.0 } else { 16.0 };
    let title_area_w = (max_x - min_x).max(24.0);
    let title_col = if active {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let elided = fonts.elide_text(title, title_area_w, 13.0, true);
    let text_w = fonts.measure_width_bold(&elided, 13.0);
    let tx = ((wf - text_w) * 0.5).clamp(min_x, (max_x - text_w).max(min_x));
    let ty = hf * 0.62;
    canvas.draw_text_bold(fonts, &elided, tx, ty, 13.0, title_col);

    MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        (w, h),
        1,
        Transform::Normal,
        None,
    )
}

impl SsdTitlebarCache {
    /// Returns a cached (or newly rasterized) render element for an SSD window titlebar.
    #[allow(clippy::too_many_arguments)]
    pub fn render_titlebar_element(
        &mut self,
        renderer: &mut GlesRenderer,
        wkey: u64,
        client_geo: Rectangle<i32, Logical>,
        out_origin: Point<i32, Logical>,
        out_scale: f64,
        title: &str,
        active: bool,
        maximized: bool,
        hovered_btn: Option<SsdButton>,
        theme: &RageTheme,
        fonts: &mut FontCache,
        alpha: f32,
    ) -> Option<ShellRenderElement> {
        if client_geo.size.w <= 0 {
            return None;
        }
        let key = SsdCacheKey {
            width: client_geo.size.w,
            active,
            maximized,
            dark: matches!(theme.mode, ThemeMode::Dark),
            buttons_right: matches!(theme.shell.buttons_side, WindowButtonsSide::Right),
            colored_controls: theme.geometry.colored_window_controls,
            radius_x10: (theme.geometry.window_radius * 10.0).round() as i32,
            button_size_x10: (theme.geometry.window_button_size * 10.0).round() as i32,
            hovered_btn,
            title: title.to_string(),
        };

        let needs_rebuild = self
            .entries
            .get(&wkey)
            .is_none_or(|entry| entry.key != key);
        if needs_rebuild {
            let buffer = rasterize_ssd_titlebar_buffer(
                client_geo.size.w,
                title,
                active,
                maximized,
                hovered_btn,
                theme,
                fonts,
            );
            self.entries
                .insert(wkey, CachedSsdTitlebar { key, buffer });
        }

        let buffer = &self.entries.get(&wkey)?.buffer;
        let phys_loc: Point<f64, Physical> = Point::from((
            ((client_geo.loc.x - out_origin.x) as f64) * out_scale,
            ((client_geo.loc.y - SSD_TITLEBAR_H - out_origin.y) as f64) * out_scale,
        ));
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            phys_loc,
            buffer,
            (alpha < 0.999).then_some(alpha.clamp(0.0, 1.0)),
            None,
            None,
            Kind::Unspecified,
        )
        .ok()
        .map(ShellRenderElement::Ui)
    }

    /// Drops cached SSD titlebar textures for closed or unmapped windows.
    pub fn retain_keys(&mut self, active_keys: &[u64]) {
        self.entries.retain(|k, _| active_keys.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titlebar_and_frame_geometry_offset_above_client_surface() {
        let client = Rectangle::new((120, 96).into(), (800, 600).into());
        assert_eq!(
            ssd_titlebar_rect(client),
            Rectangle::new((120, 60).into(), (800, SSD_TITLEBAR_H).into())
        );
        assert_eq!(ssd_frame_rect(client, false), client);
        assert_eq!(
            ssd_frame_rect(client, true),
            Rectangle::new((120, 60).into(), (800, 600 + SSD_TITLEBAR_H).into())
        );
    }

    #[test]
    fn hit_tests_buttons_titlebar_and_resize_edges_for_left_and_right_layouts() {
        let mut theme = RageTheme::default();
        theme.shell.buttons_side = WindowButtonsSide::Left;
        let client = Rectangle::new((100, 100).into(), (600, 400).into());
        let tb = ssd_titlebar_rect(client);

        let left_btns = ssd_button_centers(
            tb.size.w,
            theme.shell.buttons_side,
            theme.geometry.window_button_size,
            theme.geometry.colored_window_controls,
        );
        assert_eq!(
            hit_test_ssd_window(
                Point::from((tb.loc.x as f64 + left_btns[0].0 as f64, tb.loc.y as f64 + left_btns[0].1 as f64)),
                client,
                false,
                &theme,
            ),
            Some(SsdPart::Button(SsdButton::Close))
        );
        assert_eq!(
            hit_test_ssd_window(
                Point::from((tb.loc.x as f64 + 300.0, tb.loc.y as f64 + 18.0)),
                client,
                false,
                &theme,
            ),
            Some(SsdPart::TitleBar)
        );
        assert_eq!(
            hit_test_ssd_window(Point::from((300.0, 250.0)), client, false, &theme),
            None
        );
        assert_eq!(
            hit_test_ssd_window(
                Point::from((client.loc.x as f64 - 3.0, 250.0)),
                client,
                false,
                &theme,
            ),
            Some(SsdPart::ResizeEdge(ResizeEdge::Left))
        );
        assert_eq!(
            hit_test_ssd_window(
                Point::from(((client.loc.x + client.size.w) as f64 + 2.0, (client.loc.y + client.size.h) as f64 + 2.0)),
                client,
                false,
                &theme,
            ),
            Some(SsdPart::ResizeEdge(ResizeEdge::BottomRight))
        );
        // Maximized windows suppress outer resize hit targets cleanly.
        assert_eq!(
            hit_test_ssd_window(
                Point::from((client.loc.x as f64 - 3.0, 250.0)),
                client,
                true,
                &theme,
            ),
            None
        );

        theme.shell.buttons_side = WindowButtonsSide::Right;
        let right_btns = ssd_button_centers(
            tb.size.w,
            theme.shell.buttons_side,
            theme.geometry.window_button_size,
            theme.geometry.colored_window_controls,
        );
        assert_eq!(
            hit_test_ssd_window(
                Point::from((tb.loc.x as f64 + right_btns[2].0 as f64, tb.loc.y as f64 + right_btns[2].1 as f64)),
                client,
                false,
                &theme,
            ),
            Some(SsdPart::Button(SsdButton::Close))
        );
    }

    #[test]
    fn rasterizes_ssd_titlebar_in_light_and_dark_themes() {
        let mut fonts = FontCache::new();
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let theme = RageTheme {
                mode,
                ..Default::default()
            };
            let _buf = rasterize_ssd_titlebar_buffer(
                480,
                "Choose Profile",
                true,
                false,
                Some(SsdButton::Close),
                &theme,
                &mut fonts,
            );
        }
    }
}
