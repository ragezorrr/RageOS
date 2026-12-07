//! Pure-Rust SVG (`resvg` / `usvg`) and raster image (`image`) decoder + XDG icon theme lookup.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use image::imageops::FilterType;
use rage_theme::{Color, WallpaperFill};
use resvg::{tiny_skia, usvg};

/// Premultiplied ARGB8888 (`[B, G, R, A]`) rasterized image buffer.
#[derive(Debug, Clone)]
pub struct PremulImage {
    pub width: i32,
    pub height: i32,
    pub data: Vec<u8>,
}

/// Converts a `tiny_skia::Pixmap` (premultiplied RGBA) to premultiplied ARGB8888 (`[B, G, R, A]`).
fn pixmap_to_premul_bgra(pixmap: &tiny_skia::Pixmap) -> PremulImage {
    let src = pixmap.data();
    let mut data = Vec::with_capacity(src.len());
    for px in src.as_chunks::<4>().0 {
        data.push(px[2]); // B
        data.push(px[1]); // G
        data.push(px[0]); // R
        data.push(px[3]); // A
    }
    PremulImage {
        width: pixmap.width() as i32,
        height: pixmap.height() as i32,
        data,
    }
}

/// Rasterizes raw SVG bytes in pure Rust using `usvg` + `resvg`,
/// optionally overriding `.ColorScheme-Text` and `currentColor` for symbolic theme recoloring.
pub fn render_svg_bytes(
    svg_bytes: &[u8],
    width: i32,
    height: i32,
    tint_color: Option<Color>,
) -> Option<PremulImage> {
    if svg_bytes.is_empty() || width <= 0 || height <= 0 {
        return None;
    }

    let style_sheet = tint_color.map(|c| {
        let hex = format!(
            "#{:02x}{:02x}{:02x}",
            (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        );
        format!(".ColorScheme-Text {{ color: {hex} !important; }} svg {{ color: {hex} !important; }}")
    });

    let opt = usvg::Options {
        style_sheet,
        ..Default::default()
    };

    let tree = usvg::Tree::from_data(svg_bytes, &opt).ok()?;
    let svg_sz = tree.size();
    let sx = width as f32 / svg_sz.width().max(1.0);
    let sy = height as f32 / svg_sz.height().max(1.0);

    let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32)?;
    let transform = tiny_skia::Transform::from_scale(sx, sy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut out = pixmap_to_premul_bgra(&pixmap);
    // Fallback for SVGs using hardcoded dark #363636 fills without CSS classes:
    // if requested symbolic tint is bright, recolor monochrome strokes cleanly.
    if let Some(tint) = tint_color {
        recolor_monochrome_if_unclassed(svg_bytes, &mut out.data, tint);
    }
    Some(out)
}

fn recolor_monochrome_if_unclassed(svg_bytes: &[u8], bgra: &mut [u8], tint: Color) {
    let text = String::from_utf8_lossy(svg_bytes);
    if text.contains("currentColor") {
        return;
    }
    let tr = tint.r.clamp(0.0, 1.0);
    let tg = tint.g.clamp(0.0, 1.0);
    let tb = tint.b.clamp(0.0, 1.0);
    for px in bgra.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            continue;
        }
        let af = a as f32 / 255.0;
        px[0] = (tb * af * 255.0).round() as u8;
        px[1] = (tg * af * 255.0).round() as u8;
        px[2] = (tr * af * 255.0).round() as u8;
    }
}

/// Loads any image file (JPEG/PNG/WebP/SVG) into premultiplied ARGB8888 pixels in pure Rust.
pub fn load_image_file(
    path: &Path,
    target_w: i32,
    target_h: i32,
    cover: bool,
) -> Option<PremulImage> {
    if !path.exists() {
        return None;
    }
    if path.extension().and_then(|e| e.to_str()) == Some("svg") && target_w > 0 && target_h > 0 {
        if let Ok(bytes) = fs::read(path) {
            return render_svg_bytes(&bytes, target_w, target_h, None);
        }
    }

    let dyn_img = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;

    let src_w = dyn_img.width() as i32;
    let src_h = dyn_img.height() as i32;
    if src_w <= 0 || src_h <= 0 {
        return None;
    }

    let rgba = if target_w > 0 && target_h > 0 && (src_w != target_w || src_h != target_h) {
        let sx = target_w as f32 / src_w as f32;
        let sy = target_h as f32 / src_h as f32;
        let scale = if cover { sx.max(sy) } else { sx.min(sy) };
        let mut sw = (src_w as f32 * scale).round().max(1.0) as u32;
        let mut sh = (src_h as f32 * scale).round().max(1.0) as u32;
        if cover {
            sw = sw.max(target_w as u32);
            sh = sh.max(target_h as u32);
        }
        let mut resized = image::imageops::resize(&dyn_img.to_rgba8(), sw, sh, FilterType::Triangle);
        if cover {
            let cw = (target_w as u32).min(sw);
            let ch = (target_h as u32).min(sh);
            let ox = (sw - cw) / 2;
            let oy = (sh - ch) / 2;
            image::imageops::crop(&mut resized, ox, oy, cw, ch).to_image()
        } else {
            resized
        }
    } else {
        dyn_img.to_rgba8()
    };

    rgba_to_premul_bgra(rgba)
}

