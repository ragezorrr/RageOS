//! D-Bus service names, object paths, and IPC contracts for RageOS.

use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

/// Well-known D-Bus bus names and object paths.
pub mod dbus {
    pub const THEME_SERVICE: &str = "org.rageos.Theme";
    pub const THEME_PATH: &str = "/org/rageos/Theme";

    pub const SHELL_SERVICE: &str = "org.rageos.Shell";
    pub const SHELL_PATH: &str = "/org/rageos/Shell";

    pub const SESSION_SERVICE: &str = "org.rageos.Session";
    pub const SESSION_PATH: &str = "/org/rageos/Session";

    pub const POLKIT_PATH: &str = "/org/rageos/Polkit";
    pub const POLKIT_INTERFACE: &str = "org.rageos.Polkit";
}

/// Rich FreeDesktop notification payload transmitted from `rage-daemons` to the compositor shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NotificationRecord {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub desktop_entry: String,
    pub image_path: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<String>,
    /// `0` = Low, `1` = Normal, `2` = Critical.
    pub urgency: u8,
    /// `-1` = server default, `0` = persistent, `>0` = timeout in milliseconds.
    pub expire_timeout: i32,
    pub transient: bool,
    pub resident: bool,
    /// `-1` when absent; `0..=100` for progress bars.
    pub progress: i32,
    pub category: String,
    pub suppress_sound: bool,
    pub sound_file: String,
}

impl Default for NotificationRecord {
    fn default() -> Self {
        Self {
            id: 0,
            app_name: String::new(),
            app_icon: String::new(),
            desktop_entry: String::new(),
            image_path: String::new(),
            summary: String::new(),
            body: String::new(),
            actions: Vec::new(),
            urgency: 1,
            expire_timeout: -1,
            transient: false,
            resident: false,
            progress: -1,
            category: String::new(),
            suppress_sound: false,
            sound_file: String::new(),
        }
    }
}

/// Shell overlay toggles triggered by shortcuts, top bar, or dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum ShellOverlay {
    Launcher,
    ControlCenter,
    LockScreen,
}

/// Runtime theme & desktop preferences snapshot transmitted over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ThemeSnapshot {
    pub dark_mode: bool,
    pub accent_id: u8,
    pub dock_floating: bool,
    pub dock_auto_hide: bool,
    pub dock_magnify: bool,
    pub dock_icon_size: u16,
    pub buttons_left: bool,
    pub colored_window_controls: bool,
    pub wallpaper_path: String,
    pub show_battery: bool,
    pub show_battery_pct: bool,
    pub show_input_name: bool,
    pub show_wifi: bool,
    pub show_search: bool,
    pub clock_24h: bool,
    pub dnd_enabled: bool,
    pub notif_banners: bool,
    pub notif_lockscreen: bool,
    pub notif_lockscreen_mode: u8,
    pub notif_duration_secs: u8,
    pub notif_sound: bool,
    pub night_color: bool,
    pub reduce_transparency: bool,
    pub natural_scroll: bool,
    pub tap_to_click: bool,
    pub pointer_speed: u8,
    pub display_scale_pct: u16,
    pub wallpaper_fill: u8,
}

impl From<&rage_theme::RageTheme> for ThemeSnapshot {
    fn from(theme: &rage_theme::RageTheme) -> Self {
        Self {
            dark_mode: matches!(theme.mode, rage_theme::ThemeMode::Dark),
            accent_id: theme.accent as u8,
            dock_floating: matches!(theme.shell.dock_style, rage_theme::DockStyle::Floating),
            dock_auto_hide: theme.shell.dock_auto_hide,
            dock_magnify: theme.shell.dock_magnify,
            dock_icon_size: theme.shell.dock_icon_size.clamp(36, 72) as u16,
            buttons_left: matches!(theme.shell.buttons_side, rage_theme::WindowButtonsSide::Left),
            colored_window_controls: theme.geometry.colored_window_controls,
            wallpaper_path: theme.wallpaper_path.clone(),
            show_battery: theme.prefs.show_battery,
            show_battery_pct: theme.prefs.show_battery_pct,
            show_input_name: theme.prefs.show_input_name,
            show_wifi: theme.prefs.show_wifi,
            show_search: theme.prefs.show_search,
            clock_24h: theme.prefs.clock_24h,
            dnd_enabled: theme.prefs.dnd_enabled,
            notif_banners: theme.prefs.notif_banners,
            notif_lockscreen: theme.prefs.notif_lockscreen,
            notif_lockscreen_mode: theme.prefs.notif_lockscreen_mode,
            notif_duration_secs: theme.prefs.notif_duration_secs,
            notif_sound: theme.prefs.notif_sound,
            night_color: theme.prefs.night_color,
            reduce_transparency: theme.prefs.reduce_transparency,
            natural_scroll: theme.prefs.natural_scroll,
            tap_to_click: theme.prefs.tap_to_click,
            pointer_speed: theme.prefs.pointer_speed,
            display_scale_pct: theme.prefs.display_scale_pct,
            wallpaper_fill: theme.prefs.wallpaper_fill.min(3),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reflects_theme_defaults() {
        let theme = rage_theme::RageTheme::default();
        let snap = ThemeSnapshot::from(&theme);
        assert!(!snap.dark_mode);
        assert!(snap.dock_floating);
        assert!(snap.buttons_left);
    }
}
