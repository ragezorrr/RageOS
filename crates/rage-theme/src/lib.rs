//! Central visual design tokens for RageOS.
//!
//! All compositor shell elements (top bar, dock, control center, launcher, lock screen)
//! and native `rage-ui` applications read from these tokens to guarantee 1:1 visual parity.

use serde::{Deserialize, Serialize};

/// Active system color scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

impl ThemeMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

/// RGBA color normalized to `[0.0, 1.0]` for GPU shaders and UI toolkits.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    pub const fn from_rgb_hex(hex: u32) -> Self {
        Self::from_rgba8(
            ((hex >> 16) & 0xFF) as u8,
            ((hex >> 8) & 0xFF) as u8,
            (hex & 0xFF) as u8,
            255,
        )
    }

    pub const fn with_alpha(self, alpha: f32) -> Self {
        Self { a: alpha, ..self }
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// System accent presets aligned with the core 7-color palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AccentPreset {
    #[default]
    Blue = 0,
    Red = 1,
    Green = 2,
    Purple = 3,
    Pink = 4,
    Orange = 5,
    Grey = 6,
}

impl AccentPreset {
    pub const ALL: [Self; 7] = [
        Self::Blue,
        Self::Red,
        Self::Green,
        Self::Purple,
        Self::Pink,
        Self::Orange,
        Self::Grey,
    ];

    pub const fn from_index(idx: u8) -> Self {
        match idx {
            1 => Self::Red,
            2 => Self::Green,
            3 => Self::Purple,
            4 => Self::Pink,
            5 => Self::Orange,
            6 => Self::Grey,
            _ => Self::Blue,
        }
    }

    pub const fn color(self) -> Color {
        match self {
            Self::Blue => Color::from_rgb_hex(0x3385FF),
            Self::Red => Color::from_rgb_hex(0xFF5C6D),
            Self::Green => Color::from_rgb_hex(0x35BF56),
            Self::Purple => Color::from_rgb_hex(0x8266FF),
            Self::Pink => Color::from_rgb_hex(0xCA64AC),
            Self::Orange => Color::from_rgb_hex(0xFEA042),
            Self::Grey => Color::from_rgb_hex(0x4F596B),
        }
    }
}

/// Resolved semantic color palette for a theme mode and accent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Palette {
    pub window_bg: Color,
    pub window_translucent_bg: Color,
    pub window_inactive_bg: Color,
    pub surface_bg: Color,
    pub alt_surface_bg: Color,
    pub elevated_bg: Color,
    pub shell_glass_bg: Color,
    pub shell_border: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub placeholder_text: Color,
    pub separator: Color,
    pub header_separator: Color,
    pub accent: Color,
    pub destructive: Color,
    pub success: Color,
    pub warning: Color,
    pub control_bg: Color,
    pub control_hover: Color,
    pub control_border: Color,
    pub text_muted: Color,
    pub desktop_fallback_bg: Color,
}