fn rgba_to_premul_bgra(rgba: image::RgbaImage) -> Option<PremulImage> {
    let w = rgba.width() as i32;
    let h = rgba.height() as i32;
    let raw = rgba.into_raw();
    let mut data = Vec::with_capacity(raw.len());
    for px in raw.as_chunks::<4>().0 {
        let a = px[3];
        if a == 255 {
            data.push(px[2]);
            data.push(px[1]);
            data.push(px[0]);
            data.push(255);
        } else {
            let af = a as f32 / 255.0;
            data.push((px[2] as f32 * af).round() as u8);
            data.push((px[1] as f32 * af).round() as u8);
            data.push((px[0] as f32 * af).round() as u8);
            data.push(a);
        }
    }

    Some(PremulImage {
        width: w,
        height: h,
        data,
    })
}

fn fill_premul_canvas(width: i32, height: i32, bg: Color) -> Vec<u8> {
    let r = (bg.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (bg.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (bg.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for _ in 0..(width as usize * height as usize) {
        data.push(b);
        data.push(g);
        data.push(r);
        data.push(255);
    }
    data
}

fn composite_premul_centered(fg: &PremulImage, target_w: i32, target_h: i32, bg: Color) -> PremulImage {
    let mut dst = fill_premul_canvas(target_w, target_h, bg);
    let ox = (target_w - fg.width) / 2;
    let oy = (target_h - fg.height) / 2;
    let copy_x0 = ox.max(0);
    let copy_y0 = oy.max(0);
    let copy_x1 = (ox + fg.width).min(target_w);
    let copy_y1 = (oy + fg.height).min(target_h);
    for y in copy_y0..copy_y1 {
        let sy = y - oy;
        for x in copy_x0..copy_x1 {
            let sx = x - ox;
            let si = ((sy * fg.width + sx) * 4) as usize;
            let di = ((y * target_w + x) * 4) as usize;
            let sa = fg.data[si + 3];
            if sa == 255 {
                dst[di..di + 4].copy_from_slice(&fg.data[si..si + 4]);
            } else if sa > 0 {
                let inv = 1.0 - sa as f32 / 255.0;
                for c in 0..3 {
                    dst[di + c] =
                        (fg.data[si + c] as f32 + dst[di + c] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                }
                dst[di + 3] = 255;
            }
        }
    }
    PremulImage {
        width: target_w,
        height: target_h,
        data: dst,
    }
}

/// Loads a desktop/greeter wallpaper according to `WallpaperFill` (`Fill`, `Fit`, `Stretch`, `Center`),
/// filling any letterbox/pillarbox area with `bg`.
pub fn load_wallpaper_file(
    path: &Path,
    target_w: i32,
    target_h: i32,
    fill: WallpaperFill,
    bg: Color,
) -> Option<PremulImage> {
    if !path.exists() || target_w <= 0 || target_h <= 0 {
        return None;
    }
    if fill == WallpaperFill::Fill {
        return load_image_file(path, target_w, target_h, true);
    }
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
        let bytes = fs::read(path).ok()?;
        let tree = usvg::Tree::from_data(&bytes, &usvg::Options::default()).ok()?;
        let svg_sz = tree.size();
        let src_w = svg_sz.width().max(1.0);
        let src_h = svg_sz.height().max(1.0);
        let (rw, rh) = match fill {
            WallpaperFill::Stretch => (target_w, target_h),
            WallpaperFill::Fit => {
                let s = (target_w as f32 / src_w).min(target_h as f32 / src_h);
                (
                    (src_w * s).round().max(1.0) as i32,
                    (src_h * s).round().max(1.0) as i32,
                )
            }
            WallpaperFill::Center => (src_w.round().max(1.0) as i32, src_h.round().max(1.0) as i32),
            WallpaperFill::Fill => unreachable!(),
        };
        let rendered = render_svg_bytes(&bytes, rw, rh, None)?;
        return Some(composite_premul_centered(&rendered, target_w, target_h, bg));
    }

    let dyn_img = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let rgba = dyn_img.to_rgba8();
    let src_w = rgba.width() as i32;
    let src_h = rgba.height() as i32;
    if src_w <= 0 || src_h <= 0 {
        return None;
    }

    let fg_rgba = match fill {
        WallpaperFill::Stretch => {
            if src_w == target_w && src_h == target_h {
                rgba
            } else {
                image::imageops::resize(&rgba, target_w as u32, target_h as u32, FilterType::Triangle)
            }
        }
        WallpaperFill::Fit => {
            let s = (target_w as f32 / src_w as f32).min(target_h as f32 / src_h as f32);
            let sw = (src_w as f32 * s).round().max(1.0) as u32;
            let sh = (src_h as f32 * s).round().max(1.0) as u32;
            if sw == rgba.width() && sh == rgba.height() {
                rgba
            } else {
                image::imageops::resize(&rgba, sw, sh, FilterType::Triangle)
            }
        }
        WallpaperFill::Center => rgba,
        WallpaperFill::Fill => unreachable!(),
    };

    let fg = rgba_to_premul_bgra(fg_rgba)?;
    Some(composite_premul_centered(&fg, target_w, target_h, bg))
}

/// Resolves asset files (wallpapers, avatars, icon themes) across local dev workspace and `/usr/share`.
pub fn resolve_asset_path(kind_dir: &str, name: &str) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.is_absolute() && direct.exists() {
        return Some(direct.to_path_buf());
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("assets").join(kind_dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            roots.push(p.join("assets").join(kind_dir));
            roots.push(p.join("../share/rageos").join(kind_dir));
            roots.push(p.join("../../assets").join(kind_dir));
            roots.push(p.join("../../../assets").join(kind_dir));
        }
    }
    roots.push(PathBuf::from(format!("/usr/share/rageos/{kind_dir}")));
    roots.push(PathBuf::from("/usr/share/backgrounds/rageos"));

    for root in roots {
        let candidate = root.join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn icon_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(&home).join(".local/share/icons/RageOS"));
        roots.push(PathBuf::from(&home).join(".local/share/icons/hicolor"));
        roots.push(PathBuf::from(&home).join(".local/share/icons"));
        roots.push(PathBuf::from(&home).join(".local/share/flatpak/exports/share/icons/hicolor"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors().take(4) {
            let cand = anc.join("assets/icons");
            if cand.is_dir() && !roots.contains(&cand) {
                roots.push(cand);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            for anc in p.ancestors().take(6) {
                let cand = anc.join("assets/icons");
                if cand.is_dir() && !roots.contains(&cand) {
                    roots.push(cand);
                }
            }
        }
    }
    roots.push(PathBuf::from("/usr/share/icons/RageOS"));
    roots.push(PathBuf::from("/usr/share/icons/hicolor"));
    roots.push(PathBuf::from("/usr/share/icons/Adwaita"));
    roots.push(PathBuf::from("/usr/share/pixmaps"));
    roots.push(PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor"));
    roots
}

#[derive(Hash, PartialEq, Eq)]
struct IconCacheKey {
    name: String,
    px: i32,
    tint_rgb: Option<[u8; 3]>,
}

const MAX_ICON_CACHE_ENTRIES: usize = 512;
const MAX_ICON_PATH_CACHE_ENTRIES: usize = 1024;

static ICON_CACHE: OnceLock<Mutex<HashMap<IconCacheKey, Option<Arc<PremulImage>>>>> =
    OnceLock::new();
static ICON_PATH_CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();

fn insert_bounded<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, key: K, val: V, max_entries: usize) {
    if !map.contains_key(&key) && map.len() >= max_entries {
        map.clear();
    }
    map.insert(key, val);
}

/// Clears cached icon-lookup misses (`None`) so newly installed applications immediately get icons.
pub fn invalidate_missing_icons() {
    if let Some(cache) = ICON_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.retain(|_, val| val.is_some());
        }
    }
    if let Some(paths) = ICON_PATH_CACHE.get() {
        if let Ok(mut guard) = paths.lock() {
            guard.retain(|_, val| val.is_some());
        }
    }
}

fn find_icon_file(name: &str) -> Option<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\\') {
        return None;
    }
    let path_cache = ICON_PATH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = path_cache.lock() {
        if let Some(hit) = guard.get(trimmed) {
            return hit.clone();
        }
    }
    let found = find_icon_file_uncached(trimmed);
    if let Ok(mut guard) = path_cache.lock() {
        insert_bounded(&mut guard, trimmed.to_string(), found.clone(), MAX_ICON_PATH_CACHE_ENTRIES);
    }
    found
}

