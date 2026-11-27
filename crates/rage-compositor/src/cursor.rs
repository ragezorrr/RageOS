//! Detailed pure-Rust HiDPI (2x) vector cursor theme for RageOS.
//!
//! Rasterizes sculpted SVG cursor sprites at 64x64 physical pixels (`scale = 2`, 32x32 logical)
//! with crisp subpixel anti-aliasing, layered soft drop shadows, dual-contrast white/dark edges,
//! subtle specular bevels, and exact logical hotspots.

use std::collections::HashMap;

use rage_theme::Color;
use rage_ui::{render_svg_bytes, Canvas};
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
    utils::{Logical, Point, Transform},
};

const CURSOR_LOGICAL_PX: i32 = 32;
const CURSOR_SCALE: i32 = 2;
const CURSOR_PHYS_PX: i32 = CURSOR_LOGICAL_PX * CURSOR_SCALE;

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

    /// Logical hotspot offset `(x, y)` in the 32x32 logical coordinate space.
    pub fn hotspot(self) -> (f64, f64) {
        match self {
            Self::Default | Self::Wait => (5.0, 3.0),
            Self::Pointer => (11.5, 4.0),
            Self::Text => (16.0, 16.0),
            Self::Crosshair => (16.0, 16.0),
            Self::Move => (16.0, 16.0),
            Self::Grab => (15.5, 13.5),
            Self::Grabbing => (15.5, 14.5),
            Self::ResizeEW | Self::ResizeNS | Self::ResizeNWSE | Self::ResizeNESW => (16.0, 16.0),
            Self::NotAllowed => (16.0, 16.0),
        }
    }

    fn svg_source(self) -> &'static str {
        match self {
            Self::Default => SVG_DEFAULT,
            Self::Pointer => SVG_POINTER,
            Self::Text => SVG_TEXT,
            Self::Crosshair => SVG_CROSSHAIR,
            Self::Move => SVG_MOVE,
            Self::Grab => SVG_GRAB,
            Self::Grabbing => SVG_GRABBING,
            Self::ResizeEW => SVG_RESIZE_EW,
            Self::ResizeNS => SVG_RESIZE_NS,
            Self::ResizeNWSE => SVG_RESIZE_NWSE,
            Self::ResizeNESW => SVG_RESIZE_NESW,
            Self::NotAllowed => SVG_NOT_ALLOWED,
            Self::Wait => SVG_WAIT,
        }
    }
}

/// Cached 2x HiDPI rasterized cursor sprite with logical hotspot.
pub struct CursorSprite {
    pub buffer: MemoryRenderBuffer,
    pub hotspot: (f64, f64),
}

/// Lazy-cached pure-Rust cursor theme manager owned by `ShellState`.
pub struct CursorTheme {
    sprites: HashMap<CursorShape, CursorSprite>,
}

impl CursorTheme {
    pub fn new() -> Self {
        let mut theme = Self {
            sprites: HashMap::with_capacity(13),
        };
        theme.ensure_loaded(CursorShape::Default);
        theme
    }

    fn ensure_loaded(&mut self, shape: CursorShape) {
        self.sprites
            .entry(shape)
            .or_insert_with(|| rasterize_cursor_sprite(shape));
    }

    pub fn sprite(&mut self, shape: CursorShape) -> &CursorSprite {
        self.ensure_loaded(shape);
        &self.sprites[&shape]
    }

    /// Creates a positioned Smithay render element offset by the sprite's exact logical hotspot.
    pub fn render_element(
        &mut self,
        renderer: &mut GlesRenderer,
        shape: CursorShape,
        loc: Point<f64, Logical>,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        let sprite = self.sprite(shape);
        let draw_pos = Point::from((loc.x - sprite.hotspot.0, loc.y - sprite.hotspot.1));
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            draw_pos,
            &sprite.buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        )
        .ok()
    }
}

impl Default for CursorTheme {
    fn default() -> Self {
        Self::new()
    }
}

