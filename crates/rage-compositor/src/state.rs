use std::{
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

use rage_proto::{
    dbus::{POLKIT_INTERFACE, POLKIT_PATH, SHELL_PATH, SHELL_SERVICE, THEME_PATH, THEME_SERVICE},
    ThemeSnapshot,
};
use rage_theme::{
    AccentPreset, DesktopPrefs, DockStyle, RageTheme, ThemeMode, WindowButtonsSide,
};
use smithay::{
    desktop::{PopupManager, Space, Window},
    input::{pointer::CursorImageStatus, Seat, SeatState},
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::wl_surface::WlSurface,
        DisplayHandle, Resource,
    },
    utils::{Logical, Point},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        output::OutputManagerState,
        selection::{
            data_device::DataDeviceState,
            primary_selection::PrimarySelectionState,
            wlr_data_control::DataControlState,
        },
        session_lock::SessionLockManagerState,
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{decoration::XdgDecorationState, XdgShellState},
        },
        shm::ShmState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
    },
};

use crate::shell::ShellState;

/// Per-client state tracked by the Wayland server.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        tracing::debug!(?client_id, "Wayland client initialized");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        tracing::debug!(?client_id, ?reason, "Wayland client disconnected");
    }
}

/// Global compositor state shared across protocol handlers and backends.
pub struct RageState {
    pub display_handle: DisplayHandle,
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub minimized_windows: Vec<Window>,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    #[allow(dead_code)]
    pub xdg_decoration_state: XdgDecorationState,
    pub wlr_layer_shell_state: WlrLayerShellState,
    #[allow(dead_code)]
    pub fractional_scale_manager_state: FractionalScaleManagerState,
    #[allow(dead_code)]
    pub viewporter_state: ViewporterState,
    pub xdg_activation_state: XdgActivationState,
    pub primary_selection_state: PrimarySelectionState,
    #[allow(dead_code)]
    pub cursor_shape_manager_state: CursorShapeManagerState,
    #[allow(dead_code)]
    pub idle_inhibit_manager_state: IdleInhibitManagerState,
    pub idle_inhibitors: Vec<WlSurface>,
    pub last_input_at: Instant,
    pub keyboard_layout_idx: usize,
    pub window_open_anims: Vec<(Window, Point<i32, Logical>, Instant)>,
    pub session_lock_manager_state: SessionLockManagerState,
    pub session_locked: bool,
    pub shm_state: ShmState,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub data_control_state: DataControlState,
    pub seat: Seat<Self>,
    pub pointer_location: Point<f64, Logical>,
    pub shell_pointer_capture: bool,
    pub cursor_status: CursorImageStatus,
    pub theme: RageTheme,
    pub shell: ShellState,
    pub should_exit: bool,
    pub surface_committed: bool,
    pub greeter_child: Option<std::process::Child>,
    pub fullscreen_window: Option<(Window, Point<i32, Logical>, smithay::utils::Size<i32, Logical>)>,
    pub pre_maximize_geom: std::collections::HashMap<u32, (Point<i32, Logical>, smithay::utils::Size<i32, Logical>)>,
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState,
    pub xwm: Option<smithay::xwayland::X11Wm>,
    pub xwayland_display: Option<u32>,
    pub xwayland_loop_handle: Option<calloop::LoopHandle<'static, Self>>,
    theme_rx: mpsc::Receiver<ThemeSnapshot>,
    notif_rx: mpsc::Receiver<NotificationEvent>,
    tray_rx: mpsc::Receiver<Vec<String>>,
    screenshot_rx: mpsc::Receiver<(String, mpsc::Sender<bool>)>,
    display_mode_rx: mpsc::Receiver<(i32, i32)>,
    sleep_lock_rx: mpsc::Receiver<()>,
    pending_screenshot: Option<(String, mpsc::Sender<bool>)>,
    polkit_rx: mpsc::Receiver<PolkitEvent>,
    polkit_result_tx: mpsc::Sender<(String, bool)>,
    polkit_result_rx: mpsc::Receiver<(String, bool)>,
    overlay_focus_taken: bool,
    input_prefs_dirty: bool,
    display_prefs_dirty: bool,
}