impl Palette {
    pub const fn resolve(mode: ThemeMode, accent: AccentPreset) -> Self {
        let accent_color = accent.color();
        match mode {
            ThemeMode::Light => Self {
                window_bg: Color::from_rgb_hex(0xF5F6FA),
                window_translucent_bg: Color::from_rgba8(245, 246, 250, 204),
                window_inactive_bg: Color::from_rgba8(245, 246, 250, 230),
                surface_bg: Color::from_rgb_hex(0xFFFFFF),
                alt_surface_bg: Color::from_rgb_hex(0xF2F4F5),
                elevated_bg: Color::from_rgba8(255, 255, 255, 242),
                shell_glass_bg: Color::from_rgba8(255, 255, 255, 153),
                shell_border: Color::from_rgba8(0, 0, 0, 36),
                text_primary: Color::from_rgb_hex(0x323238),
                text_secondary: Color::from_rgb_hex(0x64646E),
                placeholder_text: Color::from_rgba8(50, 50, 56, 102),
                separator: Color::from_rgba8(90, 94, 108, 48),
                header_separator: Color::from_rgba8(50, 50, 56, 36),
                accent: accent_color,
                destructive: Color::from_rgb_hex(0xD92D20),
                success: Color::from_rgb_hex(0x28A745),
                warning: Color::from_rgb_hex(0xD97706),
                control_bg: Color::from_rgba8(50, 50, 56, 15),
                control_hover: Color::from_rgba8(50, 50, 56, 28),
                control_border: Color::from_rgba8(50, 50, 56, 51),
                text_muted: Color::from_rgb_hex(0x888A96),
                desktop_fallback_bg: Color::from_rgb_hex(0x2B8ADA),
            },
            ThemeMode::Dark => Self {
                window_bg: Color::from_rgb_hex(0x1C1C1D),
                window_translucent_bg: Color::from_rgba8(28, 28, 29, 217),
                window_inactive_bg: Color::from_rgba8(28, 28, 29, 235),
                surface_bg: Color::from_rgb_hex(0x2C2C2D),
                alt_surface_bg: Color::from_rgb_hex(0x3C3C3D),
                elevated_bg: Color::from_rgba8(43, 43, 48, 242),
                shell_glass_bg: Color::from_rgba8(43, 43, 48, 153),
                shell_border: Color::from_rgba8(255, 255, 255, 36),
                text_primary: Color::from_rgb_hex(0xFFFFFF),
                text_secondary: Color::from_rgb_hex(0xA6ABB6),
                placeholder_text: Color::from_rgba8(255, 255, 255, 102),
                separator: Color::from_rgba8(136, 136, 136, 77),
                header_separator: Color::from_rgba8(255, 255, 255, 31),
                accent: accent_color,
                destructive: Color::from_rgb_hex(0xFF453A),
                success: Color::from_rgb_hex(0x35BF56),
                warning: Color::from_rgb_hex(0xFEA042),
                control_bg: Color::from_rgba8(255, 255, 255, 18),
                control_hover: Color::from_rgba8(255, 255, 255, 30),
                control_border: Color::from_rgba8(255, 255, 255, 71),
                text_muted: Color::from_rgb_hex(0x7C808D),
                desktop_fallback_bg: Color::from_rgb_hex(0x162238),
            },
        }
    }
}

/// Shared corner radii, border widths, continuous-corner flags, and blur intensities.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub window_radius: f32,
    pub overlay_radius: f32,
    pub huge_radius: f32,
    pub card_radius: f32,
    pub medium_radius: f32,
    pub control_radius: f32,
    pub dock_radius: f32,
    pub sidebar_width: f32,
    pub titlebar_height: f32,
    pub window_button_size: f32,
    pub blur_radius: f32,
    pub border_width: f32,
    pub continuous_corners: bool,
    pub colored_window_controls: bool,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            window_radius: 14.0,
            overlay_radius: 16.0,
            huge_radius: 14.0,
            card_radius: 12.0,
            medium_radius: 10.0,
            control_radius: 8.0,
            dock_radius: 28.0,
            sidebar_width: 220.0,
            titlebar_height: 40.0,
            window_button_size: 22.0,
            blur_radius: 30.0,
            border_width: 1.0,
            continuous_corners: true,
            colored_window_controls: false,
        }
    }
}

/// Standardized logical spacing scale shared across Shell overlays and `rage-ui` views.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Spacing {
    pub small: f32,
    pub medium: f32,
    pub large: f32,
}

impl Default for Spacing {
    fn default() -> Self {
        Self {
            small: 6.0,
            medium: 9.0,
            large: 12.0,
        }
    }
}

/// Dock layout mode matching Settings -> Dock options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DockStyle {
    #[default]
    Floating,
    FullPanel,
}

/// Window control button alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WindowButtonsSide {
    #[default]
    Left,
    Right,
}

/// Shell panel dimensions (logical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShellMetrics {
    pub topbar_height: i32,
    pub dock_height: i32,
    pub dock_bottom_margin: i32,
    pub dock_icon_size: i32,
    pub dock_padding_x: i32,
    pub dock_style: DockStyle,
    pub dock_auto_hide: bool,
    pub dock_magnify: bool,
    pub buttons_side: WindowButtonsSide,
}

impl Default for ShellMetrics {
    fn default() -> Self {
        Self {
            topbar_height: 32,
            dock_height: 86,
            dock_bottom_margin: 5,
            dock_icon_size: 54,
            dock_padding_x: 16,
            dock_style: DockStyle::Floating,
            dock_auto_hide: false,
            dock_magnify: true,
            buttons_side: WindowButtonsSide::Left,
        }
    }
}

/// Desktop wallpaper scaling / framing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WallpaperFill {
    #[default]
    Fill = 0,
    Fit = 1,
    Stretch = 2,
    Center = 3,
}

