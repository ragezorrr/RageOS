//! Background OS/D-Bus/audio/backlight workers and async launcher helpers for `ShellState`.

use std::{
    process::Command,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

use rage_sys::{
    audio::{set_sink_mute, set_sink_volume},
    dbus_clients::{scan_wifi_networks_dbus, system_bus, NetworkManagerProxy},
    system_info::{
        read_battery_info, read_network_bar_status, set_backlight_ratio, BacklightDevice,
        BatteryInfo, NetworkBarStatus,
    },
};

use super::{WakeSignal, WifiNetworkEntry};

pub(super) fn spawn_power_watcher(initial: BatteryInfo, wake: WakeSignal) -> mpsc::Receiver<BatteryInfo> {
    let (tx, rx) = mpsc::channel();
    if cfg!(test) {
        return rx;
    }
    let last_sent = Arc::new(Mutex::new(initial));
    let push_if_changed =
        move |tx: &mpsc::Sender<BatteryInfo>, last: &Mutex<BatteryInfo>, wake: &WakeSignal| {
            let cur = read_battery_info();
            if let Ok(mut guard) = last.lock() {
                if *guard != cur {
                    *guard = cur.clone();
                    if tx.send(cur).is_ok() {
                        wake.notify();
                    }
                }
            }
        };

    let tx_dbus = tx.clone();
    let last_dbus = Arc::clone(&last_sent);
    let wake_dbus = wake.clone();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = system_bus().await?;
            let proxy = zbus::Proxy::new(
                &conn,
                "org.freedesktop.UPower",
                "/org/freedesktop/UPower/devices/DisplayDevice",
                "org.freedesktop.DBus.Properties",
            )
            .await?;
            let mut stream = proxy.receive_signal("PropertiesChanged").await?;
            push_if_changed(&tx_dbus, &last_dbus, &wake_dbus);
            use futures_lite::StreamExt;
            while stream.next().await.is_some() {
                push_if_changed(&tx_dbus, &last_dbus, &wake_dbus);
            }
            Ok::<(), zbus::Error>(())
        });
    });

    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(2));
        let cur = read_battery_info();
        if let Ok(mut guard) = last_sent.lock() {
            if *guard != cur {
                *guard = cur.clone();
                if tx.send(cur).is_err() {
                    break;
                }
                wake.notify();
            }
        }
    });
    rx
}

pub(super) fn spawn_network_watcher(
    initial: NetworkBarStatus,
    wake: WakeSignal,
) -> mpsc::Receiver<NetworkBarStatus> {
    let (tx, rx) = mpsc::channel();
    if cfg!(test) {
        return rx;
    }
    let mut last_sent = initial;
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(2));
        let cur = read_network_bar_status();
        if cur != last_sent {
            last_sent = cur;
            if tx.send(cur).is_err() {
                break;
            }
            wake.notify();
        }
    });
    rx
}

pub(super) fn unescape_nmcli_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn parse_nmcli_wifi_list(
    raw: &str,
    saved: &std::collections::HashSet<String>,
) -> Vec<WifiNetworkEntry> {
    let mut by_ssid: std::collections::HashMap<String, WifiNetworkEntry> =
        std::collections::HashMap::new();
    for line in raw.lines() {
        let mut parts = line.splitn(4, ':');
        let active = parts.next().is_some_and(|s| s.trim() == "yes");
        let signal = parts
            .next()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .unwrap_or(0);
        let security = parts.next().unwrap_or("").trim().to_string();
        let ssid_raw = parts.next().unwrap_or("").trim();
        let ssid = unescape_nmcli_field(ssid_raw);
        if ssid.is_empty() {
            continue;
        }
        let is_saved = saved.contains(&ssid);
        let entry = WifiNetworkEntry {
            active,
            ssid: ssid.clone(),
            signal,
            security,
            saved: is_saved,
        };
        match by_ssid.get_mut(&ssid) {
            Some(existing) => {
                if (entry.active && !existing.active)
                    || (entry.active == existing.active && entry.signal > existing.signal)
                {
                    *existing = entry;
                }
            }
            None => {
                by_ssid.insert(ssid, entry);
            }
        }
    }
    let mut nets: Vec<WifiNetworkEntry> = by_ssid.into_values().collect();
    nets.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    nets.truncate(8);
    nets
}

