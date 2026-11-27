//! `org.rageos.Theme` D-Bus service and key=value persistence in `$XDG_CONFIG_HOME/rageos/theme.conf`.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use rage_proto::ThemeSnapshot;
use rage_theme::{AccentPreset, DockStyle, RageTheme, ThemeMode, WindowButtonsSide};
use zbus::{interface, object_server::SignalEmitter};

pub struct ThemeService {
    theme: Arc<Mutex<RageTheme>>,
}

impl ThemeService {
    pub fn new(initial: RageTheme) -> Self {
        Self {
            theme: Arc::new(Mutex::new(initial)),
        }
    }

    async fn update_and_emit(
        &self,
        ctxt: &SignalEmitter<'_>,
        f: impl FnOnce(&mut RageTheme),
    ) -> zbus::fdo::Result<()> {
        let snap = {
            let mut guard = self.theme.lock().expect("theme mutex");
            f(&mut guard);
            let _ = save_theme(&guard);
            ThemeSnapshot::from(&*guard)
        };
        Self::theme_changed(ctxt, snap).await?;
        Ok(())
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
        self.update_and_emit(&ctxt, |g| g.prefs.notif_lockscreen = v).await
    }

    async fn set_night_color(
        &self,
        v: bool,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.update_and_emit(&ctxt, |g| g.prefs.night_color = v).await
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

    #[zbus(signal)]
    async fn theme_changed(ctxt: &SignalEmitter<'_>, snapshot: ThemeSnapshot) -> zbus::Result<()>;
}

pub fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("rageos").join("theme.conf"))
}

pub fn load_or_default_theme() -> RageTheme {
    let Some(path) = config_path() else {
        return RageTheme::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return RageTheme::default();
    };
    parse_theme_conf(&raw)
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

/// Syncs RageOS Light/Dark preference to GTK3, GTK4, and `gsettings` (`color-scheme`)
/// so Firefox, Electron, GTK4/libadwaita, and Qt apps match the desktop appearance automatically.
fn sync_gtk_and_portal_theme(theme: &RageTheme) {
    let dark = matches!(theme.mode, ThemeMode::Dark);
    let Some(cfg_root) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    else {
        return;
    };
    let ini = format!(
        "[Settings]\ngtk-application-prefer-dark-theme={}\ngtk-icon-theme-name=RageOS\n",
        if dark { 1 } else { 0 }
    );
    for dir in ["gtk-3.0", "gtk-4.0"] {
        let p = cfg_root.join(dir);
        if fs::create_dir_all(&p).is_ok() {
            let _ = fs::write(p.join("settings.ini"), &ini);
        }
    }
    let scheme = if dark { "prefer-dark" } else { "default" };
    std::thread::spawn(move || {
        let _ = std::process::Command::new("gsettings")
            .args(["set", "org.gnome.desktop.interface", "color-scheme", scheme])
            .status();
    });
}

pub fn serialize_theme_conf(theme: &RageTheme) -> String {
    format!(
        "dark_mode={}\naccent={}\ndock_floating={}\ndock_auto_hide={}\ndock_icon_size={}\nbuttons_left={}\ncolored_window_controls={}\nwallpaper={}\nshow_battery={}\nshow_wifi={}\nshow_search={}\nclock_24h={}\ndnd_enabled={}\nnotif_banners={}\nnotif_lockscreen={}\nnight_color={}\nnatural_scroll={}\ntap_to_click={}\npointer_speed={}\ndisplay_scale_pct={}\n",
        matches!(theme.mode, ThemeMode::Dark),
        theme.accent as u8,
        matches!(theme.shell.dock_style, DockStyle::Floating),
        theme.shell.dock_auto_hide,
        theme.shell.dock_icon_size,
        matches!(theme.shell.buttons_side, WindowButtonsSide::Left),
        theme.geometry.colored_window_controls,
        theme.wallpaper_path,
        theme.prefs.show_battery,
        theme.prefs.show_wifi,
        theme.prefs.show_search,
        theme.prefs.clock_24h,
        theme.prefs.dnd_enabled,
        theme.prefs.notif_banners,
        theme.prefs.notif_lockscreen,
        theme.prefs.night_color,
        theme.prefs.natural_scroll,
        theme.prefs.tap_to_click,
        theme.prefs.pointer_speed,
        theme.prefs.display_scale_pct,
    )
}

pub fn parse_theme_conf(raw: &str) -> RageTheme {
    let mut theme = RageTheme::default();
    for line in raw.lines() {
        let Some((k, v)) = line.trim().split_once('=') else {
            continue;
        };
        let val = v.trim();
        match k.trim() {
            "dark_mode" => {
                theme.mode = if val == "true" {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
            }
            "accent" => {
                if let Ok(idx) = val.parse::<u8>() {
                    theme.accent = AccentPreset::from_index(idx);
                }
            }
            "dock_floating" => {
                theme.shell.dock_style = if val == "false" {
                    DockStyle::FullPanel
                } else {
                    DockStyle::Floating
                };
            }
            "dock_auto_hide" => theme.shell.dock_auto_hide = val == "true",
            "dock_icon_size" => {
                if let Ok(sz) = val.parse::<i32>() {
                    let sz = sz.clamp(36, 72);
                    theme.shell.dock_icon_size = sz;
                    theme.shell.dock_height = sz + 32;
                }
            }
            "buttons_left" => {
                theme.shell.buttons_side = if val == "false" {
                    WindowButtonsSide::Right
                } else {
                    WindowButtonsSide::Left
                };
            }
            "colored_window_controls" => theme.geometry.colored_window_controls = val == "true",
            "wallpaper" if !val.is_empty() => theme.wallpaper_path = val.to_string(),
            "show_battery" => theme.prefs.show_battery = val == "true",
            "show_wifi" => theme.prefs.show_wifi = val == "true",
            "show_search" => theme.prefs.show_search = val == "true",
            "clock_24h" => theme.prefs.clock_24h = val == "true",
            "dnd_enabled" => theme.prefs.dnd_enabled = val == "true",
            "notif_banners" => theme.prefs.notif_banners = val == "true",
            "notif_lockscreen" => theme.prefs.notif_lockscreen = val == "true",
            "night_color" => theme.prefs.night_color = val == "true",
            "natural_scroll" => theme.prefs.natural_scroll = val == "true",
            "tap_to_click" => theme.prefs.tap_to_click = val == "true",
            "pointer_speed" => {
                if let Ok(s) = val.parse::<u8>() {
                    theme.prefs.pointer_speed = s.clamp(0, 100);
                }
            }
            "display_scale_pct" => {
                if let Ok(pct) = val.parse::<u16>() {
                    theme.prefs.display_scale_pct = pct.clamp(100, 200);
                }
            }
            _ => {}
        }
    }
    theme
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_theme_config_file() {
        let mut theme = RageTheme::default();
        theme.mode = ThemeMode::Dark;
        theme.accent = AccentPreset::Purple;
        theme.shell.dock_style = DockStyle::FullPanel;
        theme.shell.buttons_side = WindowButtonsSide::Right;
        theme.prefs.show_battery = false;
        theme.prefs.clock_24h = false;
        theme.prefs.night_color = true;
        theme.prefs.pointer_speed = 72;
        theme.prefs.display_scale_pct = 125;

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
    }
}
