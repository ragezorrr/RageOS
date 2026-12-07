use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rage_proto::{
    dbus::{POLKIT_INTERFACE, POLKIT_PATH, SHELL_PATH, SHELL_SERVICE, THEME_PATH, THEME_SERVICE},
    NotificationRecord, ThemeSnapshot,
};
use rage_theme::{
    AccentPreset, DesktopPrefs, DockStyle, RageTheme, ThemeMode, WindowButtonsSide,
};
use rage_ui::{load_cached_icon, load_image_file, PremulImage};
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        renderer::{
            element::{
                surface::WaylandSurfaceRenderElement,
                texture::{TextureBuffer, TextureRenderElement},
                utils::RescaleRenderElement,
                AsRenderElements, Kind,
            },
            gles::{GlesRenderer, GlesTexture},
            utils::{with_renderer_surface_state, CommitCounter},
            Renderer,
        },
    },
    desktop::{PopupManager, Space, Window},
    input::{pointer::CursorImageStatus, Seat, SeatState},
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::wl_surface::WlSurface,
        DisplayHandle, Resource,
    },
    utils::{Clock, Logical, Monotonic, Point, Rectangle, Scale},
    wayland::{
        compositor::{with_states, CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::ImportNotifier,
        drm_syncobj::{DrmSyncPointSource, DrmSyncobjState},
        foreign_toplevel_list::ForeignToplevelListState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        input_method::InputMethodManagerState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            data_device::DataDeviceState,
            primary_selection::PrimarySelectionState,
            wlr_data_control::DataControlState,
        },
        tablet_manager::TabletManagerState,
        text_input::TextInputManagerState,
        virtual_keyboard::VirtualKeyboardManagerState,
        session_lock::{LockSurface, SessionLockManagerState},
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{decoration::XdgDecorationState, ShellClient, XdgShellState},
        },
        shm::ShmState,
        seat::WaylandFocus,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
    },
};

struct WindowIdMarker(u64);
static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

/// Returns a globally unique, client-independent compositor ID (`u64`) for a `WlSurface`.
pub(crate) fn surface_window_id(surface: &WlSurface) -> u64 {
    with_states(surface, |states| {
        states
            .data_map
            .get_or_insert_threadsafe(|| {
                WindowIdMarker(NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed))
            })
            .0
    })
}

/// Returns a globally unique ID for an `X11Surface` in a disjoint high-bit namespace.
pub(crate) fn x11_window_id(x11: &smithay::xwayland::X11Surface) -> u64 {
    (1_u64 << 63) | u64::from(x11.window_id())
}

/// Returns the unified collision-free compositor key for either a Wayland or X11 window.
pub(crate) fn window_key(w: &Window) -> Option<u64> {
    if let Some(tl) = w.toplevel() {
        Some(surface_window_id(tl.wl_surface()))
    } else {
        w.x11_surface().map(x11_window_id)
    }
}

use crate::shell::{PopupAction, PopupMenuItem, ShellState, TrayClickAction, TrayItem};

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

type WorkspaceHiddenMap = HashMap<usize, Vec<(Window, Point<i32, Logical>)>>;
type MaximizedGeom = (Point<i32, Logical>, smithay::utils::Size<i32, Logical>);
type MaximizedGeomMap = HashMap<u64, MaximizedGeom>;
type FullscreenWindowState = (Window, Point<i32, Logical>, smithay::utils::Size<i32, Logical>);

pub struct ScreenshotCompleted {
    pub path: String,
    pub saved: bool,
    pub save_target: crate::shell::ScreenshotSaveTarget,
    pub suppress_preview_card: bool,
}

/// Pending or active open transition triggered when a new window commits its first buffer.
#[derive(Clone)]
pub struct WindowOpenAnim {
    pub window: Window,
    pub target: Point<i32, Logical>,
    pub started: Option<Instant>,
    pub duration: Duration,
}

/// Zero-copy GPU texture snapshot of a mapped window's latest committed frame.
#[derive(Clone)]
pub struct CachedWindowSnapshot {
    pub tex_buf: TextureBuffer<GlesTexture>,
    pub visual_geo: Rectangle<i32, Logical>,
    pub src: Option<Rectangle<f64, Logical>>,
    pub commit: CommitCounter,
}

/// Fade-and-shrink animation playing after a window unmaps or closes.
#[derive(Clone)]
pub struct WindowCloseAnim {
    pub snapshot: CachedWindowSnapshot,
    pub started: Instant,
    pub duration: Duration,
}

/// Smooth glide transition between a window's frame geometry and its Dock slot icon.
#[derive(Clone)]
pub struct WindowMinimizeAnim {
    pub window: Window,
    pub from_geo: Rectangle<i32, Logical>,
    pub dock_point: Point<i32, Logical>,
    pub restoring: bool,
    pub started: Instant,
    pub duration: Duration,
}

/// Smooth geometry morph animation for maximize, unmaximize, and snap transitions.
#[derive(Clone)]
pub struct WindowGeomAnim {
    pub window: Window,
    pub from_geo: Rectangle<i32, Logical>,
    pub to_geo: Rectangle<i32, Logical>,
    pub started: Instant,
    pub duration: Duration,
}

/// Horizontal GPU slide transition across virtual workspaces.
#[derive(Clone)]
pub struct WorkspaceSlideAnim {
    pub direction: i32,
    pub prev_windows: Vec<(Window, Point<i32, Logical>)>,
    pub started: Instant,
    pub duration: Duration,
}

smithay::render_elements! {
    pub WindowSceneElement<=GlesRenderer>;
    Window=WaylandSurfaceRenderElement<GlesRenderer>,
    ScaledWindow=RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    Shell=crate::shell::ShellRenderElement,
    ScaledShell=RescaleRenderElement<crate::shell::ShellRenderElement>,
}
type DbusMenuLayoutPayload = (
    u32,
    (
        i32,
        HashMap<String, zbus::zvariant::OwnedValue>,
        Vec<zbus::zvariant::OwnedValue>,
    ),
);

/// Thread-safe compositor wakeup handle wrapping an optional `calloop::ping::Ping`
/// (`None` in unit tests; attached by the DRM backend event loop).
#[derive(Clone, Default)]
pub struct WakeSignal {
    ping: Arc<Mutex<Option<calloop::ping::Ping>>>,
}

impl WakeSignal {
    pub fn set_ping(&self, ping: calloop::ping::Ping) {
        if let Ok(mut guard) = self.ping.lock() {
            *guard = Some(ping);
        }
    }

    pub fn notify(&self) {
        if let Ok(guard) = self.ping.lock() {
            if let Some(p) = guard.as_ref() {
                p.ping();
            }
        }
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
    last_shell_activation_at: Option<Instant>,
    pub wake: WakeSignal,
    pub keyboard_layout_idx: usize,
    pub layout_switch: crate::handlers::LayoutSwitchTracker,
    pub window_open_anims: Vec<WindowOpenAnim>,
    pub window_snapshots: HashMap<u64, CachedWindowSnapshot>,
    pub closing_window_anims: Vec<WindowCloseAnim>,
    pub minimize_anims: Vec<WindowMinimizeAnim>,
    pub geom_anims: Vec<WindowGeomAnim>,
    pub workspace_slide: Option<WorkspaceSlideAnim>,
    pub active_workspace: usize,
    pub window_workspaces: HashMap<u64, usize>,
    pub workspace_hidden: WorkspaceHiddenMap,
    pub show_desktop_saved: Vec<(Window, Point<i32, Logical>)>,
    pub gesture_fingers: u32,
    pub gesture_dx: f64,
    pub gesture_dy: f64,
    pub clipboard_tx: mpsc::Sender<String>,
    clipboard_rx: mpsc::Receiver<String>,
    pub compositor_clipboard_payload: Option<String>,
    pub pending_pings: Vec<(ShellClient, u64, Option<i32>, String, Instant)>,
    pub last_ping_sweep: Instant,
    pub session_lock_manager_state: SessionLockManagerState,
    pub session_locked: bool,
    pub ext_lock_active: bool,
    pub lock_surfaces: HashMap<String, LockSurface>,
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
    pub cursor_dirty: bool,
    pub greeter_mode: bool,
    pub greeter_child: Option<std::process::Child>,
    pub fullscreen_windows: std::collections::HashMap<String, FullscreenWindowState>,
    pub ssd_wayland_windows: std::collections::HashSet<u64>,
    pub pending_initial_placement: std::collections::HashSet<u64>,
    pub ssd_cache: crate::ssd::SsdTitlebarCache,
    pub ssd_fonts: rage_ui::FontCache,
    pub ssd_hovered: Option<crate::ssd::SsdHoverState>,
    pub last_ssd_click: Option<(u64, Instant, Point<f64, Logical>)>,
    pub pre_maximize_geom: MaximizedGeomMap,
    pub pre_minimize_loc: std::collections::HashMap<u64, Point<i32, Logical>>,
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub pending_dmabuf_imports: Vec<(Dmabuf, ImportNotifier)>,
    #[allow(dead_code)]
    pub presentation_state: PresentationState,
    pub clock: Clock<Monotonic>,
    #[allow(dead_code)]
    pub pointer_constraints_state: PointerConstraintsState,
    #[allow(dead_code)]
    pub relative_pointer_manager_state: RelativePointerManagerState,
    pub foreign_toplevel_list_state: ForeignToplevelListState,
    pub foreign_toplevel_handles: crate::protocols::ForeignToplevelCache,
    pub surface_tearing_async: std::collections::HashMap<u64, bool>,
    pub wlr_output_mgr: crate::protocols::WlrOutputManagementState,
    pub screencast: crate::screencast::ScreenCastManager,
    #[allow(dead_code)]
    pub tablet_manager_state: TabletManagerState,
    #[allow(dead_code)]
    pub pointer_gestures_state: PointerGesturesState,
    #[allow(dead_code)]
    pub text_input_manager_state: TextInputManagerState,
    #[allow(dead_code)]
    pub input_method_manager_state: InputMethodManagerState,
    #[allow(dead_code)]
    pub virtual_keyboard_manager_state: VirtualKeyboardManagerState,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    pub pending_syncobj_sources: Vec<(WlSurface, DrmSyncPointSource)>,
    pub xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState,
    pub xwm: Option<smithay::xwayland::X11Wm>,
    pub xwayland_display: Option<u32>,
    pub xwayland_display_shared: Arc<Mutex<Option<u32>>>,
    pub xwayland_dead: bool,
    pub override_redirect_windows: Vec<(Window, Point<i32, Logical>)>,
    pub xwayland_loop_handle: Option<calloop::LoopHandle<'static, Self>>,
    theme_rx: mpsc::Receiver<ThemeSnapshot>,
    notif_rx: mpsc::Receiver<NotificationEvent>,
    notif_cmd_tx: mpsc::Sender<crate::shell::NotifShellCommand>,
    tray_rx: mpsc::Receiver<Vec<TrayItem>>,
    tray_menu_tx: mpsc::Sender<(String, f32, Vec<PopupMenuItem>)>,
    tray_menu_rx: mpsc::Receiver<(String, f32, Vec<PopupMenuItem>)>,
    shell_cmd_rx: mpsc::Receiver<ShellDbusCommand>,
    screenshot_status: Arc<Mutex<ScreenshotStatus>>,
    sleep_lock_rx: mpsc::Receiver<()>,
    sleep_lock_ack_tx: mpsc::Sender<()>,
    pub pending_sleep_lock_ack: bool,
    pending_screenshot: Option<PendingScreenshot>,
    screenshot_done_tx: mpsc::Sender<ScreenshotCompleted>,
    screenshot_done_rx: mpsc::Receiver<ScreenshotCompleted>,
    pub pending_display_mode: Option<(i32, i32)>,
    screenshot_hidden_windows: Vec<(Window, Point<i32, Logical>)>,
    pub screenshot_dnd_path: Option<std::path::PathBuf>,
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
    pub target_window_key: Option<u64>,
    pub save_target: crate::shell::ScreenshotSaveTarget,
    pub suppress_preview_card: bool,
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
    ShowConfirmDialog(String),
    ShowWifiPasswordModal {
        ssid: String,
        security: String,
    },
    StartScreenCast {
        target_name: String,
        reply_tx: mpsc::Sender<(String, u32)>,
    },
    StopScreenCast {
        stream_id: String,
        reply_tx: mpsc::Sender<bool>,
    },
}

#[derive(Debug, Clone)]
pub enum NotificationEvent {
    Pushed(Box<NotificationRecord>),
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

