//! RageOS Image & Document Preview (`rage-preview`) using pure-Rust decoding, zoom, rotation, and gallery stepping.

use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{self, TryRecvError},
};

use rage_theme::RageTheme;
use rage_ui::{
    apply_theme_snapshot, clipboard_set, ctx_menu_disabled, load_image_file, resolve_asset_path,
    run_app, spawn_open_file_picker, ActionValue, Canvas, FontCache, Keysym, PremulImage, RageApp,
    Rect, ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMeta {
    pub format: String,
    pub width: u32,
    pub height: u32,
}

/// Inspects PNG/PPM/PDF headers cleanly in pure Rust for quick preview metadata.
pub fn inspect_image_header(bytes: &[u8]) -> Option<ImageMeta> {
    if bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some(ImageMeta {
            format: "PNG".into(),
            width: w,
            height: h,
        });
    }
    if bytes.starts_with(b"P6") || bytes.starts_with(b"P3") {
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(64)]);
        let nums: Vec<u32> = text
            .split_whitespace()
            .skip(1)
            .filter_map(|t| t.parse().ok())
            .take(2)
            .collect();
        if nums.len() == 2 {
            return Some(ImageMeta {
                format: "PPM".into(),
                width: nums[0],
                height: nums[1],
            });
        }
    }
    if bytes.starts_with(b"%PDF-") {
        return Some(ImageMeta {
            format: "PDF".into(),
            width: 0,
            height: 0,
        });
    }
    None
}

fn rotate_cw_90(img: &PremulImage) -> PremulImage {
    let w = img.width as usize;
    let h = img.height as usize;
    if w == 0 || h == 0 {
        return img.clone();
    }
    let mut out = vec![0u8; img.data.len()];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let nx = h - 1 - y;
            let ny = x;
            let dst = (ny * h + nx) * 4;
            out[dst..dst + 4].copy_from_slice(&img.data[src..src + 4]);
        }
    }
    PremulImage {
        width: img.height,
        height: img.width,
        data: out,
    }
}

fn is_image_ext(p: &std::path::Path) -> bool {
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg" | "bmp")
}

struct PreviewApp {
    theme: RageTheme,
    gallery: Vec<PathBuf>,
    gallery_idx: usize,
    meta: Option<ImageMeta>,
    bitmap: Option<PremulImage>,
    zoom_pct: u32,
    fit_mode: bool,
    rotation_steps: u8,
    ctx_menu: Option<(f32, f32)>,
    picker_rx: Option<mpsc::Receiver<Option<PathBuf>>>,
}

impl PreviewApp {
    fn open(arg: Option<PathBuf>) -> Self {
        let mut gallery = Vec::new();
        let mut start_path = arg;
        if start_path.is_none() {
            if let Some(def_wp) = resolve_asset_path("wallpapers", "default.jpg") {
                start_path = Some(def_wp);
            }
        }
        if let Some(ref p) = start_path {
            let dir = if p.is_dir() { p.as_path() } else { p.parent().unwrap_or(p.as_path()) };
            if let Ok(entries) = fs::read_dir(dir) {
                gallery = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|cand| cand.is_file() && is_image_ext(cand))
                    .collect();
                gallery.sort();
            }
            if gallery.is_empty() && p.is_file() {
                gallery.push(p.clone());
            }
        }
        let gallery_idx = start_path
            .as_ref()
            .and_then(|p| gallery.iter().position(|g| g == p))
            .unwrap_or(0);
        let mut app = Self {
            theme: RageTheme::default(),
            gallery,
            gallery_idx,
            meta: None,
            bitmap: None,
            zoom_pct: 100,
            fit_mode: true,
            rotation_steps: 0,
            ctx_menu: None,
            picker_rx: None,
        };
        app.load_current();
        app
    }

    fn open_file(&mut self, path: PathBuf) {
        let mut gallery = Vec::new();
        let dir = if path.is_dir() {
            path.as_path()
        } else {
            path.parent().unwrap_or(path.as_path())
        };
        if let Ok(entries) = fs::read_dir(dir) {
            gallery = entries
                .flatten()
                .map(|e| e.path())
                .filter(|cand| cand.is_file() && is_image_ext(cand))
                .collect();
            gallery.sort();
        }
        if gallery.is_empty() && path.is_file() {
            gallery.push(path.clone());
        }
        self.gallery_idx = gallery.iter().position(|g| g == &path).unwrap_or(0);
        self.gallery = gallery;
        self.zoom_pct = 100;
        self.fit_mode = true;
        self.load_current();
    }

    fn request_open_file(&mut self) {
        let dir = self.current_path().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        self.picker_rx = Some(spawn_open_file_picker(
            dir.as_deref(),
            Some("png,jpg,jpeg,webp,svg,bmp,ppm,pdf"),
            Some("Open Image"),
        ));
    }

    fn current_path(&self) -> Option<&PathBuf> {
        self.gallery.get(self.gallery_idx)
    }

    fn load_current(&mut self) {
        self.rotation_steps = 0;
        let Some(p) = self.current_path().cloned() else {
            self.meta = None;
            self.bitmap = None;
            return;
        };
        self.meta = fs::read(&p).ok().and_then(|b| inspect_image_header(&b));
        self.bitmap = load_image_file(&p, 1280, 900, false);
    }

    fn step_gallery(&mut self, delta: isize) {
        if self.gallery.len() <= 1 {
            return;
        }
        let len = self.gallery.len() as isize;
        self.gallery_idx = ((self.gallery_idx as isize + delta).rem_euclid(len)) as usize;
        self.load_current();
    }

    fn adjust_zoom(&mut self, inc: bool) {
        self.fit_mode = false;
        self.zoom_pct = if inc {
            (self.zoom_pct + 25).min(400)
        } else {
            self.zoom_pct.saturating_sub(25).max(25)
        };
    }

    fn rotate_cw(&mut self) {
        if let Some(img) = &self.bitmap {
            self.bitmap = Some(rotate_cw_90(img));
            self.rotation_steps = (self.rotation_steps + 1) % 4;
        }
    }
}

