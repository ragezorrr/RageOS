//! Typed async D-Bus proxies for standard Arch Linux services and RageOS buses.

use std::{
    collections::HashMap,
    sync::{mpsc, OnceLock},
};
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

    #[zbus(property)]
    fn discoverable(&self) -> Result<bool>;

    #[zbus(property)]
    fn set_discoverable(&self, value: bool) -> Result<()>;

    fn start_discovery(&self) -> Result<()>;
    fn stop_discovery(&self) -> Result<()>;
}

#[proxy(
    interface = "org.freedesktop.UPower.PowerProfiles",
    default_service = "org.freedesktop.UPower.PowerProfiles",
    default_path = "/org/freedesktop/UPower/PowerProfiles"
)]
pub trait PowerProfiles {
    #[zbus(property)]
    fn active_profile(&self) -> Result<String>;

    #[zbus(property)]
    fn set_active_profile(&self, value: &str) -> Result<()>;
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
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> Result<zbus::zvariant::OwnedFd>;
    fn get_session_by_pid(&self, pid: u32) -> Result<zbus::zvariant::OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1"
)]
pub trait LogindSession {
    #[zbus(signal)]
    fn lock(&self) -> Result<()>;

    #[zbus(signal)]
    fn unlock(&self) -> Result<()>;

    #[zbus(property)]
    fn locked_hint(&self) -> Result<bool>;
}

#[proxy(
    interface = "org.bluez.Device1",
    default_service = "org.bluez"
)]
pub trait BluezDevice {
    #[zbus(property)]
    fn address(&self) -> Result<String>;

    #[zbus(property)]
    fn name(&self) -> Result<String>;

    #[zbus(property)]
    fn alias(&self) -> Result<String>;

    #[zbus(property)]
    fn icon(&self) -> Result<String>;

    #[zbus(property)]
    fn paired(&self) -> Result<bool>;

    #[zbus(property)]
    fn trusted(&self) -> Result<bool>;

    #[zbus(property)]
    fn set_trusted(&self, value: bool) -> Result<()>;

    #[zbus(property)]
    fn connected(&self) -> Result<bool>;

    fn pair(&self) -> Result<()>;
    fn connect(&self) -> Result<()>;
    fn disconnect(&self) -> Result<()>;
}

#[proxy(
    interface = "org.bluez.Battery1",
    default_service = "org.bluez"
)]
pub trait BluezBattery {
    #[zbus(property)]
    fn percentage(&self) -> Result<u8>;
}

#[proxy(
    interface = "org.freedesktop.UDisks2.Manager",
    default_service = "org.freedesktop.UDisks2",
    default_path = "/org/freedesktop/UDisks2/Manager"
)]
pub trait UDisks2Manager {
    fn get_block_devices(
        &self,
        options: HashMap<&str, zbus::zvariant::Value<'_>>,
    ) -> Result<Vec<zbus::zvariant::OwnedObjectPath>>;
}

#[proxy(
    interface = "org.freedesktop.UDisks2.Block",
    default_service = "org.freedesktop.UDisks2"
)]
pub trait UDisks2Block {
    #[zbus(property)]
    fn device(&self) -> Result<Vec<u8>>;

    #[zbus(property)]
    fn id_label(&self) -> Result<String>;

    #[zbus(property)]
    fn id_type(&self) -> Result<String>;

    #[zbus(property)]
    fn id_uuid(&self) -> Result<String>;

    #[zbus(property)]
    fn size(&self) -> Result<u64>;

    #[zbus(property)]
    fn drive(&self) -> Result<zbus::zvariant::OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.UDisks2.Filesystem",
    default_service = "org.freedesktop.UDisks2"
)]
pub trait UDisks2Filesystem {
    fn mount(&self, options: HashMap<&str, zbus::zvariant::Value<'_>>) -> Result<String>;
    fn unmount(&self, options: HashMap<&str, zbus::zvariant::Value<'_>>) -> Result<()>;
}

#[proxy(
    interface = "org.freedesktop.UDisks2.Drive",
    default_service = "org.freedesktop.UDisks2"
)]
pub trait UDisks2Drive {
    #[zbus(property)]
    fn removable(&self) -> Result<bool>;

