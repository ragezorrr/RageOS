//! RageOS System Settings application with 1:1 desktop design parity.

use std::{path::PathBuf, sync::mpsc};

use rage_proto::{
    dbus::{SHELL_PATH, SHELL_SERVICE, THEME_PATH, THEME_SERVICE},
    ThemeSnapshot,
};
use rage_sys::{
    dbus_clients::{
        send_desktop_notification, system_bus, BluezAdapterProxy, DesktopNotification,
        NetworkManagerProxy, UPowerDeviceProxy,
    },
    desktop_apps::{
        is_self_voicing_desktop_entry, scan_applications, scan_self_voicing_notif_identifiers,
    },
    system_info::{
        current_username, list_backlights, list_local_users, read_battery_status,
        read_memory_info, read_os_info, set_backlight_ratio, trigger_system_reboot,
        BacklightDevice, OsInfo,
    },
    updates::{
        check_local_updates, check_system_updates, install_all_updates, requires_reboot,
        PendingPackageUpdate,
    },
};
use rage_theme::{
    custom_wallpapers_dir, import_custom_wallpaper, is_notif_app_muted,
    is_supported_wallpaper_path, list_custom_wallpapers, load_effective_silent_notif_apps_from,
    load_muted_notif_apps, normalize_notif_app_key, notif_sound_rules_path,
    save_muted_notif_apps, save_silent_notif_apps, AccentPreset, Color, DockStyle, RageTheme,
    ThemeMode, WindowButtonsSide,
};
use rage_ui::{
    apply_theme_snapshot, draw_glyph_icon, load_image_file, resolve_asset_path, run_app,
    spawn_open_file_picker, ActionValue, Canvas, FontCache, IconKind, KeyInput, Keysym,
    PremulImage, RageApp, Rect, UiContext, UiInteraction, Widget, WidgetAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubPage {
    About,
    SoftwareUpdate,
    DateTime,
    LanguageRegion,
    DefaultApps,
    Fonts,
    IconTheme,
    CursorStyle,
}

impl SubPage {
    fn title(self) -> &'static str {
        match self {
            Self::About => "About",
            Self::SoftwareUpdate => "Software Update",
            Self::DateTime => "Date & Time",
            Self::LanguageRegion => "Language & Region",
            Self::DefaultApps => "Default Apps",
            Self::Fonts => "Fonts",
            Self::IconTheme => "Icon Theme",
            Self::CursorStyle => "Cursor Style",
        }
    }
}

struct NavRowSpec {
    sub: SubPage,
    title: &'static str,
    subtitle: String,
    badge_hex: u32,
    icon: IconKind,
}

struct SectionSpec {
    title: &'static str,
    group_header: Option<&'static str>,
    badge_hex: u32,
    icon: IconKind,
    keywords: &'static str,
}

const SECTIONS: [SectionSpec; 15] = [
    SectionSpec {
        title: "Wi-Fi",
        group_header: Some("Network"),
        badge_hex: 0x0067FF,
        icon: IconKind::Wifi,
        keywords: "wifi wireless network ssid",
    },
    SectionSpec {
        title: "Bluetooth",
        group_header: None,
        badge_hex: 0x0067FF,
        icon: IconKind::Bluetooth,
        keywords: "bluetooth pair device audio",
    },
    SectionSpec {
        title: "Network",
        group_header: None,
        badge_hex: 0x0067FF,
        icon: IconKind::Network,
        keywords: "network proxy dns ip ethernet vpn",
    },
    SectionSpec {
        title: "Battery",
        group_header: None,
        badge_hex: 0x2EC347,
        icon: IconKind::Battery,
        keywords: "battery charge power percentage",
    },
    SectionSpec {
        title: "General",
        group_header: Some("Desktop"),
        badge_hex: 0x8E8E93,
        icon: IconKind::General,
        keywords: "general about update software datetime language region default apps",
    },
    SectionSpec {
        title: "Appearance",
        group_header: None,
        badge_hex: 0x03B4CB,
        icon: IconKind::DarkMode,
        keywords: "theme dark light auto accent transparency fonts cursor icons",
    },
    SectionSpec {
        title: "Wallpaper",
        group_header: None,
        badge_hex: 0x34B4A7,
        icon: IconKind::Wallpaper,
        keywords: "wallpaper background desktop picture",
    },
    SectionSpec {
        title: "Dock & Desktop",
        group_header: None,
        badge_hex: 0x8585FC,
        icon: IconKind::Dock,
        keywords: "dock taskbar floating hide magnification size",
    },
    SectionSpec {
        title: "Menu Bar",
        group_header: None,
        badge_hex: 0x007AFF,
        icon: IconKind::ControlCenter,
        keywords: "menubar topbar clock battery wifi search control center",
    },
    SectionSpec {
        title: "Notifications",
        group_header: None,
        badge_hex: 0xF16884,
        icon: IconKind::Notifications,
        keywords: "notifications do not disturb banners alerts",
    },
    SectionSpec {
        title: "Display",
        group_header: Some("Devices"),
        badge_hex: 0x0087ED,
        icon: IconKind::Brightness,
        keywords: "display brightness resolution scale night",
    },
    SectionSpec {
        title: "Sound",
        group_header: None,
        badge_hex: 0xF16884,
        icon: IconKind::Volume,
        keywords: "sound audio volume speaker microphone",
    },
    SectionSpec {
        title: "Power",
        group_header: None,
        badge_hex: 0xFE8433,
        icon: IconKind::Power,
        keywords: "power sleep lid dim timeout",
    },
    SectionSpec {
        title: "Input",
        group_header: None,
        badge_hex: 0x5E6AD2,
        icon: IconKind::Input,
        keywords: "mouse touchpad keyboard scroll tap speed layout shortcuts",
    },
    SectionSpec {
        title: "Users",
        group_header: None,
        badge_hex: 0xDA7C43,
        icon: IconKind::Lock,
        keywords: "user account password avatar login",
    },
];

const WALLPAPER_FILES: [&str; 12] = [
    "default.jpg",
    "wallpaper-1.jpg",
    "wallpaper-2.jpg",
    "wallpaper-3.jpg",
    "wallpaper-4.jpg",
    "wallpaper-5.jpg",
    "wallpaper-6.jpg",
    "wallpaper-7.jpg",
    "wallpaper-8.jpg",
    "wallpaper-9.jpg",
    "wallpaper-10.jpg",
    "wallpaper-11.jpg",
];

fn build_wallpaper_entries(active_path: &str) -> Vec<String> {
    let mut entries: Vec<String> = list_custom_wallpapers()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let active = std::path::Path::new(active_path);
    if active.is_absolute()
        && active.is_file()
        && is_supported_wallpaper_path(active)
        && !entries.iter().any(|e| e == active_path)
    {
        entries.insert(0, active_path.to_string());
    }
    for builtin in WALLPAPER_FILES {
        entries.push((*builtin).to_string());
    }
    entries
}

fn removable_custom_wallpaper_path(wp: &str) -> Option<PathBuf> {
    let custom_dir = custom_wallpapers_dir()?;
    let canon_dir = std::fs::canonicalize(custom_dir).ok()?;
    let canon_wp = std::fs::canonicalize(wp).ok()?;
    if canon_wp.is_file() && canon_wp.parent().is_some_and(|p| p == canon_dir) {
        Some(canon_wp)
    } else {
        None
    }
}

enum BgUpdate {
    SystemProbe(bool, bool, f64),
    Volume(f32, bool),
    Avatar(Option<PremulImage>),
    WallpaperThumbs(Vec<String>, Vec<Option<PremulImage>>),
    Wifi(Vec<(bool, String, String, String)>),
    Bluetooth(Vec<(String, String, bool)>),
    Net(Vec<(String, String, String)>),
    Audio(Vec<(String, String)>),
    Updates {
        items: Result<Vec<PendingPackageUpdate>, String>,
        from_manual_check: bool,
    },
    InstallResult {
        res: Result<String, String>,
        reboot_recommended: bool,
        remaining: Result<Vec<PendingPackageUpdate>, String>,
    },
}

struct SettingsApp {
    theme: RageTheme,
    tab: usize,
    subpage: Option<SubPage>,
    history: Vec<(usize, Option<SubPage>)>,
    history_pos: usize,
    sidebar_search: String,
    sidebar_scroll: f32,
    content_scroll: f32,
    max_sidebar_scroll: f32,
    max_content_scroll: f32,
    pointer_in_sidebar: bool,
    last_height: f32,
    bg_tx: mpsc::Sender<BgUpdate>,
    bg_rx: mpsc::Receiver<BgUpdate>,
    bg_pending: usize,

    auto_theme: bool,
    reduce_transparency: bool,
    show_batt_bar: bool,
    show_batt_pct: bool,
    show_wifi_bar: bool,
    show_search_bar: bool,
    clock_24h: bool,
    ntp_sync: bool,
    dnd_enabled: bool,
    notif_banners: bool,
    notif_lockscreen: bool,
    notif_lockscreen_mode: u8,
    notif_duration_secs: u8,
    notif_sound: bool,
    notif_muted_apps: Vec<String>,
    notif_silent_apps: Vec<String>,
    notif_app_rows: Vec<(String, String)>,
    temp_celsius: bool,
    font_size_slider: f32,
    cursor_size_idx: usize,
    pending_updates: Vec<PendingPackageUpdate>,
    update_status: String,
    update_installing: bool,
    update_reboot_required: bool,
    updates_remote_checked: bool,
    updates_checking: bool,

    wifi_on: bool,
    bt_on: bool,
    bt_discoverable: bool,
    proxy_mode: usize,
    power_mode: usize,
    battery_pct: f64,

    dock_auto_hide: bool,
    dock_magnify: bool,
    dock_icon_size: f32,

    brightness: f32,
    res_idx: usize,
    res_open: bool,
    scale_idx: usize,
    night_color: bool,

    selected_wallpaper: usize,
    wp_fill_idx: usize,
    wp_fill_open: bool,
    wp_entries: Vec<String>,
    wp_thumbs: Vec<Option<PremulImage>>,
    wp_thumbs_loaded: bool,
    wp_picker_rx: Option<mpsc::Receiver<Option<PathBuf>>>,

    volume: f32,
    muted: bool,
    mic_level: f32,
    mic_muted: bool,
    alert_idx: usize,

    dim_idx: usize,
    dim_open: bool,
    lid_sleep: bool,

    natural_scroll: bool,
    tap_to_click: bool,
    pointer_speed: f32,
    key_repeat: f32,

    username: String,
    local_users: Vec<String>,
    user_avatar: Option<PremulImage>,
    avatar_loaded: bool,
    auto_login: bool,

    backlights: Vec<BacklightDevice>,
    os_info: OsInfo,
    mem_total_gb: f32,
    mem_avail_gb: f32,

    battery_charging: bool,
    wifi_networks: Vec<(bool, String, String, String)>,
    bt_devices: Vec<(String, String, bool)>,
    net_interfaces: Vec<(String, String, String)>,
    audio_sinks: Vec<(String, String)>,
    audio_sink_idx: usize,
    kbd_layout_idx: usize,
}

fn resolve_section_tab_by_arg(name: &str) -> Option<usize> {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    };
    let target = norm(name);
    if target.is_empty() {
        return None;
    }
    SECTIONS.iter().position(|sec| norm(sec.title) == target)
}

fn toggle_notif_rule_key(list: &mut Vec<String>, app_id: &str, name: &str, enable: bool) {
    let key = normalize_notif_app_key(app_id);
    let name_key = normalize_notif_app_key(name);
    list.retain(|k| k != &key && k != &name_key && !is_notif_app_muted(std::slice::from_ref(k), app_id, name));
    if enable && !key.is_empty() {
        list.push(key);
    }
}

fn load_settings_silent_apps() -> Vec<String> {
    let defaults = scan_self_voicing_notif_identifiers();
    notif_sound_rules_path()
        .map(|p| load_effective_silent_notif_apps_from(&p, &defaults))
        .unwrap_or_else(|| {
            defaults
                .into_iter()
                .map(|s| normalize_notif_app_key(&s))
                .filter(|k| !k.is_empty())
                .collect()
        })
}

fn build_notif_app_rows(discover_desktop: bool) -> Vec<(String, String)> {
    let mut rows = vec![
        ("rage-files".to_string(), "Files".to_string()),
        ("rage-store".to_string(), "Software Store".to_string()),
        ("rage-terminal".to_string(), "Terminal".to_string()),
        ("rage-preview".to_string(), "Preview".to_string()),
        ("rage-screenshot".to_string(), "Screenshot".to_string()),
        ("rage-disks".to_string(), "Disks".to_string()),
        ("rage-clock".to_string(), "Clock".to_string()),
        ("rage-calendar".to_string(), "Calendar".to_string()),
    ];
    if discover_desktop {
        let mut scanned = scan_applications();
        scanned.sort_by_key(|a| !is_self_voicing_desktop_entry(a));
        for app in scanned {
            let key = normalize_notif_app_key(&app.id);
            if key.is_empty()
                || rows
                    .iter()
                    .any(|(k, name)| normalize_notif_app_key(k) == key || normalize_notif_app_key(name) == key)
            {
                continue;
            }
            rows.push((app.id, app.name));
            if rows.len() >= 20 {
                break;
            }
        }
    }
    rows
}

