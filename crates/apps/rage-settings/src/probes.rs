//! Background hardware/D-Bus/update probes, wallpaper inventory, and notification rule loaders.

use std::path::PathBuf;

use rage_sys::{
    dbus_clients::{
        list_bluetooth_devices_dbus, scan_wifi_networks_dbus, system_bus, BluezAdapterProxy,
        NetworkManagerProxy, UPowerDeviceProxy,
    },
    desktop_apps::{
        is_self_voicing_desktop_entry, scan_applications, scan_self_voicing_notif_identifiers,
    },
    system_info::scan_net_interfaces_native,
    updates::PendingPackageUpdate,
};
use rage_theme::{
    custom_wallpapers_dir, is_notif_app_muted, is_supported_wallpaper_path,
    list_custom_wallpapers, load_effective_silent_notif_apps_from, normalize_notif_app_key,
    notif_sound_rules_path,
};
use rage_ui::{load_image_file, resolve_asset_path, PremulImage};

pub(crate) const WALLPAPER_FILES: [&str; 12] = [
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

pub(crate) fn build_wallpaper_entries(active_path: &str) -> Vec<String> {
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

pub(crate) fn removable_custom_wallpaper_path(wp: &str) -> Option<PathBuf> {
    let custom_dir = custom_wallpapers_dir()?;
    let canon_dir = std::fs::canonicalize(custom_dir).ok()?;
    let canon_wp = std::fs::canonicalize(wp).ok()?;
    if canon_wp.is_file() && canon_wp.parent().is_some_and(|p| p == canon_dir) {
        Some(canon_wp)
    } else {
        None
    }
}

pub(crate) enum BgUpdate {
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


pub(crate) fn toggle_notif_rule_key(list: &mut Vec<String>, app_id: &str, name: &str, enable: bool) {
    let key = normalize_notif_app_key(app_id);
    let name_key = normalize_notif_app_key(name);
    list.retain(|k| k != &key && k != &name_key && !is_notif_app_muted(std::slice::from_ref(k), app_id, name));
    if enable && !key.is_empty() {
        list.push(key);
    }
}

pub(crate) fn load_settings_silent_apps() -> Vec<String> {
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

pub(crate) fn build_notif_app_rows(discover_desktop: bool) -> Vec<(String, String)> {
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


pub(crate) fn scan_audio_sinks() -> Vec<(String, String)> {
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

pub(crate) fn scan_wifi_networks() -> Vec<(bool, String, String, String)> {
    let Ok((_, nets)) = futures_lite::future::block_on(scan_wifi_networks_dbus()) else {
        return Vec::new();
    };
    nets.into_iter()
        .take(6)
        .map(|n| {
            let sec = if n.security.trim().is_empty() {
                "Open".into()
            } else {
                n.security
            };
            (n.active, n.ssid, n.signal.to_string(), sec)
        })
        .collect()
}

pub(crate) fn scan_bt_devices() -> Vec<(String, String, bool)> {
    let Ok(devs) = futures_lite::future::block_on(list_bluetooth_devices_dbus()) else {
        return Vec::new();
    };
    devs.into_iter()
        .take(6)
        .map(|d| (d.address, d.name, d.connected))
        .collect()
}

pub(crate) fn scan_net_interfaces() -> Vec<(String, String, String)> {
    scan_net_interfaces_native()
        .into_iter()
        .take(5)
        .map(|i| (i.name, i.operstate, i.ipv4))
        .collect()
}

pub(crate) fn load_user_avatar() -> Option<PremulImage> {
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

pub(crate) fn probe_system_states() -> (bool, bool, f64) {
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