impl WallpaperFill {
    pub fn from_index(idx: u8) -> Self {
        match idx {
            1 => Self::Fit,
            2 => Self::Stretch,
            3 => Self::Center,
            _ => Self::Fill,
        }
    }
}

/// Desktop behavior preferences synchronized between Settings, Daemons, and Compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPrefs {
    pub show_battery: bool,
    pub show_battery_pct: bool,
    pub show_input_name: bool,
    pub show_wifi: bool,
    pub show_search: bool,
    pub clock_24h: bool,
    pub dnd_enabled: bool,
    pub notif_banners: bool,
    pub notif_lockscreen: bool,
    /// `0` = Off, `1` = Private (hide body), `2` = Full preview.
    pub notif_lockscreen_mode: u8,
    /// Auto-dismiss duration for normal banners in seconds (`3 | 5 | 8 | 12`, clamped `2..=30`).
    pub notif_duration_secs: u8,
    pub notif_sound: bool,
    pub night_color: bool,
    pub reduce_transparency: bool,
    pub natural_scroll: bool,
    pub tap_to_click: bool,
    pub pointer_speed: u8,
    pub display_scale_pct: u16,
    /// `0` = Fill, `1` = Fit, `2` = Stretch, `3` = Center.
    pub wallpaper_fill: u8,
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            show_battery: true,
            show_battery_pct: false,
            show_input_name: false,
            show_wifi: true,
            show_search: true,
            clock_24h: true,
            dnd_enabled: false,
            notif_banners: true,
            notif_lockscreen: true,
            notif_lockscreen_mode: 2,
            notif_duration_secs: 5,
            notif_sound: true,
            night_color: false,
            reduce_transparency: false,
            natural_scroll: true,
            tap_to_click: true,
            pointer_speed: 50,
            display_scale_pct: 100,
            wallpaper_fill: 0,
        }
    }
}

/// Complete active theme configuration distributed across the OS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RageTheme {
    pub mode: ThemeMode,
    pub accent: AccentPreset,
    pub geometry: Geometry,
    pub shell: ShellMetrics,
    pub prefs: DesktopPrefs,
    pub font_family: String,
    pub font_size_pt: f32,
    pub icon_theme: String,
    pub wallpaper_path: String,
}

impl Default for RageTheme {
    fn default() -> Self {
        Self {
            mode: ThemeMode::Light,
            accent: AccentPreset::Blue,
            geometry: Geometry::default(),
            shell: ShellMetrics::default(),
            prefs: DesktopPrefs::default(),
            font_family: "Inter".to_string(),
            font_size_pt: 9.0,
            icon_theme: "RageOS".to_string(),
            wallpaper_path: "default.jpg".to_string(),
        }
    }
}

impl RageTheme {
    pub fn palette(&self) -> Palette {
        Palette::resolve(self.mode, self.accent)
    }

    pub fn base_font_px(&self) -> f32 {
        self.font_size_pt * 4.0 / 3.0
    }
}

/// Returns `$XDG_CONFIG_HOME/rageos/theme.conf` (or `~/.config/rageos/theme.conf`).
pub fn theme_config_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("rageos").join("theme.conf"))
}

/// Serializes `RageTheme` into the canonical key=value `theme.conf` format.
pub fn serialize_theme_conf(theme: &RageTheme) -> String {
    format!(
        "dark_mode={}\naccent={}\ndock_floating={}\ndock_auto_hide={}\ndock_magnify={}\ndock_icon_size={}\nbuttons_left={}\ncolored_window_controls={}\nwallpaper={}\nwallpaper_fill={}\nshow_battery={}\nshow_battery_pct={}\nshow_input_name={}\nshow_wifi={}\nshow_search={}\nclock_24h={}\ndnd_enabled={}\nnotif_banners={}\nnotif_lockscreen={}\nnotif_lockscreen_mode={}\nnotif_duration_secs={}\nnotif_sound={}\nnight_color={}\nreduce_transparency={}\nnatural_scroll={}\ntap_to_click={}\npointer_speed={}\ndisplay_scale_pct={}\n",
        matches!(theme.mode, ThemeMode::Dark),
        theme.accent as u8,
        matches!(theme.shell.dock_style, DockStyle::Floating),
        theme.shell.dock_auto_hide,
        theme.shell.dock_magnify,
        theme.shell.dock_icon_size,
        matches!(theme.shell.buttons_side, WindowButtonsSide::Left),
        theme.geometry.colored_window_controls,
        theme.wallpaper_path,
        theme.prefs.wallpaper_fill.min(3),
        theme.prefs.show_battery,
        theme.prefs.show_battery_pct,
        theme.prefs.show_input_name,
        theme.prefs.show_wifi,
        theme.prefs.show_search,
        theme.prefs.clock_24h,
        theme.prefs.dnd_enabled,
        theme.prefs.notif_banners,
        theme.prefs.notif_lockscreen,
        theme.prefs.notif_lockscreen_mode,
        theme.prefs.notif_duration_secs,
        theme.prefs.notif_sound,
        theme.prefs.night_color,
        theme.prefs.reduce_transparency,
        theme.prefs.natural_scroll,
        theme.prefs.tap_to_click,
        theme.prefs.pointer_speed,
        theme.prefs.display_scale_pct,
    )
}