/// Rasterizes a single detailed cursor shape into a 2x HiDPI `MemoryRenderBuffer`.
pub fn rasterize_cursor_sprite(shape: CursorShape) -> CursorSprite {
    let hotspot = shape.hotspot();
    if let Some(img) = render_svg_bytes(
        shape.svg_source().as_bytes(),
        CURSOR_PHYS_PX,
        CURSOR_PHYS_PX,
        None,
    ) {
        let buffer = MemoryRenderBuffer::from_slice(
            &img.data,
            Fourcc::Argb8888,
            (img.width, img.height),
            CURSOR_SCALE,
            Transform::Normal,
            None,
        );
        return CursorSprite { buffer, hotspot };
    }

    // Minimal procedural fallback (only used if SVG parsing ever fails)
    let mut pixels = vec![0u8; (CURSOR_LOGICAL_PX * CURSOR_LOGICAL_PX * 4) as usize];
    let mut canvas = Canvas::new(CURSOR_LOGICAL_PX, CURSOR_LOGICAL_PX, &mut pixels);
    canvas.fill_triangle((5.0, 3.0), (5.0, 23.0), (19.0, 16.5), Color::from_rgb_hex(0xFFFFFF));
    canvas.fill_triangle((6.6, 5.6), (6.6, 20.0), (16.4, 15.6), Color::from_rgb_hex(0x14171F));
    let buffer = MemoryRenderBuffer::from_slice(
        &pixels,
        Fourcc::Argb8888,
        (CURSOR_LOGICAL_PX, CURSOR_LOGICAL_PX),
        1,
        Transform::Normal,
        None,
    );
    CursorSprite { buffer, hotspot }
}

// ---------------------------------------------------------------------------
// Sculpted RageOS Vector Cursor Art (32x32 logical viewBox, rendered at 2x)
// ---------------------------------------------------------------------------

const SVG_DEFAULT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="body" x1="5" y1="3" x2="20" y2="27" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#313644"/>
      <stop offset="48%" stop-color="#171A22"/>
      <stop offset="100%" stop-color="#0B0D12"/>
    </linearGradient>
    <linearGradient id="edge" x1="5" y1="4" x2="17" y2="18" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FFFFFF" stop-opacity="0.34"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.04"/>
    </linearGradient>
  </defs>
  <!-- Layered diffused drop shadow -->
  <path d="M5.6 4.7 L5.6 23.1 L10.3 18.7 L13.5 26.2 C13.9 27.1 14.9 27.5 15.8 27.1 L17.3 26.4 C18.2 26.0 18.6 25.0 18.2 24.1 L15.1 16.8 L21.4 16.4 Z"
        fill="#000000" opacity="0.13" stroke="#000000" stroke-width="3.6" stroke-linejoin="round" stroke-opacity="0.10"/>
  <path d="M5.3 4.1 L5.3 22.5 L10.0 18.1 L13.2 25.6 C13.6 26.5 14.6 26.9 15.5 26.5 L17.0 25.8 C17.9 25.4 18.3 24.4 17.9 23.5 L14.8 16.2 L21.1 15.8 Z"
        fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.2" stroke-linejoin="round" stroke-opacity="0.16"/>
  <!-- Outer dark contrast hairline (keeps white halo crisp on pure white windows) -->
  <path d="M5.0 3.0 L5.0 21.4 L9.7 17.0 L12.9 24.5 C13.3 25.4 14.3 25.8 15.2 25.4 L16.7 24.7 C17.6 24.3 18.0 23.3 17.6 22.4 L14.5 15.1 L20.8 14.7 Z"
        fill="none" stroke="#0B0D12" stroke-width="3.3" stroke-linejoin="round" stroke-opacity="0.26"/>
  <!-- Crisp white outer halo -->
  <path d="M5.0 3.0 L5.0 21.4 L9.7 17.0 L12.9 24.5 C13.3 25.4 14.3 25.8 15.2 25.4 L16.7 24.7 C17.6 24.3 18.0 23.3 17.6 22.4 L14.5 15.1 L20.8 14.7 Z"
        fill="#FFFFFF" stroke="#FFFFFF" stroke-width="2.3" stroke-linejoin="round"/>
  <!-- Obsidian sculpted core -->
  <path d="M5.0 3.0 L5.0 21.4 L9.7 17.0 L12.9 24.5 C13.3 25.4 14.3 25.8 15.2 25.4 L16.7 24.7 C17.6 24.3 18.0 23.3 17.6 22.4 L14.5 15.1 L20.8 14.7 Z"
        fill="url(#body)"/>
  <!-- Subtle inner specular bevel along leading edges -->
  <path d="M5.8 4.9 L5.8 19.6 L9.8 15.9 L13.5 24.2 C13.7 24.6 14.2 24.8 14.7 24.6 L16.2 23.9 C16.6 23.7 16.8 23.2 16.6 22.7 L13.3 14.6 L18.9 14.2 Z"
        fill="none" stroke="url(#edge)" stroke-width="0.9" stroke-linejoin="round"/>
  <!-- Precision center ridge highlight -->
  <path d="M6.3 5.2 L12.8 14.4" stroke="#FFFFFF" stroke-opacity="0.14" stroke-width="0.7" stroke-linecap="round"/>
