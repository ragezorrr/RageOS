//! 2D ARGB8888 software/SHM renderer with anti-aliased SDF rounded shapes and fontdue text.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use fontdue::{Font, FontSettings};
use rage_theme::Color;

use crate::media::PremulImage;

const MAX_CACHED_GLYPHS: usize = 8192;
const MAX_TABULAR_ADVANCES: usize = 128;

/// Rasterized glyph cache entry.
#[derive(Debug, Clone)]
struct CachedGlyph {
    metrics: fontdue::Metrics,
    bitmap: Vec<u8>,
}

static SHARED_REGULAR_FONT: OnceLock<Option<Arc<Font>>> = OnceLock::new();
static SHARED_BOLD_FONT: OnceLock<Option<Arc<Font>>> = OnceLock::new();
static SHARED_DISPLAY_FONT: OnceLock<Option<Arc<Font>>> = OnceLock::new();
static SHARED_MONO_FONT: OnceLock<Option<Arc<Font>>> = OnceLock::new();

/// Loads system UI fonts lazily with process-wide shared parsed faces and fast Arch path discovery.
pub struct FontCache {
    font: Option<Arc<Font>>,
    display_font: Option<Arc<Font>>,
    display_loaded: bool,
    bold_font: Option<Arc<Font>>,
    bold_loaded: bool,
    mono_font: Option<Arc<Font>>,
    mono_loaded: bool,
    glyphs: HashMap<(char, u32, u8), CachedGlyph>,
    tabular_digit_advance: HashMap<(u32, u8), f32>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self::new()
    }
}

fn find_first_existing(candidates: &[&str]) -> Option<PathBuf> {
    candidates.iter().map(Path::new).find(|p| p.exists()).map(Path::to_path_buf)
}

fn fc_match_font(pattern: &str) -> Option<(PathBuf, u32)> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}|%{index}", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let matched = String::from_utf8_lossy(&out.stdout);
    let trimmed = matched.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (file_part, idx_part) = trimmed.rsplit_once('|').unwrap_or((trimmed, "0"));
    if file_part.is_empty() {
        return None;
    }
    let index = idx_part.trim().parse::<u32>().unwrap_or(0);
    Some((PathBuf::from(file_part), index))
}

fn fc_match_family_contains(pattern: &str, needle: &str) -> Option<(PathBuf, u32)> {
    let (path, idx) = fc_match_font(pattern)?;
    let matches_family = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()));
    matches_family.then_some((path, idx))
}

fn load_font_face(
    face: Option<(PathBuf, u32)>,
    parsed_by_face: &mut HashMap<(PathBuf, u32), Arc<Font>>,
    raw_bytes_by_path: &mut HashMap<PathBuf, Vec<u8>>,
) -> Option<Arc<Font>> {
    let (p, collection_index) = face?;
    let key = (p.clone(), collection_index);
    if let Some(cached) = parsed_by_face.get(&key) {
        return Some(Arc::clone(cached));
    }
    if !raw_bytes_by_path.contains_key(&p) {
        let bytes = fs::read(&p).ok()?;
        raw_bytes_by_path.insert(p.clone(), bytes);
    }
    let bytes = raw_bytes_by_path.get(&p)?;
    let settings = FontSettings {
        collection_index,
        ..FontSettings::default()
    };
    let parsed = Font::from_bytes(bytes.as_slice(), settings).ok()?;
    let arc = Arc::new(parsed);
    parsed_by_face.insert(key, Arc::clone(&arc));
    Some(arc)
}

const MONO_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
];

const REGULAR_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/inter/Inter-Regular.otf",
    "/usr/share/fonts/inter/Inter-Regular.ttf",
    "/usr/share/fonts/TTF/Inter-Regular.ttf",
    "/usr/share/fonts/inter/InterVariable.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
];

const BOLD_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/inter/Inter-SemiBold.otf",
    "/usr/share/fonts/inter/Inter-SemiBold.ttf",
    "/usr/share/fonts/inter/Inter-Medium.otf",
    "/usr/share/fonts/noto/NotoSans-SemiBold.ttf",
    "/usr/share/fonts/noto/NotoSans-Bold.ttf",
    "/usr/share/fonts/noto/NotoSans-Medium.ttf",
    "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
];

const DISPLAY_CANDIDATES: &[&str] = &[
    "/usr/share/fonts/inter/InterDisplay-SemiBold.otf",
    "/usr/share/fonts/inter/InterDisplay-Regular.otf",
    "/usr/share/fonts/inter/Inter-SemiBold.otf",
];

fn load_single_face(face: Option<(PathBuf, u32)>) -> Option<Arc<Font>> {
    let mut by_face = HashMap::new();
    let mut raw_bytes = HashMap::new();
    load_font_face(face, &mut by_face, &mut raw_bytes)
}

impl FontCache {
    pub fn new() -> Self {
        let font = SHARED_REGULAR_FONT
            .get_or_init(|| {
                let face = find_first_existing(REGULAR_CANDIDATES)
                    .map(|p| (p, 0))
                    .or_else(|| fc_match_family_contains("Inter:weight=regular", "inter"))
                    .or_else(|| fc_match_font("sans-serif"));
                load_single_face(face)
            })
            .clone();

        Self {
            font,
            display_font: None,
            display_loaded: false,
            bold_font: None,
            bold_loaded: false,
            mono_font: None,
            mono_loaded: false,
            glyphs: HashMap::new(),
            tabular_digit_advance: HashMap::new(),
        }
    }

    pub fn from_font_bytes(bytes: &[u8]) -> Option<Self> {
        let parsed = Font::from_bytes(bytes, FontSettings::default()).ok()?;
        Some(Self {
            font: Some(Arc::new(parsed)),
            display_font: None,
            display_loaded: true,
            bold_font: None,
            bold_loaded: true,
            mono_font: None,
            mono_loaded: true,
            glyphs: HashMap::new(),
            tabular_digit_advance: HashMap::new(),
        })
    }

    fn ensure_bold_loaded(&mut self) {
        if !self.bold_loaded {
            self.bold_loaded = true;
            self.bold_font = SHARED_BOLD_FONT
                .get_or_init(|| {
                    let face = find_first_existing(BOLD_CANDIDATES)
                        .map(|p| (p, 0))
                        .or_else(|| fc_match_family_contains("Inter:weight=semibold", "inter"))
                        .or_else(|| fc_match_font("sans-serif:weight=semibold"))
                        .or_else(|| fc_match_font("sans-serif:weight=bold"));
                    load_single_face(face)
                })
                .clone();
        }
    }

    fn ensure_display_loaded(&mut self) {
        if !self.display_loaded {
            self.display_loaded = true;
            self.display_font = SHARED_DISPLAY_FONT
                .get_or_init(|| {
                    let face = find_first_existing(DISPLAY_CANDIDATES)
                        .map(|p| (p, 0))
                        .or_else(|| fc_match_family_contains("Inter Display:weight=semibold", "inter"));
                    load_single_face(face)
                })
                .clone();
        }
    }

    fn ensure_mono_loaded(&mut self) {
        if !self.mono_loaded {
            self.mono_loaded = true;
            self.mono_font = SHARED_MONO_FONT
                .get_or_init(|| {
                    let face = find_first_existing(MONO_CANDIDATES)
                        .map(|p| (p, 0))
                        .or_else(|| fc_match_font("monospace"));
                    load_single_face(face)
                })
                .clone();
        }
    }

