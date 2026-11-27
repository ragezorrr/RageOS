//! 2D ARGB8888 software/SHM renderer with anti-aliased SDF rounded shapes and fontdue text.

use std::{collections::HashMap, fs, path::Path};

use fontdue::{Font, FontSettings};
use rage_theme::Color;

use crate::media::PremulImage;

/// Rasterized glyph cache entry.
#[derive(Debug, Clone)]
struct CachedGlyph {
    metrics: fontdue::Metrics,
    bitmap: Vec<u8>,
}

/// Loads system UI fonts (`Inter`, `Inter Display`, fallback `NotoSans` / `DejaVuSans`) and monospace fonts.
pub struct FontCache {
    font: Option<Font>,
    display_font: Option<Font>,
    bold_font: Option<Font>,
    mono_font: Option<Font>,
    glyphs: HashMap<(char, u32, u8), CachedGlyph>,
    tabular_digit_advance: HashMap<(u32, u8), f32>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self::new()
    }
}

fn load_first_font(candidates: &[&str]) -> Option<Font> {
    for path in candidates {
        if Path::new(path).exists() {
            if let Ok(bytes) = fs::read(path) {
                if let Ok(parsed) = Font::from_bytes(bytes, FontSettings::default()) {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

fn fc_match_font(pattern: &str) -> Option<Font> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Font::from_bytes(bytes, FontSettings::default()).ok()
}

impl FontCache {
    pub fn new() -> Self {
        let font = load_first_font(&[
            "/usr/share/fonts/inter/Inter-Regular.otf",
            "/usr/share/fonts/inter/Inter-Regular.ttf",
            "/usr/share/fonts/inter/InterVariable.ttf",
            "/usr/share/fonts/TTF/Inter-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ])
        .or_else(|| fc_match_font("sans-serif"));
        let display_font = load_first_font(&[
            "/usr/share/fonts/inter/InterDisplay-SemiBold.otf",
            "/usr/share/fonts/inter/InterDisplay-Regular.otf",
            "/usr/share/fonts/inter/Inter-SemiBold.otf",
            "/usr/share/fonts/inter/InterVariable.ttf",
            "/usr/share/fonts/noto/NotoSans-SemiBold.ttf",
            "/usr/share/fonts/noto/NotoSans-Medium.ttf",
        ])
        .or_else(|| fc_match_font("sans-serif:weight=medium"));
        let bold_font = load_first_font(&[
            "/usr/share/fonts/inter/Inter-SemiBold.otf",
            "/usr/share/fonts/inter/Inter-SemiBold.ttf",
            "/usr/share/fonts/inter/Inter-Medium.otf",
            "/usr/share/fonts/noto/NotoSans-Medium.ttf",
            "/usr/share/fonts/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
        ])
        .or_else(|| fc_match_font("sans-serif:weight=bold"));
        let mono_font = load_first_font(&[
            "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
        ])
        .or_else(|| fc_match_font("monospace"));
        Self {
            font,
            display_font,
            bold_font,
            mono_font,
            glyphs: HashMap::new(),
            tabular_digit_advance: HashMap::new(),
        }
    }

    pub fn from_font_bytes(bytes: &[u8]) -> Option<Self> {
        let parsed = Font::from_bytes(bytes, FontSettings::default()).ok()?;
        Some(Self {
            font: Some(parsed),
            display_font: None,
            bold_font: None,
            mono_font: None,
            glyphs: HashMap::new(),
            tabular_digit_advance: HashMap::new(),
        })
    }

    fn pick_font(&self, px_size: f32, weight_kind: u8) -> Option<&Font> {
        match weight_kind {
            2 => self.mono_font.as_ref().or(self.font.as_ref()),
            1 => {
                if px_size >= 20.0 {
                    self.display_font
                        .as_ref()
                        .or(self.bold_font.as_ref())
                        .or(self.font.as_ref())
                } else {
                    self.bold_font.as_ref().or(self.font.as_ref())
                }
            }
            _ => {
                if px_size >= 20.0 {
                    self.display_font.as_ref().or(self.font.as_ref())
                } else {
                    self.font.as_ref()
                }
            }
        }
    }

    fn rasterize(&mut self, ch: char, px_size: f32, weight_kind: u8) -> Option<&CachedGlyph> {
        if !px_size.is_finite() || px_size <= 0.0 {
            return None;
        }
        let px_size = px_size.clamp(1.0, 256.0);
        let key_size = (px_size * 10.0).round() as u32;
        let key = (ch, key_size, weight_kind);
        if !self.glyphs.contains_key(&key) {
            let font = self.pick_font(px_size, weight_kind)?;
            let (metrics, bitmap) = font.rasterize(ch, px_size);
            self.glyphs.insert(key, CachedGlyph { metrics, bitmap });
        }
        self.glyphs.get(&key)
    }

    fn tabular_digit_width(&mut self, px_size: f32, weight_kind: u8) -> f32 {
        let key_size = (px_size * 10.0).round() as u32;
        let key = (key_size, weight_kind);
        if let Some(&w) = self.tabular_digit_advance.get(&key) {
            return w;
        }
        let max_w = match self.pick_font(px_size, weight_kind) {
            Some(font) => ('0'..='9')
                .map(|d| font.metrics(d, px_size).advance_width)
                .fold(0.0_f32, f32::max),
            None => px_size * 0.58,
        };
        self.tabular_digit_advance.insert(key, max_w);
        max_w
    }

    /// Horizontal advance width of a regular-weight string in pixels.
    pub fn measure_width(&mut self, text: &str, px_size: f32) -> f32 {
        self.measure_width_internal(text, px_size, 0, false)
    }

    /// Horizontal advance width of a medium/semibold string in pixels.
    pub fn measure_width_bold(&mut self, text: &str, px_size: f32) -> f32 {
        self.measure_width_internal(text, px_size, 1, false)
    }

    /// Horizontal advance width of a monospace string in pixels.
    pub fn measure_width_mono(&mut self, text: &str, px_size: f32) -> f32 {
        self.measure_width_internal(text, px_size, 2, false)
    }

    /// Horizontal advance width using fixed-width (`tnum`) digits.
    pub fn measure_width_tabular(&mut self, text: &str, px_size: f32, bold: bool) -> f32 {
        self.measure_width_internal(text, px_size, if bold { 1 } else { 0 }, true)
    }

    pub fn elide_text(&mut self, text: &str, max_width: f32, px_size: f32, bold: bool) -> String {
        let measure = |s: &str, f: &mut FontCache| {
            if bold {
                f.measure_width_bold(s, px_size)
            } else {
                f.measure_width(s, px_size)
            }
        };
        if measure(text, self) <= max_width {
            return text.to_string();
        }
        let mut out = String::new();
        for ch in text.chars() {
            let mut next = out.clone();
            next.push(ch);
            next.push('…');
            if measure(&next, self) > max_width {
                break;
            }
            out.push(ch);
        }
        out.push('…');
        out
    }

    fn measure_width_internal(
        &mut self,
        text: &str,
        px_size: f32,
        weight_kind: u8,
        tabular_digits: bool,
    ) -> f32 {
        let tnum_w = if tabular_digits {
            self.tabular_digit_width(px_size, weight_kind)
        } else {
            0.0
        };
        let Some(font) = self.pick_font(px_size, weight_kind) else {
            return text.chars().count() as f32 * (px_size * 0.55);
        };
        text.chars()
            .map(|c| {
                if tabular_digits && c.is_ascii_digit() {
                    tnum_w
                } else {
                    font.metrics(c, px_size).advance_width
                }
            })
            .sum()
    }
}

/// Mutable view into an ARGB8888 (`WL_SHM_FORMAT_ARGB8888` little-endian BGRA) pixel buffer.
pub struct Canvas<'a> {
    pub width: i32,
    pub height: i32,
    pub pixels: &'a mut [u8],
    clip: (i32, i32, i32, i32),
}

impl<'a> Canvas<'a> {
    pub fn new(width: i32, height: i32, pixels: &'a mut [u8]) -> Self {
        Self {
            width,
            height,
            pixels,
            clip: (0, 0, width.max(0), height.max(0)),
        }
    }

    /// Sets an intersection scissor rectangle `(x0, y0, x1, y1)` and returns the previous clip.
    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) -> (i32, i32, i32, i32) {
        let prev = self.clip;
        let x0 = (x.floor() as i32).max(prev.0);
        let y0 = (y.floor() as i32).max(prev.1);
        let x1 = ((x + w).ceil() as i32).min(prev.2).max(x0);
        let y1 = ((y + h).ceil() as i32).min(prev.3).max(y0);
        self.clip = (x0, y0, x1, y1);
        prev
    }

    pub fn restore_clip(&mut self, prev: (i32, i32, i32, i32)) {
        self.clip = prev;
    }

    pub fn clear(&mut self, color: Color) {
        let px = encode_argb8888(color);
        for chunk in self.pixels.chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, color: Color, coverage: f32) {
        if x < self.clip.0 || y < self.clip.1 || x >= self.clip.2 || y >= self.clip.3 {
            return;
        }
        let a = (color.a * coverage).clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = ((y * self.width + x) * 4) as usize;
        if idx + 4 > self.pixels.len() {
            return;
        }
        let inv = 1.0 - a;
        // Little-endian ARGB8888 stores [B, G, R, A] in memory.
        let dst_b = self.pixels[idx] as f32 / 255.0;
        let dst_g = self.pixels[idx + 1] as f32 / 255.0;
        let dst_r = self.pixels[idx + 2] as f32 / 255.0;
        let dst_a = self.pixels[idx + 3] as f32 / 255.0;

        let out_r = color.r * a + dst_r * inv;
        let out_g = color.g * a + dst_g * inv;
        let out_b = color.b * a + dst_b * inv;
        let out_a = a + dst_a * inv;

        self.pixels[idx] = to_u8(out_b);
        self.pixels[idx + 1] = to_u8(out_g);
        self.pixels[idx + 2] = to_u8(out_r);
        self.pixels[idx + 3] = to_u8(out_a);
    }

    /// Draws an anti-aliased circular rounded rectangle.
    pub fn fill_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        self.fill_rect_shaped(x, y, w, h, radius, false, color);
    }

    /// Draws an anti-aliased continuous cubic-superellipse (`x^3 + y^3 = 1`, 1.5x extent) rectangle.
    pub fn fill_continuous_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: Color,
    ) {
        self.fill_rect_shaped(x, y, w, h, radius, true, color);
    }

    fn fill_rect_shaped(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        continuous: bool,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 || color.a <= 0.001 {
            return;
        }
        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = x + half_w;
        let cy = y + half_h;
        let min_x = (x.floor() as i32 - 1).max(self.clip.0);
        let min_y = (y.floor() as i32 - 1).max(self.clip.1);
        let max_x = ((x + w).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((y + h).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let ext = (if continuous { radius * 1.5 } else { radius }).clamp(0.0, half_w.min(half_h));
        let inner_x0 = (x + 1.0).ceil() as i32;
        let inner_x1 = (x + w - 1.0).floor() as i32;
        let inner_y0 = (y + 1.0).ceil() as i32;
        let inner_y1 = (y + h - 1.0).floor() as i32;
        let safe_x0 = ((x + ext + 1.0).ceil() as i32).max(min_x);
        let safe_x1 = ((x + w - ext - 1.0).floor() as i32).min(max_x);
        let safe_y0 = (y + ext + 1.0).ceil() as i32;
        let safe_y1 = (y + h - ext - 1.0).floor() as i32;
        let opaque = color.a >= 0.999;
        let solid_px = encode_argb8888(color);

        for py in min_y..=max_y {
            let row_mid = py >= safe_y0 && py <= safe_y1;
            let row_inside_y = py >= inner_y0 && py <= inner_y1;
            let (fast_l, fast_r) = if row_mid {
                (inner_x0.max(min_x), inner_x1.min(max_x))
            } else if row_inside_y && safe_x0 <= safe_x1 {
                (safe_x0, safe_x1)
            } else {
                (1, 0)
            };

            if fast_l <= fast_r {
                for px in min_x..fast_l {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        half_w,
                        half_h,
                        radius,
                        continuous,
                    );
                    if d < 0.75 {
                        self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                    }
                }
                if opaque {
                    let row_start = ((py * self.width + fast_l) * 4) as usize;
                    let row_end = ((py * self.width + fast_r + 1) * 4) as usize;
                    if row_end <= self.pixels.len() {
                        for chunk in self.pixels[row_start..row_end].chunks_exact_mut(4) {
                            chunk.copy_from_slice(&solid_px);
                        }
                    }
                } else {
                    for px in fast_l..=fast_r {
                        self.blend_pixel(px, py, color, 1.0);
                    }
                }
                for px in (fast_r + 1)..=max_x {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        half_w,
                        half_h,
                        radius,
                        continuous,
                    );
                    if d < 0.75 {
                        self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                    }
                }
            } else {
                for px in min_x..=max_x {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        half_w,
                        half_h,
                        radius,
                        continuous,
                    );
                    if d < 0.75 {
                        self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                    }
                }
            }
        }
    }

    /// Draws an anti-aliased circular rounded border ring.
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        color: Color,
    ) {
        self.stroke_rect_shaped(x, y, w, h, radius, thickness, false, color);
    }

    /// Draws an anti-aliased continuous superellipse border ring.
    pub fn stroke_continuous_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        color: Color,
    ) {
        self.stroke_rect_shaped(x, y, w, h, radius, thickness, true, color);
    }

    fn stroke_rect_shaped(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        continuous: bool,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 || thickness <= 0.0 || color.a <= 0.001 {
            return;
        }
        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = x + half_w;
        let cy = y + half_h;
        let min_x = (x.floor() as i32 - 1).max(self.clip.0);
        let min_y = (y.floor() as i32 - 1).max(self.clip.1);
        let max_x = ((x + w).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((y + h).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let d = superellipse_box_sdf(
                    px as f32 + 0.5 - cx,
                    py as f32 + 0.5 - cy,
                    half_w,
                    half_h,
                    radius,
                    continuous,
                );
                let outer = (0.75 - d).clamp(0.0, 1.0);
                let inner = (0.75 - (d + thickness)).clamp(0.0, 1.0);
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(px, py, color, cov);
                }
            }
        }
    }

    /// Fills `rect` clipped cleanly inside an outer rounded/continuous rectangle `(cx, cy, cw, ch, radius)`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rect_clipped_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        clip_x: f32,
        clip_y: f32,
        clip_w: f32,
        clip_h: f32,
        clip_radius: f32,
        continuous: bool,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 || clip_w <= 0.0 || clip_h <= 0.0 || color.a <= 0.001 {
            return;
        }
        let min_x = (x.floor() as i32).max(clip_x.floor() as i32).max(self.clip.0);
        let min_y = (y.floor() as i32).max(clip_y.floor() as i32).max(self.clip.1);
        let max_x = ((x + w).ceil() as i32)
            .min((clip_x + clip_w).ceil() as i32)
            .min(self.clip.2)
            - 1;
        let max_y = ((y + h).ceil() as i32)
            .min((clip_y + clip_h).ceil() as i32)
            .min(self.clip.3)
            - 1;
        if min_x > max_x || min_y > max_y {
            return;
        }
        let half_w = clip_w * 0.5;
        let half_h = clip_h * 0.5;
        let cx = clip_x + half_w;
        let cy = clip_y + half_h;
        for py in min_y..=max_y {
            let py_f = py as f32 + 0.5;
            if py_f < y || py_f > y + h {
                continue;
            }
            for px in min_x..=max_x {
                let px_f = px as f32 + 0.5;
                if px_f < x || px_f > x + w {
                    continue;
                }
                let d = superellipse_box_sdf(
                    px_f - cx,
                    py_f - cy,
                    half_w,
                    half_h,
                    clip_radius,
                    continuous,
                );
                if d < 0.75 {
                    self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                }
            }
        }
    }

    /// Draws an anti-aliased filled circle.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        if radius <= 0.0 {
            return;
        }
        let min_x = ((cx - radius).floor() as i32 - 1).max(self.clip.0);
        let min_y = ((cy - radius).floor() as i32 - 1).max(self.clip.1);
        let max_x = ((cx + radius).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((cy + radius).ceil() as i32 + 1).min(self.clip.3 - 1);

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - cx;
                let dy = (py as f32 + 0.5) - cy;
                let d = (dx * dx + dy * dy).sqrt() - radius;
                if d < 0.75 {
                    let cov = (0.75 - d).clamp(0.0, 1.0);
                    self.blend_pixel(px, py, color, cov);
                }
            }
        }
    }

    /// Draws an anti-aliased stroked circle ring.
    pub fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, color: Color) {
        if radius <= 0.0 || thickness <= 0.0 {
            return;
        }
        let outer = radius + thickness * 0.5;
        let min_x = ((cx - outer).floor() as i32 - 1).max(self.clip.0);
        let min_y = ((cy - outer).floor() as i32 - 1).max(self.clip.1);
        let max_x = ((cx + outer).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((cy + outer).ceil() as i32 + 1).min(self.clip.3 - 1);

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - cx;
                let dy = (py as f32 + 0.5) - cy;
                let d = ((dx * dx + dy * dy).sqrt() - radius).abs() - thickness * 0.5;
                if d < 0.75 {
                    let cov = (0.75 - d).clamp(0.0, 1.0);
                    self.blend_pixel(px, py, color, cov);
                }
            }
        }
    }

    /// Draws an anti-aliased rounded rectangle with a vertical gradient.
    pub fn fill_rounded_gradient(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        top_color: Color,
        bottom_color: Color,
    ) {
        self.fill_gradient_shaped(x, y, w, h, radius, false, top_color, bottom_color);
    }

    /// Draws an anti-aliased continuous superellipse rectangle with a vertical gradient.
    pub fn fill_continuous_gradient(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        top_color: Color,
        bottom_color: Color,
    ) {
        self.fill_gradient_shaped(x, y, w, h, radius, true, top_color, bottom_color);
    }

    fn fill_gradient_shaped(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        continuous: bool,
        top_color: Color,
        bottom_color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = x + half_w;
        let cy = y + half_h;

        let min_x = (x.floor() as i32 - 1).max(self.clip.0);
        let min_y = (y.floor() as i32 - 1).max(self.clip.1);
        let max_x = ((x + w).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((y + h).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        for py in min_y..=max_y {
            let t = ((py as f32 + 0.5 - y) / h).clamp(0.0, 1.0);
            let col = Color {
                r: top_color.r + (bottom_color.r - top_color.r) * t,
                g: top_color.g + (bottom_color.g - top_color.g) * t,
                b: top_color.b + (bottom_color.b - top_color.b) * t,
                a: top_color.a + (bottom_color.a - top_color.a) * t,
            };
            for px in min_x..=max_x {
                let d = superellipse_box_sdf(
                    px as f32 + 0.5 - cx,
                    py as f32 + 0.5 - cy,
                    half_w,
                    half_h,
                    radius,
                    continuous,
                );
                if d < 0.75 {
                    let cov = (0.75 - d).clamp(0.0, 1.0);
                    self.blend_pixel(px, py, col, cov);
                }
            }
        }
    }

    /// Draws a frosted-glass circular control plate (used by default 22x22 window buttons).
    pub fn fill_glass_circle(&mut self, cx: f32, cy: f32, radius: f32, dark_mode: bool, hovered: bool, pressed: bool) {
        if radius <= 0.0 {
            return;
        }
        if !dark_mode {
            self.fill_circle(cx, cy + radius * 0.12, radius + 0.5, Color::from_rgba8(0, 0, 0, 10));
        }

        let min_x = ((cx - radius).floor() as i32 - 1).max(self.clip.0);
        let min_y = ((cy - radius).floor() as i32 - 1).max(self.clip.1);
        let max_x = ((cx + radius).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((cy + radius).ceil() as i32 + 1).min(self.clip.3 - 1);
        let scale = if dark_mode { 0.25_f32 } else { 1.0_f32 };

        for py in min_y..=max_y {
            let v = ((py as f32 + 0.5 - (cy - radius)) / (radius * 2.0)).clamp(0.0, 1.0);
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - cx;
                let dy = (py as f32 + 0.5) - cy;
                let d = (dx * dx + dy * dy).sqrt() - radius;
                if d >= 0.75 {
                    continue;
                }
                let cov = (0.75 - d).clamp(0.0, 1.0);
                let u = ((px as f32 + 0.5 - (cx - radius)) / (radius * 2.0)).clamp(0.0, 1.0);

                // Horizontal & vertical specular sheen matching frosted glass button plate
                let h_sheen = (0.04 + 0.16 * (1.0 - (u * 2.0 - 1.0).abs())) * scale;
                let v_sheen = if v < 0.3 {
                    0.0
                } else {
                    0.32 * ((v - 0.3) / 0.45).min(1.0)
                } * scale;
                let rim_spec = if !dark_mode {
                    if v < 0.08 {
                        0.65 * (1.0 - v / 0.08)
                    } else if v > 0.92 {
                        0.65 * ((v - 0.92) / 0.08)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                let white_a = (h_sheen + v_sheen + rim_spec).clamp(0.0, 0.92);
                self.blend_pixel(px, py, Color::from_rgba8(255, 255, 255, 255).with_alpha(white_a), cov);

                if d > -0.8 {
                    let rim_alpha = if dark_mode {
                        0.45 * (1.0 - (v - 0.5).abs() * 0.5)
                    } else {
                        0.10 + 0.20 * (1.0 - (v * 2.0 - 1.0).abs())
                    };
                    let outer = (0.75 - d).clamp(0.0, 1.0);
                    let inner = (0.75 - (d + 0.65)).clamp(0.0, 1.0);
                    self.blend_pixel(
                        px,
                        py,
                        Color::from_rgba8(0, 0, 0, 255).with_alpha(rim_alpha),
                        (outer - inner).clamp(0.0, 1.0),
                    );
                }

                if pressed || hovered {
                    let ov = if pressed { 0.08 } else { 0.04 };
                    let tint = if dark_mode {
                        Color::from_rgba8(255, 255, 255, 255)
                    } else {
                        Color::from_rgba8(0, 0, 0, 255)
                    };
                    self.blend_pixel(px, py, tint.with_alpha(ov), cov);
                }
            }
        }
    }

    /// Draws an anti-aliased line segment with rounded caps.
    pub fn draw_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: Color,
    ) {
        let half_t = thickness * 0.5;
        let min_x = ((x0.min(x1) - half_t - 1.0).floor() as i32).max(self.clip.0);
        let min_y = ((y0.min(y1) - half_t - 1.0).floor() as i32).max(self.clip.1);
        let max_x = ((x0.max(x1) + half_t + 1.0).ceil() as i32).min(self.clip.2 - 1);
        let max_y = ((y0.max(y1) + half_t + 1.0).ceil() as i32).min(self.clip.3 - 1);

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let px_f = px as f32 + 0.5;
                let py_f = py as f32 + 0.5;
                let t = if len_sq > 0.0001 {
                    (((px_f - x0) * vx + (py_f - y0) * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let proj_x = x0 + vx * t;
                let proj_y = y0 + vy * t;
                let d = ((px_f - proj_x).powi(2) + (py_f - proj_y).powi(2)).sqrt() - half_t;
                if d < 0.75 {
                    let cov = (0.75 - d).clamp(0.0, 1.0);
                    self.blend_pixel(px, py, color, cov);
                }
            }
        }
    }

    /// Draws an anti-aliased filled triangle.
    pub fn fill_triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), color: Color) {
        let min_x = p0.0.min(p1.0).min(p2.0).floor().max(0.0) as i32;
        let min_y = p0.1.min(p1.1).min(p2.1).floor().max(0.0) as i32;
        let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(self.width - 1);
        let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(self.height - 1);

        let area = edge_fn(p0, p1, p2);
        if area.abs() < 0.001 {
            return;
        }
        let sign = area.signum();
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let p = (px as f32 + 0.5, py as f32 + 0.5);
                let w0 = edge_fn(p1, p2, p) * sign;
                let w1 = edge_fn(p2, p0, p) * sign;
                let w2 = edge_fn(p0, p1, p) * sign;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    self.blend_pixel(px, py, color, 1.0);
                }
            }
        }
    }

    /// Blits a premultiplied ARGB8888 (`[B, G, R, A]`) image buffer onto this canvas with `opacity`.
    pub fn blit_premul_bgra(&mut self, dx: f32, dy: f32, dw: f32, dh: f32, img: &PremulImage, opacity: f32) {
        if img.width <= 0 || img.height <= 0 || dw <= 0.0 || dh <= 0.0 || opacity <= 0.001 {
            return;
        }
        let min_x = (dx.floor() as i32).max(self.clip.0);
        let min_y = (dy.floor() as i32).max(self.clip.1);
        let max_x = ((dx + dw).ceil() as i32).min(self.clip.2);
        let max_y = ((dy + dh).ceil() as i32).min(self.clip.3);
        if min_x >= max_x || min_y >= max_y {
            return;
        }
        let opacity = opacity.clamp(0.0, 1.0);
        let expected_img = (img.width as usize).saturating_mul(img.height as usize).saturating_mul(4);
        let expected_dst = (self.width as usize).saturating_mul(self.height as usize).saturating_mul(4);
        if img.data.len() < expected_img || self.pixels.len() < expected_dst {
            return;
        }
        let same_size = (dw.round() as i32) == img.width && (dh.round() as i32) == img.height;
        let ox = dx.round() as i32;
        let oy = dy.round() as i32;

        if same_size {
            let y0 = oy.max(self.clip.1);
            let y1 = (oy + img.height).min(self.clip.3);
            let x0 = ox.max(self.clip.0);
            let x1 = (ox + img.width).min(self.clip.2);
            for py in y0..y1 {
                let sy = (py - oy) as usize;
                for px in x0..x1 {
                    let sx = (px - ox) as usize;
                    let si = (sy * img.width as usize + sx) * 4;
                    let sa = (img.data[si + 3] as f32 / 255.0) * opacity;
                    if sa <= 0.001 {
                        continue;
                    }
                    let sb = img.data[si] as f32 / 255.0;
                    let sg = img.data[si + 1] as f32 / 255.0;
                    let sr = img.data[si + 2] as f32 / 255.0;
                    let idx = ((py * self.width + px) * 4) as usize;
                    let inv = 1.0 - sa;
                    let dst_b = self.pixels[idx] as f32 / 255.0;
                    let dst_g = self.pixels[idx + 1] as f32 / 255.0;
                    let dst_r = self.pixels[idx + 2] as f32 / 255.0;
                    let dst_a = self.pixels[idx + 3] as f32 / 255.0;

                    self.pixels[idx] = to_u8(sb * opacity + dst_b * inv);
                    self.pixels[idx + 1] = to_u8(sg * opacity + dst_g * inv);
                    self.pixels[idx + 2] = to_u8(sr * opacity + dst_r * inv);
                    self.pixels[idx + 3] = to_u8(sa + dst_a * inv);
                }
            }
            return;
        }

        for py in min_y..max_y {
            for px in min_x..max_x {
                let u = (((px as f32 + 0.5) - dx) / dw).clamp(0.0, 1.0) * (img.width - 1) as f32;
                let v = (((py as f32 + 0.5) - dy) / dh).clamp(0.0, 1.0) * (img.height - 1) as f32;
                let sx = (u.round() as i32).clamp(0, img.width - 1) as usize;
                let sy = (v.round() as i32).clamp(0, img.height - 1) as usize;
                let si = (sy * img.width as usize + sx) * 4;
                let sb = img.data[si] as f32 / 255.0;
                let sg = img.data[si + 1] as f32 / 255.0;
                let sr = img.data[si + 2] as f32 / 255.0;
                let sa = (img.data[si + 3] as f32 / 255.0) * opacity;
                if sa <= 0.001 {
                    continue;
                }
                let idx = ((py * self.width + px) * 4) as usize;
                let inv = 1.0 - sa;
                let dst_b = self.pixels[idx] as f32 / 255.0;
                let dst_g = self.pixels[idx + 1] as f32 / 255.0;
                let dst_r = self.pixels[idx + 2] as f32 / 255.0;
                let dst_a = self.pixels[idx + 3] as f32 / 255.0;

                self.pixels[idx] = to_u8(sb * opacity + dst_b * inv);
                self.pixels[idx + 1] = to_u8(sg * opacity + dst_g * inv);
                self.pixels[idx + 2] = to_u8(sr * opacity + dst_r * inv);
                self.pixels[idx + 3] = to_u8(sa + dst_a * inv);
            }
        }
    }

    #[inline]
    fn blend_premul_pixel(&mut self, x: i32, y: i32, pb: u8, pg: u8, pr: u8, pa: u8, cov: f32) {
        if x < self.clip.0
            || y < self.clip.1
            || x >= self.clip.2
            || y >= self.clip.3
            || cov <= 0.001
            || pa == 0
        {
            return;
        }
        let cov = cov.clamp(0.0, 1.0);
        let sa = (pa as f32 / 255.0) * cov;
        if sa <= 0.001 {
            return;
        }
        let idx = ((y * self.width + x) * 4) as usize;
        if idx + 3 >= self.pixels.len() {
            return;
        }
        let sb = (pb as f32 / 255.0) * cov;
        let sg = (pg as f32 / 255.0) * cov;
        let sr = (pr as f32 / 255.0) * cov;
        let inv = 1.0 - sa;
        let dst_b = self.pixels[idx] as f32 / 255.0;
        let dst_g = self.pixels[idx + 1] as f32 / 255.0;
        let dst_r = self.pixels[idx + 2] as f32 / 255.0;
        let dst_a = self.pixels[idx + 3] as f32 / 255.0;
        self.pixels[idx] = to_u8(sb + dst_b * inv);
        self.pixels[idx + 1] = to_u8(sg + dst_g * inv);
        self.pixels[idx + 2] = to_u8(sr + dst_r * inv);
        self.pixels[idx + 3] = to_u8(sa + dst_a * inv);
    }

    /// Blits a premultiplied image cropped cleanly inside an anti-aliased circle `(cx, cy, radius)`.
    pub fn fill_image_circle(&mut self, cx: f32, cy: f32, radius: f32, img: &PremulImage) {
        if radius <= 0.0 || img.width <= 0 || img.height <= 0 {
            return;
        }
        let expected_img = (img.width as usize).saturating_mul(img.height as usize).saturating_mul(4);
        if img.data.len() < expected_img {
            return;
        }
        let min_x = ((cx - radius).floor() as i32 - 1).max(self.clip.0);
        let min_y = ((cy - radius).floor() as i32 - 1).max(self.clip.1);
        let max_x = ((cx + radius).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((cy + radius).ceil() as i32 + 1).min(self.clip.3 - 1);
        let d = radius * 2.0;
        let ox = cx - radius;
        let oy = cy - radius;

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - cx;
                let dy = (py as f32 + 0.5) - cy;
                let dist = (dx * dx + dy * dy).sqrt() - radius;
                if dist >= 0.75 {
                    continue;
                }
                let cov = (0.75 - dist).clamp(0.0, 1.0);
                let u = (((px as f32 + 0.5) - ox) / d).clamp(0.0, 1.0) * (img.width - 1) as f32;
                let v = (((py as f32 + 0.5) - oy) / d).clamp(0.0, 1.0) * (img.height - 1) as f32;
                let sx = (u.round() as i32).clamp(0, img.width - 1) as usize;
                let sy = (v.round() as i32).clamp(0, img.height - 1) as usize;
                let si = (sy * img.width as usize + sx) * 4;
                self.blend_premul_pixel(
                    px,
                    py,
                    img.data[si],
                    img.data[si + 1],
                    img.data[si + 2],
                    img.data[si + 3],
                    cov,
                );
            }
        }
    }

    /// Blits a premultiplied image cropped inside an anti-aliased continuous superellipse rectangle.
    pub fn fill_image_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        img: &PremulImage,
        opacity: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || img.width <= 0 || img.height <= 0 || opacity <= 0.001 {
            return;
        }
        let opacity = opacity.clamp(0.0, 1.0);
        let expected_img = (img.width as usize).saturating_mul(img.height as usize).saturating_mul(4);
        if img.data.len() < expected_img {
            return;
        }
        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = x + half_w;
        let cy = y + half_h;
        let min_x = (x.floor() as i32).max(self.clip.0);
        let min_y = (y.floor() as i32).max(self.clip.1);
        let max_x = ((x + w).ceil() as i32).min(self.clip.2 - 1);
        let max_y = ((y + h).ceil() as i32).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let ext = (radius * 1.5).clamp(0.0, half_w.min(half_h));
        let safe_x0 = (x + ext + 1.0).ceil() as i32;
        let safe_x1 = (x + w - ext - 1.0).floor() as i32;
        let safe_y0 = (y + ext + 1.0).ceil() as i32;
        let safe_y1 = (y + h - ext - 1.0).floor() as i32;
        let inv_w = (img.width - 1) as f32 / w;
        let inv_h = (img.height - 1) as f32 / h;
        let img_w = img.width as usize;

        for py in min_y..=max_y {
            let v = (((py as f32 + 0.5) - y) * inv_h).clamp(0.0, (img.height - 1) as f32);
            let sy = v.round() as usize;
            let row_safe_y = py >= safe_y0 && py <= safe_y1;
            for px in min_x..=max_x {
                let cov = if row_safe_y && px >= safe_x0 && px <= safe_x1 {
                    opacity
                } else {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        half_w,
                        half_h,
                        radius,
                        true,
                    );
                    if d >= 0.75 {
                        continue;
                    }
                    (0.75 - d).clamp(0.0, 1.0) * opacity
                };
                let u = (((px as f32 + 0.5) - x) * inv_w).clamp(0.0, (img.width - 1) as f32);
                let sx = u.round() as usize;
                let si = (sy * img_w + sx) * 4;
                self.blend_premul_pixel(
                    px,
                    py,
                    img.data[si],
                    img.data[si + 1],
                    img.data[si + 2],
                    img.data[si + 3],
                    cov,
                );
            }
        }
    }

    /// Draws a soft multi-step rounded shadow behind an elevated card or window.
    pub fn draw_shadow(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, spread: i32) {
        for i in 1..=spread {
            let expand = i as f32;
            let alpha = 0.035 * (1.0 - (i as f32 / (spread as f32 + 1.0)));
            self.fill_continuous_rect(
                x - expand,
                y - expand + 2.0,
                w + expand * 2.0,
                h + expand * 2.0,
                radius + expand,
                Color::from_rgba8(0, 0, 0, 255).with_alpha(alpha),
            );
        }
    }

    /// Draws UTF-8 text baseline-aligned near `(x, baseline_y)` in Regular weight.
    pub fn draw_text(
        &mut self,
        fonts: &mut FontCache,
        text: &str,
        x: f32,
        baseline_y: f32,
        px_size: f32,
        color: Color,
    ) {
        self.draw_text_internal(fonts, text, x, baseline_y, px_size, color, 0, false);
    }

    /// Draws UTF-8 text baseline-aligned near `(x, baseline_y)` in Medium/SemiBold weight.
    pub fn draw_text_bold(
        &mut self,
        fonts: &mut FontCache,
        text: &str,
        x: f32,
        baseline_y: f32,
        px_size: f32,
        color: Color,
    ) {
        self.draw_text_internal(fonts, text, x, baseline_y, px_size, color, 1, false);
    }

    /// Draws UTF-8 text baseline-aligned near `(x, baseline_y)` using the monospace font (`JetBrainsMono`/`DejaVuSansMono`).
    pub fn draw_text_mono(
        &mut self,
        fonts: &mut FontCache,
        text: &str,
        x: f32,
        baseline_y: f32,
        px_size: f32,
        color: Color,
    ) {
        self.draw_text_internal(fonts, text, x, baseline_y, px_size, color, 2, false);
    }

    /// Draws UTF-8 text with tabular (`tnum`) fixed-width numerals for jitter-free clocks & metrics.
    pub fn draw_text_tabular(
        &mut self,
        fonts: &mut FontCache,
        text: &str,
        x: f32,
        baseline_y: f32,
        px_size: f32,
        color: Color,
        bold: bool,
    ) {
        self.draw_text_internal(
            fonts,
            text,
            x,
            baseline_y,
            px_size,
            color,
            if bold { 1 } else { 0 },
            true,
        );
    }

    fn draw_text_internal(
        &mut self,
        fonts: &mut FontCache,
        text: &str,
        x: f32,
        baseline_y: f32,
        px_size: f32,
        color: Color,
        weight_kind: u8,
        tabular_digits: bool,
    ) {
        let tnum_w = if tabular_digits {
            fonts.tabular_digit_width(px_size, weight_kind)
        } else {
            0.0
        };
        let mut cursor_x = x;
        for ch in text.chars() {
            let Some(glyph) = fonts.rasterize(ch, px_size, weight_kind).cloned() else {
                if !ch.is_whitespace() {
                    self.fill_rounded_rect(
                        cursor_x,
                        baseline_y - px_size * 0.75,
                        px_size * 0.45,
                        px_size * 0.75,
                        1.0,
                        color,
                    );
                }
                cursor_x += if tabular_digits && ch.is_ascii_digit() {
                    tnum_w
                } else {
                    px_size * 0.55
                };
                continue;
            };
            let cell_adv = if tabular_digits && ch.is_ascii_digit() {
                tnum_w
            } else {
                glyph.metrics.advance_width
            };
            let digit_center_shift = if tabular_digits && ch.is_ascii_digit() {
                (tnum_w - glyph.metrics.advance_width) * 0.5
            } else {
                0.0
            };
            let gx = (cursor_x + digit_center_shift).round() as i32 + glyph.metrics.xmin;
            let gy = baseline_y.round() as i32 - glyph.metrics.height as i32 - glyph.metrics.ymin;

            for row in 0..glyph.metrics.height {
                for col in 0..glyph.metrics.width {
                    let alpha = glyph.bitmap[row * glyph.metrics.width + col] as f32 / 255.0;
                    if alpha > 0.01 {
                        self.blend_pixel(gx + col as i32, gy + row as i32, color, alpha);
                    }
                }
            }
            cursor_x += cell_adv;
        }
    }
}

