//! Detailed pure-Rust SVG cursor theme for RageOS.
//!
//! Loads standalone SVG cursor assets (`assets/cursors/*.svg` / `/usr/share/rageos/cursors/*.svg`)
//! with compile-time embedded fallbacks, rasterizing each shape cleanly at the output's native
//! integer scale factor (`24 * scale` physical pixels) with soft `<filter>` Gaussian drop shadows,
//! crisp white contrast outlines, subtle dark gradients, and exact logical hotspots.

use std::collections::HashMap;

use rage_theme::Color;
use rage_ui::{render_svg_bytes, resolve_asset_path, Canvas};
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
    input::pointer::CursorIcon,
    utils::{Logical, Physical, Point, Rectangle, Size, Transform},
};

const CURSOR_LOGICAL_PX: i32 = 24;

/// Computes exact native physical cursor texture side length for an output scale factor.
pub fn cursor_physical_px(output_scale: f64) -> i32 {
    ((CURSOR_LOGICAL_PX as f64) * output_scale.clamp(0.5, 3.0))
        .round()
        .max(16.0) as i32
}

/// Logical cursor shapes rendered by the RageOS compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CursorShape {
    #[default]
    Default,
    Pointer,
    Text,
    Crosshair,
    Move,
    Grab,
    Grabbing,
    ResizeEW,
    ResizeNS,
    ResizeNWSE,
    ResizeNESW,
    NotAllowed,
    Wait,
}

impl CursorShape {
    /// Maps a Wayland `wp_cursor_shape_v1` / CSS `CursorIcon` to our detailed RageOS shape.
    pub fn from_cursor_icon(icon: CursorIcon) -> Self {
        match icon {
            CursorIcon::Default | CursorIcon::ContextMenu | CursorIcon::Help => Self::Default,
            CursorIcon::Pointer | CursorIcon::Alias | CursorIcon::Copy => Self::Pointer,
            CursorIcon::Text | CursorIcon::VerticalText => Self::Text,
            CursorIcon::Crosshair | CursorIcon::Cell => Self::Crosshair,
            CursorIcon::Move | CursorIcon::AllScroll => Self::Move,
            CursorIcon::Grab => Self::Grab,
            CursorIcon::Grabbing => Self::Grabbing,
            CursorIcon::EResize
            | CursorIcon::WResize
            | CursorIcon::EwResize
            | CursorIcon::ColResize => Self::ResizeEW,
            CursorIcon::NResize
            | CursorIcon::SResize
            | CursorIcon::NsResize
            | CursorIcon::RowResize => Self::ResizeNS,
            CursorIcon::NwResize | CursorIcon::SeResize | CursorIcon::NwseResize => {
                Self::ResizeNWSE
            }
            CursorIcon::NeResize | CursorIcon::SwResize | CursorIcon::NeswResize => {
                Self::ResizeNESW
            }
            CursorIcon::NotAllowed | CursorIcon::NoDrop => Self::NotAllowed,
            CursorIcon::Wait | CursorIcon::Progress => Self::Wait,
            _ => Self::Default,
        }
    }

    /// Logical hotspot offset `(x, y)` in the 24x24 logical coordinate space.
    pub fn hotspot(self) -> (f64, f64) {
        match self {
            Self::Default | Self::NotAllowed => (5.0, 2.8),
            Self::Pointer => (9.6, 2.8),
            Self::Grab => (12.0, 11.5),
            Self::Text
            | Self::Crosshair
            | Self::Move
            | Self::Grabbing
            | Self::ResizeEW
            | Self::ResizeNS
            | Self::ResizeNWSE
            | Self::ResizeNESW
            | Self::Wait => (12.0, 12.0),
        }
    }

