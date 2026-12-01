//! RageOS Disk Utility (`rage-disks`): pure-Rust block device & mounted filesystem inspector.

use rage_sys::system_info::{
    sample_disk_mounts, scan_block_devices, BlockDeviceInfo, DiskMountInfo,
};
use rage_theme::{Color, RageTheme};
use rage_ui::{
    apply_theme_snapshot, run_app, ActionValue, Canvas, FontCache, RageApp, Rect, ThemeSnapshot,
    UiContext, UiInteraction, Widget, WidgetAction,
};

struct DisksApp {
    theme: RageTheme,
    devices: Vec<BlockDeviceInfo>,
    mounts: Vec<DiskMountInfo>,
    selected_dev: usize,
    scroll_y: f32,
    max_scroll: f32,
}

impl Default for DisksApp {
    fn default() -> Self {
        let mut app = Self {
            theme: RageTheme::default(),
            devices: Vec::new(),
            mounts: Vec::new(),
            selected_dev: 0,
            scroll_y: 0.0,
            max_scroll: 0.0,
        };
        app.refresh();
        app
    }
}

impl DisksApp {
    fn refresh(&mut self) {
        self.devices = scan_block_devices();
        self.mounts = sample_disk_mounts();
        if self.selected_dev >= self.devices.len() {
            self.selected_dev = 0;
        }
    }
}

impl RageApp for DisksApp {
    fn title(&self) -> &str {
        "Disks"
    }

    fn app_id(&self) -> &str {
        "org.rageos.Disks"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 8.0;
        let w = (ctx.width - 28.0).max(260.0);
        vec![
            Widget::Label {
                rect: Rect::new(16.0, top + 4.0, w - 110.0, 22.0),
                text: format!(
                    "{} block device(s)  •  {} mounted volume(s)",
                    self.devices.len(),
                    self.mounts.len()
                ),
                size: 13.0,
                secondary: true,
            },
            Widget::GlassButton {
                rect: Rect::new(ctx.width - 104.0, top, 90.0, 28.0),
                id: "refresh".into(),
                label: "Refresh".into(),
                tint: Some(self.theme.palette().accent),
                icon: None,
                destructive: false,
                loading: false,
            },
        ]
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
        let top = self.theme.geometry.titlebar_height + 46.0;
        let w = (width - 28.0).max(260.0);
        let list_clip = canvas.push_clip(0.0, top, width, (height - top - 4.0).max(1.0));

        let mut y = top + 12.0 - self.scroll_y;
        canvas.draw_text_bold(fonts, "Physical Drives", 16.0, y, 13.0, palette.text_secondary);
        y += 10.0;
        if self.devices.is_empty() {
            let r = Rect::new(14.0, y, w, 46.0);
            canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 12.0, palette.elevated_bg);
            canvas.stroke_continuous_rect(r.x, r.y, r.w, r.h, 12.0, 1.0, palette.separator);
            canvas.draw_text(fonts, "No block devices detected in /sys/block", r.x + 14.0, r.y + 28.0, 12.5, palette.text_secondary);
            y += 58.0;
        } else {
            for dev in &self.devices {
                let r = Rect::new(14.0, y, w, 54.0);
                if r.y + r.h >= top && r.y <= height {
                    canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 12.0, palette.elevated_bg);
                    canvas.stroke_continuous_rect(r.x, r.y, r.w, r.h, 12.0, 1.0, palette.separator);
                    let dev_title = fonts.elide_text(
                        &format!("{}  (/dev/{})", dev.model, dev.name),
                        (r.w - 28.0).max(60.0),
                        13.5,
                        true,
                    );
                    canvas.draw_text_bold(
                        fonts,
                        &dev_title,
                        r.x + 14.0,
                        r.y + 24.0,
                        13.5,
                        palette.text_primary,
                    );
                    let kind = if dev.is_ssd { "SSD / NVMe" } else { "HDD" };
                    canvas.draw_text(
                        fonts,
                        &format!("{kind}  •  {:.1} GB", dev.size_gb),
                        r.x + 14.0,
                        r.y + 42.0,
                        12.0,
                        palette.text_secondary,
                    );
                }
                y += 62.0;
            }
        }

        y += 10.0;
        canvas.draw_text_bold(fonts, "Mounted Volumes", 16.0, y, 13.0, palette.text_secondary);
        y += 10.0;

        for m in &self.mounts {
            let r = Rect::new(14.0, y, w, 62.0);
            if r.y + r.h >= top && r.y <= height {
                canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 12.0, palette.elevated_bg);
                canvas.stroke_continuous_rect(r.x, r.y, r.w, r.h, 12.0, 1.0, palette.separator);

                let used_gb = m.used_gb;
                let total_gb = m.total_gb.max(0.01);
                let ratio = (used_gb / total_gb).clamp(0.0, 1.0);
                let pct = (ratio * 100.0).round() as u32;

                let usage_lbl = format!("{used_gb:.1} / {total_gb:.1} GB ({pct}%)");
                let uw = fonts.measure_width_tabular(&usage_lbl, 12.0, false);
                let max_mount_w = (r.w - uw - 38.0).max(40.0);
                let mount_elided = fonts.elide_text(&m.mount, max_mount_w, 13.0, true);
                canvas.draw_text_bold(
                    fonts,
                    &mount_elided,
                    r.x + 14.0,
                    r.y + 22.0,
                    13.0,
                    palette.text_primary,
                );
                canvas.draw_text_tabular(
                    fonts,
                    &usage_lbl,
                    r.x + r.w - uw - 14.0,
                    r.y + 22.0,
                    12.0,
                    palette.text_secondary,
                    false,
                );

                let bar_x = r.x + 14.0;
                let bar_y = r.y + 38.0;
                let bar_w = r.w - 28.0;
                canvas.fill_continuous_rect(bar_x, bar_y, bar_w, 8.0, 4.0, palette.alt_surface_bg);
                let fill_col = if ratio > 0.88 {
                    Color::from_rgb_hex(0xFF5C6D)
                } else if ratio > 0.72 {
                    Color::from_rgb_hex(0xFEA042)
                } else {
                    palette.accent
                };
                canvas.fill_continuous_rect(bar_x, bar_y, (bar_w * ratio).max(6.0), 8.0, 4.0, fill_col);
            }
            y += 70.0;
        }
        canvas.restore_clip(list_clip);
        let unscrolled_end = y + self.scroll_y;
        self.max_scroll = (unscrolled_end + 10.0 - height).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);
    }

    fn on_scroll(&mut self, delta_y: f64) {
        self.scroll_y = (self.scroll_y + delta_y as f32 * 0.6).clamp(0.0, self.max_scroll);
    }

    fn on_action(&mut self, action: WidgetAction) {
        if action.id == "refresh" && matches!(action.value, ActionValue::Trigger) {
            self.refresh();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(DisksApp::default(), 640, 520)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_block_devices_without_panicking() {
        let _devs = scan_block_devices();
    }
}
