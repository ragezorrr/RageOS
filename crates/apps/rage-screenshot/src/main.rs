mod editor;
mod i18n;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use editor::{
    Annotation, CanvasViewport, CropRect, ImageDocument, StrokePreset, Tool, SWATCH_COLORS,
};
use i18n::{detect_lang, tr, Lang};
use rage_proto::{
    dbus::{SHELL_PATH, SHELL_SERVICE},
    ThemeSnapshot,
};
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, image_dimensions, load_image_file, run_app, ActionValue, Canvas,
    FontCache, IconKind, KeyInput, Keysym, PremulImage, RageApp, Rect, UiContext, UiInteraction,
    Widget, WidgetAction,
};

const APP_ID: &str = "org.rageos.Screenshot";

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Home,
    Edit(PathBuf),
    Capture(CaptureMode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureMode {
    Region,
    Window,
    Full,
}

impl CaptureMode {
    fn dbus_mode(self) -> &'static str {
        match self {
            CaptureMode::Region => "region",
            CaptureMode::Window => "window",
            CaptureMode::Full => "fullscreen",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Home,
    Editor,
}

struct RecentShot {
    path: PathBuf,
    name: String,
    dims: Option<(u32, u32)>,
    thumb: Option<PremulImage>,
}

enum CaptureEvent {
    Saved(PathBuf),
    Cancelled,
    Failed,
}

#[derive(Debug, Clone)]
enum DragKind {
    Arrow { x0: f32, y0: f32, x1: f32, y1: f32 },
    Rect { x0: f32, y0: f32, x1: f32, y1: f32 },
    Pen { points: Vec<(f32, f32)> },
    Highlight { points: Vec<(f32, f32)> },
    Blur { x0: f32, y0: f32, x1: f32, y1: f32 },
    Pixelate { x0: f32, y0: f32, x1: f32, y1: f32 },
    Crop { x0: f32, y0: f32, x1: f32, y1: f32 },
}

struct ScreenshotApp {
    lang: Lang,
    theme: RageTheme,
    view_mode: ViewMode,
    mode: CaptureMode,
    delay_idx: usize,
    include_pointer: bool,
    auto_copy: bool,
    recent_shots: Vec<RecentShot>,
    recent_rects: Vec<(Rect, PathBuf)>,
    doc: Option<ImageDocument>,
    tool: Tool,
    color_idx: usize,
    stroke: StrokePreset,
    drag: Option<DragKind>,
    pending_crop: Option<CropRect>,
    pending_text_pos: Option<(f32, f32)>,
    text_draft: String,
    focus_request: Option<String>,
    capture_rx: Option<mpsc::Receiver<CaptureEvent>>,
    status_msg: Option<(String, Instant)>,
    last_view_size: (f32, f32),
    last_titlebar_h: f32,
    pending_clip_copy: bool,
    pending_save: bool,
}

impl ScreenshotApp {
    fn new(cli: CliAction) -> Self {
        let lang = detect_lang();
        let theme = RageTheme::default();
        let recent_shots = load_recent_screenshots(&screenshots_dir(), 6);
        let mut app = Self {
            lang,
            theme,
            view_mode: ViewMode::Home,
            mode: CaptureMode::Region,
            delay_idx: 0,
            include_pointer: false,
            auto_copy: true,
            recent_shots,
            recent_rects: Vec::new(),
            doc: None,
            tool: Tool::Arrow,
            color_idx: 0,
            stroke: StrokePreset::Medium,
            drag: None,
            pending_crop: None,
            pending_text_pos: None,
            text_draft: String::new(),
            focus_request: None,
            capture_rx: None,
            status_msg: None,
            last_view_size: (960.0, 660.0),
            last_titlebar_h: 44.0,
            pending_clip_copy: false,
            pending_save: false,
        };
        match cli {
            CliAction::Home => {}
            CliAction::Edit(path) => {
                app.open_editor_path(&path);
            }
            CliAction::Capture(mode) => {
                app.mode = mode;
                app.start_capture();
            }
        }
        app
    }

    fn delay_secs(&self) -> u64 {
        match self.delay_idx {
            1 => 3,
            2 => 5,
            _ => 0,
        }
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = Some((msg.into(), Instant::now()));
    }

    fn active_status(&self) -> Option<&str> {
        self.status_msg
            .as_ref()
            .filter(|(_, ts)| ts.elapsed() < Duration::from_secs(4))
            .map(|(s, _)| s.as_str())
    }

    fn refresh_recent(&mut self) {
        self.recent_shots = load_recent_screenshots(&screenshots_dir(), 6);
    }

    fn open_editor_path(&mut self, path: &Path) {
        match ImageDocument::load(path) {
            Ok(doc) => {
                self.doc = Some(doc);
                self.view_mode = ViewMode::Editor;
                self.drag = None;
                self.pending_crop = None;
                self.pending_text_pos = None;
                self.text_draft.clear();
            }
            Err(_) => {
                self.set_status(tr(self.lang, "status_failed"));
            }
        }
    }

    fn start_capture(&mut self) {
        if self.capture_rx.is_some() {
            return;
        }
        let dest = default_screenshot_path();
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let dest_str = dest.to_string_lossy().into_owned();
        let mode = self.mode.dbus_mode().to_string();
        let include_pointer = self.include_pointer;
        let delay = self.delay_secs();
        let (tx, rx) = mpsc::channel();
        self.capture_rx = Some(rx);
        self.set_status(tr(self.lang, "status_waiting"));

        std::thread::spawn(move || {
            if delay > 0 && mode == "fullscreen" {
                std::thread::sleep(Duration::from_secs(delay));
            }
            let ok = futures_lite::future::block_on(async move {
                let conn = zbus::Connection::session().await.ok()?;
                let started: bool = conn
                    .call_method(
                        Some(SHELL_SERVICE),
                        SHELL_PATH,
                        Some(SHELL_SERVICE),
                        "StartScreenshot",
                        &(mode, dest_str.clone(), include_pointer, APP_ID.to_string()),
                    )
                    .await
                    .ok()?
                    .body()
                    .deserialize()
                    .ok()?;
                if !started {
                    let _ = tx.send(CaptureEvent::Failed);
                    return Some(());
                }
                for _ in 0..600 {
                    std::thread::sleep(Duration::from_millis(80));
                    let (st, p): (String, String) = conn
                        .call_method(
                            Some(SHELL_SERVICE),
                            SHELL_PATH,
                            Some(SHELL_SERVICE),
                            "PollScreenshotResult",
                            &(),
                        )
                        .await
                        .ok()?
                        .body()
                        .deserialize()
                        .ok()?;
                    match st.as_str() {
                        "saved" => {
                            let path = if p.is_empty() { PathBuf::from(&dest_str) } else { PathBuf::from(p) };
                            let _ = tx.send(CaptureEvent::Saved(path));
                            return Some(());
                        }
                        "cancelled" => {
                            let _ = tx.send(CaptureEvent::Cancelled);
                            return Some(());
                        }
                        "failed" => {
                            let _ = tx.send(CaptureEvent::Failed);
                            return Some(());
                        }
                        _ => {}
                    }
                }
                let _ = tx.send(CaptureEvent::Failed);
                Some(())
            });
            if ok.is_none() {
                // Fallback error status if session bus call failed early.
            }
        });
    }

    fn editor_canvas_area(&self, w: f32, h: f32, titlebar_h: f32) -> Rect {
        let top = titlebar_h + 94.0;
        let pad_x = 20.0_f32;
        let bottom_pad = 18.0_f32;
        Rect::new(
            pad_x,
            top,
            (w - pad_x * 2.0).max(120.0),
            (h - top - bottom_pad).max(120.0),
        )
    }

    fn current_viewport(&self, w: f32, h: f32, titlebar_h: f32) -> Option<CanvasViewport> {
        let doc = self.doc.as_ref()?;
        let area = self.editor_canvas_area(w, h, titlebar_h);
        Some(CanvasViewport::compute(
            area,
            doc.width(),
            doc.height(),
            doc.crop,
            self.tool == Tool::Crop,
        ))
    }

    fn current_color(&self) -> Color {
        SWATCH_COLORS[self.color_idx.min(SWATCH_COLORS.len() - 1)]
    }

    fn commit_text_draft(&mut self) {
        let trimmed = self.text_draft.trim().to_string();
        let col = self.current_color();
        if let (Some((ix, iy)), Some(doc)) = (self.pending_text_pos.take(), &mut self.doc) {
            if !trimmed.is_empty() {
                let sz = self.stroke.font_px(doc.width(), doc.height());
                doc.push_annotation(Annotation::Text {
                    x: ix,
                    y: iy,
                    text: trimmed,
                    color: col,
                    size: sz,
                });
            }
        }
        self.text_draft.clear();
    }

    fn commit_pending_crop(&mut self) {
        if let (Some(crop), Some(doc)) = (self.pending_crop.take(), &mut self.doc) {
            let norm = crop.normalized(doc.width() as f32, doc.height() as f32);
            doc.apply_crop(norm);
        }
        self.tool = Tool::Arrow;
    }

    fn drag_to_annotation(&self, drag: &DragKind, doc: &ImageDocument) -> Option<Annotation> {
        let stroke = self.stroke.px(doc.width(), doc.height());
        let color = self.current_color();
        match drag {
            DragKind::Arrow { x0, y0, x1, y1 } => {
                if ((x1 - x0).hypot(y1 - y0)) >= 4.0 {
                    Some(Annotation::Arrow {
                        x0: *x0,
                        y0: *y0,
                        x1: *x1,
                        y1: *y1,
                        color,
                        stroke,
                    })
                } else {
                    None
                }
            }
            DragKind::Rect { x0, y0, x1, y1 } => {
                if (x1 - x0).abs() >= 4.0 && (y1 - y0).abs() >= 4.0 {
                    Some(Annotation::Rect {
                        x0: *x0,
                        y0: *y0,
                        x1: *x1,
                        y1: *y1,
                        color,
                        stroke,
                    })
                } else {
                    None
                }
            }
            DragKind::Pen { points } if !points.is_empty() => Some(Annotation::Pen {
                points: points.clone(),
                color,
                stroke,
            }),
            DragKind::Highlight { points } if !points.is_empty() => Some(Annotation::Highlight {
                points: points.clone(),
                color,
                stroke,
            }),
            DragKind::Blur { x0, y0, x1, y1 } => {
                if (x1 - x0).abs() >= 6.0 && (y1 - y0).abs() >= 6.0 {
                    let rad = match self.stroke {
                        StrokePreset::Small => 7,
                        StrokePreset::Medium => 13,
                        StrokePreset::Large => 20,
                    };
                    Some(Annotation::Blur {
                        x0: *x0,
                        y0: *y0,
                        x1: *x1,
                        y1: *y1,
                        radius: rad,
                    })
                } else {
                    None
                }
            }
            DragKind::Pixelate { x0, y0, x1, y1 } => {
                if (x1 - x0).abs() >= 6.0 && (y1 - y0).abs() >= 6.0 {
                    let block = match self.stroke {
                        StrokePreset::Small => 8,
                        StrokePreset::Medium => 14,
                        StrokePreset::Large => 22,
                    };
                    Some(Annotation::Pixelate {
                        x0: *x0,
                        y0: *y0,
                        x1: *x1,
                        y1: *y1,
                        block,
                    })
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn draw_home_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        self.recent_rects.clear();
        let is_dark = matches!(self.theme.mode, ThemeMode::Dark);
        let pal = self.theme.palette();
        let top = self.last_titlebar_h + 236.0;
        let pad_x = 28.0_f32;
        let avail_h = (height - top - 24.0).max(90.0);
        if self.recent_shots.is_empty() {
            let empty_msg = tr(self.lang, "recent_empty");
            let tw = fonts.measure_width(empty_msg, 12.5);
            canvas.draw_text(
                fonts,
                empty_msg,
                (width - tw) * 0.5,
                top + avail_h * 0.45,
                12.5,
                pal.text_secondary,
            );
            return;
        }
        let cols = 3_usize;
        let gap = 14.0_f32;
        let card_w = ((width - pad_x * 2.0 - gap * (cols as f32 - 1.0)) / cols as f32).max(120.0);
        let rows = self.recent_shots.len().div_ceil(cols).clamp(1, 2);
        let card_h = ((avail_h - gap * (rows as f32 - 1.0)) / rows as f32).clamp(88.0, 178.0);

        for (idx, shot) in self.recent_shots.iter().enumerate() {
            let r = idx / cols;
            if r >= 2 {
                break;
            }
            let c = idx % cols;
            let cx = pad_x + c as f32 * (card_w + gap);
            let cy = top + r as f32 * (card_h + gap);
            let rect = Rect::new(cx, cy, card_w, card_h);
            let hov = rect.contains(ui.pointer_x, ui.pointer_y);
            self.recent_rects.push((rect, shot.path.clone()));

            let bg = if hov {
                if is_dark {
                    Color::from_rgba8(44, 48, 58, 240)
                } else {
                    Color::from_rgba8(245, 248, 255, 248)
                }
            } else if is_dark {
                Color::from_rgba8(32, 35, 43, 225)
            } else {
                Color::from_rgba8(252, 253, 255, 235)
            };
            let border = if hov { pal.accent } else { pal.shell_border };
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 12.0, bg);
            canvas.stroke_rounded_rect(
                rect.x + 0.5,
                rect.y + 0.5,
                rect.w - 1.0,
                rect.h - 1.0,
                12.0,
                if hov { 1.5 } else { 1.0 },
                border,
            );

            let thumb_r = Rect::new(rect.x + 8.0, rect.y + 8.0, rect.w - 16.0, rect.h - 36.0);
            canvas.fill_rounded_rect(
                thumb_r.x,
                thumb_r.y,
                thumb_r.w,
                thumb_r.h,
                8.0,
                if is_dark {
                    Color::from_rgba8(20, 22, 28, 240)
                } else {
                    Color::from_rgba8(230, 235, 242, 240)
                },
            );
            if let Some(img) = &shot.thumb {
                let iw = img.width.max(1) as f32;
                let ih = img.height.max(1) as f32;
                let scale = (thumb_r.w / iw).min(thumb_r.h / ih);
                let dw = (iw * scale).max(1.0);
                let dh = (ih * scale).max(1.0);
                canvas.blit_premul_bgra(
                    thumb_r.x + (thumb_r.w - dw) * 0.5,
                    thumb_r.y + (thumb_r.h - dh) * 0.5,
                    dw,
                    dh,
                    img,
                    1.0,
                );
            }
            let title = fonts.elide_text(&shot.name, rect.w - 76.0, 11.0, false);
            canvas.draw_text(
                fonts,
                &title,
                rect.x + 10.0,
                rect.y + rect.h - 10.0,
                11.0,
                pal.text_primary,
            );
            if let Some((dw, dh)) = shot.dims {
                let dim_lbl = format!("{dw}×{dh}");
                let dlw = fonts.measure_width(&dim_lbl, 10.5);
                canvas.draw_text(
                    fonts,
                    &dim_lbl,
                    rect.x + rect.w - dlw - 10.0,
                    rect.y + rect.h - 10.0,
                    10.5,
                    pal.text_secondary,
                );
            }
        }
    }

    fn draw_editor_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        width: f32,
        height: f32,
    ) {
        if self.pending_clip_copy {
            self.pending_clip_copy = false;
            if let Some(doc) = &self.doc {
                if doc.copy_png_to_clipboard(fonts).is_ok() {
                    self.set_status(tr(self.lang, "status_copied"));
                }
            }
        }
        if self.pending_save {
            self.pending_save = false;
            if let Some(doc) = &mut self.doc {
                let path = doc.path.clone();
                if doc.save_to_path(fonts, &path).is_ok() {
                    let copied = self.auto_copy && doc.copy_png_to_clipboard(fonts).is_ok();
                    self.set_status(tr(
                        self.lang,
                        if copied { "status_saved_copied" } else { "status_saved" },
                    ));
                }
            }
        }

        let Some(vp) = self.current_viewport(width, height, self.last_titlebar_h) else {
            return;
        };
        let area = self.editor_canvas_area(width, height, self.last_titlebar_h);
        let is_dark = matches!(self.theme.mode, ThemeMode::Dark);
        let pal = self.theme.palette();

        canvas.fill_rounded_rect(
            area.x,
            area.y,
            area.w,
            area.h,
            12.0,
            if is_dark {
                Color::from_rgba8(18, 20, 26, 245)
            } else {
                Color::from_rgba8(226, 231, 239, 245)
            },
        );
        canvas.stroke_rounded_rect(
            area.x + 0.5,
            area.y + 0.5,
            area.w - 1.0,
            area.h - 1.0,
            12.0,
            1.0,
            pal.shell_border,
        );

        let r = vp.img_rect;
        // Subtle checkerboard background inside image bounds to reveal transparent window shadows.
        let checker = 12_i32;
        let c0 = if is_dark {
            Color::from_rgba8(34, 38, 46, 255)
        } else {
            Color::from_rgba8(236, 240, 246, 255)
        };
        let c1 = if is_dark {
            Color::from_rgba8(44, 49, 58, 255)
        } else {
            Color::from_rgba8(252, 253, 255, 255)
        };
        let x0 = r.x.floor() as i32;
        let y0 = r.y.floor() as i32;
        let x1 = (r.x + r.w).ceil() as i32;
        let y1 = (r.y + r.h).ceil() as i32;
        let mut cy = y0;
        let mut row = 0_i32;
        while cy < y1 {
            let ch = (checker).min(y1 - cy) as f32;
            let mut cx = x0;
            let mut col = 0_i32;
            while cx < x1 {
                let cw = (checker).min(x1 - cx) as f32;
                let tile_col = if (row + col) % 2 == 0 { c0 } else { c1 };
                canvas.fill_rounded_rect(cx as f32, cy as f32, cw, ch, 0.0, tile_col);
                cx += checker;
                col += 1;
            }
            cy += checker;
            row += 1;
        }

        let (img_w, img_h, doc_crop, src_origin_x, src_origin_y, vp_scale) = {
            let doc = self.doc.as_mut().expect("doc checked via viewport");
            let w = doc.width();
            let h = doc.height();
            let c = doc.crop;
            let preview = doc.preview_full(fonts);
            let prev_clip = canvas.push_clip(r.x, r.y, r.w, r.h);
            let sx = -vp.src_origin.0 * vp.scale;
            let sy = -vp.src_origin.1 * vp.scale;
            canvas.blit_premul_bgra(
                r.x + sx,
                r.y + sy,
                w as f32 * vp.scale,
                h as f32 * vp.scale,
                preview,
                1.0,
            );
            canvas.restore_clip(prev_clip);
            (w, h, c, vp.src_origin.0, vp.src_origin.1, vp.scale)
        };

        // Paint live stroke/shape draft cleanly in viewport space for zero-lag drag preview.
        if let Some(drag) = &self.drag {
            let prev_clip = canvas.push_clip(r.x, r.y, r.w, r.h);
            let to_scr = |ix: f32, iy: f32| -> (f32, f32) {
                (
                    r.x + (ix - src_origin_x) * vp_scale,
                    r.y + (iy - src_origin_y) * vp_scale,
                )
            };
            let stroke_scr = (self.stroke.px(img_w, img_h) * vp_scale).max(1.5);
            let col = self.current_color();
            match drag {
                DragKind::Arrow { x0, y0, x1, y1 } => {
                    let (sx0, sy0) = to_scr(*x0, *y0);
                    let (sx1, sy1) = to_scr(*x1, *y1);
                    canvas.draw_arrow(sx0, sy0, sx1, sy1, stroke_scr, col);
                }
                DragKind::Rect { x0, y0, x1, y1 } => {
                    let (sx0, sy0) = to_scr(*x0, *y0);
                    let (sx1, sy1) = to_scr(*x1, *y1);
                    let rx = sx0.min(sx1);
                    let ry = sy0.min(sy1);
                    let rw = (sx1 - sx0).abs();
                    let rh = (sy1 - sy0).abs();
                    if rw >= 2.0 && rh >= 2.0 {
                        canvas.stroke_rounded_rect(rx, ry, rw, rh, 6.0, stroke_scr, col);
                    }
                }
                DragKind::Pen { points } | DragKind::Highlight { points } => {
                    let is_hi = matches!(drag, DragKind::Highlight { .. });
                    let width_s = if is_hi { stroke_scr * 3.0 } else { stroke_scr };
                    let c_s = if is_hi { col.with_alpha(0.36) } else { col };
                    for pair in points.windows(2) {
                        let (ax, ay) = to_scr(pair[0].0, pair[0].1);
                        let (bx, by) = to_scr(pair[1].0, pair[1].1);
                        canvas.draw_line(ax, ay, bx, by, width_s, c_s);
                    }
                }
                DragKind::Blur { x0, y0, x1, y1 } | DragKind::Pixelate { x0, y0, x1, y1 } => {
                    let (sx0, sy0) = to_scr(*x0, *y0);
                    let (sx1, sy1) = to_scr(*x1, *y1);
                    let rx = sx0.min(sx1);
                    let ry = sy0.min(sy1);
                    let rw = (sx1 - sx0).abs();
                    let rh = (sy1 - sy0).abs();
                    canvas.fill_rounded_rect(rx, ry, rw, rh, 4.0, Color::from_rgba8(20, 24, 34, 96));
                    canvas.stroke_rounded_rect(rx, ry, rw, rh, 4.0, 1.5, pal.accent);
                }
                DragKind::Crop { .. } => {}
            }
            canvas.restore_clip(prev_clip);
        }

        // Crop overlay scrim & handles when Tool::Crop is active.
        if self.tool == Tool::Crop {
            let active_crop = match &self.drag {
                Some(DragKind::Crop { x0, y0, x1, y1 }) => {
                    CropRect { x0: *x0, y0: *y0, x1: *x1, y1: *y1 }
                        .normalized(img_w as f32, img_h as f32)
                }
                _ => self.pending_crop.or(doc_crop),
            };
            if let Some(c) = active_crop {
                let cr = vp.crop_to_screen(c);
                let scrim = Color::from_rgba8(8, 10, 16, 145);
                if cr.y > r.y {
                    canvas.fill_rounded_rect(r.x, r.y, r.w, cr.y - r.y, 0.0, scrim);
                }
                if cr.y + cr.h < r.y + r.h {
                    canvas.fill_rounded_rect(
                        r.x,
                        cr.y + cr.h,
                        r.w,
                        (r.y + r.h) - (cr.y + cr.h),
                        0.0,
                        scrim,
                    );
                }
                if cr.x > r.x {
                    canvas.fill_rounded_rect(r.x, cr.y, cr.x - r.x, cr.h, 0.0, scrim);
                }
                if cr.x + cr.w < r.x + r.w {
                    canvas.fill_rounded_rect(
                        cr.x + cr.w,
                        cr.y,
                        (r.x + r.w) - (cr.x + cr.w),
                        cr.h,
                        0.0,
                        scrim,
                    );
                }
                canvas.stroke_rounded_rect(
                    cr.x,
                    cr.y,
                    cr.w,
                    cr.h,
                    2.0,
                    2.0,
                    Color::from_rgb_hex(0xFFFFFF),
                );
                let handles = [
                    (cr.x, cr.y),
                    (cr.x + cr.w * 0.5, cr.y),
                    (cr.x + cr.w, cr.y),
                    (cr.x, cr.y + cr.h * 0.5),
                    (cr.x + cr.w, cr.y + cr.h * 0.5),
                    (cr.x, cr.y + cr.h),
                    (cr.x + cr.w * 0.5, cr.y + cr.h),
                    (cr.x + cr.w, cr.y + cr.h),
                ];
                for (hx, hy) in handles {
                    canvas.fill_circle(hx, hy, 5.0, pal.accent);
                    canvas.stroke_circle(hx, hy, 5.0, 1.5, Color::from_rgb_hex(0xFFFFFF));
                }
            }
        }

        // Crosshair anchor dot & live text draft preview when placing inline Text annotation.
        if let Some((ix, iy)) = self.pending_text_pos {
            let (sx, sy) = vp.image_to_screen(ix, iy);
            canvas.fill_circle(sx, sy, 4.5, self.current_color());
            canvas.stroke_circle(sx, sy, 5.5, 1.5, Color::from_rgb_hex(0xFFFFFF));
            if !self.text_draft.is_empty() {
                let sz = (self.stroke.font_px(img_w, img_h) * vp_scale).max(10.0);
                canvas.draw_text_bold(
                    fonts,
                    &self.text_draft,
                    sx + 1.2,
                    sy + 1.2,
                    sz,
                    Color::from_rgba8(0, 0, 0, 165),
                );
                canvas.draw_text_bold(fonts, &self.text_draft, sx, sy, sz, self.current_color());
            }
        }

        canvas.stroke_rounded_rect(
            r.x + 0.5,
            r.y + 0.5,
            r.w - 1.0,
            r.h - 1.0,
            2.0,
            1.0,
            Color::from_rgba8(255, 255, 255, 42),
        );
    }
}

impl RageApp for ScreenshotApp {
    fn title(&self) -> &str {
        tr(self.lang, "app_title")
    }

    fn app_id(&self) -> &str {
        APP_ID
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn has_pending_background(&self) -> bool {
        self.capture_rx.is_some()
    }

    fn poll_background(&mut self) -> bool {
        let Some(rx) = &self.capture_rx else {
            return false;
        };
        let mut received = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            received.push(ev);
        }
        if received.is_empty() {
            return false;
        }
        self.capture_rx = None;
        for ev in received {
            match ev {
                CaptureEvent::Saved(path) => {
                    self.open_editor_path(&path);
                    self.refresh_recent();
                    if self.auto_copy {
                        self.pending_clip_copy = true;
                    } else {
                        self.set_status(tr(self.lang, "status_saved"));
                    }
                }
                CaptureEvent::Cancelled => {
                    self.set_status(tr(self.lang, "status_cancelled"));
                }
                CaptureEvent::Failed => {
                    self.set_status(tr(self.lang, "status_failed"));
                }
            }
        }
        true
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        self.view_mode == ViewMode::Home || self.drag.is_some()
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.focus_request.take()
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.last_view_size = (ctx.width, ctx.height);
        self.last_titlebar_h = ctx.titlebar_height;

        let mut widgets = vec![Widget::TitleBar {
            rect: Rect::new(0.0, 0.0, ctx.width, ctx.titlebar_height),
            title: tr(self.lang, "app_title").into(),
            split_sidebar: None,
        }];

        match self.view_mode {
            ViewMode::Home => {
                let pad = 28.0_f32;
                let inner_w = (ctx.width - pad * 2.0).max(200.0);
                let top = ctx.titlebar_height + 12.0;

                widgets.push(Widget::Label {
                    rect: Rect::new(pad, top, inner_w - 220.0, 20.0),
                    text: tr(self.lang, "subtitle").into(),
                    size: 13.0,
                    secondary: true,
                });
                widgets.push(Widget::Label {
                    rect: Rect::new(ctx.width - pad - 210.0, top, 210.0, 20.0),
                    text: tr(self.lang, "shortcut_hint").into(),
                    size: 11.5,
                    secondary: true,
                });

                // Mode selection cards (Region / Window / Full Screen)
                let gap = 14.0_f32;
                let tile_w = ((inner_w - gap * 2.0) / 3.0).max(120.0);
                let tile_y = top + 30.0;
                let tile_h = 84.0_f32;
                let modes = [
                    (CaptureMode::Region, "mode_region", "desc_region", IconKind::Screenshot, "mode:region"),
                    (CaptureMode::Window, "mode_window", "desc_window", IconKind::Preview, "mode:window"),
                    (CaptureMode::Full, "mode_full", "desc_full", IconKind::Monitor, "mode:full"),
                ];
                for (i, (m, lbl_k, desc_k, icon, id)) in modes.into_iter().enumerate() {
                    let x = pad + i as f32 * (tile_w + gap);
                    widgets.push(Widget::IconTile {
                        rect: Rect::new(x, tile_y, tile_w, tile_h),
                        id: id.into(),
                        label: tr(self.lang, lbl_k).into(),
                        icon,
                        selected: self.mode == m,
                    });
                    widgets.push(Widget::Label {
                        rect: Rect::new(x + 12.0, tile_y + tile_h + 4.0, tile_w - 24.0, 16.0),
                        text: tr(self.lang, desc_k).into(),
                        size: 11.0,
                        secondary: true,
                    });
                }

                // Options card + primary Capture trigger
                let opt_y = tile_y + tile_h + 26.0;
                let opt_h = 52.0_f32;
                widgets.push(Widget::Card {
                    rect: Rect::new(pad, opt_y, inner_w, opt_h),
                    children: vec![
                        Widget::SegmentedControl {
                            rect: Rect::new(pad + 12.0, opt_y + 10.0, 196.0, 32.0),
                            id: "delay".into(),
                            items: vec![
                                tr(self.lang, "timer_off").into(),
                                "3s".into(),
                                "5s".into(),
                            ],
                            selected: self.delay_idx,
                        },
                        Widget::CheckBox {
                            rect: Rect::new(pad + 224.0, opt_y + 12.0, 162.0, 28.0),
                            id: "include_pointer".into(),
                            label: tr(self.lang, "include_cursor").into(),
                            checked: self.include_pointer,
                        },
                        Widget::CheckBox {
                            rect: Rect::new(pad + 394.0, opt_y + 12.0, 168.0, 28.0),
                            id: "auto_copy".into(),
                            label: tr(self.lang, "auto_copy").into(),
                            checked: self.auto_copy,
                        },
                        Widget::Button {
                            rect: Rect::new(pad + inner_w - 160.0, opt_y + 9.0, 148.0, 34.0),
                            id: "capture".into(),
                            label: tr(self.lang, "capture_btn").into(),
                            primary: true,
                        },
                    ],
                });

                // Recent Screenshots header + Open Folder button
                let rec_hdr_y = ctx.titlebar_height + 206.0;
                widgets.push(Widget::Label {
                    rect: Rect::new(pad, rec_hdr_y, 260.0, 22.0),
                    text: tr(self.lang, "recent_title").into(),
                    size: 14.0,
                    secondary: false,
                });
                widgets.push(Widget::Button {
                    rect: Rect::new(ctx.width - pad - 134.0, rec_hdr_y - 4.0, 134.0, 28.0),
                    id: "open_folder".into(),
                    label: tr(self.lang, "open_folder").into(),
                    primary: false,
                });
            }

            ViewMode::Editor => {
                let pad = 20.0_f32;
                let bar1_y = ctx.titlebar_height + 8.0;
                let bar2_y = bar1_y + 42.0;
                let right_x = ctx.width - pad;

                widgets.push(Widget::Button {
                    rect: Rect::new(pad, bar1_y, 76.0, 32.0),
                    id: "back".into(),
                    label: tr(self.lang, "back").into(),
                    primary: false,
                });

                let tools: Vec<String> = Tool::ALL
                    .iter()
                    .map(|t| tr(self.lang, t.i18n_key()).to_string())
                    .collect();
                let seg_w = (right_x - 360.0 - (pad + 86.0)).clamp(340.0, 580.0);
                widgets.push(Widget::SegmentedControl {
                    rect: Rect::new(pad + 86.0, bar1_y, seg_w, 32.0),
                    id: "tool".into(),
                    items: tools,
                    selected: self.tool.index(),
                });

                widgets.push(Widget::Button {
                    rect: Rect::new(right_x - 344.0, bar1_y, 78.0, 32.0),
                    id: "undo".into(),
                    label: tr(self.lang, "undo").into(),
                    primary: false,
                });
                widgets.push(Widget::Button {
                    rect: Rect::new(right_x - 260.0, bar1_y, 78.0, 32.0),
                    id: "redo".into(),
                    label: tr(self.lang, "redo").into(),
                    primary: false,
                });
                widgets.push(Widget::Button {
                    rect: Rect::new(right_x - 176.0, bar1_y, 84.0, 32.0),
                    id: "copy".into(),
                    label: tr(self.lang, "copy").into(),
                    primary: false,
                });
                widgets.push(Widget::Button {
                    rect: Rect::new(right_x - 86.0, bar1_y, 86.0, 32.0),
                    id: "save".into(),
                    label: tr(self.lang, "save").into(),
                    primary: self.doc.as_ref().is_some_and(|d| d.dirty),
                });

                // Secondary contextual strip: colors, stroke S/M/L, crop/text action, dims/delete
                let mut sx = pad;
                for (i, col) in SWATCH_COLORS.iter().enumerate() {
                    widgets.push(Widget::Swatch {
                        rect: Rect::new(sx, bar2_y + 4.0, 22.0, 22.0),
                        id: format!("swatch:{i}"),
                        color: *col,
                        selected: self.color_idx == i,
                    });
                    sx += 28.0;
                }
                widgets.push(Widget::SegmentedControl {
                    rect: Rect::new(sx + 8.0, bar2_y, 108.0, 30.0),
                    id: "stroke".into(),
                    items: vec!["S".into(), "M".into(), "L".into()],
                    selected: self.stroke.index(),
                });

                let ctx_x = sx + 128.0;
                if self.tool == Tool::Crop {
                    widgets.push(Widget::Button {
                        rect: Rect::new(ctx_x, bar2_y, 92.0, 30.0),
                        id: "crop_apply".into(),
                        label: tr(self.lang, "apply_crop").into(),
                        primary: true,
                    });
                    widgets.push(Widget::Button {
                        rect: Rect::new(ctx_x + 100.0, bar2_y, 78.0, 30.0),
                        id: "crop_reset".into(),
                        label: tr(self.lang, "reset_crop").into(),
                        primary: false,
                    });
                } else if self.pending_text_pos.is_some() {
                    widgets.push(Widget::TextInput {
                        rect: Rect::new(ctx_x, bar2_y, 210.0, 30.0),
                        id: "text_input".into(),
                        text: self.text_draft.clone(),
                        placeholder: tr(self.lang, "text_placeholder").into(),
                    });
                    widgets.push(Widget::Button {
                        rect: Rect::new(ctx_x + 216.0, bar2_y, 74.0, 30.0),
                        id: "text_place".into(),
                        label: tr(self.lang, "place_text").into(),
                        primary: true,
                    });
                } else {
                    widgets.push(Widget::Label {
                        rect: Rect::new(ctx_x, bar2_y + 6.0, 290.0, 18.0),
                        text: tr(self.lang, "editor_hint").into(),
                        size: 11.5,
                        secondary: true,
                    });
                }

                if let Some(doc) = &self.doc {
                    let (ow, oh) = doc.output_dimensions();
                    let dirty_mark = if doc.dirty { " •" } else { "" };
                    widgets.push(Widget::Label {
                        rect: Rect::new(right_x - 190.0, bar2_y + 6.0, 108.0, 18.0),
                        text: format!("{ow}×{oh}{dirty_mark}"),
                        size: 11.5,
                        secondary: true,
                    });
                    widgets.push(Widget::Button {
                        rect: Rect::new(right_x - 76.0, bar2_y, 76.0, 30.0),
                        id: "delete_shot".into(),
                        label: tr(self.lang, "delete").into(),
                        primary: false,
                    });
                }
            }
        }

        if let Some(msg) = self.active_status() {
            let tw = (msg.len() as f32 * 7.6 + 44.0).clamp(180.0, 380.0);
            widgets.push(Widget::Toast {
                rect: Rect::new((ctx.width - tw) * 0.5, ctx.height - 52.0, tw, 36.0),
                text: msg.to_string(),
            });
        }

        widgets
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("mode:region", _) => self.mode = CaptureMode::Region,
            ("mode:window", _) => self.mode = CaptureMode::Window,
            ("mode:full", _) => self.mode = CaptureMode::Full,
            ("delay", ActionValue::Index(idx)) => self.delay_idx = idx.min(2),
            ("include_pointer", ActionValue::Bool(v)) => self.include_pointer = v,
            ("auto_copy", ActionValue::Bool(v)) => self.auto_copy = v,
            ("capture", _) => self.start_capture(),
            ("open_folder", _) => {
                let dir = screenshots_dir();
                let _ = fs::create_dir_all(&dir);
                let _ = Command::new("rage-files").arg(dir).spawn();
            }
            ("back", _) => {
                self.pending_text_pos = None;
                self.pending_crop = None;
                self.drag = None;
                self.view_mode = ViewMode::Home;
                self.refresh_recent();
            }
            ("tool", ActionValue::Index(idx)) => {
                if self.tool == Tool::Text {
                    self.pending_text_pos = None;
                    self.text_draft.clear();
                }
                self.tool = Tool::from_index(idx);
                if self.tool == Tool::Crop && self.pending_crop.is_none() {
                    self.pending_crop = self.doc.as_ref().and_then(|d| d.crop);
                }
            }
            ("stroke", ActionValue::Index(idx)) => {
                self.stroke = StrokePreset::from_index(idx);
            }
            (id, _) if id.starts_with("swatch:") => {
                if let Ok(idx) = id["swatch:".len()..].parse::<usize>() {
                    self.color_idx = idx.min(SWATCH_COLORS.len() - 1);
                }
            }
            ("undo", _) => {
                if let Some(doc) = &mut self.doc {
                    doc.undo();
                }
            }
            ("redo", _) => {
                if let Some(doc) = &mut self.doc {
                    doc.redo();
                }
            }
            ("copy", _) => {
                if self.doc.is_some() {
                    self.pending_clip_copy = true;
                }
            }
            ("save", _) => {
                if self.doc.is_some() {
                    self.pending_save = true;
                }
            }
            ("crop_apply", _) => self.commit_pending_crop(),
            ("crop_reset", _) => {
                self.pending_crop = None;
                if let Some(doc) = &mut self.doc {
                    doc.apply_crop(None);
                }
            }
            ("text_place", _) => self.commit_text_draft(),
            ("delete_shot", _) => {
                if let Some(doc) = self.doc.take() {
                    let _ = fs::remove_file(&doc.path);
                }
                self.view_mode = ViewMode::Home;
                self.refresh_recent();
                self.set_status(tr(self.lang, "status_deleted"));
            }
            _ => {}
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id != "text_input" {
            return;
        }
        match key {
            KeyInput::Char(ch) if !ch.is_control() => self.text_draft.push(ch),
            KeyInput::Backspace => {
                self.text_draft.pop();
            }
            KeyInput::Enter => self.commit_text_draft(),
            _ => {}
        }
    }

    fn on_shortcut_key_ex(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        shift: bool,
        focused_input: Option<&str>,
    ) -> bool {
        if self.view_mode != ViewMode::Editor {
            return false;
        }
        let raw = sym.raw();
        if raw == 0xff1b {
            // Escape
            if self.pending_text_pos.is_some() {
                self.pending_text_pos = None;
                self.text_draft.clear();
                return true;
            }
            if self.tool == Tool::Crop {
                self.pending_crop = None;
                self.tool = Tool::Arrow;
                return true;
            }
            return false;
        }
        if (raw == 0xff0d || raw == 0xff8d)
            && focused_input != Some("text_input")
            && self.tool == Tool::Crop
        {
            self.commit_pending_crop();
            return true;
        }
        if ctrl {
            match raw {
                0x63 | 0x43 => {
                    self.pending_clip_copy = true;
                    return true;
                }
                0x73 | 0x53 => {
                    self.pending_save = true;
                    return true;
                }
                0x7a | 0x5a if shift => {
                    if let Some(doc) = &mut self.doc {
                        return doc.redo();
                    }
                }
                0x7a | 0x5a => {
                    if let Some(doc) = &mut self.doc {
                        return doc.undo();
                    }
                }
                0x79 | 0x59 => {
                    if let Some(doc) = &mut self.doc {
                        return doc.redo();
                    }
                }
                _ => {}
            }
        }
        if focused_input.is_none() && (0x31..=0x38).contains(&raw) {
            let idx = (raw - 0x31) as usize;
            self.tool = Tool::from_index(idx);
            return true;
        }
        false
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, w: f32, h: f32) -> bool {
        if button != 1 {
            return false;
        }
        if self.view_mode == ViewMode::Home {
            let clicked = self
                .recent_rects
                .iter()
                .find(|(r, _)| r.contains(px, py))
                .map(|(_, p)| p.clone());
            if let Some(path) = clicked {
                self.open_editor_path(&path);
                return true;
            }
            return false;
        }
        let Some(vp) = self.current_viewport(w, h, self.last_titlebar_h) else {
            return false;
        };
        if !vp.img_rect.contains(px, py) {
            return false;
        }
        let (max_w, max_h) = {
            let doc = self.doc.as_ref().expect("doc present");
            (doc.width() as f32, doc.height() as f32)
        };
        let (ix, iy) = vp.screen_to_image(px, py, max_w, max_h);

        if self.tool == Tool::Text {
            self.pending_text_pos = Some((ix, iy));
            self.text_draft.clear();
            self.focus_request = Some("text_input".into());
            return true;
        }
        self.drag = Some(match self.tool {
            Tool::Arrow => DragKind::Arrow { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Rect => DragKind::Rect { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Pen => DragKind::Pen { points: vec![(ix, iy)] },
            Tool::Highlight => DragKind::Highlight { points: vec![(ix, iy)] },
            Tool::Blur => DragKind::Blur { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Pixelate => DragKind::Pixelate { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Crop => DragKind::Crop { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Text => return false,
        });
        true
    }

    fn on_viewport_motion(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        if self.view_mode != ViewMode::Editor || self.drag.is_none() {
            return false;
        }
        let Some(vp) = self.current_viewport(w, h, self.last_titlebar_h) else {
            return false;
        };
        let (max_w, max_h) = {
            let doc = self.doc.as_ref().expect("doc present");
            (doc.width() as f32, doc.height() as f32)
        };
        let (ix, iy) = vp.screen_to_image(px, py, max_w, max_h);
        let Some(drag) = &mut self.drag else {
            return false;
        };
        match drag {
            DragKind::Arrow { x1, y1, .. }
            | DragKind::Rect { x1, y1, .. }
            | DragKind::Blur { x1, y1, .. }
            | DragKind::Pixelate { x1, y1, .. }
            | DragKind::Crop { x1, y1, .. } => {
                *x1 = ix;
                *y1 = iy;
            }
            DragKind::Pen { points } | DragKind::Highlight { points } => {
                let append = points
                    .last()
                    .is_none_or(|(lx, ly)| (ix - lx).hypot(iy - ly) >= 2.0);
                if append {
                    points.push((ix, iy));
                }
            }
        }
        true
    }

    fn on_viewport_release(&mut self, _px: f32, _py: f32, button: u32, _w: f32, _h: f32) -> bool {
        if button != 1 || self.view_mode != ViewMode::Editor {
            return false;
        }
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if let DragKind::Crop { x0, y0, x1, y1 } = drag {
            if let Some(doc) = &self.doc {
                self.pending_crop = CropRect { x0, y0, x1, y1 }
                    .normalized(doc.width() as f32, doc.height() as f32);
            }
            return true;
        }
        let ann = {
            let doc = self.doc.as_ref().expect("doc present");
            self.drag_to_annotation(&drag, doc)
        };
        if let (Some(ann), Some(doc)) = (ann, &mut self.doc) {
            doc.push_annotation(ann);
        }
        true
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        match self.view_mode {
            ViewMode::Home => self.draw_home_overlay(canvas, fonts, ui, width, height),
            ViewMode::Editor => self.draw_editor_overlay(canvas, fonts, width, height),
        }
    }
}

fn screenshots_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("Pictures").join("Screenshots")
}

fn default_screenshot_path() -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    screenshots_dir().join(format!("Screenshot_{secs}.png"))
}

fn load_recent_screenshots(dir: &Path, limit: usize) -> Vec<RecentShot> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
            if ext != "png" && ext != "jpg" && ext != "jpeg" {
                return None;
            }
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, path))
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .into_iter()
        .take(limit)
        .map(|(_, path)| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "screenshot.png".into());
            let dims = image_dimensions(&path);
            let thumb = load_image_file(&path, 380, 220, false);
            RecentShot {
                path,
                name,
                dims,
                thumb,
            }
        })
        .collect()
}

fn parse_cli_args(args: &[String]) -> CliAction {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--edit" => {
                if let Some(p) = args.get(i + 1) {
                    return CliAction::Edit(PathBuf::from(p));
                }
            }
            "--region" => return CliAction::Capture(CaptureMode::Region),
            "--window" => return CliAction::Capture(CaptureMode::Window),
            "--full" => return CliAction::Capture(CaptureMode::Full),
            arg if !arg.starts_with('-') => {
                let p = PathBuf::from(arg);
                if p.exists() {
                    return CliAction::Edit(p);
                }
            }
            _ => {}
        }
        i += 1;
    }
    CliAction::Home
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = parse_cli_args(&args);
    let _ = run_app(ScreenshotApp::new(cli), 1040, 700);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_and_edit_paths() {
        assert_eq!(parse_cli_args(&[]), CliAction::Home);
        assert_eq!(
            parse_cli_args(&["--region".into()]),
            CliAction::Capture(CaptureMode::Region)
        );
        assert_eq!(
            parse_cli_args(&["--window".into()]),
            CliAction::Capture(CaptureMode::Window)
        );
        assert_eq!(
            parse_cli_args(&["--full".into()]),
            CliAction::Capture(CaptureMode::Full)
        );
        assert_eq!(
            parse_cli_args(&["--edit".into(), "/shots/shot.png".into()]),
            CliAction::Edit(PathBuf::from("/shots/shot.png"))
        );
    }

    #[test]
    fn translations_provide_nonempty_strings_across_languages() {
        for lang in [Lang::En, Lang::Ru, Lang::Uk] {
            for key in [
                "app_title",
                "mode_region",
                "mode_window",
                "mode_full",
                "tool_arrow",
                "tool_blur",
                "tool_crop",
                "save",
                "copy",
            ] {
                assert!(!tr(lang, key).is_empty(), "missing key {key} for {lang:?}");
            }
        }
    }
}