impl RageApp for PreviewApp {
    fn title(&self) -> &str {
        self.current_path()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("Preview")
    }

    fn app_id(&self) -> &str {
        "org.rageos.Preview"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn has_pending_background(&self) -> bool {
        self.picker_rx.is_some()
    }

    fn poll_background(&mut self) -> bool {
        let Some(rx) = self.picker_rx.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.open_file(path);
                true
            }
            Ok(None) | Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => {
                self.picker_rx = Some(rx);
                false
            }
        }
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 8.0;
        let count_lbl = if self.gallery.is_empty() {
            "No images".into()
        } else {
            format!("{} of {}", self.gallery_idx + 1, self.gallery.len())
        };
        let meta_lbl = match (&self.bitmap, &self.meta) {
            (Some(img), _) => format!("{} × {} px  •  {}%", img.width, img.height, self.zoom_pct),
            (None, Some(m)) => format!("{} ({} × {})", m.format, m.width, m.height),
            _ => "Pass an image or SVG path".into(),
        };

        let accent = self.theme.palette().accent;
        let mut widgets = vec![
            Widget::NavigationButtons {
                rect: Rect::new(14.0, top, 56.0, 28.0),
                id: "gal_nav".into(),
                can_back: self.gallery.len() > 1,
                can_forward: self.gallery.len() > 1,
            },
            Widget::Label {
                rect: Rect::new(80.0, top + 4.0, 82.0, 20.0),
                text: count_lbl,
                size: 12.5,
                secondary: true,
            },
            Widget::GlassButton {
                rect: Rect::new(168.0, top, 56.0, 28.0),
                id: "open".into(),
                label: "Open".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new((ctx.width - 284.0).max(232.0), top, 60.0, 28.0),
                id: "fit".into(),
                label: "Fit".into(),
                tint: self.fit_mode.then_some(accent),
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Stepper {
                rect: Rect::new((ctx.width - 216.0).max(298.0), top, 86.0, 28.0),
                id: "zoom_step".into(),
                value: self.zoom_pct as i32,
                min: 25,
                max: 400,
            },
            Widget::GlassButton {
                rect: Rect::new((ctx.width - 122.0).max(388.0), top, 108.0, 28.0),
                id: "rotate".into(),
                label: "Rotate 90°".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Label {
                rect: Rect::new(16.0, ctx.height - 24.0, (ctx.width - 32.0).max(120.0), 18.0),
                text: meta_lbl,
                size: 12.0,
                secondary: true,
            },
        ];
        if let Some((mx, my)) = self.ctx_menu {
            let has_nav = self.gallery.len() > 1;
            let has_path = self.current_path().is_some();
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(mx, my, 208.0, 0.0),
                id: "preview_ctx".into(),
                items: vec![
                    ("Zoom In".into(), false),
                    ("Zoom Out".into(), false),
                    (
                        if self.fit_mode {
                            "Actual Size (100%)"
                        } else {
                            "Fit to Window"
                        }
                        .into(),
                        false,
                    ),
                    ("Rotate 90° Clockwise".into(), false),
                    ("---".into(), false),
                    if has_nav {
                        ("Previous Image".into(), false)
                    } else {
                        ctx_menu_disabled("Previous Image")
                    },
                    if has_nav {
                        ("Next Image".into(), false)
                    } else {
                        ctx_menu_disabled("Next Image")
                    },
                    ("---".into(), false),
                    ("Open Image... (Ctrl+O)".into(), false),
                    if has_path {
                        ("Copy File Path".into(), false)
                    } else {
                        ctx_menu_disabled("Copy File Path")
                    },
                    if self
                        .current_path()
                        .is_some_and(|p| rage_theme::is_supported_wallpaper_path(p))
                    {
                        ("Set as Wallpaper".into(), false)
                    } else {
                        ctx_menu_disabled("Set as Wallpaper")
                    },
                ],
            });
        }
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        _ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let palette = self.theme.palette();
        let top = self.theme.geometry.titlebar_height + 44.0;
        let stage = Rect::new(14.0, top, (width - 28.0).max(180.0), (height - top - 34.0).max(140.0));
        canvas.fill_continuous_rect(stage.x, stage.y, stage.w, stage.h, 12.0, palette.elevated_bg);
        canvas.stroke_continuous_rect(stage.x, stage.y, stage.w, stage.h, 12.0, 1.0, palette.separator);

