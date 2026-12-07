//! Wallpaper loading, contrast strip luminance analysis, user avatar, and backdrop blur pipeline integration.

use std::time::{Duration, Instant};

use rage_theme::{Color, DockStyle, RageTheme, ThemeMode, WallpaperFill};
use rage_ui::{load_image_file, load_wallpaper_file, resolve_asset_path, PremulImage};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::WaylandSurfaceRenderElement,
                Kind,
            },
            gles::{element::PixelShaderElement, GlesRenderer},
        },
    },
    desktop::space::SpaceRenderElements,
    utils::{Logical, Physical, Point, Size, Transform},
};

use super::{ActiveOverlay, ShellRenderElement, ShellState};
use crate::shell_ui::render_topbar_scrim;

impl ShellState {
    pub(super) fn backdrop_has_extra_frosted(&self) -> bool {
        self.overlay != ActiveOverlay::None
            || self.open_menu.is_some()
            || !self.toasts.is_empty()
            || self.osd.is_some()
            || self.screenshot_preview.is_some()
            || self.snap_preview.is_some()
    }

    pub(super) fn needs_medium_deep_tiers(&self) -> bool {
        self.overlay != ActiveOverlay::None
            || self.open_menu.is_some()
            || !self.toasts.is_empty()
    }

    pub(super) fn backdrop_promotion_needed(&self) -> bool {
        let dock_revealed = self.backdrop_dock_was_hidden && !self.dock_is_hidden();
        let overlay_entered = !self.backdrop_overlay_active && self.backdrop_has_extra_frosted();
        dock_revealed || overlay_entered
    }

    pub fn mark_backdrop_dirty(&mut self) {
        self.backdrop_dirty = true;
        self.backdrop_content_dirty = false;
        self.backdrop_stale = false;
        for view in self.outputs.values_mut() {
            view.backdrop_dirty = true;
            view.backdrop_content_dirty = false;
            view.backdrop_stale = false;
        }
    }

    pub fn mark_backdrop_content_dirty(&mut self) {
        if !self.backdrop_dirty {
            self.backdrop_content_dirty = true;
        }
        for view in self.outputs.values_mut() {
            if !view.backdrop_dirty {
                view.backdrop_content_dirty = true;
            }
        }
    }

    pub fn mark_backdrop_stale(&mut self) {
        self.backdrop_stale = true;
        self.backdrop_tiers_valid = false;
        for view in self.outputs.values_mut() {
            view.backdrop_stale = true;
            view.backdrop_tiers_valid = false;
        }
    }


    pub(super) fn ensure_wallpaper_loaded(&mut self, theme: &RageTheme) {
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let fill_idx = theme.prefs.wallpaper_fill.min(3);
        let scale_pct = if self.active_output.is_empty() {
            theme.prefs.display_scale_pct.clamp(100, 200)
        } else {
            (self.active_output_scale * 100.0).round().clamp(100.0, 400.0) as u16
        };
        let floating = matches!(theme.shell.dock_style, DockStyle::Floating);
        let reduce_transparency = theme.prefs.reduce_transparency;
        let key = (
            theme.wallpaper_path.clone(),
            self.output_size,
            is_dark,
            fill_idx,
            scale_pct,
            reduce_transparency,
            floating,
        );
        if self.wallpaper_loaded_key == key {
            return;
        }
        self.wallpaper_loaded_key = key;
        self.wallpaper_buf = None;
        self.topbar_scrim_buf = None;
        self.mark_backdrop_dirty();
        self.topbar_dirty = true;
        self.dock_dirty = true;
        self.ui_dirty = true;

        let scale = scale_pct as f64 / 100.0;
        let phys_w = ((self.output_size.w.max(1) as f64) * scale).round().max(1.0) as i32;
        let phys_h = ((self.output_size.h.max(1) as f64) * scale).round().max(1.0) as i32;
        let letterbox_bg = if is_dark {
            Color::from_rgb_hex(0x0D0E12)
        } else {
            Color::from_rgb_hex(0x14151A)
        };
        let fill = WallpaperFill::from_index(fill_idx);

        if let Some(path) = resolve_asset_path("wallpapers", &theme.wallpaper_path) {
            if let Some(img) = load_wallpaper_file(&path, phys_w, phys_h, fill, letterbox_bg) {
                let strip_h_phys =
                    ((theme.shell.topbar_height as f64) * scale).round().max(1.0) as i32;
                let dock_h_phys =
                    ((theme.shell.dock_height as f64) * scale).round().max(1.0) as i32;
                if reduce_transparency {
                    self.model.top_light_fg = is_dark;
                    self.model.top_gradient = false;
                } else {
                    let (light_fg, gradient) = analyze_wallpaper_top_strip(&img, strip_h_phys);
                    self.model.top_light_fg = light_fg;
                    self.model.top_gradient = gradient;
                    if gradient {
                        self.topbar_scrim_buf =
                            Some(render_topbar_scrim(self.output_size.w, light_fg));
                    }
                }
                self.model.dock_light_fg = analyze_wallpaper_dock_strip(
                    &img,
                    dock_h_phys,
                    is_dark,
                    floating,
                    reduce_transparency,
                );
                self.wallpaper_buf = Some(MemoryRenderBuffer::from_slice(
                    &img.data,
                    Fourcc::Argb8888,
                    (img.width, img.height),
                    1,
                    Transform::Normal,
                    None,
                ));
                return;
            }
        }
        self.model.top_light_fg = is_dark;
        self.model.top_gradient = false;
        self.model.dock_light_fg = is_dark;
    }


