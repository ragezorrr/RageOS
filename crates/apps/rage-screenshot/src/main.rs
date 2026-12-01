//! RageOS Screenshot utility (`rage-screenshot`) — 100% native compositor Full Screen,
//! Window, and interactive Region capture via `org.rageos.Shell` D-Bus.

use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rage_theme::RageTheme;
use rage_ui::{
    apply_theme_snapshot, load_image_file, resolve_asset_path, run_app, ActionValue, Canvas,
    FontCache, PremulImage, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction, Widget,
    WidgetAction,
};

const APP_ID: &str = "org.rageos.Screenshot";

pub fn screenshots_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Pictures/Screenshots")
}

pub fn default_screenshot_path() -> PathBuf {
    let base = screenshots_dir();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    base.join(format!("rageos-shot-{ts}.png"))
}

enum CaptureOutcome {
    Saved(PathBuf),
    Cancelled,
    Failed(String),
}

struct ScreenshotApp {
    theme: RageTheme,
    mode_idx: usize, // 0 = Full Screen, 1 = Window, 2 = Region
    delay_3s: bool,
    include_pointer: bool,
    pending_capture_at: Option<Instant>,
    active_rx: Option<mpsc::Receiver<CaptureOutcome>>,
    preview_img: Option<PremulImage>,
    last_saved: Option<PathBuf>,
    status: String,
}

impl Default for ScreenshotApp {
    fn default() -> Self {
        let preview_img = resolve_asset_path("wallpapers", "default.jpg")
            .and_then(|p| load_image_file(&p, 360, 200, true));
        Self {
            theme: RageTheme::default(),
            mode_idx: 2, // Region default for fast area screenshots
            delay_3s: false,
            include_pointer: false,
            pending_capture_at: None,
            active_rx: None,
            preview_img,
            last_saved: None,
            status: "Ready — Full Screen, Window, or drag Region".into(),
        }
    }
}

