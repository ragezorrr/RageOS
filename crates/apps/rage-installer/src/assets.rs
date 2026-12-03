//! Installer SVG assets, XDG theme icons, and preset account avatar discovery/caching.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use rage_theme::Color;
use rage_ui::{load_cached_icon, load_image_file, render_svg_bytes, PremulImage};

/// RageOS hero emblem SVG (`168×78` natural aspect) rendered on Welcome and Progress hero pages.
const HERO_LOGO_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="168" height="78" viewBox="0 0 168 78">
  <defs>
    <linearGradient id="rageGrad" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#00C0FF"/>
      <stop offset="52%" stop-color="#3385FF"/>
      <stop offset="100%" stop-color="#5558FF"/>
    </linearGradient>
    <linearGradient id="rageSheen" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFFFFF" stop-opacity="0.34"/>
      <stop offset="100%" stop-color="#FFFFFF" stop-opacity="0.0"/>
    </linearGradient>
  </defs>
  <rect x="46" y="3" width="76" height="72" rx="22" fill="url(#rageGrad)"/>
  <rect x="46" y="3" width="76" height="36" rx="22" fill="url(#rageSheen)"/>
  <path d="M68 55V23h18.5c7.8 0 13 4.3 13 11.1 0 5.1-3 8.8-7.8 10.1L101 55h-9.2l-8.1-9.9H76V55h-8zm8-16.5h9.6c3.7 0 5.9-1.6 5.9-4.5s-2.2-4.4-5.9-4.4H76v8.9z" fill="#FFFFFF"/>
</svg>"##;

/// Warning sign SVG used inside destructive `Callout` banners.
const WARNING_SIGN_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 24 24">
  <path fill="currentColor" fill-rule="evenodd" d="M10.27 3.9a2 2 0 0 1 3.46 0l8 13.9A2 2 0 0 1 20 20.8H4a2 2 0 0 1-1.73-3l8-13.9ZM12 8.5a1 1 0 0 0-1 1v4.2a1 1 0 0 0 2 0V9.5a1 1 0 0 0-1-1Zm0 7.4a1.15 1.15 0 1 0 0 2.3 1.15 1.15 0 0 0 0-2.3Z"/>
</svg>"##;

/// Checkmark SVG rendered inside `ChoiceRow` and the success `Badge`.
const CHECK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 24 24">
  <path fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" d="M5 12.5l4.5 4.5L19 7.5"/>
</svg>"##;

/// Close cross SVG rendered inside the failure `Badge`.
const CLOSE_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 24 24">
  <path fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" d="M6.5 6.5l11 11M17.5 6.5l-11 11"/>
</svg>"##;

fn avatar_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("assets/avatars"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            dirs.push(p.join("assets/avatars"));
            dirs.push(p.join("../share/rageos/avatars"));
            dirs.push(p.join("../../assets/avatars"));
            dirs.push(p.join("../../../assets/avatars"));
        }
    }
    dirs.push(PathBuf::from("/usr/share/rageos/avatars"));
    dirs
}

/// Lists all preset account avatar image paths in deterministic sorted order.
pub fn discover_account_pictures() -> Vec<PathBuf> {
    for dir in avatar_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut pics: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && matches!(
                        p.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
                        Some("jpg" | "jpeg" | "png" | "webp")
                    )
            })
            .collect();
        pics.sort();
        if !pics.is_empty() {
            return pics;
        }
    }
    Vec::new()
}

/// Cached rasterized images (hero logo, glyphs, icons, and preset avatars).
#[derive(Default)]
pub struct AssetCache {
    hero_logo: Option<PremulImage>,
    avatars: HashMap<(PathBuf, i32), Option<PremulImage>>,
    glyphs: HashMap<(String, i32, [u8; 3]), Option<PremulImage>>,
}

impl AssetCache {
    pub fn hero_logo(&mut self) -> Option<&PremulImage> {
        if self.hero_logo.is_none() {
            self.hero_logo = render_svg_bytes(HERO_LOGO_SVG, 168, 78, None);
        }
        self.hero_logo.as_ref()
    }

    pub fn avatar(&mut self, path: &Path, size_px: i32) -> Option<&PremulImage> {
        let key = (path.to_path_buf(), size_px);
        self.avatars
            .entry(key)
            .or_insert_with(|| load_image_file(path, size_px, size_px, true))
            .as_ref()
    }

    pub fn tinted_glyph(&mut self, kind: &str, size_px: i32, color: Color) -> Option<&PremulImage> {
        let rgb = [
            (color.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (color.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (color.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
        let key = (kind.to_string(), size_px, rgb);
        self.glyphs
            .entry(key)
            .or_insert_with(|| {
                let svg = match kind {
                    "warning" => WARNING_SIGN_SVG,
                    "check" => CHECK_SVG,
                    "close" => CLOSE_SVG,
                    _ => return None,
                };
                render_svg_bytes(svg, size_px, size_px, Some(color))
            })
            .as_ref()
    }

    pub fn theme_icon(&self, logical_name: &str, size_px: i32) -> Option<PremulImage> {
        let candidates: &[&str] = match logical_name {
            "preferences-desktop-locale" => &["preferences-desktop-locale", "locale"],
            "drive-harddisk" => &["drive-harddisk", "rage-disks", "drive-harddisk-system"],
            "drive-harddisk-usb" => &[
                "drive-harddisk-usb",
                "drive-removable-media",
                "drive-harddisk",
                "rage-disks",
            ],
            "preferences-desktop-user" => &[
                "preferences-desktop-user",
                "userinfo",
                "system-users",
                "cs-user",
            ],
            "preferences-system-time" => &["preferences-system-time", "rage-clock"],
            "system-software-install" => &["system-software-install", "rage-launcher"],
            other => return load_cached_icon(&[other], size_px, None),
        };
        load_cached_icon(candidates, size_px, None)
    }
}