impl Default for SettingsApp {
    fn default() -> Self {
        let backlights = list_backlights();
        let brightness = backlights.first().map(|b| b.ratio()).unwrap_or(0.8);
        let os_info = read_os_info();
        let (mem_total_gb, mem_avail_gb) = read_memory_info()
            .map(|m| (m.total_kb as f32 / 1_048_576.0, m.available_kb as f32 / 1_048_576.0))
            .unwrap_or((16.0, 10.2));

        let (sys_pct, battery_charging) = read_battery_status();
        let battery_pct = if sys_pct > 0 { sys_pct as f64 } else { 100.0 };
        let username = current_username();
        let local_users = list_local_users();
        let args: Vec<String> = std::env::args().collect();
        let open_updates = args.iter().any(|a| a == "--software-update");
        let requested_tab = args
            .iter()
            .position(|a| a == "--tab")
            .and_then(|i| args.get(i + 1))
            .and_then(|name| resolve_section_tab_by_arg(name));
        let general_tab = SECTIONS.iter().position(|s| s.title == "General").unwrap_or(4);
        let appearance_tab = SECTIONS
            .iter()
            .position(|s| s.title == "Appearance")
            .unwrap_or(5);
        let (tab, subpage) = if open_updates {
            (general_tab, Some(SubPage::SoftwareUpdate))
        } else if let Some(t) = requested_tab {
            (t, None)
        } else {
            (appearance_tab, None)
        };

        let (bg_tx, bg_rx) = mpsc::channel();
        let init_tx = bg_tx.clone();
        std::thread::spawn(move || {
            let (vol, muted) = rage_sys::audio::get_sink_volume()
                .map(|a| (a.volume, a.muted))
                .unwrap_or((0.65, false));
            let _ = init_tx.send(BgUpdate::Volume(vol, muted));
            let _ = init_tx.send(BgUpdate::Avatar(load_user_avatar()));
            let (wifi_on, bt_on, upower_pct) = probe_system_states();
            let _ = init_tx.send(BgUpdate::SystemProbe(wifi_on, bt_on, upower_pct));
            let _ = init_tx.send(BgUpdate::Wifi(scan_wifi_networks()));
            let _ = init_tx.send(BgUpdate::Bluetooth(scan_bt_devices()));
            let _ = init_tx.send(BgUpdate::Net(scan_net_interfaces()));
            let _ = init_tx.send(BgUpdate::Audio(scan_audio_sinks()));
            let items = if open_updates {
                check_system_updates()
            } else {
                Ok(check_local_updates())
            };
            let _ = init_tx.send(BgUpdate::Updates {
                items,
                from_manual_check: open_updates,
            });
        });

        Self {
            theme: RageTheme::default(),
            tab,
            subpage,
            history: vec![(tab, subpage)],
            history_pos: 0,
            sidebar_search: String::new(),
            sidebar_scroll: 0.0,
            content_scroll: 0.0,
            max_sidebar_scroll: 0.0,
            max_content_scroll: 0.0,
            pointer_in_sidebar: false,
            last_height: 600.0,
            bg_tx,
            bg_rx,
            bg_pending: 8,
            auto_theme: false,
            reduce_transparency: false,
            show_batt_bar: true,
            show_batt_pct: false,
            show_wifi_bar: true,
            show_search_bar: true,
            clock_24h: true,
            ntp_sync: true,
            dnd_enabled: false,
            notif_banners: true,
            notif_lockscreen: true,
            notif_lockscreen_mode: 2,
            notif_duration_secs: 5,
            notif_sound: true,
            notif_muted_apps: load_muted_notif_apps(),
            notif_silent_apps: load_settings_silent_apps(),
            notif_app_rows: build_notif_app_rows(true),
            temp_celsius: true,
            font_size_slider: 0.45,
            cursor_size_idx: 0,
            pending_updates: Vec::new(),
            update_status: "Checking system packages...".into(),
            update_installing: false,
            update_reboot_required: false,
            updates_remote_checked: open_updates,
            updates_checking: open_updates,
            wifi_on: true,
            bt_on: true,
            bt_discoverable: false,
            proxy_mode: 0,
            power_mode: 1,
            battery_pct,
            dock_auto_hide: false,
            dock_magnify: true,
            dock_icon_size: 54.0,
            brightness,
            res_idx: 0,
            res_open: false,
            scale_idx: 0,
            night_color: false,
            selected_wallpaper: 0,
            wp_fill_idx: 0,
            wp_fill_open: false,
            wp_entries: build_wallpaper_entries("default.jpg"),
            wp_thumbs: Vec::new(),
            wp_thumbs_loaded: false,
            wp_picker_rx: None,
            volume: 0.65,
            muted: false,
            mic_level: 0.80,
            mic_muted: false,
            alert_idx: 0,
            dim_idx: 1,
            dim_open: false,
            lid_sleep: true,
            natural_scroll: true,
            tap_to_click: true,
            pointer_speed: 0.55,
            key_repeat: 0.60,
            username,
            local_users,
            user_avatar: None,
            avatar_loaded: true,
            auto_login: false,
            backlights,
            os_info,
            mem_total_gb,
            mem_avail_gb,
            battery_charging,
            wifi_networks: Vec::new(),
            bt_devices: Vec::new(),
            net_interfaces: Vec::new(),
            audio_sinks: Vec::new(),
            audio_sink_idx: 0,
            kbd_layout_idx: 0,
        }
    }
}

fn scan_audio_sinks() -> Vec<(String, String)> {
    let Ok(out) = std::process::Command::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
    else {
        return Vec::new();
    };
    let mut sinks = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 2 {
            let id = cols[1].trim().to_string();
            let friendly = id
                .trim_start_matches("alsa_output.")
                .trim_start_matches("bluez_output.")
                .replace(['_', '.'], " ");
            sinks.push((id, friendly));
            if sinks.len() >= 3 {
                break;
            }
        }
    }
    sinks
}

fn scan_wifi_networks() -> Vec<(bool, String, String, String)> {
    let Ok(out) = std::process::Command::new("nmcli")
        .args(["-t", "-f", "ACTIVE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list"])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut seen = Vec::new();
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(4, ':');
        let active = parts.next().unwrap_or("") == "yes";
        let ssid = parts.next().unwrap_or("").trim().to_string();
        let signal = parts.next().unwrap_or("").trim().to_string();
        let sec = parts.next().unwrap_or("Open").trim().to_string();
        if ssid.is_empty() || seen.contains(&ssid) {
            continue;
        }
        seen.push(ssid.clone());
        rows.push((active, ssid, signal, if sec.is_empty() { "Open".into() } else { sec }));
        if rows.len() >= 6 {
            break;
        }
    }
    rows
}

fn scan_bt_devices() -> Vec<(String, String, bool)> {
    let connected_raw = std::process::Command::new("bluetoothctl")
        .args(["devices", "Connected"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let Ok(out) = std::process::Command::new("bluetoothctl")
        .arg("devices")
        .output()
    else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(rest) = line.strip_prefix("Device ") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let mac = parts.next().unwrap_or("").trim().to_string();
        let name = parts.next().unwrap_or("Bluetooth Device").trim().to_string();
        if mac.is_empty() {
            continue;
        }
        let connected = connected_raw.contains(&mac);
        rows.push((mac, name, connected));
        if rows.len() >= 6 {
            break;
        }
    }
    rows
}

fn scan_net_interfaces() -> Vec<(String, String, String)> {
    let ip_raw = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let mut ipv4_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in ip_raw.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 {
            ipv4_map.insert(cols[1].to_string(), cols[3].to_string());
        }
    }
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "lo" {
            continue;
        }
        let state = std::fs::read_to_string(entry.path().join("operstate"))
            .unwrap_or_else(|_| "unknown".into())
            .trim()
            .to_uppercase();
        let ip = ipv4_map
            .get(&name)
            .cloned()
            .unwrap_or_else(|| "No IPv4".into());
        rows.push((name, state, ip));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.truncate(5);
    rows
}

fn load_user_avatar() -> Option<PremulImage> {
    let mut candidate = None;
    if let Ok(home) = std::env::var("HOME") {
        for name in [".face", ".face.icon"] {
            let p = PathBuf::from(&home).join(name);
            if p.exists() {
                candidate = Some(p);
                break;
            }
        }
    }
    if candidate.is_none() {
        candidate = resolve_asset_path("avatars", "1.jpg");
    }
    candidate.and_then(|p| load_image_file(&p, 96, 96, true))
}

fn probe_system_states() -> (bool, bool, f64) {
    futures_lite::future::block_on(async {
        let Ok(conn) = system_bus().await else {
            return (true, true, 100.0);
        };
        let wifi = match NetworkManagerProxy::new(&conn).await {
            Ok(p) => p.wireless_enabled().await.unwrap_or(true),
            Err(_) => true,
        };
        let bt = match BluezAdapterProxy::new(&conn).await {
            Ok(p) => p.powered().await.unwrap_or(true),
            Err(_) => true,
        };
        let pct = match UPowerDeviceProxy::new(&conn).await {
            Ok(p) => p.percentage().await.unwrap_or(100.0),
            Err(_) => 100.0,
        };
        (wifi, bt, pct)
    })
}

fn push_theme_bool(method: &str, flag: bool) {
    push_theme_val(method, flag);
}

fn push_theme_u8(method: &str, value: u8) {
    push_theme_val(method, value);
}

fn push_theme_u16(method: &str, value: u16) {
    push_theme_val(method, value);
}

fn push_theme_str(method: &str, value: &str) {
    push_theme_val(method, value.to_string());
}

fn push_theme_val<T>(method: &str, val: T)
where
    T: zbus::zvariant::Type + serde::Serialize + Send + 'static,
{
    let method = method.to_string();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async {
            let conn = zbus::Connection::session().await?;
            conn.call_method(
                Some(THEME_SERVICE),
                THEME_PATH,
                Some("org.rageos.Theme"),
                method.as_str(),
                &(val,),
            )
            .await?;
            Ok::<(), zbus::Error>(())
        });
    });
}

fn push_shell_display_mode(w: i32, h: i32) {
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async {
            let conn = zbus::Connection::session().await?;
            conn.call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some("org.rageos.Shell"),
                "SetDisplayMode",
                &(w, h),
            )
            .await?;
            Ok::<(), zbus::Error>(())
        });
    });
}

fn push_shell_wifi_password_modal(ssid: String, security: String) {
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async {
            let conn = zbus::Connection::session().await?;
            conn.call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some("org.rageos.Shell"),
                "ShowWifiPasswordModal",
                &(ssid, security),
            )
            .await?;
            Ok::<(), zbus::Error>(())
        });
    });
}

impl SettingsApp {
    fn navigate_to(&mut self, next_tab: usize) {
        if next_tab >= SECTIONS.len() {
            return;
        }
        if next_tab == self.tab && self.subpage.is_none() {
            return;
        }
        self.tab = next_tab;
        self.subpage = None;
        self.content_scroll = 0.0;
        self.res_open = false;
        self.wp_fill_open = false;
        self.dim_open = false;
        if self.history_pos + 1 < self.history.len() {
            self.history.truncate(self.history_pos + 1);
        }
        self.history.push((next_tab, None));
        self.history_pos = self.history.len() - 1;
    }