        let wake = WakeSignal::default();
        let theme = rage_theme::load_or_default_theme();
        let shell = ShellState::new_with_wake(&theme, wake.clone());
        let dmabuf_state = smithay::wayland::dmabuf::DmabufState::new();
        let presentation_state =
            PresentationState::new::<Self>(&display_handle, libc::CLOCK_MONOTONIC as u32);
        let clock = Clock::new();
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let relative_pointer_manager_state =
            RelativePointerManagerState::new::<Self>(&display_handle);
        let foreign_toplevel_list_state = ForeignToplevelListState::new::<Self>(&display_handle);
        let tablet_manager_state = TabletManagerState::new::<Self>(&display_handle);
        let pointer_gestures_state = PointerGesturesState::new::<Self>(&display_handle);
        let text_input_manager_state = TextInputManagerState::new::<Self>(&display_handle);
        let input_method_manager_state =
            InputMethodManagerState::new::<Self, _>(&display_handle, |_| true);
        let virtual_keyboard_manager_state =
            VirtualKeyboardManagerState::new::<Self, _>(&display_handle, |_| true);
        Self::init_extra_protocol_globals(&display_handle);
        Self::init_capture_protocol_globals(&display_handle);
        let xwayland_shell_state =
            smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&display_handle);
        let theme_rx = spawn_theme_sync(wake.clone());
        let (notif_rx, notif_cmd_tx) = spawn_notification_bridge(wake.clone());
        let tray_rx = spawn_tray_sync(wake.clone());
        let (tray_menu_tx, tray_menu_rx) = mpsc::channel();
        let screenshot_status = Arc::new(Mutex::new(ScreenshotStatus {
            state: "idle".into(),
            path: String::new(),
        }));
        let xwayland_display_shared = Arc::new(Mutex::new(None));
        let shell_cmd_rx = spawn_shell_dbus_service(
            screenshot_status.clone(),
            xwayland_display_shared.clone(),
            wake.clone(),
        );
        let (sleep_lock_ack_tx, sleep_lock_ack_rx) = mpsc::channel();
        let sleep_lock_rx = spawn_logind_sleep_lock_watcher(wake.clone(), sleep_lock_ack_rx);
        let (screenshot_done_tx, screenshot_done_rx) = mpsc::channel();
        let polkit_rx = spawn_polkit_sync(wake.clone());
        let (polkit_result_tx, polkit_result_rx) = mpsc::channel();
        let (clipboard_tx, clipboard_rx) = mpsc::channel();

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
            last_shell_activation_at: None,
            wake,
            keyboard_layout_idx: 0,
            layout_switch: crate::handlers::LayoutSwitchTracker::default(),
            window_open_anims: Vec::new(),
            window_snapshots: HashMap::new(),
            closing_window_anims: Vec::new(),
            minimize_anims: Vec::new(),
            geom_anims: Vec::new(),
            workspace_slide: None,
            active_workspace: 0,
            window_workspaces: HashMap::new(),
            workspace_hidden: HashMap::new(),
            show_desktop_saved: Vec::new(),
            gesture_fingers: 0,
            gesture_dx: 0.0,
            gesture_dy: 0.0,
            clipboard_tx,
            clipboard_rx,
            compositor_clipboard_payload: None,
            pending_pings: Vec::new(),
            last_ping_sweep: Instant::now(),
            session_lock_manager_state,
            session_locked: false,
            ext_lock_active: false,
            lock_surfaces: HashMap::new(),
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
            cursor_dirty: true,
            greeter_mode: std::env::var_os("RAGE_GREETER").is_some(),
            greeter_child: None,
            fullscreen_windows: std::collections::HashMap::new(),
            ssd_wayland_windows: std::collections::HashSet::new(),
            pending_initial_placement: std::collections::HashSet::new(),
            ssd_cache: crate::ssd::SsdTitlebarCache::default(),
            ssd_fonts: rage_ui::FontCache::new(),
            ssd_hovered: None,
            last_ssd_click: None,
            pre_maximize_geom: std::collections::HashMap::new(),
            pre_minimize_loc: std::collections::HashMap::new(),
            dmabuf_state,
            pending_dmabuf_imports: Vec::new(),
            presentation_state,
            clock,
            pointer_constraints_state,
            relative_pointer_manager_state,
            foreign_toplevel_list_state,
            foreign_toplevel_handles: std::collections::HashMap::new(),
            surface_tearing_async: std::collections::HashMap::new(),
            wlr_output_mgr: crate::protocols::WlrOutputManagementState::default(),
            screencast: crate::screencast::ScreenCastManager::default(),
            tablet_manager_state,
            pointer_gestures_state,
            text_input_manager_state,
            input_method_manager_state,
            virtual_keyboard_manager_state,
            drm_syncobj_state: None,
            pending_syncobj_sources: Vec::new(),
            xwayland_shell_state,
            xwm: None,
            xwayland_display: None,
            xwayland_display_shared,
            xwayland_dead: false,
            override_redirect_windows: Vec::new(),
            xwayland_loop_handle: None,
            theme_rx,
            notif_rx,
            notif_cmd_tx,
            tray_rx,
            tray_menu_tx,
            tray_menu_rx,
            shell_cmd_rx,
            screenshot_status,
            sleep_lock_rx,
            sleep_lock_ack_tx,
            pending_sleep_lock_ack: false,
            pending_screenshot: None,
            screenshot_done_tx,
            screenshot_done_rx,
            pending_display_mode: None,
            screenshot_hidden_windows: Vec::new(),
            screenshot_dnd_path: None,
            polkit_rx,
            polkit_result_tx,
            polkit_result_rx,
            overlay_focus_taken: false,
            input_prefs_dirty: true,
            display_prefs_dirty: false,
        }
    }

    /// Attaches the compositor event-loop `Ping` source to [`WakeSignal`].
    pub fn attach_wake_ping(&mut self, ping: calloop::ping::Ping) {
        self.wake.set_ping(ping);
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
                show_battery_pct: snap.show_battery_pct,
                show_input_name: snap.show_input_name,
                show_wifi: snap.show_wifi,
                show_search: snap.show_search,
                clock_24h: snap.clock_24h,
                dnd_enabled: snap.dnd_enabled,
                notif_banners: snap.notif_banners,
                notif_lockscreen: snap.notif_lockscreen,
                notif_lockscreen_mode: snap.notif_lockscreen_mode.min(2),
                notif_duration_secs: snap.notif_duration_secs.clamp(2, 30),
                notif_sound: snap.notif_sound,
                night_color: snap.night_color,
                reduce_transparency: snap.reduce_transparency,
                natural_scroll: snap.natural_scroll,
                tap_to_click: snap.tap_to_click,
                pointer_speed: snap.pointer_speed,
                display_scale_pct: snap.display_scale_pct,
                wallpaper_fill: snap.wallpaper_fill.min(3),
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
        while let Ok(text) = self.clipboard_rx.try_recv() {
            self.shell.push_clipboard_entry(text);
        }
        while let Ok(ev) = self.notif_rx.try_recv() {
            match ev {
                NotificationEvent::Pushed(rec) => {
                    self.shell.push_notification_record(*rec);
                }
                NotificationEvent::Closed(id) => {
                    self.shell.dismiss_notification(id);
                }
            }
        }
        let notif_cmds = self.shell.take_notif_actions();
        for cmd in notif_cmds {
            if matches!(cmd, crate::shell::NotifShellCommand::InvokeAction { .. }) {
                self.note_shell_activation_intent();
            }
            let _ = self.notif_cmd_tx.send(cmd);
        }
        while let Ok(items) = self.tray_rx.try_recv() {
            self.shell.set_tray_items(items);
        }
        while let Ok((tag, anchor_x, items)) = self.tray_menu_rx.try_recv() {
            self.shell.open_tray_menu(tag, anchor_x, items);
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
                                target_window_key: None,
                                save_target: crate::shell::ScreenshotSaveTarget::FileOnly,
                                suppress_preview_card: true,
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
                ShellDbusCommand::ShowConfirmDialog(action) => {
                    let kind = match action.trim().to_ascii_lowercase().as_str() {
                        "restart" | "reboot" => Some(crate::wm_ui::ConfirmDialogKind::Restart),
                        "poweroff" | "shutdown" | "shut_down" | "shut down" => {
                            Some(crate::wm_ui::ConfirmDialogKind::PowerOff)
                        }
                        "logout" | "log_out" | "log out" => {
                            Some(crate::wm_ui::ConfirmDialogKind::Logout)
                        }
                        _ => None,
                    };
                    if let Some(k) = kind {
                        self.shell.open_confirm_dialog(k);
                    }
                }
                ShellDbusCommand::ShowWifiPasswordModal { ssid, security } => {
                    self.shell.open_wifi_password_modal(ssid, security, None);
                }
                ShellDbusCommand::StartScreenCast {
                    target_name,
                    reply_tx,
                } => {
                    let target_out = if target_name.is_empty() {
                        self.primary_output()
                    } else {
                        self.space
                            .outputs()
                            .find(|o| o.name() == target_name)
                            .cloned()
                            .or_else(|| self.primary_output())
                    };
                    let out_name = target_out
                        .as_ref()
                        .map(|o| o.name())
                        .unwrap_or_else(|| target_name.clone());
                    let mode_sz = target_out
                        .as_ref()
                        .and_then(|o| o.current_mode().map(|m| m.size))
                        .unwrap_or_else(|| (1920, 1080).into());
                    let res = self
                        .screencast
                        .start_stream(out_name, mode_sz.w as u32, mode_sz.h as u32)
                        .unwrap_or_else(|err| {
                            tracing::warn!(%err, "StartScreenCast failed");
                            (String::new(), 0)
                        });
                    let _ = reply_tx.send(res);
                }
                ShellDbusCommand::StopScreenCast {
                    stream_id,
                    reply_tx,
                } => {
                    let stopped = self.screencast.stop_stream(&stream_id);
                    let _ = reply_tx.send(stopped);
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
        // Complete background screenshot jobs (show preview/OSD once async PNG write finishes).
        while let Ok(done) = self.screenshot_done_rx.try_recv() {
            self.set_screenshot_status(
                if done.saved { "saved" } else { "failed" },
                done.path.clone(),
            );
            if done.saved && !done.suppress_preview_card {
                match done.save_target {
                    crate::shell::ScreenshotSaveTarget::ClipboardOnly => {
                        self.shell.show_osd(
                            rage_ui::IconKind::Screenshot,
                            "Copied to Clipboard",
                            None,
                        );
                    }
                    crate::shell::ScreenshotSaveTarget::FileAndClipboard => {
                        self.shell
                            .show_screenshot_preview(std::path::PathBuf::from(&done.path), true);
                    }
                    crate::shell::ScreenshotSaveTarget::FileOnly => {
                        self.shell
                            .show_screenshot_preview(std::path::PathBuf::from(&done.path), false);
                    }
                }
            }
        }
        // Lock immediately when logind announces PrepareForSleep or Session.Lock
        if self.sleep_lock_rx.try_recv().is_ok() {
            if !self.session_locked {
                self.shell.toggle_overlay(crate::shell::ActiveOverlay::LockScreen);
                self.set_session_locked(true);
            }
            self.pending_sleep_lock_ack = true;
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
        self.flush_shell_dialog_actions(serial);
        self.flush_screenshot_selection(serial);
        self.check_idle_autolock();
    }

    pub fn sync_overlay_keyboard_focus(&mut self, serial: smithay::utils::Serial) {
        let wants_kbd = self.session_locked
            || self.shell.overlay == crate::shell::ActiveOverlay::PolkitAuth
            || self.shell.overlay == crate::shell::ActiveOverlay::ConfirmDialog
            || self.shell.overlay == crate::shell::ActiveOverlay::WifiPassword
            || self.shell.overlay == crate::shell::ActiveOverlay::PowerSplash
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
            let wake = self.wake.clone();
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
                if tx.send((cookie, ok)).is_ok() {
                    wake.notify();
                }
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

    /// Executes any confirmed power/logout action from `ActiveOverlay::ConfirmDialog`
    /// and synchronizes overlay keyboard focus.
    pub fn flush_shell_dialog_actions(&mut self, serial: smithay::utils::Serial) {
        if let Some(power) = self.shell.take_confirmed_power_action() {
            self.execute_power_action(power);
        }
        if self.shell.take_confirmed_logout() {
            self.should_exit = true;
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

    /// Returns the union pointer bounding box across all mapped outputs.
    pub fn space_pointer_bounds(&self) -> (f64, f64, f64, f64) {
        let mut iter = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o));
        if let Some(first) = iter.next() {
            let mut min_x = first.loc.x;
            let mut min_y = first.loc.y;
            let mut max_x = first.loc.x + first.size.w;
            let mut max_y = first.loc.y + first.size.h;
            for g in iter {
                min_x = min_x.min(g.loc.x);
                min_y = min_y.min(g.loc.y);
                max_x = max_x.max(g.loc.x + g.size.w);
                max_y = max_y.max(g.loc.y + g.size.h);
            }
            (
                min_x as f64,
                min_y as f64,
                (max_x - 1).max(min_x) as f64,
                (max_y - 1).max(min_y) as f64,
            )
        } else {
            (
                0.0,
                0.0,
                (self.shell.output_size.w - 1).max(0) as f64,
                (self.shell.output_size.h - 1).max(0) as f64,
            )
        }
    }

    /// Returns the primary (or active) mapped output if any exists.
    pub fn primary_output(&self) -> Option<smithay::output::Output> {
        if !self.shell.active_output.is_empty() {
            if let Some(o) = self
                .space
                .outputs()
                .find(|o| o.name() == self.shell.active_output)
            {
                return Some(o.clone());
            }
        }
        self.space
            .outputs()
            .find(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.loc == (0, 0).into())
            })
            .or_else(|| self.space.outputs().next())
            .cloned()
    }

    /// Returns the output containing `pos` in global space coordinates, falling back to `primary_output`.
    pub fn output_at_point(&self, pos: Point<f64, Logical>) -> Option<smithay::output::Output> {
        let px = pos.x.floor() as i32;
        let py = pos.y.floor() as i32;
        self.space
            .outputs()
            .find(|o| {
                self.space.output_geometry(o).is_some_and(|g| {
                    px >= g.loc.x
                        && px < g.loc.x + g.size.w
                        && py >= g.loc.y
                        && py < g.loc.y + g.size.h
                })
            })
            .cloned()
            .or_else(|| self.primary_output())
    }

    /// Returns the output hosting `window` (by center point, mapped overlap, or active/primary fallback).
    pub fn output_for_window(&self, window: &Window) -> Option<smithay::output::Output> {
        if let Some(geo) = self.space.element_geometry(window) {
            let cx = geo.loc.x + geo.size.w / 2;
            let cy = geo.loc.y + geo.size.h / 2;
            if let Some(o) = self.space.outputs().find(|o| {
                self.space.output_geometry(o).is_some_and(|g| {
                    cx >= g.loc.x
                        && cx < g.loc.x + g.size.w
                        && cy >= g.loc.y
                        && cy < g.loc.y + g.size.h
                })
            }) {
                return Some(o.clone());
            }
        }
        self.space
            .outputs_for_element(window)
            .into_iter()
            .next()
            .or_else(|| self.output_at_point(self.pointer_location))
    }

    /// Returns the output currently hosting `surface`.
    pub fn output_for_surface(&self, surface: &WlSurface) -> Option<smithay::output::Output> {
        self.space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == surface))
            .and_then(|w| self.output_for_window(w))
            .or_else(|| self.output_at_point(self.pointer_location))
    }

    /// Returns the global origin `(loc.x, loc.y)` of the currently active shell output.
    pub fn active_output_origin(&self) -> Point<i32, Logical> {
        self.primary_output()
            .and_then(|o| self.space.output_geometry(&o))
            .map(|g| g.loc)
            .unwrap_or_default()
    }

    /// Converts a global compositor space coordinate into `active_output`-local coordinates.
    pub fn shell_local_point(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let origin = self.active_output_origin();
        Point::from((pos.x - origin.x as f64, pos.y - origin.y as f64))
    }

    /// Switches `shell.active_output` when the pointer crosses onto a different monitor.
    pub fn maybe_switch_active_output_at(&mut self, pos: Point<f64, Logical>, allow_switch: bool) {
        if !allow_switch {
            return;
        }
        if let Some(out) = self.output_at_point(pos) {
            let name = out.name();
            if !self.shell.active_output.is_empty() && self.shell.active_output != name {
                let _ = self.shell.set_active_output(&name, &self.theme);
            }
        }
    }

    /// Computes usable desktop work area for `output`, accounting for TopBar, active-output Dock,
    /// and any `zwlr_layer_shell_v1` exclusive zones.
    pub fn work_area_for_output(
        &self,
        output: &smithay::output::Output,
    ) -> Rectangle<i32, Logical> {
        let geo = self
            .space
            .output_geometry(output)
            .unwrap_or_else(|| Rectangle::from_size(self.shell.output_size));
        let out_w = geo.size.w.max(640);
        let out_h = geo.size.h.max(480);
        let top = self.theme.shell.topbar_height;
        let has_dock = !self.shell.dock_auto_hide
            && (self.shell.active_output.is_empty() || output.name() == self.shell.active_output);
        let bottom_reserve = if has_dock {
            self.theme.shell.dock_height + self.theme.shell.dock_bottom_margin + 8
        } else {
            0
        };
        let work_h = (out_h - top - bottom_reserve).max(240);
        let mut work = Rectangle::new((geo.loc.x, geo.loc.y + top).into(), (out_w, work_h).into());
        let zone = smithay::desktop::layer_map_for_output(output).non_exclusive_zone();
        if zone.size.w > 0 && zone.size.h > 0 {
            let zx0 = geo.loc.x + zone.loc.x;
            let zy0 = geo.loc.y + zone.loc.y;
            let zx1 = zx0 + zone.size.w;
            let zy1 = zy0 + zone.size.h;
            let x0 = work.loc.x.max(zx0);
            let y0 = work.loc.y.max(zy0);
            let x1 = (work.loc.x + work.size.w).min(zx1);
            let y1 = (work.loc.y + work.size.h).min(zy1);
            if x1 > x0 && y1 > y0 {
                work = Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into());
            }
        }
        work
    }

    /// Renders `zwlr_layer_shell_v1` surfaces on `output` matching `layers` in front-to-back order.
    pub fn build_layer_elements(
        &self,
        renderer: &mut GlesRenderer,
        output: &smithay::output::Output,
        out_scale: f64,
        layers: &[smithay::wayland::shell::wlr_layer::Layer],
    ) -> Vec<WaylandSurfaceRenderElement<GlesRenderer>> {
        let map = smithay::desktop::layer_map_for_output(output);
        let mut out = Vec::new();
        for layer_kind in layers {
            for layer in map.layers_on(*layer_kind).rev() {
                if let Some(geo) = map.layer_geometry(layer) {
                    let elems = AsRenderElements::<GlesRenderer>::render_elements::<
                        WaylandSurfaceRenderElement<GlesRenderer>,
                    >(
                        layer,
                        renderer,
                        geo.loc.to_physical_precise_round(out_scale),
                        Scale::from(out_scale),
                        1.0,
                    );
                    out.extend(elems);
                }
            }
        }
        out
    }

    fn active_output_or_primary_name(&self) -> String {
        if !self.shell.active_output.is_empty() {
            return self.shell.active_output.clone();
        }
        self.primary_output()
            .map(|o| o.name())
            .unwrap_or_else(|| "default".to_string())
    }

    fn is_window_modal_child_of(&self, child: &Window, parent: &Window) -> bool {
        if let (Some(c_tl), Some(p_wl)) = (child.toplevel(), parent.wl_surface()) {
            if c_tl.parent().is_some_and(|p| p == *p_wl) {
                return true;
            }
        }
        if let (Some(c_x11), Some(p_x11)) = (child.x11_surface(), parent.x11_surface()) {
            if c_x11.is_transient_for() == Some(p_x11.window_id()) {
                return true;
            }
        }
        false
    }

    /// Returns true if `output_name` has an active top-most fullscreen window (or its modal dialog)
    /// without hiding TopBar/Dock on other outputs.
    pub fn has_fullscreen_window_on(&self, output_name: &str) -> bool {
        if self.greeter_mode {
            return true;
        }
        if self.shell.overlay != crate::shell::ActiveOverlay::None {
            return false;
        }
        let Some((fs_win, _, _)) = self.fullscreen_windows.get(output_name) else {
            return false;
        };
        let has_outputs = self.space.outputs().next().is_some();
        let top_on_out = if has_outputs {
            self.space.elements().rev().find(|w| {
                self.output_for_window(w)
                    .is_some_and(|o| o.name() == output_name)
            })
        } else {
            self.space.elements().last()
        };
        let Some(top_on_out) = top_on_out else {
            return false;
        };
        top_on_out == fs_win || self.is_window_modal_child_of(top_on_out, fs_win)
    }

    /// Returns true if the compositor is in greeter mode or an active fullscreen window covers the active output.
    pub fn has_fullscreen_window(&self) -> bool {
        if self.greeter_mode {
            return true;
        }
        if self.shell.overlay != crate::shell::ActiveOverlay::None {
            return false;
        }
        let name = self.active_output_or_primary_name();
        self.has_fullscreen_window_on(&name)
    }

    /// Returns the top-most fullscreen window on `output_name` eligible for direct scanout.
    pub fn active_fullscreen_window_on(&self, output_name: &str) -> Option<Window> {
        if !self.has_fullscreen_window_on(output_name) {
            return None;
        }
        let (win, _, _) = self.fullscreen_windows.get(output_name)?;
        let has_outputs = self.space.outputs().next().is_some();
        let top_on_out = if has_outputs {
            self.space.elements().rev().find(|w| {
                self.output_for_window(w)
                    .is_some_and(|o| o.name() == output_name)
            })
        } else {
            self.space.elements().last()
        }?;
        (top_on_out == win).then(|| win.clone())
    }

    /// Returns true if the compositor draws a server-side titlebar above `window`.
    pub fn window_has_ssd(&self, window: &Window) -> bool {
        if self.greeter_mode {
            return false;
        }
        if self
            .fullscreen_windows
            .values()
            .any(|(w, _, _)| w == window)
        {
            return false;
        }
        if let Some(tl) = window.toplevel() {
            let sid = surface_window_id(tl.wl_surface());
            return self.ssd_wayland_windows.contains(&sid);
        }
        if let Some(x11) = window.x11_surface() {
            return !x11.is_override_redirect() && !x11.is_fullscreen() && x11.is_decorated();
        }
        false
    }

    /// Returns the SSD titlebar height in logical px for `window` (`0` for CSD/fullscreen windows).
    pub fn ssd_titlebar_height(&self, window: &Window) -> i32 {
        if self.window_has_ssd(window) {
            crate::ssd::SSD_TITLEBAR_H
        } else {
            0
        }
    }

    /// Returns true if `window` is currently in maximized state.
    pub fn window_is_maximized(&self, window: &Window) -> bool {
        if let Some(tl) = window.toplevel() {
            return tl.with_pending_state(|s| {
                s.states
                    .contains(wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized)
            });
        }
        if let Some(x11) = window.x11_surface() {
            return x11.is_maximized();
        }
        false
    }

    /// Returns the actual rendered client bounding box in logical space (`bbox_from_surface_tree`
    /// for Wayland SSD windows so residual CSD shadow geometry insets do not misalign the titlebar).
    pub fn window_client_visual_geometry(
        &self,
        window: &Window,
    ) -> Option<smithay::utils::Rectangle<i32, Logical>> {
        let win_loc = self.space.element_location(window)?;
        if self.window_has_ssd(window) {
            if let Some(tl) = window.toplevel() {
                let surf_bbox = smithay::desktop::utils::bbox_from_surface_tree(
                    tl.wl_surface(),
                    (0, 0),
                );
                if surf_bbox.size.w > 0 && surf_bbox.size.h > 0 {
                    return Some(smithay::utils::Rectangle::new(
                        win_loc - window.geometry().loc + surf_bbox.loc,
                        surf_bbox.size,
                    ));
                }
            }
        }
        self.space.element_geometry(window)
    }

    /// Returns the vertical distance from `space.element_location(win).y` up to the top edge of
    /// its SSD titlebar (accounting for any nonzero `win.geometry().loc.y` inset).
    pub fn ssd_top_inset(&self, window: &Window) -> i32 {
        if !self.window_has_ssd(window) {
            return 0;
        }
        let extra = self
            .space
            .element_location(window)
            .zip(self.window_client_visual_geometry(window))
            .map_or(0, |(loc, vis)| (loc.y - vis.loc.y).max(0));
        crate::ssd::SSD_TITLEBAR_H + extra
    }

    /// Returns outer window frame bounds including the SSD titlebar when present.
    pub fn window_frame_geometry(
        &self,
        window: &Window,
    ) -> Option<smithay::utils::Rectangle<i32, Logical>> {
        self.window_client_visual_geometry(window)
            .map(|geo| crate::ssd::ssd_frame_rect(geo, self.window_has_ssd(window)))
    }

    /// Returns `(min_size, max_size)` limits declared by a Wayland or XWayland window (`0` = unbounded).
    pub fn window_size_limits(
        &self,
        window: &Window,
    ) -> (
        smithay::utils::Size<i32, Logical>,
        smithay::utils::Size<i32, Logical>,
    ) {
        if let Some(tl) = window.toplevel() {
            return smithay::wayland::compositor::with_states(tl.wl_surface(), |states| {
                let mut cached =
                    states.cached_state.get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                let cur = cached.current();
                (cur.min_size, cur.max_size)
            });
        }
        if let Some(x11) = window.x11_surface() {
            return (
                x11.min_size().unwrap_or_default(),
                x11.max_size().unwrap_or_default(),
            );
        }
        ((0, 0).into(), (0, 0).into())
    }

    /// Returns true if the window locks its minimum and maximum size to identical non-zero bounds.
    pub fn window_is_fixed_size(&self, window: &Window) -> bool {
        let (min_sz, max_sz) = self.window_size_limits(window);
        min_sz.w > 0 && min_sz.h > 0 && max_sz == min_sz
    }

    /// Pushes an SSD window down below the top bar if its titlebar would otherwise overlap it.
    pub fn ensure_ssd_below_topbar(&mut self, window: &Window) {
        if !self.window_has_ssd(window) {
            return;
        }
        let work = self
            .output_for_window(window)
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| self.work_area());
        let min_y = work.loc.y + self.ssd_top_inset(window);
        if let Some(loc) = self.space.element_location(window) {
            if loc.y < min_y {
                self.space.map_element(window.clone(), (loc.x, min_y), false);
            }
        }
        for anim in &mut self.window_open_anims {
            if &anim.window == window && anim.target.y < min_y {
                anim.target.y = min_y;
            }
        }
    }

    fn record_window_snapshot(
        &mut self,
        renderer: &GlesRenderer,
        win: &Window,
        wkey: u64,
        visual_geo: Rectangle<i32, Logical>,
    ) {
        let Some(wl_surf) = win.wl_surface() else {
            return;
        };
        let ctx_id = renderer.context_id();
        let captured = with_renderer_surface_state(wl_surf.as_ref(), |states| {
            let commit = states.current_commit();
            if self
                .window_snapshots
                .get(&wkey)
                .is_some_and(|s| s.commit == commit && s.visual_geo == visual_geo)
            {
                return None;
            }
            let tex = states.texture::<GlesTexture>(ctx_id)?.clone();
            let buf_scale = states.buffer_scale();
            let buf_transform = states.buffer_transform();
            let src = states
                .view()
                .map(|v| v.src)
                .or_else(|| states.buffer_size().map(|sz| Rectangle::from_size(sz.to_f64())));
            Some(CachedWindowSnapshot {
                tex_buf: TextureBuffer::from_texture(renderer, tex, buf_scale, buf_transform, None),
                visual_geo,
                src,
                commit,
            })
        })
        .flatten();
        if let Some(snap) = captured {
            self.window_snapshots.insert(wkey, snap);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_window_render_pass(
        &mut self,
        renderer: &mut GlesRenderer,
        win: &Window,
        win_loc: Point<i32, Logical>,
        out_origin: Point<i32, Logical>,
        out_scale: f64,
        hide_shell: bool,
        is_topmost: bool,
        is_focused: bool,
        dx: i32,
        dy: i32,
        scale_xy: Option<(Point<i32, Logical>, f64, f64)>,
        alpha: f32,
        hovered_btn: Option<crate::ssd::SsdButton>,
        active_keys: &mut Vec<u64>,
        out: &mut Vec<WindowSceneElement>,
        record_snapshot: bool,
    ) -> bool {
        let rel_render_loc = win_loc + Point::from((dx, dy)) - win.geometry().loc - out_origin;
        let win_elems = AsRenderElements::<GlesRenderer>::render_elements::<
            WaylandSurfaceRenderElement<GlesRenderer>,
        >(
            win,
            renderer,
            rel_render_loc.to_physical_precise_round(out_scale),
            Scale::from(out_scale),
            alpha,
        );
        if win_elems.is_empty() {
            return false;
        }
        let scale_phys = scale_xy.map(|(origin_rel, sx, sy)| {
            (origin_rel.to_physical_precise_round(out_scale), Scale::from((sx, sy)))
        });
        for we in win_elems {
            if let Some((origin_phys, sc)) = scale_phys {
                out.push(WindowSceneElement::ScaledWindow(
                    RescaleRenderElement::from_element(we, origin_phys, sc),
                ));
            } else {
                out.push(WindowSceneElement::Window(we));
            }
        }

        let Some(wkey) = crate::shell::shadow_window_key(win) else {
            return true;
        };
        active_keys.push(wkey);
        let Some(base_geo) = self.window_client_visual_geometry(win) else {
            return true;
        };
        if record_snapshot && scale_xy.is_none() && alpha >= 0.99 {
            self.record_window_snapshot(renderer, win, wkey, base_geo);
        }
        if hide_shell {
            return true;
        }

        let shifted_geo = Rectangle::new(base_geo.loc + Point::from((dx, dy)), base_geo.size);
        let has_ssd = self.window_has_ssd(win);
        if has_ssd {
            let (title, _) = crate::handlers::window_title_and_app_id(win);
            let maximized = self.window_is_maximized(win);
            if let Some(tb_elem) = self.ssd_cache.render_titlebar_element(
                renderer,
                wkey,
                shifted_geo,
                out_origin,
                out_scale,
                title.as_deref().unwrap_or("RageOS"),
                is_focused,
                maximized,
                hovered_btn,
                &self.theme,
                &mut self.ssd_fonts,
                alpha,
            ) {
                if let Some((origin_phys, sc)) = scale_phys {
                    out.push(WindowSceneElement::ScaledShell(
                        RescaleRenderElement::from_element(tb_elem, origin_phys, sc),
                    ));
                } else {
                    out.push(WindowSceneElement::Shell(tb_elem));
                }
            }
        }
        let frame_geo = crate::ssd::ssd_frame_rect(shifted_geo, has_ssd);
        let rel_frame = Rectangle::new(frame_geo.loc - out_origin, frame_geo.size);
        if let Some(sh) = self.shell.window_shadow_element_for(
            wkey,
            rel_frame,
            is_topmost,
            &self.theme,
            alpha,
        ) {
            let sh_elem = crate::shell::ShellRenderElement::Glass(sh);
            if let Some((origin_phys, sc)) = scale_phys {
                out.push(WindowSceneElement::ScaledShell(
                    RescaleRenderElement::from_element(sh_elem, origin_phys, sc),
                ));
            } else {
                out.push(WindowSceneElement::Shell(sh_elem));
            }
        }
        true
    }

    /// Builds z-ordered render elements (client surface, SSD titlebar, shadow) from top-most to bottom-most,
    /// applying GPU-accelerated open, close, minimize, geometry morph, and workspace slide transitions.
    pub fn build_window_scene_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &smithay::output::Output,
        out_scale: f64,
        hide_shell: bool,
    ) -> Vec<WindowSceneElement> {
        let now = Instant::now();
        let out_geo = self.space.output_geometry(output).unwrap_or_default();
        let windows: Vec<Window> = self.space.elements().rev().cloned().collect();
        let focused_key = self
            .focused_window()
            .and_then(|w| crate::shell::shadow_window_key(&w));
        let mut active_keys = Vec::with_capacity(windows.len() + self.minimize_anims.len());
        let mut out = Vec::with_capacity(windows.len() * 4 + 8);

        let slide_info = self.workspace_slide.as_ref().map(|s| {
            let t = (now.duration_since(s.started).as_secs_f32()
                / s.duration.as_secs_f32().max(0.001))
            .clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - t).powi(3);
            let w = out_geo.size.w.max(320) as f32;
            let in_dx = ((s.direction as f32 * w) * (1.0 - ease)).round() as i32;
            let out_dx = (-(s.direction as f32 * w) * ease).round() as i32;
            let out_alpha = 1.0 - 0.15 * ease;
            (in_dx, out_dx, out_alpha, s.prev_windows.clone())
        });
        let slide_in_dx = slide_info.as_ref().map_or(0, |(dx, _, _, _)| *dx);

        // 0. Render X11 override-redirect popups/menus above regular windows (excluded from Alt+Tab/Overview).
        if !self.session_locked && self.shell.overlay != crate::shell::ActiveOverlay::LockScreen {
            for (or_win, or_loc) in self.override_redirect_windows.iter().rev() {
                let rel = *or_loc - or_win.geometry().loc - out_geo.loc;
                let or_elems = AsRenderElements::<GlesRenderer>::render_elements::<
                    WaylandSurfaceRenderElement<GlesRenderer>,
                >(
                    or_win,
                    renderer,
                    rel.to_physical_precise_round(out_scale),
                    Scale::from(out_scale),
                    1.0,
                );
                for we in or_elems {
                    out.push(WindowSceneElement::Window(we));
                }
            }
        }

        // 1. Render fade-and-shrink snapshots of recently closed windows on top of underlying windows.
        for ca in &self.closing_window_anims {
            let t = (now.duration_since(ca.started).as_secs_f32()
                / ca.duration.as_secs_f32().max(0.001))
            .clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - t).powi(3);
            let alpha = (1.0 - ease).clamp(0.0, 1.0);
            let scale = 1.0 - 0.06 * ease as f64;
            let vg = ca.snapshot.visual_geo;
            let rel_loc = vg.loc - out_geo.loc;
            let center_rel = Point::from((rel_loc.x + vg.size.w / 2, rel_loc.y + vg.size.h / 2));
            let tex_el = crate::shell::ShellRenderElement::Tex(
                TextureRenderElement::from_texture_buffer(
                    rel_loc.to_f64().to_physical(out_scale),
                    &ca.snapshot.tex_buf,
                    Some(alpha),
                    ca.snapshot.src,
                    Some(vg.size),
                    Kind::Unspecified,
                ),
            );
            out.push(WindowSceneElement::ScaledShell(
                RescaleRenderElement::from_element(
                    tex_el,
                    center_rel.to_physical_precise_round(out_scale),
                    Scale::from(scale),
                ),
            ));
        }

        // 2. Render actively minimizing windows gliding into their Dock icon.
        let min_out: Vec<WindowMinimizeAnim> = self
            .minimize_anims
            .iter()
            .filter(|m| !m.restoring)
            .cloned()
            .collect();
        for ma in min_out {
            let t = (now.duration_since(ma.started).as_secs_f32()
                / ma.duration.as_secs_f32().max(0.001))
            .clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - t).powi(3);
            let scale = (1.0 - 0.75 * ease) as f64;
            let alpha = (1.0 - ease).clamp(0.0, 1.0);
            let fg = ma.from_geo;
            let from_c = Point::from((fg.loc.x + fg.size.w / 2, fg.loc.y + fg.size.h / 2));
            let cur_cx = from_c.x as f32 + (ma.dock_point.x - from_c.x) as f32 * ease;
            let cur_cy = from_c.y as f32 + (ma.dock_point.y - from_c.y) as f32 * ease;
            let cur_center = Point::from((cur_cx.round() as i32, cur_cy.round() as i32));
            let delta = cur_center - from_c;
            let center_rel = cur_center - out_geo.loc;
            let _ = self.push_window_render_pass(
                renderer,
                &ma.window,
                fg.loc,
                out_geo.loc,
                out_scale,
                hide_shell,
                false,
                false,
                delta.x,
                delta.y,
                Some((center_rel, scale, scale)),
                alpha,
                None,
                &mut active_keys,
                &mut out,
                false,
            );
        }

        // 3. Render mapped windows (open scale+fade, unminimize glide, geometry morph, workspace slide).
        for (idx, win) in windows.iter().enumerate() {
            let Some(win_loc) = self.space.element_location(win) else {
                continue;
            };
            let wkey = crate::shell::shadow_window_key(win);
            let is_focused = wkey.is_some_and(|wk| focused_key.map_or(idx == 0, |fk| fk == wk));
            let hovered_btn = wkey.and_then(|wk| {
                self.ssd_hovered.and_then(|h| {
                    (h.window_key == wk).then_some(h.part).and_then(|p| match p {
                        crate::ssd::SsdPart::Button(b) => Some(b),
                        _ => None,
                    })
                })
            });

            let mut dx = slide_in_dx;
            let mut dy = 0_i32;
            let mut alpha = 1.0_f32;
            let mut scale_xy: Option<(Point<i32, Logical>, f64, f64)> = None;

            if let Some(ma) = self
                .minimize_anims
                .iter()
                .find(|m| m.restoring && &m.window == win)
                .cloned()
            {
                let t = (now.duration_since(ma.started).as_secs_f32()
                    / ma.duration.as_secs_f32().max(0.001))
                .clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - t).powi(3);
                let sc = (0.25 + 0.75 * ease) as f64;
                alpha = ease.clamp(0.0, 1.0);
                let cur_geo = self
                    .window_client_visual_geometry(win)
                    .unwrap_or_else(|| Rectangle::new(win_loc, win.geometry().size));
                let target_c = Point::from((
                    cur_geo.loc.x + cur_geo.size.w / 2,
                    cur_geo.loc.y + cur_geo.size.h / 2,
                ));
                let cur_cx = ma.dock_point.x as f32 + (target_c.x - ma.dock_point.x) as f32 * ease;
                let cur_cy = ma.dock_point.y as f32 + (target_c.y - ma.dock_point.y) as f32 * ease;
                let cur_center = Point::from((cur_cx.round() as i32, cur_cy.round() as i32));
                let delta = cur_center - target_c;
                dx += delta.x;
                dy += delta.y;
                let origin_rel = cur_center + Point::from((slide_in_dx, 0)) - out_geo.loc;
                scale_xy = Some((origin_rel, sc, sc));
            } else if let Some(ga) = self.geom_anims.iter().find(|g| &g.window == win).cloned() {
                let t = (now.duration_since(ga.started).as_secs_f32()
                    / ga.duration.as_secs_f32().max(0.001))
                .clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - t).powi(4);
                let ix = (ga.from_geo.loc.x as f32 + (ga.to_geo.loc.x - ga.from_geo.loc.x) as f32 * ease).round() as i32;
                let iy = (ga.from_geo.loc.y as f32 + (ga.to_geo.loc.y - ga.from_geo.loc.y) as f32 * ease).round() as i32;
                let iw = (ga.from_geo.size.w as f32 + (ga.to_geo.size.w - ga.from_geo.size.w) as f32 * ease).round().max(1.0) as f64;
                let ih = (ga.from_geo.size.h as f32 + (ga.to_geo.size.h - ga.from_geo.size.h) as f32 * ease).round().max(1.0) as f64;
                let cur_geo = self
                    .window_client_visual_geometry(win)
                    .unwrap_or_else(|| Rectangle::new(win_loc, win.geometry().size));
                let delta_x = ix - cur_geo.loc.x;
                let delta_y = iy - cur_geo.loc.y;
                dx += delta_x;
                dy += delta_y;
                let sx = iw / cur_geo.size.w.max(1) as f64;
                let sy = ih / cur_geo.size.h.max(1) as f64;
                let origin_rel = Point::from((ix + slide_in_dx, iy)) - out_geo.loc;
                scale_xy = Some((origin_rel, sx, sy));
            } else if let Some(oa_idx) = self.window_open_anims.iter().position(|a| &a.window == win) {
                let started = self.window_open_anims[oa_idx].started;
                let duration = self.window_open_anims[oa_idx].duration;
                let start_tp = match started {
                    Some(s) => s,
                    None => {
                        let has_content = win.geometry().size.w > 0
                            && win.geometry().size.h > 0
                            && win.wl_surface().is_some_and(|s| {
                                with_renderer_surface_state(s.as_ref(), |rs| rs.buffer().is_some())
                                    .unwrap_or(false)
                            });
                        if !has_content {
                            continue;
                        }
                        self.window_open_anims[oa_idx].started = Some(now);
                        now
                    }
                };
                let elapsed = now.duration_since(start_tp).as_secs_f32();
                let t = (elapsed / duration.as_secs_f32().max(0.001)).clamp(0.0, 1.0);
                let p = 1.0 - (1.0 - t).powi(5);
                alpha = (elapsed / 0.14).clamp(0.0, 1.0);
                let sc = (0.94 + 0.06 * p) as f64;
                dy += ((1.0 - p) * 14.0).round() as i32;
                let base_geo = self
                    .window_client_visual_geometry(win)
                    .unwrap_or_else(|| Rectangle::new(win_loc, win.geometry().size));
                let center_rel = Point::from((
                    base_geo.loc.x + dx + base_geo.size.w / 2,
                    base_geo.loc.y + dy + base_geo.size.h / 2,
                )) - out_geo.loc;
                scale_xy = Some((center_rel, sc, sc));
            }

            self.push_window_render_pass(
                renderer,
                win,
                win_loc,
                out_geo.loc,
                out_scale,
                hide_shell,
                idx == 0,
                is_focused,
                dx,
                dy,
                scale_xy,
                alpha,
                hovered_btn,
                &mut active_keys,
                &mut out,
                true,
            );
        }

        // 4. Render previous workspace windows sliding offscreen during workspace transition.
        if let Some((_, out_dx, out_alpha, prev_wins)) = slide_info {
            for (pw, pw_loc) in &prev_wins {
                let _ = self.push_window_render_pass(
                    renderer,
                    pw,
                    *pw_loc,
                    out_geo.loc,
                    out_scale,
                    hide_shell,
                    false,
                    false,
                    out_dx,
                    0,
                    None,
                    out_alpha,
                    None,
                    &mut active_keys,
                    &mut out,
                    false,
                );
            }
        }

        self.ssd_cache.retain_keys(&active_keys);
        self.shell.retain_window_shadows(&active_keys);
        self.window_snapshots.retain(|k, _| {
            active_keys.contains(k)
        });
        out
    }

    /// Re-fits any active fullscreen windows when output resolution or topology changes.
    pub fn sync_fullscreen_windows(&mut self) {
        let entries: Vec<(String, FullscreenWindowState)> = self
            .fullscreen_windows
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (out_name, (win, _, _)) in entries {
            let geom = self
                .space
                .outputs()
                .find(|o| o.name() == out_name)
                .and_then(|o| self.space.output_geometry(o))
                .unwrap_or_else(|| Rectangle::from_size(self.shell.output_size));
            self.window_open_anims.retain(|a| a.window != win);
            self.space.map_element(win.clone(), geom.loc, false);
            if let Some(tl) = win.toplevel() {
                tl.with_pending_state(|state| {
                    state
                        .states
                        .set(wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen);
                    state.size = Some(geom.size);
                });
                tl.send_configure();
            } else if let Some(x11) = win.x11_surface() {
                let _ = x11.set_fullscreen(true);
                let _ = x11.configure(Some(geom));
            }
        }
    }

    /// Invokes SNI `Activate` on a tray item (used by the native fallback tray menu).
    pub fn trigger_tray_activate(&self, bus_name: String, object_path: String) {
        std::thread::spawn(move || {
            let _ = futures_lite::future::block_on(async move {
                let conn = zbus::Connection::session().await?;
                if call_sni_point_method(&conn, &bus_name, &object_path, "Activate", 0, 0)
                    .await
                    .is_err()
                {
                    let _ = call_sni_point_method(
                        &conn,
                        &bus_name,
                        &object_path,
                        "SecondaryActivate",
                        0,
                        0,
                    )
                    .await;
                }
                Ok::<(), zbus::Error>(())
            });
        });
    }

    /// Executes an interactive StatusNotifierItem click or DBusMenu fetch on a background thread.
    pub fn trigger_tray_click(&self, action: TrayClickAction) {
        let tx = self.tray_menu_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = futures_lite::future::block_on(async move {
                let conn = zbus::Connection::session().await?;
                let want_menu = action.is_right_click
                    || (action.item.item_is_menu && action.item.menu_path.is_some());
                if want_menu {
                    let candidates = collect_dbusmenu_candidates(&conn, &action.item).await;
                    for menu_path in candidates {
                        if let Some(items) =
                            fetch_dbusmenu_items(&conn, &action.item.bus_name, &menu_path).await
                        {
                            if !items.is_empty() {
                                if tx
                                    .send((
                                        format!("tray:{}", action.item.service),
                                        action.anchor_x,
                                        items,
                                    ))
                                    .is_ok()
                                {
                                    wake.notify();
                                }
                                return Ok::<(), zbus::Error>(());
                            }
                        }
                    }
                    // Never invoke SNI `ContextMenu` on right-click so third-party apps do not paint
                    // external popup windows outside the compositor's native menu styling.
                    if action.is_right_click {
                        let title = if !action.item.title.trim().is_empty() {
                            action.item.title.trim().to_string()
                        } else if !action.item.id.trim().is_empty() {
                            action.item.id.trim().to_string()
                        } else {
                            "Application".to_string()
                        };
                        let fallback = vec![
                            PopupMenuItem::header(title),
                            PopupMenuItem::item(
                                "Open",
                                PopupAction::TrayActivate {
                                    bus_name: action.item.bus_name.clone(),
                                    object_path: action.item.object_path.clone(),
                                },
                            ),
                        ];
                        if tx
                            .send((
                                format!("tray:{}", action.item.service),
                                action.anchor_x,
                                fallback,
                            ))
                            .is_ok()
                        {
                            wake.notify();
                        }
                        return Ok(());
                    }
                    let _ = call_sni_point_method(
                        &conn,
                        &action.item.bus_name,
                        &action.item.object_path,
                        "Activate",
                        action.x,
                        action.y,
                    )
                    .await;
                    return Ok(());
                }

                if call_sni_point_method(
                    &conn,
                    &action.item.bus_name,
                    &action.item.object_path,
                    "Activate",
                    action.x,
                    action.y,
                )
                .await
                .is_err()
                {
                    if let Some(menu_path) = action.item.menu_path.as_deref() {
                        if let Some(items) =
                            fetch_dbusmenu_items(&conn, &action.item.bus_name, menu_path).await
                        {
                            if !items.is_empty() {
                                let _ = tx.send((
                                    format!("tray:{}", action.item.service),
                                    action.anchor_x,
                                    items,
                                ));
                            }
                        }
                    }
                }
                Ok::<(), zbus::Error>(())
            });
        });
    }

    /// Sends a `com.canonical.dbusmenu.Event("clicked")` notification for a selected tray menu item.
    pub fn trigger_tray_menu_event(&self, bus_name: String, menu_path: String, item_id: i32) {
        std::thread::spawn(move || {
            let _ = futures_lite::future::block_on(async move {
                let conn = zbus::Connection::session().await?;
                let proxy = zbus::Proxy::new(
                    &conn,
                    bus_name.as_str(),
                    menu_path.as_str(),
                    "com.canonical.dbusmenu",
                )
                .await?;
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as u32)
                    .unwrap_or(0);
                let _ = proxy
                    .call_method(
                        "Event",
                        &(item_id, "clicked", zbus::zvariant::Value::from(""), ts),
                    )
                    .await;
                Ok::<(), zbus::Error>(())
            });
        });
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
            self.space.map_element(w.clone(), loc, false);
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

        let from_app = !exclude_app_id.is_empty();
        let save_target = if from_app {
            crate::shell::ScreenshotSaveTarget::FileOnly
        } else {
            crate::shell::ScreenshotSaveTarget::FileAndClipboard
        };

        match mode {
            "interactive" => {
                self.shell
                    .begin_screenshot_interactive(resolved_path, include_pointer, from_app);
            }
            "region" => {
                self.shell.begin_screenshot_select_configured(
                    crate::shell::ScreenshotSelectMode::Region,
                    resolved_path,
                    include_pointer,
                    0,
                    save_target,
                    from_app,
                );
            }
            "window" => {
                self.shell.begin_screenshot_select_configured(
                    crate::shell::ScreenshotSelectMode::Window,
                    resolved_path,
                    include_pointer,
                    0,
                    save_target,
                    from_app,
                );
            }
            _ => {
                self.pending_screenshot = Some(PendingScreenshot {
                    req: ScreenshotRequest {
                        path: resolved_path,
                        crop: None,
                        include_pointer,
                        target_window_key: None,
                        save_target,
                        suppress_preview_card: from_app,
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
                    target_window_key: done.target_window_key,
                    save_target: done.save_target,
                    suppress_preview_card: done.suppress_preview_card,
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

    /// Immediately restores screenshot-hidden windows and offloads unpremultiply + PNG write + clipboard to a background thread.
    pub fn dispatch_screenshot_save(
        &mut self,
        captured: Option<CapturedOffscreenRgba>,
        pending: PendingScreenshot,
    ) {
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.restore_windows_after_screenshot(serial);
        let Some(mut shot) = captured else {
            self.finish_screenshot(pending, false);
            return;
        };
        let done_tx = self.screenshot_done_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            if shot.transparent_bg {
                for px in shot.bytes.as_chunks_mut::<4>().0 {
                    let a = px[3];
                    if a > 0 && a < 255 {
                        let af = a as u16;
                        px[0] = ((px[0] as u16 * 255) / af).min(255) as u8;
                        px[1] = ((px[1] as u16 * 255) / af).min(255) as u8;
                        px[2] = ((px[2] as u16 * 255) / af).min(255) as u8;
                    }
                }
            }
            let path = std::path::PathBuf::from(&pending.req.path);
            let saved = match rage_ui::save_rgba_png_cropped(
                &path,
                shot.width,
                shot.height,
                &shot.bytes,
                false,
                shot.phys_crop,
            ) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(path = %pending.req.path, %err, "Failed to save screenshot PNG");
                    false
                }
            };
            if saved {
                match pending.req.save_target {
                    crate::shell::ScreenshotSaveTarget::ClipboardOnly => {
                        if let Ok(bytes) = std::fs::read(&path) {
                            rage_ui::clipboard_set_png_bytes(bytes);
                        }
                        let _ = std::fs::remove_file(&path);
                    }
                    crate::shell::ScreenshotSaveTarget::FileAndClipboard => {
                        rage_ui::clipboard_set_png_file(&path);
                    }
                    crate::shell::ScreenshotSaveTarget::FileOnly => {}
                }
            }
            if let Some(tx) = pending.reply_tx {
                let _ = tx.send(saved);
            }
            let _ = done_tx.send(ScreenshotCompleted {
                path: pending.req.path,
                saved,
                save_target: pending.req.save_target,
                suppress_preview_card: pending.req.suppress_preview_card,
            });
            wake.notify();
        });
    }

    /// Completes a framebuffer screenshot job synchronously on failure/fallback.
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
    }

    pub fn has_pending_screenshot(&self) -> bool {
        self.pending_screenshot.is_some()
    }

    pub fn take_screenshot_request(&mut self) -> Option<PendingScreenshot> {
        self.pending_screenshot.take()
    }

    /// Consumes pending cursor status dirty flag for idle frame skipping.
    pub fn take_cursor_dirty(&mut self) -> bool {
        std::mem::take(&mut self.cursor_dirty)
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

    /// Records a user-initiated shell action (tray or notification interaction) that may
    /// legitimately trigger an external `xdg_activation_v1` request shortly afterwards.
    pub fn note_shell_activation_intent(&mut self) {
        self.last_shell_activation_at = Some(Instant::now());
    }

    pub fn shell_activation_grace_active(&self) -> bool {
        self.last_shell_activation_at
            .is_some_and(|t| t.elapsed() <= Duration::from_secs(2))
    }

    fn check_idle_autolock(&mut self) {
        self.idle_inhibitors.retain(|s| s.is_alive());
        let has_visible_inhibitor = self.idle_inhibitors.iter().any(|surf| {
            self.space.elements().any(|w| {
                if w.wl_surface().is_some_and(|root| root.as_ref() == surf) {
                    return true;
                }
                let mut ancestor = smithay::wayland::compositor::get_parent(surf);
                while let Some(p) = ancestor {
                    if w.wl_surface().is_some_and(|root| root.as_ref() == &p) {
                        return true;
                    }
                    ancestor = smithay::wayland::compositor::get_parent(&p);
                }
                false
            })
        });
        if !self.session_locked
            && !has_visible_inhibitor
            && self.last_input_at.elapsed() >= Duration::from_secs(600)
        {
            self.shell.toggle_overlay(crate::shell::ActiveOverlay::LockScreen);
            self.set_session_locked(true);
        }
    }

    pub fn flush_pending_dmabuf_imports(&mut self, renderer: &mut GlesRenderer) {
        if self.pending_dmabuf_imports.is_empty() {
            return;
        }
        use smithay::backend::renderer::ImportDma;
        for (mut dmabuf, notifier) in self.pending_dmabuf_imports.drain(..) {
            match renderer.import_dmabuf(&mut dmabuf, None) {
                Ok(_) => {
                    let _ = notifier.successful::<Self>();
                }
                Err(err) => {
                    tracing::warn!(?err, "Rejected invalid DMA-BUF import");
                    notifier.failed();
                }
            }
        }
    }

    pub fn teardown_xwayland(&mut self) {
        self.xwm = None;
        self.xwayland_display = None;
        if let Ok(mut g) = self.xwayland_display_shared.lock() {
            *g = None;
        }
        self.override_redirect_windows.clear();
        let x11_wins: Vec<Window> = self
            .space
            .elements()
            .filter(|w| w.x11_surface().is_some())
            .cloned()
            .collect();
        for w in x11_wins {
            if let Some(key) = window_key(&w) {
                self.pre_maximize_geom.remove(&key);
                self.pre_minimize_loc.remove(&key);
                self.window_workspaces.remove(&key);
                self.window_snapshots.remove(&key);
            }
            self.space.unmap_elem(&w);
        }
        self.minimized_windows.retain(|w| w.x11_surface().is_none());
        self.sync_shell_windows();
    }

    pub fn ack_sleep_lock_if_pending(&mut self) {
        if self.pending_sleep_lock_ack {
            self.pending_sleep_lock_ack = false;
            let _ = self.sleep_lock_ack_tx.send(());
        }
    }

    /// Sends a boolean preference setter call to `org.rageos.Theme` on the shared session D-Bus worker.
    pub fn push_theme_bool_dbus(&self, method: &'static str, value: bool) {
        rage_sys::dbus_clients::push_theme_bool(method, value);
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
    let layout_arg = layout.to_string();
    let cfg_root = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")));
    std::thread::spawn(move || {
        if let Some(cfg_root) = cfg_root {
            let ini = format!(
                "[Settings]\ngtk-application-prefer-dark-theme={}\ngtk-icon-theme-name=RageOS\ngtk-decoration-layout={}\n",
                if dark { 1 } else { 0 },
                layout_arg
            );
            for dir in ["gtk-3.0", "gtk-4.0"] {
                let p = cfg_root.join(dir);
                if std::fs::create_dir_all(&p).is_ok() {
                    let _ = std::fs::write(p.join("settings.ini"), &ini);
                }
            }
        }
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

fn spawn_theme_sync(wake: WakeSignal) -> mpsc::Receiver<ThemeSnapshot> {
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
                        if tx.send(snap).is_ok() {
                            wake.notify();
                        }
                        break;
                    }
                }
                async_io::Timer::after(Duration::from_millis(200)).await;
            }

            use futures_lite::StreamExt;
            while let Some(msg) = stream.next().await {
                if let Ok(snap) = msg.body().deserialize::<ThemeSnapshot>() {
                    if tx.send(snap).is_err() {
                        break;
                    }
                    wake.notify();
                }
            }
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

fn spawn_notification_bridge(
    wake: WakeSignal,
) -> (
    mpsc::Receiver<NotificationEvent>,
    mpsc::Sender<crate::shell::NotifShellCommand>,
) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use futures_lite::StreamExt;
        let backoffs_ms = [500u64, 1000, 2000, 5000];
        let mut backoff_idx = 0usize;
        loop {
            let receiver_alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let alive_flag = receiver_alive.clone();
            let tx_round = tx.clone();
            let wake_round = wake.clone();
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
                    .call::<_, _, Vec<NotificationRecord>>("GetNotifications", &())
                    .await
                {
                    for rec in initial {
                        if tx_round.send(NotificationEvent::Pushed(Box::new(rec))).is_err() {
                            alive_flag.store(false, std::sync::atomic::Ordering::Relaxed);
                            return Ok::<(), zbus::Error>(());
                        }
                        wake_round.notify();
                    }
                }
                let mut pushed = proxy.receive_signal("NotificationPushed").await?;
                let mut closed = proxy.receive_signal("NotificationClosed").await?;
                let tx_pushed = tx_round.clone();
                let tx_closed = tx_round;
                let wake_pushed = wake_round.clone();
                let wake_closed = wake_round;
                let alive_p = alive_flag.clone();
                let alive_c = alive_flag;
                let push_fut = async move {
                    while let Some(msg) = pushed.next().await {
                        if let Ok((rec,)) = msg.body().deserialize::<(NotificationRecord,)>() {
                            if tx_pushed.send(NotificationEvent::Pushed(Box::new(rec))).is_err() {
                                alive_p.store(false, std::sync::atomic::Ordering::Relaxed);
                                break;
                            }
                            wake_pushed.notify();
                        }
                    }
                };
                let close_fut = async move {
                    while let Some(msg) = closed.next().await {
                        if let Ok((id, _reason)) = msg.body().deserialize::<(u32, u32)>() {
                            if tx_closed.send(NotificationEvent::Closed(id)).is_err() {
                                alive_c.store(false, std::sync::atomic::Ordering::Relaxed);
                                break;
                            }
                            wake_closed.notify();
                        }
                    }
                };
                futures_lite::future::zip(push_fut, close_fut).await;
                Ok::<(), zbus::Error>(())
            });
            if !receiver_alive.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let wait = backoffs_ms[backoff_idx.min(backoffs_ms.len() - 1)];
            backoff_idx = (backoff_idx + 1).min(backoffs_ms.len() - 1);
            std::thread::sleep(Duration::from_millis(wait));
        }
    });

    let (cmd_tx, cmd_rx) = mpsc::channel::<crate::shell::NotifShellCommand>();
    std::thread::spawn(move || {
        futures_lite::future::block_on(async move {
            let mut cached_conn: Option<zbus::Connection> = None;
            while let Ok(cmd) = cmd_rx.recv() {
                let mut attempts = 0u8;
                while attempts < 2 {
                    attempts += 1;
                    if cached_conn.is_none() {
                        cached_conn = zbus::Connection::session().await.ok();
                    }
                    let Some(conn) = cached_conn.as_ref() else {
                        break;
                    };
                    let res = match &cmd {
                        crate::shell::NotifShellCommand::InvokeAction { id, action_key } => conn
                            .call_method(
                                Some(THEME_SERVICE),
                                "/org/freedesktop/Notifications",
                                Some("org.freedesktop.Notifications"),
                                "InvokeAction",
                                &(id, action_key.as_str()),
                            )
                            .await,
                        crate::shell::NotifShellCommand::Dismiss { id, reason } => conn
                            .call_method(
                                Some(THEME_SERVICE),
                                "/org/freedesktop/Notifications",
                                Some("org.freedesktop.Notifications"),
                                "DismissNotification",
                                &(id, reason),
                            )
                            .await,
                    };
                    if res.is_ok() {
                        break;
                    }
                    cached_conn = None;
                }
            }
        });
    });

    (rx, cmd_tx)
}