    #[zbus(property)]
    fn model(&self) -> Result<String>;

    fn eject(&self, options: HashMap<&str, zbus::zvariant::Value<'_>>) -> Result<()>;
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

/// Sends a desktop notification asynchronously via the shared session D-Bus worker (`org.freedesktop.Notifications`).
pub fn send_desktop_notification(notif: DesktopNotification) {
    let _ = session_worker_tx().send(SessionDbusJob::Notify(Box::new(notif)));
}

const THEME_SERVICE: &str = "org.rageos.Theme";
const THEME_PATH: &str = "/org/rageos/Theme";
const THEME_IFACE: &str = "org.rageos.Theme";
const SHELL_SERVICE: &str = "org.rageos.Shell";
const SHELL_PATH: &str = "/org/rageos/Shell";
const SHELL_IFACE: &str = "org.rageos.Shell";

enum SessionDbusJob {
    ThemeBool(&'static str, bool),
    ThemeU8(&'static str, u8),
    ThemeU16(&'static str, u16),
    ThemeStr(&'static str, String),
    Notify(Box<DesktopNotification>),
    ShellDisplayMode(i32, i32),
    ShellRefreshApps,
    ShellWifiModal(String, String),
}

enum SystemDbusJob {
    WifiEnabled(bool),
    BluetoothPowered(bool),
    BluetoothDiscoverable(bool),
    PowerProfile(String),
}

static SESSION_DBUS_TX: OnceLock<mpsc::Sender<SessionDbusJob>> = OnceLock::new();
static SYSTEM_DBUS_TX: OnceLock<mpsc::Sender<SystemDbusJob>> = OnceLock::new();

fn session_worker_tx() -> &'static mpsc::Sender<SessionDbusJob> {
    SESSION_DBUS_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SessionDbusJob>();
        std::thread::spawn(move || {
            futures_lite::future::block_on(async move {
                let mut cached_conn: Option<Connection> = None;
                while let Ok(job) = rx.recv() {
                    for attempt in 0..2 {
                        if cached_conn.is_none() {
                            cached_conn = Connection::session().await.ok();
                        }
                        let Some(conn) = cached_conn.as_ref() else {
                            break;
                        };
                        let res = execute_session_job(conn, &job).await;
                        if res.is_ok() || attempt == 1 {
                            break;
                        }
                        cached_conn = None;
                    }
                }
            });
        });
        tx
    })
}

async fn execute_session_job(conn: &Connection, job: &SessionDbusJob) -> Result<()> {
    match job {
        SessionDbusJob::ThemeBool(method, val) => {
            conn.call_method(
                Some(THEME_SERVICE),
                THEME_PATH,
                Some(THEME_IFACE),
                *method,
                &(*val,),
            )
            .await?;
        }
        SessionDbusJob::ThemeU8(method, val) => {
            conn.call_method(
                Some(THEME_SERVICE),
                THEME_PATH,
                Some(THEME_IFACE),
                *method,
                &(*val,),
            )
            .await?;
        }
        SessionDbusJob::ThemeU16(method, val) => {
            conn.call_method(
                Some(THEME_SERVICE),
                THEME_PATH,
                Some(THEME_IFACE),
                *method,
                &(*val,),
            )
            .await?;
        }
        SessionDbusJob::ThemeStr(method, val) => {
            conn.call_method(
                Some(THEME_SERVICE),
                THEME_PATH,
                Some(THEME_IFACE),
                *method,
                &(val.as_str(),),
            )
            .await?;
        }
        SessionDbusJob::ShellDisplayMode(w, h) => {
            conn.call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some(SHELL_IFACE),
                "SetDisplayMode",
                &(*w, *h),
            )
            .await?;
        }
        SessionDbusJob::ShellRefreshApps => {
            conn.call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some(SHELL_IFACE),
                "RefreshApps",
                &(),
            )
            .await?;
        }
        SessionDbusJob::ShellWifiModal(ssid, sec) => {
            conn.call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some(SHELL_IFACE),
                "ShowWifiPasswordModal",
                &(ssid.as_str(), sec.as_str()),
            )
            .await?;
        }
        SessionDbusJob::Notify(notif) => {
            let mut flat_actions = Vec::with_capacity(notif.actions.len() * 2);
            for (k, lbl) in &notif.actions {
                flat_actions.push(k.as_str());
                flat_actions.push(lbl.as_str());
            }
            let mut hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
            hints.insert("urgency", zbus::zvariant::Value::from(notif.urgency.min(2)));
            if !notif.desktop_entry.is_empty() {
                hints.insert(
                    "desktop-entry",
                    zbus::zvariant::Value::from(notif.desktop_entry.as_str()),
                );
            }
            if notif.transient {
                hints.insert("transient", zbus::zvariant::Value::from(true));
            }
            if notif.resident {
                hints.insert("resident", zbus::zvariant::Value::from(true));
            }
            if let Some(pct) = notif.progress {
                hints.insert("value", zbus::zvariant::Value::from(i32::from(pct.min(100))));
            }
            if let Some(img) = &notif.image_path {
                if !img.is_empty() {
                    hints.insert("image-path", zbus::zvariant::Value::from(img.as_str()));
                }
            }
            let args = (
                notif.app_name.as_str(),
                0u32,
                notif.app_icon.as_str(),
                notif.summary.as_str(),
                notif.body.as_str(),
                flat_actions,
                hints,
                notif.expire_timeout,
            );
            let sent = conn
                .call_method(
                    Some(THEME_SERVICE),
                    "/org/freedesktop/Notifications",
                    Some("org.freedesktop.Notifications"),
                    "Notify",
                    &args,
                )
                .await;
            if sent.is_err() {
                conn.call_method(
                    Some("org.freedesktop.Notifications"),
                    "/org/freedesktop/Notifications",
                    Some("org.freedesktop.Notifications"),
                    "Notify",
                    &args,
                )
                .await?;
            }
        }
    }
    Ok(())
}