/// Parses key=value lines from `theme.conf` on top of `RageTheme::default()`.
pub fn parse_theme_conf(raw: &str) -> RageTheme {
    let mut theme = RageTheme::default();
    let mut saw_lock_mode = false;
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
            "dock_magnify" => theme.shell.dock_magnify = val == "true",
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
            "show_battery_pct" => theme.prefs.show_battery_pct = val == "true",
            "show_input_name" => theme.prefs.show_input_name = val == "true",
            "show_wifi" => theme.prefs.show_wifi = val == "true",
            "show_search" => theme.prefs.show_search = val == "true",
            "clock_24h" => theme.prefs.clock_24h = val == "true",
            "dnd_enabled" => theme.prefs.dnd_enabled = val == "true",
            "notif_banners" => theme.prefs.notif_banners = val == "true",
            "notif_lockscreen" => theme.prefs.notif_lockscreen = val == "true",
            "notif_lockscreen_mode" => {
                if let Ok(m) = val.parse::<u8>() {
                    saw_lock_mode = true;
                    theme.prefs.notif_lockscreen_mode = m.min(2);
                }
            }
            "notif_duration_secs" => {
                if let Ok(d) = val.parse::<u8>() {
                    theme.prefs.notif_duration_secs = d.clamp(2, 30);
                }
            }
            "notif_sound" => theme.prefs.notif_sound = val == "true",
            "night_color" => theme.prefs.night_color = val == "true",
            "reduce_transparency" => theme.prefs.reduce_transparency = val == "true",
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
            "wallpaper_fill" => {
                if let Ok(m) = val.parse::<u8>() {
                    theme.prefs.wallpaper_fill = m.min(3);
                }
            }
            _ => {}
        }
    }
    if !saw_lock_mode && !theme.prefs.notif_lockscreen {
        theme.prefs.notif_lockscreen_mode = 0;
    } else if saw_lock_mode {
        theme.prefs.notif_lockscreen = theme.prefs.notif_lockscreen_mode > 0;
    }
    theme
}

/// Loads persisted `theme.conf` or falls back to `RageTheme::default()`.
pub fn load_or_default_theme() -> RageTheme {
    let Some(path) = theme_config_path() else {
        return RageTheme::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return RageTheme::default();
    };
    parse_theme_conf(&raw)
}

/// Loads system-wide or user `theme.conf` for the login greeter, falling back to `RageTheme::default()`.
pub fn load_greeter_theme() -> RageTheme {
    let etc_path = std::path::Path::new("/etc/rageos/theme.conf");
    if let Ok(raw) = std::fs::read_to_string(etc_path) {
        return parse_theme_conf(&raw);
    }
    if let Some(path) = theme_config_path() {
        if let Ok(raw) = std::fs::read_to_string(path) {
            return parse_theme_conf(&raw);
        }
    }
    if let Ok(entries) = std::fs::read_dir("/home") {
        let mut homes: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        homes.sort();
        for home in homes {
            let conf = home.join(".config").join("rageos").join("theme.conf");
            if let Ok(raw) = std::fs::read_to_string(conf) {
                return parse_theme_conf(&raw);
            }
        }
    }
    RageTheme::default()
}

fn rageos_config_file(name: &str) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("rageos").join(name))
}

/// Returns the configuration path for muted notification application identifiers.
pub fn notif_rules_path() -> Option<std::path::PathBuf> {
    rageos_config_file("notif_rules.conf")
}

