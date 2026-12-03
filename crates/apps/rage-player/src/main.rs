//! RageOS Video & Media Player (`rage-player`) with cinema dark stage & floating controls.

use std::{
    path::PathBuf,
    process::{Child, Command},
    sync::mpsc::{self, TryRecvError},
    time::Instant,
};

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, clipboard_set, ctx_menu_disabled, draw_glyph_icon, run_app,
    spawn_open_file_picker, ActionValue, Canvas, FontCache, IconKind, Keysym, RageApp, Rect,
    ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

struct PlayerApp {
    theme: RageTheme,
    media_path: Option<PathBuf>,
    playing: bool,
    volume: f32,
    muted: bool,
    progress: f32,
    play_started: Instant,
    child: Option<Child>,
    status: String,
    ctx_menu: Option<(f32, f32)>,
    picker_rx: Option<mpsc::Receiver<Option<PathBuf>>>,
}

impl Drop for PlayerApp {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl PlayerApp {
    fn open(path: Option<PathBuf>) -> Self {
        let theme = RageTheme {
            mode: ThemeMode::Dark,
            ..RageTheme::default()
        };
        let status = match &path {
            Some(p) => format!("Ready: {}", p.file_name().and_then(|s| s.to_str()).unwrap_or("Media")),
            None => "Drop or pass a video/audio file path to play".into(),
        };
        Self {
            theme,
            media_path: path,
            playing: false,
            volume: 0.75,
            muted: false,
            progress: 0.0,
            play_started: Instant::now(),
            child: None,
            status,
            ctx_menu: None,
            picker_rx: None,
        }
    }

    fn load_media(&mut self, path: PathBuf) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.playing = false;
        self.progress = 0.0;
        self.status = format!(
            "Ready: {}",
            path.file_name().and_then(|s| s.to_str()).unwrap_or("Media")
        );
        self.media_path = Some(path);
    }

    fn request_open_file(&mut self) {
        let dir = self.media_path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        self.picker_rx = Some(spawn_open_file_picker(
            dir.as_deref(),
            Some("mp4,mkv,webm,mov,avi,mp3,flac,ogg,wav,m4a"),
            Some("Open Media"),
        ));
    }

    fn toggle_play(&mut self) {
        if self.playing {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            self.playing = false;
            self.status = "Paused / Stopped".into();
        } else if let Some(path) = &self.media_path {
            let vol = if self.muted {
                0
            } else {
                (self.volume * 100.0).round() as u32
            };
            match Command::new("mpv")
                .args(["--no-terminal", &format!("--volume={vol}")])
                .arg(path)
                .spawn()
            {
                Ok(child) => {
                    self.child = Some(child);
                    self.playing = true;
                    self.play_started = Instant::now();
                    self.status = format!(
                        "Playing: {}",
                        path.file_name().and_then(|s| s.to_str()).unwrap_or("Media")
                    );
                }
                Err(err) => self.status = format!("mpv unavailable: {err}"),
            }
        } else {
            self.playing = true;
            self.play_started = Instant::now();
            self.status = "Demo cinema visualizer (pass a file path for mpv)".into();
        }
    }
}

impl RageApp for PlayerApp {
    fn title(&self) -> &str {
        self.media_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("Video Player")
    }

    fn app_id(&self) -> &str {
        "org.rageos.Player"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn custom_animating(&self) -> bool {
        self.playing
    }

    fn has_pending_background(&self) -> bool {
        self.picker_rx.is_some()
    }

    fn poll_background(&mut self) -> bool {
        let Some(rx) = self.picker_rx.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.load_media(path);
                true
            }
            Ok(None) | Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => {
                self.picker_rx = Some(rx);
                false
            }
        }
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        if let Some(child) = self.child.as_mut() {
            if let Ok(Some(_)) = child.try_wait() {
                self.child = None;
                self.playing = false;
                self.status = "Playback finished".into();
            }
        }
        let accent = self.theme.palette().accent;
        let bar_w = (ctx.width - 40.0).clamp(260.0, 480.0);
        let bar_x = (ctx.width - bar_w) * 0.5;
        let bar_y = ctx.height - 96.0;