    /// Synchronizes edge-trigger tracking flags when `prepare_backdrop` is skipped on steady frames.
    pub fn sync_backdrop_tracking_flags(&mut self) {
        self.backdrop_overlay_active = self.backdrop_has_extra_frosted();
        self.backdrop_dock_was_hidden = self.dock_is_hidden();
    }

    /// Returns `true` only when `prepare_backdrop` actually needs to re-run the Kawase FBO blur pass.
    pub fn will_update_backdrop(&self) -> bool {
        if self.blur_tex.is_none() || self.shaders.is_none() || self.wallpaper_buf.is_none() {
            return true;
        }
        let need_medium_deep = self.needs_medium_deep_tiers();
        let overlay_entered = !self.backdrop_overlay_active && self.backdrop_has_extra_frosted();
        let dock_revealed = self.backdrop_dock_was_hidden && !self.dock_is_hidden();
        let promoted = self.backdrop_stale && (overlay_entered || dock_revealed);
        let missing_tiers = need_medium_deep && !self.backdrop_tiers_valid;
        let elapsed = self.last_backdrop_update.elapsed();
        let structural_due = (self.backdrop_dirty || promoted)
            && (promoted || missing_tiers || elapsed >= Duration::from_millis(8));
        let content_due = self.backdrop_content_dirty && elapsed >= Duration::from_millis(80);
        missing_tiers || structural_due || content_due
    }

    /// Runs the offscreen Kawase Blur pipeline ONLY when visible frosted backdrops changed:
    /// structural changes update at ~120Hz, overlapping surface-content commits throttle to ~12Hz,
    /// and non-overlapping window commits are skipped cleanly until an overlay or panel covers them.
    pub fn prepare_backdrop(
        &mut self,
        renderer: &mut GlesRenderer,
        output_phys: Size<i32, Physical>,
        output_scale: f64,
        space_elems: &[SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>],
    ) {
        let need_medium_deep = self.needs_medium_deep_tiers();
        let overlay_entered = !self.backdrop_overlay_active && self.backdrop_has_extra_frosted();
        let dock_revealed = self.backdrop_dock_was_hidden && !self.dock_is_hidden();
        let promoted = self.backdrop_stale && (overlay_entered || dock_revealed);
        if promoted {
            self.backdrop_dirty = true;
        }
        let missing_tiers = need_medium_deep && !self.backdrop_tiers_valid;
        let elapsed = self.last_backdrop_update.elapsed();
        let structural_due = self.backdrop_dirty
            && (self.blur_tex.is_none()
                || promoted
                || missing_tiers
                || elapsed >= Duration::from_millis(8));
        let content_due = self.backdrop_content_dirty
            && (self.blur_tex.is_none() || elapsed >= Duration::from_millis(80));
        if self.blur_tex.is_some() && !missing_tiers && !structural_due && !content_due {
            self.backdrop_overlay_active = self.backdrop_has_extra_frosted();
            self.backdrop_dock_was_hidden = self.dock_is_hidden();
            return;
        }
        let wp = self.wallpaper_element(renderer);
        if let (Some(shaders), Some(wp_el)) = (&self.shaders, &wp) {
            self.blur_tex = self.blur_pipeline.update_backdrop(
                renderer,
                shaders,
                output_phys,
                output_scale,
                wp_el,
                space_elems,
                need_medium_deep,
            );
            self.backdrop_tiers_valid = need_medium_deep;
            self.blur_commit.increment();
            self.osd_glass_commit.increment();
            self.backdrop_dirty = false;
            self.backdrop_content_dirty = false;
            self.backdrop_stale = false;
            self.backdrop_overlay_active = self.backdrop_has_extra_frosted();
            self.backdrop_dock_was_hidden = self.dock_is_hidden();
            self.last_backdrop_update = Instant::now();
        }
    }