#[derive(Debug, Clone)]
pub enum NotificationEvent {
    Pushed {
        id: u32,
        app_name: String,
        summary: String,
        body: String,
        actions: Vec<String>,
    },
    Closed(u32),
}

enum PolkitEvent {
    Prompt {
        cookie: String,
        user: String,
        action_id: String,
        message: String,
    },
    Dismissed(String),
}

impl RageState {
    pub fn new(display_handle: DisplayHandle, seat_name: &str) -> Self {
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let wlr_layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let fractional_scale_manager_state =
            FractionalScaleManagerState::new::<Self>(&display_handle);
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let cursor_shape_manager_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let idle_inhibit_manager_state = IdleInhibitManagerState::new::<Self>(&display_handle);
        let session_lock_manager_state = SessionLockManagerState::new::<Self, _>(&display_handle, |_| true);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let mut seat_state = SeatState::new();
        let seat = seat_state.new_wl_seat(&display_handle, seat_name);
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let data_control_state = DataControlState::new::<Self, _>(
            &display_handle,
            Some(&primary_selection_state),
            |_| true,
        );

        let theme = RageTheme::default();
        let shell = ShellState::new(&theme);
        let dmabuf_state = smithay::wayland::dmabuf::DmabufState::new();
        let xwayland_shell_state =
            smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&display_handle);
        let theme_rx = spawn_theme_sync();
        let notif_rx = spawn_notification_sync();
        let tray_rx = spawn_tray_sync();
        let (screenshot_rx, display_mode_rx) = spawn_shell_dbus_service();
        let sleep_lock_rx = spawn_logind_sleep_lock_watcher();
        let polkit_rx = spawn_polkit_sync();
        let (polkit_result_tx, polkit_result_rx) = mpsc::channel();