pub fn decode_sni_icon_pixmap(
    pixmaps: &[(i32, i32, Vec<u8>)],
    target_px: i32,
) -> Option<PremulImage> {
    let valid = pixmaps.iter().filter(|(w, h, data)| {
        *w > 0
            && *h > 0
            && *w <= 2048
            && *h <= 2048
            && usize::try_from(*w)
                .ok()
                .and_then(|uw| {
                    usize::try_from(*h)
                        .ok()
                        .and_then(|uh| uw.checked_mul(uh)?.checked_mul(4))
                })
                == Some(data.len())
    });
    let chosen = valid
        .clone()
        .filter(|(w, _, _)| *w >= target_px)
        .min_by_key(|(w, _, _)| *w)
        .or_else(|| valid.max_by_key(|(w, _, _)| *w))?;

    let (sw, sh, src) = (chosen.0, chosen.1, &chosen.2);
    let has_visible = src.as_chunks::<4>().0.iter().any(|px| px[0] > 0);
    if !has_visible {
        return None;
    }

    let tw = target_px.max(8);
    let th = target_px.max(8);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for dy in 0..th {
        let y0 = (dy * sh) / th;
        let y1 = (((dy + 1) * sh) / th).max(y0 + 1).min(sh);
        for dx in 0..tw {
            let x0 = (dx * sw) / tw;
            let x1 = (((dx + 1) * sw) / tw).max(x0 + 1).min(sw);
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;
            let mut sum_a = 0u32;
            let mut count = 0u32;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * sw + sx) * 4) as usize;
                    let a = u32::from(src[i]);
                    let r = (u32::from(src[i + 1]) * a + 127) / 255;
                    let g = (u32::from(src[i + 2]) * a + 127) / 255;
                    let b = (u32::from(src[i + 3]) * a + 127) / 255;
                    sum_b += b;
                    sum_g += g;
                    sum_r += r;
                    sum_a += a;
                    count += 1;
                }
            }
            let c = count.max(1);
            let oi = ((dy * tw + dx) * 4) as usize;
            out[oi] = (sum_b / c) as u8;
            out[oi + 1] = (sum_g / c) as u8;
            out[oi + 2] = (sum_r / c) as u8;
            out[oi + 3] = (sum_a / c) as u8;
        }
    }
    Some(PremulImage {
        width: tw,
        height: th,
        data: out,
    })
}

