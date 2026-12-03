//! `org.rageos.Theme` D-Bus service and key=value persistence in `$XDG_CONFIG_HOME/rageos/theme.conf`.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use rage_proto::{dbus::THEME_PATH, ThemeSnapshot};
use rage_theme::{AccentPreset, DockStyle, RageTheme, ThemeMode, WindowButtonsSide};
use zbus::{interface, object_server::SignalEmitter};

pub struct ThemeService {
    theme: Arc<Mutex<RageTheme>>,
    session_conn: Arc<Mutex<Option<zbus::Connection>>>,
}

impl ThemeService {
    pub fn new(initial: RageTheme) -> Self {
        if !cfg!(test) {
            sync_gtk_and_portal_theme(&initial);
        }
        Self {
            theme: Arc::new(Mutex::new(initial)),
            session_conn: Arc::new(Mutex::new(None)),
        }
    }

    pub fn shared_theme(&self) -> Arc<Mutex<RageTheme>> {
        Arc::clone(&self.theme)
    }

    pub fn conn_slot(&self) -> Arc<Mutex<Option<zbus::Connection>>> {
        Arc::clone(&self.session_conn)
    }

    async fn update_and_emit(
        &self,
        ctxt: &SignalEmitter<'_>,
        f: impl FnOnce(&mut RageTheme),
    ) -> zbus::fdo::Result<()> {
        let (snap, updated_theme) = {
            let mut guard = self.theme.lock().expect("theme mutex");
            f(&mut guard);
            let _ = save_theme(&guard);
            (ThemeSnapshot::from(&*guard), guard.clone())
        };
        Self::theme_changed(ctxt, snap).await?;
        let conn = self.session_conn.lock().ok().and_then(|g| g.clone());
        if let Some(conn) = conn {
            crate::portal::emit_theme_settings_changed(&conn, &updated_theme).await;
        }
        Ok(())
    }
}

/// Broadcasts the initial persisted theme snapshot over D-Bus once `org.rageos.Theme` is registered.
pub async fn emit_initial_snapshot(conn: &zbus::Connection, theme: &RageTheme) {
    if let Ok(iface) = conn
        .object_server()
        .interface::<_, ThemeService>(THEME_PATH)
        .await
    {
        let _ = ThemeService::theme_changed(iface.signal_emitter(), ThemeSnapshot::from(theme)).await;
    }
}

#[interface(name = "org.rageos.Theme")]
impl ThemeService {
    async fn get_theme(&self) -> ThemeSnapshot {
        let guard = self.theme.lock().expect("theme mutex");
        ThemeSnapshot::from(&*guard)
    }

    async fn set_dark_mode(
        &self,
        dark: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.mode = if dark { ThemeMode::Dark } else { ThemeMode::Light };
        })
        .await
    }

    async fn set_dock_floating(
        &self,
        floating: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.shell.dock_style = if floating {
                DockStyle::Floating
            } else {
                DockStyle::FullPanel
            };
        })
        .await
    }

    async fn set_buttons_left(
        &self,
        left: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.shell.buttons_side = if left {
                WindowButtonsSide::Left
            } else {
                WindowButtonsSide::Right
            };
        })
        .await
    }

    async fn set_accent(
        &self,
        accent_id: u8,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.accent = AccentPreset::from_index(accent_id);
        })
        .await
    }

    async fn set_colored_window_controls(
        &self,
        colored: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.geometry.colored_window_controls = colored;
        })
        .await
    }

    async fn set_wallpaper(
        &self,
        wallpaper: String,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.wallpaper_path = wallpaper;
        })
        .await
    }

    async fn set_dock_auto_hide(
        &self,
        auto_hide: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.shell.dock_auto_hide = auto_hide;
        })
        .await
    }

    async fn set_dock_magnify(
        &self,
        magnify: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.shell.dock_magnify = magnify;
        })
        .await
    }

    async fn set_dock_icon_size(
        &self,
        icon_size: u16,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            let sz = (icon_size as i32).clamp(36, 72);
            g.shell.dock_icon_size = sz;
            g.shell.dock_height = sz + 32;
        })
        .await
    }

    async fn set_show_battery(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.show_battery = v).await
    }

    async fn set_show_battery_pct(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.show_battery_pct = v).await
    }

    async fn set_show_input_name(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.show_input_name = v).await
    }

    async fn set_show_wifi(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.show_wifi = v).await
    }

    async fn set_show_search(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.show_search = v).await
    }

    async fn set_clock_24h(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.clock_24h = v).await
    }

    async fn set_dnd_enabled(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.dnd_enabled = v).await
    }

    async fn set_notif_banners(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.notif_banners = v).await
    }

    async fn set_notif_lockscreen(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            g.prefs.notif_lockscreen = v;
            g.prefs.notif_lockscreen_mode = if v { 2 } else { 0 };
        })
        .await
    }

    async fn set_notif_lockscreen_mode(
        &self,
        v: u8,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| {
            let mode = v.min(2);
            g.prefs.notif_lockscreen_mode = mode;
            g.prefs.notif_lockscreen = mode > 0;
        })
        .await
    }

    async fn set_notif_duration_secs(
        &self,
        v: u8,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.notif_duration_secs = v.clamp(2, 30))
            .await
    }

    async fn set_notif_sound(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.notif_sound = v).await
    }

    async fn set_night_color(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.night_color = v).await
    }

    async fn set_reduce_transparency(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.reduce_transparency = v).await
    }

    async fn set_natural_scroll(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.natural_scroll = v).await
    }

    async fn set_tap_to_click(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.tap_to_click = v).await
    }

    async fn set_pointer_speed(
        &self,
        v: u8,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.pointer_speed = v.clamp(0, 100))
            .await
    }

    async fn set_display_scale_pct(
        &self,
        v: u16,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.display_scale_pct = v.clamp(100, 200))
            .await
    }

    async fn set_wallpaper_fill(
        &self,
        mode: u8,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.wallpaper_fill = mode.min(3))
            .await
    }

    #[zbus(signal)]
    async fn theme_changed(ctxt: &SignalEmitter<'_>, snapshot: ThemeSnapshot) -> zbus::Result<()>;
}