    fn trigger_remote_update_check(&mut self, manual: bool) {
        if self.updates_checking {
            return;
        }
        self.updates_checking = true;
        self.updates_remote_checked = true;
        self.update_status = "Checking for updates...".into();
        self.bg_pending += 1;
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(BgUpdate::Updates {
                items: check_system_updates(),
                from_manual_check: manual,
            });
        });
    }

    fn open_subpage(&mut self, sub: SubPage) {
        if self.subpage == Some(sub) {
            return;
        }
        self.subpage = Some(sub);
        self.content_scroll = 0.0;
        self.res_open = false;
        self.wp_fill_open = false;
        self.dim_open = false;
        if self.history_pos + 1 < self.history.len() {
            self.history.truncate(self.history_pos + 1);
        }
        self.history.push((self.tab, Some(sub)));
        self.history_pos = self.history.len() - 1;
        if sub == SubPage::SoftwareUpdate && !self.updates_remote_checked {
            self.trigger_remote_update_check(false);
        }
    }

    fn sync_sidebar_scroll(&mut self, height: f32) {
        self.last_height = height;
        let saved_scroll = self.sidebar_scroll;
        self.sidebar_scroll = 0.0;
        let (_, unscrolled_rows) = self.filtered_sidebar_rows();
        let unscrolled_bottom = unscrolled_rows
            .last()
            .map(|(_, ry)| *ry + 34.0)
            .unwrap_or(82.0);
        self.max_sidebar_scroll = (unscrolled_bottom + 14.0 - height).max(0.0);
        self.sidebar_scroll = saved_scroll.clamp(0.0, self.max_sidebar_scroll);
    }

    fn filtered_sidebar_rows(&self) -> (Vec<(&'static str, f32)>, Vec<(usize, f32)>) {
        let q = self.sidebar_search.trim().to_ascii_lowercase();
        let mut y = 82.0 - self.sidebar_scroll;
        let mut headers = Vec::new();
        let mut rows = Vec::new();
        for (idx, sec) in SECTIONS.iter().enumerate() {
            if !q.is_empty()
                && !sec.title.to_ascii_lowercase().contains(&q)
                && !sec.keywords.contains(&q)
            {
                continue;
            }
            if q.is_empty() {
                if let Some(hdr) = sec.group_header {
                    if !rows.is_empty() {
                        y += 10.0;
                    }
                    headers.push((hdr, y));
                    y += 22.0;
                }
            }
            rows.push((idx, y));
            y += 33.0;
        }
        (headers, rows)
    }

    fn active_nav_rows(&self, x: f32, y: f32, w: f32) -> Vec<(Rect, NavRowSpec)> {
        if self.subpage.is_some() {
            return Vec::new();
        }
        let card_y = y - self.content_scroll;
        let mut specs: Vec<(f32, NavRowSpec)> = Vec::new();
        match self.tab {
            4 => {
                // General subpages
                let upd_sub = if self.pending_updates.is_empty() {
                    "Up to date".into()
                } else {
                    format!("{} available", self.pending_updates.len())
                };
                let items = vec![
                    NavRowSpec {
                        sub: SubPage::About,
                        title: "About",
                        subtitle: self.os_info.pretty_name.clone(),
                        badge_hex: 0x24A7FD,
                        icon: IconKind::Info,
                    },
                    NavRowSpec {
                        sub: SubPage::SoftwareUpdate,
                        title: "Software Update",
                        subtitle: upd_sub,
                        badge_hex: 0x8E8E93,
                        icon: IconKind::Update,
                    },
                    NavRowSpec {
                        sub: SubPage::DateTime,
                        title: "Date & Time",
                        subtitle: if self.clock_24h { "24-Hour" } else { "12-Hour" }.into(),
                        badge_hex: 0x418CFF,
                        icon: IconKind::Clock,
                    },
                    NavRowSpec {
                        sub: SubPage::LanguageRegion,
                        title: "Language & Region",
                        subtitle: "English (US)".into(),
                        badge_hex: 0x20A7FF,
                        icon: IconKind::Network,
                    },
                    NavRowSpec {
                        sub: SubPage::DefaultApps,
                        title: "Default Apps",
                        subtitle: "RageOS Suite".into(),
                        badge_hex: 0x5E6AD2,
                        icon: IconKind::General,
                    },
                ];
                for (i, item) in items.into_iter().enumerate() {
                    specs.push((card_y + 4.0 + i as f32 * 44.0, item));
                }
            }
            5 => {
                // Appearance subpages card (below ThemePreview + Swatches + Toggles)
                let base_y = card_y + 392.0;
                let items = vec![
                    NavRowSpec {
                        sub: SubPage::Fonts,
                        title: "Fonts",
                        subtitle: "Inter / JetBrains Mono".into(),
                        badge_hex: 0xFE8433,
                        icon: IconKind::Fonts,
                    },
                    NavRowSpec {
                        sub: SubPage::IconTheme,
                        title: "Icon Theme",
                        subtitle: "RageOS".into(),
                        badge_hex: 0x2EC347,
                        icon: IconKind::Wallpaper,
                    },
                    NavRowSpec {
                        sub: SubPage::CursorStyle,
                        title: "Cursor Style",
                        subtitle: match self.cursor_size_idx {
                            1 => "32 px",
                            2 => "48 px",
                            _ => "24 px",
                        }
                        .into(),
                        badge_hex: 0x3385FF,
                        icon: IconKind::Input,
                    },
                ];
                for (i, item) in items.into_iter().enumerate() {
                    specs.push((base_y + 4.0 + i as f32 * 44.0, item));
                }
            }
            _ => {}
        }
        specs
            .into_iter()
            .map(|(ry, spec)| (Rect::new(x, ry, w, 44.0), spec))
            .collect()
    }

    fn reload_wallpaper_entries(&mut self) {
        self.wp_entries = build_wallpaper_entries(&self.theme.wallpaper_path);
        self.selected_wallpaper = self
            .wp_entries
            .iter()
            .position(|e| {
                e == &self.theme.wallpaper_path
                    || (self.theme.wallpaper_path == "default.jpg" && e == "wallpaper-1.jpg")
            })
            .unwrap_or(0);
        self.wp_thumbs_loaded = false;
        self.maybe_load_wallpaper_thumbs_async();
    }

    fn maybe_load_wallpaper_thumbs_async(&mut self) {
        if self.wp_thumbs_loaded {
            return;
        }
        let on_wallpaper_tab = SECTIONS
            .get(self.tab)
            .is_some_and(|s| s.title == "Wallpaper");
        if !on_wallpaper_tab {
            return;
        }
        self.wp_thumbs_loaded = true;
        self.bg_pending += 1;
        let tx = self.bg_tx.clone();
        let entries = self.wp_entries.clone();
        std::thread::spawn(move || {
            let thumbs = entries
                .iter()
                .map(|file| {
                    let path = resolve_asset_path("wallpapers", file)?;
                    load_image_file(&path, 160, 100, true)
                })
                .collect();
            let _ = tx.send(BgUpdate::WallpaperThumbs(entries, thumbs));
        });
    }

    fn drain_bg_updates(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.bg_rx.try_recv() {
            changed = true;
            self.bg_pending = self.bg_pending.saturating_sub(1);
            match msg {
                BgUpdate::SystemProbe(wifi_on, bt_on, upower_pct) => {
                    self.wifi_on = wifi_on;
                    self.bt_on = bt_on;
                    if self.battery_pct == 100.0 && upower_pct < 100.0 {
                        self.battery_pct = upower_pct;
                    }
                }
                BgUpdate::Volume(vol, muted) => {
                    self.volume = vol;
                    self.muted = muted;
                }
                BgUpdate::Avatar(img) => {
                    self.avatar_loaded = true;
                    if img.is_some() {
                        self.user_avatar = img;
                    }
                }
                BgUpdate::WallpaperThumbs(entries, thumbs) => {
                    if entries == self.wp_entries {
                        self.wp_thumbs = thumbs;
                    }
                }
                BgUpdate::Wifi(rows) => self.wifi_networks = rows,
                BgUpdate::Bluetooth(rows) => self.bt_devices = rows,
                BgUpdate::Net(rows) => self.net_interfaces = rows,
                BgUpdate::Audio(rows) => self.audio_sinks = rows,
                BgUpdate::Updates {
                    items: Ok(list),
                    from_manual_check: _,
                } => {
                    self.updates_checking = false;
                    self.update_status = if list.is_empty() {
                        "RageOS is up to date".into()
                    } else {
                        format!("{} package update(s) available", list.len())
                    };
                    self.pending_updates = list;
                }
                BgUpdate::Updates {
                    items: Err(e),
                    from_manual_check,
                } => {
                    self.updates_checking = false;
                    if from_manual_check || self.subpage == Some(SubPage::SoftwareUpdate) {
                        self.update_status = e;
                    }
                }
                BgUpdate::InstallResult {
                    res,
                    reboot_recommended,
                    remaining,
                } => {
                    self.update_installing = false;
                    match res {
                        Ok(msg) => {
                            if let Ok(rem) = remaining {
                                self.pending_updates = rem;
                            } else {
                                self.pending_updates.clear();
                            }
                            if reboot_recommended {
                                self.update_reboot_required = true;
                                self.update_status = "Updated — restart recommended".into();
                            } else {
                                self.update_status = msg;
                            }
                        }
                        Err(err) => {
                            self.update_status = err;
                        }
                    }
                }
            }
        }
        changed
    }

    fn wallpaper_header_layout(&self, x: f32, card_y: f32, w: f32) -> (Option<Rect>, Rect, Rect, f32) {
        let gap = 8.0;
        let has_remove = removable_custom_wallpaper_path(&self.theme.wallpaper_path).is_some();
        let base_fill = 116.0;
        let base_pick = 130.0;
        let base_rem = 72.0;
        let gaps = if has_remove { gap * 2.0 } else { gap };
        let controls_w = base_fill + base_pick + if has_remove { base_rem } else { 0.0 } + gaps;

        if w >= controls_w + 184.0 {
            let row_y = card_y + 14.0;
            let fill_x = x + w - 16.0 - base_fill;
            let pick_x = fill_x - gap - base_pick;
            let remove_rect = has_remove
                .then(|| Rect::new(pick_x - gap - base_rem, row_y, base_rem, 28.0));
            (
                remove_rect,
                Rect::new(pick_x, row_y, base_pick, 28.0),
                Rect::new(fill_x, row_y, base_fill, 28.0),
                card_y + 62.0,
            )
        } else {
            let row_y = card_y + 44.0;
            let avail = (w - 32.0).max(180.0);
            let sum_base = base_pick + base_fill + if has_remove { base_rem } else { 0.0 };
            let scale = ((avail - gaps) / sum_base).min(1.0);
            let pick_w = (base_pick * scale).round();
            let rem_w = (base_rem * scale).round();
            let fill_w = (base_fill * scale).round();
            let mut cx = x + 16.0;
            let pick_rect = Rect::new(cx, row_y, pick_w, 28.0);
            cx += pick_w + gap;
            let remove_rect = if has_remove {
                let r = Rect::new(cx, row_y, rem_w, 28.0);
                cx += rem_w + gap;
                Some(r)
            } else {
                None
            };
            let fill_rect = Rect::new(cx, row_y, fill_w, 28.0);
            (remove_rect, pick_rect, fill_rect, card_y + 88.0)
        }
    }

    fn wallpaper_thumb_rects(&self, x: f32, y: f32, w: f32) -> Vec<Rect> {
        let gap = 12.0;
        let cols = if w >= 520.0 { 4 } else { 3 };
        let thumb_w = ((w - gap * (cols - 1) as f32) / cols as f32).clamp(110.0, 164.0);
        let thumb_h = (thumb_w * 0.625).round();
        (0..self.wp_entries.len())
            .map(|i| {
                let r = i / cols;
                let c = i % cols;
                Rect::new(
                    x + c as f32 * (thumb_w + gap),
                    y + r as f32 * (thumb_h + gap),
                    thumb_w,
                    thumb_h,
                )
            })
            .collect()
    }

    fn build_subpage_widgets(&self, sub: SubPage, x: f32, y: f32, w: f32) -> Vec<Widget> {
        let mut out = Vec::new();
        let card_y = y - self.content_scroll;
        match sub {
            SubPage::About => {
                let mem_ratio = if self.mem_total_gb > 0.01 {
                    ((self.mem_total_gb - self.mem_avail_gb) / self.mem_total_gb).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 212.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 18.0, w - 32.0, 24.0),
                            text: format!("{} — RageOS Desktop", self.os_info.pretty_name),
                            size: 16.0,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 54.0, w - 32.0, 20.0),
                            text: format!("Kernel: Linux {}", self.os_info.kernel_release),
                            size: 13.0,
                            secondary: true,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 82.0, w - 32.0, 20.0),
                            text: format!("Processor: {}", self.os_info.cpu_model),
                            size: 13.0,
                            secondary: true,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 110.0, w - 32.0, 20.0),
                            text: format!(
                                "Memory: {:.1} GiB available / {:.1} GiB total",
                                self.mem_avail_gb, self.mem_total_gb
                            ),
                            size: 13.0,
                            secondary: true,
                        },
                        Widget::ProgressBar {
                            rect: Rect::new(x + 16.0, card_y + 138.0, w - 32.0, 8.0),
                            value: mem_ratio,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 166.0, w - 32.0, 20.0),
                            text: "Graphics / Toolkit: Pure-Rust Wayland (Smithay + RageUI)".into(),
                            size: 12.5,
                            secondary: true,
                        },
                    ],
                });
            }
            SubPage::SoftwareUpdate => {
                let accent = self.theme.palette().accent;
                let mut hdr_children = vec![
                    Widget::Label {
                        rect: Rect::new(x + 16.0, card_y + 16.0, w - 210.0, 22.0),
                        text: self.update_status.clone(),
                        size: 14.5,
                        secondary: false,
                    },
                    Widget::Label {
                        rect: Rect::new(x + 16.0, card_y + 42.0, w - 210.0, 18.0),
                        text: "Arch Linux package manager (checkupdates / pacman)".into(),
                        size: 12.0,
                        secondary: true,
                    },
                ];
                if self.update_installing {
                    hdr_children.push(Widget::Spinner {
                        rect: Rect::new(x + w - 42.0, card_y + 27.0, 24.0, 24.0),
                    });
                } else {
                    hdr_children.push(Widget::GlassButton {
                        rect: Rect::new(x + w - 116.0, card_y + 20.0, 100.0, 30.0),
                        id: "upd_check".into(),
                        label: "Check Now".into(),
                        tint: self.pending_updates.is_empty().then_some(accent),
                        icon: None,
                        destructive: false,
                        loading: self.updates_checking,
                    });
                    if !self.pending_updates.is_empty() {
                        hdr_children.push(Widget::GlassButton {
                            rect: Rect::new(x + w - 224.0, card_y + 20.0, 100.0, 30.0),
                            id: "upd_install".into(),
                            label: "Update All".into(),
                            tint: Some(accent),
                            icon: None,
                            destructive: false,
                            loading: false,
                        });
                    }
                }
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 78.0),
                    children: hdr_children,
                });

                let mut next_y = card_y + 94.0;
                if self.update_reboot_required {
                    out.push(Widget::Card {
                        rect: Rect::new(x, next_y, w, 62.0),
                        children: vec![
                            Widget::Label {
                                rect: Rect::new(x + 16.0, next_y + 12.0, w - 160.0, 20.0),
                                text: "Restart recommended to finish core system updates".into(),
                                size: 13.0,
                                secondary: false,
                            },
                            Widget::Label {
                                rect: Rect::new(x + 16.0, next_y + 34.0, w - 160.0, 18.0),
                                text: "Kernel, graphics stack, or compositor packages were updated".into(),
                                size: 11.5,
                                secondary: true,
                            },
                            Widget::GlassButton {
                                rect: Rect::new(x + w - 126.0, next_y + 16.0, 110.0, 30.0),
                                id: "upd_reboot".into(),
                                label: "Restart Now".into(),
                                tint: Some(accent),
                                icon: None,
                                destructive: false,
                                loading: false,
                            },
                        ],
                    });
                    next_y += 76.0;
                }

                if !self.pending_updates.is_empty() {
                    let c2_y = next_y;
                    let mut rows = vec![Widget::Label {
                        rect: Rect::new(x + 16.0, c2_y + 14.0, w - 32.0, 18.0),
                        text: format!("Available Updates ({})", self.pending_updates.len()),
                        size: 12.5,
                        secondary: true,
                    }];
                    for (i, pkg) in self.pending_updates.iter().take(10).enumerate() {
                        let ry = c2_y + 40.0 + i as f32 * 30.0;
                        rows.push(Widget::Label {
                            rect: Rect::new(x + 16.0, ry, 200.0, 20.0),
                            text: pkg.name.clone(),
                            size: 13.0,
                            secondary: false,
                        });
                        rows.push(Widget::Label {
                            rect: Rect::new(x + 220.0, ry, w - 236.0, 20.0),
                            text: format!("{}  →  {}", pkg.old_version, pkg.new_version),
                            size: 12.0,
                            secondary: true,
                        });
                    }
                    let h2 = 48.0 + (self.pending_updates.len().min(10) as f32 * 30.0);
                    out.push(Widget::Card {
                        rect: Rect::new(x, c2_y, w, h2),
                        children: rows,
                    });
                }
            }
            SubPage::DateTime => {
                let tz = std::fs::read_link("/etc/localtime")
                    .ok()
                    .and_then(|p| p.to_str().map(|s| s.split("zoneinfo/").last().unwrap_or(s).to_string()))
                    .unwrap_or_else(|| "Local".into());
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 150.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 240.0, 20.0),
                            text: "Set Date and Time Automatically (NTP)".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 14.0, 42.0, 24.0),
                            id: "ntp_sync".into(),
                            checked: self.ntp_sync,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 62.0, 220.0, 20.0),
                            text: "24-Hour Time".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 60.0, 42.0, 24.0),
                            id: "clock_24h".into(),
                            checked: self.clock_24h,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 108.0, w - 32.0, 20.0),
                            text: format!("Time Zone: {tz}"),
                            size: 13.0,
                            secondary: true,
                        },
                    ],
                });
            }
            SubPage::LanguageRegion => {
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 138.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, w - 32.0, 20.0),
                            text: "System Language: English (US) / Russian (RU)".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 54.0, 200.0, 20.0),
                            text: "Temperature Unit".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, card_y + 84.0, w - 32.0, 32.0),
                            id: "temp_unit".into(),
                            items: vec!["Celsius (°C)".into(), "Fahrenheit (°F)".into()],
                            selected: if self.temp_celsius { 0 } else { 1 },
                        },
                    ],
                });
            }
            SubPage::DefaultApps => {
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 176.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, w - 32.0, 20.0),
                            text: "File Manager:  RageOS Files (rage-files)".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 54.0, w - 32.0, 20.0),
                            text: "Terminal:  RageOS Terminal (rage-terminal)".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 92.0, w - 32.0, 20.0),
                            text: "Text Editor:  RageOS Editor (rage-editor)".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 130.0, w - 32.0, 20.0),
                            text: "Media Player:  RageOS Player (rage-player)".into(),
                            size: 13.5,
                            secondary: false,
                        },
                    ],
                });
            }
            SubPage::Fonts => {
                let pt = (11.0 + self.font_size_slider * 5.0).round() as u32;
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 144.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, w - 112.0, 20.0),
                            text: format!("Interface Font Size ({pt} pt)"),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Stepper {
                            rect: Rect::new(x + w - 84.0, card_y + 12.0, 68.0, 26.0),
                            id: "font_size_step".into(),
                            value: pt as i32,
                            min: 11,
                            max: 16,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 44.0, w - 32.0, 24.0),
                            id: "font_size".into(),
                            value: self.font_size_slider,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 84.0, w - 32.0, 18.0),
                            text: "UI Font: Inter / Noto Sans  •  Monospace: JetBrains Mono".into(),
                            size: 12.5,
                            secondary: true,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 110.0, w - 32.0, 18.0),
                            text: "Subpixel anti-aliasing enabled".into(),
                            size: 12.0,
                            secondary: true,
                        },
                    ],
                });
            }
            SubPage::IconTheme => {
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 96.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 18.0, w - 32.0, 20.0),
                            text: "Active Icon Theme: RageOS Vector Icons".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 52.0, w - 32.0, 18.0),
                            text: "Adaptive symbolic SVGs + squircle app icons".into(),
                            size: 12.5,
                            secondary: true,
                        },
                    ],
                });
            }
            SubPage::CursorStyle => {
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 108.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 200.0, 20.0),
                            text: "Cursor Size".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::RadioGroup {
                            rect: Rect::new(x + 16.0, card_y + 46.0, w - 32.0, 30.0),
                            id: "cursor_size".into(),
                            options: vec!["24 px".into(), "32 px".into(), "48 px".into()],
                            selected: self.cursor_size_idx,
                            horizontal: true,
                        },
                    ],
                });
            }
        }
        out
    }

    fn build_section_widgets(&self, x: f32, y: f32, w: f32) -> Vec<Widget> {
        if let Some(sub) = self.subpage {
            return self.build_subpage_widgets(sub, x, y, w);
        }
        let mut out = Vec::new();
        let card_y = y - self.content_scroll;
        match self.tab {
            0 => {
                // Wi-Fi
                let active_ssid = self
                    .wifi_networks
                    .iter()
                    .find(|(a, _, _, _)| *a)
                    .map(|(_, s, _, _)| s.as_str());
                let status_line = if !self.wifi_on {
                    "Wireless radio powered off".to_string()
                } else if let Some(ssid) = active_ssid {
                    format!("Connected to {ssid} (NetworkManager)")
                } else {
                    "Wi-Fi enabled • Not connected".to_string()
                };
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 98.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 15.0, 220.0, 20.0),
                            text: "Wi-Fi".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 13.0, 42.0, 24.0),
                            id: "wifi".into(),
                            checked: self.wifi_on,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 56.0, w - 120.0, 20.0),
                            text: status_line,
                            size: 12.5,
                            secondary: true,
                        },
                        Widget::GlassButton {
                            rect: Rect::new(x + w - 96.0, card_y + 52.0, 80.0, 28.0),
                            id: "wifi_scan".into(),
                            label: "Refresh".into(),
                            tint: None,
                            icon: None,
                            destructive: false,
                            loading: false,
                        },
                    ],
                });

                let c2_y = card_y + 114.0;
                let mut rows = vec![Widget::Label {
                    rect: Rect::new(x + 16.0, c2_y + 14.0, (w - 32.0).max(80.0), 20.0),
                    text: "Available Networks".into(),
                    size: 13.0,
                    secondary: true,
                }];
                if self.wifi_networks.is_empty() || !self.wifi_on {
                    rows.push(Widget::Label {
                        rect: Rect::new(x + 16.0, c2_y + 46.0, w - 32.0, 20.0),
                        text: if self.wifi_on {
                            "No Wi-Fi networks detected — click Refresh to scan".into()
                        } else {
                            "Turn on Wi-Fi to view available networks".into()
                        },
                        size: 12.5,
                        secondary: true,
                    });
                    out.push(Widget::Card {
                        rect: Rect::new(x, c2_y, w, 84.0),
                        children: rows,
                    });
                } else {
                    for (idx, (active, ssid, sig, sec)) in self.wifi_networks.iter().enumerate() {
                        let ry = c2_y + 44.0 + idx as f32 * 40.0;
                        rows.push(Widget::Label {
                            rect: Rect::new(x + 16.0, ry + 4.0, w - 180.0, 20.0),
                            text: format!("{ssid}  •  {sig}%  ({sec})"),
                            size: 13.0,
                            secondary: false,
                        });
                        rows.push(Widget::GlassButton {
                            rect: Rect::new(x + w - 106.0, ry, 90.0, 28.0),
                            id: format!("wifi_conn_{idx}"),
                            label: if *active { "Connected".into() } else { "Connect".into() },
                            tint: active.then_some(self.theme.palette().accent),
                            icon: None,
                            destructive: false,
                            loading: false,
                        });
                    }
                    let h2 = 52.0 + self.wifi_networks.len() as f32 * 40.0;
                    out.push(Widget::Card {
                        rect: Rect::new(x, c2_y, w, h2),
                        children: rows,
                    });
                }
            }
            1 => {
                // Bluetooth
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 108.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 15.0, 220.0, 20.0),
                            text: "Bluetooth".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 13.0, 42.0, 24.0),
                            id: "bluetooth".into(),
                            checked: self.bt_on,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 62.0, 240.0, 20.0),
                            text: "Discoverable to Nearby Devices".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 60.0, 42.0, 24.0),
                            id: "bt_disc".into(),
                            checked: self.bt_discoverable && self.bt_on,
                        },
                    ],
                });

                let c2_y = card_y + 124.0;
                let mut rows = vec![
                    Widget::Label {
                        rect: Rect::new(x + 16.0, c2_y + 16.0, 220.0, 20.0),
                        text: "My Devices".into(),
                        size: 13.0,
                        secondary: true,
                    },
                    Widget::GlassButton {
                        rect: Rect::new(x + w - 96.0, c2_y + 10.0, 80.0, 28.0),
                        id: "bt_scan".into(),
                        label: "Refresh".into(),
                        tint: None,
                        icon: None,
                        destructive: false,
                        loading: false,
                    },
                ];
                if self.bt_devices.is_empty() || !self.bt_on {
                    rows.push(Widget::Label {
                        rect: Rect::new(x + 16.0, c2_y + 52.0, w - 32.0, 20.0),
                        text: if self.bt_on {
                            "No paired Bluetooth devices found via BlueZ".into()
                        } else {
                            "Turn on Bluetooth to connect audio & input devices".into()
                        },
                        size: 12.5,
                        secondary: true,
                    });
                    out.push(Widget::Card {
                        rect: Rect::new(x, c2_y, w, 90.0),
                        children: rows,
                    });
                } else {
                    for (idx, (_mac, name, connected)) in self.bt_devices.iter().enumerate() {
                        let ry = c2_y + 50.0 + idx as f32 * 40.0;
                        rows.push(Widget::Label {
                            rect: Rect::new(x + 16.0, ry + 4.0, w - 140.0, 20.0),
                            text: name.clone(),
                            size: 13.0,
                            secondary: false,
                        });
                        rows.push(Widget::GlassButton {
                            rect: Rect::new(x + w - 110.0, ry, 94.0, 28.0),
                            id: format!("bt_dev_{idx}"),
                            label: if *connected { "Disconnect".into() } else { "Connect".into() },
                            tint: connected.then_some(self.theme.palette().accent),
                            icon: None,
                            destructive: false,
                            loading: false,
                        });
                    }
                    let h2 = 58.0 + self.bt_devices.len() as f32 * 40.0;
                    out.push(Widget::Card {
                        rect: Rect::new(x, c2_y, w, h2),
                        children: rows,
                    });
                }
            }
            2 => {
                // Network
                let mut iface_rows = vec![
                    Widget::Label {
                        rect: Rect::new(x + 16.0, card_y + 16.0, 200.0, 20.0),
                        text: "Network Interfaces".into(),
                        size: 13.5,
                        secondary: false,
                    },
                    Widget::GlassButton {
                        rect: Rect::new(x + w - 96.0, card_y + 10.0, 80.0, 28.0),
                        id: "net_refresh".into(),
                        label: "Refresh".into(),
                        tint: None,
                        icon: None,
                        destructive: false,
                        loading: false,
                    },
                ];
                if self.net_interfaces.is_empty() {
                    iface_rows.push(Widget::Label {
                        rect: Rect::new(x + 16.0, card_y + 50.0, w - 32.0, 20.0),
                        text: "No active network interfaces detected".into(),
                        size: 12.5,
                        secondary: true,
                    });
                } else {
                    for (idx, (name, state, ip)) in self.net_interfaces.iter().enumerate() {
                        let ry = card_y + 48.0 + idx as f32 * 30.0;
                        iface_rows.push(Widget::Label {
                            rect: Rect::new(x + 16.0, ry, 180.0, 20.0),
                            text: format!("{name}  ({state})"),
                            size: 13.0,
                            secondary: false,
                        });
                        iface_rows.push(Widget::Label {
                            rect: Rect::new(x + w - 180.0, ry, 164.0, 20.0),
                            text: ip.clone(),
                            size: 12.5,
                            secondary: true,
                        });
                    }
                }
                let h1 = 54.0 + (self.net_interfaces.len().max(1) as f32 * 30.0);
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, h1),
                    children: iface_rows,
                });

                let c2_y = card_y + h1 + 16.0;
                out.push(Widget::Card {
                    rect: Rect::new(x, c2_y, w, 128.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 16.0, 200.0, 20.0),
                            text: "System Proxy Mode".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, c2_y + 44.0, w - 32.0, 32.0),
                            id: "proxy_mode".into(),
                            items: vec!["Off".into(), "Manual".into(), "Automatic".into()],
                            selected: self.proxy_mode,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 92.0, w - 32.0, 18.0),
                            text: "Managed by NetworkManager & systemd-resolved".into(),
                            size: 12.0,
                            secondary: true,
                        },
                    ],
                });
            }
            3 => {
                // Battery
                let pct_ratio = (self.battery_pct as f32 / 100.0).clamp(0.0, 1.0);
                let state_lbl = if self.battery_charging {
                    "Charging"
                } else if self.battery_pct >= 99.0 {
                    "Fully Charged"
                } else {
                    "On Battery"
                };
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 158.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, w - 32.0, 20.0),
                            text: format!("Battery Charge — {:.0}% ({state_lbl})", self.battery_pct),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::ProgressBar {
                            rect: Rect::new(x + 16.0, card_y + 46.0, w - 32.0, 10.0),
                            value: pct_ratio,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 78.0, 220.0, 20.0),
                            text: "Power Performance Profile".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, card_y + 106.0, w - 32.0, 32.0),
                            id: "power_mode".into(),
                            items: vec![
                                "Power Saver".into(),
                                "Balanced".into(),
                                "Performance".into(),
                            ],
                            selected: self.power_mode,
                        },
                    ],
                });
            }
            4 => {
                // General — 5 subpage navigation rows rendered cleanly inside Card via paint_overlay
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 228.0),
                    children: vec![],
                });
            }
            5 => {
                // Appearance (1:1 reference parity: Light/Dark/Auto + 7 Accents + Transparency/Buttons + Subpages)
                let preview_w = ((w - 56.0) / 3.0).max(110.0);
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 134.0),
                    children: vec![
                        Widget::ThemePreview {
                            rect: Rect::new(x + 16.0, card_y + 14.0, preview_w, 106.0),
                            id: "theme_light".into(),
                            label: "Light".into(),
                            dark: false,
                            selected: !self.auto_theme && matches!(self.theme.mode, ThemeMode::Light),
                        },
                        Widget::ThemePreview {
                            rect: Rect::new(x + 28.0 + preview_w, card_y + 14.0, preview_w, 106.0),
                            id: "theme_dark".into(),
                            label: "Dark".into(),
                            dark: true,
                            selected: !self.auto_theme && matches!(self.theme.mode, ThemeMode::Dark),
                        },
                        Widget::ThemePreview {
                            rect: Rect::new(x + 40.0 + preview_w * 2.0, card_y + 14.0, preview_w, 106.0),
                            id: "theme_auto".into(),
                            label: "Auto".into(),
                            dark: false,
                            selected: self.auto_theme,
                        },
                    ],
                });

                let c_acc_y = card_y + 150.0;
                let mut sw_children = vec![Widget::Label {
                    rect: Rect::new(x + 16.0, c_acc_y + 12.0, 140.0, 18.0),
                    text: "Accent Color".into(),
                    size: 12.5,
                    secondary: true,
                }];
                for (idx, preset) in AccentPreset::ALL.iter().enumerate() {
                    sw_children.push(Widget::Swatch {
                        rect: Rect::new(x + 16.0 + idx as f32 * 38.0, c_acc_y + 38.0, 28.0, 28.0),
                        id: format!("accent_{idx}"),
                        color: preset.color(),
                        selected: self.theme.accent == *preset,
                    });
                }
                out.push(Widget::Card {
                    rect: Rect::new(x, c_acc_y, w, 82.0),
                    children: sw_children,
                });

                let c2_y = card_y + 248.0;
                out.push(Widget::Card {
                    rect: Rect::new(x, c2_y, w, 128.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 13.0, 230.0, 20.0),
                            text: "Reduce Transparency".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, c2_y + 11.0, 42.0, 24.0),
                            id: "reduce_trans".into(),
                            checked: self.reduce_transparency,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 53.0, 230.0, 20.0),
                            text: "Colored Window Buttons".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, c2_y + 51.0, 42.0, 24.0),
                            id: "colored_controls".into(),
                            checked: self.theme.geometry.colored_window_controls,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 93.0, 230.0, 20.0),
                            text: "Window Buttons on Left".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, c2_y + 91.0, 42.0, 24.0),
                            id: "buttons_left".into(),
                            checked: matches!(self.theme.shell.buttons_side, WindowButtonsSide::Left),
                        },
                    ],
                });

                // Subpages card (Fonts, Icon Theme, Cursor Style) drawn in paint_overlay
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y + 392.0, w, 140.0),
                    children: vec![],
                });
            }
            6 => {
                // Wallpaper (live image thumbnails rendered cleanly in paint_overlay!)
                let (remove_rect, pick_rect, fill_rect, grid_y) =
                    self.wallpaper_header_layout(x, card_y, w);
                let thumbs = self.wallpaper_thumb_rects(x + 16.0, grid_y, w - 32.0);
                let grid_bottom = thumbs.last().map(|r| r.y + r.h).unwrap_or(grid_y + 240.0);
                let mut children = vec![
                    Widget::Label {
                        rect: Rect::new(x + 16.0, card_y + 18.0, 170.0, 20.0),
                        text: "Desktop Wallpaper".into(),
                        size: 13.5,
                        secondary: false,
                    },
                    Widget::GlassButton {
                        rect: pick_rect,
                        id: "wp_pick".into(),
                        label: "Choose Image...".into(),
                        tint: Some(self.theme.palette().accent),
                        icon: Some(IconKind::Wallpaper),
                        destructive: false,
                        loading: false,
                    },
                    Widget::ComboBox {
                        rect: fill_rect,
                        id: "wp_fill".into(),
                        options: vec!["Fill".into(), "Fit".into(), "Stretch".into(), "Center".into()],
                        selected: self.wp_fill_idx,
                        expanded: self.wp_fill_open,
                    },
                ];
                if let Some(rem_rect) = remove_rect {
                    children.insert(
                        1,
                        Widget::GlassButton {
                            rect: rem_rect,
                            id: "wp_remove".into(),
                            label: "Remove".into(),
                            tint: None,
                            icon: None,
                            destructive: true,
                            loading: false,
                        },
                    );
                }
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, (grid_bottom - card_y) + 20.0),
                    children,
                });
            }
            7 => {
                // Dock & Desktop
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 248.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 200.0, 20.0),
                            text: "Dock Appearance Style".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, card_y + 42.0, w - 32.0, 32.0),
                            id: "dock_style_seg".into(),
                            items: vec!["Floating Capsule".into(), "Full Panel".into()],
                            selected: if matches!(self.theme.shell.dock_style, DockStyle::Floating) {
                                0
                            } else {
                                1
                            },
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 92.0, 200.0, 20.0),
                            text: "Automatically Hide Dock".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 90.0, 42.0, 24.0),
                            id: "dock_autohide".into(),
                            checked: self.dock_auto_hide,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 134.0, 200.0, 20.0),
                            text: format!("Icon Size ({} px)", self.dock_icon_size.round() as i32),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 162.0, w - 32.0, 24.0),
                            id: "dock_size".into(),
                            value: ((self.dock_icon_size - 36.0) / 36.0).clamp(0.0, 1.0),
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 196.0, 200.0, 20.0),
                            text: "Hover Magnification".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 194.0, 42.0, 24.0),
                            id: "dock_magnify".into(),
                            checked: self.dock_magnify,
                        },
                    ],
                });
            }
            8 => {
                // Menu Bar
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 218.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 220.0, 20.0),
                            text: "Show Battery Icon".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 14.0, 42.0, 24.0),
                            id: "mb_batt".into(),
                            checked: self.show_batt_bar,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 56.0, 220.0, 20.0),
                            text: "Show Battery Percentage".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 54.0, 42.0, 24.0),
                            id: "mb_batt_pct".into(),
                            checked: self.show_batt_pct,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 96.0, 220.0, 20.0),
                            text: "Show Wi-Fi Icon".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 94.0, 42.0, 24.0),
                            id: "mb_wifi".into(),
                            checked: self.show_wifi_bar,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 136.0, 220.0, 20.0),
                            text: "Show Search Button".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 134.0, 42.0, 24.0),
                            id: "mb_search".into(),
                            checked: self.show_search_bar,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 176.0, 220.0, 20.0),
                            text: "24-Hour Clock Format".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 174.0, 42.0, 24.0),
                            id: "clock_24h".into(),
                            checked: self.clock_24h,
                        },
                    ],
                });
            }
            9 => {
                // Notifications
                let accent = self.theme.palette().accent;
                let dur_idx = match self.notif_duration_secs {
                    0..=3 => 0,
                    4..=6 => 1,
                    7..=9 => 2,
                    _ => 3,
                };
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 268.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 220.0, 20.0),
                            text: "Do Not Disturb".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 14.0, 42.0, 24.0),
                            id: "dnd_toggle".into(),
                            checked: self.dnd_enabled,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 54.0, 220.0, 20.0),
                            text: "Show Desktop Banners".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 52.0, 42.0, 24.0),
                            id: "notif_banners".into(),
                            checked: self.notif_banners,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 92.0, 220.0, 20.0),
                            text: "Notification Sound".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 90.0, 42.0, 24.0),
                            id: "notif_sound".into(),
                            checked: self.notif_sound,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 132.0, 240.0, 20.0),
                            text: "Lock Screen Previews".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, card_y + 156.0, w - 32.0, 30.0),
                            id: "notif_lock_mode".into(),
                            items: vec!["Off".into(), "Private".into(), "Full".into()],
                            selected: (self.notif_lockscreen_mode as usize).min(2),
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 198.0, 240.0, 20.0),
                            text: "Banner Duration".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, card_y + 222.0, w - 32.0, 30.0),
                            id: "notif_duration".into(),
                            items: vec!["3s".into(), "5s".into(), "8s".into(), "12s".into()],
                            selected: dur_idx,
                        },
                    ],
                });
                out.push(Widget::GlassButton {
                    rect: Rect::new(x, card_y + 278.0, 184.0, 30.0),
                    id: "notif_test".into(),
                    label: "Send Test Notification".into(),
                    tint: Some(accent),
                    icon: Some(IconKind::Notifications),
                    destructive: false,
                    loading: false,
                });
                out.push(Widget::Label {
                    rect: Rect::new(x + 4.0, card_y + 324.0, w, 20.0),
                    text: "Application Notifications".into(),
                    size: 12.5,
                    secondary: true,
                });
                let app_card_y = card_y + 348.0;
                let app_card_h = (self.notif_app_rows.len() as f32 * 38.0 + 16.0).max(54.0);
                let mut app_children = Vec::with_capacity(self.notif_app_rows.len() * 3);
                for (i, (id, name)) in self.notif_app_rows.iter().enumerate() {
                    let ry = app_card_y + 12.0 + i as f32 * 38.0;
                    let enabled = !is_notif_app_muted(&self.notif_muted_apps, id, name);
                    let sound_on = !is_notif_app_muted(&self.notif_silent_apps, id, name);
                    app_children.push(Widget::Label {
                        rect: Rect::new(x + 16.0, ry + 4.0, (w - 130.0).max(80.0), 20.0),
                        text: name.clone(),
                        size: 13.5,
                        secondary: false,
                    });
                    app_children.push(Widget::GlassButton {
                        rect: Rect::new(x + w - 98.0, ry + 2.0, 32.0, 24.0),
                        id: format!("notif_app_sound_{i}"),
                        label: String::new(),
                        tint: None,
                        icon: Some(if sound_on {
                            IconKind::Volume
                        } else {
                            IconKind::VolumeMuted
                        }),
                        destructive: false,
                        loading: false,
                    });
                    app_children.push(Widget::Toggle {
                        rect: Rect::new(x + w - 58.0, ry + 2.0, 42.0, 24.0),
                        id: format!("notif_app_{i}"),
                        checked: enabled,
                    });
                }
                out.push(Widget::Card {
                    rect: Rect::new(x, app_card_y, w, app_card_h),
                    children: app_children,
                });
            }
            10 => {
                // Display
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 244.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 220.0, 20.0),
                            text: format!("Display Brightness ({}%)", (self.brightness * 100.0).round() as u32),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 42.0, w - 32.0, 24.0),
                            id: "brightness".into(),
                            value: self.brightness,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 82.0, 200.0, 20.0),
                            text: "Display Scale".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, card_y + 108.0, w - 32.0, 32.0),
                            id: "disp_scale".into(),
                            items: vec!["100%".into(), "125%".into(), "150%".into()],
                            selected: self.scale_idx,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 158.0, 160.0, 20.0),
                            text: "Night Color".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 156.0, 42.0, 24.0),
                            id: "night_color".into(),
                            checked: self.night_color,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 202.0, 160.0, 20.0),
                            text: "Resolution".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::ComboBox {
                            rect: Rect::new(x + w - 186.0, card_y + 196.0, 170.0, 30.0),
                            id: "disp_res".into(),
                            options: vec![
                                "1920 × 1080".into(),
                                "2560 × 1440".into(),
                                "1280 × 800".into(),
                            ],
                            selected: self.res_idx,
                            expanded: self.res_open,
                        },
                    ],
                });
            }
            11 => {
                // Sound
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 240.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 220.0, 20.0),
                            text: format!("Output Volume ({}%)", (self.volume * 100.0).round() as u32),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 42.0, w - 32.0, 24.0),
                            id: "volume".into(),
                            value: self.volume,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 76.0, 160.0, 20.0),
                            text: "Mute Output".into(),
                            size: 13.0,
                            secondary: true,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 74.0, 42.0, 24.0),
                            id: "mute".into(),
                            checked: self.muted,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 114.0, 220.0, 20.0),
                            text: format!("Microphone Input ({}%)", (self.mic_level * 100.0).round() as u32),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 140.0, w - 120.0, 24.0),
                            id: "mic_vol".into(),
                            value: self.mic_level,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 138.0, 42.0, 24.0),
                            id: "mic_mute".into(),
                            checked: self.mic_muted,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 178.0, 160.0, 20.0),
                            text: "Alert Sound".into(),
                            size: 13.0,
                            secondary: true,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + w - 236.0, card_y + 174.0, 220.0, 28.0),
                            id: "alert_snd".into(),
                            items: vec!["Subtle".into(), "Glass".into(), "Chime".into()],
                            selected: self.alert_idx,
                        },
                    ],
                });
                if !self.audio_sinks.is_empty() {
                    let c2_y = card_y + 256.0;
                    let labels: Vec<String> = self
                        .audio_sinks
                        .iter()
                        .map(|(_, f)| f.chars().take(22).collect())
                        .collect();
                    out.push(Widget::Card {
                        rect: Rect::new(x, c2_y, w, 98.0),
                        children: vec![
                            Widget::Label {
                                rect: Rect::new(x + 16.0, c2_y + 14.0, 200.0, 20.0),
                                text: "Output Audio Device".into(),
                                size: 13.5,
                                secondary: false,
                            },
                            Widget::SegmentedControl {
                                rect: Rect::new(x + 16.0, c2_y + 44.0, w - 32.0, 32.0),
                                id: "audio_sink".into(),
                                items: labels,
                                selected: self.audio_sink_idx.min(self.audio_sinks.len() - 1),
                            },
                        ],
                    });
                }
            }
            12 => {
                // Power
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 114.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 18.0, 210.0, 20.0),
                            text: "Suspend When Lid Closes".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 16.0, 42.0, 24.0),
                            id: "lid_sleep".into(),
                            checked: self.lid_sleep,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 66.0, 200.0, 20.0),
                            text: "Turn Display Off After".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::ComboBox {
                            rect: Rect::new(x + w - 166.0, card_y + 62.0, 150.0, 30.0),
                            id: "dim_timeout".into(),
                            options: vec![
                                "2 Minutes".into(),
                                "5 Minutes".into(),
                                "15 Minutes".into(),
                                "Never".into(),
                            ],
                            selected: self.dim_idx,
                            expanded: self.dim_open,
                        },
                    ],
                });
            }
            13 => {
                // Input (Touchpad/Mouse + Keyboard Layouts)
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 228.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 16.0, 200.0, 20.0),
                            text: "Natural Scrolling".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 14.0, 42.0, 24.0),
                            id: "nat_scroll".into(),
                            checked: self.natural_scroll,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 58.0, 200.0, 20.0),
                            text: "Tap to Click".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 56.0, 42.0, 24.0),
                            id: "tap_click".into(),
                            checked: self.tap_to_click,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 100.0, 200.0, 20.0),
                            text: "Pointer Acceleration".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 128.0, w - 32.0, 24.0),
                            id: "ptr_speed".into(),
                            value: self.pointer_speed,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 164.0, 200.0, 20.0),
                            text: "Key Repeat Speed".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Slider {
                            rect: Rect::new(x + 16.0, card_y + 190.0, w - 32.0, 24.0),
                            id: "key_repeat".into(),
                            value: self.key_repeat,
                        },
                    ],
                });

                let c2_y = card_y + 244.0;
                out.push(Widget::Card {
                    rect: Rect::new(x, c2_y, w, 114.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 14.0, 240.0, 20.0),
                            text: "Keyboard Input Sources".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::SegmentedControl {
                            rect: Rect::new(x + 16.0, c2_y + 42.0, w - 32.0, 30.0),
                            id: "kbd_layout".into(),
                            items: vec!["English (US)".into(), "Russian (RU)".into()],
                            selected: self.kbd_layout_idx,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, c2_y + 82.0, w - 32.0, 18.0),
                            text: "Switch shortcut: Alt+Shift or Super+Shift+Space".into(),
                            size: 12.0,
                            secondary: true,
                        },
                    ],
                });
            }
            _ => {
                // Users (Circular Avatar rendered via paint_overlay at left of Card)
                out.push(Widget::Card {
                    rect: Rect::new(x, card_y, w, 138.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(x + 88.0, card_y + 22.0, w - 120.0, 22.0),
                            text: self.username.clone(),
                            size: 15.5,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 88.0, card_y + 46.0, w - 120.0, 18.0),
                            text: format!(
                                "Administrator • /home/{}",
                                self.username
                            ),
                            size: 12.5,
                            secondary: true,
                        },
                        Widget::Label {
                            rect: Rect::new(x + 16.0, card_y + 96.0, 200.0, 20.0),
                            text: "Automatic Login".into(),
                            size: 13.5,
                            secondary: false,
                        },
                        Widget::Toggle {
                            rect: Rect::new(x + w - 58.0, card_y + 94.0, 42.0, 24.0),
                            id: "auto_login".into(),
                            checked: self.auto_login,
                        },
                    ],
                });

                let c2_y = card_y + 154.0;
                let mut urows = vec![Widget::Label {
                    rect: Rect::new(x + 16.0, c2_y + 14.0, 220.0, 20.0),
                    text: format!("Local Accounts ({})", self.local_users.len().max(1)),
                    size: 13.0,
                    secondary: true,
                }];
                for (idx, u) in self.local_users.iter().take(5).enumerate() {
                    let ry = c2_y + 42.0 + idx as f32 * 28.0;
                    urows.push(Widget::Label {
                        rect: Rect::new(x + 16.0, ry, w - 32.0, 20.0),
                        text: if *u == self.username {
                            format!("{u}  (Current session)")
                        } else {
                            u.clone()
                        },
                        size: 13.0,
                        secondary: false,
                    });
                }
                let h2 = 48.0 + (self.local_users.len().clamp(1, 5) as f32 * 28.0);
                out.push(Widget::Card {
                    rect: Rect::new(x, c2_y, w, h2),
                    children: urows,
                });
            }
        }
        out
    }
}