fn find_icon_file_uncached(trimmed: &str) -> Option<PathBuf> {
    // Support absolute paths directly specified in `.desktop` `Icon=` fields.
    if trimmed.starts_with('/') {
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
        return None;
    }
    let clean = trimmed.trim_end_matches(".svg").trim_end_matches(".png");
    if clean.is_empty() || clean.contains('/') {
        return None;
    }
    let svg_subdirs = [
        "apps/scalable",
        "scalable/apps",
        "places/scalable",
        "devices/scalable",
        "actions/22",
        "actions/24",
        "actions/16",
        "actions/symbolic",
        "status/22",
        "status/24",
        "status/symbolic",
        "places/22",
        "places/24",
        "places/symbolic",
        "mimetypes/scalable",
    ];
    let png_subdirs = [
        "256x256/apps",
        "128x128/apps",
        "512x512/apps",
        "64x64/apps",
        "48x48/apps",
    ];
    let roots = icon_search_roots();
    for root in &roots {
        for sub in svg_subdirs {
            let p = root.join(sub).join(format!("{clean}.svg"));
            if p.exists() {
                return Some(p);
            }
        }
        let direct_svg = root.join(format!("{clean}.svg"));
        if direct_svg.exists() {
            return Some(direct_svg);
        }
    }
    for root in &roots {
        for sub in png_subdirs {
            let p = root.join(sub).join(format!("{clean}.png"));
            if p.exists() {
                return Some(p);
            }
        }
        let direct_png = root.join(format!("{clean}.png"));
        if direct_png.exists() {
            return Some(direct_png);
        }
    }
    None
}