    /// Asset filename under `assets/cursors/` and `/usr/share/rageos/cursors/`.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Default => "default.svg",
            Self::Pointer => "pointer.svg",
            Self::Text => "text.svg",
            Self::Crosshair => "crosshair.svg",
            Self::Move => "move.svg",
            Self::Grab => "grab.svg",
            Self::Grabbing => "grabbing.svg",
            Self::ResizeEW => "ew-resize.svg",
            Self::ResizeNS => "ns-resize.svg",
            Self::ResizeNWSE => "nwse-resize.svg",
            Self::ResizeNESW => "nesw-resize.svg",
            Self::NotAllowed => "not-allowed.svg",
            Self::Wait => "wait.svg",
        }
    }

    /// Embedded SVG bytes compiled into the binary as fallback when asset files aren't on disk.
    pub fn embedded_svg(self) -> &'static [u8] {
        match self {
            Self::Default => include_bytes!("../../../assets/cursors/default.svg"),
            Self::Pointer => include_bytes!("../../../assets/cursors/pointer.svg"),
            Self::Text => include_bytes!("../../../assets/cursors/text.svg"),
            Self::Crosshair => include_bytes!("../../../assets/cursors/crosshair.svg"),
            Self::Move => include_bytes!("../../../assets/cursors/move.svg"),
            Self::Grab => include_bytes!("../../../assets/cursors/grab.svg"),
            Self::Grabbing => include_bytes!("../../../assets/cursors/grabbing.svg"),
            Self::ResizeEW => include_bytes!("../../../assets/cursors/ew-resize.svg"),
            Self::ResizeNS => include_bytes!("../../../assets/cursors/ns-resize.svg"),
            Self::ResizeNWSE => include_bytes!("../../../assets/cursors/nwse-resize.svg"),
            Self::ResizeNESW => include_bytes!("../../../assets/cursors/nesw-resize.svg"),
            Self::NotAllowed => include_bytes!("../../../assets/cursors/not-allowed.svg"),
            Self::Wait => include_bytes!("../../../assets/cursors/wait.svg"),
        }
    }
}

/// Cached rasterized cursor sprite with logical hotspot and physical side length.
pub struct CursorSprite {
    pub buffer: MemoryRenderBuffer,
    pub hotspot: (f64, f64),
    pub phys_px: i32,
}

/// Lazy-cached pure-Rust cursor theme manager owned by `ShellState`.
pub struct CursorTheme {
    sprites: HashMap<(CursorShape, i32), CursorSprite>,
}

/// Converts logical pointer location + logical hotspot into physical buffer origin for `MemoryRenderBufferRenderElement`.
pub fn physical_cursor_origin(
    loc: Point<f64, Logical>,
    hotspot: (f64, f64),
    output_scale: f64,
) -> Point<f64, Physical> {
    let s = output_scale.max(0.5);
    Point::from(((loc.x - hotspot.0) * s, (loc.y - hotspot.1) * s))
}

impl CursorTheme {
    pub fn new() -> Self {
        let mut theme = Self {
            sprites: HashMap::with_capacity(16),
        };
        theme.ensure_loaded(CursorShape::Default, CURSOR_LOGICAL_PX);
        theme
    }

    fn ensure_loaded(&mut self, shape: CursorShape, phys_px: i32) {
        let px = phys_px.clamp(16, CURSOR_LOGICAL_PX * 3);
        self.sprites
            .entry((shape, px))
            .or_insert_with(|| rasterize_cursor_sprite_px(shape, px));
    }

    pub fn sprite(&mut self, shape: CursorShape, output_scale: f64) -> &CursorSprite {
        let phys_px = cursor_physical_px(output_scale);
        self.ensure_loaded(shape, phys_px);
        &self.sprites[&(shape, phys_px)]
    }

    /// Creates a positioned Smithay render element offset by the sprite's exact scaled hotspot.
    pub fn render_element(
        &mut self,
        renderer: &mut GlesRenderer,
        shape: CursorShape,
        loc: Point<f64, Logical>,
        output_scale: f64,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        let sprite = self.sprite(shape, output_scale);
        let origin = physical_cursor_origin(loc, sprite.hotspot, output_scale);
        let draw_pos = Point::from((origin.x.round(), origin.y.round()));
        let src = Rectangle::from_size(Size::from((sprite.phys_px as f64, sprite.phys_px as f64)));
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            draw_pos,
            &sprite.buffer,
            None,
            Some(src),
            Some(Size::from((CURSOR_LOGICAL_PX, CURSOR_LOGICAL_PX))),
            Kind::Cursor,
        )
        .ok()
    }
}

impl Default for CursorTheme {
    fn default() -> Self {
        Self::new()
    }
}

fn load_cursor_svg_bytes(shape: CursorShape) -> std::borrow::Cow<'static, [u8]> {
    if let Some(path) = resolve_asset_path("cursors", shape.file_name()) {
        if let Ok(bytes) = std::fs::read(path) {
            if !bytes.is_empty() {
                return std::borrow::Cow::Owned(bytes);
            }
        }
    }
    std::borrow::Cow::Borrowed(shape.embedded_svg())
}