/// Returns the configuration path for notification sound-muted application identifiers.
pub fn notif_sound_rules_path() -> Option<std::path::PathBuf> {
    rageos_config_file("notif_sound_rules.conf")
}

/// Normalizes an application identifier or display name for consistent notification rule matching.
pub fn normalize_notif_app_key(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(".desktop").trim();
    if let Some(tail) = trimmed.rsplit('.').next() {
        tail.trim().to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn compact_notif_key(raw: &str) -> String {
    normalize_notif_app_key(raw)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn load_notif_key_list_if_present(path: &std::path::Path) -> Option<Vec<String>> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut out = Vec::new();
    for line in raw.lines() {
        let norm = normalize_notif_app_key(line);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    Some(out)
}

fn save_notif_key_list_to(path: &std::path::Path, apps: &[String]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut uniq = Vec::new();
    for a in apps {
        let norm = normalize_notif_app_key(a);
        if !norm.is_empty() && !uniq.contains(&norm) {
            uniq.push(norm);
        }
    }
    uniq.sort();
    std::fs::write(path, uniq.join("\n"))
}

/// Loads muted application keys from a specific rules file.
pub fn load_muted_notif_apps_from(path: &std::path::Path) -> Vec<String> {
    load_notif_key_list_if_present(path).unwrap_or_default()
}

/// Loads muted application keys from `~/.config/rageos/notif_rules.conf`.
pub fn load_muted_notif_apps() -> Vec<String> {
    notif_rules_path()
        .map(|p| load_muted_notif_apps_from(&p))
        .unwrap_or_default()
}

/// Saves muted application keys to a specific rules file.
pub fn save_muted_notif_apps_to(path: &std::path::Path, apps: &[String]) -> std::io::Result<()> {
    save_notif_key_list_to(path, apps)
}

/// Saves muted application keys to `~/.config/rageos/notif_rules.conf`.
pub fn save_muted_notif_apps(apps: &[String]) -> std::io::Result<()> {
    let Some(path) = notif_rules_path() else {
        return Ok(());
    };
    save_muted_notif_apps_to(&path, apps)
}

/// Loads sound-muted application keys from `path` when the config file exists (`None` if not configured yet).
pub fn load_silent_notif_apps_from(path: &std::path::Path) -> Option<Vec<String>> {
    load_notif_key_list_if_present(path)
}

/// Resolves sound-muted notification app keys from `path`, falling back to normalized defaults if unconfigured.
pub fn load_effective_silent_notif_apps_from(
    path: &std::path::Path,
    default_identifiers: &[String],
) -> Vec<String> {
    if let Some(saved) = load_silent_notif_apps_from(path) {
        return saved;
    }
    let mut defaults = Vec::new();
    for raw in default_identifiers {
        let norm = normalize_notif_app_key(raw);
        if !norm.is_empty() && !defaults.contains(&norm) {
            defaults.push(norm);
        }
    }
    defaults
}

/// Saves sound-muted application keys to a specific rules file.
pub fn save_silent_notif_apps_to(path: &std::path::Path, apps: &[String]) -> std::io::Result<()> {
    save_notif_key_list_to(path, apps)
}

/// Saves sound-muted application keys to `~/.config/rageos/notif_sound_rules.conf`.
pub fn save_silent_notif_apps(apps: &[String]) -> std::io::Result<()> {
    let Some(path) = notif_sound_rules_path() else {
        return Ok(());
    };
    save_silent_notif_apps_to(&path, apps)
}

/// Returns `true` when either `desktop_entry` or `app_name` matches a notification rule list.
pub fn is_notif_app_muted(muted: &[String], desktop_entry: &str, app_name: &str) -> bool {
    let de = normalize_notif_app_key(desktop_entry);
    let an = normalize_notif_app_key(app_name);
    let de_c = compact_notif_key(desktop_entry);
    let an_c = compact_notif_key(app_name);
    muted.iter().any(|m| {
        (!de.is_empty() && (m == &de || (!de_c.is_empty() && compact_notif_key(m) == de_c)))
            || (!an.is_empty() && (m == &an || (!an_c.is_empty() && compact_notif_key(m) == an_c)))
    })
}

/// Returns the user directory storing imported custom wallpapers (`~/.local/share/rageos/wallpapers`).
pub fn custom_wallpapers_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })?;
    Some(base.join("rageos").join("wallpapers"))
}