/// Looks up and caches a shared rasterized XDG icon at `size_px x size_px`.
pub fn load_cached_icon_arc(
    icon_names: &[&str],
    size_px: i32,
    tint_color: Option<Color>,
) -> Option<Arc<PremulImage>> {
    let px = size_px.max(8);
    let tint_rgb = tint_color.map(|c| {
        [
            (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    });

    let cache = ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cache_name = icon_names.join("|");
    let key = IconCacheKey {
        name: cache_name,
        px,
        tint_rgb,
    };

    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }

    let mut rendered = None;
    for candidate in icon_names {
        if let Some(path) = find_icon_file(candidate) {
            if path.extension().and_then(|e| e.to_str()) == Some("svg") {
                if let Ok(bytes) = fs::read(&path) {
                    if let Some(img) = render_svg_bytes(&bytes, px, px, tint_color) {
                        rendered = Some(Arc::new(img));
                        break;
                    }
                }
            } else if let Some(img) = load_image_file(&path, px, px, false) {
                rendered = Some(Arc::new(img));
                break;
            }
        }
    }

    if let Ok(mut guard) = cache.lock() {
        insert_bounded(&mut guard, key, rendered.clone(), MAX_ICON_CACHE_ENTRIES);
    }
    rendered
}

/// Looks up and caches a rasterized XDG SVG icon at `size_px x size_px`.
pub fn load_cached_icon(
    icon_names: &[&str],
    size_px: i32,
    tint_color: Option<Color>,
) -> Option<PremulImage> {
    load_cached_icon_arc(icon_names, size_px, tint_color).map(|a| (*a).clone())
}

/// Saves raw RGBA8888 pixels to a PNG file in pure Rust (optionally flipping rows vertically for GL FBOs).
pub fn save_rgba_png(
    path: &Path,
    width: u32,
    height: u32,
    rgba: &[u8],
    flip_y: bool,
) -> Result<(), String> {
    save_rgba_png_cropped(path, width, height, rgba, flip_y, None)
}

/// Saves a full or cropped `(x, y, w, h)` rectangle from raw RGBA8888 pixels to a PNG file in pure Rust.
pub fn save_rgba_png_cropped(
    path: &Path,
    width: u32,
    height: u32,
    rgba: &[u8],
    flip_y: bool,
    crop: Option<(u32, u32, u32, u32)>,
) -> Result<(), String> {
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if width == 0 || height == 0 || rgba.len() < expected {
        return Err("invalid RGBA buffer dimensions".into());
    }
    let (cx, cy, cw, ch) = match crop {
        Some((x, y, w, h)) => {
            let x = x.min(width.saturating_sub(1));
            let y = y.min(height.saturating_sub(1));
            let w = w.max(1).min(width - x);
            let h = h.max(1).min(height - y);
            (x, y, w, h)
        }
        None => (0, 0, width, height),
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let src_row_bytes = (width as usize) * 4;
    let dst_row_bytes = (cw as usize) * 4;
    let mut out = vec![0u8; (ch as usize).saturating_mul(dst_row_bytes)];
    for row in 0..(ch as usize) {
        let src_y = if flip_y {
            (height as usize) - 1 - (cy as usize + row)
        } else {
            cy as usize + row
        };
        let src_off = src_y * src_row_bytes + (cx as usize) * 4;
        let dst_off = row * dst_row_bytes;
        out[dst_off..dst_off + dst_row_bytes].copy_from_slice(&rgba[src_off..src_off + dst_row_bytes]);
    }
    let img = image::RgbaImage::from_raw(cw, ch, out)
        .ok_or_else(|| "failed to construct RgbaImage".to_string())?;
    img.save(path).map_err(|e| e.to_string())
}

/// Encodes straight RGBA8888 pixel data into an in-memory PNG byte stream.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if width == 0 || height == 0 || rgba.len() < expected {
        return Err("invalid RGBA buffer dimensions".into());
    }
    let mut out = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(&mut out);
    enc.write_image(&rgba[..expected], width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Reads `(width, height)` image dimensions without decoding full pixel buffers.
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Encodes straight RGBA8888 pixels to a PNG byte stream and inserts PNG `tEXt` metadata chunks.
pub fn encode_rgba_png_with_text(
    width: u32,
    height: u32,
    rgba: &[u8],
    text_chunks: &[(&str, &str)],
) -> Result<Vec<u8>, String> {
    let png = encode_rgba_png(width, height, rgba)?;
    if text_chunks.is_empty() || png.len() < 33 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return Ok(png);
    }
    // Insert right after the 25-byte IHDR chunk (8-byte sig + 4 len + 4 type + 13 data + 4 crc = 33).
    let ihdr_end = 33usize;
    let mut out = Vec::with_capacity(png.len() + text_chunks.len() * 64);
    out.extend_from_slice(&png[..ihdr_end]);
    for (k, v) in text_chunks {
        let mut payload = Vec::with_capacity(k.len() + 1 + v.len());
        payload.extend_from_slice(k.as_bytes());
        payload.push(0);
        payload.extend_from_slice(v.as_bytes());
        let len = u32::try_from(payload.len()).map_err(|_| "tEXt chunk too large".to_string())?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(&payload);
        let mut crc_buf = Vec::with_capacity(4 + payload.len());
        crc_buf.extend_from_slice(b"tEXt");
        crc_buf.extend_from_slice(&payload);
        out.extend_from_slice(&png_crc32(&crc_buf).to_be_bytes());
    }
    out.extend_from_slice(&png[ihdr_end..]);
    Ok(out)
}

/// Reads a `tEXt` metadata chunk value for `key` from a PNG file header (stopping before `IDAT`).
pub fn read_png_text_chunk(path: &Path, key: &str) -> Option<String> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 16 * 1024];
    let n = f.read(&mut buf).ok()?;
    let data = &buf[..n];
    if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut pos = 8usize;
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(len)?;
        if payload_end + 4 > data.len() {
            break;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        if kind == b"tEXt" {
            let chunk = &data[payload_start..payload_end];
            if let Some(nul) = chunk.iter().position(|&b| b == 0) {
                if &chunk[..nul] == key.as_bytes() {
                    return String::from_utf8(chunk[nul + 1..].to_vec()).ok();
                }
            }
        }
        pos = payload_end + 4;
    }
    None
}

