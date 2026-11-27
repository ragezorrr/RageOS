//! FreeDesktop desktop notification daemon (`org.freedesktop.Notifications`).

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU32, Ordering},
        Mutex,
    },
};

use tracing::info;
use zbus::{interface, object_server::SignalEmitter, zvariant::OwnedValue};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationItem {
    pub id: u32,
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<String>,
}

#[derive(Default)]
pub struct NotificationsService {
    next_id: AtomicU32,
    items: Mutex<Vec<NotificationItem>>,
}

impl NotificationsService {
    /// Stores or replaces an active notification item and returns its assigned notification ID.
    pub fn push_item(
        &self,
        replaces_id: u32,
        app_name: String,
        summary: String,
        body: String,
        actions: Vec<String>,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        };
        let mut guard = self.items.lock().expect("notifications mutex");
        if let Some(existing) = guard.iter_mut().find(|n| n.id == id) {
            existing.app_name = app_name;
            existing.summary = summary;
            existing.body = body;
            existing.actions = actions;
        } else {
            guard.push(NotificationItem {
                id,
                app_name,
                summary,
                body,
                actions,
            });
            if guard.len() > 32 {
                guard.remove(0);
            }
        }
        id
    }

    pub fn remove_item(&self, id: u32) -> bool {
        let mut guard = self.items.lock().expect("notifications mutex");
        let before = guard.len();
        guard.retain(|n| n.id != id);
        guard.len() != before
    }

    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.items.lock().expect("notifications mutex").len()
    }
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsService {
    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".into(), "actions".into(), "persistence".into()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "RageOS Notifications".into(),
            "RageOS".into(),
            "0.1.0".into(),
            "1.2".into(),
        )
    }

    fn get_notifications(&self) -> Vec<(u32, String, String, String, Vec<String>)> {
        self.items
            .lock()
            .expect("notifications mutex")
            .iter()
            .map(|n| {
                (
                    n.id,
                    n.app_name.clone(),
                    n.summary.clone(),
                    n.body.clone(),
                    n.actions.clone(),
                )
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        _expire_timeout: i32,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> u32 {
        info!(%app_name, %summary, "Desktop notification received");
        let id = self.push_item(
            replaces_id,
            app_name.clone(),
            summary.clone(),
            body.clone(),
            actions.clone(),
        );
        let _ = Self::notification_pushed(&ctxt, id, &app_name, &summary, &body, &actions).await;
        id
    }

    async fn close_notification(
        &self,
        id: u32,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.remove_item(id);
        Self::notification_closed(&ctxt, id, 3).await?;
        Ok(())
    }

    async fn invoke_action(
        &self,
        id: u32,
        action_key: String,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.remove_item(id);
        Self::action_invoked(&ctxt, id, &action_key).await?;
        Self::notification_closed(&ctxt, id, 2).await?;
        Ok(())
    }

    #[zbus(signal)]
    async fn notification_pushed(
        ctxt: &SignalEmitter<'_>,
        id: u32,
        app_name: &str,
        summary: &str,
        body: &str,
        actions: &[String],
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_closed(
        ctxt: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        ctxt: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_replaces_and_removes_notifications_with_actions() {
        let svc = NotificationsService::default();
        let id1 = svc.push_item(
            0,
            "System".into(),
            "Battery low".into(),
            "15%".into(),
            vec!["open".into(), "Settings".into()],
        );
        let id2 = svc.push_item(
            id1,
            "System".into(),
            "Battery charging".into(),
            "18%".into(),
            vec![],
        );
        assert_eq!(id1, id2);
        assert_eq!(svc.active_count(), 1);
        assert!(svc.remove_item(id1));
        assert_eq!(svc.active_count(), 0);
    }
}
