//! Typed async D-Bus proxies for standard Arch Linux services and RageOS buses.

use std::collections::HashMap;
use zbus::{proxy, zvariant::OwnedValue, Connection, Result};

#[proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
pub trait NetworkManager {
    #[zbus(property)]
    fn wireless_enabled(&self) -> Result<bool>;

    #[zbus(property)]
    fn set_wireless_enabled(&self, value: bool) -> Result<()>;

    #[zbus(property)]
    fn state(&self) -> Result<u32>;
}

#[proxy(
    interface = "org.bluez.Adapter1",
    default_service = "org.bluez",
    default_path = "/org/bluez/hci0"
)]
pub trait BluezAdapter {
    #[zbus(property)]
    fn powered(&self) -> Result<bool>;

    #[zbus(property)]
    fn set_powered(&self, value: bool) -> Result<()>;

    #[zbus(property)]
    fn alias(&self) -> Result<String>;

    fn start_discovery(&self) -> Result<()>;
    fn stop_discovery(&self) -> Result<()>;
}

#[proxy(
    interface = "org.freedesktop.UPower.Device",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower/devices/DisplayDevice"
)]
pub trait UPowerDevice {
    #[zbus(property)]
    fn percentage(&self) -> Result<f64>;

    #[zbus(property)]
    fn state(&self) -> Result<u32>;

    #[zbus(property)]
    fn is_present(&self) -> Result<bool>;
}

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
pub trait LogindManager {
    fn power_off(&self, interactive: bool) -> Result<()>;
    fn reboot(&self, interactive: bool) -> Result<()>;
    fn suspend(&self, interactive: bool) -> Result<()>;
    fn lock_sessions(&self) -> Result<()>;
}

#[proxy(
    interface = "org.freedesktop.Accounts",
    default_service = "org.freedesktop.Accounts",
    default_path = "/org/freedesktop/Accounts"
)]
pub trait Accounts {
    fn list_cached_users(&self) -> Result<Vec<zbus::zvariant::OwnedObjectPath>>;
}

#[proxy(
    interface = "org.mpris.MediaPlayer2.Player",
    default_path = "/org/mpris/MediaPlayer2"
)]
pub trait MprisPlayer {
    #[zbus(property)]
    fn playback_status(&self) -> Result<String>;

    #[zbus(property)]
    fn metadata(&self) -> Result<HashMap<String, OwnedValue>>;

    fn play_pause(&self) -> Result<()>;
    fn next(&self) -> Result<()>;
    fn previous(&self) -> Result<()>;
}

/// Convenience helper for opening the system D-Bus connection.
pub async fn system_bus() -> Result<Connection> {
    Connection::system().await
}

/// Convenience helper for opening the session D-Bus connection.
pub async fn session_bus() -> Result<Connection> {
    Connection::session().await
}

/// Finds the first active `org.mpris.MediaPlayer2.*` bus name on the session bus.
pub async fn find_active_mpris_bus(conn: &Connection) -> Option<String> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "ListNames",
            &(),
        )
        .await
        .ok()?;
    let names: Vec<String> = reply.body().deserialize().ok()?;
    names
        .into_iter()
        .find(|n| n.starts_with("org.mpris.MediaPlayer2."))
}

/// Queries active MPRIS player track title and playing state.
pub async fn query_active_mpris() -> Option<(String, bool)> {
    let conn = session_bus().await.ok()?;
    let bus = find_active_mpris_bus(&conn).await?;
    let proxy = MprisPlayerProxy::builder(&conn)
        .destination(bus)
        .ok()?
        .build()
        .await
        .ok()?;
    let playing = proxy
        .playback_status()
        .await
        .map(|s| s.eq_ignore_ascii_case("Playing"))
        .unwrap_or(false);
    let meta = proxy.metadata().await.unwrap_or_default();
    let title = meta
        .get("xesam:title")
        .and_then(|v| <&str>::try_from(v).ok())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Media Player".to_string());
    Some((title, playing))
}

/// Sends a playback command (`PlayPause`, `Next`, `Previous`) to the active MPRIS player.
pub async fn send_mpris_command(action: &str) -> bool {
    let Ok(conn) = session_bus().await else {
        return false;
    };
    let Some(bus) = find_active_mpris_bus(&conn).await else {
        return false;
    };
    let Ok(builder) = MprisPlayerProxy::builder(&conn).destination(bus) else {
        return false;
    };
    let Ok(proxy) = builder.build().await else {
        return false;
    };
    match action {
        "PlayPause" => proxy.play_pause().await.is_ok(),
        "Next" => proxy.next().await.is_ok(),
        "Previous" => proxy.previous().await.is_ok(),
        _ => false,
    }
}

/// Toggles Wi-Fi radio via NetworkManager D-Bus asynchronously.
pub async fn set_wifi_enabled_dbus(enabled: bool) -> bool {
    let Ok(conn) = system_bus().await else {
        return false;
    };
    let Ok(proxy) = NetworkManagerProxy::new(&conn).await else {
        return false;
    };
    proxy.set_wireless_enabled(enabled).await.is_ok()
}

/// Toggles Bluetooth adapter power via BlueZ D-Bus asynchronously.
pub async fn set_bluetooth_powered_dbus(powered: bool) -> bool {
    let Ok(conn) = system_bus().await else {
        return false;
    };
    let Ok(proxy) = BluezAdapterProxy::new(&conn).await else {
        return false;
    };
    proxy.set_powered(powered).await.is_ok()
}