        Self {
            display_handle,
            space: Space::default(),
            popups: PopupManager::default(),
            minimized_windows: Vec::new(),
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            wlr_layer_shell_state,
            fractional_scale_manager_state,
            viewporter_state,
            xdg_activation_state,
            primary_selection_state,
            cursor_shape_manager_state,
            idle_inhibit_manager_state,
            idle_inhibitors: Vec::new(),
            last_input_at: Instant::now(),
            keyboard_layout_idx: 0,
            window_open_anims: Vec::new(),
            session_lock_manager_state,
            session_locked: false,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            data_control_state,
            seat,
            pointer_location: Point::from((0.0, 0.0)),
            shell_pointer_capture: false,
            cursor_status: CursorImageStatus::default_named(),
            theme,
            shell,
            should_exit: false,
            surface_committed: true,
            greeter_child: None,
            fullscreen_window: None,
            pre_maximize_geom: std::collections::HashMap::new(),
            dmabuf_state,
            xwayland_shell_state,
            xwm: None,
            xwayland_display: None,
            xwayland_loop_handle: None,
            theme_rx,
            notif_rx,
            tray_rx,
            screenshot_rx,
            display_mode_rx,
            sleep_lock_rx,
            pending_screenshot: None,
            polkit_rx,
            polkit_result_tx,
            polkit_result_rx,
            overlay_focus_taken: false,
            input_prefs_dirty: true,
            display_prefs_dirty: false,
        }
    }

    pub fn client_state_default() -> Arc<ClientState> {
        Arc::new(ClientState::default())
    }

    /// Polls any pending `org.rageos.Theme` updates from `rage-settings` / `rage-daemons`.
    pub fn poll_theme_sync(&mut self) {
        let mut updated = false;
        while let Ok(snap) = self.theme_rx.try_recv() {
            self.theme.mode = if snap.dark_mode {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            self.theme.accent = AccentPreset::from_index(snap.accent_id);
            self.theme.shell.dock_style = if snap.dock_floating {
                DockStyle::Floating
            } else {
                DockStyle::FullPanel
            };
            self.theme.shell.dock_auto_hide = snap.dock_auto_hide;
            self.shell.dock_auto_hide = snap.dock_auto_hide;
            if snap.dock_icon_size >= 36 {
                self.theme.shell.dock_icon_size = (snap.dock_icon_size as i32).clamp(36, 72);
                self.theme.shell.dock_height = self.theme.shell.dock_icon_size + 32;
            }
            self.theme.shell.buttons_side = if snap.buttons_left {
                WindowButtonsSide::Left
            } else {
                WindowButtonsSide::Right
            };
            self.theme.geometry.colored_window_controls = snap.colored_window_controls;
            if !snap.wallpaper_path.is_empty() {
                self.theme.wallpaper_path = snap.wallpaper_path;
            }
            let prev_input = (
                self.theme.prefs.natural_scroll,
                self.theme.prefs.tap_to_click,
                self.theme.prefs.pointer_speed,
            );
            let prev_scale = self.theme.prefs.display_scale_pct;
            self.theme.prefs = DesktopPrefs {
                show_battery: snap.show_battery,
                show_wifi: snap.show_wifi,
                show_search: snap.show_search,
                clock_24h: snap.clock_24h,
                dnd_enabled: snap.dnd_enabled,
                notif_banners: snap.notif_banners,
                notif_lockscreen: snap.notif_lockscreen,
                night_color: snap.night_color,
                natural_scroll: snap.natural_scroll,
                tap_to_click: snap.tap_to_click,
                pointer_speed: snap.pointer_speed,
                display_scale_pct: snap.display_scale_pct,
            };
            if (snap.natural_scroll, snap.tap_to_click, snap.pointer_speed) != prev_input {
                self.input_prefs_dirty = true;
            }
            if snap.display_scale_pct != prev_scale {
                self.display_prefs_dirty = true;
            }
            updated = true;
        }
        if updated {
            let sz = self.shell.output_size;
            self.shell.sync_theme_and_size(&self.theme, sz);
        }
        while let Ok(ev) = self.notif_rx.try_recv() {
            match ev {
                NotificationEvent::Pushed {
                    id,
                    app_name,
                    summary,
                    body,
                    actions,
                } => {
                    self.shell
                        .push_notification(id, app_name, summary, body, actions);
                }
                NotificationEvent::Closed(id) => {
                    self.shell.dismiss_notification(id);
                }
            }
        }
        let notif_actions = self.shell.take_notif_actions();
        if !notif_actions.is_empty() {
            std::thread::spawn(move || {
                let _ = futures_lite::future::block_on(async {
                    let conn = zbus::Connection::session().await?;
                    for (id, action_key) in notif_actions {
                        if let Some(key) = action_key {
                            let _ = conn
                                .call_method(
                                    Some(THEME_SERVICE),
                                    "/org/freedesktop/Notifications",
                                    Some("org.freedesktop.Notifications"),
                                    "InvokeAction",
                                    &(id, key),
                                )
                                .await;
                        } else {
                            let _ = conn
                                .call_method(
                                    Some(THEME_SERVICE),
                                    "/org/freedesktop/Notifications",
                                    Some("org.freedesktop.Notifications"),
                                    "CloseNotification",
                                    &(id,),
                                )
                                .await;
                        }
                    }
                    Ok::<(), zbus::Error>(())
                });
            });
        }
        while let Ok(items) = self.tray_rx.try_recv() {
            self.shell.set_tray_items(items);
        }
        if self.pending_screenshot.is_none() {
            if let Ok(req) = self.screenshot_rx.try_recv() {
                self.pending_screenshot = Some(req);
            }
        }
        // Exit greeter compositor immediately once rage-greeter finishes authenticating with greetd
        if let Some(child) = &mut self.greeter_child {
            if let Ok(Some(_)) = child.try_wait() {
                self.greeter_child = None;
                self.should_exit = true;
            }
        }
        // Lock immediately when logind announces PrepareForSleep or Session.Lock
        if self.sleep_lock_rx.try_recv().is_ok() && !self.session_locked {
            self.shell.toggle_overlay(crate::shell::ActiveOverlay::LockScreen);
            self.set_session_locked(true);
        }
        while let Ok(ev) = self.polkit_rx.try_recv() {
            match ev {
                PolkitEvent::Prompt {
                    cookie,
                    user,
                    action_id,
                    message,
                } => {
                    if !self.session_locked {
                        self.shell.open_polkit_prompt(cookie, user, action_id, message);
                    }
                }
                PolkitEvent::Dismissed(cookie) => {
                    self.shell.dismiss_polkit_prompt(&cookie);
                }
            }
        }
        while let Ok((cookie, ok)) = self.polkit_result_rx.try_recv() {
            self.shell.complete_polkit_auth(&cookie, ok);
        }
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.flush_polkit_actions(serial);
        self.check_idle_autolock();
    }

    pub fn sync_overlay_keyboard_focus(&mut self, serial: smithay::utils::Serial) {
        let wants_kbd = self.session_locked
            || self.shell.overlay == crate::shell::ActiveOverlay::PolkitAuth;
        if wants_kbd {
            if !self.overlay_focus_taken {
                self.overlay_focus_taken = true;
                if let Some(kbd) = self.seat.get_keyboard() {
                    kbd.set_focus(self, None, serial);
                }
            }
        } else if self.overlay_focus_taken {
            self.overlay_focus_taken = false;
            self.focus_top_window(serial);
        }
    }

    pub fn flush_polkit_actions(&mut self, serial: smithay::utils::Serial) {
        if let Some((cookie, password)) = self.shell.take_polkit_submit() {
            let tx = self.polkit_result_tx.clone();
            std::thread::spawn(move || {
                let ok = futures_lite::future::block_on(async {
                    let conn = zbus::Connection::session().await.ok()?;
                    let reply = conn
                        .call_method(
                            Some(THEME_SERVICE),
                            POLKIT_PATH,
                            Some(POLKIT_INTERFACE),
                            "SubmitAuth",
                            &(cookie.as_str(), password.as_str()),
                        )
                        .await
                        .ok()?;
                    reply.body().deserialize::<bool>().ok()
                })
                .unwrap_or(false);
                let _ = tx.send((cookie, ok));
            });
        }
        if let Some(cookie) = self.shell.take_polkit_cancel() {
            std::thread::spawn(move || {
                let _ = futures_lite::future::block_on(async {
                    let conn = zbus::Connection::session().await?;
                    let _ = conn
                        .call_method(
                            Some(THEME_SERVICE),
                            POLKIT_PATH,
                            Some(POLKIT_INTERFACE),
                            "CancelAuth",
                            &(cookie.as_str(),),
                        )
                        .await;
                    Ok::<(), zbus::Error>(())
                });
            });
        }
        self.sync_overlay_keyboard_focus(serial);
    }

    /// Updates lock state, clearing client keyboard/pointer focus on lock or restoring top focus on unlock.
    pub fn set_session_locked(&mut self, locked: bool) {
        self.session_locked = locked;
        self.shell_pointer_capture = false;
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if locked {
            if let Some(kbd) = self.seat.get_keyboard() {
                kbd.set_focus(self, None, serial);
            }
            if let Some(ptr) = self.seat.get_pointer() {
                ptr.motion(
                    self,
                    None,
                    &smithay::input::pointer::MotionEvent {
                        location: self.pointer_location,
                        serial,
                        time: 0,
                    },
                );
                ptr.frame(self);
            }
        } else {
            self.focus_top_window(serial);
        }
    }

    /// Spawns `rage-greeter` and tracks its `Child` handle so the compositor exits cleanly when login succeeds.
    pub fn launch_greeter(&mut self, socket_name: &str) {
        let mut cmd = std::process::Command::new("rage-greeter");
        cmd.env("WAYLAND_DISPLAY", socket_name);
        if let Ok(child) = cmd.spawn() {
            self.greeter_child = Some(child);
        } else {
            crate::shell::spawn_app_command("rage-greeter", socket_name);
        }
    }

    /// Returns true if an active top-most fullscreen window is currently mapped and should hide TopBar/Dock.
    pub fn has_fullscreen_window(&self) -> bool {
        if self.shell.overlay != crate::shell::ActiveOverlay::None {
            return false;
        }
        self.fullscreen_window
            .as_ref()
            .is_some_and(|(w, _, _)| self.space.elements().last() == Some(w))
    }

    pub fn has_pending_screenshot(&self) -> bool {
        self.pending_screenshot.is_some()
    }

    pub fn take_screenshot_request(&mut self) -> Option<(String, mpsc::Sender<bool>)> {
        self.pending_screenshot.take()
    }

    /// Consumes pending libinput preference updates (natural scroll, tap-to-click, speed).
    pub fn take_input_prefs_dirty(&mut self) -> bool {
        std::mem::take(&mut self.input_prefs_dirty)
    }

    /// Consumes pending display scale updates requested via Settings.
    pub fn take_display_prefs_dirty(&mut self) -> bool {
        std::mem::take(&mut self.display_prefs_dirty)
    }

    /// Returns configured HiDPI display scale factor (`1.0`..`2.0`).
    pub fn display_scale(&self) -> f64 {
        (self.theme.prefs.display_scale_pct.clamp(100, 200) as f64) / 100.0
    }

    /// Receives pending display resolution change requests sent via `org.rageos.Shell.SetDisplayMode`.
    pub fn take_display_mode_request(&mut self) -> Option<(i32, i32)> {
        self.display_mode_rx.try_recv().ok()
    }

    pub fn note_user_activity(&mut self) {
        self.last_input_at = Instant::now();
    }

    fn check_idle_autolock(&mut self) {
        self.idle_inhibitors.retain(|s| s.is_alive());
        if !self.session_locked
            && self.idle_inhibitors.is_empty()
            && self.last_input_at.elapsed() >= Duration::from_secs(600)
        {
            self.shell.toggle_overlay(crate::shell::ActiveOverlay::LockScreen);
            self.set_session_locked(true);
        }
    }

    /// Sends a boolean preference setter call to `org.rageos.Theme` on a background thread.
    pub fn push_theme_bool_dbus(&self, method: &'static str, value: bool) {
        std::thread::spawn(move || {
            let _ = futures_lite::future::block_on(async {
                let conn = zbus::Connection::session().await?;
                conn.call_method(
                    Some(THEME_SERVICE),
                    THEME_PATH,
                    Some("org.rageos.Theme"),
                    method,
                    &(value,),
                )
                .await?;
                Ok::<(), zbus::Error>(())
            });
        });
    }

    pub fn push_dark_mode_dbus(&self) {
        self.push_theme_bool_dbus("SetDarkMode", matches!(self.theme.mode, ThemeMode::Dark));
    }
}