fn draw_font_line(
    font: &fontdue::Font,
    rgba: &mut [u8],
    img_w: u32,
    img_h: u32,
    text: &str,
    px_size: f32,
    start_x: f32,
    baseline_y: f32,
    fg: [u8; 3],
) {
    let mut pen_x = start_x;
    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px_size);
        let gx0 = (pen_x + metrics.xmin as f32).round() as i32;
        let gy0 = (baseline_y - metrics.height as f32 - metrics.ymin as f32).round() as i32;
        for row in 0..metrics.height {
            let py = gy0 + row as i32;
            if py < 0 || py >= img_h as i32 {
                continue;
            }
            for col in 0..metrics.width {
                let px = gx0 + col as i32;
                if px < 0 || px >= img_w as i32 {
                    continue;
                }
                let cov = bitmap[row * metrics.width + col];
                if cov == 0 {
                    continue;
                }
                let a = cov as u32;
                let inv = 255 - a;
                let idx = ((py as u32 * img_w + px as u32) * 4) as usize;
                rgba[idx] = ((rgba[idx] as u32 * inv + fg[0] as u32 * a) / 255) as u8;
                rgba[idx + 1] = ((rgba[idx + 1] as u32 * inv + fg[1] as u32 * a) / 255) as u8;
                rgba[idx + 2] = ((rgba[idx + 2] as u32 * inv + fg[2] as u32 * a) / 255) as u8;
                rgba[idx + 3] = 255;
            }
        }
        pen_x += metrics.advance_width;
    }
}