</svg>"##;

const SVG_POINTER: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="hand" x1="10" y1="4" x2="23" y2="27" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FFFFFF"/>
      <stop offset="68%" stop-color="#F1F4F9"/>
      <stop offset="100%" stop-color="#DCE2EC"/>
    </linearGradient>
  </defs>
  <!-- Diffused shadow -->
  <path d="M12.2 5.4 C11.1 5.4 10.3 6.2 10.3 7.3 L10.3 16.6 L8.6 14.8 C7.7 13.9 6.2 13.9 5.4 14.8 C4.6 15.6 4.7 17.0 5.5 17.9 L10.6 23.8 C11.9 25.3 13.8 26.3 15.9 26.3 L18.4 26.3 C21.9 26.3 24.5 23.7 24.5 20.1 L24.5 14.2 C24.5 13.0 23.6 12.1 22.5 12.1 C22.1 12.1 21.7 12.2 21.4 12.5 C21.2 11.4 20.3 10.7 19.2 10.7 C18.6 10.7 18.1 10.9 17.7 11.3 C17.5 10.2 16.6 9.5 15.5 9.5 C14.9 9.5 14.4 9.7 14.0 10.1 L14.0 7.3 C14.0 6.2 13.2 5.4 12.2 5.4 Z"
        fill="#000000" opacity="0.18" stroke="#000000" stroke-width="2.6" stroke-linejoin="round" stroke-opacity="0.14"/>
  <!-- Outer soft white halo -->
  <path d="M11.6 4.0 C10.5 4.0 9.7 4.8 9.7 5.9 L9.7 15.2 L8.0 13.4 C7.1 12.5 5.6 12.5 4.8 13.4 C4.0 14.2 4.1 15.6 4.9 16.5 L10.0 22.4 C11.3 23.9 13.2 24.9 15.3 24.9 L17.8 24.9 C21.3 24.9 23.9 22.3 23.9 18.7 L23.9 12.8 C23.9 11.6 23.0 10.7 21.9 10.7 C21.5 10.7 21.1 10.8 20.8 11.1 C20.6 10.0 19.7 9.3 18.6 9.3 C18.0 9.3 17.5 9.5 17.1 9.9 C16.9 8.8 16.0 8.1 14.9 8.1 C14.3 8.1 13.8 8.3 13.4 8.7 L13.4 5.9 C13.4 4.8 12.6 4.0 11.6 4.0 Z"
        fill="none" stroke="#FFFFFF" stroke-width="3.0" stroke-linejoin="round" stroke-opacity="0.88"/>
  <!-- Sculpted hand body -->
  <path d="M11.6 4.0 C10.5 4.0 9.7 4.8 9.7 5.9 L9.7 15.2 L8.0 13.4 C7.1 12.5 5.6 12.5 4.8 13.4 C4.0 14.2 4.1 15.6 4.9 16.5 L10.0 22.4 C11.3 23.9 13.2 24.9 15.3 24.9 L17.8 24.9 C21.3 24.9 23.9 22.3 23.9 18.7 L23.9 12.8 C23.9 11.6 23.0 10.7 21.9 10.7 C21.5 10.7 21.1 10.8 20.8 11.1 C20.6 10.0 19.7 9.3 18.6 9.3 C18.0 9.3 17.5 9.5 17.1 9.9 C16.9 8.8 16.0 8.1 14.9 8.1 C14.3 8.1 13.8 8.3 13.4 8.7 L13.4 5.9 C13.4 4.8 12.6 4.0 11.6 4.0 Z"
        fill="url(#hand)" stroke="#151821" stroke-width="1.45" stroke-linejoin="round"/>
  <!-- Finger crease details -->
  <path d="M13.6 12.8 L13.6 16.6 M17.0 12.4 L17.0 16.8 M20.4 13.2 L20.4 17.2"
        stroke="#151821" stroke-width="1.05" stroke-linecap="round" stroke-opacity="0.55"/>
  <!-- Wrist accent line -->
  <path d="M12.5 22.4 L19.8 22.4" stroke="#9AA5B8" stroke-width="0.9" stroke-linecap="round" stroke-opacity="0.55"/>
</svg>"##;