fn resolve_tray_icon_from_name(
    icon_name: &str,
    theme_path: Option<&str>,
    target_px: i32,
) -> Option<PremulImage> {
    let clean = icon_name.trim();
    if clean.is_empty() {
        return None;
    }
    let as_path = std::path::Path::new(clean);
    if as_path.is_file() {
        if let Some(img) = load_image_file(as_path, target_px, target_px, true) {
            return Some(img);
        }
    }
    if let Some(dir) = theme_path.filter(|d| !d.trim().is_empty()) {
        for ext in ["", ".png", ".svg"] {
            let candidate = std::path::Path::new(dir).join(format!("{clean}{ext}"));
            if candidate.is_file() {
                if let Some(img) = load_image_file(&candidate, target_px, target_px, true) {
                    return Some(img);
                }
            }
        }
    }
    load_cached_icon(&[clean], target_px, None)
}

pub fn strip_menu_mnemonic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

struct DbusMenuProps {
    label: String,
    item_type: String,
    visible: bool,
    enabled: bool,
    is_submenu: bool,
    toggle_state: Option<i32>,
}

/// Unwraps nested `zvariant::Value::Value` containers returned inside `a{sv}` / `av`.
fn unwrap_variant<'a>(mut v: &'a zbus::zvariant::Value<'a>) -> &'a zbus::zvariant::Value<'a> {
    while let zbus::zvariant::Value::Value(inner) = v {
        v = inner.as_ref();
    }
    v
}

