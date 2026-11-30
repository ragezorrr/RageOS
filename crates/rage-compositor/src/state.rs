use std::{
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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
    pub pre_minimize_loc: std::collections::HashMap<u32, Point<i32, Logical>>,
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState,
    pub xwm: Option<smithay::xwayland::X11Wm>,
    pub xwayland_display: Option<u32>,
    pub xwayland_loop_handle: Option<calloop::LoopHandle<'static, Self>>,
    theme_rx: mpsc::Receiver<ThemeSnapshot>,
    notif_rx: mpsc::Receiver<NotificationEvent>,
    tray_rx: mpsc::Receiver<Vec<String>>,
    shell_cmd_rx: mpsc::Receiver<ShellDbusCommand>,
    screenshot_status: Arc<Mutex<ScreenshotStatus>>,
    sleep_lock_rx: mpsc::Receiver<()>,
    pending_screenshot: Option<PendingScreenshot>,
    pending_display_mode: Option<(i32, i32)>,
    screenshot_hidden_windows: Vec<(Window, Point<i32, Logical>)>,
    polkit_rx: mpsc::Receiver<PolkitEvent>,
    polkit_result_tx: mpsc::Sender<(String, bool)>,
    polkit_result_rx: mpsc::Receiver<(String, bool)>,
    overlay_focus_taken: bool,
    input_prefs_dirty: bool,
    display_prefs_dirty: bool,
}

/// Parameters for a framebuffer screenshot capture (full output or logical crop region).
#[derive(Debug, Clone)]
pub struct ScreenshotRequest {
    pub path: String,
    pub crop: Option<rage_ui::Rect>,
    pub include_pointer: bool,
}

/// Queued compositor screenshot job with optional synchronous D-Bus reply channel.
pub struct PendingScreenshot {
    pub req: ScreenshotRequest,
    pub reply_tx: Option<mpsc::Sender<bool>>,
}

#[derive(Debug, Clone)]
struct ScreenshotStatus {
    state: String,
    path: String,
}

enum ShellDbusCommand {
    CaptureScreenSync {
        path: String,
        reply_tx: mpsc::Sender<bool>,
    },
    StartScreenshot {
        mode: String,
        path: String,
        include_pointer: bool,
        exclude_app_id: String,
    },
    RefreshApps,
    SetDisplayMode(i32, i32),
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

