use std::path::{Path, PathBuf};

use rage_theme::Color;
use rage_ui::{
    clipboard_set_png_bytes, encode_rgba_png, load_image_file, save_rgba_png, Canvas, FontCache,
    PremulImage, Rect,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Arrow,
    Rect,
    Pen,
    Highlight,
    Text,
    Blur,
    Pixelate,
    Crop,
}

impl Tool {
    pub const ALL: [Tool; 8] = [
        Tool::Arrow,
        Tool::Rect,
        Tool::Pen,
        Tool::Highlight,
        Tool::Text,
        Tool::Blur,
        Tool::Pixelate,
        Tool::Crop,
    ];

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Tool::Arrow)
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Tool::Arrow => "tool_arrow",
            Tool::Rect => "tool_rect",
            Tool::Pen => "tool_pen",
            Tool::Highlight => "tool_highlight",
            Tool::Text => "tool_text",
            Tool::Blur => "tool_blur",
            Tool::Pixelate => "tool_pixelate",
            Tool::Crop => "tool_crop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokePreset {
    Small,
    Medium,
    Large,
}

impl StrokePreset {
    pub fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::Small,
            2 => Self::Large,
            _ => Self::Medium,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Small => 0,
            Self::Medium => 1,
            Self::Large => 2,
        }
    }

    pub fn px(self, img_w: i32, img_h: i32) -> f32 {
        let base = match self {
            Self::Small => 3.0,
            Self::Medium => 5.5,
            Self::Large => 10.0,
        };
        let scale = (img_w.max(img_h) as f32 / 1400.0).clamp(0.75, 2.4);
        (base * scale).max(2.0)
    }

    pub fn font_px(self, img_w: i32, img_h: i32) -> f32 {
        let base = match self {
            Self::Small => 18.0,
            Self::Medium => 26.0,
            Self::Large => 38.0,
        };
        let scale = (img_w.max(img_h) as f32 / 1400.0).clamp(0.8, 2.4);
        base * scale
    }
}

pub const SWATCH_COLORS: [Color; 6] = [
    Color { r: 1.0, g: 0.231, b: 0.188, a: 1.0 }, // #FF3B30
    Color { r: 1.0, g: 0.624, b: 0.039, a: 1.0 }, // #FF9F0A
    Color { r: 0.188, g: 0.820, b: 0.345, a: 1.0 }, // #30D158
    Color { r: 0.039, g: 0.518, b: 1.0, a: 1.0 },   // #0A84FF
    Color { r: 0.749, g: 0.353, b: 0.949, a: 1.0 }, // #BF5AF2
    Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },       // #FFFFFF
];