    pub fn wallpaper_element(&self, renderer: &mut GlesRenderer) -> Option<ShellRenderElement> {
        wallpaper_element_from_parts(
            self.wallpaper_buf.as_ref(),
            self.wallpaper_elem.as_ref(),
            self.output_size,
            renderer,
        )
    }

    /// Returns the wallpaper render element scoped to `output_name`.
    pub fn wallpaper_element_for_output(
        &self,
        output_name: &str,
        renderer: &mut GlesRenderer,
    ) -> Option<ShellRenderElement> {
        if output_name != self.active_output {
            if let Some(view) = self.outputs.get(output_name) {
                return wallpaper_element_from_parts(
                    view.wallpaper_buf.as_ref(),
                    view.wallpaper_elem.as_ref(),
                    view.size,
                    renderer,
                );
            }
        }
        self.wallpaper_element(renderer)
    }

    /// Synchronizes backdrop tracking flags for `output_name`.
    pub fn sync_backdrop_tracking_flags_for_output(&mut self, output_name: &str) {
        if output_name == self.active_output || !self.outputs.contains_key(output_name) {
            self.sync_backdrop_tracking_flags();
        } else {
            self.with_output_view(output_name, |s| s.sync_backdrop_tracking_flags());
        }
    }

    /// Returns `true` when `output_name`'s backdrop needs a Kawase FBO blur update.
    pub fn will_update_backdrop_for_output(&mut self, output_name: &str) -> bool {
        if output_name == self.active_output || !self.outputs.contains_key(output_name) {
            self.will_update_backdrop()
        } else {
            self.with_output_view(output_name, |s| s.will_update_backdrop())
        }
    }

    /// Renders offscreen backdrop blur textures scoped to `output_name`.
    pub fn prepare_backdrop_for_output(
        &mut self,
        output_name: &str,
        renderer: &mut GlesRenderer,
        output_size: Size<i32, Physical>,
        output_scale: f64,
        window_elements: &[SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>],
    ) {
        if output_name == self.active_output || !self.outputs.contains_key(output_name) {
            self.prepare_backdrop(renderer, output_size, output_scale, window_elements);
        } else {
            self.with_output_view(output_name, |s| {
                s.prepare_backdrop(renderer, output_size, output_scale, window_elements);
            });
        }
    }
}

fn wallpaper_element_from_parts(
    wallpaper_buf: Option<&MemoryRenderBuffer>,
    wallpaper_elem: Option<&PixelShaderElement>,
    output_size: Size<i32, Logical>,
    renderer: &mut GlesRenderer,
) -> Option<ShellRenderElement> {
    if let Some(buf) = wallpaper_buf {
        if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            Point::from((0.0, 0.0)),
            buf,
            None,
            None,
            Some(output_size),
            Kind::Unspecified,
        ) {
            return Some(ShellRenderElement::Ui(elem));
        }
    }
    wallpaper_elem.cloned().map(ShellRenderElement::Glass)
}