/// Renders a `.ttf` / `.otf` font specimen as a premultiplied image for thumbnails or Quick Preview.
pub fn render_font_specimen(
    path: &Path,
    width: u32,
    height: u32,
    dark: bool,
) -> Option<PremulImage> {
    if width == 0 || height == 0 {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()?;
    let bg: [u8; 4] = if dark {
        [34, 38, 46, 255]
    } else {
        [244, 246, 250, 255]
    };
    let fg: [u8; 3] = if dark { [238, 242, 248] } else { [24, 28, 36] };
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for px in rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&bg);
    }

    if width <= 160 {
        let sz = (height as f32 * 0.56).clamp(24.0, 72.0);
        let sample = "Aa";
        let total_w: f32 = sample
            .chars()
            .map(|c| font.metrics(c, sz).advance_width)
            .sum();
        let sx = ((width as f32 - total_w) * 0.5).max(4.0);
        let by = height as f32 * 0.68;
        draw_font_line(&font, &mut rgba, width, height, sample, sz, sx, by, fg);
    } else {
        let lines = [
            (38.0, 56.0, "Aa Bb Cc Dd Ee Ff Gg"),
            (22.0, 102.0, "0123456789  !@#$%&*()"),
            (20.0, 146.0, "The quick brown fox jumps over the lazy dog"),
            (16.0, 188.0, "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
            (16.0, 222.0, "abcdefghijklmnopqrstuvwxyz"),
            (16.0, 258.0, "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ"),
        ];
        for (sz, by, line) in lines {
            if by < height as f32 - 8.0 {
                draw_font_line(&font, &mut rgba, width, height, line, sz, 20.0, by, fg);
            }
        }
    }

    // `bg` has alpha 255 everywhere, so straight RGBA == premultiplied RGBA.
    Some(PremulImage {
        width: width as i32,
        height: height as i32,
        data: rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_symbolic_svg_with_css_colorscheme_tint() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
            <style>.ColorScheme-Text { color: #363636; }</style>
            <rect width="16" height="16" fill="currentColor" class="ColorScheme-Text"/>
        </svg>"#;
        let blue = Color::from_rgb_hex(0x3385FF);
        let img = render_svg_bytes(svg, 16, 16, Some(blue)).expect("render svg");
        assert_eq!(img.width, 16);
        assert_eq!(img.height, 16);
        let idx = (8 * 16 + 8) * 4;
        assert_eq!(img.data[idx], 255);
        assert_eq!(img.data[idx + 1], 133);
        assert_eq!(img.data[idx + 2], 51);
        assert_eq!(img.data[idx + 3], 255);
    }

    #[test]
    fn saves_cropped_rgba_png_with_exact_subregion_pixels() {
        // 4x4 RGBA image where pixel (x, y) stores (x * 40, y * 50, 200, 255)
        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x * 40, y * 50, 200, 255]);
            }
        }
        let path = std::env::temp_dir().join("rageos-crop-test.png");
        save_rgba_png_cropped(&path, 4, 4, &rgba, false, Some((1, 2, 2, 2)))
            .expect("cropped png should save");
        let decoded = image::open(&path).expect("saved png should decode").to_rgba8();
        let _ = fs::remove_file(&path);
        assert_eq!(decoded.dimensions(), (2, 2));
        // Top-left of crop corresponds to source (1, 2)
        assert_eq!(decoded.get_pixel(0, 0).0, [40, 100, 200, 255]);
        // Bottom-right of crop corresponds to source (2, 3)
        assert_eq!(decoded.get_pixel(1, 1).0, [80, 150, 200, 255]);
    }

    #[test]
    fn encodes_rgba_to_in_memory_png_bytes() {
        let rgba = [255u8, 0, 128, 255, 10, 20, 30, 255, 0, 0, 0, 0, 40, 50, 60, 255];
        let encoded = encode_rgba_png(2, 2, &rgba).expect("encode png");
        let decoded = image::load_from_memory(&encoded).expect("decode png").to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 128, 255]);
    }

    #[test]
    fn png_text_chunks_roundtrip() {
        let rgba = [120u8, 130, 140, 255, 10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255];
        let encoded = encode_rgba_png_with_text(
            2,
            2,
            &rgba,
            &[("Thumb::URI", "file:///tmp/a.png"), ("Thumb::MTime", "1700000000")],
        )
        .expect("encode with tEXt");
        let path = std::env::temp_dir().join(format!("rage_png_text_{}.png", std::process::id()));
        fs::write(&path, &encoded).unwrap();
        assert_eq!(
            read_png_text_chunk(&path, "Thumb::URI").as_deref(),
            Some("file:///tmp/a.png")
        );
        assert_eq!(
            read_png_text_chunk(&path, "Thumb::MTime").as_deref(),
            Some("1700000000")
        );
        let decoded = image::open(&path).expect("valid png").to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn loads_wallpaper_in_fill_fit_stretch_and_center_modes() {
        let mut rgba = Vec::with_capacity(8 * 4 * 4);
        for _ in 0..(8 * 4) {
            rgba.extend_from_slice(&[240, 80, 20, 255]);
        }
        let path = std::env::temp_dir().join("rageos-wp-modes-test.png");
        save_rgba_png(&path, 8, 4, &rgba, false).expect("save test wallpaper");
        let bg = Color::from_rgb_hex(0x102030);

        // Fill & Stretch produce exact target dimensions filled by image
        let filled = load_wallpaper_file(&path, 16, 16, WallpaperFill::Fill, bg).unwrap();
        let stretched = load_wallpaper_file(&path, 16, 16, WallpaperFill::Stretch, bg).unwrap();
        assert_eq!((filled.width, filled.height), (16, 16));
        assert_eq!((stretched.width, stretched.height), (16, 16));
        assert_eq!(&stretched.data[0..4], &[20, 80, 240, 255]);

        // Fit 8x4 into 16x16 scales cleanly to 16x8 centered vertically with letterbox bg at top/bottom
        let fitted = load_wallpaper_file(&path, 16, 16, WallpaperFill::Fit, bg).unwrap();
        assert_eq!((fitted.width, fitted.height), (16, 16));
        assert_eq!(&fitted.data[0..4], &[0x30, 0x20, 0x10, 255]);
        let center_idx = (8 * 16 + 8) * 4;
        assert_eq!(&fitted.data[center_idx..center_idx + 4], &[20, 80, 240, 255]);

        // Center keeps native 8x4 unscaled inside 16x16, padded with bg at (0, 0) and (2, 8)
        let centered = load_wallpaper_file(&path, 16, 16, WallpaperFill::Center, bg).unwrap();
        assert_eq!((centered.width, centered.height), (16, 16));
        let edge_idx = (8 * 16 + 2) * 4;
        assert_eq!(&centered.data[edge_idx..edge_idx + 4], &[0x30, 0x20, 0x10, 255]);
        assert_eq!(&centered.data[center_idx..center_idx + 4], &[20, 80, 240, 255]);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn bounded_cache_evicts_when_reaching_capacity() {
        let mut map = HashMap::new();
        for i in 0..8 {
            insert_bounded(&mut map, i, i * 10, 4);
        }
        assert!(map.len() <= 4);
        assert_eq!(map.get(&7), Some(&70));
    }
}