const SVG_TEXT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <!-- Soft shadow -->
  <path d="M12.2 6.8 C14.4 6.8 16.5 7.5 16.5 8.8 L16.5 24.8 C16.5 26.1 14.4 26.8 12.2 26.8 M20.8 6.8 C18.6 6.8 16.5 7.5 16.5 8.8 L16.5 24.8 C16.5 26.1 18.6 26.8 20.8 26.8 M13.8 16.8 L19.2 16.8"
        fill="none" stroke="#000000" stroke-width="4.2" stroke-linecap="round" stroke-linejoin="round" stroke-opacity="0.18"/>
  <!-- Outer dark hairline -->
  <path d="M11.6 6.0 C13.9 6.0 16.0 6.8 16.0 8.2 L16.0 23.8 C16.0 25.2 13.9 26.0 11.6 26.0 M20.4 6.0 C18.1 6.0 16.0 6.8 16.0 8.2 L16.0 23.8 C16.0 25.2 18.1 26.0 20.4 26.0 M13.5 16.0 L18.5 16.0"
        fill="none" stroke="#0B0D12" stroke-width="4.6" stroke-linecap="round" stroke-linejoin="round" stroke-opacity="0.24"/>
  <!-- White halo -->
  <path d="M11.6 6.0 C13.9 6.0 16.0 6.8 16.0 8.2 L16.0 23.8 C16.0 25.2 13.9 26.0 11.6 26.0 M20.4 6.0 C18.1 6.0 16.0 6.8 16.0 8.2 L16.0 23.8 C16.0 25.2 18.1 26.0 20.4 26.0 M13.5 16.0 L18.5 16.0"
        fill="none" stroke="#FFFFFF" stroke-width="3.6" stroke-linecap="round" stroke-linejoin="round"/>
  <!-- Dark obsidian core -->
  <path d="M11.6 6.0 C13.9 6.0 16.0 6.8 16.0 8.2 L16.0 23.8 C16.0 25.2 13.9 26.0 11.6 26.0 M20.4 6.0 C18.1 6.0 16.0 6.8 16.0 8.2 L16.0 23.8 C16.0 25.2 18.1 26.0 20.4 26.0 M13.5 16.0 L18.5 16.0"
        fill="none" stroke="#151821" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;

const SVG_CROSSHAIR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <!-- Drop shadow -->
  <g stroke="#000000" stroke-opacity="0.24" stroke-linecap="round">
    <line x1="16.5" y1="4.8" x2="16.5" y2="12.6" stroke-width="3.8"/>
    <line x1="16.5" y1="20.4" x2="16.5" y2="28.2" stroke-width="3.8"/>
    <line x1="4.8" y1="16.5" x2="12.6" y2="16.5" stroke-width="3.8"/>
    <line x1="20.4" y1="16.5" x2="28.2" y2="16.5" stroke-width="3.8"/>
  </g>
  <!-- Crisp white halo -->
  <g stroke="#FFFFFF" stroke-linecap="round">
    <line x1="16.0" y1="4.2" x2="16.0" y2="12.0" stroke-width="3.2"/>
    <line x1="16.0" y1="20.0" x2="16.0" y2="27.8" stroke-width="3.2"/>
    <line x1="4.2" y1="16.0" x2="12.0" y2="16.0" stroke-width="3.2"/>
    <line x1="20.0" y1="16.0" x2="27.8" y2="16.0" stroke-width="3.2"/>
  </g>
  <!-- Dark precision arms -->
  <g stroke="#14171F" stroke-linecap="round">
    <line x1="16.0" y1="4.2" x2="16.0" y2="12.0" stroke-width="1.5"/>
    <line x1="16.0" y1="20.0" x2="16.0" y2="27.8" stroke-width="1.5"/>
    <line x1="4.2" y1="16.0" x2="12.0" y2="16.0" stroke-width="1.5"/>
    <line x1="20.0" y1="16.0" x2="27.8" y2="16.0" stroke-width="1.5"/>
  </g>
  <!-- Precision center reticle ring & accent dot -->
  <circle cx="16.0" cy="16.0" r="2.1" fill="#FFFFFF" opacity="0.92"/>
  <circle cx="16.0" cy="16.0" r="1.2" fill="#3385FF"/>
</svg>"##;