/// Extracts `com.canonical.dbusmenu` node properties from an `a{sv}` dictionary.
fn extract_dbusmenu_props(val: &zbus::zvariant::Value<'_>) -> DbusMenuProps {
    let mut props = DbusMenuProps {
        label: String::new(),
        item_type: String::new(),
        visible: true,
        enabled: true,
        is_submenu: false,
        toggle_state: None,
    };
    let zbus::zvariant::Value::Dict(dict) = unwrap_variant(val) else {
        return props;
    };
    for (k, v) in dict.iter() {
        let zbus::zvariant::Value::Str(ks) = unwrap_variant(k) else {
            continue;
        };
        let v = unwrap_variant(v);
        match ks.as_str() {
            "label" => {
                if let zbus::zvariant::Value::Str(s) = v {
                    props.label = strip_menu_mnemonic(s.as_str());
                }
            }
            "type" => {
                if let zbus::zvariant::Value::Str(s) = v {
                    props.item_type = s.as_str().to_string();
                }
            }
            "visible" => {
                if let zbus::zvariant::Value::Bool(b) = v {
                    props.visible = *b;
                }
            }
            "enabled" => {
                if let zbus::zvariant::Value::Bool(b) = v {
                    props.enabled = *b;
                }
            }
            "children-display" => {
                if let zbus::zvariant::Value::Str(s) = v {
                    props.is_submenu = s.as_str() == "submenu";
                }
            }
            "toggle-state" => match v {
                zbus::zvariant::Value::I32(n) => props.toggle_state = Some(*n),
                zbus::zvariant::Value::U32(n) => props.toggle_state = Some(*n as i32),
                _ => {}
            },
            _ => {}
        }
    }
    props
}

