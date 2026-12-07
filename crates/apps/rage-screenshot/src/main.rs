mod editor;
mod i18n;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use editor::{
    font_px_for_image, stroke_px_for_image, Annotation, CanvasViewport, CropRect, ImageDocument,
    Tool, SWATCH_COLORS,
};
use i18n::{detect_lang, tr, Lang};
use rage_proto::{
    dbus::{SHELL_PATH, SHELL_SERVICE},
    ThemeSnapshot,
};
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, run_app, ActionValue, Canvas, FontCache, KeyInput, Keysym, RageApp, Rect,
    UiContext, UiInteraction, Widget, WidgetAction, WindowOp,
};

const APP_ID: &str = "org.rageos.Screenshot";

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Capture(&'static str),
    Edit(PathBuf),
}

#[derive(Debug, Clone)]
enum DragKind {
    Arrow { x0: f32, y0: f32, x1: f32, y1: f32 },
    Rect { x0: f32, y0: f32, x1: f32, y1: f32 },
    Blur { x0: f32, y0: f32, x1: f32, y1: f32 },
    Crop { x0: f32, y0: f32, x1: f32, y1: f32 },
}

struct ScreenshotEditorApp {
    lang: Lang,
    theme: RageTheme,
    doc: ImageDocument,
    tool: Tool,
    color_idx: usize,
    drag: Option<DragKind>,
    pending_crop: Option<CropRect>,
    pending_text_pos: Option<(f32, f32)>,
    text_draft: String,
    focus_request: Option<String>,
    status_msg: Option<(String, Instant)>,
    last_titlebar_h: f32,
    pending_clip_copy: bool,
    pending_save: bool,
    pending_op: Option<WindowOp>,
}

impl ScreenshotEditorApp {
    fn open(path: &Path) -> Result<Self, String> {
        let doc = ImageDocument::load(path)?;
        Ok(Self {
            lang: detect_lang(),
            theme: RageTheme::default(),
            doc,
            tool: Tool::Arrow,
            color_idx: 0,
            drag: None,
            pending_crop: None,
            pending_text_pos: None,
            text_draft: String::new(),
            focus_request: None,
            status_msg: None,
            last_titlebar_h: 44.0,
            pending_clip_copy: false,
            pending_save: false,
            pending_op: None,
        })
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = Some((msg.into(), Instant::now() + Duration::from_secs(2)));
    }

    fn active_status(&self) -> Option<&str> {
        self.status_msg
            .as_ref()
            .and_then(|(m, until)| (*until > Instant::now()).then_some(m.as_str()))
    }

    fn canvas_area(&self, w: f32, h: f32, titlebar_h: f32) -> Rect {
        let top = titlebar_h + 50.0;
        let pad_x = 18.0_f32;
        let bottom_pad = 16.0_f32;
        Rect::new(
            pad_x,
            top,
            (w - pad_x * 2.0).max(120.0),
            (h - top - bottom_pad).max(120.0),
        )
    }

    fn viewport(&self, w: f32, h: f32, titlebar_h: f32) -> CanvasViewport {
        CanvasViewport::compute(
            self.canvas_area(w, h, titlebar_h),
            self.doc.width(),
            self.doc.height(),
            self.doc.crop,
            self.tool == Tool::Crop,
        )
    }

    fn current_color(&self) -> Color {
        SWATCH_COLORS[self.color_idx.min(SWATCH_COLORS.len() - 1)]
    }