        let theme = rage_theme::load_or_default_theme();
        let shell = ShellState::new(&theme);
        let dmabuf_state = smithay::wayland::dmabuf::DmabufState::new();
        let xwayland_shell_state =
            smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&display_handle);
        let theme_rx = spawn_theme_sync();
        let notif_rx = spawn_notification_sync();
        let tray_rx = spawn_tray_sync();
        let screenshot_status = Arc::new(Mutex::new(ScreenshotStatus {
            state: "idle".into(),
            path: String::new(),
        }));
        let shell_cmd_rx = spawn_shell_dbus_service(screenshot_status.clone());
        let sleep_lock_rx = spawn_logind_sleep_lock_watcher();
        let polkit_rx = spawn_polkit_sync();
        let (polkit_result_tx, polkit_result_rx) = mpsc::channel();

        if !cfg!(test) {
            sync_csd_button_layout(&theme);
        }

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
            pre_minimize_loc: std::collections::HashMap::new(),
            dmabuf_state,
            xwayland_shell_state,
            xwm: None,
            xwayland_display: None,
            xwayland_loop_handle: None,
            theme_rx,
            notif_rx,
            tray_rx,
            shell_cmd_rx,
            screenshot_status,
            sleep_lock_rx,
            pending_screenshot: None,
            pending_display_mode: None,
            screenshot_hidden_windows: Vec::new(),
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
            self.theme.shell.dock_magnify = snap.dock_magnify;
            self.shell.dock_magnify = snap.dock_magnify;
            if snap.dock_icon_size >= 36 {
                self.theme.shell.dock_icon_size = (snap.dock_icon_size as i32).clamp(36, 72);
                self.theme.shell.dock_height = self.theme.shell.dock_icon_size + 32;
            }
            let prev_buttons_side = self.theme.shell.buttons_side;
            self.theme.shell.buttons_side = if snap.buttons_left {
                WindowButtonsSide::Left
            } else {
                WindowButtonsSide::Right
            };
            if self.theme.shell.buttons_side != prev_buttons_side && !cfg!(test) {
                sync_csd_button_layout(&self.theme);
            }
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
        let poll_serial = smithay::utils::SERIAL_COUNTER.next_serial();
        while let Ok(cmd) = self.shell_cmd_rx.try_recv() {
            match cmd {
                ShellDbusCommand::CaptureScreenSync { path, reply_tx } => {
                    if self.pending_screenshot.is_none() {
                        self.pending_screenshot = Some(PendingScreenshot {
                            req: ScreenshotRequest {
                                path,
                                crop: None,
                                include_pointer: true,
                            },
                            reply_tx: Some(reply_tx),
                        });
                    } else {
                        let _ = reply_tx.send(false);
                    }
                }
                ShellDbusCommand::StartScreenshot {
                    mode,
                    path,
                    include_pointer,
                    exclude_app_id,
                } => {
                    self.start_screenshot_session(
                        &mode,
                        path,
                        include_pointer,
                        &exclude_app_id,
                        poll_serial,
                    );
                }
                ShellDbusCommand::RefreshApps => {
                    self.shell.refresh_apps(true);
                }
                ShellDbusCommand::SetDisplayMode(w, h) => {
                    self.pending_display_mode = Some((w, h));
                }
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
        self.flush_screenshot_selection(serial);
        self.check_idle_autolock();
    }

    pub fn sync_overlay_keyboard_focus(&mut self, serial: smithay::utils::Serial) {
        let wants_kbd = self.session_locked
            || self.shell.overlay == crate::shell::ActiveOverlay::PolkitAuth
            || self.shell.overlay == crate::shell::ActiveOverlay::ScreenshotSelect;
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

    /// Returns a timestamped default PNG path inside `~/Pictures/Screenshots`.
    pub fn default_screenshot_path() -> String {
        let base = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("Pictures/Screenshots");
        let _ = std::fs::create_dir_all(&base);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        base.join(format!("rageos-shot-{ts}.png"))
            .to_string_lossy()
            .to_string()
    }

    fn set_screenshot_status(&self, state: &str, path: String) {
        if let Ok(mut guard) = self.screenshot_status.lock() {
            guard.state = state.to_string();
            guard.path = path;
        }
    }

    fn hide_windows_for_screenshot(&mut self, app_id: &str) {
        if app_id.is_empty() {
            return;
        }
        let matching: Vec<(Window, Point<i32, Logical>)> = self
            .space
            .elements()
            .filter_map(|w| {
                let (_, id) = crate::handlers::window_title_and_app_id(w);
                if crate::handlers::matches_app_id(id.as_deref(), app_id) {
                    let loc = self.space.element_location(w).unwrap_or_default();
                    Some((w.clone(), loc))
                } else {
                    None
                }
            })
            .collect();
        for (w, loc) in matching {
            self.space.unmap_elem(&w);
            self.screenshot_hidden_windows.push((w, loc));
        }
        if !self.screenshot_hidden_windows.is_empty() {
            self.shell.mark_backdrop_dirty();
        }
    }

    fn restore_windows_after_screenshot(&mut self, serial: smithay::utils::Serial) {
        if self.screenshot_hidden_windows.is_empty() {
            return;
        }
        let mut last_win = None;
        for (w, loc) in self.screenshot_hidden_windows.drain(..) {
            self.space.map_element(w.clone(), loc, true);
            last_win = Some(w);
        }
        if let Some(w) = last_win {
            self.activate_window(&w, serial);
        }
        self.sync_shell_windows();
    }

    /// Starts a native fullscreen, interactive region, or interactive window screenshot session.
    pub fn start_screenshot_session(
        &mut self,
        mode: &str,
        path: String,
        include_pointer: bool,
        exclude_app_id: &str,
        serial: smithay::utils::Serial,
    ) {
        if self.session_locked {
            self.set_screenshot_status("cancelled", String::new());
            return;
        }
        self.restore_windows_after_screenshot(serial);
        let resolved_path = if path.trim().is_empty() {
            Self::default_screenshot_path()
        } else {
            path
        };
        self.set_screenshot_status("pending", resolved_path.clone());
        self.hide_windows_for_screenshot(exclude_app_id);

        match mode {
            "region" => {
                self.shell.begin_screenshot_select(
                    crate::shell::ScreenshotSelectMode::Region,
                    resolved_path,
                    include_pointer,
                );
            }
            "window" => {
                self.shell.begin_screenshot_select(
                    crate::shell::ScreenshotSelectMode::Window,
                    resolved_path,
                    include_pointer,
                );
            }
            _ => {
                self.pending_screenshot = Some(PendingScreenshot {
                    req: ScreenshotRequest {
                        path: resolved_path,
                        crop: None,
                        include_pointer,
                    },
                    reply_tx: None,
                });
            }
        }
        self.sync_overlay_keyboard_focus(serial);
    }

    /// Transfers finalized or cancelled interactive screenshot overlay outcomes into the capture pipeline.
    pub fn flush_screenshot_selection(&mut self, serial: smithay::utils::Serial) {
        if let Some(done) = self.shell.take_completed_screenshot() {
            self.pending_screenshot = Some(PendingScreenshot {
                req: ScreenshotRequest {
                    path: done.path,
                    crop: done.crop,
                    include_pointer: done.include_pointer,
                },
                reply_tx: None,
            });
            self.sync_overlay_keyboard_focus(serial);
        } else if self.shell.take_screenshot_cancelled() {
            self.set_screenshot_status("cancelled", String::new());
            self.restore_windows_after_screenshot(serial);
            self.sync_overlay_keyboard_focus(serial);
        }
    }

    /// Completes a framebuffer screenshot job, updating D-Bus status, restoring hidden windows, and showing OSD.
    pub fn finish_screenshot(&mut self, pending: PendingScreenshot, saved: bool) {
        self.set_screenshot_status(
            if saved { "saved" } else { "failed" },
            pending.req.path.clone(),
        );
        if let Some(tx) = pending.reply_tx {
            let _ = tx.send(saved);
        }
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.restore_windows_after_screenshot(serial);
        if saved {
            self.shell
                .show_osd(rage_ui::IconKind::Screenshot, "Screenshot Saved", None);
        }
    }

    pub fn has_pending_screenshot(&self) -> bool {
        self.pending_screenshot.is_some()
    }

    pub fn take_screenshot_request(&mut self) -> Option<PendingScreenshot> {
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
        self.pending_display_mode.take()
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

fn sync_csd_button_layout(theme: &RageTheme) {
    let dark = matches!(theme.mode, ThemeMode::Dark);
    let layout = if matches!(theme.shell.buttons_side, WindowButtonsSide::Left) {
        "close,minimize,maximize:"
    } else {
        ":minimize,maximize,close"
    };
    if let Some(cfg_root) = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
    {
        let ini = format!(
            "[Settings]\ngtk-application-prefer-dark-theme={}\ngtk-icon-theme-name=RageOS\ngtk-decoration-layout={}\n",
            if dark { 1 } else { 0 },
            layout
        );
        for dir in ["gtk-3.0", "gtk-4.0"] {
            let p = cfg_root.join(dir);
            if std::fs::create_dir_all(&p).is_ok() {
                let _ = std::fs::write(p.join("settings.ini"), &ini);
            }
        }
    }
    let layout_arg = layout.to_string();
    std::thread::spawn(move || {
        let _ = std::process::Command::new("gsettings")
            .args([
                "set",
                "org.gnome.desktop.wm.preferences",
                "button-layout",
                &layout_arg,
            ])
            .status();
    });
}

fn spawn_theme_sync() -> mpsc::Receiver<ThemeSnapshot> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            let proxy = zbus::Proxy::new(&conn, THEME_SERVICE, THEME_PATH, "org.rageos.Theme").await?;
            let mut stream = proxy.receive_signal("ThemeChanged").await?;

            // `rage-compositor` starts before `rage-daemons` during session login, so retry `GetTheme`
            // until `org.rageos.Theme` is registered.
            for _ in 0..25 {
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
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }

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
    cmd_tx: mpsc::Sender<ShellDbusCommand>,
    screenshot_status: Arc<Mutex<ScreenshotStatus>>,
}

#[zbus::interface(name = "org.rageos.Shell")]
impl ShellDbusService {
    fn capture_screen(&self, path: String) -> bool {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self
            .cmd_tx
            .send(ShellDbusCommand::CaptureScreenSync { path, reply_tx })
            .is_err()
        {
            return false;
        }
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or(false)
    }

    fn start_screenshot(
        &self,
        mode: String,
        path: String,
        include_pointer: bool,
        exclude_app_id: String,
    ) -> bool {
        if let Ok(mut guard) = self.screenshot_status.lock() {
            guard.state = "pending".into();
            guard.path = path.clone();
        }
        self.cmd_tx
            .send(ShellDbusCommand::StartScreenshot {
                mode,
                path,
                include_pointer,
                exclude_app_id,
            })
            .is_ok()
    }

    fn poll_screenshot_result(&self) -> (String, String) {
        if let Ok(guard) = self.screenshot_status.lock() {
            (guard.state.clone(), guard.path.clone())
        } else {
            ("idle".into(), String::new())
        }
    }

    fn refresh_apps(&self) -> bool {
        self.cmd_tx.send(ShellDbusCommand::RefreshApps).is_ok()
    }

    fn set_display_mode(&self, width: i32, height: i32) -> bool {
        if width < 640 || height < 480 {
            return false;
        }
        self.cmd_tx
            .send(ShellDbusCommand::SetDisplayMode(width, height))
            .is_ok()
    }
}

fn spawn_shell_dbus_service(
    screenshot_status: Arc<Mutex<ScreenshotStatus>>,
) -> mpsc::Receiver<ShellDbusCommand> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for attempt in 0..10 {
            let tx_c = tx.clone();
            let status_c = screenshot_status.clone();
            let res = futures_lite::future::block_on(async move {
                let conn = zbus::connection::Builder::session()?
                    .name(SHELL_SERVICE)?
                    .serve_at(
                        SHELL_PATH,
                        ShellDbusService {
                            cmd_tx: tx_c,
                            screenshot_status: status_c,
                        },
                    )?
                    .build()
                    .await?;
                let _keep_alive = conn;
                std::future::pending::<()>().await;
                #[allow(unreachable_code)]
                Ok::<(), zbus::Error>(())
            });
            if let Err(err) = res {
                tracing::warn!(attempt, ?err, "org.rageos.Shell D-Bus service error; retrying");
                std::thread::sleep(Duration::from_millis(300));
            } else {
                break;
            }
        }
    });
    rx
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