pub fn config_path() -> Option<PathBuf> {
    rage_theme::theme_config_path()
}

pub fn load_or_default_theme() -> RageTheme {
    rage_theme::load_or_default_theme()
}

pub fn save_theme(theme: &RageTheme) -> std::io::Result<()> {
    let Some(path) = config_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("conf.tmp");
    fs::write(&tmp, serialize_theme_conf(theme))?;
    fs::rename(&tmp, &path)?;
    sync_gtk_and_portal_theme(theme);
    Ok(())
}

/// Syncs RageOS Light/Dark preference and window control button layout to GTK3, GTK4, and `gsettings`
/// so browsers, Electron, GTK4, and Qt apps match desktop appearance and show Minimize/Maximize/Close buttons.
fn sync_gtk_and_portal_theme(theme: &RageTheme) {
    let dark = matches!(theme.mode, ThemeMode::Dark);
    let decoration_layout = if matches!(theme.shell.buttons_side, WindowButtonsSide::Left) {
        "close,minimize,maximize:"
    } else {
        ":minimize,maximize,close"
    };
    let Some(cfg_root) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    else {
        return;
    };
    let ini = format!(
        "[Settings]\ngtk-application-prefer-dark-theme={}\ngtk-icon-theme-name=RageOS\ngtk-decoration-layout={}\n",
        if dark { 1 } else { 0 },
        decoration_layout
    );
    for dir in ["gtk-3.0", "gtk-4.0"] {
        let p = cfg_root.join(dir);
        if fs::create_dir_all(&p).is_ok() {
            let _ = fs::write(p.join("settings.ini"), &ini);
        }
    }
    let scheme = if dark { "prefer-dark" } else { "default" };
    let layout = decoration_layout.to_string();
    std::thread::spawn(move || {
        let _ = std::process::Command::new("gsettings")
            .args(["set", "org.gnome.desktop.interface", "color-scheme", scheme])
            .status();
        let _ = std::process::Command::new("gsettings")
            .args(["set", "org.gnome.desktop.wm.preferences", "button-layout", &layout])
            .status();
    });
}

pub fn serialize_theme_conf(theme: &RageTheme) -> String {
    rage_theme::serialize_theme_conf(theme)
}

#[cfg(test)]
pub fn parse_theme_conf(raw: &str) -> RageTheme {
    rage_theme::parse_theme_conf(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_theme_config_file() {
        let mut theme = RageTheme {
            mode: ThemeMode::Dark,
            accent: AccentPreset::Purple,
            ..RageTheme::default()
        };
        theme.shell.dock_style = DockStyle::FullPanel;
        theme.shell.buttons_side = WindowButtonsSide::Right;
        theme.prefs.show_battery = false;
        theme.prefs.clock_24h = false;
        theme.prefs.night_color = true;
        theme.prefs.pointer_speed = 72;
        theme.prefs.display_scale_pct = 125;
        theme.prefs.wallpaper_fill = 2;

        let encoded = serialize_theme_conf(&theme);
        let decoded = parse_theme_conf(&encoded);
        assert_eq!(decoded.mode, ThemeMode::Dark);
        assert_eq!(decoded.accent, AccentPreset::Purple);
        assert_eq!(decoded.shell.dock_style, DockStyle::FullPanel);
        assert_eq!(decoded.shell.buttons_side, WindowButtonsSide::Right);
        assert!(!decoded.prefs.show_battery);
        assert!(!decoded.prefs.clock_24h);
        assert!(decoded.prefs.night_color);
        assert_eq!(decoded.prefs.pointer_speed, 72);
        assert_eq!(decoded.prefs.display_scale_pct, 125);
        assert_eq!(decoded.prefs.wallpaper_fill, 2);
    }
}