/// Returns `true` when `path` has a supported wallpaper image extension (`png`, `jpg`, `jpeg`, `webp`, `svg`).
pub fn is_supported_wallpaper_path(path: &std::path::Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg")
}

/// Lists custom wallpaper image files in `dir`, ordered newest-first.
pub fn list_custom_wallpapers_in(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(u64, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() || !is_supported_wallpaper_path(&p) {
                return None;
            }
            let mtime = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some((mtime, p))
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    items.into_iter().map(|(_, p)| p).collect()
}

/// Lists imported custom wallpapers from `~/.local/share/rageos/wallpapers`.
pub fn list_custom_wallpapers() -> Vec<std::path::PathBuf> {
    custom_wallpapers_dir()
        .map(|d| list_custom_wallpapers_in(&d))
        .unwrap_or_default()
}

/// Imports a user-selected image into `dir` so custom wallpapers persist even if the source is moved/deleted.
pub fn import_custom_wallpaper_to(
    dir: &std::path::Path,
    src: &std::path::Path,
) -> std::io::Result<std::path::PathBuf> {
    if !src.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "wallpaper image not found",
        ));
    }
    if !is_supported_wallpaper_path(src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsupported wallpaper format",
        ));
    }
    std::fs::create_dir_all(dir)?;
    let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let canon_src = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    if canon_src.parent().is_some_and(|p| p == canon_dir) {
        return Ok(canon_src);
    }
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("wallpaper");
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let src_len = std::fs::metadata(src)?.len();
    for idx in 0..1000u32 {
        let name = if idx == 0 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{idx}.{ext}")
        };
        let candidate = canon_dir.join(name);
        if candidate.exists() {
            if std::fs::metadata(&candidate)
                .map(|m| m.len() == src_len)
                .unwrap_or(false)
                && std::fs::read(&candidate).ok() == std::fs::read(src).ok()
            {
                return Ok(candidate);
            }
            continue;
        }
        std::fs::copy(src, &candidate)?;
        return Ok(candidate);
    }
    Err(std::io::Error::other("could not allocate custom wallpaper filename"))
}

