//! Asynchronous XDG disk thumbnail cache & `Space` Quick Preview overlay for `rage-files`.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::{mpsc, Arc},
};

use rage_sys::{
    archive::{is_archive_path, list_archive_entries, ArchiveEntryInfo},
    hash::md5_hex,
};
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    draw_squircle_icon, encode_rgba_png_with_text, image_dimensions, load_image_file,
    read_png_text_chunk, render_font_specimen, Canvas, FontCache, IconKind, PremulImage, Rect,
};

use crate::ops::format_size;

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

pub fn is_font_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "ttf" | "otf")
}

pub fn is_pdf_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

pub fn is_thumbnail_supported(path: &Path) -> bool {
    is_thumbnail_image(path) || is_font_file(path) || is_pdf_file(path)
}

fn xdg_thumbnail_dir() -> PathBuf {
    if let Ok(cache) = std::env::var("XDG_CACHE_HOME") {
        let t = cache.trim();
        if !t.is_empty() {
            return PathBuf::from(t).join("thumbnails/normal");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join(".cache/thumbnails/normal")
}

fn canonical_file_uri(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");
    for b in raw.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'_'
            | b'.'
            | b'~' => encoded.push(*b as char),
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    encoded
}

pub fn xdg_thumbnail_cache_path(path: &Path) -> PathBuf {
    let uri = canonical_file_uri(path);
    let key = md5_hex(uri.as_bytes());
    xdg_thumbnail_dir().join(format!("{key}.png"))
}

fn render_pdf_thumbnail(path: &Path) -> Option<PremulImage> {
    let tmp_dir = std::env::temp_dir();
    let prefix = tmp_dir.join(format!("rage_pdf_thumb_{}", std::process::id()));
    let png_out = PathBuf::from(format!("{}.png", prefix.display()));
    let _ = fs::remove_file(&png_out);
    if let Ok(out) = Command::new("pdftoppm")
        .args(["-png", "-f", "1", "-l", "1", "-singlefile", "-scale-to", "128"])
        .arg(path)
        .arg(&prefix)
        .output()
    {
        if out.status.success() && png_out.is_file() {
            let loaded = load_image_file(&png_out, 128, 128, false);
            let _ = fs::remove_file(&png_out);
            if loaded.is_some() {
                return loaded;
            }
        }
    }
    let _ = fs::remove_file(&png_out);

    // Pure-Rust stylized PDF page fallback card
    let w = 96i32;
    let h = 120i32;
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let border = x < 2 || x >= w - 2 || y < 2 || y >= h - 2;
            let header = y < 28;
            let rule = (y == 44 || y == 58 || y == 72 || y == 86) && x >= 14 && x <= w - 18;
            let col = if border {
                [190, 196, 206, 255]
            } else if header {
                [214, 58, 58, 255]
            } else if rule {
                [160, 168, 180, 255]
            } else {
                [246, 248, 252, 255]
            };
            data[idx..idx + 4].copy_from_slice(&col);
        }
    }
    Some(PremulImage {
        width: w,
        height: h,
        data,
    })
}

fn premul_to_straight_rgba(img: &PremulImage) -> Vec<u8> {
    let mut rgba = img.data.clone();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = f32::from(a) / 255.0;
            px[0] = (f32::from(px[0]) / af).min(255.0) as u8;
            px[1] = (f32::from(px[1]) / af).min(255.0) as u8;
            px[2] = (f32::from(px[2]) / af).min(255.0) as u8;
        }
    }
    rgba
}

