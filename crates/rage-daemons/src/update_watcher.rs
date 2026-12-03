//! Periodic background Arch Linux update checker and Notification Center dispatcher.

use std::{
    collections::HashMap,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_lite::StreamExt;
use rage_proto::dbus::THEME_SERVICE;
use rage_sys::updates::{check_system_updates, PendingPackageUpdate};
use tracing::warn;
use zbus::{zvariant::Value, Connection};

const CHECK_INITIAL_DELAY: Duration = Duration::from_secs(20);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 3600);

/// Formats summary/body notification strings for a non-empty list of pending updates.
pub fn format_update_notification(pkgs: &[PendingPackageUpdate]) -> Option<(String, String)> {
    if pkgs.is_empty() {
        return None;
    }
    let summary = format!("{} System Update{} Available", pkgs.len(), if pkgs.len() == 1 { "" } else { "s" });
    let preview: Vec<&str> = pkgs.iter().take(3).map(|p| p.name.as_str()).collect();
    let suffix = if pkgs.len() > 3 {
        format!(", +{} more", pkgs.len() - 3)
    } else {
        String::new()
    };
    let body = format!("Ready to update: {}{}", preview.join(", "), suffix);
    Some((summary, body))
}

/// Spawns periodic background `checkupdates` polling and launches `rage-settings` when the user clicks `"Open"`.
pub fn spawn_update_watcher(conn: Connection) {
    let tracked_id = Arc::new(Mutex::new(0u32));
    let conn_poll = conn.clone();
    let tracked_poll = tracked_id.clone();

    // Action listener for clicking "Open" on update notifications
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let proxy = zbus::Proxy::new(
                &conn,
                THEME_SERVICE,
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
            )
            .await?;
            let mut stream = proxy.receive_signal("ActionInvoked").await?;
            while let Some(msg) = stream.next().await {
                if let Ok((id, key)) = msg.body().deserialize::<(u32, String)>() {
                    let expected = *tracked_poll.lock().expect("update notif lock");
                    if id == expected
                        && key == "open_updates"
                        && Command::new("rage-store").arg("--updates").spawn().is_err()
                    {
                        let _ = Command::new("rage-settings").arg("--software-update").spawn();
                    }
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });

    // Periodic checkupdates runner
    std::thread::spawn(move || {
        rage_sys::scheduler::apply_background_priority_current_thread();
        std::thread::sleep(CHECK_INITIAL_DELAY);
        let mut last_signature = String::new();
        loop {
            if let Ok(updates) = check_system_updates() {
                if let Some((summary, body)) = format_update_notification(&updates) {
                    let signature: String = updates
                        .iter()
                        .map(|u| format!("{}:{}", u.name, u.new_version))
                        .collect::<Vec<_>>()
                        .join(";");
                    if signature != last_signature {
                        last_signature = signature;
                        let conn_ref = &conn_poll;
                        let replaces_id = *tracked_id.lock().expect("update notif lock");
                        if let Ok(reply) = futures_lite::future::block_on(async {
                            let hints: HashMap<&str, Value<'_>> = HashMap::new();
                            let actions: Vec<&str> = vec!["open_updates", "Open"];
                            conn_ref
                                .call_method(
                                    Some(THEME_SERVICE),
                                    "/org/freedesktop/Notifications",
                                    Some("org.freedesktop.Notifications"),
                                    "Notify",
                                    &(
                                        "rage-settings",
                                        replaces_id,
                                        "rage-settings",
                                        summary,
                                        body,
                                        actions,
                                        hints,
                                        0_i32,
                                    ),
                                )
                                .await
                        }) {
                            if let Ok(id) = reply.body().deserialize::<u32>() {
                                *tracked_id.lock().expect("update notif lock") = id;
                            }
                        } else {
                            warn!("Failed to publish background update notification");
                        }
                    }
                } else {
                    last_signature.clear();
                }
            }
            std::thread::sleep(CHECK_INTERVAL);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_update_notification_preview_with_overflow() {
        let pkgs = vec![
            PendingPackageUpdate {
                name: "linux".into(),
                old_version: "6.12.1-1".into(),
                new_version: "6.12.2-1".into(),
            },
            PendingPackageUpdate {
                name: "mesa".into(),
                old_version: "24.3.0-1".into(),
                new_version: "24.3.1-1".into(),
            },
            PendingPackageUpdate {
                name: "wayland".into(),
                old_version: "1.23.0-1".into(),
                new_version: "1.23.1-1".into(),
            },
            PendingPackageUpdate {
                name: "rage-compositor".into(),
                old_version: "0.1.0-1".into(),
                new_version: "0.1.0-2".into(),
            },
        ];
        let (summary, body) = format_update_notification(&pkgs).expect("summary");
        assert_eq!(summary, "4 System Updates Available");
        assert!(body.contains("linux, mesa, wayland, +1 more"));
        assert!(format_update_notification(&[]).is_none());
    }
}