pub(super) fn analyze_wallpaper_top_strip(img: &PremulImage, strip_h: i32) -> (bool, bool) {
    let w = img.width.max(1);
    let h = strip_h.clamp(1, img.height.max(1));
    let left_end = (w as f64 * 0.40).round() as i32;
    let right_start = (w as f64 * 0.60).round() as i32;

    let mut all_sum = 0.0_f64;
    let mut all_cnt = 0_u64;
    let mut left_sum = 0.0_f64;
    let mut left_cnt = 0_u64;
    let mut right_sum = 0.0_f64;
    let mut right_cnt = 0_u64;
    let mut detail_sum = 0.0_f64;
    let mut detail_cnt = 0_u64;

    let luma_at = |x: i32, y: i32| -> f64 {
        let idx = ((y * img.width + x) * 4) as usize;
        let Some(px) = img.data.get(idx..idx + 4) else {
            return 0.0;
        };
        0.2126 * px[2] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[0] as f64
    };

    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(4) {
            let l = luma_at(x, y);
            all_sum += l;
            all_cnt += 1;
            if x < left_end {
                left_sum += l;
                left_cnt += 1;
            } else if x >= right_start {
                right_sum += l;
                right_cnt += 1;
            }
            if x + 4 < w && y + 2 < h {
                let d = (l - luma_at(x + 4, y)).abs() + (l - luma_at(x, y + 2)).abs();
                detail_sum += d * 0.5;
                detail_cnt += 1;
            }
        }
    }

    let all_lum = if all_cnt > 0 { all_sum / all_cnt as f64 } else { 0.0 };
    let left_lum = if left_cnt > 0 { left_sum / left_cnt as f64 } else { all_lum };
    let right_lum = if right_cnt > 0 { right_sum / right_cnt as f64 } else { all_lum };
    let zone_cnt = left_cnt + right_cnt;
    let zones_lum = if zone_cnt > 0 {
        (left_sum + right_sum) / zone_cnt as f64
    } else {
        all_lum
    };
    let min_zone_lum = left_lum.min(right_lum);
    let contrast_span = (left_lum - right_lum).abs();
    let avg_detail = if detail_cnt > 0 {
        detail_sum / detail_cnt as f64
    } else {
        0.0
    };
    let light_fg = zones_lum < 155.0
        || min_zone_lum < 115.0
        || avg_detail > 12.0
        || (contrast_span > 70.0 && zones_lum < 185.0);
    (light_fg, true)
}

pub(super) fn analyze_wallpaper_dock_strip(
    img: &PremulImage,
    dock_h_phys: i32,
    is_dark: bool,
    floating: bool,
    reduce_transparency: bool,
) -> bool {
    if reduce_transparency || !floating {
        return is_dark;
    }
    if is_dark {
        return true;
    }
    let w = img.width.max(1);
    let h = img.height.max(1);
    let x0 = (w / 4).clamp(0, w - 1);
    let x1 = ((3 * w) / 4).max(x0 + 1).min(w);
    let y0 = (h - dock_h_phys - 16).clamp(0, h - 1);

    let mut lum_sum = 0.0_f64;
    let mut lum_cnt = 0_u64;
    for y in (y0..h).step_by(2) {
        for x in (x0..x1).step_by(4) {
            let idx = ((y * w + x) * 4) as usize;
            if let Some(px) = img.data.get(idx..idx + 4) {
                let l = 0.2126 * px[2] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[0] as f64;
                lum_sum += l;
                lum_cnt += 1;
            }
        }
    }
    let avg_lum = if lum_cnt > 0 { lum_sum / lum_cnt as f64 } else { 255.0 };
    let effective_lum = avg_lum * 0.90 + 255.0 * 0.10;
    effective_lum < 155.0
}

fn resolve_user_avatar_path() -> Option<String> {
    if let Ok(home) = std::env::var("HOME") {
        for name in [".face", ".face.icon"] {
            let p = std::path::PathBuf::from(&home).join(name);
            if p.exists() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    resolve_asset_path("avatars", "1.jpg").map(|p| p.to_string_lossy().into_owned())
}

pub(super) fn load_user_avatar_image() -> Option<PremulImage> {
    let path = resolve_user_avatar_path()?;
    load_image_file(std::path::Path::new(&path), 64, 64, true)
}


