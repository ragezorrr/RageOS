//! StatusNotifierWatcher (`org.kde.StatusNotifierWatcher`) D-Bus service for system tray icons.

use std::sync::{Arc, Mutex};

use zbus::{interface, message::Header, object_server::SignalEmitter};

#[derive(Default)]
pub struct StatusNotifierWatcher {
    items: Arc<Mutex<Vec<(String, String)>>>,
}

impl StatusNotifierWatcher {
    pub fn items_handle(&self) -> Arc<Mutex<Vec<(String, String)>>> {
        self.items.clone()
    }
}

pub fn normalize_notifier_service(service: &str, sender: Option<&str>) -> String {
    if service.starts_with('/') {
        if let Some(s) = sender.filter(|s| !s.is_empty()) {
            return format!("{s}{service}");
        }
    }
    service.to_string()
}

pub fn register_notifier_item(
    items: &Mutex<Vec<(String, String)>>,
    service: String,
    sender: Option<&str>,
) -> Option<String> {
    let normalized = normalize_notifier_service(&service, sender);
    let owner = sender.unwrap_or("").to_string();
    let mut guard = items.lock().expect("tray mutex");
    if guard.iter().any(|(_, existing)| existing == &normalized) {
        return None;
    }
    guard.push((owner, normalized.clone()));
    Some(normalized)
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl StatusNotifierWatcher {
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str().to_string());
        if let Some(normalized) = register_notifier_item(&self.items, service, sender.as_deref()) {
            Self::status_notifier_item_registered(&ctxt, &normalized).await?;
        }
        Ok(())
    }

    fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items
            .lock()
            .expect("tray mutex")
            .iter()
            .map(|(_, id)| id.clone())
            .collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        ctxt: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        ctxt: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
}

/// Removes registered tray items when their D-Bus owner disconnects from the session bus.
pub fn spawn_owner_cleanup(conn: zbus::Connection, items: Arc<Mutex<Vec<(String, String)>>>) {
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
            let mut stream = dbus.receive_name_owner_changed().await?;
            use futures_lite::StreamExt;
            while let Some(sig) = stream.next().await {
                let Ok(args) = sig.args() else {
                    continue;
                };
                if !args.new_owner().is_none() {
                    continue;
                }
                let name = args.name().as_str();
                let old_owner = args.old_owner().as_deref().unwrap_or("");
                let prefix = format!("{name}/");
                let removed: Vec<String> = {
                    let mut guard = items.lock().expect("tray mutex");
                    let mut gone = Vec::new();
                    guard.retain(|(owner, id)| {
                        let matches = owner == name
                            || (!old_owner.is_empty() && owner == old_owner)
                            || id == name
                            || id.starts_with(&prefix);
                        if matches {
                            gone.push(id.clone());
                        }
                        !matches
                    });
                    gone
                };
                if !removed.is_empty() {
                    if let Ok(iface) = conn
                        .object_server()
                        .interface::<_, StatusNotifierWatcher>("/StatusNotifierWatcher")
                        .await
                    {
                        for id in removed {
                            let _ = StatusNotifierWatcher::status_notifier_item_unregistered(
                                iface.signal_emitter(),
                                &id,
                            )
                            .await;
                        }
                    }
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_and_deduplicates_status_notifier_items() {
        let items = Mutex::new(Vec::new());
        assert_eq!(
            register_notifier_item(&items, "/StatusNotifierItem".into(), Some(":1.41")).as_deref(),
            Some(":1.41/StatusNotifierItem")
        );
        assert!(register_notifier_item(
            &items,
            "/StatusNotifierItem".into(),
            Some(":1.41")
        )
        .is_none());
        assert_eq!(
            register_notifier_item(
                &items,
                "org.freedesktop.StatusNotifierItem-10-1".into(),
                Some(":1.45")
            )
            .as_deref(),
            Some("org.freedesktop.StatusNotifierItem-10-1")
        );
        assert_eq!(items.lock().unwrap().len(), 2);
    }
}