impl RageApp for SettingsApp {
    fn title(&self) -> &str {
        if let Some(sub) = self.subpage {
            return sub.title();
        }
        SECTIONS.get(self.tab).map(|s| s.title).unwrap_or("Settings")
    }

    fn app_id(&self) -> &str {
        "org.rageos.Settings"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(220.0)
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn custom_animating(&self) -> bool {
        self.updates_checking || self.update_installing
    }

    fn has_pending_background(&self) -> bool {
        self.bg_pending > 0 || self.wp_picker_rx.is_some()
    }

    fn poll_background(&mut self) -> bool {
        let mut changed = self.drain_bg_updates();
        if let Some(rx) = self.wp_picker_rx.take() {
            match rx.try_recv() {
                Ok(Some(chosen)) => {
                    if chosen.is_file() && is_supported_wallpaper_path(&chosen) {
                        let stored = import_custom_wallpaper(&chosen).unwrap_or(chosen);
                        let wp_str = stored.to_string_lossy().into_owned();
                        self.theme.wallpaper_path = wp_str.clone();
                        push_theme_str("SetWallpaper", &wp_str);
                        self.reload_wallpaper_entries();
                        changed = true;
                    }
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {}
                Err(mpsc::TryRecvError::Empty) => {
                    self.wp_picker_rx = Some(rx);
                }
            }
        }
        changed
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        self.drain_bg_updates();

        let sidebar_w = 220.0;
        self.sync_sidebar_scroll(ctx.height);
        let top = ctx.titlebar_height + 12.0;
        let content_x = sidebar_w + 24.0;
        let content_w = (ctx.width - content_x - 24.0).max(240.0);

        let mut section_widgets = self.build_section_widgets(content_x, top, content_w);
        let nav_bottom = self
            .active_nav_rows(content_x, top, content_w)
            .iter()
            .map(|(r, _)| r.y + r.h)
            .fold(top, f32::max);
        let widget_bottom = section_widgets
            .iter()
            .map(|w| w.rect_bounds().y + w.rect_bounds().h)
            .fold(nav_bottom, f32::max);
        let unscrolled_bottom = widget_bottom + self.content_scroll;
        self.max_content_scroll = (unscrolled_bottom + 20.0 - ctx.height).max(0.0);
        if self.content_scroll > self.max_content_scroll {
            self.content_scroll = self.max_content_scroll;
            section_widgets = self.build_section_widgets(content_x, top, content_w);
        }

        let mut widgets = vec![
            Widget::NavigationButtons {
                rect: Rect::new(sidebar_w + 12.0, 6.0, 56.0, 28.0),
                id: "nav_hist".into(),
                can_back: self.history_pos > 0,
                can_forward: self.history_pos + 1 < self.history.len(),
            },
            Widget::TextInput {
                rect: Rect::new(12.0, ctx.titlebar_height + 4.0, sidebar_w - 24.0, 32.0),
                id: "sidebar_search".into(),
                text: self.sidebar_search.clone(),
                placeholder: "Search".into(),
            },
            Widget::ScrollArea {
                rect: Rect::new(
                    sidebar_w,
                    ctx.titlebar_height,
                    (ctx.width - sidebar_w).max(120.0),
                    (ctx.height - ctx.titlebar_height).max(80.0),
                ),
                children: section_widgets,
            },
        ];
        let _ = &mut widgets;
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        self.maybe_load_wallpaper_thumbs_async();
        let palette = self.theme.palette();
        let is_dark = matches!(self.theme.mode, ThemeMode::Dark);
        let sidebar_w = 220.0;
        self.pointer_in_sidebar = ui.pointer_x < sidebar_w;
        self.sync_sidebar_scroll(height);
        let (headers, rows) = self.filtered_sidebar_rows();
        let white = Color::from_rgb_hex(0xFFFFFF);
        let sel_bg = if is_dark {
            Color::from_rgba8(255, 255, 255, 32)
        } else {
            Color::from_rgba8(0, 0, 0, 20)
        };

        let sb_clip = canvas.push_clip(0.0, 78.0, sidebar_w, (height - 84.0).max(0.0));
        // Draw sidebar group headers ("Network", "Desktop", "Devices")
        for (hdr, hy) in headers {
            if hy + 16.0 < 78.0 || hy > height - 6.0 {
                continue;
            }
            canvas.draw_text(fonts, hdr, 16.0, hy + 13.0, 11.5, palette.text_secondary);
        }

        // Draw Settings grouped sidebar items with 24x24 colored icon tiles
        for (idx, ry) in rows {
            if ry + 34.0 < 78.0 || ry > height - 6.0 {
                continue;
            }
            let sec = &SECTIONS[idx];
            let item_r = Rect::new(10.0, ry, sidebar_w - 20.0, 34.0);
            let is_sel = idx == self.tab;
            let is_hov = item_r.contains(ui.pointer_x, ui.pointer_y)
                && ui.pointer_y >= 78.0
                && ui.pointer_y <= height - 6.0;
            if is_sel {
                canvas.fill_continuous_rect(item_r.x, item_r.y, item_r.w, item_r.h, 8.0, sel_bg);
            } else if is_hov {
                canvas.fill_continuous_rect(
                    item_r.x,
                    item_r.y,
                    item_r.w,
                    item_r.h,
                    8.0,
                    palette.separator,
                );
            }

            let badge = Color::from_rgb_hex(sec.badge_hex);
            let bx = item_r.x + 6.0;
            let by = item_r.y + 5.0;
            canvas.fill_continuous_rect(bx, by, 24.0, 24.0, 6.0, badge);
            draw_glyph_icon(canvas, bx + 12.0, by + 12.0, 14.0, sec.icon, white);

            if is_sel {
                canvas.draw_text_bold(
                    fonts,
                    sec.title,
                    item_r.x + 38.0,
                    item_r.y + 21.5,
                    13.0,
                    palette.text_primary,
                );
            } else {
                canvas.draw_text(
                    fonts,
                    sec.title,
                    item_r.x + 38.0,
                    item_r.y + 21.5,
                    13.0,
                    palette.text_primary,
                );
            }
        }
        let sb_bg = if is_dark {
            Color::from_rgb_hex(0x18181A)
        } else {
            Color::from_rgb_hex(0xEDEEF3)
        };
        if self.sidebar_scroll > 1.0 {
            canvas.fill_rounded_gradient(0.0, 78.0, sidebar_w, 18.0, 0.0, sb_bg, sb_bg.with_alpha(0.0));
        }
        if self.max_sidebar_scroll > 0.5 && self.sidebar_scroll < self.max_sidebar_scroll - 0.5 {
            canvas.fill_rounded_gradient(
                0.0,
                (height - 24.0).max(78.0),
                sidebar_w,
                18.0,
                0.0,
                sb_bg.with_alpha(0.0),
                sb_bg,
            );
        }
        canvas.restore_clip(sb_clip);

        let min_y = self.theme.geometry.titlebar_height + 4.0;
        let top = self.theme.geometry.titlebar_height + 12.0;
        let content_x = sidebar_w + 24.0;
        let content_w = (width - content_x - 24.0).max(240.0);
        let card_y = top - self.content_scroll;
        let content_clip = canvas.push_clip(
            sidebar_w,
            self.theme.geometry.titlebar_height,
            (width - sidebar_w).max(0.0),
            (height - self.theme.geometry.titlebar_height).max(0.0),
        );

        // Clickable subpage navigation rows (General & Appearance) with 24x24 badges and '>' chevrons
        let nav_rows = self.active_nav_rows(content_x, top, content_w);
        let nav_len = nav_rows.len();
        for (i, (r, spec)) in nav_rows.into_iter().enumerate() {
            if r.y + r.h < min_y || r.y > height - 4.0 {
                continue;
            }
            if r.contains(ui.pointer_x, ui.pointer_y) && ui.pointer_y >= min_y {
                canvas.fill_continuous_rect(
                    r.x + 4.0,
                    r.y + 2.0,
                    r.w - 8.0,
                    r.h - 4.0,
                    8.0,
                    palette.separator,
                );
            }
            let bx = r.x + 14.0;
            let by = r.y + 10.0;
            canvas.fill_continuous_rect(bx, by, 24.0, 24.0, 6.0, Color::from_rgb_hex(spec.badge_hex));
            draw_glyph_icon(canvas, bx + 12.0, by + 12.0, 14.0, spec.icon, white);
            canvas.draw_text(fonts, spec.title, r.x + 48.0, r.y + 26.5, 13.5, palette.text_primary);
            if !spec.subtitle.is_empty() {
                let sw = fonts.measure_width(&spec.subtitle, 12.5);
                canvas.draw_text(
                    fonts,
                    &spec.subtitle,
                    r.x + r.w - 34.0 - sw,
                    r.y + 26.5,
                    12.5,
                    palette.text_secondary,
                );
            }
            draw_glyph_icon(
                canvas,
                r.x + r.w - 20.0,
                r.y + r.h * 0.5,
                12.0,
                IconKind::ChevronRight,
                palette.text_secondary,
            );
            if i + 1 < nav_len {
                canvas.fill_rounded_rect(r.x + 48.0, r.y + r.h - 0.5, r.w - 64.0, 1.0, 0.0, palette.separator);
            }
        }

        // Live Wallpaper JPEG thumbnails inside Wallpaper tab
        if self.tab == 6 && self.subpage.is_none() {
            let (_, _, _, grid_y) = self.wallpaper_header_layout(content_x, card_y, content_w);
            let rects = self.wallpaper_thumb_rects(content_x + 16.0, grid_y, content_w - 32.0);
            for (i, r) in rects.iter().enumerate() {
                if r.y + r.h < min_y {
                    continue;
                }
                if let Some(Some(img)) = self.wp_thumbs.get(i) {
                    canvas.fill_image_rounded(r.x, r.y, r.w, r.h, 10.0, img, 1.0);
                } else {
                    canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 10.0, palette.alt_surface_bg);
                }
                let is_match = |entry: &str| {
                    entry == self.theme.wallpaper_path
                        || (self.theme.wallpaper_path == "default.jpg" && entry == "wallpaper-1.jpg")
                };
                let has_theme_match = self.wp_entries.iter().any(|e| is_match(e));
                let selected = self
                    .wp_entries
                    .get(i)
                    .is_some_and(|f| is_match(f) || (!has_theme_match && self.selected_wallpaper == i));
                let hov = r.contains(ui.pointer_x, ui.pointer_y) && ui.pointer_y >= min_y;
                if selected {
                    canvas.stroke_continuous_rect(
                        r.x - 1.5,
                        r.y - 1.5,
                        r.w + 3.0,
                        r.h + 3.0,
                        11.5,
                        2.5,
                        palette.accent,
                    );
                } else if hov {
                    canvas.stroke_continuous_rect(
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        10.0,
                        1.2,
                        white.with_alpha(0.6),
                    );
                }
            }
        }

        // Real circular user avatar in Users tab
        if self.tab == 14 && self.subpage.is_none() {
            let ax = content_x + 48.0;
            let ay = card_y + 44.0;
            if ay + 28.0 >= min_y {
                if let Some(av) = &self.user_avatar {
                    canvas.fill_image_circle(ax, ay, 28.0, av);
                } else {
                    canvas.fill_circle(ax, ay, 28.0, palette.accent);
                }
                canvas.stroke_circle(ax, ay, 28.0, 1.2, palette.shell_border);
            }
        }
        let tb_h = self.theme.geometry.titlebar_height;
        let pane_w = (width - sidebar_w - 1.0).max(0.0);
        if self.content_scroll > 1.0 {
            canvas.fill_rounded_gradient(
                sidebar_w + 1.0,
                tb_h,
                pane_w,
                20.0,
                0.0,
                palette.window_bg,
                palette.window_bg.with_alpha(0.0),
            );
            canvas.fill_rounded_rect(sidebar_w + 1.0, tb_h, pane_w, 1.0, 0.0, palette.separator);
        }
        if self.max_content_scroll > 0.5 && self.content_scroll < self.max_content_scroll - 0.5 {
            canvas.fill_rounded_gradient(
                sidebar_w + 1.0,
                (height - 20.0).max(tb_h),
                pane_w,
                20.0,
                0.0,
                palette.window_bg.with_alpha(0.0),
                palette.window_bg,
            );
        }
        canvas.restore_clip(content_clip);
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, _button: u32, width: f32, height: f32) -> bool {
        let sidebar_w = 220.0;
        if px < sidebar_w {
            if py < 78.0 || py > height - 6.0 {
                return false;
            }
            let (_, rows) = self.filtered_sidebar_rows();
            for (idx, ry) in rows {
                if ry + 34.0 <= 78.0 || ry >= height - 6.0 {
                    continue;
                }
                let item_r = Rect::new(10.0, ry, sidebar_w - 20.0, 34.0);
                if item_r.contains(px, py) {
                    self.navigate_to(idx);
                    return true;
                }
            }
            return false;
        }
        let min_y = self.theme.geometry.titlebar_height + 4.0;
        if py < min_y {
            return false;
        }
        let top = self.theme.geometry.titlebar_height + 12.0;
        let content_x = sidebar_w + 24.0;
        let content_w = (width - content_x - 24.0).max(240.0);

        // Subpage navigation rows (General & Appearance)
        for (r, spec) in self.active_nav_rows(content_x, top, content_w) {
            if r.contains(px, py) {
                self.open_subpage(spec.sub);
                return true;
            }
        }

        if self.tab == 6 && self.subpage.is_none() {
            let card_y = top - self.content_scroll;
            let (_, _, _, grid_y) = self.wallpaper_header_layout(content_x, card_y, content_w);
            let rects = self.wallpaper_thumb_rects(content_x + 16.0, grid_y, content_w - 32.0);
            for (idx, r) in rects.iter().enumerate() {
                if r.contains(px, py) {
                    self.selected_wallpaper = idx;
                    if let Some(file) = self.wp_entries.get(idx).cloned() {
                        self.theme.wallpaper_path = file.clone();
                        push_theme_str("SetWallpaper", &file);
                    }
                    return true;
                }
            }
        }
        false
    }

    fn on_scroll(&mut self, delta_y: f64) {
        if self.pointer_in_sidebar {
            self.sync_sidebar_scroll(self.last_height);
            self.sidebar_scroll =
                (self.sidebar_scroll + delta_y as f32 * 1.1).clamp(0.0, self.max_sidebar_scroll);
        } else {
            self.content_scroll =
                (self.content_scroll + delta_y as f32 * 1.0).clamp(0.0, self.max_content_scroll);
        }
    }

    fn on_scroll_at(&mut self, delta_y: f64, px: f32, _py: f32) {
        self.pointer_in_sidebar = px < 220.0;
        self.on_scroll(delta_y);
    }

    fn on_shortcut_key(&mut self, sym: Keysym, _ctrl: bool) -> bool {
        if sym == Keysym::Escape && !self.sidebar_search.is_empty() {
            self.sidebar_search.clear();
            return true;
        }
        false
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id != "sidebar_search" {
            return;
        }
        match key {
            KeyInput::Char(c) => self.sidebar_search.push(c),
            KeyInput::Backspace => {
                self.sidebar_search.pop();
            }
            KeyInput::Enter => {}
        }
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("sidebar_search", ActionValue::Text(t)) => self.sidebar_search = t,
            ("nav_hist", ActionValue::Index(0)) if self.history_pos > 0 => {
                self.history_pos -= 1;
                let (t, s) = self.history[self.history_pos];
                self.tab = t;
                self.subpage = s;
                self.content_scroll = 0.0;
                self.res_open = false;
                self.wp_fill_open = false;
                self.dim_open = false;
            }
            ("nav_hist", ActionValue::Index(1)) if self.history_pos + 1 < self.history.len() => {
                self.history_pos += 1;
                let (t, s) = self.history[self.history_pos];
                self.tab = t;
                self.subpage = s;
                self.content_scroll = 0.0;
                self.res_open = false;
                self.wp_fill_open = false;
                self.dim_open = false;
            }
            ("theme_light", ActionValue::Trigger) => {
                self.auto_theme = false;
                self.theme.mode = ThemeMode::Light;
                push_theme_bool("SetDarkMode", false);
            }
            ("theme_dark", ActionValue::Trigger) => {
                self.auto_theme = false;
                self.theme.mode = ThemeMode::Dark;
                push_theme_bool("SetDarkMode", true);
            }
            ("theme_auto", ActionValue::Trigger) => {
                self.auto_theme = true;
                let hour = rage_sys::system_info::current_local_ymd_hms().3;
                let is_night = !(7..19).contains(&hour);
                self.theme.mode = if is_night { ThemeMode::Dark } else { ThemeMode::Light };
                push_theme_bool("SetDarkMode", is_night);
            }
            ("reduce_trans", ActionValue::Bool(v)) => {
                self.reduce_transparency = v;
                push_theme_bool("SetReduceTransparency", v);
            }
            ("mb_batt", ActionValue::Bool(v)) => {
                self.show_batt_bar = v;
                push_theme_bool("SetShowBattery", v);
            }
            ("mb_batt_pct", ActionValue::Bool(v)) => {
                self.show_batt_pct = v;
                push_theme_bool("SetShowBatteryPct", v);
            }
            ("mb_wifi", ActionValue::Bool(v)) => {
                self.show_wifi_bar = v;
                push_theme_bool("SetShowWifi", v);
            }
            ("mb_search", ActionValue::Bool(v)) => {
                self.show_search_bar = v;
                push_theme_bool("SetShowSearch", v);
            }
            ("clock_24h", ActionValue::Bool(v)) => {
                self.clock_24h = v;
                push_theme_bool("SetClock24h", v);
            }
            ("ntp_sync", ActionValue::Bool(v)) => self.ntp_sync = v,
            ("dnd_toggle", ActionValue::Bool(v)) => {
                self.dnd_enabled = v;
                push_theme_bool("SetDndEnabled", v);
            }
            ("notif_banners", ActionValue::Bool(v)) => {
                self.notif_banners = v;
                push_theme_bool("SetNotifBanners", v);
            }
            ("notif_lock", ActionValue::Bool(v)) => {
                self.notif_lockscreen = v;
                self.notif_lockscreen_mode = if v { 2 } else { 0 };
                push_theme_bool("SetNotifLockscreen", v);
            }
            ("notif_sound", ActionValue::Bool(v)) => {
                self.notif_sound = v;
                push_theme_bool("SetNotifSound", v);
            }
            ("notif_lock_mode", ActionValue::Index(idx)) => {
                let m = idx.min(2) as u8;
                self.notif_lockscreen_mode = m;
                self.notif_lockscreen = m > 0;
                push_theme_u8("SetNotifLockscreenMode", m);
            }
            ("notif_duration", ActionValue::Index(idx)) => {
                let secs = match idx {
                    0 => 3,
                    1 => 5,
                    2 => 8,
                    _ => 12,
                };
                self.notif_duration_secs = secs;
                push_theme_u8("SetNotifDurationSecs", secs);
            }
            ("notif_test", ActionValue::Trigger) => {
                send_desktop_notification(DesktopNotification {
                    app_name: "Settings".into(),
                    app_icon: "rage-settings".into(),
                    desktop_entry: "org.rageos.Settings".into(),
                    summary: "Test Notification".into(),
                    body: format!(
                        "Banners: {} • Sound: {} • Duration: {}s",
                        if self.notif_banners { "On" } else { "Off" },
                        if self.notif_sound { "On" } else { "Off" },
                        self.notif_duration_secs
                    ),
                    actions: vec![("ok".into(), "Dismiss".into())],
                    ..Default::default()
                });
            }
            (id, ActionValue::Bool(allowed))
                if id.starts_with("notif_app_") && !id.starts_with("notif_app_sound_") =>
            {
                if let Ok(idx) = id[10..].parse::<usize>() {
                    if let Some((app_id, name)) = self.notif_app_rows.get(idx) {
                        toggle_notif_rule_key(&mut self.notif_muted_apps, app_id, name, !allowed);
                        let _ = save_muted_notif_apps(&self.notif_muted_apps);
                    }
                }
            }
            (id, ActionValue::Trigger) if id.starts_with("notif_app_sound_") => {
                if let Ok(idx) = id[16..].parse::<usize>() {
                    if let Some((app_id, name)) = self.notif_app_rows.get(idx) {
                        let currently_silent =
                            is_notif_app_muted(&self.notif_silent_apps, app_id, name);
                        toggle_notif_rule_key(
                            &mut self.notif_silent_apps,
                            app_id,
                            name,
                            !currently_silent,
                        );
                        let _ = save_silent_notif_apps(&self.notif_silent_apps);
                    }
                }
            }
            ("temp_unit", ActionValue::Index(i)) => self.temp_celsius = i == 0,
            ("font_size", ActionValue::Float(v)) => self.font_size_slider = v,
            ("font_size_step", ActionValue::Bool(inc)) => {
                let cur = (11.0 + self.font_size_slider * 5.0).round() as i32;
                let next = (cur + if inc { 1 } else { -1 }).clamp(11, 16);
                self.font_size_slider = ((next - 11) as f32 / 5.0).clamp(0.0, 1.0);
            }
            ("cursor_size", ActionValue::Index(i)) => self.cursor_size_idx = i,
            ("upd_check", ActionValue::Trigger) => {
                self.trigger_remote_update_check(true);
            }
            ("upd_install", ActionValue::Trigger) => {
                if !self.update_installing {
                    self.update_installing = true;
                    self.bg_pending += 1;
                    self.update_status = "Installing updates via Polkit...".into();
                    let reboot_recommended = requires_reboot(&self.pending_updates);
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        let res = install_all_updates();
                        let remaining = check_system_updates();
                        let _ = tx.send(BgUpdate::InstallResult {
                            res,
                            reboot_recommended,
                            remaining,
                        });
                    });
                }
            }
            ("upd_reboot", ActionValue::Trigger) => {
                self.update_status = "Restarting system...".into();
                trigger_system_reboot();
            }
            (id, ActionValue::Trigger) if id.starts_with("accent_") => {
                if let Ok(idx) = id[7..].parse::<u8>() {
                    self.theme.accent = AccentPreset::from_index(idx);
                    push_theme_u8("SetAccent", idx);
                }
            }
            ("buttons_left", ActionValue::Bool(left)) => {
                self.theme.shell.buttons_side = if left {
                    WindowButtonsSide::Left
                } else {
                    WindowButtonsSide::Right
                };
                push_theme_bool("SetButtonsLeft", left);
            }
            ("colored_controls", ActionValue::Bool(colored)) => {
                self.theme.geometry.colored_window_controls = colored;
                push_theme_bool("SetColoredWindowControls", colored);
            }
            ("dock_style_seg", ActionValue::Index(idx)) => {
                let floating = idx == 0;
                self.theme.shell.dock_style = if floating {
                    DockStyle::Floating
                } else {
                    DockStyle::FullPanel
                };
                push_theme_bool("SetDockFloating", floating);
            }
            ("dock_autohide", ActionValue::Bool(v)) => {
                self.dock_auto_hide = v;
                self.theme.shell.dock_auto_hide = v;
                push_theme_bool("SetDockAutoHide", v);
            }
            ("dock_magnify", ActionValue::Bool(v)) => {
                self.dock_magnify = v;
                self.theme.shell.dock_magnify = v;
                push_theme_bool("SetDockMagnify", v);
            }
            ("dock_size", ActionValue::Float(v)) => {
                self.dock_icon_size = 36.0 + v.clamp(0.0, 1.0) * 36.0;
                let sz = self.dock_icon_size.round() as u16;
                self.theme.shell.dock_icon_size = sz as i32;
                let method = "SetDockIconSize";
                std::thread::spawn(move || {
                    let _ = futures_lite::future::block_on(async {
                        let conn = zbus::Connection::session().await?;
                        conn.call_method(
                            Some(THEME_SERVICE),
                            THEME_PATH,
                            Some("org.rageos.Theme"),
                            method,
                            &(sz,),
                        )
                        .await?;
                        Ok::<(), zbus::Error>(())
                    });
                });
            }
            ("brightness", ActionValue::Float(v)) => {
                self.brightness = v;
                if let Some(bl) = self.backlights.first() {
                    let _ = set_backlight_ratio(bl, v);
                }
            }
            ("disp_scale", ActionValue::Index(i)) => {
                self.scale_idx = i;
                let pct = match i {
                    1 => 125,
                    2 => 150,
                    _ => 100,
                };
                push_theme_u16("SetDisplayScalePct", pct);
            }
            ("night_color", ActionValue::Bool(v)) => {
                self.night_color = v;
                push_theme_bool("SetNightColor", v);
            }
            ("disp_res", ActionValue::Bool(open)) => self.res_open = open,
            ("disp_res", ActionValue::Index(i)) => {
                self.res_idx = i;
                self.res_open = false;
                let (w, h) = match i {
                    1 => (2560, 1440),
                    2 => (1280, 800),
                    _ => (1920, 1080),
                };
                push_shell_display_mode(w, h);
            }
            ("wp_fill", ActionValue::Bool(open)) => self.wp_fill_open = open,
            ("wp_fill", ActionValue::Index(i)) => {
                let idx = i.min(3);
                self.wp_fill_idx = idx;
                self.theme.prefs.wallpaper_fill = idx as u8;
                self.wp_fill_open = false;
                push_theme_u8("SetWallpaperFill", idx as u8);
            }
            ("volume", ActionValue::Float(v)) => {
                self.volume = v;
                std::thread::spawn(move || {
                    let _ = rage_sys::audio::set_sink_volume(v);
                });
            }
            ("mute", ActionValue::Bool(m)) => {
                self.muted = m;
                std::thread::spawn(move || {
                    let _ = rage_sys::audio::set_sink_mute(m);
                });
            }
            ("mic_vol", ActionValue::Float(v)) => {
                self.mic_level = v;
                std::thread::spawn(move || {
                    let _ = rage_sys::audio::set_source_volume(v);
                });
            }
            ("mic_mute", ActionValue::Bool(v)) => {
                self.mic_muted = v;
                std::thread::spawn(move || {
                    let _ = rage_sys::audio::set_source_mute(v);
                });
            }
            ("alert_snd", ActionValue::Index(i)) => self.alert_idx = i,
            ("proxy_mode", ActionValue::Index(i)) => self.proxy_mode = i,
            ("power_mode", ActionValue::Index(i)) => {
                self.power_mode = i;
                let prof = match i {
                    0 => "power-saver",
                    2 => "performance",
                    _ => "balanced",
                };
                std::thread::spawn(move || {
                    let _ = std::process::Command::new("powerprofilesctl")
                        .args(["set", prof])
                        .status();
                });
            }
            ("wifi_scan", ActionValue::Trigger) => {
                self.bg_pending += 1;
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(BgUpdate::Wifi(scan_wifi_networks()));
                });
            }
            (id, ActionValue::Trigger) if id.starts_with("wifi_conn_") => {
                if let Ok(idx) = id[10..].parse::<usize>() {
                    if let Some((active, ssid, _, sec)) = self.wifi_networks.get(idx).cloned() {
                        if !active {
                            let s = sec.trim();
                            let secured =
                                !s.is_empty() && s != "--" && !s.eq_ignore_ascii_case("open");
                            if secured {
                                push_shell_wifi_password_modal(ssid, sec);
                            } else {
                                std::thread::spawn(move || {
                                    let _ = std::process::Command::new("nmcli")
                                        .args(["dev", "wifi", "connect", &ssid])
                                        .status();
                                });
                            }
                        }
                    }
                }
            }
            ("audio_sink", ActionValue::Index(i)) => {
                self.audio_sink_idx = i;
                if let Some((sink_name, _)) = self.audio_sinks.get(i).cloned() {
                    std::thread::spawn(move || {
                        let _ = std::process::Command::new("pactl")
                            .args(["set-default-sink", &sink_name])
                            .status();
                    });
                }
            }
            ("bt_scan", ActionValue::Trigger) => {
                self.bg_pending += 1;
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(BgUpdate::Bluetooth(scan_bt_devices()));
                });
            }
            (id, ActionValue::Trigger) if id.starts_with("bt_dev_") => {
                if let Ok(idx) = id[7..].parse::<usize>() {
                    if let Some((mac, _, connected)) = self.bt_devices.get(idx).cloned() {
                        let cmd = if connected { "disconnect" } else { "connect" };
                        std::thread::spawn(move || {
                            let _ = std::process::Command::new("bluetoothctl")
                                .args([cmd, &mac])
                                .status();
                        });
                        if let Some(row) = self.bt_devices.get_mut(idx) {
                            row.2 = !connected;
                        }
                    }
                }
            }
            ("net_refresh", ActionValue::Trigger) => {
                self.bg_pending += 1;
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(BgUpdate::Net(scan_net_interfaces()));
                });
            }
            ("kbd_layout", ActionValue::Index(i)) => self.kbd_layout_idx = i,
            ("wp_pick", ActionValue::Trigger) => {
                let pic_dir = std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join("Pictures"))
                    .filter(|p| p.is_dir());
                self.wp_picker_rx = Some(spawn_open_file_picker(
                    pic_dir.as_deref(),
                    Some("png,jpg,jpeg,webp,svg"),
                    Some("Choose Wallpaper"),
                ));
            }
            ("wp_remove", ActionValue::Trigger) => {
                if let Some(path) = removable_custom_wallpaper_path(&self.theme.wallpaper_path) {
                    let _ = std::fs::remove_file(path);
                    self.theme.wallpaper_path = "wallpaper-1.jpg".into();
                    push_theme_str("SetWallpaper", "wallpaper-1.jpg");
                    self.reload_wallpaper_entries();
                }
            }
            ("dim_timeout", ActionValue::Bool(open)) => self.dim_open = open,
            ("dim_timeout", ActionValue::Index(i)) => {
                self.dim_idx = i;
                self.dim_open = false;
            }
            ("lid_sleep", ActionValue::Bool(v)) => self.lid_sleep = v,
            ("wifi", ActionValue::Bool(enabled)) => {
                self.wifi_on = enabled;
                std::thread::spawn(move || {
                    let _ = futures_lite::future::block_on(async {
                        let conn = system_bus().await?;
                        NetworkManagerProxy::new(&conn)
                            .await?
                            .set_wireless_enabled(enabled)
                            .await
                    });
                });
            }
            ("bluetooth", ActionValue::Bool(enabled)) => {
                self.bt_on = enabled;
                std::thread::spawn(move || {
                    let _ = futures_lite::future::block_on(async {
                        let conn = system_bus().await?;
                        BluezAdapterProxy::new(&conn)
                            .await?
                            .set_powered(enabled)
                            .await
                    });
                });
            }
            ("bt_disc", ActionValue::Bool(v)) => {
                self.bt_discoverable = v;
                let arg = if v { "on" } else { "off" };
                std::thread::spawn(move || {
                    let _ = std::process::Command::new("bluetoothctl")
                        .args(["discoverable", arg])
                        .status();
                });
            }
            ("nat_scroll", ActionValue::Bool(v)) => {
                self.natural_scroll = v;
                push_theme_bool("SetNaturalScroll", v);
            }
            ("tap_click", ActionValue::Bool(v)) => {
                self.tap_to_click = v;
                push_theme_bool("SetTapToClick", v);
            }
            ("ptr_speed", ActionValue::Float(v)) => {
                self.pointer_speed = v;
                push_theme_u8("SetPointerSpeed", (v.clamp(0.0, 1.0) * 100.0).round() as u8);
            }
            ("key_repeat", ActionValue::Float(v)) => self.key_repeat = v,
            ("auto_login", ActionValue::Bool(v)) => self.auto_login = v,
            _ => {}
        }
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        let prev_wp = self.theme.wallpaper_path.clone();
        apply_theme_snapshot(&mut self.theme, &snap);
        if self.theme.wallpaper_path != prev_wp {
            self.reload_wallpaper_entries();
        }
        self.dock_auto_hide = snap.dock_auto_hide;
        self.dock_magnify = snap.dock_magnify;
        if snap.dock_icon_size >= 36 {
            self.dock_icon_size = snap.dock_icon_size as f32;
        }
        self.show_batt_bar = snap.show_battery;
        self.show_batt_pct = snap.show_battery_pct;
        self.show_wifi_bar = snap.show_wifi;
        self.show_search_bar = snap.show_search;
        self.clock_24h = snap.clock_24h;
        self.dnd_enabled = snap.dnd_enabled;
        self.notif_banners = snap.notif_banners;
        self.notif_lockscreen = snap.notif_lockscreen;
        self.notif_lockscreen_mode = snap.notif_lockscreen_mode.min(2);
        self.notif_duration_secs = snap.notif_duration_secs.clamp(2, 30);
        self.notif_sound = snap.notif_sound;
        self.night_color = snap.night_color;
        self.reduce_transparency = snap.reduce_transparency;
        self.natural_scroll = snap.natural_scroll;
        self.tap_to_click = snap.tap_to_click;
        self.pointer_speed = (snap.pointer_speed as f32 / 100.0).clamp(0.0, 1.0);
        self.scale_idx = match snap.display_scale_pct {
            125..=149 => 1,
            150..=200 => 2,
            _ => 0,
        };
        self.wp_fill_idx = snap.wallpaper_fill.min(3) as usize;
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(SettingsApp::default(), 882, 600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_all_thirteen_settings_sections() {
        let (bg_tx, bg_rx) = mpsc::channel();
        let mut app = SettingsApp {
            theme: RageTheme::default(),
            tab: 0,
            subpage: None,
            history: vec![(0, None)],
            history_pos: 0,
            sidebar_search: String::new(),
            sidebar_scroll: 0.0,
            content_scroll: 0.0,
            max_sidebar_scroll: 0.0,
            max_content_scroll: 0.0,
            pointer_in_sidebar: false,
            last_height: 600.0,
            bg_tx,
            bg_rx,
            bg_pending: 0,
            auto_theme: false,
            reduce_transparency: false,
            show_batt_bar: true,
            show_batt_pct: false,
            show_wifi_bar: true,
            show_search_bar: true,
            clock_24h: true,
            ntp_sync: true,
            dnd_enabled: false,
            notif_banners: true,
            notif_lockscreen: true,
            notif_lockscreen_mode: 2,
            notif_duration_secs: 5,
            notif_sound: true,
            notif_muted_apps: load_muted_notif_apps(),
            notif_silent_apps: load_settings_silent_apps(),
            notif_app_rows: build_notif_app_rows(true),
            temp_celsius: true,
            font_size_slider: 0.45,
            cursor_size_idx: 0,
            pending_updates: vec![],
            update_status: "RageOS is up to date".into(),
            update_installing: false,
            update_reboot_required: false,
            updates_remote_checked: false,
            updates_checking: false,
            wifi_on: true,
            bt_on: true,
            bt_discoverable: false,
            proxy_mode: 0,
            power_mode: 1,
            battery_pct: 90.0,
            dock_auto_hide: false,
            dock_magnify: true,
            dock_icon_size: 54.0,
            brightness: 0.5,
            res_idx: 0,
            res_open: false,
            scale_idx: 0,
            night_color: false,
            selected_wallpaper: 0,
            wp_fill_idx: 0,
            wp_fill_open: false,
            wp_entries: WALLPAPER_FILES.iter().map(|s| (*s).to_string()).collect(),
            wp_thumbs: vec![],
            wp_thumbs_loaded: true,
            wp_picker_rx: None,
            volume: 0.5,
            muted: false,
            mic_level: 0.7,
            mic_muted: false,
            alert_idx: 0,
            dim_idx: 1,
            dim_open: false,
            lid_sleep: true,
            natural_scroll: true,
            tap_to_click: true,
            pointer_speed: 0.5,
            key_repeat: 0.5,
            username: "tester".into(),
            local_users: vec!["tester".into()],
            user_avatar: None,
            avatar_loaded: true,
            auto_login: false,
            backlights: vec![],
            os_info: OsInfo {
                pretty_name: "RageOS".into(),
                kernel_release: "6.12".into(),
                cpu_model: "x86_64".into(),
            },
            mem_total_gb: 16.0,
            mem_avail_gb: 8.0,
            battery_charging: false,
            wifi_networks: vec![],
            bt_devices: vec![],
            net_interfaces: vec![],
            audio_sinks: vec![],
            audio_sink_idx: 0,
            kbd_layout_idx: 0,
        };
        for i in 0..SECTIONS.len() {
            app.tab = i;
            assert!(!app.build_section_widgets(240.0, 52.0, 560.0).is_empty());
        }

        app.tab = 0;
        app.last_height = 600.0;
        app.on_scroll_at(40.0, 100.0, 200.0);
        assert!(app.sidebar_scroll > 0.0, "sidebar must scroll down under wheel when pointer is over sidebar");
        app.on_scroll_at(200.0, 100.0, 200.0);
        assert!((app.sidebar_scroll - app.max_sidebar_scroll).abs() < 0.01);

        // Filtering down to one item clamps stale scroll back to zero so rows remain visible
        app.sidebar_search = "wifi".into();
        app.sync_sidebar_scroll(600.0);
        assert_eq!(app.sidebar_scroll, 0.0);
    }

    #[test]
    fn resolves_cli_section_tabs_case_and_hyphen_insensitively() {
        let batt = resolve_section_tab_by_arg("battery").expect("battery tab");
        assert_eq!(SECTIONS[batt].title, "Battery");
        let wifi = resolve_section_tab_by_arg("wifi").expect("wifi tab");
        assert_eq!(SECTIONS[wifi].title, "Wi-Fi");
        let bt = resolve_section_tab_by_arg("Bluetooth").expect("bt tab");
        assert_eq!(SECTIONS[bt].title, "Bluetooth");
        assert!(resolve_section_tab_by_arg("nonexistent").is_none());
    }

    #[test]
    fn toggle_notif_rule_key_updates_and_clears_matching_entries() {
        let mut list = vec!["web-browser".into()];
        assert!(is_notif_app_muted(&list, "web-browser", "Web Browser"));
        toggle_notif_rule_key(&mut list, "web-browser", "Web Browser", false);
        assert!(!is_notif_app_muted(&list, "web-browser", "Web Browser"));
        toggle_notif_rule_key(&mut list, "org.example.Chat.desktop", "Chat", true);
        assert!(is_notif_app_muted(&list, "org.example.Chat", "Chat"));
    }
}