        let Some(img) = &self.bitmap else {
            let msg = "Open a PNG, JPEG, WebP or SVG file";
            let mw = fonts.measure_width(msg, 14.0);
            canvas.draw_text(
                fonts,
                msg,
                stage.x + (stage.w - mw) * 0.5,
                stage.y + stage.h * 0.5,
                14.0,
                palette.text_secondary,
            );
            return;
        };

        let pad = 16.0;
        let max_w = (stage.w - pad * 2.0).max(40.0);
        let max_h = (stage.h - pad * 2.0).max(40.0);
        let fit_scale = (max_w / img.width.max(1) as f32).min(max_h / img.height.max(1) as f32).min(1.0);
        let eff_scale = if self.fit_mode {
            fit_scale
        } else {
            fit_scale * (self.zoom_pct as f32 / 100.0)
        };
        let draw_w = (img.width as f32 * eff_scale).max(16.0);
        let draw_h = (img.height as f32 * eff_scale).max(16.0);
        let dx = stage.x + (stage.w - draw_w) * 0.5;
        let dy = stage.y + (stage.h - draw_h) * 0.5;

        let clip = canvas.push_clip(
            stage.x + 1.0,
            stage.y + 1.0,
            (stage.w - 2.0).max(1.0),
            (stage.h - 2.0).max(1.0),
        );
        canvas.fill_image_rounded(dx, dy, draw_w, draw_h, 8.0, img, 1.0);
        canvas.restore_clip(clip);
    }

    fn on_scroll(&mut self, delta_y: f64) {
        self.fit_mode = false;
        if delta_y < 0.0 {
            self.zoom_pct = (self.zoom_pct + 15).min(400);
        } else if delta_y > 0.0 {
            self.zoom_pct = self.zoom_pct.saturating_sub(15).max(25);
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, _width: f32, _height: f32) -> bool {
        if button == 0x111 {
            self.ctx_menu = Some((px, py));
            return true;
        }
        self.ctx_menu.take().is_some()
    }

    fn on_shortcut_key(&mut self, sym: Keysym, ctrl: bool) -> bool {
        if ctrl && (sym == Keysym::o || sym == Keysym::O) {
            self.request_open_file();
            return true;
        }
        match sym {
            Keysym::Left => {
                self.step_gallery(-1);
                true
            }
            Keysym::Right => {
                self.step_gallery(1);
                true
            }
            Keysym::r | Keysym::R => {
                self.rotate_cw();
                true
            }
            _ => false,
        }
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("open", ActionValue::Trigger) => self.request_open_file(),
            ("gal_nav", ActionValue::Index(0)) => self.step_gallery(-1),
            ("gal_nav", ActionValue::Index(1)) => self.step_gallery(1),
            ("fit", ActionValue::Trigger) => {
                self.fit_mode = !self.fit_mode;
                if self.fit_mode {
                    self.zoom_pct = 100;
                }
            }
            ("zoom_in", ActionValue::Trigger) => self.adjust_zoom(true),
            ("zoom_out", ActionValue::Trigger) => self.adjust_zoom(false),
            ("zoom_step", ActionValue::Bool(inc)) => self.adjust_zoom(inc),
            ("rotate", ActionValue::Trigger) => self.rotate_cw(),
            ("preview_ctx", ActionValue::Index(idx)) => {
                self.ctx_menu = None;
                match idx {
                    0 => self.adjust_zoom(true),
                    1 => self.adjust_zoom(false),
                    2 => {
                        self.fit_mode = !self.fit_mode;
                        if self.fit_mode {
                            self.zoom_pct = 100;
                        }
                    }
                    3 => self.rotate_cw(),
                    5 => self.step_gallery(-1),
                    6 => self.step_gallery(1),
                    8 => self.request_open_file(),
                    9 => {
                        if let Some(p) = self.current_path() {
                            clipboard_set(&p.display().to_string());
                        }
                    }
                    10 => {
                        if let Some(p) = self
                            .current_path()
                            .filter(|p| rage_theme::is_supported_wallpaper_path(p))
                        {
                            let stored = rage_theme::import_custom_wallpaper(p)
                                .unwrap_or_else(|_| p.to_path_buf());
                            rage_ui::set_desktop_wallpaper(&stored.to_string_lossy());
                        }
                    }
                    _ => {}
                }
            }
            ("preview_ctx", ActionValue::Bool(false)) => {
                self.ctx_menu = None;
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(PreviewApp::open(std::env::args().nth(1).map(PathBuf::from)), 760, 540)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_png_dimensions() {
        let mut fake_png = vec![0u8; 24];
        fake_png[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        fake_png[16..20].copy_from_slice(&1280u32.to_be_bytes());
        fake_png[20..24].copy_from_slice(&800u32.to_be_bytes());
        let meta = inspect_image_header(&fake_png).unwrap();
        assert_eq!(meta.format, "PNG");
        assert_eq!((meta.width, meta.height), (1280, 800));
    }
}
