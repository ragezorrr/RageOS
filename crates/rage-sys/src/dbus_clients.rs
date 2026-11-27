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