/// Converts physical output pixels to logical compositor coordinates for a fractional scale.
pub fn scaled_logical_size(
    phys_w: i32,
    phys_h: i32,
    scale: f64,
) -> smithay::utils::Size<i32, smithay::utils::Logical> {
    let s = scale.max(0.5);
    smithay::utils::Size::from((
        ((phys_w as f64) / s).round() as i32,
        ((phys_h as f64) / s).round() as i32,
    ))
}

fn spawn_theme_sync() -> mpsc::Receiver<ThemeSnapshot> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            if let Ok(reply) = conn
                .call_method(
                    Some(THEME_SERVICE),
                    THEME_PATH,
                    Some("org.rageos.Theme"),
                    "GetTheme",
                    &(),
                )
                .await
            {
                if let Ok(snap) = reply.body().deserialize::<ThemeSnapshot>() {
                    let _ = tx.send(snap);
                }
            }
            let proxy = zbus::Proxy::new(&conn, THEME_SERVICE, THEME_PATH, "org.rageos.Theme").await?;
            let mut stream = proxy.receive_signal("ThemeChanged").await?;
            use futures_lite::StreamExt;
            while let Some(msg) = stream.next().await {
                if let Ok(snap) = msg.body().deserialize::<ThemeSnapshot>() {
                    if tx.send(snap).is_err() {
                        break;
                    }
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

fn spawn_notification_sync() -> mpsc::Receiver<NotificationEvent> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            let proxy = zbus::Proxy::new(
                &conn,
                THEME_SERVICE,
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
            )
            .await?;
            if let Ok(initial) = proxy
                .call::<_, _, Vec<(u32, String, String, String, Vec<String>)>>("GetNotifications", &())
                .await
            {
                for (id, app_name, summary, body, actions) in initial {
                    let _ = tx.send(NotificationEvent::Pushed {
                        id,
                        app_name,
                        summary,
                        body,
                        actions,
                    });
                }
            }
            let mut pushed = proxy.receive_signal("NotificationPushed").await?;
            let mut closed = proxy.receive_signal("NotificationClosed").await?;
            let tx_pushed = tx.clone();
            let tx_closed = tx;
            use futures_lite::StreamExt;
            let push_fut = async move {
                while let Some(msg) = pushed.next().await {
                    if let Ok((id, app_name, summary, body, actions)) =
                        msg.body().deserialize::<(u32, String, String, String, Vec<String>)>()
                    {
                        if tx_pushed
                            .send(NotificationEvent::Pushed {
                                id,
                                app_name,
                                summary,
                                body,
                                actions,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            };
            let close_fut = async move {
                while let Some(msg) = closed.next().await {
                    if let Ok((id, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                        if tx_closed.send(NotificationEvent::Closed(id)).is_err() {
                            break;
                        }
                    }
                }
            };
            futures_lite::future::zip(push_fut, close_fut).await;
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

async fn resolve_tray_labels(conn: &zbus::Connection, raw_items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in raw_items {
        let (dest, path) = if let Some((b, p)) = raw.split_once('/') {
            if b.is_empty() {
                continue;
            }
            (b.to_string(), format!("/{p}"))
        } else if !raw.starts_with('/') && !raw.is_empty() {
            (raw.clone(), "/StatusNotifierItem".to_string())
        } else {
            continue;
        };
        let Ok(proxy) = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
            .destination(dest.as_str())
            .and_then(|b| b.path(path.as_str()))
            .and_then(|b| b.interface("org.kde.StatusNotifierItem"))
            .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        else {
            continue;
        };
        let Ok(proxy) = proxy.build().await else {
            continue;
        };
        let id = proxy.get_property::<String>("Id").await.ok().filter(|s| !s.trim().is_empty());
        let title = proxy.get_property::<String>("Title").await.ok().filter(|s| !s.trim().is_empty());
        if let Some(label) = id.or(title) {
            if !out.contains(&label) {
                out.push(label);
            }
        }
    }
    out
}

fn spawn_tray_sync() -> mpsc::Receiver<Vec<String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            let proxy = zbus::Proxy::new(
                &conn,
                THEME_SERVICE,
                "/StatusNotifierWatcher",
                "org.kde.StatusNotifierWatcher",
            )
            .await?;
            if let Ok(items) = proxy.get_property::<Vec<String>>("RegisteredStatusNotifierItems").await {
                let labels = resolve_tray_labels(&conn, items).await;
                let _ = tx.send(labels);
            }
            let mut stream = proxy.receive_signal("StatusNotifierItemRegistered").await?;
            use futures_lite::StreamExt;
            while stream.next().await.is_some() {
                if let Ok(items) = proxy.get_property::<Vec<String>>("RegisteredStatusNotifierItems").await {
                    let labels = resolve_tray_labels(&conn, items).await;
                    if tx.send(labels).is_err() {
                        break;
                    }
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

struct ShellDbusService {
    screenshot_tx: mpsc::Sender<(String, mpsc::Sender<bool>)>,
    display_mode_tx: mpsc::Sender<(i32, i32)>,
}

#[zbus::interface(name = "org.rageos.Shell")]
impl ShellDbusService {
    fn capture_screen(&self, path: String) -> bool {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.screenshot_tx.send((path, reply_tx)).is_err() {
            return false;
        }
        reply_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or(false)
    }

    fn set_display_mode(&self, width: i32, height: i32) -> bool {
        if width < 640 || height < 480 {
            return false;
        }
        self.display_mode_tx.send((width, height)).is_ok()
    }
}

fn spawn_shell_dbus_service(
) -> (
    mpsc::Receiver<(String, mpsc::Sender<bool>)>,
    mpsc::Receiver<(i32, i32)>,
) {
    let (tx, rx) = mpsc::channel();
    let (mode_tx, mode_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::connection::Builder::session()?
                .name(SHELL_SERVICE)?
                .serve_at(
                    SHELL_PATH,
                    ShellDbusService {
                        screenshot_tx: tx,
                        display_mode_tx: mode_tx,
                    },
                )?
                .build()
                .await?;
            let _keep_alive = conn;
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
            #[allow(unreachable_code)]
            Ok::<(), zbus::Error>(())
        });
    });
    (rx, mode_rx)
}

/// Watches `org.freedesktop.login1.Manager.PrepareForSleep` so laptops automatically lock before suspend.
fn spawn_logind_sleep_lock_watcher() -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::system().await?;
            let proxy = zbus::Proxy::new(
                &conn,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            )
            .await?;
            let mut stream = proxy.receive_signal("PrepareForSleep").await?;
            use futures_lite::StreamExt;
            while let Some(msg) = stream.next().await {
                if let Ok(going_to_sleep) = msg.body().deserialize::<bool>() {
                    if going_to_sleep && tx.send(()).is_err() {
                        break;
                    }
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

fn spawn_polkit_sync() -> mpsc::Receiver<PolkitEvent> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            let proxy =
                zbus::Proxy::new(&conn, THEME_SERVICE, POLKIT_PATH, POLKIT_INTERFACE).await?;
            if let Ok(reply) = proxy.call_method("GetPending", &()).await {
                if let Ok((cookie, user, action_id, message)) =
                    reply.body().deserialize::<(String, String, String, String)>()
                {
                    if !cookie.is_empty() {
                        let _ = tx.send(PolkitEvent::Prompt {
                            cookie,
                            user,
                            action_id,
                            message,
                        });
                    }
                }
            }
            let mut stream = proxy.receive_all_signals().await?;
            use futures_lite::StreamExt;
            while let Some(msg) = stream.next().await {
                let member = msg.header().member().map(|m| m.as_str().to_string());
                match member.as_deref() {
                    Some("PolkitPrompt") => {
                        if let Ok((cookie, user, action_id, message)) =
                            msg.body().deserialize::<(String, String, String, String)>()
                        {
                            if tx
                                .send(PolkitEvent::Prompt {
                                    cookie,
                                    user,
                                    action_id,
                                    message,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    Some("PolkitDismissed") => {
                        if let Ok((cookie,)) = msg.body().deserialize::<(String,)>() {
                            if tx.send(PolkitEvent::Dismissed(cookie)).is_err() {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}