fn generate_and_cache_thumbnail(path: &Path, mtime: i64) -> Option<PremulImage> {
    let cache_dir = xdg_thumbnail_dir();
    let in_thumb_cache = path.starts_with(&cache_dir);
    let cache_path = xdg_thumbnail_cache_path(path);
    if !in_thumb_cache && cache_path.is_file() {
        let mtime_ok = read_png_text_chunk(&cache_path, "Thumb::MTime")
            .and_then(|s| s.parse::<i64>().ok())
            .is_some_and(|cached| cached == mtime);
        if mtime_ok {
            if let Some(img) = load_image_file(&cache_path, 96, 72, false) {
                return Some(img);
            }
        }
    }

    let generated = if is_font_file(path) {
        render_font_specimen(path, 128, 128, true)
    } else if is_pdf_file(path) {
        render_pdf_thumbnail(path)
    } else {
        load_image_file(path, 128, 128, false)
    }?;

    if !in_thumb_cache {
        let uri = canonical_file_uri(path);
        let mtime_str = mtime.to_string();
        let straight = premul_to_straight_rgba(&generated);
        if let Ok(png) = encode_rgba_png_with_text(
            generated.width as u32,
            generated.height as u32,
            &straight,
            &[("Thumb::URI", &uri), ("Thumb::MTime", &mtime_str)],
        ) {
            if fs::create_dir_all(&cache_dir).is_ok() {
                let tmp = cache_path.with_extension(format!("tmp.{}", std::process::id()));
                if fs::write(&tmp, png).is_ok() {
                    let _ = fs::rename(&tmp, &cache_path);
                }
            }
        }
    }

    if is_font_file(path) || is_pdf_file(path) {
        Some(generated)
    } else {
        load_image_file(path, 96, 72, false).or(Some(generated))
    }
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
                let img = generate_and_cache_thumbnail(&path, mtime);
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
    Archive(Vec<ArchiveEntryInfo>),
    Hex(Vec<String>),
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
        let mut subtitle = format!("{kind}  •  {size_lbl}  •  {modified_lbl}");

        let content = if path.is_file() && is_thumbnail_image(path) {
            if let Some((iw, ih)) = image_dimensions(path) {
                subtitle = format!("{kind}  •  {iw} × {ih}  •  {size_lbl}  •  {modified_lbl}");
            }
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
        } else if path.is_file() && is_font_file(path) {
            if let Some(img) = render_font_specimen(path, 520, 300, true) {
                QuickPreviewContent::Image(Arc::new(img))
            } else {
                QuickPreviewContent::Info {
                    icon,
                    kind: kind.into(),
                    size_lbl: size_lbl.into(),
                    modified_lbl: modified_lbl.into(),
                }
            }
        } else if path.is_file() && is_archive_path(path) {
            match list_archive_entries(path, 60) {
                Ok(entries) => {
                    subtitle = format!(
                        "{kind}  •  {} entries  •  {size_lbl}  •  {modified_lbl}",
                        entries.len()
                    );
                    QuickPreviewContent::Archive(entries)
                }
                Err(_) => QuickPreviewContent::Info {
                    icon,
                    kind: kind.into(),
                    size_lbl: size_lbl.into(),
                    modified_lbl: modified_lbl.into(),
                },
            }
        } else if path.is_file() {
            if let Some(lines) = read_text_preview(path) {
                QuickPreviewContent::Text(lines)
            } else if let Some(hex_lines) = read_hex_preview(path) {
                QuickPreviewContent::Hex(hex_lines)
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
            QuickPreviewContent::Text(lines) | QuickPreviewContent::Hex(lines) => {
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
            QuickPreviewContent::Archive(entries) => {
                canvas.fill_continuous_rect(
                    body.x,
                    body.y,
                    body.w,
                    body.h,
                    10.0,
                    palette.alt_surface_bg,
                );
                let clip = canvas.push_clip(body.x + 8.0, body.y + 6.0, body.w - 16.0, body.h - 12.0);
                let line_h = 18.0;
                let max_lines = ((body.h - 16.0) / line_h).floor().max(1.0) as usize;
                if entries.is_empty() {
                    canvas.draw_text(
                        fonts,
                        "(empty archive)",
                        body.x + 12.0,
                        body.y + 22.0,
                        12.0,
                        palette.text_secondary,
                    );
                } else {
                    for (i, entry) in entries.iter().take(max_lines).enumerate() {
                        let ly = body.y + 20.0 + i as f32 * line_h;
                        let sz = if entry.is_dir {
                            "Folder".into()
                        } else {
                            format_size(entry.size_bytes)
                        };
                        let name = fonts.elide_text(&entry.name, body.w - 104.0, 11.5, false);
                        canvas.draw_text(fonts, &name, body.x + 12.0, ly, 11.5, palette.text_primary);
                        canvas.draw_text_tabular(
                            fonts,
                            &sz,
                            body.x + body.w - 76.0,
                            ly,
                            11.0,
                            palette.text_secondary,
                            false,
                        );
                    }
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
        .enumerate()
        .map(|(i, l)| format!("{:>2} | {}", i + 1, l.replace('\t', "    ")))
        .collect();
    if lines.is_empty() {
        Some(vec!["(empty file)".into()])
    } else {
        Some(lines)
    }
}

fn read_hex_preview(path: &Path) -> Option<Vec<String>> {
    let mut f = fs::File::open(path).ok()?;
    let mut buf = [0u8; 256];
    let n = f.read(&mut buf).ok()?;
    if n == 0 {
        return Some(vec!["(empty binary file)".into()]);
    }
    let mut lines = Vec::new();
    for (row, chunk) in buf[..n].chunks(16).enumerate() {
        let mut hex = String::with_capacity(48);
        let mut ascii = String::with_capacity(16);
        for (i, b) in chunk.iter().enumerate() {
            if i == 8 {
                hex.push(' ');
            }
            hex.push_str(&format!("{b:02x} "));
            ascii.push(if b.is_ascii_graphic() || *b == b' ' {
                *b as char
            } else {
                '.'
            });
        }
        lines.push(format!("{:04x}  {:<49} |{ascii}|", row * 16, hex));
    }
    Some(lines)
}