    fn pick_font(&mut self, px_size: f32, weight_kind: u8) -> Option<&Font> {
        if weight_kind == 2 {
            self.ensure_mono_loaded();
            return self.mono_font.as_deref().or(self.font.as_deref());
        }
        if px_size >= 20.0 {
            self.ensure_display_loaded();
        }
        match weight_kind {
            1 => {
                self.ensure_bold_loaded();
                if px_size >= 20.0 {
                    self.display_font
                        .as_deref()
                        .or(self.bold_font.as_deref())
                        .or(self.font.as_deref())
                } else {
                    self.bold_font.as_deref().or(self.font.as_deref())
                }
            }
            _ => {
                if px_size >= 20.0 {
                    self.display_font.as_deref().or(self.font.as_deref())
                } else {
                    self.font.as_deref()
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
            if self.glyphs.len() >= MAX_CACHED_GLYPHS {
                self.glyphs.clear();
            }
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
        if self.tabular_digit_advance.len() >= MAX_TABULAR_ADVANCES {
            self.tabular_digit_advance.clear();
        }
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
        let weight_kind = if bold { 1 } else { 0 };
        let Some(font) = self.pick_font(px_size, weight_kind) else {
            let max_chars = (max_width / (px_size * 0.55).max(1.0)).floor().max(0.0) as usize;
            if text.chars().count() <= max_chars {
                return text.to_string();
            }
            let keep = max_chars.saturating_sub(1);
            let mut out: String = text.chars().take(keep).collect();
            out.push('…');
            return out;
        };
        let total: f32 = text.chars().map(|c| font.metrics(c, px_size).advance_width).sum();
        if total <= max_width {
            return text.to_string();
        }
        let ellipsis_w = font.metrics('…', px_size).advance_width;
        let mut out = String::with_capacity(text.len().min(64) + 3);
        let mut acc = 0.0_f32;
        for ch in text.chars() {
            let adv = font.metrics(ch, px_size).advance_width;
            if acc + adv + ellipsis_w > max_width {
                break;
            }
            acc += adv;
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
    pub scale: f32,
    pub pixels: &'a mut [u8],
    clip: (i32, i32, i32, i32),
}

impl<'a> Canvas<'a> {
    pub fn new(width: i32, height: i32, pixels: &'a mut [u8]) -> Self {
        Self::new_scaled(width, height, 1.0, pixels)
    }

    /// Creates a physical-resolution canvas that scales logical coordinates and fonts by `scale`.
    pub fn new_scaled(width: i32, height: i32, scale: f32, pixels: &'a mut [u8]) -> Self {
        Self {
            width,
            height,
            scale: scale.clamp(0.5, 4.0),
            pixels,
            clip: (0, 0, width.max(0), height.max(0)),
        }
    }

    pub fn logical_width(&self) -> f32 {
        self.width as f32 / self.scale
    }

    pub fn logical_height(&self) -> f32 {
        self.height as f32 / self.scale
    }

    /// Sets an intersection scissor rectangle `(x0, y0, x1, y1)` and returns the previous clip.
    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) -> (i32, i32, i32, i32) {
        let prev = self.clip;
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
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
        for chunk in self.pixels.as_chunks_mut::<4>().0 {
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

    /// Masks pixels outside the rounded window boundary across the 4 corner regions
    /// without altering interior or already anti-aliased edge pixels.
    pub fn clip_to_window_shape(&mut self, radius: f32, continuous: bool) {
        let radius = radius * self.scale;
        if radius <= 0.0 || self.width <= 0 || self.height <= 0 {
            return;
        }
        let w = self.width as f32;
        let h = self.height as f32;
        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = half_w;
        let cy = half_h;
        let ext = (if continuous { radius * 1.5 } else { radius })
            .clamp(0.0, half_w.min(half_h))
            .ceil() as i32
            + 2;

        let y_top_end = ext.min(self.height);
        let y_bot_start = (self.height - ext).max(y_top_end);
        let x_left_end = ext.min(self.width);
        let x_right_start = (self.width - ext).max(x_left_end);

        for (y0, y1) in [(0, y_top_end), (y_bot_start, self.height)] {
            for py in y0..y1 {
                for (x0, x1) in [(0, x_left_end), (x_right_start, self.width)] {
                    for px in x0..x1 {
                        let d = superellipse_box_sdf(
                            px as f32 + 0.5 - cx,
                            py as f32 + 0.5 - cy,
                            half_w,
                            half_h,
                            radius,
                            continuous,
                        );
                        let idx = ((py * self.width + px) * 4) as usize;
                        if idx + 4 > self.pixels.len() {
                            continue;
                        }
                        if d >= 0.75 {
                            self.pixels[idx] = 0;
                            self.pixels[idx + 1] = 0;
                            self.pixels[idx + 2] = 0;
                            self.pixels[idx + 3] = 0;
                        } else if d > -0.25 {
                            let cov = (0.75 - d).clamp(0.0, 1.0);
                            let cur_a = self.pixels[idx + 3] as f32 / 255.0;
                            if cur_a > cov && cur_a > 0.001 {
                                let ratio = cov / cur_a;
                                self.pixels[idx] = to_u8((self.pixels[idx] as f32 / 255.0) * ratio);
                                self.pixels[idx + 1] =
                                    to_u8((self.pixels[idx + 1] as f32 / 255.0) * ratio);
                                self.pixels[idx + 2] =
                                    to_u8((self.pixels[idx + 2] as f32 / 255.0) * ratio);
                                self.pixels[idx + 3] = to_u8(cov);
                            }
                        }
                    }
                }
            }
        }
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

    /// Renders an optical glass surface over already-drawn canvas pixels with separable blur,
    /// circular-arc bevel refraction, subtle spectral dispersion, crystal rim lighting,
    /// and optional pointer-tracked sheen.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_glass_surface(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        continuous: bool,
        tint: Color,
        is_dark: bool,
        frost: f32,
        pointer: Option<(f32, f32)>,
    ) {
        let s = self.scale;
        let (x, y, w, h, radius) = (x * s, y * s, w * s, h * s, radius * s);
        let pointer = pointer.map(|(px, py)| (px * s, py * s));
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let min_x = (x.floor() as i32 - 1).max(self.clip.0);
        let min_y = (y.floor() as i32 - 1).max(self.clip.1);
        let max_x = ((x + w).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((y + h).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let blur_r = (frost.clamp(0.0, 1.0) * 6.0 * s).round() as i32;
        let pad = blur_r * 2 + (12.0 * s).round() as i32;
        let sx0 = (min_x - pad).max(0);
        let sy0 = (min_y - pad).max(0);
        let sx1 = (max_x + pad + 1).min(self.width);
        let sy1 = (max_y + pad + 1).min(self.height);
        let sw = (sx1 - sx0) as usize;
        let sh = (sy1 - sy0) as usize;
        if sw == 0 || sh == 0 {
            return;
        }

        let mut snap = vec![0.0_f32; sw * sh * 3];
        for row in 0..sh {
            let src_y = sy0 + row as i32;
            let row_base = ((src_y * self.width + sx0) * 4) as usize;
            let dst_base = row * sw * 3;
            for col in 0..sw {
                let s = row_base + col * 4;
                let d = dst_base + col * 3;
                if s + 3 < self.pixels.len() {
                    snap[d] = self.pixels[s + 2] as f32 / 255.0;
                    snap[d + 1] = self.pixels[s + 1] as f32 / 255.0;
                    snap[d + 2] = self.pixels[s] as f32 / 255.0;
                }
            }
        }
        if blur_r >= 1 {
            box_blur_rgb_separable(&mut snap, sw, sh, blur_r as usize);
            box_blur_rgb_separable(&mut snap, sw, sh, blur_r as usize);
        }

        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = x + half_w;
        let cy = y + half_h;
        let min_half = half_w.min(half_h);
        let is_capsule = radius >= min_half - 0.5;
        let use_cont = continuous && !is_capsule;
        let band = 12.0_f32.min(min_half).max(1.0);
        let reach = min_half * 0.5;
        let ptr_r = min_half.max(22.0) * 1.7;
        let active_ptr = pointer.filter(|(mx, my)| {
            *mx >= x - 24.0 && *my >= y - 24.0 && *mx <= x + w + 24.0 && *my <= y + h + 24.0
        });
        let trans = (
            1.0 + ((tint.r * 1.16 + 0.08).clamp(0.0, 1.0) - 1.0) * tint.a * 0.55,
            1.0 + ((tint.g * 1.16 + 0.08).clamp(0.0, 1.0) - 1.0) * tint.a * 0.55,
            1.0 + ((tint.b * 1.16 + 0.08).clamp(0.0, 1.0) - 1.0) * tint.a * 0.55,
        );
        let mix_a = tint.a * 0.82;

        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let rx = fx - cx;
                let ry = fy - cy;
                let d = superellipse_box_sdf(rx, ry, half_w, half_h, radius, use_cont);
                if d >= 0.75 {
                    continue;
                }
                let cov = (0.75 - d).clamp(0.0, 1.0);
                let depth = (-d).max(0.0);

                let (mut r, mut g, mut b, nx, ny) = if depth < band + 1.5 {
                    let dx = superellipse_box_sdf(rx + 1.0, ry, half_w, half_h, radius, use_cont)
                        - superellipse_box_sdf(rx - 1.0, ry, half_w, half_h, radius, use_cont);
                    let dy = superellipse_box_sdf(rx, ry + 1.0, half_w, half_h, radius, use_cont)
                        - superellipse_box_sdf(rx, ry - 1.0, half_w, half_h, radius, use_cont);
                    let len = (dx * dx + dy * dy).sqrt();
                    let (nx, ny) = if len > 1e-4 { (dx / len, dy / len) } else { (0.0, -1.0) };
                    if depth < band {
                        let xb = (depth / band).clamp(0.0, 1.0);
                        let pull = (10.0 * (1.0 - ((2.0 - xb) * xb).max(0.0).sqrt())).min(reach);
                        let rr = sample_snap_rgb(&snap, sw, sh, fx - nx * (pull + 0.85) - sx0 as f32, fy - ny * (pull + 0.85) - sy0 as f32).0;
                        let gg = sample_snap_rgb(&snap, sw, sh, fx - nx * pull - sx0 as f32, fy - ny * pull - sy0 as f32).1;
                        let bp = (pull - 0.85).max(0.0);
                        let bb = sample_snap_rgb(&snap, sw, sh, fx - nx * bp - sx0 as f32, fy - ny * bp - sy0 as f32).2;
                        (rr, gg, bb, nx, ny)
                    } else {
                        let c = sample_snap_rgb(&snap, sw, sh, fx - sx0 as f32, fy - sy0 as f32);
                        (c.0, c.1, c.2, nx, ny)
                    }
                } else {
                    let c = sample_snap_rgb(&snap, sw, sh, fx - sx0 as f32, fy - sy0 as f32);
                    (c.0, c.1, c.2, 0.0, -1.0)
                };

                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let sat = 1.26_f32;
                r = (luma + (r - luma) * sat).clamp(0.0, 1.0);
                g = (luma + (g - luma) * sat).clamp(0.0, 1.0);
                b = (luma + (b - luma) * sat).clamp(0.0, 1.0);

                r = (r * trans.0) * (1.0 - mix_a) + tint.r * mix_a;
                g = (g * trans.1) * (1.0 - mix_a) + tint.g * mix_a;
                b = (b * trans.2) * (1.0 - mix_a) + tint.b * mix_a;

                if depth < band + 1.0 {
                    let diag = std::f32::consts::FRAC_1_SQRT_2;
                    let key = (-diag * nx - diag * ny).clamp(0.0, 1.0);
                    let fill = (diag * nx + diag * ny).clamp(0.0, 1.0);
                    let dir = 0.28 + 0.72 * key.max(0.65 * fill);
                    let line = (1.0 + d / 1.35).clamp(0.0, 1.0);
                    let sharp = line.powf(1.55);
                    let glow = (1.0 + d / (band * 0.85).max(8.0)).clamp(0.0, 1.0);
                    let rim_k = if is_dark { 0.36 } else { 0.62 };
                    let mut lit = (rim_k * dir * sharp.max(0.35 * glow * glow)).clamp(0.0, 0.88);
                    if let Some((mx, my)) = active_ptr {
                        let d_ptr = ((fx - mx) * (fx - mx) + (fy - my) * (fy - my)).sqrt() / ptr_r;
                        let spot = (-d_ptr * d_ptr * 2.2).exp() * if is_dark { 0.14 } else { 0.18 };
                        let rim_b = (-d_ptr * d_ptr * 3.0).exp() * sharp * 0.26;
                        lit = (lit + spot + rim_b).clamp(0.0, 0.92);
                    }
                    r += (1.0 - r) * lit;
                    g += (1.0 - g) * lit;
                    b += (1.0 - b) * lit;

                    if d > -1.0 {
                        let edge_kiss = ((d + 1.0).clamp(0.0, 1.0)) * (1.0 - (d / 0.6).clamp(0.0, 1.0));
                        let kiss_k = edge_kiss * if is_dark { 0.24 } else { 0.12 };
                        r *= 1.0 - kiss_k;
                        g *= 1.0 - kiss_k;
                        b *= 1.0 - kiss_k;
                    }
                } else if let Some((mx, my)) = active_ptr {
                    let d_ptr = ((fx - mx) * (fx - mx) + (fy - my) * (fy - my)).sqrt() / ptr_r;
                    let spot = ((-d_ptr * d_ptr * 2.2).exp() * if is_dark { 0.14 } else { 0.18 }).clamp(0.0, 0.30);
                    r += (1.0 - r) * spot;
                    g += (1.0 - g) * spot;
                    b += (1.0 - b) * spot;
                }

                self.blend_pixel(px, py, Color { r, g, b, a: 1.0 }, cov);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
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
        let s = self.scale;
        self.fill_rect_shaped_px(x * s, y * s, w * s, h * s, radius * s, continuous, color);
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rect_shaped_px(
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
                        for chunk in self.pixels[row_start..row_end].as_chunks_mut::<4>().0 {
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
    #[allow(clippy::too_many_arguments)]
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
    #[allow(clippy::too_many_arguments)]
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

    #[allow(clippy::too_many_arguments)]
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
        let s = self.scale;
        let (x, y, w, h, radius, thickness) = (x * s, y * s, w * s, h * s, radius * s, thickness * s);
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

        let ext = (if continuous { radius * 1.5 } else { radius }).clamp(0.0, half_w.min(half_h));
        let pad_s = thickness + 1.5;
        let pad_c = ext + thickness + 1.5;
        let straight_y0 = (y + ext + 0.5).ceil() as i32;
        let straight_y1 = (y + h - ext - 1.5).floor() as i32;
        let band_y0 = (y + pad_s).ceil() as i32;
        let band_y1 = (y + h - pad_s).floor() as i32;
        let s_skip_l = ((x + pad_s).ceil() as i32).max(min_x);
        let s_skip_r = ((x + w - pad_s).floor() as i32).min(max_x);
        let c_skip_l = ((x + pad_c).ceil() as i32).max(min_x);
        let c_skip_r = ((x + w - pad_c).floor() as i32).min(max_x);

        for py in min_y..=max_y {
            let (skip_l, skip_r) = if py >= straight_y0 && py <= straight_y1 {
                (s_skip_l, s_skip_r)
            } else if py >= band_y0 && py <= band_y1 {
                (c_skip_l, c_skip_r)
            } else {
                (1, 0)
            };
            let py_rel = py as f32 + 0.5 - cy;
            if skip_l <= skip_r {
                for px in min_x..skip_l {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py_rel,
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
                for px in (skip_r + 1)..=max_x {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py_rel,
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
            } else {
                for px in min_x..=max_x {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py_rel,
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
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let (clip_x, clip_y, clip_w, clip_h, clip_radius) =
            (clip_x * s, clip_y * s, clip_w * s, clip_h * s, clip_radius * s);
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
        let ext = (if continuous { clip_radius * 1.5 } else { clip_radius }).clamp(0.0, half_w.min(half_h));
        let inner_x0 = (x.ceil() as i32).max((clip_x + 1.0).ceil() as i32).max(min_x);
        let inner_x1 = ((x + w).floor() as i32 - 1)
            .min((clip_x + clip_w - 1.0).floor() as i32)
            .min(max_x);
        let inner_y0 = (y.ceil() as i32).max((clip_y + 1.0).ceil() as i32);
        let inner_y1 = ((y + h).floor() as i32 - 1).min((clip_y + clip_h - 1.0).floor() as i32);
        let safe_x0 = ((clip_x + ext + 1.0).ceil() as i32).max(inner_x0);
        let safe_x1 = ((clip_x + clip_w - ext - 1.0).floor() as i32).min(inner_x1);
        let safe_y0 = (clip_y + ext + 1.0).ceil() as i32;
        let safe_y1 = (clip_y + clip_h - ext - 1.0).floor() as i32;
        let opaque = color.a >= 0.999;
        let solid_px = encode_argb8888(color);

        for py in min_y..=max_y {
            let py_f = py as f32 + 0.5;
            if py_f < y || py_f > y + h {
                continue;
            }
            let (fast_l, fast_r) = if py >= safe_y0 && py <= safe_y1 && py >= inner_y0 && py <= inner_y1 {
                (inner_x0, inner_x1)
            } else if py >= inner_y0 && py <= inner_y1 && safe_x0 <= safe_x1 {
                (safe_x0, safe_x1)
            } else {
                (1, 0)
            };

            if fast_l <= fast_r {
                for px in min_x..fast_l {
                    let px_f = px as f32 + 0.5;
                    if px_f >= x && px_f <= x + w {
                        let d = superellipse_box_sdf(px_f - cx, py_f - cy, half_w, half_h, clip_radius, continuous);
                        if d < 0.75 {
                            self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                        }
                    }
                }
                if opaque {
                    let row_start = ((py * self.width + fast_l) * 4) as usize;
                    let row_end = ((py * self.width + fast_r + 1) * 4) as usize;
                    if row_end <= self.pixels.len() {
                        for chunk in self.pixels[row_start..row_end].as_chunks_mut::<4>().0 {
                            chunk.copy_from_slice(&solid_px);
                        }
                    }
                } else {
                    for px in fast_l..=fast_r {
                        self.blend_pixel(px, py, color, 1.0);
                    }
                }
                for px in (fast_r + 1)..=max_x {
                    let px_f = px as f32 + 0.5;
                    if px_f >= x && px_f <= x + w {
                        let d = superellipse_box_sdf(px_f - cx, py_f - cy, half_w, half_h, clip_radius, continuous);
                        if d < 0.75 {
                            self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                        }
                    }
                }
            } else {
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
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_dual_pill_sdf(
        &mut self,
        bx0: f32,
        by0: f32,
        bx1: f32,
        by1: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        ox: f32,
        oy: f32,
        ow: f32,
        oh: f32,
        o_radius: f32,
        mode_exclude: Option<f32>,
        color: Color,
    ) {
        let s = self.scale;
        let (bx0, by0, bx1, by1) = (bx0 * s, by0 * s, bx1 * s, by1 * s);
        let (x, y, w, h, radius) = (x * s, y * s, w * s, h * s, radius * s);
        let (ox, oy, ow, oh, o_radius) = (ox * s, oy * s, ow * s, oh * s, o_radius * s);
        if w <= 0.0 || h <= 0.0 || ow <= 0.0 || oh <= 0.0 || color.a <= 0.001 {
            return;
        }
        let min_x = (bx0.floor() as i32 - 1).max(self.clip.0);
        let min_y = (by0.floor() as i32 - 1).max(self.clip.1);
        let max_x = (bx1.ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = (by1.ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let (hw, hh) = (w * 0.5, h * 0.5);
        let (cx, cy) = (x + hw, y + hh);
        let (ohw, ohh) = (ow * 0.5, oh * 0.5);
        let (ocx, ocy) = (ox + ohw, oy + ohh);

        for py in min_y..=max_y {
            let py_f = py as f32 + 0.5;
            for px in min_x..=max_x {
                let px_f = px as f32 + 0.5;
                let d_main = superellipse_box_sdf(px_f - cx, py_f - cy, hw, hh, radius, false);
                let main_cov = (0.75 - d_main).clamp(0.0, 1.0);
                if main_cov <= 0.0 {
                    continue;
                }
                let d_other = superellipse_box_sdf(px_f - ocx, py_f - ocy, ohw, ohh, o_radius, false);
                let other_cov = (0.75 - d_other).clamp(0.0, 1.0);
                let cov = if let Some(ex_alpha) = mode_exclude {
                    (main_cov * (1.0 - other_cov * ex_alpha.clamp(0.0, 1.0))).clamp(0.0, 1.0)
                } else {
                    main_cov.min(other_cov)
                };
                if cov > 0.004 {
                    self.blend_pixel(px, py, color, cov);
                }
            }
        }
    }

    /// Fills a rounded pill while punching out a second rounded pill silhouette (`exclusion cutout`).
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_excluding_pill(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        ex: f32,
        ey: f32,
        ew: f32,
        eh: f32,
        e_radius: f32,
        exclude_alpha: f32,
        color: Color,
    ) {
        self.fill_dual_pill_sdf(
            x,
            y,
            x + w,
            y + h,
            x,
            y,
            w,
            h,
            radius,
            ex,
            ey,
            ew,
            eh,
            e_radius,
            Some(exclude_alpha),
            color,
        );
    }

    /// Fills a rounded pill clipped strictly inside another rounded pill silhouette.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_pill_clipped_pill(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        cx: f32,
        cy: f32,
        cw: f32,
        ch: f32,
        c_radius: f32,
        color: Color,
    ) {
        self.fill_dual_pill_sdf(
            x.max(cx),
            y.max(cy),
            (x + w).min(cx + cw),
            (y + h).min(cy + ch),
            x,
            y,
            w,
            h,
            radius,
            cx,
            cy,
            cw,
            ch,
            c_radius,
            None,
            color,
        );
    }

    /// Draws an anti-aliased filled circle.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        let s = self.scale;
        self.fill_circle_px(cx * s, cy * s, radius * s, color);
    }

    fn fill_circle_px(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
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
        let s = self.scale;
        let (cx, cy, radius, thickness) = (cx * s, cy * s, radius * s, thickness * s);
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
    #[allow(clippy::too_many_arguments)]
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
    #[allow(clippy::too_many_arguments)]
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

    #[allow(clippy::too_many_arguments)]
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
        let s = self.scale;
        let (x, y, w, h, radius) = (x * s, y * s, w * s, h * s, radius * s);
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

        let ext = (if continuous { radius * 1.5 } else { radius }).clamp(0.0, half_w.min(half_h));
        let inner_x0 = (x + 1.0).ceil() as i32;
        let inner_x1 = (x + w - 1.0).floor() as i32;
        let inner_y0 = (y + 1.0).ceil() as i32;
        let inner_y1 = (y + h - 1.0).floor() as i32;
        let safe_x0 = ((x + ext + 1.0).ceil() as i32).max(min_x);
        let safe_x1 = ((x + w - ext - 1.0).floor() as i32).min(max_x);
        let safe_y0 = (y + ext + 1.0).ceil() as i32;
        let safe_y1 = (y + h - ext - 1.0).floor() as i32;

        for py in min_y..=max_y {
            let t = ((py as f32 + 0.5 - y) / h).clamp(0.0, 1.0);
            let col = Color {
                r: top_color.r + (bottom_color.r - top_color.r) * t,
                g: top_color.g + (bottom_color.g - top_color.g) * t,
                b: top_color.b + (bottom_color.b - top_color.b) * t,
                a: top_color.a + (bottom_color.a - top_color.a) * t,
            };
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
                        self.blend_pixel(px, py, col, (0.75 - d).clamp(0.0, 1.0));
                    }
                }
                if col.a >= 0.999 {
                    let solid_px = encode_argb8888(col);
                    let row_start = ((py * self.width + fast_l) * 4) as usize;
                    let row_end = ((py * self.width + fast_r + 1) * 4) as usize;
                    if row_end <= self.pixels.len() {
                        for chunk in self.pixels[row_start..row_end].as_chunks_mut::<4>().0 {
                            chunk.copy_from_slice(&solid_px);
                        }
                    }
                } else {
                    for px in fast_l..=fast_r {
                        self.blend_pixel(px, py, col, 1.0);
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
                        self.blend_pixel(px, py, col, (0.75 - d).clamp(0.0, 1.0));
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
                        let cov = (0.75 - d).clamp(0.0, 1.0);
                        self.blend_pixel(px, py, col, cov);
                    }
                }
            }
        }
    }

    /// Draws a frosted-glass circular control plate (used by default 22x22 window buttons).
    pub fn fill_glass_circle(&mut self, cx: f32, cy: f32, radius: f32, dark_mode: bool, hovered: bool, pressed: bool) {
        let s = self.scale;
        let (cx, cy, radius) = (cx * s, cy * s, radius * s);
        if radius <= 0.0 {
            return;
        }
        if !dark_mode {
            self.fill_circle_px(cx, cy + radius * 0.12, radius + 0.5 * s, Color::from_rgba8(0, 0, 0, 10));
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
                        0.26 * (1.0 - (v - 0.5).abs() * 0.5)
                    } else {
                        0.05 + 0.09 * (1.0 - (v * 2.0 - 1.0).abs())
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
        let s = self.scale;
        self.draw_line_px(x0 * s, y0 * s, x1 * s, y1 * s, thickness * s, color);
    }

    fn draw_line_px(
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
        let s = self.scale;
        let p0 = (p0.0 * s, p0.1 * s);
        let p1 = (p1.0 * s, p1.1 * s);
        let p2 = (p2.0 * s, p2.1 * s);
        let min_x = p0.0.min(p1.0).min(p2.0).floor().max(self.clip.0 as f32) as i32;
        let min_y = p0.1.min(p1.1).min(p2.1).floor().max(self.clip.1 as f32) as i32;
        let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(self.clip.2 - 1);
        let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(self.clip.3 - 1);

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

    /// Draws an anti-aliased arrow from `(x0, y0)` to `(x1, y1)` with a sharp triangular head.
    pub fn draw_arrow(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: Color,
    ) {
        let s = self.scale;
        let (x0, y0, x1, y1, thickness) = (x0 * s, y0 * s, x1 * s, y1 * s, thickness * s);
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1.0 || color.a <= 0.001 {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        let nx = -uy;
        let ny = ux;
        let head_len = (thickness * 3.8).clamp(9.0 * s, len * 0.45);
        let head_half_w = head_len * 0.56;
        let shaft_end_x = x1 - ux * (head_len * 0.65);
        let shaft_end_y = y1 - uy * (head_len * 0.65);
        self.draw_line_px(x0, y0, shaft_end_x, shaft_end_y, thickness, color);

        let tip = (x1, y1);
        let base_c = (x1 - ux * head_len, y1 - uy * head_len);
        let p_l = (base_c.0 + nx * head_half_w, base_c.1 + ny * head_half_w);
        let p_r = (base_c.0 - nx * head_half_w, base_c.1 - ny * head_half_w);
        let min_x = (tip.0.min(p_l.0).min(p_r.0).floor() as i32 - 1).max(self.clip.0);
        let min_y = (tip.1.min(p_l.1).min(p_r.1).floor() as i32 - 1).max(self.clip.1);
        let max_x = (tip.0.max(p_l.0).max(p_r.0).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = (tip.1.max(p_l.1).max(p_r.1).ceil() as i32 + 1).min(self.clip.3 - 1);
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let d = sd_triangle((px as f32 + 0.5, py as f32 + 0.5), tip, p_l, p_r);
                if d < 0.75 {
                    self.blend_pixel(px, py, color, (0.75 - d).clamp(0.0, 1.0));
                }
            }
        }
    }

    /// Applies two-pass separable blur in-place inside `(x, y, w, h)` for privacy redaction.
    pub fn box_blur_region(&mut self, x: f32, y: f32, w: f32, h: f32, radius: usize) {
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let radius = if radius == 0 {
            0
        } else {
            ((radius as f32) * s).round().max(1.0) as usize
        };
        if w <= 0.0 || h <= 0.0 || radius == 0 || self.width <= 0 || self.height <= 0 {
            return;
        }
        let x0 = (x.floor() as i32).max(self.clip.0).max(0);
        let y0 = (y.floor() as i32).max(self.clip.1).max(0);
        let x1 = ((x + w).ceil() as i32).min(self.clip.2).min(self.width);
        let y1 = ((y + h).ceil() as i32).min(self.clip.3).min(self.height);
        let rw = (x1 - x0).max(0) as usize;
        let rh = (y1 - y0).max(0) as usize;
        if rw == 0 || rh == 0 {
            return;
        }
        let mut rgb = vec![0.0_f32; rw * rh * 3];
        for row in 0..rh {
            let py = y0 + row as i32;
            for col in 0..rw {
                let px = x0 + col as i32;
                let s = ((py * self.width + px) * 4) as usize;
                let d = (row * rw + col) * 3;
                rgb[d] = self.pixels[s + 2] as f32 / 255.0;
                rgb[d + 1] = self.pixels[s + 1] as f32 / 255.0;
                rgb[d + 2] = self.pixels[s] as f32 / 255.0;
            }
        }
        box_blur_rgb_separable(&mut rgb, rw, rh, radius);
        box_blur_rgb_separable(&mut rgb, rw, rh, radius);
        for row in 0..rh {
            let py = y0 + row as i32;
            for col in 0..rw {
                let px = x0 + col as i32;
                let s = (row * rw + col) * 3;
                let d = ((py * self.width + px) * 4) as usize;
                self.pixels[d] = to_u8(rgb[s + 2]);
                self.pixels[d + 1] = to_u8(rgb[s + 1]);
                self.pixels[d + 2] = to_u8(rgb[s]);
            }
        }
    }

    /// Pixelates `(x, y, w, h)` using `block_size x block_size` mosaic tiles.
    pub fn pixelate_region(&mut self, x: f32, y: f32, w: f32, h: f32, block_size: i32) {
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let bs = ((block_size as f32) * s).round().max(2.0) as i32;
        let x0 = (x.floor() as i32).max(self.clip.0).max(0);
        let y0 = (y.floor() as i32).max(self.clip.1).max(0);
        let x1 = ((x + w).ceil() as i32).min(self.clip.2).min(self.width);
        let y1 = ((y + h).ceil() as i32).min(self.clip.3).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let mut by = y0;
        while by < y1 {
            let be_y = (by + bs).min(y1);
            let mut bx = x0;
            while bx < x1 {
                let be_x = (bx + bs).min(x1);
                let (mut sr, mut sg, mut sb, mut sa, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for py in by..be_y {
                    for px in bx..be_x {
                        let i = ((py * self.width + px) * 4) as usize;
                        sb += self.pixels[i] as u32;
                        sg += self.pixels[i + 1] as u32;
                        sr += self.pixels[i + 2] as u32;
                        sa += self.pixels[i + 3] as u32;
                        n += 1;
                    }
                }
                if let Some(cnt) = std::num::NonZeroU32::new(n) {
                    let cnt = cnt.get();
                    let (b, g, r, a) = (
                        (sb / cnt) as u8,
                        (sg / cnt) as u8,
                        (sr / cnt) as u8,
                        (sa / cnt) as u8,
                    );
                    for py in by..be_y {
                        for px in bx..be_x {
                            let i = ((py * self.width + px) * 4) as usize;
                            self.pixels[i] = b;
                            self.pixels[i + 1] = g;
                            self.pixels[i + 2] = r;
                            self.pixels[i + 3] = a;
                        }
                    }
                }
                bx += bs;
            }
            by += bs;
        }
    }

    /// Draws a solid unified rounded battery capsule with level fill, terminal nub,
    /// and a crisp transparent-cutout diagonal charging bolt.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_battery_glyph(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill_ratio: f32,
        charging_bolt: bool,
        shell_col: Color,
        track_col: Color,
        fill_col: Color,
    ) {
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        if w <= 2.0 * s || h <= 2.0 * s {
            return;
        }
        let half_w = w * 0.5;
        let half_h = h * 0.5;
        let cx = x + half_w;
        let cy = y + half_h;
        let rad = (h * 0.30).clamp(1.8 * s, half_h);

        let tip_gap = (w * 0.042).clamp(0.65 * s, 1.1 * s);
        let tip_w = (w * 0.068).clamp(1.1 * s, 1.8 * s);
        let tip_h = (h * 0.36).clamp(3.2 * s, 5.2 * s);
        let tip_cx = x + w + tip_gap + tip_w * 0.5;

        let ratio = fill_ratio.clamp(0.0, 1.0);
        let fill_w = if ratio <= 0.001 {
            0.0
        } else if ratio >= 0.99 {
            w
        } else {
            (w * ratio).clamp((h * 0.34).min(w), w)
        };
        let fill_x1 = x + fill_w;

        let gap = (h * 0.135).clamp(1.25 * s, 1.85 * s);
        let p_top = (cx + h * 0.13, cy - h * 0.54);
        let p_left = (cx - h * 0.31, cy + h * 0.05);
        let p_mid_r = (cx + h * 0.03, cy + h * 0.05);
        let p_bot = (cx - h * 0.13, cy + h * 0.54);
        let p_right = (cx + h * 0.31, cy - h * 0.05);
        let p_mid_l = (cx - h * 0.03, cy - h * 0.05);

        let pad_v = if charging_bolt { h * 0.62 + 1.5 * s } else { 1.5 * s };
        let min_x = (x.floor() as i32 - 1).max(self.clip.0);
        let max_x = ((x + w + tip_gap + tip_w).ceil() as i32 + 1).min(self.clip.2 - 1);
        let min_y = ((cy - half_h.max(pad_v)).floor() as i32 - 1).max(self.clip.1);
        let max_y = ((cy + half_h.max(pad_v)).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        for py in min_y..=max_y {
            let py_f = py as f32 + 0.5;
            for px in min_x..=max_x {
                let px_f = px as f32 + 0.5;
                let (d_bolt, cut_mask) = if charging_bolt {
                    let d = sd_triangle((px_f, py_f), p_top, p_left, p_mid_r)
                        .min(sd_triangle((px_f, py_f), p_bot, p_right, p_mid_l));
                    let mask = ((d - gap + 0.45) / 0.9).clamp(0.0, 1.0);
                    (d, mask)
                } else {
                    (1e6_f32, 1.0_f32)
                };

                if cut_mask > 0.001 {
                    let d_outer = superellipse_box_sdf(px_f - cx, py_f - cy, half_w, half_h, rad, false);
                    let body_cov = (0.65 - d_outer).clamp(0.0, 1.0) * cut_mask;
                    if body_cov > 0.002 {
                        let bar_frac = if fill_w <= 0.0 {
                            0.0
                        } else {
                            (fill_x1 - px_f + 0.5).clamp(0.0, 1.0)
                        };
                        let col = Color {
                            r: track_col.r * (1.0 - bar_frac) + fill_col.r * bar_frac,
                            g: track_col.g * (1.0 - bar_frac) + fill_col.g * bar_frac,
                            b: track_col.b * (1.0 - bar_frac) + fill_col.b * bar_frac,
                            a: track_col.a * (1.0 - bar_frac) + fill_col.a * bar_frac,
                        };
                        self.blend_pixel(px, py, col, body_cov);
                    }

                    let d_tip = superellipse_box_sdf(
                        px_f - tip_cx,
                        py_f - cy,
                        tip_w * 0.5,
                        tip_h * 0.5,
                        tip_w * 0.5,
                        false,
                    );
                    let tip_cov = (0.65 - d_tip).clamp(0.0, 1.0) * cut_mask;
                    if tip_cov > 0.002 {
                        self.blend_pixel(px, py, shell_col, tip_cov);
                    }
                }

                if charging_bolt {
                    let bolt_cov = (0.65 - d_bolt).clamp(0.0, 1.0);
                    if bolt_cov > 0.002 {
                        self.blend_pixel(px, py, fill_col, bolt_cov);
                    }
                }
            }
        }
    }

    /// Blits a premultiplied ARGB8888 (`[B, G, R, A]`) image buffer onto this canvas with `opacity`.
    pub fn blit_premul_bgra(&mut self, dx: f32, dy: f32, dw: f32, dh: f32, img: &PremulImage, opacity: f32) {
        let s = self.scale;
        let (dx, dy, dw, dh) = (dx * s, dy * s, dw * s, dh * s);
        if img.width <= 0 || img.height <= 0 || dw <= 0.0 || dh <= 0.0 || opacity <= 0.001 {
            return;
        }
        let min_x = (dx.floor() as i32).max(self.clip.0).max(0);
        let min_y = (dy.floor() as i32).max(self.clip.1).max(0);
        let max_x = ((dx + dw).ceil() as i32).min(self.clip.2).min(self.width);
        let max_y = ((dy + dh).ceil() as i32).min(self.clip.3).min(self.height);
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
            let y0 = oy.max(self.clip.1).max(0);
            let y1 = (oy + img.height).min(self.clip.3).min(self.height);
            let x0 = ox.max(self.clip.0).max(0);
            let x1 = (ox + img.width).min(self.clip.2).min(self.width);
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

        let max_x_src = (img.width - 1) as f32;
        let max_y_src = (img.height - 1) as f32;
        let img_w = img.width as usize;
        let img_h = img.height as usize;
        for py in min_y..max_y {
            let v = (((py as f32 + 0.5) - dy) / dh * img.height as f32 - 0.5).clamp(0.0, max_y_src);
            let y0 = (v.floor() as usize).min(img_h - 1);
            let y1 = (y0 + 1).min(img_h - 1);
            let fy = v - y0 as f32;
            let row0 = y0 * img_w;
            let row1 = y1 * img_w;
            for px in min_x..max_x {
                let u = (((px as f32 + 0.5) - dx) / dw * img.width as f32 - 0.5).clamp(0.0, max_x_src);
                let x0 = (u.floor() as usize).min(img_w - 1);
                let x1 = (x0 + 1).min(img_w - 1);
                let fx = u - x0 as f32;
                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;
                let i00 = (row0 + x0) * 4;
                let i10 = (row0 + x1) * 4;
                let i01 = (row1 + x0) * 4;
                let i11 = (row1 + x1) * 4;

                let sb = (img.data[i00] as f32 * w00
                    + img.data[i10] as f32 * w10
                    + img.data[i01] as f32 * w01
                    + img.data[i11] as f32 * w11)
                    / 255.0;
                let sg = (img.data[i00 + 1] as f32 * w00
                    + img.data[i10 + 1] as f32 * w10
                    + img.data[i01 + 1] as f32 * w01
                    + img.data[i11 + 1] as f32 * w11)
                    / 255.0;
                let sr = (img.data[i00 + 2] as f32 * w00
                    + img.data[i10 + 2] as f32 * w10
                    + img.data[i01 + 2] as f32 * w01
                    + img.data[i11 + 2] as f32 * w11)
                    / 255.0;
                let sa = ((img.data[i00 + 3] as f32 * w00
                    + img.data[i10 + 3] as f32 * w10
                    + img.data[i01 + 3] as f32 * w01
                    + img.data[i11 + 3] as f32 * w11)
                    / 255.0)
                    * opacity;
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
    #[allow(clippy::too_many_arguments)]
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
        let s = self.scale;
        let (cx, cy, radius) = (cx * s, cy * s, radius * s);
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
    #[allow(clippy::too_many_arguments)]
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
        let s = self.scale;
        let (x, y, w, h, radius) = (x * s, y * s, w * s, h * s, radius * s);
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

    /// Draws a soft multi-step rounded shadow behind an elevated card or window in a single composite pass.
    pub fn draw_shadow(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, spread: i32) {
        self.draw_soft_shadow(x, y, w, h, radius, spread, 2.0, 0.035);
    }

    /// Draws a configurable multi-step rounded shadow with custom vertical offset and per-step opacity.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_soft_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        spread: i32,
        offset_y: f32,
        step_alpha: f32,
    ) {
        if spread <= 0 || w <= 0.0 || h <= 0.0 || step_alpha <= 0.0 {
            return;
        }
        let s = self.scale;
        let (x, y, w, h, radius, offset_y) =
            (x * s, y * s, w * s, h * s, radius * s, offset_y * s);
        let s_f = (spread as f32) * s;
        let cy = y + offset_y + h * 0.5;
        let cx = x + w * 0.5;
        let half_w = w * 0.5;
        let half_h = h * 0.5;

        let min_x = ((x - s_f).floor() as i32 - 1).max(self.clip.0);
        let min_y = ((y + offset_y - s_f).floor() as i32 - 1).max(self.clip.1);
        let max_x = ((x + w + s_f).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((y + offset_y + h + s_f).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let black = Color::from_rgba8(0, 0, 0, 255);
        let mut inside_rem = 1.0_f32;
        for i in 1..=spread {
            let a = step_alpha * (1.0 - (i as f32 / (s_f + 1.0)));
            inside_rem *= 1.0 - a;
        }
        let full_inside_alpha = 1.0 - inside_rem;

        let mut lut = Vec::with_capacity((spread as usize + 2) * 4 + 1);
        let max_lut_idx = (spread as usize + 2) * 4;
        for idx in 0..=max_lut_idx {
            let d = -1.0 + (idx as f32) * 0.25;
            let mut rem = 1.0_f32;
            for i in 1..=spread {
                let expand = i as f32;
                let a = step_alpha * (1.0 - (expand / (s_f + 1.0)));
                let dist = d - expand;
                if dist < 0.75 {
                    let cov = (0.75 - dist).clamp(0.0, 1.0);
                    rem *= 1.0 - (a * cov);
                }
            }
            lut.push(1.0 - rem);
        }
        let max_d = s_f + 0.75;
        let lut_last = (lut.len() - 1) as f32;

        let max_ext = (radius * 1.5).clamp(0.0, half_w.min(half_h));
        let inner_x0 = ((x + 1.0).ceil() as i32).max(min_x);
        let inner_x1 = ((x + w - 1.0).floor() as i32).min(max_x);
        let inner_y0 = (y + offset_y + 1.0).ceil() as i32;
        let inner_y1 = (y + offset_y + h - 1.0).floor() as i32;
        let safe_x0 = ((x + max_ext + 1.0).ceil() as i32).max(min_x);
        let safe_x1 = ((x + w - max_ext - 1.0).floor() as i32).min(max_x);
        let safe_y0 = (y + offset_y + max_ext + 1.0).ceil() as i32;
        let safe_y1 = (y + offset_y + h - max_ext - 1.0).floor() as i32;

        let blend_shadow_px = |this: &mut Self, px: i32, py: i32| {
            let rx = (px as f32 + 0.5) - cx;
            let ry = (py as f32 + 0.5) - cy;
            let d0 = superellipse_box_sdf(rx, ry, half_w, half_h, radius, true);
            if d0 >= max_d {
                return;
            }
            let alpha = if d0 <= -1.0 {
                full_inside_alpha
            } else {
                let pos = ((d0 + 1.0) * 4.0).clamp(0.0, lut_last);
                let i0 = (pos.floor() as usize).min(lut.len() - 2);
                let frac = (pos - i0 as f32).clamp(0.0, 1.0);
                lut[i0] + (lut[i0 + 1] - lut[i0]) * frac
            };
            if alpha > 0.001 {
                this.blend_pixel(px, py, black, alpha);
            }
        };

        for py in min_y..=max_y {
            let row_mid = py >= safe_y0 && py <= safe_y1;
            let row_inside_y = py >= inner_y0 && py <= inner_y1;
            let (fast_l, fast_r) = if row_mid {
                (inner_x0, inner_x1)
            } else if row_inside_y && safe_x0 <= safe_x1 {
                (safe_x0, safe_x1)
            } else {
                (1, 0)
            };
            if fast_l <= fast_r {
                for px in min_x..fast_l {
                    blend_shadow_px(self, px, py);
                }
                for px in fast_l..=fast_r {
                    self.blend_pixel(px, py, black, full_inside_alpha);
                }
                for px in (fast_r + 1)..=max_x {
                    blend_shadow_px(self, px, py);
                }
            } else {
                for px in min_x..=max_x {
                    blend_shadow_px(self, px, py);
                }
            }
        }
    }

    /// Draws a soft external drop shadow around a capsule/rounded-pill without darkening its transparent interior.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_outer_pill_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        spread: i32,
        offset_y: f32,
        peak_alpha: f32,
        clear_interior: bool,
    ) {
        if spread <= 0 || w <= 0.0 || h <= 0.0 || peak_alpha <= 0.001 {
            return;
        }
        let s = self.scale;
        let (x, y, w, h, radius, offset_y) =
            (x * s, y * s, w * s, h * s, radius * s, offset_y * s);
        let s_f = (spread as f32) * s;
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let sh_cy = cy + offset_y;
        let half_w = w * 0.5;
        let half_h = h * 0.5;

        let min_x = ((x - s_f).floor() as i32 - 1).max(self.clip.0);
        let min_y = ((y + offset_y.min(0.0) - s_f).floor() as i32 - 1).max(self.clip.1);
        let max_x = ((x + w + s_f).ceil() as i32 + 1).min(self.clip.2 - 1);
        let max_y = ((y + offset_y.max(0.0) + h + s_f).ceil() as i32 + 1).min(self.clip.3 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let black = Color::from_rgba8(0, 0, 0, 255);
        let cont = radius < half_w.min(half_h) - 0.5;
        for py in min_y..=max_y {
            let p_y = py as f32 + 0.5;
            for px in min_x..=max_x {
                let p_x = px as f32 + 0.5;
                let d_self = superellipse_box_sdf(p_x - cx, p_y - cy, half_w, half_h, radius, cont);
                if clear_interior {
                    if d_self <= -0.5 {
                        continue;
                    }
                } else if d_self <= -1.5 {
                    continue;
                }
                let d_sh = superellipse_box_sdf(p_x - cx, p_y - sh_cy, half_w, half_h, radius, cont);
                if d_sh >= s_f {
                    continue;
                }
                let t = (1.0 - d_sh.max(0.0) / s_f).clamp(0.0, 1.0);
                let mask = if clear_interior {
                    (d_self + 0.5).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let alpha = peak_alpha * (t * t) * mask;
                if alpha > 0.002 {
                    self.blend_pixel(px, py, black, alpha);
                }
            }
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
    #[allow(clippy::too_many_arguments)]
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

    #[allow(clippy::too_many_arguments)]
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
        let s = self.scale;
        let x = x * s;
        let baseline_y = baseline_y * s;
        let px_size = px_size * s;
        let tnum_w = if tabular_digits {
            fonts.tabular_digit_width(px_size, weight_kind)
        } else {
            0.0
        };
        let mut cursor_x = x;
        for ch in text.chars() {
            let Some(glyph) = fonts.rasterize(ch, px_size, weight_kind).cloned() else {
                if !ch.is_whitespace() {
                    self.fill_rect_shaped_px(
                        cursor_x,
                        baseline_y - px_size * 0.75,
                        px_size * 0.45,
                        px_size * 0.75,
                        1.0 * s,
                        false,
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
fn sd_triangle(p: (f32, f32), p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let e0 = (p1.0 - p0.0, p1.1 - p0.1);
    let e1 = (p2.0 - p1.0, p2.1 - p1.1);
    let e2 = (p0.0 - p2.0, p0.1 - p2.1);
    let v0 = (p.0 - p0.0, p.1 - p0.1);
    let v1 = (p.0 - p1.0, p.1 - p1.1);
    let v2 = (p.0 - p2.0, p.1 - p2.1);
    let dot2 = |a: (f32, f32), b: (f32, f32)| a.0 * b.0 + a.1 * b.1;
    let clamp01 = |t: f32| t.clamp(0.0, 1.0);
    let pq0 = {
        let t = clamp01(dot2(v0, e0) / dot2(e0, e0).max(1e-6));
        (v0.0 - e0.0 * t, v0.1 - e0.1 * t)
    };
    let pq1 = {
        let t = clamp01(dot2(v1, e1) / dot2(e1, e1).max(1e-6));
        (v1.0 - e1.0 * t, v1.1 - e1.1 * t)
    };
    let pq2 = {
        let t = clamp01(dot2(v2, e2) / dot2(e2, e2).max(1e-6));
        (v2.0 - e2.0 * t, v2.1 - e2.1 * t)
    };
    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (dot2(pq0, pq0), s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (dot2(pq1, pq1), s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (dot2(pq2, pq2), s * (v2.0 * e2.1 - v2.1 * e2.0));
    -d0.0.min(d1.0).min(d2.0).sqrt() * d0.1.min(d1.1).min(d2.1).signum()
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
fn box_blur_rgb_separable(buf: &mut [f32], w: usize, h: usize, radius: usize) {
    if radius == 0 || w == 0 || h == 0 {
        return;
    }
    let mut tmp = vec![0.0_f32; buf.len()];
    let denom = (radius * 2 + 1) as f32;
    let r_i = radius as isize;
    let w_i = w as isize;
    let h_i = h as isize;

    for y in 0..h {
        let row = y * w * 3;
        let (mut sr, mut sg, mut sb) = (0.0_f32, 0.0_f32, 0.0_f32);
        for k in -r_i..=r_i {
            let xk = k.clamp(0, w_i - 1) as usize;
            let i = row + xk * 3;
            sr += buf[i];
            sg += buf[i + 1];
            sb += buf[i + 2];
        }
        for x in 0..w {
            let d = row + x * 3;
            tmp[d] = sr / denom;
            tmp[d + 1] = sg / denom;
            tmp[d + 2] = sb / denom;
            let rem_x = (x as isize - r_i).clamp(0, w_i - 1) as usize;
            let add_x = (x as isize + r_i + 1).clamp(0, w_i - 1) as usize;
            let ir = row + rem_x * 3;
            let ia = row + add_x * 3;
            sr += buf[ia] - buf[ir];
            sg += buf[ia + 1] - buf[ir + 1];
            sb += buf[ia + 2] - buf[ir + 2];
        }
    }

    for x in 0..w {
        let (mut sr, mut sg, mut sb) = (0.0_f32, 0.0_f32, 0.0_f32);
        for k in -r_i..=r_i {
            let yk = k.clamp(0, h_i - 1) as usize;
            let i = (yk * w + x) * 3;
            sr += tmp[i];
            sg += tmp[i + 1];
            sb += tmp[i + 2];
        }
        for y in 0..h {
            let d = (y * w + x) * 3;
            buf[d] = sr / denom;
            buf[d + 1] = sg / denom;
            buf[d + 2] = sb / denom;
            let rem_y = (y as isize - r_i).clamp(0, h_i - 1) as usize;
            let add_y = (y as isize + r_i + 1).clamp(0, h_i - 1) as usize;
            let ir = (rem_y * w + x) * 3;
            let ia = (add_y * w + x) * 3;
            sr += tmp[ia] - tmp[ir];
            sg += tmp[ia + 1] - tmp[ir + 1];
            sb += tmp[ia + 2] - tmp[ir + 2];
        }
    }
}

#[inline]
fn sample_snap_rgb(buf: &[f32], w: usize, h: usize, lx: f32, ly: f32) -> (f32, f32, f32) {
    let px = ((lx - 0.5).round() as isize).clamp(0, w as isize - 1) as usize;
    let py = ((ly - 0.5).round() as isize).clamp(0, h as isize - 1) as usize;
    let idx = (py * w + px) * 3;
    (buf[idx], buf[idx + 1], buf[idx + 2])
}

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

    #[test]
    fn stroke_rect_with_interior_skip_matches_full_sdf_scan() {
        let (w, h) = (96, 80);
        let col = Color::from_rgba8(240, 120, 40, 200);
        for continuous in [false, true] {
            let mut opt_buf = vec![20u8; (w * h * 4) as usize];
            let mut ref_buf = vec![20u8; (w * h * 4) as usize];
            {
                let mut opt = Canvas::new(w, h, &mut opt_buf);
                opt.stroke_rect_shaped(8.0, 6.0, 80.0, 68.0, 14.0, 2.0, continuous, col);
            }
            {
                let mut ref_c = Canvas::new(w, h, &mut ref_buf);
                let (x, y, rw, rh, rad, thick) = (8.0_f32, 6.0_f32, 80.0_f32, 68.0_f32, 14.0_f32, 2.0_f32);
                let hw = rw * 0.5;
                let hh = rh * 0.5;
                let cx = x + hw;
                let cy = y + hh;
                for py in 5..=75 {
                    for px in 7..=89 {
                        let d = superellipse_box_sdf(
                            px as f32 + 0.5 - cx,
                            py as f32 + 0.5 - cy,
                            hw,
                            hh,
                            rad,
                            continuous,
                        );
                        let outer = (0.75 - d).clamp(0.0, 1.0);
                        let inner = (0.75 - (d + thick)).clamp(0.0, 1.0);
                        let cov = (outer - inner).clamp(0.0, 1.0);
                        if cov > 0.001 {
                            ref_c.blend_pixel(px, py, col, cov);
                        }
                    }
                }
            }
            assert_eq!(opt_buf, ref_buf, "continuous={continuous}");
        }
    }

    #[test]
    fn fill_continuous_gradient_matches_full_sdf_scan() {
        let (w, h) = (84, 72);
        let top = Color::from_rgb_hex(0x4D94FF);
        let bot = Color::from_rgb_hex(0x2563EB);
        let mut opt_buf = vec![0u8; (w * h * 4) as usize];
        let mut ref_buf = vec![0u8; (w * h * 4) as usize];
        {
            let mut opt = Canvas::new(w, h, &mut opt_buf);
            opt.fill_continuous_gradient(6.0, 6.0, 72.0, 60.0, 12.0, top, bot);
        }
        {
            let mut ref_c = Canvas::new(w, h, &mut ref_buf);
            let (x, y, rw, rh, rad) = (6.0_f32, 6.0_f32, 72.0_f32, 60.0_f32, 12.0_f32);
            let hw = rw * 0.5;
            let hh = rh * 0.5;
            let cx = x + hw;
            let cy = y + hh;
            for py in 5..=67 {
                let t = ((py as f32 + 0.5 - y) / rh).clamp(0.0, 1.0);
                let col = Color {
                    r: top.r + (bot.r - top.r) * t,
                    g: top.g + (bot.g - top.g) * t,
                    b: top.b + (bot.b - top.b) * t,
                    a: top.a + (bot.a - top.a) * t,
                };
                for px in 5..=79 {
                    let d = superellipse_box_sdf(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        hw,
                        hh,
                        rad,
                        true,
                    );
                    if d < 0.75 {
                        let cov = (0.75 - d).clamp(0.0, 1.0);
                        ref_c.blend_pixel(px, py, col, cov);
                    }
                }
            }
        }
        assert_eq!(opt_buf, ref_buf);
    }

    #[test]
    fn draw_shadow_single_pass_matches_multipass_alpha() {
        let (w, h) = (90, 90);
        let mut opt_buf = vec![240u8; (w * h * 4) as usize];
        let mut ref_buf = vec![240u8; (w * h * 4) as usize];
        {
            let mut opt = Canvas::new(w, h, &mut opt_buf);
            opt.draw_shadow(20.0, 20.0, 50.0, 46.0, 10.0, 8);
        }
        {
            let mut ref_c = Canvas::new(w, h, &mut ref_buf);
            for i in 1..=8 {
                let expand = i as f32;
                let alpha = 0.035 * (1.0 - (expand / 9.0));
                ref_c.fill_continuous_rect(
                    20.0 - expand,
                    20.0 - expand + 2.0,
                    50.0 + expand * 2.0,
                    46.0 + expand * 2.0,
                    10.0 + expand,
                    Color::from_rgba8(0, 0, 0, 255).with_alpha(alpha),
                );
            }
        }
        for (idx, (&a, &b)) in opt_buf.iter().zip(ref_buf.iter()).enumerate() {
            assert!(
                a.abs_diff(b) <= 4,
                "byte mismatch at {idx}: opt={a} ref={b}"
            );
        }
    }

    #[test]
    fn clip_to_window_shape_clears_outer_corners_and_preserves_interior() {
        let (w, h) = (120, 80);
        let mut buf = vec![255u8; (w * h * 4) as usize];
        {
            let mut canvas = Canvas::new(w, h, &mut buf);
            canvas.clip_to_window_shape(16.0, true);
        }
        let px_at = |x: i32, y: i32| -> [u8; 4] {
            let idx = ((y * w + x) * 4) as usize;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };
        assert_eq!(px_at(0, 0), [0, 0, 0, 0]);
        assert_eq!(px_at(w - 1, 0), [0, 0, 0, 0]);
        assert_eq!(px_at(0, h - 1), [0, 0, 0, 0]);
        assert_eq!(px_at(w - 1, h - 1), [0, 0, 0, 0]);
        assert_eq!(px_at(60, 40)[3], 255);

        let mut shaped = vec![0u8; (w * h * 4) as usize];
        let before;
        {
            let mut canvas = Canvas::new(w, h, &mut shaped);
            canvas.fill_continuous_rect(0.0, 0.0, w as f32, h as f32, 16.0, Color::from_rgb_hex(0xFFFFFF));
            before = canvas.pixels.to_vec();
            canvas.clip_to_window_shape(16.0, true);
        }
        assert_eq!(shaped, before);
    }

    #[test]
    fn fill_glass_surface_blurs_refracts_and_respects_bounds() {
        let (w, h) = (120, 80);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        {
            let mut canvas = Canvas::new(w, h, &mut buf);
            canvas.fill_rounded_rect(0.0, 0.0, 60.0, 80.0, 0.0, Color::from_rgb_hex(0x000000));
            canvas.fill_rounded_rect(60.0, 0.0, 60.0, 80.0, 0.0, Color::from_rgb_hex(0xFFFFFF));
            canvas.fill_glass_surface(
                20.0,
                14.0,
                80.0,
                52.0,
                18.0,
                true,
                Color::from_rgba8(245, 248, 252, 96),
                false,
                0.70,
                Some((60.0, 40.0)),
            );
        }
        let px_at = |x: i32, y: i32| -> [u8; 4] {
            let idx = ((y * w + x) * 4) as usize;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };
        assert_eq!(px_at(2, 2), [0, 0, 0, 255]);
        assert_eq!(px_at(w - 2, h - 2), [255, 255, 255, 255]);
        let mid_seam = px_at(58, 40);
        assert!(mid_seam[0] > 15 && mid_seam[0] < 245, "expected blurred glass at seam, got {mid_seam:?}");
    }

    #[test]
    fn elide_text_handles_fitting_overflowing_and_unicode() {
        let mut fonts = FontCache {
            font: None,
            display_font: None,
            display_loaded: true,
            bold_font: None,
            bold_loaded: true,
            mono_font: None,
            mono_loaded: true,
            glyphs: HashMap::new(),
            tabular_digit_advance: HashMap::new(),
        };
        assert_eq!(fonts.elide_text("Привет", 200.0, 14.0, false), "Привет");
        let elided = fonts.elide_text("ОченьДлинноеНазваниеОкна", 40.0, 14.0, true);
        assert!(elided.ends_with('…'));
        assert!(elided.chars().count() < "ОченьДлинноеНазваниеОкна".chars().count());
    }

    #[test]
    fn battery_glyph_renders_cutout_gap_around_bolt_and_proportional_fill() {
        let mut full_bolt = vec![0u8; 40 * 24 * 4];
        {
            let mut c = Canvas::new(40, 24, &mut full_bolt);
            let white = Color::from_rgb_hex(0xFFFFFF);
            c.draw_battery_glyph(8.0, 6.0, 22.0, 11.5, 1.0, true, white.with_alpha(0.55), white.with_alpha(0.15), white);
        }
        let px_a = |buf: &[u8], x: i32, y: i32| buf[((y * 40 + x) * 4 + 3) as usize];
        // Left & right interior pill + top/bottom edge remain solid opaque white with zero inner gap
        assert!(px_a(&full_bolt, 12, 12) > 200);
        assert!(px_a(&full_bolt, 12, 7) > 220, "100% capsule must be solid right to top edge");
        assert!(px_a(&full_bolt, 26, 12) > 200);
        // Center bolt body has high opacity while top/bottom cutout notch nearby drops alpha cleanly
        assert!(px_a(&full_bolt, 19, 12) > 150);
        let notch_row = (16..24).map(|x| px_a(&full_bolt, x, 6)).min().unwrap();
        assert!(notch_row < 60, "expected cutout gap along top rim around bolt, got min alpha {notch_row}");

        let mut partial = vec![0u8; 40 * 24 * 4];
        {
            let mut c = Canvas::new(40, 24, &mut partial);
            let white = Color::from_rgb_hex(0xFFFFFF);
            c.draw_battery_glyph(8.0, 6.0, 22.0, 11.5, 0.3, false, white.with_alpha(0.55), white.with_alpha(0.36), white);
        }
        assert!(px_a(&partial, 12, 12) > 200, "left filled part should be opaque");
        assert!(px_a(&partial, 26, 12) < 120, "right unfilled track should stay translucent");
    }

    #[test]
    fn arrow_and_redaction_helpers_modify_expected_pixels() {
        let mut buf = vec![0u8; 48 * 48 * 4];
        {
            let mut c = Canvas::new(48, 48, &mut buf);
            c.fill_rounded_rect(0.0, 0.0, 24.0, 48.0, 0.0, Color::from_rgb_hex(0x000000));
            c.fill_rounded_rect(24.0, 0.0, 24.0, 48.0, 0.0, Color::from_rgb_hex(0xFFFFFF));
            c.box_blur_region(16.0, 12.0, 16.0, 24.0, 3);
            c.pixelate_region(18.0, 36.0, 12.0, 10.0, 6);
            c.draw_arrow(6.0, 6.0, 42.0, 6.0, 2.5, Color::from_rgb_hex(0xFF3B30));
        }
        // Blurred seam blends black/white smoothly into mid-grey
        let seam_r = buf[(20 * 48 + 23) * 4 + 2];
        assert!(seam_r > 20 && seam_r < 235, "expected blurred transition, got {seam_r}");
        // Arrow shaft at (20, 6) and arrowhead body at (38, 6) turn red
        let shaft_i = (6 * 48 + 20) * 4;
        assert!(buf[shaft_i + 2] > 200 && buf[shaft_i] < 80);
        let head_i = (6 * 48 + 38) * 4;
        assert!(buf[head_i + 2] > 200 && buf[head_i] < 80);
    }

    #[test]
    fn font_cache_loads_distinct_semibold_face_and_measures_text() {
        let mut fonts = FontCache::new();
        assert!(fonts.font.is_some(), "expected system sans font");
        assert!(!fonts.bold_loaded, "bold font must load lazily on first use");
        assert!(!fonts.display_loaded, "display font must load lazily on first use");
        assert!(!fonts.mono_loaded, "mono font must load lazily on first use");
        let w_reg = fonts.measure_width("Wed Dec 2 11:51", 13.0);
        let w_bold = fonts.measure_width_bold("Wed Dec 2 11:51", 13.0);
        assert!(fonts.bold_loaded && fonts.bold_font.is_some(), "expected bold/semibold system font");
        if let (Some(reg), Some(bold)) = (&fonts.font, &fonts.bold_font) {
            assert!(
                !Arc::ptr_eq(reg, bold),
                "expected bold/semibold font to resolve to a distinct face from regular font"
            );
        }
        assert!(w_reg > 40.0 && w_bold > 40.0);
    }

    #[test]
    fn draw_soft_shadow_produces_interior_halo_and_transparent_margin() {
        let mut buf = vec![0u8; 96 * 96 * 4];
        {
            let mut c = Canvas::new(96, 96, &mut buf);
            c.draw_soft_shadow(24.0, 24.0, 48.0, 48.0, 10.0, 14, 5.0, 0.028);
        }
        let px_a = |x: i32, y: i32| buf[((y * 96 + x) * 4 + 3) as usize];
        // Deep interior has consistent non-zero shadow alpha
        let interior = px_a(48, 48);
        assert!(interior > 30, "expected solid interior shadow alpha, got {interior}");
        // Halo just outside right border within spread is positive and fades smoothly
        let near_halo = px_a(75, 48);
        let mid_halo = px_a(80, 48);
        assert!(
            near_halo > mid_halo && mid_halo > 0,
            "expected smooth outer halo falloff: near={near_halo}, mid={mid_halo}"
        );
        // Pixels outside spread + 2 remain completely transparent
        assert_eq!(px_a(2, 2), 0);
        assert_eq!(px_a(94, 48), 0);
    }

    #[test]
    fn blit_premul_bgra_edge_to_edge_scaled_does_not_panic() {
        let src = PremulImage {
            width: 552,
            height: 268,
            data: vec![255u8; 552 * 268 * 4],
        };
        let (w, h) = (276, 134);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        {
            let mut c = Canvas::new(w, h, &mut buf);
            c.blit_premul_bgra(0.0, 0.0, w as f32, h as f32, &src, 1.0);
            c.blit_premul_bgra(-4.3, -2.7, w as f32 + 12.4, h as f32 + 9.8, &src, 0.9);
        }
        assert_eq!(buf[((h - 1) * w + (w - 1)) as usize * 4 + 3], 255);
    }

    #[test]
    fn canvas_new_scaled_maps_logical_coordinates_and_fonts_to_physical_pixels() {
        let scale = 1.5_f32;
        let phys_w = (40.0 * scale).round() as i32;
        let phys_h = (40.0 * scale).round() as i32;
        let mut buf = vec![0u8; (phys_w * phys_h * 4) as usize];
        let mut fonts = FontCache::new();
        {
            let mut c = Canvas::new_scaled(phys_w, phys_h, scale, &mut buf);
            assert!((c.logical_width() - 40.0).abs() < 0.01);
            assert!((c.logical_height() - 40.0).abs() < 0.01);
            c.fill_rounded_rect(10.0, 10.0, 20.0, 20.0, 2.0, Color::from_rgb_hex(0xFFFFFF));
            c.draw_text(&mut fonts, "Hi", 4.0, 24.0, 12.0, Color::from_rgb_hex(0x00AAFF));
        }
        // Center of logical (10..30, 10..30) in 60x60 physical buffer is around (30, 30) and non-zero.
        let center_a = buf[((30 * phys_w + 30) * 4 + 3) as usize];
        assert!(center_a > 200, "expected solid scaled rect center, got alpha={center_a}");
        // Outside logical (10..30) i.e. phys x=5 stays transparent.
        let outer_a = buf[((30 * phys_w + 5) * 4 + 3) as usize];
        assert_eq!(outer_a, 0);
    }
}