pub(super) fn scan_wifi_networks_nmcli() -> (Option<bool>, Vec<WifiNetworkEntry>) {
    if let Ok((en, dbus_nets)) = futures_lite::future::block_on(scan_wifi_networks_dbus()) {
        let mut nets: Vec<WifiNetworkEntry> = dbus_nets
            .into_iter()
            .map(|n| WifiNetworkEntry {
                ssid: n.ssid,
                signal: n.signal,
                security: n.security,
                active: n.active,
                saved: n.saved,
            })
            .collect();
        nets.truncate(8);
        return (Some(en), nets);
    }

    let enabled = futures_lite::future::block_on(async {
        let conn = system_bus().await.ok()?;
        let proxy = NetworkManagerProxy::new(&conn).await.ok()?;
        proxy.wireless_enabled().await.ok()
    });
    let mut saved = std::collections::HashSet::new();
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "NAME,TYPE", "connection", "show"])
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((name, ctype)) = line.rsplit_once(':') {
                    if ctype.trim() == "802-11-wireless" {
                        let clean = unescape_nmcli_field(name.trim());
                        if !clean.is_empty() {
                            saved.insert(clean);
                        }
                    }
                }
            }
        }
    }
    let mut nets = Vec::new();
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "ACTIVE,SIGNAL,SECURITY,SSID", "dev", "wifi", "list"])
        .output()
    {
        if out.status.success() {
            nets = parse_nmcli_wifi_list(&String::from_utf8_lossy(&out.stdout), &saved);
        }
    }
    (enabled, nets)
}

pub(super) fn spawn_volume_worker() -> mpsc::Sender<(f32, Option<bool>)> {
    let (tx, rx) = mpsc::channel::<(f32, Option<bool>)>();
    if !cfg!(test) {
        std::thread::spawn(move || {
            while let Ok(mut latest) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    if latest.1.is_some() && newer.1.is_none() {
                        latest = (newer.0, latest.1);
                    } else {
                        latest = newer;
                    }
                }
                if let Some(mute) = latest.1 {
                    let _ = set_sink_mute(mute);
                    if !mute {
                        let _ = set_sink_volume(latest.0);
                    }
                } else {
                    let _ = set_sink_volume(latest.0);
                }
            }
        });
    }
    tx
}

pub(super) fn spawn_backlight_worker() -> mpsc::Sender<(BacklightDevice, f32)> {
    let (tx, rx) = mpsc::channel::<(BacklightDevice, f32)>();
    if !cfg!(test) {
        std::thread::spawn(move || {
            while let Ok(mut latest) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    latest = newer;
                }
                let _ = set_backlight_ratio(&latest.0, latest.1);
            }
        });
    }
    tx
}

static XWAYLAND_DISPLAY_NUM: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(-1);

pub fn set_worker_xwayland_display(display: Option<u32>) {
    let val = display.map(|d| d as i32).unwrap_or(-1);
    XWAYLAND_DISPLAY_NUM.store(val, std::sync::atomic::Ordering::Relaxed);
}

pub fn spawn_app_command(exec: &str, wayland_socket: &str) {
    let mut parts = exec.split_whitespace();
    let Some(cmd) = parts.next() else {
        return;
    };
    let args: Vec<String> = parts.map(str::to_string).collect();
    spawn_app_with_args(cmd, &args, wayland_socket);
}

/// Spawns a desktop application asynchronously off the compositor main thread (passing explicit arguments).
pub fn spawn_app_with_args(cmd: &str, args: &[String], wayland_socket: &str) {
    let cmd = cmd.to_string();
    let args: Vec<String> = args.to_vec();
    let wayland_socket = wayland_socket.to_string();
    let xdisp = XWAYLAND_DISPLAY_NUM.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(move || {
        let result = rage_sys::scheduler::spawn_scoped_or_direct(
            rage_sys::scheduler::CgroupSlice::App,
            &cmd,
            &args,
            |command| {
                command.env("WAYLAND_DISPLAY", &wayland_socket);
                if xdisp >= 0 {
                    command.env("DISPLAY", format!(":{xdisp}"));
                }
                rage_sys::scheduler::configure_child_normal_priority(command);
            },
        );
        match result {
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(err) => {
                tracing::warn!(%cmd, ?args, ?err, "Failed to launch application from shell");
            }
        }
    });
}