/// Payload for emitting an `org.freedesktop.Notifications` desktop notification from RageOS apps.
#[derive(Debug, Clone)]
pub struct DesktopNotification {
    pub app_name: String,
    pub app_icon: String,
    pub desktop_entry: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub urgency: u8,
    pub expire_timeout: i32,
    pub transient: bool,
    pub resident: bool,
    pub progress: Option<u8>,
    pub image_path: Option<String>,
}

impl Default for DesktopNotification {
    fn default() -> Self {
        Self {
            app_name: String::new(),
            app_icon: String::new(),
            desktop_entry: String::new(),
            summary: String::new(),
            body: String::new(),
            actions: Vec::new(),
            urgency: 1,
            expire_timeout: -1,
            transient: false,
            resident: false,
            progress: None,
            image_path: None,
        }
    }
}

/// Sends a desktop notification asynchronously via D-Bus (`org.freedesktop.Notifications`).
pub fn send_desktop_notification(notif: DesktopNotification) {
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            let mut flat_actions = Vec::with_capacity(notif.actions.len() * 2);
            for (k, lbl) in notif.actions {
                flat_actions.push(k);
                flat_actions.push(lbl);
            }
            let mut hints: HashMap<String, zbus::zvariant::Value<'static>> = HashMap::new();
            hints.insert("urgency".into(), zbus::zvariant::Value::from(notif.urgency.min(2)));
            if !notif.desktop_entry.is_empty() {
                hints.insert("desktop-entry".into(), zbus::zvariant::Value::from(notif.desktop_entry));
            }
            if notif.transient {
                hints.insert("transient".into(), zbus::zvariant::Value::from(true));
            }
            if notif.resident {
                hints.insert("resident".into(), zbus::zvariant::Value::from(true));
            }
            if let Some(pct) = notif.progress {
                hints.insert("value".into(), zbus::zvariant::Value::from(i32::from(pct.min(100))));
            }
            if let Some(img) = notif.image_path {
                if !img.is_empty() {
                    hints.insert("image-path".into(), zbus::zvariant::Value::from(img));
                }
            }
            let args = (
                notif.app_name,
                0u32,
                notif.app_icon,
                notif.summary,
                notif.body,
                flat_actions,
                hints,
                notif.expire_timeout,
            );
            let sent = conn
                .call_method(
                    Some("org.rageos.Theme"),
                    "/org/freedesktop/Notifications",
                    Some("org.freedesktop.Notifications"),
                    "Notify",
                    &args,
                )
                .await;
            if sent.is_err() {
                let _ = conn
                    .call_method(
                        Some("org.freedesktop.Notifications"),
                        "/org/freedesktop/Notifications",
                        Some("org.freedesktop.Notifications"),
                        "Notify",
                        &args,
                    )
                    .await;
            }
            Ok::<(), zbus::Error>(())
        });
    });
}

/// Synthesizes a gentle ~140 ms pure-Rust dual-harmonic 16-bit mono WAV chime.
pub fn build_notification_chime_wav() -> Vec<u8> {
    let sample_rate: u32 = 44_100;
    let num_samples: usize = (sample_rate as usize * 140) / 1000;
    let data_len: u32 = (num_samples * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..num_samples {
        let t = i as f32 / sample_rate as f32;
        let attack = (t / 0.008).min(1.0);
        let decay = (-t * 24.0).exp();
        let env = attack * decay;
        let tone = (2.0 * std::f32::consts::PI * 880.0 * t).sin() * 0.55
            + (2.0 * std::f32::consts::PI * 1320.0 * t).sin() * 0.35;
        let sample = (tone * env * 0.24 * i16::MAX as f32)
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn spawn_play_audio_path(path: std::path::PathBuf) {
    std::thread::spawn(move || {
        for bin in ["pw-play", "paplay", "aplay"] {
            if let Ok(mut child) = std::process::Command::new(bin)
                .arg(&path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                let _ = child.wait();
                return;
            }
        }
    });
}

/// Plays a short notification chime without blocking the caller thread.
pub fn play_notification_chime() {
    std::thread::spawn(|| {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = dir.join("rageos-chime.wav");
        if !path.is_file() {
            let _ = std::fs::write(&path, build_notification_chime_wav());
        }
        spawn_play_audio_path(path);
    });
}

/// Plays an application-provided notification sound file (`sound-file` hint) if present.
pub fn play_notification_sound_file(path: &str) {
    let pb = std::path::PathBuf::from(path);
    if pb.is_file() {
        spawn_play_audio_path(pb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_notification_chime_wav() {
        let wav = build_notification_chime_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert!(wav.len() > 10_000);
    }
}

/// Notifies `rage-compositor` (`org.rageos.Shell.RefreshApps`) on a background thread so newly
/// installed or removed applications appear immediately in Launchpad and Dock without rebooting.
pub fn notify_shell_refresh_apps() {
    std::thread::spawn(|| {
        let _ = futures_lite::future::block_on(async {
            let conn = zbus::Connection::session().await?;
            let _ = conn
                .call_method(
                    Some("org.rageos.Shell"),
                    "/org/rageos/Shell",
                    Some("org.rageos.Shell"),
                    "RefreshApps",
                    &(),
                )
                .await;
            Ok::<(), zbus::Error>(())
        });
    });
}