#[inline]
fn edge_fn(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

#[inline]
fn superellipse_box_sdf(
    px: f32,
    py: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
    continuous: bool,
) -> f32 {
    let (rx, ry) = if continuous {
        ((radius * 1.5).clamp(0.0, half_w), (radius * 1.5).clamp(0.0, half_h))
    } else {
        let r = radius.clamp(0.0, half_w.min(half_h));
        (r, r)
    };
    let ex = px.abs() - half_w;
    let ey = py.abs() - half_h;
    let dx = ex + rx;
    let dy = ey + ry;
    if rx.min(ry) <= 0.0 || dx.min(dy) <= 0.0 {
        return ex.max(ey);
    }
    if !continuous {
        return (dx * dx + dy * dy).sqrt() - rx;
    }
    // Cubic superellipse (x^3 + y^3 = 1) distance approximation matching continuous corners
    let qx = dx / rx;
    let qy = dy / ry;
    let q2x = qx * qx;
    let q2y = qy * qy;
    let l = (q2x * qx + q2y * qy).cbrt();
    let gx = q2x / rx;
    let gy = q2y / ry;
    let grad_len = (gx * gx + gy * gy).sqrt().max(1e-5);
    (l - 1.0) * l * l / grad_len
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn encode_argb8888(c: Color) -> [u8; 4] {
    [
        to_u8(c.b * c.a),
        to_u8(c.g * c.a),
        to_u8(c.r * c.a),
        to_u8(c.a),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_rounded_rect_respecting_corners() {
        let mut buf = vec![0u8; 40 * 40 * 4];
        let mut canvas = Canvas::new(40, 40, &mut buf);
        canvas.fill_rounded_rect(4.0, 4.0, 32.0, 32.0, 12.0, Color::from_rgb_hex(0x3277FF));

        // Corner pixel (4, 4) should remain transparent due to 12px corner radius
        let corner_idx = (4 * 40 + 4) * 4;
        assert_eq!(buf[corner_idx + 3], 0);

        // Center pixel (20, 20) should be fully opaque blue (#3277FF -> B=255, G=119, R=50, A=255)
        let center_idx = (20 * 40 + 20) * 4;
        assert_eq!(buf[center_idx], 255);
        assert_eq!(buf[center_idx + 1], 119);
        assert_eq!(buf[center_idx + 2], 50);
        assert_eq!(buf[center_idx + 3], 255);
    }
}
