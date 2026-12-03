//! Asynchronous thumbnail cache & `Space` Quick Preview preview overlay for `rage-files`.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    draw_squircle_icon, load_image_file, Canvas, FontCache, IconKind, PremulImage, Rect,
};

/// Returns `true` when `path` has a raster/vector image extension suitable for inline thumbnails.
pub fn is_thumbnail_image(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "svg" | "bmp" | "gif"
    )
}

pub struct ThumbnailCache {
    cache: HashMap<PathBuf, (i64, Option<Arc<PremulImage>>)>,
    pending: HashSet<PathBuf>,
    req_tx: mpsc::Sender<(PathBuf, i64)>,
    res_rx: mpsc::Receiver<(PathBuf, i64, Option<PremulImage>)>,
}

impl ThumbnailCache {
    pub fn new() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<(PathBuf, i64)>();
        let (res_tx, res_rx) = mpsc::channel::<(PathBuf, i64, Option<PremulImage>)>();
        std::thread::spawn(move || {
            while let Ok((path, mtime)) = req_rx.recv() {
                let img = load_image_file(&path, 96, 72, false);
                let _ = res_tx.send((path, mtime, img));
            }
        });
        Self {
            cache: HashMap::new(),
            pending: HashSet::new(),
            req_tx,
            res_rx,
        }
    }

    pub fn request_or_get(&mut self, path: &Path, modified_secs: i64) -> Option<Arc<PremulImage>> {
        if let Some((cached_mtime, img)) = self.cache.get(path) {
            if *cached_mtime == modified_secs {
                return img.clone();
            }
        }
        if !self.pending.contains(path) {
            if self.cache.len() > 256 {
                self.cache.clear();
            }
            let pb = path.to_path_buf();
            self.pending.insert(pb.clone());
            let _ = self.req_tx.send((pb, modified_secs));
        }
        None
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((path, mtime, img)) = self.res_rx.try_recv() {
            self.pending.remove(&path);
            self.cache.insert(path, (mtime, img.map(Arc::new)));
            changed = true;
        }
        changed
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

#[derive(Debug, Clone)]
pub enum QuickPreviewContent {
    Image(Arc<PremulImage>),
    Text(Vec<String>),
    Info {
        icon: IconKind,
        kind: String,
        size_lbl: String,
        modified_lbl: String,
    },
}

#[derive(Debug, Clone)]
pub struct QuickPreviewState {
    #[allow(dead_code)]
    pub path: PathBuf,
    pub name: String,
    pub subtitle: String,
    pub content: QuickPreviewContent,
}

impl QuickPreviewState {
    pub fn load(
        path: &Path,
        kind: &str,
        size_lbl: &str,
        modified_lbl: &str,
        icon: IconKind,
    ) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let subtitle = format!("{kind}  •  {size_lbl}  •  {modified_lbl}");

        let content = if path.is_file() && is_thumbnail_image(path) {
            if let Some(img) = load_image_file(path, 560, 360, false) {
                QuickPreviewContent::Image(Arc::new(img))
            } else {
                QuickPreviewContent::Info {
                    icon,
                    kind: kind.into(),
                    size_lbl: size_lbl.into(),
                    modified_lbl: modified_lbl.into(),
                }
            }
        } else if path.is_file() {
            if let Some(lines) = read_text_preview(path) {
                QuickPreviewContent::Text(lines)
            } else {
                QuickPreviewContent::Info {
                    icon,
                    kind: kind.into(),
                    size_lbl: size_lbl.into(),
                    modified_lbl: modified_lbl.into(),
                }
            }
        } else {
            QuickPreviewContent::Info {
                icon,
                kind: kind.into(),
                size_lbl: size_lbl.into(),
                modified_lbl: modified_lbl.into(),
            }
        };

        Self {
            path: path.to_path_buf(),
            name,
            subtitle,
            content,
        }
    }

    pub fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        theme: &RageTheme,
        width: f32,
        height: f32,
    ) {
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let palette = theme.palette();
        canvas.fill_rounded_rect(
            0.0,
            0.0,
            width,
            height,
            0.0,
            Color::from_rgba8(0, 0, 0, if is_dark { 112 } else { 68 }),
        );

        let cw = (width - 64.0).clamp(360.0, 560.0);
        let ch = (height - 72.0).clamp(260.0, 420.0);
        let cx = (width - cw) * 0.5;
        let cy = (height - ch) * 0.5;

        canvas.draw_soft_shadow(cx, cy, cw, ch, 18.0, 16, 6.0, if is_dark { 0.032 } else { 0.014 });
        let card_bg = if is_dark {
            Color::from_rgba8(30, 32, 38, 232)
        } else {
            Color::from_rgba8(252, 252, 254, 240)
        };
        canvas.fill_continuous_rect(cx, cy, cw, ch, 18.0, card_bg);
        canvas.stroke_continuous_rect(
            cx + 0.5,
            cy + 0.5,
            cw - 1.0,
            ch - 1.0,
            17.5,
            1.0,
            palette.shell_border,
        );

        let title = fonts.elide_text(&self.name, cw - 36.0, 14.5, true);
        canvas.draw_text_bold(fonts, &title, cx + 18.0, cy + 28.0, 14.5, palette.text_primary);
        let sub = fonts.elide_text(&self.subtitle, cw - 36.0, 12.0, false);
        canvas.draw_text(fonts, &sub, cx + 18.0, cy + 46.0, 12.0, palette.text_secondary);
        canvas.fill_rounded_rect(cx + 16.0, cy + 56.0, cw - 32.0, 1.0, 0.0, palette.separator);

        let body = Rect::new(cx + 18.0, cy + 66.0, cw - 36.0, ch - 104.0);
        match &self.content {
            QuickPreviewContent::Image(img) => {
                let scale = (body.w / img.width.max(1) as f32)
                    .min(body.h / img.height.max(1) as f32)
                    .min(1.0);
                let dw = (img.width as f32 * scale).max(24.0);
                let dh = (img.height as f32 * scale).max(24.0);
                let dx = body.x + (body.w - dw) * 0.5;
                let dy = body.y + (body.h - dh) * 0.5;
                canvas.fill_image_rounded(dx, dy, dw, dh, 10.0, img, 1.0);
            }
            QuickPreviewContent::Text(lines) => {
                canvas.fill_continuous_rect(
                    body.x,
                    body.y,
                    body.w,
                    body.h,
                    10.0,
                    palette.alt_surface_bg,
                );
                let clip = canvas.push_clip(body.x + 8.0, body.y + 6.0, body.w - 16.0, body.h - 12.0);
                let line_h = 16.5;
                let max_lines = ((body.h - 16.0) / line_h).floor().max(1.0) as usize;
                for (i, line) in lines.iter().take(max_lines).enumerate() {
                    let ly = body.y + 20.0 + i as f32 * line_h;
                    let elided = fonts.elide_text(line, body.w - 22.0, 11.5, false);
                    canvas.draw_text(fonts, &elided, body.x + 12.0, ly, 11.5, palette.text_primary);
                }
                canvas.restore_clip(clip);
            }
            QuickPreviewContent::Info {
                icon,
                kind,
                size_lbl,
                modified_lbl,
            } => {
                draw_squircle_icon(
                    canvas,
                    Rect::new(body.x + (body.w - 64.0) * 0.5, body.y + 26.0, 64.0, 64.0),
                    *icon,
                );
                let info1 = format!("{kind}  •  {size_lbl}");
                let w1 = fonts.measure_width(&info1, 13.0);
                canvas.draw_text(
                    fonts,
                    &info1,
                    body.x + (body.w - w1) * 0.5,
                    body.y + 114.0,
                    13.0,
                    palette.text_primary,
                );
                let info2 = format!("Modified: {modified_lbl}");
                let w2 = fonts.measure_width(&info2, 12.0);
                canvas.draw_text(
                    fonts,
                    &info2,
                    body.x + (body.w - w2) * 0.5,
                    body.y + 136.0,
                    12.0,
                    palette.text_secondary,
                );
            }
        }

        let hint = "Space or Esc to close  •  ← / → switch  •  Enter open";
        let hw = fonts.measure_width(hint, 11.5);
        canvas.draw_text(
            fonts,
            hint,
            cx + (cw - hw) * 0.5,
            cy + ch - 14.0,
            11.5,
            palette.text_secondary,
        );
    }
}

fn read_text_preview(path: &Path) -> Option<Vec<String>> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > 256 * 1024 {
        return None;
    }
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 8192];
    let n = f.read(&mut buf).ok()?;
    let slice = &buf[..n];
    if slice.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(slice).ok()?;
    let lines: Vec<String> = text
        .lines()
        .take(24)
        .map(|l| l.replace('\t', "    "))
        .collect();
    if lines.is_empty() {
        Some(vec!["(empty file)".into()])
    } else {
        Some(lines)
    }
}
