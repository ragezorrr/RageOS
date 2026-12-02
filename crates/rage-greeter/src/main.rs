//! RageOS Wayland Login Greeter built with the unified fullscreen `AuthView` and `greetd`.

mod greetd_client;

use std::{
    process::Command,
    time::{Duration, Instant},
};

use rage_sys::system_info::{
    current_date_and_time, current_username, is_wifi_connected, list_local_users,
    read_battery_status,
};
use rage_theme::{load_greeter_theme, Color, RageTheme, ThemeMode, WallpaperFill};
use rage_ui::{
    apply_theme_snapshot, load_wallpaper_file, render_auth_screen, resolve_asset_path, run_app,
    AuthClickAction, AuthHitRegions, AuthModel, Canvas, FontCache, KeyInput, PremulImage, RageApp,
    ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};
use tracing::{info, warn};

use greetd_client::GreetdClient;

struct GreeterApp {
    theme: RageTheme,
    auth: AuthModel,
    session_cmd: String,
    wallpaper: Option<PremulImage>,
    cached_size: (i32, i32),
    last_hover: u8,
    last_clock_poll: Instant,
    last_batt_poll: Instant,
}

impl Default for GreeterApp {
    fn default() -> Self {
        let users = list_local_users();
        let active_user = users
            .first()
            .cloned()
            .unwrap_or_else(current_username);
        let (date, time) = current_date_and_time();
        let (batt, _) = read_battery_status();
        let mut auth = AuthModel::new(active_user, users, true);
        auth.date_text = date;
        auth.time_text = time;
        auth.battery_pct = batt;
        auth.wifi_on = is_wifi_connected();
        let now = Instant::now();
        Self {
            theme: load_greeter_theme(),
            auth,
            session_cmd: "rage-session".into(),
            wallpaper: None,
            cached_size: (0, 0),
            last_hover: 0,
            last_clock_poll: now,
            last_batt_poll: now,
        }
    }
}

impl GreeterApp {
    fn ensure_wallpaper(&mut self, w: i32, h: i32) {
        if self.cached_size == (w, h) {
            return;
        }
        self.cached_size = (w, h);
        let bg = if matches!(self.theme.mode, ThemeMode::Dark) {
            Color::from_rgb_hex(0x0D0E12)
        } else {
            Color::from_rgb_hex(0x14151A)
        };
        let fill = WallpaperFill::from_index(self.theme.prefs.wallpaper_fill);
        self.wallpaper = resolve_asset_path("wallpapers", &self.theme.wallpaper_path)
            .and_then(|p| load_wallpaper_file(&p, w.max(1), h.max(1), fill, bg));
    }

    fn attempt_login(&mut self) {
        let user = self.auth.username.trim().to_string();
        if user.is_empty() {
            self.auth.trigger_error_shake("Enter username");
            return;
        }
        match GreetdClient::connect_from_env() {
            Ok(mut client) => {
                let cmd = vec![self.session_cmd.clone()];
                match client.login_password(&user, &self.auth.password, &cmd) {
                    Ok(Ok(())) => {
                        info!(%user, "greetd session started");
                        std::process::exit(0);
                    }
                    Ok(Err(err)) => {
                        self.auth.trigger_error_shake(err);
                    }
                    Err(io_err) => {
                        self.auth.trigger_error_shake(format!("IPC error: {io_err}"));
                    }
                }
            }
            Err(_) => {
                self.auth
                    .trigger_error_shake("Preview mode: GREETD_SOCK not active");
            }
        }
    }
}

impl RageApp for GreeterApp {
    fn title(&self) -> &str {
        "RageOS Login"
    }

    fn app_id(&self) -> &str {
        "org.rageos.Greeter"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        let prev_wp = self.theme.wallpaper_path.clone();
        let prev_fill = self.theme.prefs.wallpaper_fill;
        apply_theme_snapshot(&mut self.theme, &snap);
        if self.theme.wallpaper_path != prev_wp || self.theme.prefs.wallpaper_fill != prev_fill {
            self.cached_size = (0, 0);
        }
    }