fn parse_dbusmenu_node(
    val: &zbus::zvariant::Value<'_>,
    bus_name: &str,
    menu_path: &str,
    out: &mut Vec<PopupMenuItem>,
    indent: &str,
) {
    let zbus::zvariant::Value::Structure(s) = unwrap_variant(val) else {
        return;
    };
    let fields = s.fields();
    if fields.len() < 3 {
        return;
    }
    let item_id = match unwrap_variant(&fields[0]) {
        zbus::zvariant::Value::I32(v) => *v,
        zbus::zvariant::Value::U32(v) => *v as i32,
        _ => return,
    };

    let props = extract_dbusmenu_props(&fields[1]);
    if !props.visible {
        return;
    }
    if props.item_type == "separator" {
        if !out.last().is_some_and(|it| it.is_separator) {
            out.push(PopupMenuItem::separator());
        }
        return;
    }

    let children = match unwrap_variant(&fields[2]) {
        zbus::zvariant::Value::Array(arr) => Some(arr),
        _ => None,
    };
    let has_children = children.is_some_and(|arr| !arr.is_empty());

    if !props.label.is_empty() {
        let prefix = if props.toggle_state == Some(1) { "✓ " } else { "" };
        let full_label = format!("{indent}{prefix}{}", props.label);
        if !props.enabled {
            out.push(PopupMenuItem::disabled(full_label));
        } else if props.is_submenu && has_children {
            out.push(PopupMenuItem::header(full_label));
        } else {
            let action = PopupAction::TrayMenuEvent {
                bus_name: bus_name.to_string(),
                menu_path: menu_path.to_string(),
                item_id,
            };
            let lower = props.label.to_ascii_lowercase();
            if lower == "quit"
                || lower == "exit"
                || lower == "выход"
                || lower.starts_with("quit ")
                || lower.starts_with("exit ")
            {
                out.push(PopupMenuItem::destructive(full_label, action));
            } else {
                out.push(PopupMenuItem::item(full_label, action));
            }
        }
    }

    if let Some(children) = children {
        let next_indent = if props.label.is_empty() {
            indent.to_string()
        } else {
            format!("{indent}  ")
        };
        for child in children.iter() {
            parse_dbusmenu_node(child, bus_name, menu_path, out, &next_indent);
        }
    }
}

/// Calls `com.canonical.dbusmenu.GetLayout` at the requested depth and trims edge separators.
async fn query_dbusmenu_layout(
    proxy: &zbus::Proxy<'_>,
    bus_name: &str,
    menu_path: &str,
    depth: i32,
) -> Option<Vec<PopupMenuItem>> {
    let reply = proxy
        .call_method("GetLayout", &(0i32, depth, Vec::<&str>::new()))
        .await
        .ok()?;
    let (_rev, root): DbusMenuLayoutPayload = reply.body().deserialize().ok()?;
    let mut out = Vec::new();
    for child in &root.2 {
        parse_dbusmenu_node(child, bus_name, menu_path, &mut out, "");
    }
    while out.first().is_some_and(|it| it.is_separator) {
        out.remove(0);
    }
    while out.last().is_some_and(|it| it.is_separator) {
        out.pop();
    }
    Some(out)
}

async fn fetch_dbusmenu_items(
    conn: &zbus::Connection,
    bus_name: &str,
    menu_path: &str,
) -> Option<Vec<PopupMenuItem>> {
    let builder = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
        .destination(bus_name)
        .ok()?
        .path(menu_path)
        .ok()?
        .interface("com.canonical.dbusmenu")
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No);
    let proxy = builder.build().await.ok()?;
    let need_update = proxy
        .call_method("AboutToShow", &(0i32,))
        .await
        .ok()
        .and_then(|r| r.body().deserialize::<bool>().ok())
        .unwrap_or(false);
    if need_update {
        async_io::Timer::after(Duration::from_millis(25)).await;
    }
    let mut items = query_dbusmenu_layout(&proxy, bus_name, menu_path, 3).await?;
    if items.is_empty() {
        async_io::Timer::after(Duration::from_millis(25)).await;
        items = query_dbusmenu_layout(&proxy, bus_name, menu_path, 3).await?;
    }
    Some(items)
}

/// Reads the SNI `Menu` property as either `ObjectPath` or `String`.
async fn read_sni_menu_path(proxy: &zbus::Proxy<'_>) -> Option<String> {
    if let Ok(path) = proxy
        .get_property::<zbus::zvariant::OwnedObjectPath>("Menu")
        .await
    {
        let s = path.as_str().trim().to_string();
        if !s.is_empty() && s != "/" {
            return Some(s);
        }
    }
    if let Ok(path) = proxy.get_property::<String>("Menu").await {
        let s = path.trim().to_string();
        if !s.is_empty() && s != "/" {
            return Some(s);
        }
    }
    None
}

/// Collects deduplicated candidate DBusMenu object paths for a tray item.
async fn collect_dbusmenu_candidates(conn: &zbus::Connection, item: &TrayItem) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |p: String| {
        if !p.is_empty() && p != "/" && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(stored) = &item.menu_path {
        push_unique(stored.clone());
    }
    if let Some(sni_proxy) = build_sni_proxy(conn, &item.bus_name, &item.object_path).await {
        if let Some(live) = read_sni_menu_path(&sni_proxy).await {
            push_unique(live);
        }
    }
    for common in [
        "/MenuBar",
        "/com/canonical/dbusmenu",
        "/StatusNotifierItem/menu",
        "/Menu",
    ] {
        push_unique(common.to_string());
    }
    out
}

async fn call_sni_point_method(
    conn: &zbus::Connection,
    bus_name: &str,
    object_path: &str,
    method: &str,
    x: i32,
    y: i32,
) -> zbus::Result<()> {
    let mut last_err = None;
    for iface in ["org.kde.StatusNotifierItem", "org.freedesktop.StatusNotifierItem"] {
        match zbus::Proxy::new(conn, bus_name, object_path, iface).await {
            Ok(proxy) => match proxy.call_method(method, &(x, y)).await {
                Ok(_) => return Ok(()),
                Err(e) => last_err = Some(e),
            },
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or(zbus::Error::Failure("SNI invocation failed".into())))
}

async fn build_sni_proxy<'a>(
    conn: &'a zbus::Connection,
    dest: &'a str,
    path: &'a str,
) -> Option<zbus::Proxy<'a>> {
    for iface in ["org.kde.StatusNotifierItem", "org.freedesktop.StatusNotifierItem"] {
        let Ok(builder) = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
            .destination(dest)
            .and_then(|b| b.path(path))
            .and_then(|b| b.interface(iface))
            .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        else {
            continue;
        };
        if let Ok(proxy) = builder.build().await {
            if proxy.get_property::<String>("Id").await.is_ok()
                || proxy.get_property::<String>("Title").await.is_ok()
            {
                return Some(proxy);
            }
        }
    }
    None
}