        let mut widgets = vec![
            Widget::GlassButton {
                rect: Rect::new(bar_x + 14.0, bar_y + 14.0, 64.0, 28.0),
                id: "mute".into(),
                label: if self.muted { "Muted" } else { "Sound" }.into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Slider {
                rect: Rect::new(bar_x + 86.0, bar_y + 17.0, 82.0, 22.0),
                id: "volume".into(),
                value: self.volume,
            },
            Widget::GlassButton {
                rect: Rect::new(bar_x + bar_w * 0.5 - 38.0, bar_y + 10.0, 76.0, 34.0),
                id: "play".into(),
                label: if self.playing { "Stop" } else { "Play" }.into(),
                tint: Some(accent),
                icon: Some(IconKind::Player),
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(bar_x + bar_w - 74.0, bar_y + 14.0, 60.0, 28.0),
                id: "open".into(),
                label: "Open".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::Slider {
                rect: Rect::new(bar_x + 16.0, bar_y + 54.0, bar_w - 32.0, 20.0),
                id: "seek".into(),
                value: self.progress,
            },
        ];
        if let Some((mx, my)) = self.ctx_menu {
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(mx, my, 212.0, 0.0),
                id: "player_ctx".into(),
                items: vec![
                    (if self.playing { "Pause" } else { "Play" }.into(), false),
                    (if self.muted { "Unmute" } else { "Mute" }.into(), false),
                    ("Restart from Beginning".into(), false),
                    ("Open File... (Ctrl+O)".into(), false),
                    ("---".into(), false),
                    if self.media_path.is_some() {
                        ("Copy File Path".into(), false)
                    } else {
                        ctx_menu_disabled("Copy File Path")
                    },
                ],
            });
        }
        widgets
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
        let stage = Rect::new(
            12.0,
            self.theme.geometry.titlebar_height + 6.0,
            (width - 24.0).max(200.0),
            (height - self.theme.geometry.titlebar_height - 114.0).max(120.0),
        );
        canvas.fill_continuous_rect(
            stage.x,
            stage.y,
            stage.w,
            stage.h,
            12.0,
            Color::from_rgb_hex(0x0A0B0E),
        );

        let white = Color::from_rgb_hex(0xFFFFFF);
        let cx = stage.x + stage.w * 0.5;
        let cy = stage.y + stage.h * 0.40;

        if self.playing {
            let t = self.play_started.elapsed().as_secs_f32();
            for i in 0..15 {
                let phase = t * 4.5 + i as f32 * 0.55;
                let bh = (phase.sin().abs() * 44.0 + 10.0).min(64.0);
                let bx = cx - (15.0 * 11.0) * 0.5 + i as f32 * 11.0;
                canvas.fill_rounded_rect(
                    bx,
                    cy - bh * 0.5,
                    6.0,
                    bh,
                    3.0,
                    palette.accent.with_alpha(0.85),
                );
            }
            self.progress = ((t / 60.0) % 1.0).clamp(0.0, 1.0);
        } else {
            canvas.fill_circle(cx, cy, 34.0, white.with_alpha(0.14));
            canvas.stroke_circle(cx, cy, 34.0, 1.0, white.with_alpha(0.28));
            draw_glyph_icon(canvas, cx, cy, 24.0, IconKind::Player, white);
        }

        let sw = fonts.measure_width(&self.status, 13.0);
        canvas.draw_text(
            fonts,
            &self.status,
            (cx - sw * 0.5).max(20.0),
            cy + 58.0,
            13.0,
            white.with_alpha(0.75),
        );

        // Floating dark glass ControlBar plate behind control widgets? Wait: paint_overlay runs AFTER widgets,
        // so only frame the floating control dock outline subtly around bottom controls!
        let bar_w = (width - 40.0).clamp(260.0, 480.0);
        let bar_x = (width - bar_w) * 0.5;
        let bar_y = height - 96.0;
        canvas.stroke_continuous_rect(
            bar_x,
            bar_y,
            bar_w,
            82.0,
            18.0,
            1.0,
            white.with_alpha(0.16),
        );
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        if button == 0x111 {
            self.ctx_menu = Some((px, py));
            return true;
        }
        let had_menu = self.ctx_menu.take().is_some();
        let cx = width * 0.5;
        let stage_h = (height - self.theme.geometry.titlebar_height - 114.0).max(120.0);
        let cy = self.theme.geometry.titlebar_height + 6.0 + stage_h * 0.40;
        let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
        if dist <= 40.0 {
            self.toggle_play();
            return true;
        }
        had_menu
    }

    fn on_shortcut_key(&mut self, sym: Keysym, ctrl: bool) -> bool {
        if ctrl && (sym == Keysym::o || sym == Keysym::O) {
            self.request_open_file();
            return true;
        }
        if sym == Keysym::space {
            self.toggle_play();
            return true;
        }
        false
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("play", ActionValue::Trigger) => self.toggle_play(),
            ("open", ActionValue::Trigger) => self.request_open_file(),
            ("mute", ActionValue::Trigger) => self.muted = !self.muted,
            ("volume", ActionValue::Float(v)) => {
                self.volume = v;
                self.muted = false;
            }
            ("seek", ActionValue::Float(p)) => self.progress = p,
            ("player_ctx", ActionValue::Index(idx)) => {
                self.ctx_menu = None;
                match idx {
                    0 => self.toggle_play(),
                    1 => self.muted = !self.muted,
                    2 => {
                        self.progress = 0.0;
                        self.play_started = Instant::now();
                    }
                    3 => self.request_open_file(),
                    5 => {
                        if let Some(p) = &self.media_path {
                            clipboard_set(&p.display().to_string());
                        }
                    }
                    _ => {}
                }
            }
            ("player_ctx", ActionValue::Bool(false)) => {
                self.ctx_menu = None;
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(PlayerApp::open(std::env::args().nth(1).map(PathBuf::from)), 680, 460)
}