/// Rasterizes a single detailed SVG cursor shape at an exact physical pixel square size (`phys_px`).
pub fn rasterize_cursor_sprite_px(shape: CursorShape, phys_px: i32) -> CursorSprite {
    let phys_px = phys_px.clamp(16, CURSOR_LOGICAL_PX * 3);
    let hotspot = shape.hotspot();
    let svg_bytes = load_cursor_svg_bytes(shape);
    if let Some(img) = render_svg_bytes(&svg_bytes, phys_px, phys_px, None) {
        let buffer = MemoryRenderBuffer::from_slice(
            &img.data,
            Fourcc::Argb8888,
            (img.width, img.height),
            1,
            Transform::Normal,
            None,
        );
        return CursorSprite {
            buffer,
            hotspot,
            phys_px: img.width,
        };
    }

    // Minimal procedural fallback (only used if SVG parsing ever fails)
    let mut pixels = vec![0u8; (CURSOR_LOGICAL_PX * CURSOR_LOGICAL_PX * 4) as usize];
    let mut canvas = Canvas::new(CURSOR_LOGICAL_PX, CURSOR_LOGICAL_PX, &mut pixels);
    canvas.fill_triangle((4.0, 2.5), (4.0, 17.5), (16.0, 12.1), Color::from_rgb_hex(0xFFFFFF));
    canvas.fill_triangle((5.2, 4.4), (5.2, 15.2), (13.8, 11.4), Color::from_rgb_hex(0x14171F));
    let buffer = MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        (CURSOR_LOGICAL_PX, CURSOR_LOGICAL_PX),
        1,
        Transform::Normal,
        None,
    );
    CursorSprite {
        buffer,
        hotspot,
        phys_px: CURSOR_LOGICAL_PX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_standard_cursor_icons_to_detailed_shapes() {
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::Default), CursorShape::Default);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::Pointer), CursorShape::Pointer);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::Text), CursorShape::Text);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::Crosshair), CursorShape::Crosshair);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::EwResize), CursorShape::ResizeEW);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::NsResize), CursorShape::ResizeNS);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::NwseResize), CursorShape::ResizeNWSE);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::NeswResize), CursorShape::ResizeNESW);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::NotAllowed), CursorShape::NotAllowed);
        assert_eq!(CursorShape::from_cursor_icon(CursorIcon::Wait), CursorShape::Wait);
    }

    #[test]
    fn rasterizes_all_cursor_svgs_at_1x_and_2x_scales() {
        let all = [
            CursorShape::Default,
            CursorShape::Pointer,
            CursorShape::Text,
            CursorShape::Crosshair,
            CursorShape::Move,
            CursorShape::Grab,
            CursorShape::Grabbing,
            CursorShape::ResizeEW,
            CursorShape::ResizeNS,
            CursorShape::ResizeNWSE,
            CursorShape::ResizeNESW,
            CursorShape::NotAllowed,
            CursorShape::Wait,
        ];
        for shape in all {
            for scale in [1, 2] {
                let px = CURSOR_LOGICAL_PX * scale;
                let img = render_svg_bytes(shape.embedded_svg(), px, px, None)
                    .expect("SVG cursor must rasterize cleanly");
                assert_eq!(img.width, px);
                assert_eq!(img.height, px);
                assert!(
                    img.data.as_chunks::<4>().0.iter().any(|p| p[3] > 200),
                    "cursor {:?} at {}x must have opaque pixels",
                    shape,
                    scale
                );
            }
            let (hx, hy) = shape.hotspot();
            assert!((0.0..CURSOR_LOGICAL_PX as f64).contains(&hx));
            assert!((0.0..CURSOR_LOGICAL_PX as f64).contains(&hy));
        }
    }

    #[test]
    fn physical_cursor_origin_aligns_hotspot_across_output_scales() {
        let hotspot = CursorShape::Default.hotspot();
        let loc = Point::from((640.0, 360.0));
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let origin = physical_cursor_origin(loc, hotspot, scale);
            let phys_tip_x = origin.x + hotspot.0 * scale;
            let phys_tip_y = origin.y + hotspot.1 * scale;
            assert!((phys_tip_x - loc.x * scale).abs() < 1e-6);
            assert!((phys_tip_y - loc.y * scale).abs() < 1e-6);
        }
    }

    #[test]
    fn cursor_physical_px_matches_fractional_and_integer_scales() {
        assert_eq!(cursor_physical_px(1.0), 24);
        assert_eq!(cursor_physical_px(1.25), 30);
        assert_eq!(cursor_physical_px(1.5), 36);
        assert_eq!(cursor_physical_px(1.75), 42);
        assert_eq!(cursor_physical_px(2.0), 48);

        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5] {
            let expected = cursor_physical_px(scale);
            for ix in [0.0, 12.0, 317.0, 1024.0] {
                let phys_w = ((24.0 * scale + ix).round() - ix) as i32;
                assert_eq!(phys_w, expected);
            }
        }
    }
}