    fn frameless_fullscreen(&self) -> bool {
        true
    }

    fn view(&mut self, _ctx: &UiContext) -> Vec<Widget> {
        Vec::new()
    }

    fn on_action(&mut self, _action: WidgetAction) {}

    fn custom_animating(&self) -> bool {
        self.auth.is_animating(Instant::now())
    }

    fn on_keyboard_layout(&mut self, layout_idx: u32) {
        let lbl = if layout_idx == 1 { "RU" } else { "US" };
        if self.auth.keyboard_layout != lbl {
            self.auth.keyboard_layout = lbl.into();
        }
    }

    fn hover_motion_needs_redraw(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        let code = AuthHitRegions::compute(w, h, &self.auth).hover_code(px, py, &self.auth);
        if code != self.last_hover {
            self.last_hover = code;
            true
        } else {
            false
        }
    }

    fn poll_background(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if now.duration_since(self.last_clock_poll) >= Duration::from_secs(1) {
            self.last_clock_poll = now;
            let (date, time) = current_date_and_time();
            if self.auth.date_text != date || self.auth.time_text != time {
                self.auth.date_text = date;
                self.auth.time_text = time;
                changed = true;
            }
        }
        if now.duration_since(self.last_batt_poll) >= Duration::from_secs(15) {
            self.last_batt_poll = now;
            let (batt, _) = read_battery_status();
            let wifi = is_wifi_connected();
            if self.auth.battery_pct != batt || self.auth.wifi_on != wifi {
                self.auth.battery_pct = batt;
                self.auth.wifi_on = wifi;
                changed = true;
            }
        }
        changed
    }

    fn custom_draw(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) -> bool {
        let (date, time) = current_date_and_time();
        self.auth.date_text = date;
        self.auth.time_text = time;
        self.ensure_wallpaper(width as i32, height as i32);

        if let Some(wp) = &self.wallpaper {
            canvas.blit_premul_bgra(0.0, 0.0, width, height, wp, 1.0);
        } else {
            canvas.fill_rounded_gradient(
                0.0,
                0.0,
                width,
                height,
                0.0,
                Color::from_rgb_hex(0x162952),
                Color::from_rgb_hex(0x2B8ADA),
            );
        }
        canvas.fill_rounded_rect(0.0, 0.0, width, height, 0.0, Color::from_rgba8(0, 0, 0, 64));

        render_auth_screen(
            canvas,
            fonts,
            &mut self.auth,
            width,
            height,
            ui.pointer_x,
            ui.pointer_y,
            ui.now,
        );
        true
    }

    fn custom_pointer_press(&mut self, px: f32, py: f32, w: f32, h: f32) -> bool {
        let reg = AuthHitRegions::compute(w, h, &self.auth);
        match reg.hit_test(px, py, &self.auth) {
            AuthClickAction::Submit => self.attempt_login(),
            AuthClickAction::ToggleUserGrid => {
                self.auth.selecting_user = !self.auth.selecting_user;
            }
            AuthClickAction::SelectUser(u) => {
                self.auth.username = u;
                self.auth.password.clear();
                self.auth.error_message = None;
                self.auth.selecting_user = false;
            }
            AuthClickAction::Restart => {
                if let Err(err) = Command::new("systemctl").arg("reboot").spawn() {
                    warn!(?err, "Failed to invoke systemctl reboot");
                }
            }
            AuthClickAction::PowerOff => {
                if let Err(err) = Command::new("systemctl").arg("poweroff").spawn() {
                    warn!(?err, "Failed to invoke systemctl poweroff");
                }
            }
            AuthClickAction::SwitchLayout | AuthClickAction::None => {}
        }
        true
    }

    fn on_text_input(&mut self, _input_id: &str, key: KeyInput) {
        match key {
            KeyInput::Char('\t') => {}
            KeyInput::Char(c) => {
                self.auth.error_message = None;
                self.auth.password.push(c);
            }
            KeyInput::Backspace => {
                self.auth.password.pop();
            }
            KeyInput::Enter => self.attempt_login(),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    run_app(GreeterApp::default(), 1280, 800)
}