async fn resolve_tray_items(conn: &zbus::Connection, raw_items: Vec<String>) -> Vec<TrayItem> {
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
        let Some(proxy) = build_sni_proxy(conn, &dest, &path).await else {
            continue;
        };
        let id = proxy
            .get_property::<String>("Id")
            .await
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| dest.clone());
        let title = proxy
            .get_property::<String>("Title")
            .await
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let icon_name = proxy
            .get_property::<String>("IconName")
            .await
            .ok()
            .unwrap_or_default();
        let icon_theme_path = proxy
            .get_property::<String>("IconThemePath")
            .await
            .ok();
        let pixmaps = proxy
            .get_property::<Vec<(i32, i32, Vec<u8>)>>("IconPixmap")
            .await
            .unwrap_or_default();
        let icon_pixmap = decode_sni_icon_pixmap(&pixmaps, 16)
            .or_else(|| resolve_tray_icon_from_name(&icon_name, icon_theme_path.as_deref(), 16));
        let menu_path = read_sni_menu_path(&proxy).await;
        let item_is_menu = proxy
            .get_property::<bool>("ItemIsMenu")
            .await
            .unwrap_or(false);

        if out.iter().any(|existing: &TrayItem| existing.service == raw) {
            continue;
        }
        out.push(TrayItem {
            service: raw,
            bus_name: dest,
            object_path: path,
            id,
            title,
            icon_pixmap,
            menu_path,
            item_is_menu,
        });
    }
    out
}

fn spawn_tray_sync(wake: WakeSignal) -> mpsc::Receiver<Vec<TrayItem>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            let conn = zbus::Connection::session().await?;
            use futures_lite::StreamExt;

            loop {
                let mut connected_proxy = None;
                for dest in ["org.kde.StatusNotifierWatcher", THEME_SERVICE] {
                    let Ok(builder) = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&conn)
                        .destination(dest)
                        .and_then(|b| b.path("/StatusNotifierWatcher"))
                        .and_then(|b| b.interface("org.kde.StatusNotifierWatcher"))
                        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                    else {
                        continue;
                    };
                    if let Ok(proxy) = builder.build().await {
                        if proxy
                            .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                            .await
                            .is_ok()
                        {
                            connected_proxy = Some(proxy);
                            break;
                        }
                    }
                }
                let Some(proxy) = connected_proxy else {
                    async_io::Timer::after(Duration::from_millis(500)).await;
                    continue;
                };
                let _ = proxy
                    .call_method(
                        "RegisterStatusNotifierHost",
                        &("org.rageos.StatusNotifierHost",),
                    )
                    .await;
                if let Ok(items) = proxy
                    .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                    .await
                {
                    let resolved = resolve_tray_items(&conn, items).await;
                    if tx.send(resolved).is_err() {
                        return Ok::<(), zbus::Error>(());
                    }
                    wake.notify();
                }

                let Ok(watcher_signals) = proxy.receive_all_signals().await else {
                    async_io::Timer::after(Duration::from_millis(500)).await;
                    continue;
                };
                let watcher_events = watcher_signals.filter_map(|msg| {
                    let member = msg.header().member().map(|m| m.as_str().to_string())?;
                    matches!(
                        member.as_str(),
                        "StatusNotifierItemRegistered" | "StatusNotifierItemUnregistered"
                    )
                    .then_some(member)
                });
                let item_rule = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .interface("org.kde.StatusNotifierItem")
                    .ok()
                    .map(|b| b.build());
                let item_events = if let Some(rule) = item_rule {
                    zbus::MessageStream::for_match_rule(rule, &conn, Some(32))
                        .await
                        .ok()
                        .map(|s| {
                            s.filter_map(|res| {
                                let msg = res.ok()?;
                                let member =
                                    msg.header().member().map(|m| m.as_str().to_string())?;
                                matches!(
                                    member.as_str(),
                                    "NewIcon" | "NewAttentionIcon" | "NewTitle" | "NewStatus"
                                )
                                .then_some(member)
                            })
                            .boxed()
                        })
                } else {
                    None
                };

                let mut events = match item_events {
                    Some(item_stream) => futures_lite::stream::or(watcher_events.boxed(), item_stream).boxed(),
                    None => watcher_events.boxed(),
                };

                while let Some(member) = events.next().await {
                    if let Ok(items) = proxy
                        .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                        .await
                    {
                        let expected_len = items.len();
                        let mut resolved = resolve_tray_items(&conn, items.clone()).await;
                        if member == "StatusNotifierItemRegistered" && resolved.len() < expected_len {
                            async_io::Timer::after(Duration::from_millis(120)).await;
                            if let Ok(retry_items) = proxy
                                .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                                .await
                            {
                                resolved = resolve_tray_items(&conn, retry_items).await;
                            }
                        }
                        if tx.send(resolved).is_err() {
                            return Ok::<(), zbus::Error>(());
                        }
                        wake.notify();
                    }
                }
                async_io::Timer::after(Duration::from_millis(250)).await;
            }
        });
    });
    rx
}

struct ShellDbusService {
    cmd_tx: mpsc::Sender<ShellDbusCommand>,
    screenshot_status: Arc<Mutex<ScreenshotStatus>>,
    xwayland_display_shared: Arc<Mutex<Option<u32>>>,
    wake: WakeSignal,
}

#[zbus::interface(name = "org.rageos.Shell")]
impl ShellDbusService {
    fn get_xwayland_display(&self) -> String {
        self.xwayland_display_shared
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|d| format!(":{d}"))
            .unwrap_or_default()
    }
    fn capture_screen(&self, path: String) -> bool {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self
            .cmd_tx
            .send(ShellDbusCommand::CaptureScreenSync { path, reply_tx })
            .is_err()
        {
            return false;
        }
        self.wake.notify();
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
        let sent = self
            .cmd_tx
            .send(ShellDbusCommand::StartScreenshot {
                mode,
                path,
                include_pointer,
                exclude_app_id,
            })
            .is_ok();
        if sent {
            self.wake.notify();
        }
        sent
    }

    fn poll_screenshot_result(&self) -> (String, String) {
        if let Ok(guard) = self.screenshot_status.lock() {
            (guard.state.clone(), guard.path.clone())
        } else {
            ("idle".into(), String::new())
        }
    }

    fn refresh_apps(&self) -> bool {
        let sent = self.cmd_tx.send(ShellDbusCommand::RefreshApps).is_ok();
        if sent {
            self.wake.notify();
        }
        sent
    }

    fn set_display_mode(&self, width: i32, height: i32) -> bool {
        if width < 640 || height < 480 {
            return false;
        }
        let sent = self
            .cmd_tx
            .send(ShellDbusCommand::SetDisplayMode(width, height))
            .is_ok();
        if sent {
            self.wake.notify();
        }
        sent
    }

    fn show_confirm_dialog(&self, action: String) -> bool {
        let sent = self
            .cmd_tx
            .send(ShellDbusCommand::ShowConfirmDialog(action))
            .is_ok();
        if sent {
            self.wake.notify();
        }
        sent
    }

    fn show_wifi_password_modal(&self, ssid: String, security: String) -> bool {
        if ssid.trim().is_empty() {
            return false;
        }
        let sent = self
            .cmd_tx
            .send(ShellDbusCommand::ShowWifiPasswordModal { ssid, security })
            .is_ok();
        if sent {
            self.wake.notify();
        }
        sent
    }

    fn start_screen_cast(&self, _source_type: u32, target_name: String) -> (String, u32) {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self
            .cmd_tx
            .send(ShellDbusCommand::StartScreenCast {
                target_name,
                reply_tx,
            })
            .is_err()
        {
            return (String::new(), 0);
        }
        self.wake.notify();
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| (String::new(), 0))
    }

    fn stop_screen_cast(&self, stream_id: String) -> bool {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self
            .cmd_tx
            .send(ShellDbusCommand::StopScreenCast {
                stream_id,
                reply_tx,
            })
            .is_err()
        {
            return false;
        }
        self.wake.notify();
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or(false)
    }
}

