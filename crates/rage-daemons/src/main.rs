//! RageOS background system daemons:
//! - `org.rageos.Theme` settings persistence and live theme signals
//! - `org.freedesktop.Notifications` desktop notification daemon
//! - `org.kde.StatusNotifierWatcher` system tray registry

mod notifications;
mod polkit_agent;
mod portal;
mod theme_service;
mod tray_watcher;
mod update_watcher;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use rage_proto::dbus::{POLKIT_PATH, THEME_PATH, THEME_SERVICE};
use tracing::{info, warn};
use zbus::connection::Builder;

use notifications::NotificationsService;
use polkit_agent::{PolkitBridge, PolkitUiBridge};
use portal::{PortalFileChooser, PortalScreenCast, PortalScreenshot, PortalSettings, PORTAL_PATH};
use theme_service::{load_or_default_theme, ThemeService};
use tray_watcher::StatusNotifierWatcher;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    info!("Starting RageOS background daemons");

    futures_lite::future::block_on(async {
        let theme = load_or_default_theme();
        let initial_theme = theme.clone();
        let theme_service = ThemeService::new(theme);
        let shared_theme = theme_service.shared_theme();
        let theme_conn_slot = theme_service.conn_slot();
        let portal_conn_slot = Arc::new(Mutex::new(None));
        let polkit_bridge = Arc::new(PolkitBridge::default());
        let watcher = StatusNotifierWatcher::default();
        let tray_items = watcher.items_handle();
        let conn = Builder::session()?
            .name(THEME_SERVICE)?
            .serve_at(THEME_PATH, theme_service)?
            .serve_at(POLKIT_PATH, PolkitUiBridge::new(polkit_bridge.clone()))?
            .serve_at("/org/freedesktop/Notifications", NotificationsService::default())?
            .serve_at("/StatusNotifierWatcher", watcher)?
            .serve_at(PORTAL_PATH, PortalSettings::new(shared_theme))?
            .serve_at(PORTAL_PATH, PortalFileChooser::new(portal_conn_slot.clone()))?
            .serve_at(PORTAL_PATH, PortalScreenshot::new(portal_conn_slot.clone()))?
            .serve_at(PORTAL_PATH, PortalScreenCast::new(portal_conn_slot.clone()))?
            .build()
            .await?;

        if let Ok(mut guard) = theme_conn_slot.lock() {
            *guard = Some(conn.clone());
        }
        if let Ok(mut guard) = portal_conn_slot.lock() {
            *guard = Some(conn.clone());
        }
        theme_service::emit_initial_snapshot(&conn, &initial_theme).await;
        polkit_bridge.set_session_conn(conn.clone());
        tray_watcher::spawn_owner_cleanup(conn.clone(), tray_items);
        info!("Registered required D-Bus service: {THEME_SERVICE}");
        polkit_agent::spawn_polkit_agent(polkit_bridge);
        update_watcher::spawn_update_watcher(conn.clone());

        for optional_name in [
            "org.freedesktop.Notifications",
            "org.kde.StatusNotifierWatcher",
            "org.freedesktop.impl.portal.desktop.rageos",
        ] {
            match conn.request_name(optional_name).await {
                Ok(_) => info!(%optional_name, "Registered optional desktop D-Bus service"),
                Err(err) => warn!(
                    %optional_name,
                    ?err,
                    "Optional D-Bus name already owned (nested host session); continuing with org.rageos.Theme"
                ),
            }
        }

        loop {
            async_io::Timer::after(Duration::from_secs(60)).await;
        }
    })
}