fn system_worker_tx() -> &'static mpsc::Sender<SystemDbusJob> {
    SYSTEM_DBUS_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SystemDbusJob>();
        std::thread::spawn(move || {
            futures_lite::future::block_on(async move {
                let mut cached_conn: Option<Connection> = None;
                while let Ok(job) = rx.recv() {
                    for attempt in 0..2 {
                        if cached_conn.is_none() {
                            cached_conn = Connection::system().await.ok();
                        }
                        let Some(conn) = cached_conn.as_ref() else {
                            break;
                        };
                        let ok = match &job {
                            SystemDbusJob::WifiEnabled(en) => match NetworkManagerProxy::new(conn).await {
                                Ok(p) => p.set_wireless_enabled(*en).await.is_ok(),
                                Err(_) => false,
                            },
                            SystemDbusJob::BluetoothPowered(pw) => match BluezAdapterProxy::new(conn).await {
                                Ok(p) => p.set_powered(*pw).await.is_ok(),
                                Err(_) => false,
                            },
                            SystemDbusJob::BluetoothDiscoverable(disc) => {
                                match BluezAdapterProxy::new(conn).await {
                                    Ok(p) => p.set_discoverable(*disc).await.is_ok(),
                                    Err(_) => false,
                                }
                            }
                            SystemDbusJob::PowerProfile(prof) => set_power_profile_on_conn(conn, prof).await,
                        };
                        if ok || attempt == 1 {
                            break;
                        }
                        cached_conn = None;
                    }
                }
            });
        });
        tx
    })
}