#[derive(Debug, Clone, PartialEq)]
pub enum Annotation {
    Arrow {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        color: Color,
        stroke: f32,
    },
    Rect {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        color: Color,
        stroke: f32,
    },
    Highlight {
        points: Vec<(f32, f32)>,
        color: Color,
        stroke: f32,
    },
    Pen {
        points: Vec<(f32, f32)>,
        color: Color,
        stroke: f32,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: Color,
        size: f32,
    },
    Blur {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: usize,
    },
    Pixelate {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        block: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl CropRect {
    pub fn normalized(self, max_w: f32, max_h: f32) -> Option<Self> {
        let x0 = self.x0.min(self.x1).clamp(0.0, max_w);
        let y0 = self.y0.min(self.y1).clamp(0.0, max_h);
        let x1 = self.x0.max(self.x1).clamp(0.0, max_w);
        let y1 = self.y0.max(self.y1).clamp(0.0, max_h);
        if x1 - x0 >= 8.0 && y1 - y0 >= 8.0 {
            Some(Self { x0, y0, x1, y1 })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub enum EditOp {
    AddAnnotation(Annotation),
    SetCrop {
        prev: Option<CropRect>,
        next: Option<CropRect>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct CanvasViewport {
    pub img_rect: Rect,
    pub src_origin: (f32, f32),
    pub scale: f32,
}

impl CanvasViewport {
    pub fn compute(area: Rect, full_w: i32, full_h: i32, crop: Option<CropRect>, show_full: bool) -> Self {
        let (sx, sy, sw, sh) = match (crop, show_full) {
            (Some(c), false) => (c.x0, c.y0, (c.x1 - c.x0).max(1.0), (c.y1 - c.y0).max(1.0)),
            _ => (0.0, 0.0, full_w.max(1) as f32, full_h.max(1) as f32),
        };
        let pad = 16.0_f32;
        let avail_w = (area.w - pad * 2.0).max(64.0);
        let avail_h = (area.h - pad * 2.0).max(64.0);
        let scale = (avail_w / sw).min(avail_h / sh).clamp(0.05, 4.0);
        let dw = (sw * scale).max(1.0);
        let dh = (sh * scale).max(1.0);
        let dx = area.x + (area.w - dw) * 0.5;
        let dy = area.y + (area.h - dh) * 0.5;
        Self {
            img_rect: Rect::new(dx, dy, dw, dh),
            src_origin: (sx, sy),
            scale,
        }
    }

    pub fn screen_to_image(&self, sx: f32, sy: f32, max_w: f32, max_h: f32) -> (f32, f32) {
        let ix = self.src_origin.0 + (sx - self.img_rect.x) / self.scale.max(0.01);
        let iy = self.src_origin.1 + (sy - self.img_rect.y) / self.scale.max(0.01);
        (ix.clamp(0.0, max_w), iy.clamp(0.0, max_h))
    }

    pub fn image_to_screen(&self, ix: f32, iy: f32) -> (f32, f32) {
        let sx = self.img_rect.x + (ix - self.src_origin.0) * self.scale;
        let sy = self.img_rect.y + (iy - self.src_origin.1) * self.scale;
        (sx, sy)
    }

    pub fn crop_to_screen(&self, c: CropRect) -> Rect {
        let (x0, y0) = self.image_to_screen(c.x0, c.y0);
        let (x1, y1) = self.image_to_screen(c.x1, c.y1);
        Rect::new(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }
}

pub struct ImageDocument {
    pub path: PathBuf,
    pub source: PremulImage,
    pub annotations: Vec<Annotation>,
    pub crop: Option<CropRect>,
    undo_stack: Vec<EditOp>,
    redo_stack: Vec<EditOp>,
    pub dirty: bool,
    pub revision: u64,
    cached_preview: Option<(u64, PremulImage)>,
}

impl ImageDocument {
    pub fn load(path: &Path) -> Result<Self, String> {
        let source = load_image_file(path, 8192, 8192, false)
            .ok_or_else(|| format!("Failed to decode image: {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            source,
            annotations: Vec::new(),
            crop: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            revision: 1,
            cached_preview: None,
        })
    }

    #[allow(dead_code)]
    pub fn from_premul(path: PathBuf, source: PremulImage) -> Self {
        Self {
            path,
            source,
            annotations: Vec::new(),
            crop: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            revision: 1,
            cached_preview: None,
        }
    }

    pub fn width(&self) -> i32 {
        self.source.width
    }

    pub fn height(&self) -> i32 {
        self.source.height
    }

    pub fn output_dimensions(&self) -> (i32, i32) {
        if let Some(c) = self.crop {
            (
                (c.x1 - c.x0).round().max(1.0) as i32,
                (c.y1 - c.y0).round().max(1.0) as i32,
            )
        } else {
            (self.source.width.max(1), self.source.height.max(1))
        }
    }

    #[allow(dead_code)]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[allow(dead_code)]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn push_annotation(&mut self, ann: Annotation) {
        self.annotations.push(ann.clone());
        self.undo_stack.push(EditOp::AddAnnotation(ann));
        self.redo_stack.clear();
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn apply_crop(&mut self, next: Option<CropRect>) {
        if self.crop == next {
            return;
        }
        let prev = self.crop;
        self.crop = next;
        self.undo_stack.push(EditOp::SetCrop { prev, next });
        self.redo_stack.clear();
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn undo(&mut self) -> bool {
        let Some(op) = self.undo_stack.pop() else {
            return false;
        };
        match &op {
            EditOp::AddAnnotation(_) => {
                self.annotations.pop();
            }
            EditOp::SetCrop { prev, .. } => {
                self.crop = *prev;
            }
        }
        self.redo_stack.push(op);
        self.dirty = !self.undo_stack.is_empty();
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(op) = self.redo_stack.pop() else {
            return false;
        };
        match &op {
            EditOp::AddAnnotation(ann) => {
                self.annotations.push(ann.clone());
            }
            EditOp::SetCrop { next, .. } => {
                self.crop = *next;
            }
        }
        self.undo_stack.push(op);
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Returns cached full-resolution composited premul BGRA image (rebuilt only on edit revision change).
    pub fn preview_full(&mut self, fonts: &mut FontCache) -> &PremulImage {
        let stale = self
            .cached_preview
            .as_ref()
            .is_none_or(|(rev, _)| *rev != self.revision);
        if stale {
            let (w, h, data) = self.render_composited_premul(fonts, None, false);
            self.cached_preview = Some((
                self.revision,
                PremulImage {
                    width: w,
                    height: h,
                    data,
                },
            ));
        }
        &self.cached_preview.as_ref().expect("preview populated").1
    }

    /// Composites source + annotations (+ optional live draft + optional crop) into premul BGRA8888.
    pub fn render_composited_premul(
        &self,
        fonts: &mut FontCache,
        draft: Option<&Annotation>,
        apply_crop: bool,
    ) -> (i32, i32, Vec<u8>) {
        let w = self.source.width.max(1);
        let h = self.source.height.max(1);
        let mut buf = self.source.data.clone();
        let expected = (w as usize) * (h as usize) * 4;
        if buf.len() < expected {
            buf.resize(expected, 0);
        }
        {
            let mut canvas = Canvas::new(w, h, &mut buf);
            for ann in &self.annotations {
                paint_annotation(&mut canvas, fonts, ann);
            }
            if let Some(d) = draft {
                paint_annotation(&mut canvas, fonts, d);
            }
        }
        if apply_crop {
            if let Some(c) = self.crop {
                return crop_bgra_buffer(w, h, &buf, c);
            }
        }
        (w, h, buf)
    }

    /// Exports straight RGBA8888 pixel buffer respecting active crop and annotations.
    pub fn export_rgba(&self, fonts: &mut FontCache) -> (u32, u32, Vec<u8>) {
        let (w, h, bgra) = self.render_composited_premul(fonts, None, true);
        let rgba = bgra_premul_to_straight_rgba(&bgra);
        (w.max(1) as u32, h.max(1) as u32, rgba)
    }

    pub fn save_to_path(&mut self, fonts: &mut FontCache, dest: &Path) -> Result<(u32, u32), String> {
        let (w, h, rgba) = self.export_rgba(fonts);
        save_rgba_png(dest, w, h, &rgba, false)?;
        self.dirty = false;
        Ok((w, h))
    }

    pub fn copy_png_to_clipboard(&self, fonts: &mut FontCache) -> Result<(), String> {
        let (w, h, rgba) = self.export_rgba(fonts);
        let bytes = encode_rgba_png(w, h, &rgba)?;
        clipboard_set_png_bytes(bytes);
        Ok(())
    }
}

pub fn paint_annotation(canvas: &mut Canvas<'_>, fonts: &mut FontCache, ann: &Annotation) {
    match ann {
        Annotation::Arrow {
            x0,
            y0,
            x1,
            y1,
            color,
            stroke,
        } => {
            canvas.draw_arrow(*x0, *y0, *x1, *y1, *stroke, *color);
        }
        Annotation::Rect {
            x0,
            y0,
            x1,
            y1,
            color,
            stroke,
        } => {
            let rx = x0.min(*x1);
            let ry = y0.min(*y1);
            let rw = (x1 - x0).abs();
            let rh = (y1 - y0).abs();
            if rw >= 2.0 && rh >= 2.0 {
                let rad = (*stroke * 1.4).clamp(4.0, 12.0).min(rw * 0.35).min(rh * 0.35);
                canvas.stroke_rounded_rect(rx, ry, rw, rh, rad, *stroke, *color);
            }
        }
        Annotation::Highlight {
            points,
            color,
            stroke,
        } => {
            let col = color.with_alpha(0.36);
            let width = (*stroke * 3.1).max(12.0);
            paint_polyline(canvas, points, width, col);
        }
        Annotation::Pen {
            points,
            color,
            stroke,
        } => {
            paint_polyline(canvas, points, *stroke, *color);
        }
        Annotation::Text {
            x,
            y,
            text,
            color,
            size,
        } => {
            if !text.is_empty() {
                canvas.draw_text_bold(
                    fonts,
                    text,
                    *x + 1.5,
                    *y + 1.5,
                    *size,
                    Color::from_rgba8(0, 0, 0, 165),
                );
                canvas.draw_text_bold(fonts, text, *x, *y, *size, *color);
            }
        }
        Annotation::Blur {
            x0,
            y0,
            x1,
            y1,
            radius,
        } => {
            let rx = x0.min(*x1);
            let ry = y0.min(*y1);
            let rw = (x1 - x0).abs();
            let rh = (y1 - y0).abs();
            if rw >= 4.0 && rh >= 4.0 {
                canvas.box_blur_region(rx, ry, rw, rh, *radius);
            }
        }
        Annotation::Pixelate {
            x0,
            y0,
            x1,
            y1,
            block,
        } => {
            let rx = x0.min(*x1);
            let ry = y0.min(*y1);
            let rw = (x1 - x0).abs();
            let rh = (y1 - y0).abs();
            if rw >= 4.0 && rh >= 4.0 {
                canvas.pixelate_region(rx, ry, rw, rh, *block);
            }
        }
    }
}

fn paint_polyline(canvas: &mut Canvas<'_>, points: &[(f32, f32)], width: f32, color: Color) {
    if points.is_empty() {
        return;
    }
    if points.len() == 1 {
        canvas.fill_circle(points[0].0, points[0].1, width * 0.5, color);
        return;
    }
    for pair in points.windows(2) {
        canvas.draw_line(pair[0].0, pair[0].1, pair[1].0, pair[1].1, width, color);
    }
    let last = points[points.len() - 1];
    canvas.fill_circle(last.0, last.1, width * 0.48, color);
}

fn crop_bgra_buffer(src_w: i32, src_h: i32, src: &[u8], crop: CropRect) -> (i32, i32, Vec<u8>) {
    let x0 = (crop.x0.floor() as i32).clamp(0, src_w.saturating_sub(1));
    let y0 = (crop.y0.floor() as i32).clamp(0, src_h.saturating_sub(1));
    let x1 = (crop.x1.ceil() as i32).clamp(x0 + 1, src_w);
    let y1 = (crop.y1.ceil() as i32).clamp(y0 + 1, src_h);
    let cw = (x1 - x0).max(1);
    let ch = (y1 - y0).max(1);
    let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
    let src_stride = (src_w as usize) * 4;
    let dst_stride = (cw as usize) * 4;
    for row in 0..ch as usize {
        let sy = (y0 as usize) + row;
        let s_off = sy * src_stride + (x0 as usize) * 4;
        let d_off = row * dst_stride;
        out[d_off..d_off + dst_stride].copy_from_slice(&src[s_off..s_off + dst_stride]);
    }
    (cw, ch, out)
}

fn bgra_premul_to_straight_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        } else {
            let af = a as u16;
            let r = ((px[2] as u16 * 255) / af).min(255) as u8;
            let g = ((px[1] as u16 * 255) / af).min(255) as u8;
            let b = ((px[0] as u16 * 255) / af).min(255) as u8;
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_doc(w: i32, h: i32) -> ImageDocument {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for px in data.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[30, 40, 220, 255]); // BGR + A
        }
        ImageDocument::from_premul(
            PathBuf::from("synthetic.png"),
            PremulImage {
                width: w,
                height: h,
                data,
            },
        )
    }

    #[test]
    fn undo_redo_annotations_and_crop_work_nondestructively() {
        let mut doc = synthetic_doc(120, 80);
        assert_eq!(doc.output_dimensions(), (120, 80));

        doc.push_annotation(Annotation::Arrow {
            x0: 10.0,
            y0: 10.0,
            x1: 90.0,
            y1: 50.0,
            color: SWATCH_COLORS[0],
            stroke: 4.0,
        });
        assert!(doc.can_undo());
        doc.apply_crop(Some(CropRect {
            x0: 20.0,
            y0: 10.0,
            x1: 100.0,
            y1: 70.0,
        }));
        assert_eq!(doc.output_dimensions(), (80, 60));

        assert!(doc.undo());
        assert_eq!(doc.output_dimensions(), (120, 80));
        assert_eq!(doc.annotations.len(), 1);

        assert!(doc.undo());
        assert!(doc.annotations.is_empty());
        assert!(!doc.can_undo());
        assert!(doc.can_redo());

        assert!(doc.redo());
        assert!(doc.redo());
        assert_eq!(doc.output_dimensions(), (80, 60));
        assert_eq!(doc.annotations.len(), 1);
    }

    #[test]
    fn export_rgba_renders_redaction_and_crop_accurately() {
        let mut data = vec![0u8; 80 * 60 * 4];
        for y in 0..60 {
            for x in 0..80 {
                let idx = (y * 80 + x) * 4;
                let v = if x < 40 { 10 } else { 240 };
                data[idx] = v;
                data[idx + 1] = v;
                data[idx + 2] = v;
                data[idx + 3] = 255;
            }
        }
        let mut doc = ImageDocument::from_premul(
            PathBuf::from("redact.png"),
            PremulImage {
                width: 80,
                height: 60,
                data,
            },
        );
        doc.push_annotation(Annotation::Pixelate {
            x0: 32.0,
            y0: 10.0,
            x1: 52.0,
            y1: 40.0,
            block: 8,
        });
        doc.apply_crop(Some(CropRect {
            x0: 20.0,
            y0: 10.0,
            x1: 60.0,
            y1: 50.0,
        }));
        let mut fonts = FontCache::new();
        let (ow, oh, rgba) = doc.export_rgba(&mut fonts);
        assert_eq!((ow, oh), (40, 40));
        assert_eq!(rgba.len(), 40 * 40 * 4);
        assert_eq!(rgba[3], 255);
    }
}