const SVG_MOVE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="mv" x1="6" y1="6" x2="26" y2="26" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#2D3240"/>
      <stop offset="100%" stop-color="#0E1016"/>
    </linearGradient>
  </defs>
  <path d="M16.5 4.8 L20.4 9.2 L17.9 9.2 L17.9 15.1 L23.8 15.1 L23.8 12.6 L28.2 16.5 L23.8 20.4 L23.8 17.9 L17.9 17.9 L17.9 23.8 L20.4 23.8 L16.5 28.2 L12.6 23.8 L15.1 23.8 L15.1 17.9 L9.2 17.9 L9.2 20.4 L4.8 16.5 L9.2 12.6 L9.2 15.1 L15.1 15.1 L15.1 9.2 L12.6 9.2 Z"
        fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.16"/>
  <path d="M16.0 4.0 L19.9 8.4 L17.4 8.4 L17.4 14.6 L23.6 14.6 L23.6 12.1 L28.0 16.0 L23.6 19.9 L23.6 17.4 L17.4 17.4 L17.4 23.6 L19.9 23.6 L16.0 28.0 L12.1 23.6 L14.6 23.6 L14.6 17.4 L8.4 17.4 L8.4 19.9 L4.0 16.0 L8.4 12.1 L8.4 14.6 L14.6 14.6 L14.6 8.4 L12.1 8.4 Z"
        fill="none" stroke="#0B0D12" stroke-width="3.2" stroke-linejoin="round" stroke-opacity="0.24"/>
  <path d="M16.0 4.0 L19.9 8.4 L17.4 8.4 L17.4 14.6 L23.6 14.6 L23.6 12.1 L28.0 16.0 L23.6 19.9 L23.6 17.4 L17.4 17.4 L17.4 23.6 L19.9 23.6 L16.0 28.0 L12.1 23.6 L14.6 23.6 L14.6 17.4 L8.4 17.4 L8.4 19.9 L4.0 16.0 L8.4 12.1 L8.4 14.6 L14.6 14.6 L14.6 8.4 L12.1 8.4 Z"
        fill="url(#mv)" stroke="#FFFFFF" stroke-width="2.0" stroke-linejoin="round"/>
  <circle cx="16.0" cy="16.0" r="1.4" fill="#FFFFFF" opacity="0.72"/>
</svg>"##;

const SVG_GRAB: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="gh" x1="8" y1="6" x2="24" y2="26" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FFFFFF"/>
      <stop offset="100%" stop-color="#DCE2EC"/>
    </linearGradient>
  </defs>
  <path d="M14.2 6.8 C13.2 6.8 12.5 7.5 12.5 8.5 L12.5 14.2 L12.5 9.2 C12.5 8.2 11.8 7.5 10.8 7.5 C9.9 7.5 9.2 8.2 9.2 9.2 L9.2 17.4 L7.7 15.8 C7.0 15.0 5.8 15.1 5.2 15.9 C4.6 16.6 4.7 17.7 5.4 18.5 L10.2 24.0 C11.4 25.4 13.2 26.2 15.1 26.2 L18.2 26.2 C21.8 26.2 24.4 23.5 24.4 19.9 L24.4 11.4 C24.4 10.4 23.7 9.7 22.7 9.7 C21.8 9.7 21.1 10.4 21.1 11.4 L21.1 13.8 L21.1 8.7 C21.1 7.7 20.4 7.0 19.4 7.0 C18.5 7.0 17.8 7.7 17.8 8.7 L17.8 13.6 L17.8 8.2 C17.8 7.2 17.0 6.5 16.0 6.5 C15.0 6.5 14.2 7.2 14.2 8.2 Z"
        fill="#000000" opacity="0.18" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.14"/>
  <path d="M13.6 5.6 C12.7 5.6 12.0 6.3 12.0 7.3 L12.0 13.2 L12.0 8.2 C12.0 7.2 11.3 6.5 10.3 6.5 C9.4 6.5 8.7 7.2 8.7 8.2 L8.7 16.4 L7.2 14.8 C6.5 14.0 5.3 14.1 4.7 14.9 C4.1 15.6 4.2 16.7 4.9 17.5 L9.7 23.0 C10.9 24.4 12.7 25.2 14.6 25.2 L17.7 25.2 C21.3 25.2 23.9 22.5 23.9 18.9 L23.9 10.4 C23.9 9.4 23.2 8.7 22.2 8.7 C21.3 8.7 20.6 9.4 20.6 10.4 L20.6 12.8 L20.6 7.7 C20.6 6.7 19.9 6.0 18.9 6.0 C18.0 6.0 17.3 6.7 17.3 7.7 L17.3 12.6 L17.3 7.2 C17.3 6.2 16.5 5.5 15.5 5.5 C14.5 5.5 13.6 6.2 13.6 7.2 Z"
        fill="none" stroke="#FFFFFF" stroke-width="2.8" stroke-linejoin="round" stroke-opacity="0.88"/>
  <path d="M13.6 5.6 C12.7 5.6 12.0 6.3 12.0 7.3 L12.0 13.2 L12.0 8.2 C12.0 7.2 11.3 6.5 10.3 6.5 C9.4 6.5 8.7 7.2 8.7 8.2 L8.7 16.4 L7.2 14.8 C6.5 14.0 5.3 14.1 4.7 14.9 C4.1 15.6 4.2 16.7 4.9 17.5 L9.7 23.0 C10.9 24.4 12.7 25.2 14.6 25.2 L17.7 25.2 C21.3 25.2 23.9 22.5 23.9 18.9 L23.9 10.4 C23.9 9.4 23.2 8.7 22.2 8.7 C21.3 8.7 20.6 9.4 20.6 10.4 L20.6 12.8 L20.6 7.7 C20.6 6.7 19.9 6.0 18.9 6.0 C18.0 6.0 17.3 6.7 17.3 7.7 L17.3 12.6 L17.3 7.2 C17.3 6.2 16.5 5.5 15.5 5.5 C14.5 5.5 13.6 6.2 13.6 7.2 Z"
        fill="url(#gh)" stroke="#151821" stroke-width="1.4" stroke-linejoin="round"/>
  <path d="M12.0 11.4 L12.0 15.2 M15.6 10.8 L15.6 15.2 M19.2 11.2 L19.2 15.4"
        stroke="#151821" stroke-width="1.0" stroke-linecap="round" stroke-opacity="0.5"/>