async fn set_power_profile_on_conn(conn: &Connection, profile: &str) -> bool {
    if let Ok(p) = PowerProfilesProxy::new(conn).await {
        if p.set_active_profile(profile).await.is_ok() {
            return true;
        }
    }
    if let Ok(builder) = PowerProfilesProxy::builder(conn)
        .destination("net.hadess.PowerProfiles")
        .and_then(|b| b.path("/net/hadess/PowerProfiles"))
    {
        if let Ok(p) = builder.build().await {
            if p.set_active_profile(profile).await.is_ok() {
                return true;
            }
        }
    }
    false
}

/// Queries the active power profile (`"power-saver"`, `"balanced"`, `"performance"`) over D-Bus.
pub async fn get_power_profile_dbus() -> Option<String> {
    let conn = system_bus().await.ok()?;
    if let Ok(p) = PowerProfilesProxy::new(&conn).await {
        if let Ok(prof) = p.active_profile().await {
            if !prof.is_empty() {
                return Some(prof);
            }
        }
    }
    let builder = PowerProfilesProxy::builder(&conn)
        .destination("net.hadess.PowerProfiles")
        .ok()?
        .path("/net/hadess/PowerProfiles")
        .ok()?;
    let p = builder.build().await.ok()?;
    p.active_profile().await.ok().filter(|s| !s.is_empty())
}

/// Dispatches a boolean setter on `org.rageos.Theme` using the shared session D-Bus worker.
pub fn push_theme_bool(method: &'static str, value: bool) {
    let _ = session_worker_tx().send(SessionDbusJob::ThemeBool(method, value));
}

/// Dispatches a `u8` setter on `org.rageos.Theme` using the shared session D-Bus worker.
pub fn push_theme_u8(method: &'static str, value: u8) {
    let _ = session_worker_tx().send(SessionDbusJob::ThemeU8(method, value));
}

/// Dispatches a `u16` setter on `org.rageos.Theme` using the shared session D-Bus worker.
pub fn push_theme_u16(method: &'static str, value: u16) {
    let _ = session_worker_tx().send(SessionDbusJob::ThemeU16(method, value));
}

/// Dispatches a string setter on `org.rageos.Theme` using the shared session D-Bus worker.
pub fn push_theme_str(method: &'static str, value: impl Into<String>) {
    let _ = session_worker_tx().send(SessionDbusJob::ThemeStr(method, value.into()));
}

/// Dispatches `org.rageos.Shell.SetDisplayMode` via the shared session D-Bus worker.
pub fn call_shell_display_mode(width: i32, height: i32) {
    let _ = session_worker_tx().send(SessionDbusJob::ShellDisplayMode(width, height));
}

/// Dispatches `org.rageos.Shell.ShowWifiPasswordModal` via the shared session D-Bus worker.
pub fn show_shell_wifi_password_modal(ssid: impl Into<String>, security: impl Into<String>) {
    let _ = session_worker_tx().send(SessionDbusJob::ShellWifiModal(ssid.into(), security.into()));
}

/// Toggles Wi-Fi radio asynchronously on the shared system D-Bus worker.
pub fn dispatch_wifi_enabled(enabled: bool) {
    let _ = system_worker_tx().send(SystemDbusJob::WifiEnabled(enabled));
}

/// Toggles Bluetooth adapter power asynchronously on the shared system D-Bus worker.
pub fn dispatch_bluetooth_powered(powered: bool) {
    let _ = system_worker_tx().send(SystemDbusJob::BluetoothPowered(powered));
}

/// Toggles Bluetooth adapter discoverability asynchronously on the shared system D-Bus worker.
pub fn dispatch_bluetooth_discoverable(discoverable: bool) {
    let _ = system_worker_tx().send(SystemDbusJob::BluetoothDiscoverable(discoverable));
}

