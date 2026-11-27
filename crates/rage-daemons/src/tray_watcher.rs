//! StatusNotifierWatcher (`org.kde.StatusNotifierWatcher`) D-Bus service for system tray icons.

use std::sync::Mutex;

use zbus::{interface, message::Header, object_server::SignalEmitter};

#[derive(Default)]
pub struct StatusNotifierWatcher {
    items: Mutex<Vec<String>>,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl StatusNotifierWatcher {
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let normalized = if service.starts_with('/') {
            if let Some(sender) = header.sender() {
                format!("{sender}{service}")
            } else {
                service
            }
        } else {
            service
        };
        {
            let mut guard = self.items.lock().expect("tray mutex");
            if !guard.contains(&normalized) {
                guard.push(normalized.clone());
            }
        }
        Self::status_notifier_item_registered(&ctxt, &normalized).await?;
        Ok(())
    }

    fn register_status_notifier_host(&self, _service: String) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().expect("tray mutex").clone()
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
}