</svg>"##;

const SVG_GRABBING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="gb" x1="8" y1="9" x2="24" y2="25" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#FFFFFF"/>
      <stop offset="100%" stop-color="#D7DEE8"/>
    </linearGradient>
  </defs>
  <path d="M9.6 11.4 C8.4 11.4 7.5 12.3 7.5 13.5 L7.5 17.8 C7.5 21.8 10.6 25.1 14.8 25.1 L18.0 25.1 C21.6 25.1 24.4 22.4 24.4 18.7 L24.4 14.4 C24.4 13.2 23.5 12.3 22.3 12.3 C21.8 12.3 21.3 12.5 20.9 12.8 C20.7 11.7 19.8 11.0 18.7 11.0 C18.0 11.0 17.4 11.3 17.0 11.7 C16.7 10.7 15.8 10.0 14.7 10.0 C13.8 10.0 13.1 10.5 12.7 11.2 C12.3 10.7 11.6 10.4 10.9 10.4 C10.4 10.4 9.9 10.9 9.6 11.4 Z"
        fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.14"/>
  <path d="M9.1 10.4 C7.9 10.4 7.0 11.3 7.0 12.5 L7.0 16.8 C7.0 20.8 10.1 24.1 14.3 24.1 L17.5 24.1 C21.1 24.1 23.9 21.4 23.9 17.7 L23.9 13.4 C23.9 12.2 23.0 11.3 21.8 11.3 C21.3 11.3 20.8 11.5 20.4 11.8 C20.2 10.7 19.3 10.0 18.2 10.0 C17.5 10.0 16.9 10.3 16.5 10.7 C16.2 9.7 15.3 9.0 14.2 9.0 C13.3 9.0 12.6 9.5 12.2 10.2 C11.8 9.7 11.1 9.4 10.4 9.4 C9.9 9.4 9.4 9.9 9.1 10.4 Z"
        fill="none" stroke="#FFFFFF" stroke-width="2.8" stroke-linejoin="round" stroke-opacity="0.88"/>
  <path d="M9.1 10.4 C7.9 10.4 7.0 11.3 7.0 12.5 L7.0 16.8 C7.0 20.8 10.1 24.1 14.3 24.1 L17.5 24.1 C21.1 24.1 23.9 21.4 23.9 17.7 L23.9 13.4 C23.9 12.2 23.0 11.3 21.8 11.3 C21.3 11.3 20.8 11.5 20.4 11.8 C20.2 10.7 19.3 10.0 18.2 10.0 C17.5 10.0 16.9 10.3 16.5 10.7 C16.2 9.7 15.3 9.0 14.2 9.0 C13.3 9.0 12.6 9.5 12.2 10.2 C11.8 9.7 11.1 9.4 10.4 9.4 C9.9 9.4 9.4 9.9 9.1 10.4 Z"
        fill="url(#gb)" stroke="#151821" stroke-width="1.45" stroke-linejoin="round"/>
  <path d="M11.6 12.2 L11.6 16.2 M15.3 11.8 L15.3 16.4 M19.0 12.4 L19.0 16.6"
        stroke="#151821" stroke-width="1.05" stroke-linecap="round" stroke-opacity="0.55"/>