impl ScreenshotApp {
    fn mode_str(&self) -> &'static str {
        match self.mode_idx {
            0 => "fullscreen",
            1 => "window",
            _ => "region",
        }
    }

    fn request_capture(&mut self) {
        if self.active_rx.is_some() {
            return;
        }
        if self.delay_3s {
            self.pending_capture_at = Some(Instant::now() + Duration::from_secs(3));
            self.status = "Capturing in 3s…".into();
        } else {
            self.pending_capture_at = None;
            self.start_native_capture();
        }
    }

    fn start_native_capture(&mut self) {
        let target = default_screenshot_path();
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mode = self.mode_str().to_string();
        let include_pointer = self.include_pointer;
        let target_str = target.to_string_lossy().to_string();

        self.status = match self.mode_idx {
            2 => "Drag to select region (Esc to cancel)…".into(),
            1 => "Click a window to capture (Esc to cancel)…".into(),
            _ => "Capturing screen…".into(),
        };

        let (tx, rx) = mpsc::channel();
        self.active_rx = Some(rx);

        std::thread::spawn(move || {
            let outcome = futures_lite::future::block_on(async move {
                let Ok(conn) = zbus::Connection::session().await else {
                    return CaptureOutcome::Failed("Session D-Bus unavailable".into());
                };

                let started = conn
                    .call_method(
                        Some(rage_proto::dbus::SHELL_SERVICE),
                        rage_proto::dbus::SHELL_PATH,
                        Some("org.rageos.Shell"),
                        "StartScreenshot",
                        &(mode.as_str(), target_str.as_str(), include_pointer, APP_ID),
                    )
                    .await
                    .ok()
                    .and_then(|r| r.body().deserialize::<bool>().ok())
                    .unwrap_or(false);

                if !started {
                    // Fallback for older compositor versions supporting only CaptureScreen(path)
                    if mode == "fullscreen" {
                        let legacy_ok = conn
                            .call_method(
                                Some(rage_proto::dbus::SHELL_SERVICE),
                                rage_proto::dbus::SHELL_PATH,
                                Some("org.rageos.Shell"),
                                "CaptureScreen",
                                &(target_str.as_str(),),
                            )
                            .await
                            .ok()
                            .and_then(|r| r.body().deserialize::<bool>().ok())
                            .unwrap_or(false);
                        if legacy_ok && target.exists() {
                            return CaptureOutcome::Saved(target);
                        }
                    }
                    return CaptureOutcome::Failed(
                        "RageOS Shell screenshot service unavailable (restart session after update)"
                            .into(),
                    );
                }

                // Non-blocking poll until user finishes selecting area/window or cancels (up to 5 min)
                let deadline = Instant::now() + Duration::from_secs(300);
                while Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(75));
                    let poll = conn
                        .call_method(
                            Some(rage_proto::dbus::SHELL_SERVICE),
                            rage_proto::dbus::SHELL_PATH,
                            Some("org.rageos.Shell"),
                            "PollScreenshotResult",
                            &(),
                        )
                        .await
                        .ok()
                        .and_then(|r| r.body().deserialize::<(String, String)>().ok());
                    match poll {
                        Some((st, saved_path)) if st == "saved" => {
                            let p = if saved_path.is_empty() {
                                target.clone()
                            } else {
                                PathBuf::from(saved_path)
                            };
                            if p.exists() {
                                return CaptureOutcome::Saved(p);
                            }
                            return CaptureOutcome::Failed("Screenshot file missing".into());
                        }
                        Some((st, _)) if st == "cancelled" => {
                            return CaptureOutcome::Cancelled;
                        }
                        Some((st, _)) if st == "failed" => {
                            return CaptureOutcome::Failed("Compositor capture failed".into());
                        }
                        Some((st, _)) if st == "pending" => continue,
                        _ => continue,
                    }
                }
                CaptureOutcome::Cancelled
            });
            let _ = tx.send(outcome);
        });
    }

    fn poll_capture_outcome(&mut self) {
        let Some(rx) = &self.active_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(CaptureOutcome::Saved(path)) => {
                self.active_rx = None;
                self.preview_img = load_image_file(&path, 460, 240, false);
                self.status = format!("Saved: {}", path.display());
                self.last_saved = Some(path);
            }
            Ok(CaptureOutcome::Cancelled) => {
                self.active_rx = None;
                self.status = "Selection cancelled".into();
            }
            Ok(CaptureOutcome::Failed(msg)) => {
                self.active_rx = None;
                self.status = msg;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.active_rx = None;
                self.status = "Capture interrupted".into();
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn open_screenshots_folder(&mut self) {
        let dir = screenshots_dir();
        let _ = fs::create_dir_all(&dir);
        let dir_str = dir.to_string_lossy().to_string();
        if Command::new("rage-files").arg(&dir_str).spawn().is_err() {
            let _ = Command::new("xdg-open").arg(&dir_str).spawn();
        }
    }
}

impl RageApp for ScreenshotApp {
    fn title(&self) -> &str {
        "Screenshot"
    }

    fn app_id(&self) -> &str {
        APP_ID
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn custom_animating(&self) -> bool {
        self.pending_capture_at.is_some() || self.active_rx.is_some()
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.poll_capture_outcome();
        if let Some(deadline) = self.pending_capture_at {
            let now = Instant::now();
            if now >= deadline {
                self.pending_capture_at = None;
                self.start_native_capture();
            } else {
                let rem = (deadline - now).as_secs_f32().ceil().max(1.0) as u64;
                self.status = format!("Capturing in {rem}s…");
            }
        }
        let accent = self.theme.palette().accent;
        let top = ctx.titlebar_height + 12.0;
        let w = (ctx.width - 28.0).max(240.0);
        let folder_w = 116.0_f32;
        let capture_w = (w - folder_w - 10.0).max(120.0);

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
                        rect: Rect::new(28.0, top + 60.0, 220.0, 20.0),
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
                        rect: Rect::new(28.0, top + 98.0, 220.0, 20.0),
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
            Widget::GlassButton {
                rect: Rect::new(14.0, ctx.height - 44.0, capture_w, 34.0),
                id: "capture".into(),
                label: if self.active_rx.is_some() {
                    "Selecting…".into()
                } else {
                    match self.mode_idx {
                        2 => "Select Region".into(),
                        1 => "Select Window".into(),
                        _ => "Take Screenshot".into(),
                    }
                },
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: self.active_rx.is_some(),
            },
            Widget::GlassButton {
                rect: Rect::new(14.0 + capture_w + 10.0, ctx.height - 44.0, folder_w, 34.0),
                id: "open_folder".into(),
                label: "Open Folder".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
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
            ("open_folder", ActionValue::Trigger) => self.open_screenshots_folder(),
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