    fn commit_text_draft(&mut self) {
        let trimmed = self.text_draft.trim().to_string();
        let col = self.current_color();
        if let Some((ix, iy)) = self.pending_text_pos.take() {
            if !trimmed.is_empty() {
                let sz = font_px_for_image(self.doc.width(), self.doc.height());
                self.doc.push_annotation(Annotation::Text {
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
        if let Some(crop) = self.pending_crop.take() {
            let norm = crop.normalized(self.doc.width() as f32, self.doc.height() as f32);
            self.doc.apply_crop(norm);
        }
        self.tool = Tool::Arrow;
    }

    fn drag_to_annotation(&self, drag: &DragKind) -> Option<Annotation> {
        let stroke = stroke_px_for_image(self.doc.width(), self.doc.height());
        let color = self.current_color();
        match drag {
            DragKind::Arrow { x0, y0, x1, y1 } if (x1 - x0).hypot(y1 - y0) >= 4.0 => {
                Some(Annotation::Arrow {
                    x0: *x0,
                    y0: *y0,
                    x1: *x1,
                    y1: *y1,
                    color,
                    stroke,
                })
            }
            DragKind::Rect { x0, y0, x1, y1 }
                if (x1 - x0).abs() >= 4.0 && (y1 - y0).abs() >= 4.0 =>
            {
                Some(Annotation::Rect {
                    x0: *x0,
                    y0: *y0,
                    x1: *x1,
                    y1: *y1,
                    color,
                    stroke,
                })
            }
            DragKind::Blur { x0, y0, x1, y1 }
                if (x1 - x0).abs() >= 6.0 && (y1 - y0).abs() >= 6.0 =>
            {
                Some(Annotation::Blur {
                    x0: *x0,
                    y0: *y0,
                    x1: *x1,
                    y1: *y1,
                    radius: 14,
                })
            }
            _ => None,
        }
    }
}

impl RageApp for ScreenshotEditorApp {
    fn title(&self) -> &str {
        tr(self.lang, "app_title")
    }

    fn app_id(&self) -> &str {
        APP_ID
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn take_window_op(&mut self) -> Option<WindowOp> {
        self.pending_op.take()
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        self.drag.is_some()
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.focus_request.take()
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.last_titlebar_h = ctx.titlebar_height;
        let pad = 18.0_f32;
        let bar_y = ctx.titlebar_height + 8.0;
        let right_x = ctx.width - pad;

        let (out_w, out_h) = self.doc.output_dimensions();
        let mut widgets = vec![Widget::TitleBar {
            rect: Rect::new(0.0, 0.0, ctx.width, ctx.titlebar_height),
            title: format!("{} — {}×{}", tr(self.lang, "app_title"), out_w, out_h),
            split_sidebar: None,
        }];

        let tools: Vec<String> = Tool::ALL
            .iter()
            .map(|t| tr(self.lang, t.i18n_key()).to_string())
            .collect();
        let right_w = 326.0_f32;
        let swatches_w = SWATCH_COLORS.len() as f32 * 28.0 + 8.0;
        let seg_w = (right_x - right_w - swatches_w - pad - 16.0).clamp(240.0, 400.0);
        widgets.push(Widget::SegmentedControl {
            rect: Rect::new(pad, bar_y, seg_w, 32.0),
            id: "tool".into(),
            items: tools,
            selected: self.tool.index(),
        });

        let mut sx = pad + seg_w + 14.0;
        for (i, col) in SWATCH_COLORS.iter().enumerate() {
            widgets.push(Widget::Swatch {
                rect: Rect::new(sx, bar_y + 5.0, 22.0, 22.0),
                id: format!("swatch:{i}"),
                color: *col,
                selected: self.color_idx == i,
            });
            sx += 28.0;
        }

        widgets.push(Widget::Button {
            rect: Rect::new(right_x - 322.0, bar_y, 74.0, 32.0),
            id: "undo".into(),
            label: tr(self.lang, "undo").into(),
            primary: false,
        });
        widgets.push(Widget::Button {
            rect: Rect::new(right_x - 242.0, bar_y, 74.0, 32.0),
            id: "redo".into(),
            label: tr(self.lang, "redo").into(),
            primary: false,
        });
        widgets.push(Widget::Button {
            rect: Rect::new(right_x - 162.0, bar_y, 78.0, 32.0),
            id: "copy".into(),
            label: tr(self.lang, "copy").into(),
            primary: false,
        });
        widgets.push(Widget::Button {
            rect: Rect::new(right_x - 78.0, bar_y, 78.0, 32.0),
            id: "save".into(),
            label: tr(self.lang, "save").into(),
            primary: self.doc.dirty,
        });

        let float_y = ctx.height - 52.0;
        if self.tool == Tool::Crop && (self.pending_crop.is_some() || self.doc.crop.is_some()) {
            let cx = ctx.width * 0.5;
            widgets.push(Widget::Button {
                rect: Rect::new(cx - 94.0, float_y, 90.0, 32.0),
                id: "crop_apply".into(),
                label: tr(self.lang, "apply_crop").into(),
                primary: true,
            });
            widgets.push(Widget::Button {
                rect: Rect::new(cx + 4.0, float_y, 90.0, 32.0),
                id: "crop_reset".into(),
                label: tr(self.lang, "reset_crop").into(),
                primary: false,
            });
        } else if self.pending_text_pos.is_some() {
            let cx = ctx.width * 0.5;
            widgets.push(Widget::TextInput {
                rect: Rect::new(cx - 148.0, float_y, 210.0, 32.0),
                id: "text_input".into(),
                text: self.text_draft.clone(),
                placeholder: tr(self.lang, "text_placeholder").into(),
            });
            widgets.push(Widget::Button {
                rect: Rect::new(cx + 68.0, float_y, 80.0, 32.0),
                id: "text_place".into(),
                label: tr(self.lang, "place_text").into(),
                primary: true,
            });
        }

        if let Some(msg) = self.active_status() {
            let tw = (msg.len() as f32 * 7.6 + 44.0).clamp(170.0, 320.0);
            widgets.push(Widget::Toast {
                rect: Rect::new((ctx.width - tw) * 0.5, ctx.height - 52.0, tw, 34.0),
                text: msg.to_string(),
            });
        }

        widgets
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("tool", ActionValue::Index(idx)) => {
                if self.tool == Tool::Text {
                    self.pending_text_pos = None;
                    self.text_draft.clear();
                }
                self.tool = Tool::from_index(idx);
                if self.tool == Tool::Crop && self.pending_crop.is_none() {
                    self.pending_crop = self.doc.crop;
                }
            }
            (id, _) if id.starts_with("swatch:") => {
                if let Ok(idx) = id["swatch:".len()..].parse::<usize>() {
                    self.color_idx = idx.min(SWATCH_COLORS.len() - 1);
                }
            }
            ("undo", _) => {
                self.doc.undo();
            }
            ("redo", _) => {
                self.doc.redo();
            }
            ("copy", _) => self.pending_clip_copy = true,
            ("save", _) => self.pending_save = true,
            ("crop_apply", _) => self.commit_pending_crop(),
            ("crop_reset", _) => {
                self.pending_crop = None;
                self.doc.apply_crop(None);
            }
            ("text_place", _) => self.commit_text_draft(),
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
        let raw = sym.raw();
        if raw == 0xff1b {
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
            self.pending_op = Some(WindowOp::Close);
            return true;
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
                0x79 | 0x59 => return self.doc.redo(),
                0x7a | 0x5a => {
                    return if shift {
                        self.doc.redo()
                    } else {
                        self.doc.undo()
                    };
                }
                _ => {}
            }
        }
        if focused_input.is_none() && (0x31..=0x35).contains(&raw) {
            self.tool = Tool::from_index((raw - 0x31) as usize);
            return true;
        }
        false
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, w: f32, h: f32) -> bool {
        if button != 0x110 && button != 1 {
            return false;
        }
        let vp = self.viewport(w, h, self.last_titlebar_h);
        if !vp.img_rect.contains(px, py) {
            return false;
        }
        let (ix, iy) = vp.screen_to_image(px, py, self.doc.width() as f32, self.doc.height() as f32);

        if self.tool == Tool::Text {
            self.pending_text_pos = Some((ix, iy));
            self.text_draft.clear();
            self.focus_request = Some("text_input".into());
            return true;
        }
        self.drag = Some(match self.tool {
            Tool::Arrow => DragKind::Arrow { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Rect => DragKind::Rect { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Blur => DragKind::Blur { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Crop => DragKind::Crop { x0: ix, y0: iy, x1: ix, y1: iy },
            Tool::Text => return false,
        });
        true
    }

    fn on_viewport_motion(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        if self.drag.is_none() {
            return false;
        }
        let vp = self.viewport(w, h, self.last_titlebar_h);
        let (ix, iy) = vp.screen_to_image(px, py, self.doc.width() as f32, self.doc.height() as f32);
        if let Some(
            DragKind::Arrow { x1, y1, .. }
            | DragKind::Rect { x1, y1, .. }
            | DragKind::Blur { x1, y1, .. }
            | DragKind::Crop { x1, y1, .. },
        ) = &mut self.drag
        {
            *x1 = ix;
            *y1 = iy;
        }
        true
    }

    fn on_viewport_release(&mut self, _px: f32, _py: f32, button: u32, _w: f32, _h: f32) -> bool {
        if button != 0x110 && button != 1 {
            return false;
        }
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if let DragKind::Crop { x0, y0, x1, y1 } = drag {
            self.pending_crop = CropRect { x0, y0, x1, y1 }
                .normalized(self.doc.width() as f32, self.doc.height() as f32);
            return true;
        }
        if let Some(ann) = self.drag_to_annotation(&drag) {
            self.doc.push_annotation(ann);
        }
        true
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        _ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        if self.pending_clip_copy {
            self.pending_clip_copy = false;
            if self.doc.copy_png_to_clipboard(fonts).is_ok() {
                self.set_status(tr(self.lang, "status_copied"));
            }
        }
        if self.pending_save {
            self.pending_save = false;
            let path = self.doc.path.clone();
            if self.doc.save_to_path(fonts, &path).is_ok() {
                let _ = self.doc.copy_png_to_clipboard(fonts);
                self.set_status(tr(self.lang, "status_saved_copied"));
            }
        }

        let area = self.canvas_area(width, height, self.last_titlebar_h);
        let vp = self.viewport(width, height, self.last_titlebar_h);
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
        let img_w = self.doc.width();
        let img_h = self.doc.height();
        let doc_crop = self.doc.crop;
        let preview = self.doc.preview_full(fonts);
        let prev_clip = canvas.push_clip(r.x, r.y, r.w, r.h);
        let sx = -vp.src_origin.0 * vp.scale;
        let sy = -vp.src_origin.1 * vp.scale;
        canvas.blit_premul_bgra(
            r.x + sx,
            r.y + sy,
            img_w as f32 * vp.scale,
            img_h as f32 * vp.scale,
            preview,
            1.0,
        );
        canvas.restore_clip(prev_clip);

        if let Some(drag) = &self.drag {
            let prev_clip = canvas.push_clip(r.x, r.y, r.w, r.h);
            let to_scr = |ix: f32, iy: f32| -> (f32, f32) {
                (
                    r.x + (ix - vp.src_origin.0) * vp.scale,
                    r.y + (iy - vp.src_origin.1) * vp.scale,
                )
            };
            let stroke_scr = (stroke_px_for_image(img_w, img_h) * vp.scale).max(1.5);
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
                    let rw = (sx1 - sx0).abs();
                    let rh = (sy1 - sy0).abs();
                    if rw >= 2.0 && rh >= 2.0 {
                        canvas.stroke_rounded_rect(
                            sx0.min(sx1),
                            sy0.min(sy1),
                            rw,
                            rh,
                            6.0,
                            stroke_scr,
                            col,
                        );
                    }
                }
                DragKind::Blur { x0, y0, x1, y1 } => {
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
            }
        }

        if let Some((ix, iy)) = self.pending_text_pos {
            let (sx, sy) = vp.image_to_screen(ix, iy);
            canvas.fill_circle(sx, sy, 4.5, self.current_color());
            canvas.stroke_circle(sx, sy, 5.5, 1.5, Color::from_rgb_hex(0xFFFFFF));
            if !self.text_draft.is_empty() {
                let sz = (font_px_for_image(img_w, img_h) * vp.scale).max(10.0);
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

fn trigger_compositor_capture(mode: &str) {
    let mode = mode.to_string();
    let _ = futures_lite::future::block_on(async move {
        let conn = zbus::Connection::session().await.ok()?;
        let _ = conn
            .call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some(SHELL_SERVICE),
                "StartScreenshot",
                &(mode, String::new(), false, String::new()),
            )
            .await
            .ok()?;
        Some(())
    });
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
            "--region" => return CliAction::Capture("region"),
            "--window" => return CliAction::Capture("window"),
            "--full" => return CliAction::Capture("fullscreen"),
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
    CliAction::Capture("interactive")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_cli_args(&args) {
        CliAction::Capture(mode) => trigger_compositor_capture(mode),
        CliAction::Edit(path) => {
            if let Ok(app) = ScreenshotEditorApp::open(&path) {
                let _ = run_app(app, 920, 620);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_flags_and_edit_paths() {
        assert_eq!(parse_cli_args(&[]), CliAction::Capture("interactive"));
        assert_eq!(parse_cli_args(&["--region".into()]), CliAction::Capture("region"));
        assert_eq!(parse_cli_args(&["--window".into()]), CliAction::Capture("window"));
        assert_eq!(parse_cli_args(&["--full".into()]), CliAction::Capture("fullscreen"));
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
                "tool_arrow",
                "tool_rect",
                "tool_text",
                "tool_blur",
                "tool_crop",
                "undo",
                "copy",
                "save",
            ] {
                assert!(!tr(lang, key).is_empty(), "missing key {key} for {lang:?}");
            }
        }
    }
}