</svg>"##;

const SVG_RESIZE_EW: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="rew" x1="4" y1="12" x2="28" y2="20" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#2D3240"/>
      <stop offset="100%" stop-color="#0D0F14"/>
    </linearGradient>
  </defs>
  <path d="M4.6 16.8 L11.2 11.4 L11.2 14.9 L21.8 14.9 L21.8 11.4 L28.4 16.8 L21.8 22.2 L21.8 18.7 L11.2 18.7 L11.2 22.2 Z"
        fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.14"/>
  <path d="M4.0 16.0 L10.6 10.6 L10.6 14.1 L21.4 14.1 L21.4 10.6 L28.0 16.0 L21.4 21.4 L21.4 17.9 L10.6 17.9 L10.6 21.4 Z"
        fill="none" stroke="#0B0D12" stroke-width="3.2" stroke-linejoin="round" stroke-opacity="0.24"/>
  <path d="M4.0 16.0 L10.6 10.6 L10.6 14.1 L21.4 14.1 L21.4 10.6 L28.0 16.0 L21.4 21.4 L21.4 17.9 L10.6 17.9 L10.6 21.4 Z"
        fill="url(#rew)" stroke="#FFFFFF" stroke-width="2.1" stroke-linejoin="round"/>
</svg>"##;

const SVG_RESIZE_NS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="rns" x1="12" y1="4" x2="20" y2="28" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#2D3240"/>
      <stop offset="100%" stop-color="#0D0F14"/>
    </linearGradient>
  </defs>
  <path d="M16.6 4.8 L22.0 11.4 L18.5 11.4 L18.5 22.2 L22.0 22.2 L16.6 28.8 L11.2 22.2 L14.7 22.2 L14.7 11.4 L11.2 11.4 Z"
        fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.14"/>
  <path d="M16.0 4.0 L21.4 10.6 L17.9 10.6 L17.9 21.4 L21.4 21.4 L16.0 28.0 L10.6 21.4 L14.1 21.4 L14.1 10.6 L10.6 10.6 Z"
        fill="none" stroke="#0B0D12" stroke-width="3.2" stroke-linejoin="round" stroke-opacity="0.24"/>
  <path d="M16.0 4.0 L21.4 10.6 L17.9 10.6 L17.9 21.4 L21.4 21.4 L16.0 28.0 L10.6 21.4 L14.1 21.4 L14.1 10.6 L10.6 10.6 Z"
        fill="url(#rns)" stroke="#FFFFFF" stroke-width="2.1" stroke-linejoin="round"/>
</svg>"##;

const SVG_RESIZE_NWSE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="rnw" x1="6" y1="6" x2="26" y2="26" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#2D3240"/>
      <stop offset="100%" stop-color="#0D0F14"/>
    </linearGradient>
  </defs>
  <g transform="rotate(45 16 16)">
    <path d="M4.6 16.8 L11.2 11.4 L11.2 14.9 L21.8 14.9 L21.8 11.4 L28.4 16.8 L21.8 22.2 L21.8 18.7 L11.2 18.7 L11.2 22.2 Z"
          fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.14"/>
    <path d="M4.0 16.0 L10.6 10.6 L10.6 14.1 L21.4 14.1 L21.4 10.6 L28.0 16.0 L21.4 21.4 L21.4 17.9 L10.6 17.9 L10.6 21.4 Z"
          fill="none" stroke="#0B0D12" stroke-width="3.2" stroke-linejoin="round" stroke-opacity="0.24"/>
    <path d="M4.0 16.0 L10.6 10.6 L10.6 14.1 L21.4 14.1 L21.4 10.6 L28.0 16.0 L21.4 21.4 L21.4 17.9 L10.6 17.9 L10.6 21.4 Z"
          fill="url(#rnw)" stroke="#FFFFFF" stroke-width="2.1" stroke-linejoin="round"/>
  </g>
</svg>"##;

