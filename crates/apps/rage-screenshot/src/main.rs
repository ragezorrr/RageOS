//! RageOS Screenshot utility (`rage-screenshot`) with capture modes, live preview, and save path management.

use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rage_theme::RageTheme;
use rage_ui::{
    apply_theme_snapshot, load_image_file, resolve_asset_path, run_app, ActionValue, Canvas,
    FontCache, PremulImage, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction, Widget,
    WidgetAction,
};

pub fn default_screenshot_path() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Pictures/Screenshots");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    base.join(format!("rageos-shot-{ts}.png"))
}

struct ScreenshotApp {
    theme: RageTheme,
    mode_idx: usize, // 0 = Full Screen, 1 = Window, 2 = Region
    delay_3s: bool,
    include_pointer: bool,
    pending_capture_at: Option<Instant>,
    preview_img: Option<PremulImage>,
    status: String,
}

impl Default for ScreenshotApp {
    fn default() -> Self {
        let preview_img = resolve_asset_path("wallpapers", "default.jpg")
            .and_then(|p| load_image_file(&p, 360, 200, true));
        Self {
            theme: RageTheme::default(),
            mode_idx: 0,
            delay_3s: false,
            include_pointer: true,
            pending_capture_at: None,
            preview_img,
            status: "Ready to capture".into(),
        }
    }
}

impl ScreenshotApp {
    fn request_capture(&mut self) {
        if self.delay_3s {
            self.pending_capture_at = Some(Instant::now() + Duration::from_secs(3));
            self.status = "Capturing in 3s…".into();
        } else {
            self.pending_capture_at = None;
            self.perform_capture();
        }
    }

    fn perform_capture(&mut self) {
        let target = default_screenshot_path();
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }

        if self.mode_idx == 2 {
            match Command::new("slurp").output() {
                Ok(out) if out.status.success() => {
                    let region = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let mut cmd = Command::new("grim");
                    if self.include_pointer {
                        cmd.arg("-c");
                    }
                    if !region.is_empty() {
                        cmd.arg("-g").arg(&region);
                    }
                    cmd.arg(&target);
                    match cmd.output() {
                        Ok(g) if g.status.success() && target.exists() => {
                            self.preview_img = load_image_file(&target, 420, 240, false);
                            self.status = format!("Saved region: {}", target.display());
                        }
                        _ => {
                            self.status = "Region capture failed (grim error)".into();
                        }
                    }
                }
                Ok(_) => {
                    self.status = "Region selection cancelled".into();
                }
                Err(_) => {
                    self.status = "Region capture unavailable (install slurp & grim)".into();
                }
            }
            return;
        }

        if self.mode_idx == 1 {
            self.status = "Active-window capture unavailable in protocol; capturing screen…".into();
        }

        let target_str = target.to_string_lossy().to_string();
        let native_ok = futures_lite::future::block_on(async {
            let conn = zbus::Connection::session().await.ok()?;
            let reply = conn
                .call_method(
                    Some(rage_proto::dbus::SHELL_SERVICE),
                    rage_proto::dbus::SHELL_PATH,
                    Some("org.rageos.Shell"),
                    "CaptureScreen",
                    &(target_str.as_str(),),
                )
                .await
                .ok()?;
            reply.body().deserialize::<bool>().ok()
        })
        .unwrap_or(false);

        if native_ok && target.exists() {
            self.preview_img = load_image_file(&target, 420, 240, false);
            self.status = format!("Saved via RageOS Shell: {}", target.display());
            return;
        }

        let mut cmd = Command::new("grim");
        if self.include_pointer {
            cmd.arg("-c");
        }
        cmd.arg(&target);

        match cmd.output() {
            Ok(out) if out.status.success() && target.exists() => {
                self.preview_img = load_image_file(&target, 420, 240, false);
                self.status = format!("Saved: {}", target.display());
            }
            _ => {
                self.status = "Capture failed (RageOS Shell D-Bus and grim unavailable)".into();
            }
        }
    }
}

impl RageApp for ScreenshotApp {
    fn title(&self) -> &str {
        "Screenshot"
    }

    fn app_id(&self) -> &str {
        "org.rageos.Screenshot"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn custom_animating(&self) -> bool {
        self.pending_capture_at.is_some()
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        if let Some(deadline) = self.pending_capture_at {
            let now = Instant::now();
            if now >= deadline {
                self.pending_capture_at = None;
                self.perform_capture();
            } else {
                let rem = (deadline - now).as_secs_f32().ceil().max(1.0) as u64;
                self.status = format!("Capturing in {rem}s…");
            }
        }
        let top = ctx.titlebar_height + 12.0;
        let w = (ctx.width - 28.0).max(240.0);

        vec![
            Widget::SegmentedControl {
                rect: Rect::new(14.0, top, w, 34.0),
                id: "mode".into(),
                items: vec!["Full Screen".into(), "Window".into(), "Region".into()],
                selected: self.mode_idx,
            },
            Widget::Card {
                rect: Rect::new(14.0, top + 46.0, w, 92.0),
                children: vec![
                    Widget::Label {
                        rect: Rect::new(28.0, top + 60.0, 200.0, 20.0),
                        text: "3-Second Delay".into(),
                        size: 13.5,
                        secondary: false,
                    },
                    Widget::Toggle {
                        rect: Rect::new(w - 46.0, top + 58.0, 42.0, 24.0),
                        id: "delay".into(),
                        checked: self.delay_3s,
                    },
                    Widget::Label {
                        rect: Rect::new(28.0, top + 98.0, 200.0, 20.0),
                        text: "Include Mouse Pointer".into(),
                        size: 13.5,
                        secondary: false,
                    },
                    Widget::Toggle {
                        rect: Rect::new(w - 46.0, top + 96.0, 42.0, 24.0),
                        id: "pointer".into(),
                        checked: self.include_pointer,
                    },
                ],
            },
            Widget::Label {
                rect: Rect::new(16.0, ctx.height - 68.0, w, 18.0),
                text: self.status.clone(),
                size: 12.0,
                secondary: true,
            },
            Widget::Button {
                rect: Rect::new(14.0, ctx.height - 44.0, w, 34.0),
                id: "capture".into(),
                label: "Take Screenshot".into(),
                primary: true,
            },
        ]
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        _fonts: &mut FontCache,
        _ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let palette = self.theme.palette();
        let top = self.theme.geometry.titlebar_height + 162.0;
        let prev_h = (height - top - 78.0).max(0.0);
        if prev_h < 24.0 {
            return;
        }
        let prev = Rect::new(14.0, top, (width - 28.0).max(120.0), prev_h);
        if let Some(img) = &self.preview_img {
            canvas.fill_image_rounded(prev.x, prev.y, prev.w, prev.h, 12.0, img, 1.0);
        } else {
            canvas.fill_continuous_rect(prev.x, prev.y, prev.w, prev.h, 12.0, palette.elevated_bg);
        }
        canvas.stroke_continuous_rect(prev.x, prev.y, prev.w, prev.h, 12.0, 1.0, palette.separator);
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("mode", ActionValue::Index(i)) => self.mode_idx = i,
            ("delay", ActionValue::Bool(d)) => self.delay_3s = d,
            ("pointer", ActionValue::Bool(p)) => self.include_pointer = p,
            ("capture", ActionValue::Trigger) => self.request_capture(),
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(ScreenshotApp::default(), 520, 420)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_screenshot_destination_path() {
        let p = default_screenshot_path();
        assert!(p.to_string_lossy().contains("Pictures/Screenshots/rageos-shot-"));
    }
}