/// Imports a user-selected image into `~/.local/share/rageos/wallpapers`.
pub fn import_custom_wallpaper(src: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let dir = custom_wallpapers_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "home directory unavailable")
    })?;
    import_custom_wallpaper_to(&dir, src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_notif_prefs_and_muted_app_rules() {
        let mut theme = RageTheme::default();
        theme.prefs.notif_lockscreen_mode = 1;
        theme.prefs.notif_duration_secs = 12;
        theme.prefs.notif_sound = false;
        let decoded = parse_theme_conf(&serialize_theme_conf(&theme));
        assert_eq!(decoded.prefs.notif_lockscreen_mode, 1);
        assert_eq!(decoded.prefs.notif_duration_secs, 12);
        assert!(!decoded.prefs.notif_sound);

        let path = std::env::temp_dir().join("rage_theme_notif_rules_test.conf");
        let _ = std::fs::remove_file(&path);
        save_muted_notif_apps_to(&path, &["org.rageos.Store.desktop".into(), "  rage-files ".into()])
            .unwrap();
        let loaded = load_muted_notif_apps_from(&path);
        assert!(is_notif_app_muted(&loaded, "org.rageos.Store.desktop", "Store"));
        assert!(is_notif_app_muted(&loaded, "", "rage-files"));
        assert!(is_notif_app_muted(&["web-browser".into()], "", "Web Browser"));
        assert!(!is_notif_app_muted(&loaded, "", "Terminal"));
        let _ = std::fs::remove_file(&path);

        let snd_path = std::env::temp_dir().join("rage_theme_notif_sound_rules_test.conf");
        let _ = std::fs::remove_file(&snd_path);
        assert!(load_silent_notif_apps_from(&snd_path).is_none());
        save_silent_notif_apps_to(&snd_path, &[]).unwrap();
        assert_eq!(load_silent_notif_apps_from(&snd_path), Some(Vec::new()));
        let _ = std::fs::remove_file(&snd_path);
    }

    #[test]
    fn resolves_light_and_dark_palettes() {
        let mut theme = RageTheme::default();
        assert_eq!(theme.mode, ThemeMode::Light);
        assert_eq!(theme.palette().window_bg, Color::from_rgb_hex(0xF5F6FA));
        assert_eq!(theme.palette().accent, Color::from_rgb_hex(0x3385FF));

        theme.mode = theme.mode.toggled();
        assert_eq!(theme.mode, ThemeMode::Dark);
        assert_eq!(theme.palette().window_bg, Color::from_rgb_hex(0x1C1C1D));
        assert_eq!(AccentPreset::from_index(3), AccentPreset::Purple);
    }

    #[test]
    fn roundtrips_dock_icon_size_and_height() {
        let mut theme = RageTheme::default();
        theme.shell.dock_icon_size = 36;
        theme.shell.dock_height = 68;
        theme.shell.dock_auto_hide = true;
        theme.shell.dock_magnify = false;
        let encoded = serialize_theme_conf(&theme);
        let decoded = parse_theme_conf(&encoded);
        assert_eq!(decoded.shell.dock_icon_size, 36);
        assert_eq!(decoded.shell.dock_height, 68);
        assert!(decoded.shell.dock_auto_hide);
        assert!(!decoded.shell.dock_magnify);
    }

    #[test]
    fn semantic_tokens_and_spacing_defaults_align() {
        let light = Palette::resolve(ThemeMode::Light, AccentPreset::Blue);
        let dark = Palette::resolve(ThemeMode::Dark, AccentPreset::Blue);
        assert_ne!(light.control_bg, dark.control_bg);
        assert_ne!(light.control_hover, dark.control_hover);
        assert_ne!(light.text_muted, dark.text_muted);
        assert_ne!(light.success, light.destructive);
        assert_ne!(dark.warning, dark.destructive);

        let geom = Geometry::default();
        assert_eq!(geom.sidebar_width, 220.0);
        assert_eq!(geom.overlay_radius, 16.0);

        let spacing = Spacing::default();
        assert_eq!((spacing.small, spacing.medium, spacing.large), (6.0, 9.0, 12.0));

        let _ = load_greeter_theme();
    }

    #[test]
    fn imports_lists_and_deduplicates_custom_wallpapers() {
        let base = std::env::temp_dir().join("rage_theme_custom_wp_test");
        let _ = std::fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let wp_dir = base.join("wallpapers");
        std::fs::create_dir_all(&src_dir).unwrap();

        let img1 = src_dir.join("sunset.png");
        let img2 = src_dir.join("sunset_copy.png");
        let bad = src_dir.join("notes.txt");
        std::fs::write(&img1, b"png-bytes-1").unwrap();
        std::fs::write(&img2, b"png-bytes-1").unwrap();
        std::fs::write(&bad, b"text").unwrap();

        assert!(is_supported_wallpaper_path(&img1));
        assert!(!is_supported_wallpaper_path(&bad));
        assert!(import_custom_wallpaper_to(&wp_dir, &bad).is_err());

        let dst1 = import_custom_wallpaper_to(&wp_dir, &img1).unwrap();
        assert!(dst1.is_file());
        // Importing an already-imported file is a no-op
        assert_eq!(import_custom_wallpaper_to(&wp_dir, &dst1).unwrap(), dst1);

        let listed = list_custom_wallpapers_in(&wp_dir);
        assert_eq!(listed, vec![dst1.clone()]);

        // Importing a second image creates a distinct file in wp_dir
        let img3 = src_dir.join("sunset.png");
        std::fs::write(&img3, b"png-bytes-2-different").unwrap();
        let dst2 = import_custom_wallpaper_to(&wp_dir, &img3).unwrap();
        assert_ne!(dst2, dst1);
        assert_eq!(list_custom_wallpapers_in(&wp_dir).len(), 2);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn wallpaper_fill_roundtrips_and_clamps_in_theme_conf() {
        for mode in 0..=3_u8 {
            let mut theme = RageTheme::default();
            theme.prefs.wallpaper_fill = mode;
            let raw = serialize_theme_conf(&theme);
            let parsed = parse_theme_conf(&raw);
            assert_eq!(parsed.prefs.wallpaper_fill, mode);
            assert_eq!(WallpaperFill::from_index(parsed.prefs.wallpaper_fill) as u8, mode);
        }
        let clamped = parse_theme_conf("wallpaper_fill=99\n");
        assert_eq!(clamped.prefs.wallpaper_fill, 3);
        assert_eq!(WallpaperFill::from_index(99), WallpaperFill::Fill);
    }
}