const SVG_RESIZE_NESW: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="rne" x1="26" y1="6" x2="6" y2="26" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#2D3240"/>
      <stop offset="100%" stop-color="#0D0F14"/>
    </linearGradient>
  </defs>
  <g transform="rotate(-45 16 16)">
    <path d="M4.6 16.8 L11.2 11.4 L11.2 14.9 L21.8 14.9 L21.8 11.4 L28.4 16.8 L21.8 22.2 L21.8 18.7 L11.2 18.7 L11.2 22.2 Z"
          fill="#000000" opacity="0.20" stroke="#000000" stroke-width="2.4" stroke-linejoin="round" stroke-opacity="0.14"/>
    <path d="M4.0 16.0 L10.6 10.6 L10.6 14.1 L21.4 14.1 L21.4 10.6 L28.0 16.0 L21.4 21.4 L21.4 17.9 L10.6 17.9 L10.6 21.4 Z"
          fill="none" stroke="#0B0D12" stroke-width="3.2" stroke-linejoin="round" stroke-opacity="0.24"/>
    <path d="M4.0 16.0 L10.6 10.6 L10.6 14.1 L21.4 14.1 L21.4 10.6 L28.0 16.0 L21.4 21.4 L21.4 17.9 L10.6 17.9 L10.6 21.4 Z"
          fill="url(#rne)" stroke="#FFFFFF" stroke-width="2.1" stroke-linejoin="round"/>
  </g>
</svg>"##;

const SVG_NOT_ALLOWED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <circle cx="16.5" cy="16.9" r="9.2" fill="#000000" opacity="0.20"/>
  <circle cx="16.0" cy="16.0" r="9.2" fill="#FFFFFF" stroke="#0B0D12" stroke-width="1.0" stroke-opacity="0.22"/>
  <circle cx="16.0" cy="16.0" r="7.4" fill="none" stroke="#E5484D" stroke-width="2.5"/>
  <line x1="10.8" y1="10.8" x2="21.2" y2="21.2" stroke="#E5484D" stroke-width="2.5" stroke-linecap="round"/>
</svg>"##;

const SVG_WAIT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <linearGradient id="wbody" x1="5" y1="3" x2="18" y2="22" gradientUnits="userSpaceOnUse">
      <stop offset="0%" stop-color="#313644"/>
      <stop offset="100%" stop-color="#0B0D12"/>
    </linearGradient>
  </defs>
  <!-- Shadow -->
  <path d="M5.5 4.3 L5.5 20.5 L9.8 16.6 L12.6 23.0 L15.6 21.6 L12.8 15.2 L18.5 14.8 Z"
        fill="#000000" opacity="0.18" stroke="#000000" stroke-width="2.2" stroke-linejoin="round" stroke-opacity="0.14"/>
  <!-- Arrow -->
  <path d="M5.0 3.0 L5.0 19.2 L9.3 15.3 L12.1 21.7 L15.1 20.3 L12.3 13.9 L18.0 13.5 Z"
        fill="url(#wbody)" stroke="#FFFFFF" stroke-width="2.1" stroke-linejoin="round"/>
  <!-- Accent progress ring badge -->
  <circle cx="22.4" cy="23.2" r="5.6" fill="#000000" opacity="0.18"/>
  <circle cx="22.0" cy="22.4" r="5.4" fill="#FFFFFF" stroke="#0B0D12" stroke-width="0.8" stroke-opacity="0.2"/>
  <circle cx="22.0" cy="22.4" r="3.6" fill="none" stroke="#D5DCE8" stroke-width="1.6"/>
  <path d="M22.0 18.8 A3.6 3.6 0 0 1 25.6 22.4" fill="none" stroke="#3385FF" stroke-width="1.9" stroke-linecap="round"/>
</svg>"##;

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
    fn rasterizes_all_cursor_svgs_at_hidpi_2x() {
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
            let img = render_svg_bytes(
                shape.svg_source().as_bytes(),
                CURSOR_PHYS_PX,
                CURSOR_PHYS_PX,
                None,
            )
            .expect("SVG cursor must rasterize cleanly");
            assert_eq!(img.width, CURSOR_PHYS_PX);
            assert_eq!(img.height, CURSOR_PHYS_PX);
            assert!(
                img.data.chunks_exact(4).any(|px| px[3] > 200),
                "cursor {:?} must have opaque pixels",
                shape
            );
            let (hx, hy) = shape.hotspot();
            assert!((0.0..CURSOR_LOGICAL_PX as f64).contains(&hx));
            assert!((0.0..CURSOR_LOGICAL_PX as f64).contains(&hy));
        }
    }
}