fn spawn_shell_dbus_service(
    screenshot_status: Arc<Mutex<ScreenshotStatus>>,
    xwayland_display_shared: Arc<Mutex<Option<u32>>>,
    wake: WakeSignal,
) -> mpsc::Receiver<ShellDbusCommand> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for attempt in 0..10 {
            let tx_c = tx.clone();
            let status_c = screenshot_status.clone();
            let xw_c = xwayland_display_shared.clone();
            let wake_c = wake.clone();
            let res = futures_lite::future::block_on(async move {
                let conn = zbus::connection::Builder::session()?
                    .name(SHELL_SERVICE)?
                    .serve_at(
                        SHELL_PATH,
                        ShellDbusService {
                            cmd_tx: tx_c,
                            screenshot_status: status_c,
                            xwayland_display_shared: xw_c,
                            wake: wake_c,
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

/// Watches `org.freedesktop.login1` (`PrepareForSleep` + `Session::Lock`) with a delay sleep inhibitor
/// so laptops finish locking and rendering `LockScreen` before systemd enters suspend.
fn spawn_logind_sleep_lock_watcher(
    wake: WakeSignal,
    ack_rx: mpsc::Receiver<()>,
) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = futures_lite::future::block_on(async move {
            use futures_lite::StreamExt;
            let conn = zbus::Connection::system().await?;
            let mgr = rage_sys::dbus_clients::LogindManagerProxy::new(&conn).await?;
            let mut inhibit_fd: Option<zbus::zvariant::OwnedFd> = mgr
                .inhibit("sleep", "RageOS", "Lock screen before suspend", "delay")
                .await
                .ok();

            let proxy = zbus::Proxy::new(
                &conn,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            )
            .await?;
            let mut sleep_stream = proxy.receive_signal("PrepareForSleep").await?;

            let sess_lock_stream = match mgr.get_session_by_pid(std::process::id()).await {
                Ok(sess_path) => {
                    if let Ok(sp) = zbus::Proxy::new(
                        &conn,
                        "org.freedesktop.login1",
                        sess_path,
                        "org.freedesktop.login1.Session",
                    )
                    .await
                    {
                        sp.receive_signal("Lock").await.ok()
                    } else {
                        None
                    }
                }
                Err(_) => None,
            };

            enum LogindEvent {
                Sleep(bool),
                Lock,
            }

            let sleep_ev = (&mut sleep_stream).filter_map(|msg| {
                msg.body()
                    .deserialize::<bool>()
                    .ok()
                    .map(LogindEvent::Sleep)
            });

            if let Some(mut lstream) = sess_lock_stream {
                let lock_ev = (&mut lstream).map(|_| LogindEvent::Lock);
                let mut merged = futures_lite::stream::or(sleep_ev.boxed(), lock_ev.boxed());
                while let Some(ev) = merged.next().await {
                    match ev {
                        LogindEvent::Sleep(true) => {
                            while ack_rx.try_recv().is_ok() {}
                            if tx.send(()).is_err() {
                                break;
                            }
                            wake.notify();
                            let _ = ack_rx.recv_timeout(Duration::from_millis(400));
                            inhibit_fd = None;
                        }
                        LogindEvent::Sleep(false) => {
                            if inhibit_fd.is_none() {
                                inhibit_fd = mgr
                                    .inhibit("sleep", "RageOS", "Lock screen before suspend", "delay")
                                    .await
                                    .ok();
                            }
                        }
                        LogindEvent::Lock => {
                            if tx.send(()).is_err() {
                                break;
                            }
                            wake.notify();
                        }
                    }
                }
            } else {
                let mut sleep_only = sleep_ev.boxed();
                while let Some(LogindEvent::Sleep(going_to_sleep)) = sleep_only.next().await {
                    if going_to_sleep {
                        while ack_rx.try_recv().is_ok() {}
                        if tx.send(()).is_err() {
                            break;
                        }
                        wake.notify();
                        let _ = ack_rx.recv_timeout(Duration::from_millis(400));
                        inhibit_fd = None;
                    } else if inhibit_fd.is_none() {
                        inhibit_fd = mgr
                            .inhibit("sleep", "RageOS", "Lock screen before suspend", "delay")
                            .await
                            .ok();
                    }
                }
            }
            drop(inhibit_fd);
            Ok::<(), zbus::Error>(())
        });
    });
    rx
}

fn spawn_polkit_sync(wake: WakeSignal) -> mpsc::Receiver<PolkitEvent> {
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
                    if !cookie.is_empty()
                        && tx
                            .send(PolkitEvent::Prompt {
                                cookie,
                                user,
                                action_id,
                                message,
                            })
                            .is_ok()
                    {
                        wake.notify();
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
                            wake.notify();
                        }
                    }
                    Some("PolkitDismissed") => {
                        if let Ok((cookie,)) = msg.body().deserialize::<(String,)>() {
                            if tx.send(PolkitEvent::Dismissed(cookie)).is_err() {
                                break;
                            }
                            wake.notify();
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

smithay::render_elements! {
    pub ScreenshotElements<=smithay::backend::renderer::gles::GlesRenderer>;
    Shell=crate::shell::ShellRenderElement,
    Win=smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<
        smithay::backend::renderer::gles::GlesRenderer,
    >,
    Scene=crate::state::WindowSceneElement,
}

pub struct CapturedOffscreenRgba {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub phys_crop: Option<(u32, u32, u32, u32)>,
    pub transparent_bg: bool,
}

/// Renders an offscreen framebuffer from `elems` and copies raw RGBA8888 bytes for async PNG encoding.
#[allow(clippy::too_many_arguments)]
pub fn capture_offscreen_elements_rgba<E>(
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
    out_phys: smithay::utils::Size<i32, smithay::utils::Physical>,
    out_scale: f64,
    clear_color: [f32; 4],
    elems: &[E],
    logical_crop: Option<rage_ui::Rect>,
    transparent_bg: bool,
) -> Option<CapturedOffscreenRgba>
where
    E: smithay::backend::renderer::element::RenderElement<
        smithay::backend::renderer::gles::GlesRenderer,
    >,
{
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::renderer::{
        gles::GlesTexture, utils::draw_render_elements, Bind, ExportMem, Frame, Offscreen, Renderer,
    };
    use smithay::utils::{Buffer as BufferCoord, Rectangle, Size, Transform};

    let buf_sz: Size<i32, BufferCoord> = Size::from((out_phys.w.max(1), out_phys.h.max(1)));
    let full_dmg = [Rectangle::from_size(out_phys)];
    let region = Rectangle::from_size(buf_sz);
    let phys_crop = logical_crop.map(|r| {
        let max_w = out_phys.w.max(1) as u32;
        let max_h = out_phys.h.max(1) as u32;
        let x = ((r.x as f64 * out_scale).round().max(0.0) as u32).min(max_w.saturating_sub(1));
        let y = ((r.y as f64 * out_scale).round().max(0.0) as u32).min(max_h.saturating_sub(1));
        let w = ((r.w as f64 * out_scale).round().max(1.0) as u32).min(max_w - x);
        let h = ((r.h as f64 * out_scale).round().max(1.0) as u32).min(max_h - y);
        (x, y, w, h)
    });
    match Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, buf_sz)
        .and_then(|mut shot_tex| {
            let mut target = renderer.bind(&mut shot_tex)?;
            {
                let mut frame = renderer.render(&mut target, out_phys, Transform::Normal)?;
                let _ = frame.clear(clear_color.into(), &full_dmg);
                let _ = draw_render_elements(&mut frame, out_scale, elems, &full_dmg);
                let _ = frame.finish()?;
            }
            let mapping = renderer.copy_framebuffer(&target, region, Fourcc::Abgr8888)?;
            let bytes = renderer.map_texture(&mapping)?.to_vec();
            Ok(CapturedOffscreenRgba {
                width: out_phys.w.max(1) as u32,
                height: out_phys.h.max(1) as u32,
                bytes,
                phys_crop,
                transparent_bg,
            })
        }) {
        Ok(cap) => Some(cap),
        Err(err) => {
            tracing::warn!(?err, "Offscreen screenshot render failed");
            None
        }
    }
}

impl RageState {
    /// Captures a single isolated window with rounded shadow over a transparent background into raw RGBA bytes.
    pub fn capture_isolated_window_screenshot_rgba(
        &mut self,
        renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
        output: &smithay::output::Output,
        out_phys: smithay::utils::Size<i32, smithay::utils::Physical>,
        out_scale: f64,
        target_key: u64,
        pending: &PendingScreenshot,
    ) -> Option<CapturedOffscreenRgba> {
        use smithay::backend::renderer::element::{
            surface::WaylandSurfaceRenderElement, AsRenderElements,
        };
        use smithay::utils::Scale;

        let out_geo = self.space.output_geometry(output)?;
        let win = self
            .space
            .elements()
            .find(|w| crate::shell::shadow_window_key(w) == Some(target_key))?
            .clone();
        let win_geo = self.window_client_visual_geometry(&win)?;
        let win_loc = self.space.element_location(&win)?;
        let rel_render_loc = win_loc - win.geometry().loc - out_geo.loc;
        let rel_win_geo = smithay::utils::Rectangle::new(win_geo.loc - out_geo.loc, win_geo.size);

        let win_elems = AsRenderElements::<smithay::backend::renderer::gles::GlesRenderer>::render_elements::<
            WaylandSurfaceRenderElement<smithay::backend::renderer::gles::GlesRenderer>,
        >(
            &win,
            renderer,
            rel_render_loc.to_physical_precise_round(out_scale),
            Scale::from(out_scale),
            1.0,
        );
        let has_ssd = self.window_has_ssd(&win);
        let rel_frame_geo = crate::ssd::ssd_frame_rect(rel_win_geo, has_ssd);
        let shadow = self.shell.single_window_shadow_element(rel_frame_geo, &self.theme);
        let crop = shadow.as_ref().map(|(_, c)| *c).or(pending.req.crop);

        let mut elems: Vec<ScreenshotElements> = Vec::with_capacity(win_elems.len() + 3);
        if pending.req.include_pointer {
            let rel_cursor = Point::from((
                self.pointer_location.x - out_geo.loc.x as f64,
                self.pointer_location.y - out_geo.loc.y as f64,
            ));
            if let Some(cur) = self.shell.cursor_element(
                renderer,
                rel_cursor,
                &self.theme,
                &self.cursor_status,
                false,
                out_scale,
            ) {
                elems.push(ScreenshotElements::Shell(cur));
            }
        }
        elems.extend(win_elems.into_iter().map(ScreenshotElements::Win));
        if has_ssd {
            let (title, _) = crate::handlers::window_title_and_app_id(&win);
            let maximized = self.window_is_maximized(&win);
            if let Some(tb) = self.ssd_cache.render_titlebar_element(
                renderer,
                target_key,
                win_geo,
                out_geo.loc,
                out_scale,
                title.as_deref().unwrap_or("RageOS"),
                true,
                maximized,
                None,
                &self.theme,
                &mut self.ssd_fonts,
                1.0,
            ) {
                elems.push(ScreenshotElements::Shell(tb));
            }
        }
        if let Some((sh, _)) = shadow {
            elems.push(ScreenshotElements::Shell(crate::shell::ShellRenderElement::Glass(sh)));
        }

        capture_offscreen_elements_rgba(
            renderer,
            out_phys,
            out_scale,
            [0.0, 0.0, 0.0, 0.0],
            &elems,
            crop,
            true,
        )
    }

    /// Captures a pending screenshot into raw RGBA bytes (isolated single window when `target_window_key` is set, else full scene).
    #[allow(clippy::too_many_arguments)]
    pub fn capture_scene_screenshot_rgba(
        &mut self,
        renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
        output: &smithay::output::Output,
        out_phys: smithay::utils::Size<i32, smithay::utils::Physical>,
        out_scale: f64,
        clear_color: [f32; 4],
        hide_shell: bool,
        pending: &PendingScreenshot,
    ) -> Option<CapturedOffscreenRgba> {
        if let Some(wkey) = pending.req.target_window_key {
            if let Some(cap) = self.capture_isolated_window_screenshot_rgba(
                renderer,
                output,
                out_phys,
                out_scale,
                wkey,
                pending,
            ) {
                return Some(cap);
            }
        }
        let shell_elems = if hide_shell {
            Vec::new()
        } else {
            self.shell.render_elements(renderer, &self.theme, out_scale)
        };
        let win_scene = self.build_window_scene_elements(
            renderer,
            output,
            out_scale,
            hide_shell,
        );
        let mut elems: Vec<ScreenshotElements> =
            Vec::with_capacity(shell_elems.len() + win_scene.len() + 3);
        if let Some(nc) = self.shell.night_color_element() {
            elems.push(ScreenshotElements::Shell(nc));
        }
        if pending.req.include_pointer {
            let out_loc = self.space.output_geometry(output).map(|g| g.loc).unwrap_or_default();
            let rel_cursor = Point::from((
                self.pointer_location.x - out_loc.x as f64,
                self.pointer_location.y - out_loc.y as f64,
            ));
            if let Some(cur) = self.shell.cursor_element(
                renderer,
                rel_cursor,
                &self.theme,
                &self.cursor_status,
                hide_shell,
                out_scale,
            ) {
                elems.push(ScreenshotElements::Shell(cur));
            }
        }
        elems.extend(shell_elems.into_iter().map(ScreenshotElements::Shell));
        elems.extend(win_scene.into_iter().map(ScreenshotElements::Scene));
        if let Some(wp) = self.shell.wallpaper_element(renderer) {
            elems.push(ScreenshotElements::Shell(wp));
        }
        capture_offscreen_elements_rgba(
            renderer,
            out_phys,
            out_scale,
            clear_color,
            &elems,
            pending.req.crop,
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_sni_argb_icon_pixmap_to_premul_bgra_16x16() {
        // 32x32 semi-transparent red pixel (ARGB big-endian: [0x80, 0xFF, 0x00, 0x00])
        let mut argb = Vec::with_capacity(32 * 32 * 4);
        for _ in 0..(32 * 32) {
            argb.extend_from_slice(&[0x80, 0xFF, 0x00, 0x00]);
        }
        let img = decode_sni_icon_pixmap(&[(32, 32, argb)], 16).expect("pixmap decodes");
        assert_eq!(img.width, 16);
        assert_eq!(img.height, 16);
        // Premultiplied BGRA little-endian: B=0, G=0, R=128, A=128
        assert_eq!(img.data[0], 0);
        assert_eq!(img.data[1], 0);
        assert_eq!(img.data[2], 128);
        assert_eq!(img.data[3], 128);

        // Fully transparent buffer returns None so text/glyph fallback kicks in
        assert!(decode_sni_icon_pixmap(&[(16, 16, vec![0u8; 16 * 16 * 4])], 16).is_none());
    }

    #[test]
    fn strips_dbusmenu_mnemonics_cleanly() {
        assert_eq!(strip_menu_mnemonic("_Show"), "Show");
        assert_eq!(strip_menu_mnemonic("Show__App"), "Show_App");
        assert_eq!(strip_menu_mnemonic("Показать окно"), "Показать окно");
    }

    #[test]
    fn parses_dbusmenu_layout_with_variant_wrapped_props_and_children() {
        use zbus::zvariant::{self, Value};

        let disabled_item = Value::from((
            1i32,
            HashMap::from([
                ("label", Value::from("1 task running")),
                ("enabled", Value::from(false)),
            ]),
            Vec::<Value<'_>>::new(),
        ));
        let sep_item = Value::from((
            2i32,
            HashMap::from([("type", Value::from("separator"))]),
            Vec::<Value<'_>>::new(),
        ));
        let toggled_item = Value::from((
            3i32,
            HashMap::from([
                ("label", Value::from("_Notifications")),
                ("toggle-state", Value::from(1i32)),
            ]),
            Vec::<Value<'_>>::new(),
        ));
        let hidden_item = Value::from((
            4i32,
            HashMap::from([("label", Value::from("Hidden")), ("visible", Value::from(false))]),
            Vec::<Value<'_>>::new(),
        ));
        let nested_child = Value::from((
            6i32,
            HashMap::from([("label", Value::from("_Nested"))]),
            Vec::<Value<'_>>::new(),
        ));
        let submenu_item = Value::from((
            5i32,
            HashMap::from([
                ("label", Value::from("More")),
                ("children-display", Value::from("submenu")),
            ]),
            vec![nested_child],
        ));
        let quit_item = Value::from((
            7i32,
            HashMap::from([("label", Value::from("_Quit Program"))]),
            Vec::<Value<'_>>::new(),
        ));

        let payload = (
            1u32,
            (
                0i32,
                HashMap::<&str, Value<'_>>::new(),
                vec![
                    disabled_item,
                    sep_item,
                    toggled_item,
                    hidden_item,
                    submenu_item,
                    quit_item,
                ],
            ),
        );

        let ctxt = zvariant::serialized::Context::new_dbus(zvariant::Endian::Little, 0);
        let encoded = zvariant::to_bytes(ctxt, &payload).expect("serialize dbusmenu layout");
        let ((rev, root), _): (DbusMenuLayoutPayload, usize) =
            encoded.deserialize().expect("deserialize DbusMenuLayoutPayload");
        assert_eq!(rev, 1);

        let mut parsed = Vec::new();
        for child in &root.2 {
            parse_dbusmenu_node(child, ":1.99", "/MenuBar", &mut parsed, "");
        }
        assert_eq!(parsed.len(), 6);
        assert_eq!(parsed[0].label, "1 task running");
        assert!(parsed[0].disabled);
        assert_eq!(parsed[0].action, PopupAction::Noop);

        assert!(parsed[1].is_separator);

        assert_eq!(parsed[2].label, "✓ Notifications");
        assert!(!parsed[2].disabled);
        assert_eq!(
            parsed[2].action,
            PopupAction::TrayMenuEvent {
                bus_name: ":1.99".into(),
                menu_path: "/MenuBar".into(),
                item_id: 3,
            }
        );

        assert_eq!(parsed[3].label, "More");
        assert!(parsed[3].is_header);

        assert_eq!(parsed[4].label, "  Nested");
        assert_eq!(
            parsed[4].action,
            PopupAction::TrayMenuEvent {
                bus_name: ":1.99".into(),
                menu_path: "/MenuBar".into(),
                item_id: 6,
            }
        );

        assert_eq!(parsed[5].label, "Quit Program");
        assert!(parsed[5].destructive);
    }

    #[test]
    fn unwraps_double_boxed_variant_node() {
        use zbus::zvariant::Value;

        let inner = Value::from((
            9i32,
            HashMap::from([("label", Value::from("_Open App"))]),
            Vec::<Value<'_>>::new(),
        ));
        let wrapped = Value::Value(Box::new(Value::Value(Box::new(inner))));
        let mut parsed = Vec::new();
        parse_dbusmenu_node(&wrapped, ":1.5", "/com/canonical/dbusmenu", &mut parsed, "");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].label, "Open App");
        assert!(!parsed[0].disabled);
        assert_eq!(
            parsed[0].action,
            PopupAction::TrayMenuEvent {
                bus_name: ":1.5".into(),
                menu_path: "/com/canonical/dbusmenu".into(),
                item_id: 9,
            }
        );
    }

    #[test]
    fn decode_sni_icon_pixmap_rejects_oversized_or_overflow_inputs() {
        // Huge dimensions must be rejected safely without panicking or overflowing usize multiplication.
        assert!(decode_sni_icon_pixmap(&[(i32::MAX, i32::MAX, vec![255; 16])], 16).is_none());
        assert!(decode_sni_icon_pixmap(&[(4096, 4096, vec![255; 16])], 16).is_none());
        assert!(decode_sni_icon_pixmap(&[(-4, 16, vec![255; 16])], 16).is_none());
    }

    #[test]
    fn monotonic_window_ids_never_collide_with_x11_namespace() {
        let a = NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
        let b = NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
        assert_ne!(a, b);
        assert_eq!(a & (1_u64 << 63), 0);
        assert_eq!(b & (1_u64 << 63), 0);
    }
}