/// Sets the system power profile asynchronously via D-Bus on the shared system D-Bus worker.
pub fn dispatch_power_profile(profile: impl Into<String>) {
    let _ = system_worker_tx().send(SystemDbusJob::PowerProfile(profile.into()));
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

/// Notifies `rage-compositor` (`org.rageos.Shell.RefreshApps`) via the shared session D-Bus worker
/// so newly installed or removed applications appear immediately in App Launcher and Dock without rebooting.
pub fn notify_shell_refresh_apps() {
    let _ = session_worker_tx().send(SessionDbusJob::ShellRefreshApps);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothDeviceInfo {
    pub address: String,
    pub name: String,
    pub connected: bool,
    pub paired: bool,
    pub object_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetworkInfo {
    pub ssid: String,
    pub signal: u8,
    pub security: String,
    pub active: bool,
    pub saved: bool,
}

/// Decodes NetworkManager AP security bitflags into a concise display string.
pub fn decode_nm_security_flags(flags: u32, wpa_flags: u32, rsn_flags: u32) -> String {
    if rsn_flags != 0 {
        "WPA2/WPA3".to_string()
    } else if wpa_flags != 0 {
        "WPA".to_string()
    } else if (flags & 0x1) != 0 {
        "WEP".to_string()
    } else {
        String::new()
    }
}

/// Deduplicates Wi-Fi networks by SSID (preferring active and stronger APs) and sorts active-first.
pub fn dedupe_and_sort_wifi_networks(entries: Vec<WifiNetworkInfo>) -> Vec<WifiNetworkInfo> {
    let mut by_ssid: HashMap<String, WifiNetworkInfo> = HashMap::new();
    for entry in entries {
        if entry.ssid.is_empty() {
            continue;
        }
        match by_ssid.get_mut(&entry.ssid) {
            Some(existing) => {
                let replace = (entry.active && !existing.active)
                    || (entry.active == existing.active && entry.signal > existing.signal);
                let saved = existing.saved || entry.saved;
                if replace {
                    *existing = entry;
                }
                existing.saved = saved;
            }
            None => {
                by_ssid.insert(entry.ssid.clone(), entry);
            }
        }
    }
    let mut nets: Vec<WifiNetworkInfo> = by_ssid.into_values().collect();
    nets.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    nets
}

type ManagedObjectsMap =
    HashMap<zbus::zvariant::OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

/// Queries paired/discovered Bluetooth devices directly from BlueZ (`org.bluez`).
pub async fn list_bluetooth_devices_dbus() -> Result<Vec<BluetoothDeviceInfo>> {
    let conn = system_bus().await?;
    let reply = conn
        .call_method(
            Some("org.bluez"),
            "/",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .await?;
    let objects: ManagedObjectsMap = reply.body().deserialize()?;
    let mut devices = Vec::new();
    for (path, ifaces) in objects {
        let Some(props) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let address = props
            .get("Address")
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .trim()
            .to_string();
        if address.is_empty() {
            continue;
        }
        let name = props
            .get("Name")
            .or_else(|| props.get("Alias"))
            .and_then(|v| <&str>::try_from(v).ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Bluetooth Device")
            .to_string();
        let connected = props
            .get("Connected")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        let paired = props
            .get("Paired")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        devices.push(BluetoothDeviceInfo {
            address,
            name,
            connected,
            paired,
            object_path: path.as_str().to_string(),
        });
    }
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(devices)
}

/// Connects or disconnects a Bluetooth device by MAC address via `org.bluez.Device1`.
pub async fn set_bluetooth_connected_dbus(address: &str, connect: bool) -> Result<()> {
    let conn = system_bus().await?;
    let obj_path = list_bluetooth_devices_dbus()
        .await?
        .into_iter()
        .find(|d| d.address.eq_ignore_ascii_case(address))
        .map(|d| d.object_path)
        .unwrap_or_else(|| format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")));
    let method = if connect { "Connect" } else { "Disconnect" };
    conn.call_method(
        Some("org.bluez"),
        obj_path.as_str(),
        Some("org.bluez.Device1"),
        method,
        &(),
    )
    .await?;
    Ok(())
}

async fn nm_saved_wifi_connections(conn: &Connection) -> HashMap<String, String> {
    let mut saved = HashMap::new();
    let Ok(reply) = conn
        .call_method(
            Some("org.freedesktop.NetworkManager"),
            "/org/freedesktop/NetworkManager/Settings",
            Some("org.freedesktop.NetworkManager.Settings"),
            "ListConnections",
            &(),
        )
        .await
    else {
        return saved;
    };
    let Ok(paths) = reply.body().deserialize::<Vec<zbus::zvariant::OwnedObjectPath>>() else {
        return saved;
    };
    for path in paths {
        let Ok(settings_reply) = conn
            .call_method(
                Some("org.freedesktop.NetworkManager"),
                path.as_str(),
                Some("org.freedesktop.NetworkManager.Settings.Connection"),
                "GetSettings",
                &(),
            )
            .await
        else {
            continue;
        };
        let Ok(settings) = settings_reply
            .body()
            .deserialize::<HashMap<String, HashMap<String, OwnedValue>>>()
        else {
            continue;
        };
        if let Some(wifi) = settings.get("802-11-wireless") {
            if let Some(ssid_val) = wifi.get("ssid") {
                if let Ok(bytes) = Vec::<u8>::try_from(ssid_val.clone()) {
                    let ssid = String::from_utf8_lossy(&bytes).into_owned();
                    if !ssid.is_empty() {
                        saved.entry(ssid).or_insert_with(|| path.as_str().to_string());
                    }
                }
            }
        }
    }
    saved
}

async fn nm_wifi_device_paths(conn: &Connection) -> Result<Vec<zbus::zvariant::OwnedObjectPath>> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.NetworkManager"),
            "/org/freedesktop/NetworkManager",
            Some("org.freedesktop.NetworkManager"),
            "GetDevices",
            &(),
        )
        .await?;
    let all_devices: Vec<zbus::zvariant::OwnedObjectPath> = reply.body().deserialize()?;
    let mut wifi_devs = Vec::new();
    for dev in all_devices {
        let Ok(proxy) = zbus::Proxy::new(
            conn,
            "org.freedesktop.NetworkManager",
            dev.as_str(),
            "org.freedesktop.NetworkManager.Device",
        )
        .await
        else {
            continue;
        };
        if let Ok(dev_type) = proxy.get_property::<u32>("DeviceType").await {
            if dev_type == 2 {
                wifi_devs.push(dev);
            }
        }
    }
    Ok(wifi_devs)
}

/// Scans available Wi-Fi networks directly via NetworkManager D-Bus properties & access points.
pub async fn scan_wifi_networks_dbus() -> Result<(bool, Vec<WifiNetworkInfo>)> {
    let conn = system_bus().await?;
    let nm = NetworkManagerProxy::new(&conn).await?;
    let enabled = nm.wireless_enabled().await.unwrap_or(false);
    let saved_map = nm_saved_wifi_connections(&conn).await;
    let wifi_devs = nm_wifi_device_paths(&conn).await?;

    let mut raw_entries = Vec::new();
    for dev in wifi_devs {
        let Ok(w_proxy) = zbus::Proxy::new(
            &conn,
            "org.freedesktop.NetworkManager",
            dev.as_str(),
            "org.freedesktop.NetworkManager.Device.Wireless",
        )
        .await
        else {
            continue;
        };
        let active_ap = w_proxy
            .get_property::<zbus::zvariant::OwnedObjectPath>("ActiveAccessPoint")
            .await
            .ok();
        let aps_reply = match w_proxy.call_method("GetAllAccessPoints", &()).await {
            Ok(r) => r,
            Err(_) => w_proxy.call_method("GetAccessPoints", &()).await?,
        };
        let aps: Vec<zbus::zvariant::OwnedObjectPath> = aps_reply.body().deserialize()?;
        for ap_path in aps {
            let Ok(prop_reply) = conn
                .call_method(
                    Some("org.freedesktop.NetworkManager"),
                    ap_path.as_str(),
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &("org.freedesktop.NetworkManager.AccessPoint",),
                )
                .await
            else {
                continue;
            };
            let Ok(props) = prop_reply
                .body()
                .deserialize::<HashMap<String, OwnedValue>>()
            else {
                continue;
            };
            let ssid = props
                .get("Ssid")
                .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            if ssid.is_empty() {
                continue;
            }
            let signal = props
                .get("Strength")
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(0);
            let flags = props
                .get("Flags")
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let wpa_flags = props
                .get("WpaFlags")
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let rsn_flags = props
                .get("RsnFlags")
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let active = active_ap
                .as_ref()
                .is_some_and(|a| a.as_str() == ap_path.as_str());
            let saved = saved_map.contains_key(&ssid);
            raw_entries.push(WifiNetworkInfo {
                ssid,
                signal,
                security: decode_nm_security_flags(flags, wpa_flags, rsn_flags),
                active,
                saved,
            });
        }
    }

    Ok((enabled, dedupe_and_sort_wifi_networks(raw_entries)))
}

async fn try_connect_wifi_nm_dbus(
    ssid: &str,
    password: Option<&str>,
    saved: bool,
) -> std::result::Result<(), String> {
    let conn = system_bus().await.map_err(|e| e.to_string())?;
    let devs = nm_wifi_device_paths(&conn).await.map_err(|e| e.to_string())?;
    let Some(dev_path) = devs.into_iter().next() else {
        return Err("No Wi-Fi device found".to_string());
    };

    if saved && password.is_none() {
        let saved_map = nm_saved_wifi_connections(&conn).await;
        if let Some(conn_path_str) = saved_map.get(ssid) {
            let conn_obj = zbus::zvariant::ObjectPath::try_from(conn_path_str.as_str())
                .map_err(|e| e.to_string())?;
            let root_obj = zbus::zvariant::ObjectPath::from_static_str_unchecked("/");
            conn.call_method(
                Some("org.freedesktop.NetworkManager"),
                "/org/freedesktop/NetworkManager",
                Some("org.freedesktop.NetworkManager"),
                "ActivateConnection",
                &(conn_obj, dev_path.as_ref(), root_obj),
            )
            .await
            .map_err(|e| e.to_string())?;
            return Ok(());
        }
    }

    // Find matching AP object path if present so NM chooses the exact BSS/security automatically.
    let mut specific_ap = zbus::zvariant::OwnedObjectPath::from(
        zbus::zvariant::ObjectPath::from_static_str_unchecked("/"),
    );
    if let Ok(w_proxy) = zbus::Proxy::new(
        &conn,
        "org.freedesktop.NetworkManager",
        dev_path.as_str(),
        "org.freedesktop.NetworkManager.Device.Wireless",
    )
    .await
    {
        if let Ok(aps_reply) = w_proxy.call_method("GetAllAccessPoints", &()).await {
            if let Ok(aps) = aps_reply
                .body()
                .deserialize::<Vec<zbus::zvariant::OwnedObjectPath>>()
            {
                for ap in aps {
                    if let Ok(prop_reply) = conn
                        .call_method(
                            Some("org.freedesktop.NetworkManager"),
                            ap.as_str(),
                            Some("org.freedesktop.DBus.Properties"),
                            "Get",
                            &("org.freedesktop.NetworkManager.AccessPoint", "Ssid"),
                        )
                        .await
                    {
                        if let Ok(val) = prop_reply.body().deserialize::<OwnedValue>() {
                            if let Ok(bytes) = Vec::<u8>::try_from(val) {
                                if String::from_utf8_lossy(&bytes) == ssid {
                                    specific_ap = ap;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let mut conn_sec: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    conn_sec.insert("id", zbus::zvariant::Value::from(ssid));
    conn_sec.insert("type", zbus::zvariant::Value::from("802-11-wireless"));

    let mut wifi_sec: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    wifi_sec.insert(
        "ssid",
        zbus::zvariant::Value::from(ssid.as_bytes().to_vec()),
    );
    wifi_sec.insert("mode", zbus::zvariant::Value::from("infrastructure"));

    let mut settings: HashMap<&str, HashMap<&str, zbus::zvariant::Value<'_>>> = HashMap::new();
    settings.insert("connection", conn_sec);
    settings.insert("802-11-wireless", wifi_sec);

    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        let mut sec_sec: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
        sec_sec.insert("key-mgmt", zbus::zvariant::Value::from("wpa-psk"));
        sec_sec.insert("psk", zbus::zvariant::Value::from(pw));
        settings.insert("802-11-wireless-security", sec_sec);
    }

    conn.call_method(
        Some("org.freedesktop.NetworkManager"),
        "/org/freedesktop/NetworkManager",
        Some("org.freedesktop.NetworkManager"),
        "AddAndActivateConnection",
        &(settings, dev_path.as_ref(), specific_ap.as_ref()),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Connects to a Wi-Fi network via NetworkManager D-Bus, falling back to `nmcli` only if D-Bus fails.
pub async fn connect_wifi_network_dbus(
    ssid: &str,
    password: Option<&str>,
    saved: bool,
) -> std::result::Result<(), String> {
    if let Ok(()) = try_connect_wifi_nm_dbus(ssid, password, saved).await {
        return Ok(());
    }
    let out = if saved && password.is_none() {
        std::process::Command::new("nmcli")
            .args(["connection", "up", ssid])
            .output()
    } else if let Some(pw) = password.filter(|p| !p.is_empty()) {
        std::process::Command::new("nmcli")
            .args(["dev", "wifi", "connect", ssid, "password", pw])
            .output()
    } else {
        std::process::Command::new("nmcli")
            .args(["dev", "wifi", "connect", ssid])
            .output()
    };
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let msg = if !stderr.is_empty() { stderr } else { stdout };
            Err(if msg.is_empty() {
                "Wi-Fi connection failed".to_string()
            } else {
                msg
            })
        }
        Err(e) => Err(e.to_string()),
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

    #[test]
    fn decodes_nm_security_flags_consistently() {
        assert_eq!(decode_nm_security_flags(0, 0, 0x100), "WPA2/WPA3");
        assert_eq!(decode_nm_security_flags(0, 0x100, 0), "WPA");
        assert_eq!(decode_nm_security_flags(0x1, 0, 0), "WEP");
        assert_eq!(decode_nm_security_flags(0, 0, 0), "");
    }

    #[test]
    fn dedupes_and_sorts_wifi_networks_active_then_signal() {
        let res = dedupe_and_sort_wifi_networks(vec![
            WifiNetworkInfo {
                ssid: "Office".into(),
                signal: 40,
                security: "WPA2/WPA3".into(),
                active: false,
                saved: false,
            },
            WifiNetworkInfo {
                ssid: "Office".into(),
                signal: 85,
                security: "WPA2/WPA3".into(),
                active: true,
                saved: true,
            },
            WifiNetworkInfo {
                ssid: "Cafe".into(),
                signal: 95,
                security: "".into(),
                active: false,
                saved: false,
            },
            WifiNetworkInfo {
                ssid: "".into(),
                signal: 99,
                security: "".into(),
                active: false,
                saved: false,
            },
        ]);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].ssid, "Office");
        assert!(res[0].active);
        assert!(res[0].saved);
        assert_eq!(res[0].signal, 85);
        assert_eq!(res[1].ssid, "Cafe");
    }
}
