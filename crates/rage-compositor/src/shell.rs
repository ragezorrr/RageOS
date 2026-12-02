use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Command,
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant, UNIX_EPOCH},
};

use rage_sys::{
    audio::{get_sink_volume, set_sink_mute, set_sink_volume, set_source_mute},
    dbus_clients::{
        send_mpris_command, set_bluetooth_powered_dbus, set_wifi_enabled_dbus, system_bus,
        NetworkManagerProxy,
    },
    desktop_apps::{applications_fingerprint, scan_applications, search_applications, DesktopEntry},
    system_info::{
        current_clock_label, current_clock_label_fmt, current_date_and_time, current_username,
        is_live_session, list_backlights, list_local_users, read_battery_info,
        read_network_bar_status, set_backlight_ratio, verify_user_password, BacklightDevice,
        BatteryInfo, NetworkBarStatus,
    },
    trash::{empty_trash, list_trash},
};
use rage_proto::NotificationRecord;
use rage_theme::{Color, DockStyle, RageTheme, ThemeMode, WallpaperFill};
use rage_ui::{
    clipboard_set_png_file, image_dimensions, load_image_file, load_wallpaper_file,
    resolve_asset_path, AuthModel, FontCache, IconKind, PremulImage, Rect, UiInteraction,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::WaylandSurfaceRenderElement,
                Id, Kind,
            },
            gles::{element::PixelShaderElement, GlesPixelProgram, GlesRenderer, Uniform},
            utils::CommitCounter,
        },
    },
    desktop::space::SpaceRenderElements,
    input::{
        keyboard::{keysyms, Keysym},
        pointer::CursorImageStatus,
    },
    reexports::wayland_server::Resource,
    render_elements,
    utils::{Logical, Physical, Point, Rectangle, Size, Transform},
};

use crate::{
    cursor::{CursorShape, CursorTheme},
    shaders::{BackdropTextures, BlurPipeline, BlurredGlassElement, ShellShaders},
    shell_ui::{
        build_nc_display_entries, compute_dock_mag_layout, compute_notification_body_and_height,
        format_relative_notif_time, hit_test_region_handle, region_capture_pill_rect,
        render_dock_buffer, render_notification_toast, render_osd_capsule, render_overlay_buffer,
        render_popup_menu_buffer, render_screenshot_preview_card, render_topbar_buffer,
        render_topbar_scrim, ControlCenterRegions, LaunchpadMetrics, NcDisplayEntry, NcRegionEntry,
        NotificationCenterRegions, PolkitDialogRegions, ScreenshotPreviewRegions,
        ScreenshotToolbarRegions, ToastHitRegions, TopBarRegions, DOCK_HORIZ_OVERHANG,
        DOCK_TOOLTIP_HEADROOM, TOAST_WIDTH,
    },
    wm_ui::{
        render_clipboard_buffer, render_confirm_dialog_buffer, render_not_responding_buffer,
        render_overview_buffer, render_power_splash_buffer, render_switcher_buffer,
        render_wifi_modal_buffer, ClipboardEntry, ClipboardLayout, ConfirmDialogKind,
        ConfirmDialogLayout, ConfirmDialogState, HotCorner, NotRespondingLayout,
        NotRespondingState, OverviewCard, OverviewLayout, PowerSplashState, SwitcherEntry,
        SwitcherLayout, WifiModalLayout, WifiPasswordState,
    },
};
#[cfg(test)]
use crate::wm_ui::render_power_splash_pixels;
#[cfg(test)]
use crate::shell_ui::dock_slot_magnification;

render_elements! {
    pub ShellRenderElement<=GlesRenderer>;
    Frosted=BlurredGlassElement,
    Glass=PixelShaderElement,
    Ui=MemoryRenderBufferRenderElement<GlesRenderer>,
}

/// Interactive shell overlay currently open on top of the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveOverlay {
    #[default]
    None,
    Launcher,
    ControlCenter,
    NotificationCenter,
    LockScreen,
    PolkitAuth,
    ScreenshotSelect,
    WindowSwitcher,
    Overview,
    ClipboardHistory,
    NotResponding,
    ConfirmDialog,
    WifiPassword,
    PowerSplash,
}

/// Interactive capture target mode inside `ActiveOverlay::ScreenshotSelect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotSelectMode {
    Region,
    Window,
}

/// Destination policy chosen inside the compositor screenshot HUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenshotSaveTarget {
    #[default]
    FileAndClipboard,
    ClipboardOnly,
    FileOnly,
}

/// Drag / resize handle around a locked `ScreenshotSelectMode::Region` selection box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionHandle {
    Move,
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// Live UI state for native interactive Region / Window screenshot selection.
#[derive(Debug, Clone)]
pub struct ScreenshotSelectState {
    pub mode: ScreenshotSelectMode,
    pub dest_path: String,
    pub include_pointer: bool,
    pub delay_secs: u8,
    pub save_target: ScreenshotSaveTarget,
    pub suppress_preview_card: bool,
    pub drag_start: Option<(f32, f32)>,
    pub drag_current: Option<(f32, f32)>,
    pub locked_rect: Option<Rect>,
    pub active_handle: Option<(RegionHandle, (f32, f32), Rect)>,
    pub hovered_handle: Option<RegionHandle>,
    pub last_box_click: Option<Instant>,
    pub hovered_window_rect: Option<Rect>,
    pub hovered_window_key: Option<u64>,
    pub hovered_window_title: Option<String>,
    pub countdown_until: Option<Instant>,
    pub countdown_last_rem: u8,
    pub countdown_crop: Option<Rect>,
    pub countdown_window_key: Option<u64>,
}

impl ScreenshotSelectState {
    /// Returns the normalized drag rectangle clamped to output bounds when at least 2x2 logical px.
    pub fn selection_rect(&self, max_w: f32, max_h: f32) -> Option<Rect> {
        let (a, b) = (self.drag_start?, self.drag_current?);
        let x0 = a.0.min(b.0).clamp(0.0, max_w);
        let y0 = a.1.min(b.1).clamp(0.0, max_h);
        let x1 = a.0.max(b.0).clamp(0.0, max_w);
        let y1 = a.1.max(b.1).clamp(0.0, max_h);
        let w = x1 - x0;
        let h = y1 - y0;
        if w >= 2.0 && h >= 2.0 {
            Some(Rect::new(x0, y0, w, h))
        } else {
            None
        }
    }

    /// Returns either the confirmed locked adjustment box or the in-progress drag box.
    pub fn active_region_rect(&self, max_w: f32, max_h: f32) -> Option<Rect> {
        self.locked_rect.or_else(|| self.selection_rect(max_w, max_h))
    }

    fn apply_handle_drag(&mut self, px: f32, py: f32, max_w: f32, max_h: f32) {
        let Some((handle, origin, base)) = self.active_handle else {
            return;
        };
        let min_sz = 12.0_f32;
        let dx = px - origin.0;
        let dy = py - origin.1;
        let mut x0 = base.x;
        let mut y0 = base.y;
        let mut x1 = base.x + base.w;
        let mut y1 = base.y + base.h;

        match handle {
            RegionHandle::Move => {
                x0 = (base.x + dx).clamp(0.0, (max_w - base.w).max(0.0));
                y0 = (base.y + dy).clamp(0.0, (max_h - base.h).max(0.0));
                x1 = x0 + base.w;
                y1 = y0 + base.h;
            }
            RegionHandle::TopLeft => {
                x0 = (base.x + dx).clamp(0.0, (x1 - min_sz).max(0.0));
                y0 = (base.y + dy).clamp(0.0, (y1 - min_sz).max(0.0));
            }
            RegionHandle::Top => {
                y0 = (base.y + dy).clamp(0.0, (y1 - min_sz).max(0.0));
            }
            RegionHandle::TopRight => {
                x1 = (x1 + dx).clamp((x0 + min_sz).min(max_w), max_w);
                y0 = (base.y + dy).clamp(0.0, (y1 - min_sz).max(0.0));
            }
            RegionHandle::Left => {
                x0 = (base.x + dx).clamp(0.0, (x1 - min_sz).max(0.0));
            }
            RegionHandle::Right => {
                x1 = (x1 + dx).clamp((x0 + min_sz).min(max_w), max_w);
            }
            RegionHandle::BottomLeft => {
                x0 = (base.x + dx).clamp(0.0, (x1 - min_sz).max(0.0));
                y1 = (y1 + dy).clamp((y0 + min_sz).min(max_h), max_h);
            }
            RegionHandle::Bottom => {
                y1 = (y1 + dy).clamp((y0 + min_sz).min(max_h), max_h);
            }
            RegionHandle::BottomRight => {
                x1 = (x1 + dx).clamp((x0 + min_sz).min(max_w), max_w);
                y1 = (y1 + dy).clamp((y0 + min_sz).min(max_h), max_h);
            }
        }
        self.locked_rect = Some(Rect::new(x0, y0, (x1 - x0).max(min_sz), (y1 - y0).max(min_sz)));
    }

    fn nudge_locked_rect(&mut self, dx: f32, dy: f32, max_w: f32, max_h: f32) -> bool {
        let Some(r) = self.locked_rect else {
            return false;
        };
        let nx = (r.x + dx).clamp(0.0, (max_w - r.w).max(0.0));
        let ny = (r.y + dy).clamp(0.0, (max_h - r.h).max(0.0));
        self.locked_rect = Some(Rect::new(nx, ny, r.w, r.h));
        true
    }
}

/// Finalized interactive screenshot request handed off to the compositor capture pipeline.
#[derive(Debug, Clone)]
pub struct CompletedScreenshotSelection {
    pub path: String,
    pub crop: Option<Rect>,
    pub include_pointer: bool,
    pub save_target: ScreenshotSaveTarget,
    pub suppress_preview_card: bool,
    pub target_window_key: Option<u64>,
}

/// Floating Quick Screenshot Preview Card shown after a global screenshot completes.
#[derive(Debug, Clone)]
pub struct ActiveScreenshotPreview {
    pub path: PathBuf,
    pub copied_at: Option<Instant>,
    pub dims: Option<(u32, u32)>,
    pub thumbnail: Option<PremulImage>,
    pub created_at: Instant,
    pub hovered: bool,
}

/// Interactive PolicyKit password prompt state rendered over Liquid Glass.
#[derive(Debug, Clone)]
pub struct PolkitPromptState {
    pub cookie: String,
    pub user: String,
    pub action_id: String,
    pub message: String,
    pub password: String,
    pub error: Option<String>,
    pub submitting: bool,
    pub shake_start: Option<Instant>,
}

/// Active view inside the Control Center panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlCenterSubpanel {
    #[default]
    Main,
    Wifi,
    Bluetooth,
    Sound,
}

/// Launchpad grid entry: standalone application or grouped folder.
#[derive(Debug, Clone)]
pub enum LaunchpadItem {
    App(DesktopEntry),
    Folder {
        title: String,
        entries: Vec<DesktopEntry>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum DockAction {
    ToggleLauncher,
    LaunchOrFocus { app_id: String, exec: String },
    OpenTrash,
    Divider,
}

#[derive(Debug, Clone)]
pub struct DockSlot {
    pub rect: Rect,
    pub icon: IconKind,
    pub desktop_icon: Option<String>,
    pub tooltip: String,
    pub running: bool,
    pub is_divider: bool,
    pub action: DockAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupAction {
    LaunchExec(String),
    FocusApp(String),
    MinimizeApp(String),
    QuitApp(String),
    TogglePinApp(String),
    TrayMenuEvent {
        bus_name: String,
        menu_path: String,
        item_id: i32,
    },
    ActivateTrayOverflow(usize),
    SetKeyboardLayout(usize),
    ToggleShowInputName,
    ToggleBatteryPct,
    ToggleDnd,
    ToggleWifi,
    ConnectWifi(String),
    SetPowerProfile(String),
    MinimizeFocused,
    MaximizeFocused,
    CloseFocused,
    ToggleLauncher,
    OpenOverview,
    ToggleShowDesktop,
    OpenClipboardHistory,
    SwitchWorkspace(usize),
    ToggleDockAutoHide,
    ToggleDockMagnify,
    ToggleDarkMode,
    EmptyTrash,
    LockScreen,
    Sleep,
    Restart,
    PowerOff,
    Logout,
    Noop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Sleep,
    Restart,
    PowerOff,
}

#[derive(Debug, Clone)]
pub struct PopupMenuItem {
    pub label: String,
    pub action: PopupAction,
    pub icon: Option<IconKind>,
    pub toggle_state: Option<bool>,
    pub disabled: bool,
    pub is_separator: bool,
    pub is_header: bool,
    pub destructive: bool,
}

impl PopupMenuItem {
    pub fn item(label: impl Into<String>, action: PopupAction) -> Self {
        Self {
            label: label.into(),
            action,
            icon: None,
            toggle_state: None,
            disabled: false,
            is_separator: false,
            is_header: false,
            destructive: false,
        }
    }

    pub fn toggle(label: impl Into<String>, on: bool, action: PopupAction) -> Self {
        Self {
            label: label.into(),
            action,
            icon: None,
            toggle_state: Some(on),
            disabled: false,
            is_separator: false,
            is_header: false,
            destructive: false,
        }
    }

    pub fn with_icon(mut self, icon: IconKind) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            action: PopupAction::Noop,
            icon: None,
            toggle_state: None,
            disabled: true,
            is_separator: false,
            is_header: false,
            destructive: false,
        }
    }

    pub fn destructive(label: impl Into<String>, action: PopupAction) -> Self {
        Self {
            label: label.into(),
            action,
            icon: None,
            toggle_state: None,
            disabled: false,
            is_separator: false,
            is_header: false,
            destructive: true,
        }
    }

    pub fn header(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            action: PopupAction::Noop,
            icon: None,
            toggle_state: None,
            disabled: false,
            is_separator: false,
            is_header: true,
            destructive: false,
        }
    }

    pub fn separator() -> Self {
        Self {
            label: String::new(),
            action: PopupAction::Noop,
            icon: None,
            toggle_state: None,
            disabled: false,
            is_separator: true,
            is_header: false,
            destructive: false,
        }
    }
}

/// Shared row height for popup layout, hit-testing, and rendering.
pub(crate) fn popup_item_height(item: &PopupMenuItem) -> f32 {
    if item.is_separator {
        14.0
    } else if item.is_header {
        26.0
    } else {
        34.0
    }
}

#[derive(Debug, Clone)]
pub struct PopupMenu {
    pub tag: String,
    pub rect: Rect,
    pub items: Vec<PopupMenuItem>,
}

impl PopupMenu {
    pub fn new(
        tag: impl Into<String>,
        x: f32,
        y: f32,
        width: f32,
        output_size: Size<i32, Logical>,
        items: Vec<PopupMenuItem>,
    ) -> Self {
        let h: f32 = 12.0 + items.iter().map(popup_item_height).sum::<f32>();
        let max_x = (output_size.w as f32 - width - 8.0).max(8.0);
        let max_y = (output_size.h as f32 - h - 8.0).max(8.0);
        Self {
            tag: tag.into(),
            rect: Rect::new(x.clamp(8.0, max_x), y.clamp(8.0, max_y), width, h),
            items,
        }
    }

    pub fn item_index_at(&self, px: f32, py: f32) -> Option<usize> {
        if !self.rect.contains(px, py) {
            return None;
        }
        let lx = px - self.rect.x;
        let ly = py - self.rect.y;
        let mut y = 6.0;
        for (idx, item) in self.items.iter().enumerate() {
            let row_h = popup_item_height(item);
            if item.is_separator {
                y += row_h;
                continue;
            }
            let row = Rect::new(6.0, y, self.rect.w - 12.0, row_h);
            if row.contains(lx, ly) {
                return if item.is_header || item.disabled { None } else { Some(idx) };
            }
            y += row_h;
        }
        None
    }

    pub fn item_at(&self, px: f32, py: f32) -> Option<&PopupMenuItem> {
        self.item_index_at(px, py).map(|i| &self.items[i])
    }
}

#[derive(Debug, Clone)]
pub struct TrayItem {
    pub service: String,
    pub bus_name: String,
    pub object_path: String,
    pub id: String,
    pub title: String,
    pub icon_pixmap: Option<PremulImage>,
    pub menu_path: Option<String>,
    pub item_is_menu: bool,
}

impl PartialEq for TrayItem {
    fn eq(&self, other: &Self) -> bool {
        self.service == other.service
            && self.bus_name == other.bus_name
            && self.object_path == other.object_path
            && self.id == other.id
            && self.title == other.title
            && self.menu_path == other.menu_path
            && self.item_is_menu == other.item_is_menu
            && self.icon_pixmap.as_ref().map(|p| (&p.width, &p.height, &p.data))
                == other.icon_pixmap.as_ref().map(|p| (&p.width, &p.height, &p.data))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrayClickAction {
    pub item: TrayItem,
    pub x: i32,
    pub y: i32,
    pub anchor_x: f32,
    pub is_right_click: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetworkEntry {
    pub active: bool,
    pub ssid: String,
    pub signal: u8,
    pub security: String,
    pub saved: bool,
}

impl WifiNetworkEntry {
    pub fn is_secured(&self) -> bool {
        let s = self.security.trim();
        !s.is_empty() && s != "--" && !s.eq_ignore_ascii_case("open")
    }
}

#[derive(Debug, Clone)]
struct WifiConnectResult {
    ssid: String,
    security: String,
    ok: bool,
    error_msg: Option<String>,
    was_saved_attempt: bool,
}

#[derive(Debug, Clone)]
pub struct ShellModel {
    pub clock_text: String,
    pub focused_app_name: String,
    pub focused_app_id: Option<String>,
    pub username: String,
    pub battery_pct: u8,
    pub battery_charging: bool,
    pub battery_ac_online: bool,
    pub battery_present: bool,
    pub battery_status_text: String,
    pub power_profile: String,
    pub wifi_networks: Vec<WifiNetworkEntry>,
    pub top_light_fg: bool,
    pub top_gradient: bool,
    pub dock_light_fg: bool,
    pub wifi_enabled: bool,
    pub wifi_connected: bool,
    pub ethernet_connected: bool,
    pub wifi_signal_pct: u8,
    pub bluetooth_enabled: bool,
    pub dnd_enabled: bool,
    pub show_battery: bool,
    pub show_battery_pct: bool,
    pub show_input_name: bool,
    pub show_wifi: bool,
    pub show_search: bool,
    pub tray_overflow_expanded: bool,
    pub clock_24h: bool,
    pub notif_banners: bool,
    pub notif_lockscreen: bool,
    pub notif_lockscreen_mode: u8,
    pub notif_duration_secs: u8,
    pub notif_sound: bool,
    pub night_color: bool,
    pub reduce_transparency: bool,
    pub camera_enabled: bool,
    pub mic_enabled: bool,
    pub brightness: f32,
    pub volume: f32,
    pub media_title: String,
    pub media_playing: bool,
    pub launcher_query: String,
    pub keyboard_layout: String,
    pub tray_items: Vec<TrayItem>,
    pub notif_unread_count: usize,
}

impl Default for ShellModel {
    fn default() -> Self {
        let batt = read_battery_info();
        let net = if cfg!(test) {
            NetworkBarStatus::default()
        } else {
            read_network_bar_status()
        };
        Self {
            clock_text: current_clock_label(),
            focused_app_name: "RageOS".into(),
            focused_app_id: None,
            username: current_username(),
            battery_pct: batt.percent,
            battery_charging: batt.charging,
            battery_ac_online: batt.ac_online,
            battery_present: batt.present,
            battery_status_text: batt.status,
            power_profile: "balanced".into(),
            wifi_networks: Vec::new(),
            top_light_fg: true,
            top_gradient: true,
            dock_light_fg: false,
            wifi_enabled: true,
            wifi_connected: net.wifi_connected,
            ethernet_connected: net.ethernet_connected,
            wifi_signal_pct: net.wifi_signal_pct,
            bluetooth_enabled: true,
            dnd_enabled: false,
            show_battery: true,
            show_battery_pct: false,
            show_input_name: false,
            show_wifi: true,
            show_search: true,
            tray_overflow_expanded: false,
            clock_24h: true,
            notif_banners: true,
            notif_lockscreen: true,
            notif_lockscreen_mode: 2,
            notif_duration_secs: 5,
            notif_sound: true,
            night_color: false,
            reduce_transparency: false,
            camera_enabled: true,
            mic_enabled: true,
            brightness: 0.80,
            volume: 0.60,
            media_title: "No media playing".into(),
            media_playing: false,
            launcher_query: String::new(),
            keyboard_layout: "US".into(),
            tray_items: Vec::new(),
            notif_unread_count: 0,
        }
    }
}

/// Pure geometry layout computed from `RageTheme`, output dimensions, and dynamic Dock item count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellLayout {
    pub fullscreen: Rectangle<i32, Logical>,
    pub topbar: Rectangle<i32, Logical>,
    pub dock: Rectangle<i32, Logical>,
    pub dock_radius: f32,
    pub control_center: Rectangle<i32, Logical>,
    pub notification_center: Rectangle<i32, Logical>,
    pub launcher: Rectangle<i32, Logical>,
    pub polkit_dialog: Rectangle<i32, Logical>,
}

impl ShellLayout {
    pub fn compute(theme: &RageTheme, output_size: Size<i32, Logical>, dock_icon_count: usize) -> Self {
        Self::compute_with_dividers(theme, output_size, dock_icon_count, 1)
    }

    pub fn compute_with_dividers(
        theme: &RageTheme,
        output_size: Size<i32, Logical>,
        dock_icon_count: usize,
        divider_count: usize,
    ) -> Self {
        let w = output_size.w.max(1);
        let h = output_size.h.max(1);

        let fullscreen = Rectangle::from_size((w, h).into());
        let topbar = Rectangle::from_size((w, theme.shell.topbar_height).into());

        // Dynamic Dock width strictly sized to its icon slots + dividers + padding (DockMetrics scale)
        let icon_sz = theme.shell.dock_icon_size;
        let gap = ((icon_sz as f32 * 16.0 / 54.0).round() as i32).max(8);
        let divider_w = ((gap as f32 * 1.5).round() as i32).max(16);
        let pad_x = theme.shell.dock_padding_x;
        let icons = dock_icon_count.max(1) as i32;
        let dividers = (divider_count as i32).clamp(1, icons.max(1));
        let gaps = (icons - 1 - dividers).max(0);
        let natural_dock_w = icons * icon_sz + gaps * gap + dividers * divider_w + pad_x * 2;

        let (dock_w, dock_x, dock_margin, dock_radius) = match theme.shell.dock_style {
            DockStyle::Floating => {
                let dw = natural_dock_w.min((w - 24).max(120));
                let dx = (w - dw) / 2;
                (
                    dw,
                    dx,
                    theme.shell.dock_bottom_margin,
                    theme.geometry.dock_radius,
                )
            }
            DockStyle::FullPanel => (w, 0, 0, 0.0),
        };
        let dock_y = (h - theme.shell.dock_height - dock_margin).max(0);
        let dock = Rectangle::new((dock_x, dock_y).into(), (dock_w, theme.shell.dock_height).into());

        let cc_w = 360.min(w - 24).max(220);
        let cc_h = 392.min(h - theme.shell.topbar_height - 32).max(200);
        let cc_x = (w - cc_w - 8).max(0);
        let cc_y = theme.shell.topbar_height + 6;
        let control_center = Rectangle::new((cc_x, cc_y).into(), (cc_w, cc_h).into());

        let launcher = fullscreen;

        let pw = 440.min(w - 32).max(260);
        let ph = 248.min(h - 64).max(200);
        let nc_w = 348.min(w - 24).max(240);
        let nc_h = 520
            .min(h - theme.shell.topbar_height - theme.shell.dock_height - 24)
            .max(240);
        let nc_x = (w - nc_w - 8).max(0);
        let nc_y = theme.shell.topbar_height + 6;
        let notification_center = Rectangle::new((nc_x, nc_y).into(), (nc_w, nc_h).into());

        let px = (w - pw) / 2;
        let py = ((h - ph) as f32 * 0.42).round() as i32;
        let polkit_dialog = Rectangle::new((px, py).into(), (pw, ph).into());

        Self {
            fullscreen,
            topbar,
            dock,
            dock_radius,
            control_center,
            notification_center,
            launcher,
            polkit_dialog,
        }
    }

    pub fn notification_center_rect_for(
        &self,
        dnd_enabled: bool,
        history: &[NotificationHistoryItem],
        expanded_groups: &HashSet<String>,
    ) -> Rectangle<i32, Logical> {
        let base = self.notification_center;
        let header_h = if dnd_enabled { 84.0 } else { 52.0 };
        let desired_h = if history.is_empty() {
            header_h + 116.0
        } else {
            let grouped = build_nc_display_entries(history, expanded_groups);
            let mut sum_h = 0.0_f32;
            for (i, ent) in grouped.iter().enumerate() {
                if i > 0 {
                    sum_h += 8.0;
                }
                sum_h += match ent {
                    NcDisplayEntry::Single(idx) => history[*idx].card_h.max(72.0),
                    NcDisplayEntry::CollapsedStack { indices, .. } => {
                        history[indices[0]].card_h.max(72.0) + 10.0
                    }
                    NcDisplayEntry::GroupHeader { .. } => 26.0,
                };
            }
            header_h + sum_h + 14.0
        };
        let clamped_h = (desired_h.round() as i32).clamp(142, base.size.h.max(142));
        Rectangle::new(base.loc, (base.size.w, clamped_h).into())
    }
}

#[derive(Debug, Clone, Copy)]
struct DockBounce {
    started: Instant,
    launching: bool,
    stop_at: Option<f32>,
}

/// Outcome of routing a pointer click through the Shell.
#[derive(Debug, Default, PartialEq)]
pub struct ShellClickResult {
    pub consumed: bool,
    pub theme_changed: bool,
    pub launch_exec: Option<String>,
    pub dock_click_app_id: Option<String>,
    pub focus_app_id: Option<String>,
    pub minimize_app_id: Option<String>,
    pub quit_app_id: Option<String>,
    pub close_focused_window: bool,
    pub minimize_focused_window: bool,
    pub maximize_focused_window: bool,
    pub switch_keyboard_layout: bool,
    pub set_keyboard_layout_index: Option<usize>,
    pub show_input_name_changed: Option<bool>,
    pub power_action: Option<PowerAction>,
    pub logout: bool,
    pub lock_changed: Option<bool>,
    pub dnd_changed: Option<bool>,
    pub show_battery_pct_changed: Option<bool>,
    pub dock_auto_hide_changed: Option<bool>,
    pub dock_magnify_changed: Option<bool>,
    pub tray_click: Option<TrayClickAction>,
    pub tray_menu_event: Option<(String, String, i32)>,
    pub focus_window_key: Option<u32>,
    pub close_window_key: Option<u32>,
    pub switch_workspace: Option<usize>,
    pub open_overview: bool,
    pub toggle_show_desktop: bool,
    pub clipboard_select: Option<String>,
    pub force_quit_window_key: Option<u32>,
    pub wait_not_responding: bool,
    pub launch_args: Option<(String, Vec<String>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackdropTier {
    Clear,
    Crisp,
    Medium,
    Deep,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ShadowStyleKey([u32; 4]);

impl ShadowStyleKey {
    fn new(radius: f32, spread: f32, opacity: f32, contact: f32) -> Self {
        Self([
            radius.to_bits(),
            spread.to_bits(),
            opacity.to_bits(),
            contact.to_bits(),
        ])
    }
}

struct CachedShadowElem {
    elem: PixelShaderElement,
    style: ShadowStyleKey,
}

fn sync_cached_shadow(
    slot: &mut Option<CachedShadowElem>,
    shader: &GlesPixelProgram,
    area: Rectangle<i32, Logical>,
    radius: f32,
    spread: f32,
    opacity: f32,
    contact: f32,
) -> PixelShaderElement {
    let key = ShadowStyleKey::new(radius, spread, opacity, contact);
    let build_uniforms = || {
        vec![
            Uniform::new("u_radius", radius),
            Uniform::new("u_spread", spread),
            Uniform::new("u_opacity", opacity),
            Uniform::new("u_contact", contact),
        ]
    };
    match slot {
        Some(cached) => {
            cached.elem.resize(area, None);
            if cached.style != key {
                cached.elem.update_uniforms(build_uniforms());
                cached.style = key;
            }
            cached.elem.clone()
        }
        None => {
            let elem = PixelShaderElement::new(
                shader.clone(),
                area,
                None,
                1.0,
                build_uniforms(),
                Kind::Unspecified,
            );
            *slot = Some(CachedShadowElem {
                elem: elem.clone(),
                style: key,
            });
            elem
        }
    }
}

pub(crate) fn shadow_window_key(win: &smithay::desktop::Window) -> Option<u64> {
    if let Some(tl) = win.toplevel() {
        Some(tl.wl_surface().id().protocol_id() as u64)
    } else {
        win.x11_surface()
            .map(|x| (1_u64 << 32) | (x.window_id() as u64))
    }
}

fn rects_overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> bool {
    a.loc.x < b.loc.x + b.size.w
        && a.loc.x + a.size.w > b.loc.x
        && a.loc.y < b.loc.y + b.size.h
        && a.loc.y + a.size.h > b.loc.y
}

/// Compositor-integrated desktop shell state.
pub struct ShellState {
    pub overlay: ActiveOverlay,
    pub cc_subpanel: ControlCenterSubpanel,
    pub output_size: Size<i32, Logical>,
    pub layout: ShellLayout,
    pub model: ShellModel,
    pub apps: Vec<DesktopEntry>,
    pub dock_slots: Vec<DockSlot>,
    last_running_app_ids: Vec<String>,
    pub ui: UiInteraction,
    pub open_menu: Option<PopupMenu>,
    pub auth_model: AuthModel,
    pub polkit_prompt: Option<PolkitPromptState>,
    pending_polkit_submit: Option<(String, String)>,
    pending_polkit_cancel: Option<String>,
    pub launchpad_page: usize,
    pub launchpad_folder_open: Option<usize>,
    pub dock_auto_hide: bool,
    pub dock_magnify: bool,
    pub pinned_apps: Vec<String>,
    backlights: Vec<BacklightDevice>,
    fonts: FontCache,
    shaders: Option<ShellShaders>,
    blur_pipeline: BlurPipeline,
    blur_tex: Option<BackdropTextures>,
    blur_commit: CommitCounter,
    topbar_id: Id,
    dock_id: Id,
    cc_id: Id,
    popup_menu_id: Id,
    launcher_id: Id,
    lock_id: Id,
    lock_pill_id: Id,
    polkit_id: Id,
    nc_id: Id,
    osd_id: Id,
    folder_id: Id,
    switcher_id: Id,
    overview_id: Id,
    clipboard_id: Id,
    not_resp_id: Id,
    confirm_id: Id,
    wifi_modal_id: Id,
    snap_preview_id: Id,
    toast_ids: Vec<Id>,
    screenshot_preview_id: Id,
    wallpaper_elem: Option<PixelShaderElement>,
    wallpaper_buf: Option<MemoryRenderBuffer>,
    wallpaper_loaded_key: (String, Size<i32, Logical>, bool, u8, u16, bool, bool),
    topbar_scrim_buf: Option<MemoryRenderBuffer>,
    user_avatar: Option<PremulImage>,
    dock_shadow_elem: Option<PixelShaderElement>,
    cc_shadow_elem: Option<PixelShaderElement>,
    nc_shadow_elem: Option<PixelShaderElement>,
    polkit_shadow_elem: Option<PixelShaderElement>,
    popup_shadow_elem: Option<PixelShaderElement>,
    window_shadows: HashMap<u64, CachedShadowElem>,
    osd_shadow_elem: Option<CachedShadowElem>,
    toast_shadow_elems: Vec<Option<CachedShadowElem>>,
    screenshot_preview_shadow_elem: Option<CachedShadowElem>,
    switcher_shadow_elem: Option<CachedShadowElem>,
    clipboard_shadow_elem: Option<CachedShadowElem>,
    not_resp_shadow_elem: Option<CachedShadowElem>,
    confirm_shadow_elem: Option<CachedShadowElem>,
    wifi_modal_shadow_elem: Option<CachedShadowElem>,
    folder_shadow_elem: Option<CachedShadowElem>,
    topbar_elem: Option<PixelShaderElement>,
    dock_elem: Option<PixelShaderElement>,
    control_center_elem: Option<PixelShaderElement>,
    nc_elem: Option<PixelShaderElement>,
    polkit_elem: Option<PixelShaderElement>,
    popup_elem: Option<PixelShaderElement>,
    launcher_elem: Option<PixelShaderElement>,
    lock_elem: Option<PixelShaderElement>,
    night_color_elem: Option<PixelShaderElement>,
    topbar_ui_buf: Option<MemoryRenderBuffer>,
    dock_ui_buf: Option<MemoryRenderBuffer>,
    popup_ui_buf: Option<MemoryRenderBuffer>,
    overlay_ui_buf: Option<(Rect, MemoryRenderBuffer)>,
    cursor_theme: CursorTheme,
    apps_fingerprint: u64,
    last_apps_check: Instant,
    pub screenshot_select: Option<ScreenshotSelectState>,
    completed_screenshot: Option<CompletedScreenshotSelection>,
    screenshot_cancelled: bool,
    toasts: Vec<ActiveToast>,
    notif_history: Vec<NotificationHistoryItem>,
    pending_notif_actions: Vec<NotifShellCommand>,
    last_toast_hover: Option<(u32, bool, Option<usize>)>,
    toast_bufs: Vec<(Rect, f32, MemoryRenderBuffer)>,
    nc_scroll_y: f32,
    nc_expanded_groups: HashSet<String>,
    muted_notif_apps: Vec<String>,
    muted_notif_mtime: i64,
    silent_notif_apps: Vec<String>,
    silent_notif_mtime: i64,
    osd: Option<ActiveOsd>,
    osd_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_preview: Option<ActiveScreenshotPreview>,
    screenshot_preview_buf: Option<(Rect, MemoryRenderBuffer)>,
    topbar_regions: Option<TopBarRegions>,
    dock_mag_ramp: f32,
    dock_mag_target: f32,
    dock_mag_focus_x: f32,
    dock_mag_target_x: f32,
    dock_hide_offset: f32,
    dock_last_tick: Instant,
    dock_leave_at: Option<Instant>,
    dock_pressed_idx: Option<usize>,
    dock_bounces: HashMap<String, DockBounce>,
    ui_dirty: bool,
    topbar_dirty: bool,
    dock_dirty: bool,
    popup_dirty: bool,
    overlay_dirty: bool,
    toasts_dirty: bool,
    osd_dirty: bool,
    screenshot_preview_dirty: bool,
    backdrop_dirty: bool,
    backdrop_content_dirty: bool,
    backdrop_stale: bool,
    backdrop_overlay_active: bool,
    backdrop_dock_was_hidden: bool,
    last_launcher_hover: Option<usize>,
    last_launcher_caret_visible: bool,
    last_lock_hover: u8,
    last_popup_hover: Option<usize>,
    last_topbar_hover: Option<u16>,
    last_overlay_hovered: bool,
    launchpad_item_count: usize,
    launchpad_folder_len: usize,
    lock_auth_rx: Option<mpsc::Receiver<bool>>,
    pub snap_preview: Option<(crate::handlers::WindowSnap, Rect)>,
    pub active_workspace: usize,
    pub workspace_counts: [usize; 4],
    pub switcher_entries: Vec<SwitcherEntry>,
    pub switcher_selected: usize,
    last_switcher_hover: Option<usize>,
    pub overview_cards: Vec<OverviewCard>,
    pub overview_selected: Option<usize>,
    last_overview_hover: Option<usize>,
    pub clipboard_entries: Vec<ClipboardEntry>,
    pub clipboard_selected: usize,
    last_clipboard_hover: Option<usize>,
    pub not_responding: Option<NotRespondingState>,
    last_not_resp_hover: Option<u8>,
    pub confirm_dialog: Option<ConfirmDialogState>,
    last_confirm_hover: Option<u8>,
    pending_confirmed_power: Option<PowerAction>,
    pending_confirmed_logout: bool,
    pub wifi_password: Option<WifiPasswordState>,
    last_wifi_modal_hover: Option<u8>,
    last_wifi_caret_visible: bool,
    pub power_splash: Option<PowerSplashState>,
    last_power_splash_frame: u64,
    pub pending_focus_window_key: Option<u32>,
    pub pending_clipboard_select: Option<String>,
    pub pending_hot_corner: Option<HotCorner>,
    hot_corner_enter: Option<(HotCorner, Instant)>,
    hot_corner_fired: bool,
    last_backdrop_update: Instant,
    last_clock_tick: Instant,
    backdrop_tiers_valid: bool,
    apps_tx: mpsc::Sender<(u64, Vec<DesktopEntry>)>,
    apps_rx: mpsc::Receiver<(u64, Vec<DesktopEntry>)>,
    apps_scan_in_flight: bool,
    last_focused_raw_title: String,
    power_rx: mpsc::Receiver<BatteryInfo>,
    net_rx: mpsc::Receiver<NetworkBarStatus>,
    wifi_scan_tx: mpsc::Sender<(Option<bool>, Vec<WifiNetworkEntry>)>,
    wifi_scan_rx: mpsc::Receiver<(Option<bool>, Vec<WifiNetworkEntry>)>,
    wifi_scan_in_flight: bool,
    wifi_connect_tx: mpsc::Sender<WifiConnectResult>,
    wifi_connect_rx: mpsc::Receiver<WifiConnectResult>,
    power_profile_rx: mpsc::Receiver<String>,
    init_vol_rx: mpsc::Receiver<f32>,
    volume_tx: mpsc::Sender<(f32, Option<bool>)>,
    backlight_tx: mpsc::Sender<(BacklightDevice, f32)>,
}

fn spawn_power_watcher(initial: BatteryInfo) -> mpsc::Receiver<BatteryInfo> {
    let (tx, rx) = mpsc::channel();
    if cfg!(test) {
        return rx;
    }
    let last_sent = Arc::new(Mutex::new(initial));
    let push_if_changed = move |tx: &mpsc::Sender<BatteryInfo>, last: &Mutex<BatteryInfo>| {
        let cur = read_battery_info();
        if let Ok(mut guard) = last.lock() {
            if *guard != cur {
                *guard = cur.clone();
                let _ = tx.send(cur);
            }
        }
    };

    let tx_dbus = tx.clone();
    let last_dbus = Arc::clone(&last_sent);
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
            push_if_changed(&tx_dbus, &last_dbus);
            use futures_lite::StreamExt;
            while stream.next().await.is_some() {
                push_if_changed(&tx_dbus, &last_dbus);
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
            }
        }
    });
    rx
}

fn spawn_network_watcher(initial: NetworkBarStatus) -> mpsc::Receiver<NetworkBarStatus> {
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
        }
    });
    rx
}

fn unescape_nmcli_field(raw: &str) -> String {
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

fn parse_nmcli_wifi_list(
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

fn scan_wifi_networks_nmcli() -> (Option<bool>, Vec<WifiNetworkEntry>) {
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

fn spawn_volume_worker() -> mpsc::Sender<(f32, Option<bool>)> {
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

fn spawn_backlight_worker() -> mpsc::Sender<(BacklightDevice, f32)> {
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

#[derive(Debug, Clone)]
pub struct ActiveOsd {
    pub icon: IconKind,
    pub label: String,
    pub value: Option<f32>,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifShellCommand {
    InvokeAction { id: u32, action_key: String },
    Dismiss { id: u32, reason: u32 },
}

#[derive(Debug, Clone)]
pub struct ActiveToast {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub desktop_entry: String,
    pub image_path: String,
    pub thumbnail: Option<Arc<PremulImage>>,
    pub summary: String,
    pub body: String,
    pub body_lines: Vec<String>,
    pub card_h: f32,
    pub actions: Vec<(String, String)>,
    pub default_action: Option<String>,
    pub urgency: u8,
    pub expire_ms: i32,
    pub transient: bool,
    pub resident: bool,
    pub progress: Option<u8>,
    pub category: String,
    pub time_label: String,
    pub hovered: bool,
    pub elapsed_ms: f32,
    pub anim_x: f32,
    pub anim_y: f32,
    pub exiting: bool,
    pub last_timer_bucket: u32,
    pub last_tick: Instant,
    pub created_at: Instant,
}

/// Persistent notification entry displayed inside Notification Center.
#[derive(Debug, Clone)]
pub struct NotificationHistoryItem {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub desktop_entry: String,
    pub image_path: String,
    pub thumbnail: Option<Arc<PremulImage>>,
    pub summary: String,
    pub body: String,
    pub body_lines: Vec<String>,
    pub card_h: f32,
    pub actions: Vec<(String, String)>,
    pub default_action: Option<String>,
    pub urgency: u8,
    pub resident: bool,
    pub progress: Option<u8>,
    pub category: String,
    pub time_label: String,
    pub created_at: Instant,
}

const DEFAULT_DOCK_ICON_COUNT: usize = 10; // Launcher + 8 pinned + Trash

fn load_effective_silent_notif_apps(path: &std::path::Path) -> Vec<String> {
    let defaults = rage_sys::desktop_apps::scan_self_voicing_notif_identifiers();
    rage_theme::load_effective_silent_notif_apps_from(path, &defaults)
}

fn sync_notif_rule_file(
    path: Option<std::path::PathBuf>,
    cached_mtime: &mut i64,
    cached_apps: &mut Vec<String>,
    loader: fn(&std::path::Path) -> Vec<String>,
) {
    if cfg!(test) {
        return;
    }
    let Some(path) = path else {
        return;
    };
    let mtime = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .and_then(|t| t.duration_since(UNIX_EPOCH).map_err(|_| std::io::Error::other("time")))
        .map(|d| d.as_secs() as i64)
        .unwrap_or(-1);
    if mtime != *cached_mtime {
        *cached_mtime = mtime;
        *cached_apps = loader(&path);
    }
}

impl ShellState {
    pub fn new(theme: &RageTheme) -> Self {
        let output_size = Size::from((1280, 800));
        let layout = ShellLayout::compute(theme, output_size, DEFAULT_DOCK_ICON_COUNT);
        let apps_fingerprint = applications_fingerprint();
        let apps = scan_applications();
        let backlights = list_backlights();
        let mut model = ShellModel::default();
        apply_theme_prefs_to_model(&mut model, theme);
        if let Some(bl) = backlights.first() {
            model.brightness = bl.ratio();
        }
        let (init_vol_tx, init_vol_rx) = mpsc::channel();
        if !cfg!(test) {
            std::thread::spawn(move || {
                if let Some(aud) = get_sink_volume() {
                    let v = if aud.muted { 0.0 } else { aud.volume.clamp(0.0, 1.0) };
                    let _ = init_vol_tx.send(v);
                }
            });
        }
        let init_batt = BatteryInfo {
            percent: model.battery_pct,
            charging: model.battery_charging,
            ac_online: model.battery_ac_online,
            present: model.battery_present,
            status: model.battery_status_text.clone(),
        };
        let power_rx = spawn_power_watcher(init_batt);
        let init_net = NetworkBarStatus {
            wifi_connected: model.wifi_connected,
            ethernet_connected: model.ethernet_connected,
            wifi_signal_pct: model.wifi_signal_pct,
        };
        let net_rx = spawn_network_watcher(init_net);
        let (wifi_scan_tx, wifi_scan_rx) = mpsc::channel();
        let (wifi_connect_tx, wifi_connect_rx) = mpsc::channel();
        let (power_profile_tx, power_profile_rx) = mpsc::channel();
        if !cfg!(test) {
            let w_tx = wifi_scan_tx.clone();
            std::thread::spawn(move || {
                let (en, nets) = scan_wifi_networks_nmcli();
                let _ = w_tx.send((en, nets));
            });
            std::thread::spawn(move || {
                if let Ok(out) = Command::new("powerprofilesctl").arg("get").output() {
                    if out.status.success() {
                        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        if !p.is_empty() {
                            let _ = power_profile_tx.send(p);
                        }
                    }
                }
            });
        }
        let (apps_tx, apps_rx) = mpsc::channel();
        let volume_tx = spawn_volume_worker();
        let backlight_tx = spawn_backlight_worker();

        let user_avatar = load_user_avatar_image();
        let mut auth_model = AuthModel::new(model.username.clone(), list_local_users(), false);
        let (date_text, time_text) = current_date_and_time();
        auth_model.date_text = date_text;
        auth_model.time_text = time_text;
        auth_model.battery_pct = model.battery_pct;
        if is_live_session() {
            auth_model.hint_text = Some("Live Session: press Enter to unlock".into());
        }

        let now = Instant::now();
        let mut state = Self {
            overlay: ActiveOverlay::None,
            cc_subpanel: ControlCenterSubpanel::Main,
            output_size,
            layout,
            model,
            apps,
            dock_slots: Vec::new(),
            last_running_app_ids: Vec::new(),
            ui: UiInteraction::default(),
            open_menu: None,
            auth_model,
            polkit_prompt: None,
            pending_polkit_submit: None,
            pending_polkit_cancel: None,
            launchpad_page: 0,
            launchpad_folder_open: None,
            dock_auto_hide: theme.shell.dock_auto_hide,
            dock_magnify: theme.shell.dock_magnify,
            pinned_apps: load_pinned_apps(),
            backlights,
            fonts: FontCache::new(),
            shaders: None,
            blur_pipeline: BlurPipeline::default(),
            blur_tex: None,
            blur_commit: CommitCounter::default(),
            topbar_id: Id::new(),
            dock_id: Id::new(),
            cc_id: Id::new(),
            popup_menu_id: Id::new(),
            launcher_id: Id::new(),
            lock_id: Id::new(),
            lock_pill_id: Id::new(),
            polkit_id: Id::new(),
            nc_id: Id::new(),
            osd_id: Id::new(),
            folder_id: Id::new(),
            switcher_id: Id::new(),
            overview_id: Id::new(),
            clipboard_id: Id::new(),
            not_resp_id: Id::new(),
            confirm_id: Id::new(),
            wifi_modal_id: Id::new(),
            snap_preview_id: Id::new(),
            toast_ids: (0..6).map(|_| Id::new()).collect(),
            screenshot_preview_id: Id::new(),
            wallpaper_elem: None,
            wallpaper_buf: None,
            wallpaper_loaded_key: (String::new(), Size::from((0, 0)), false, 0, 100, false, true),
            topbar_scrim_buf: None,
            user_avatar,
            dock_shadow_elem: None,
            cc_shadow_elem: None,
            nc_shadow_elem: None,
            polkit_shadow_elem: None,
            popup_shadow_elem: None,
            window_shadows: HashMap::new(),
            osd_shadow_elem: None,
            toast_shadow_elems: Vec::new(),
            screenshot_preview_shadow_elem: None,
            switcher_shadow_elem: None,
            clipboard_shadow_elem: None,
            not_resp_shadow_elem: None,
            confirm_shadow_elem: None,
            wifi_modal_shadow_elem: None,
            folder_shadow_elem: None,
            topbar_elem: None,
            dock_elem: None,
            control_center_elem: None,
            nc_elem: None,
            polkit_elem: None,
            popup_elem: None,
            launcher_elem: None,
            lock_elem: None,
            night_color_elem: None,
            topbar_ui_buf: None,
            dock_ui_buf: None,
            popup_ui_buf: None,
            overlay_ui_buf: None,
            cursor_theme: CursorTheme::new(),
            apps_fingerprint,
            last_apps_check: now,
            screenshot_select: None,
            completed_screenshot: None,
            screenshot_cancelled: false,
            toasts: Vec::new(),
            notif_history: Vec::new(),
            pending_notif_actions: Vec::new(),
            last_toast_hover: None,
            toast_bufs: Vec::new(),
            nc_scroll_y: 0.0,
            nc_expanded_groups: HashSet::new(),
            muted_notif_apps: if cfg!(test) {
                Vec::new()
            } else {
                rage_theme::load_muted_notif_apps()
            },
            muted_notif_mtime: 0,
            silent_notif_apps: if cfg!(test) {
                Vec::new()
            } else {
                load_effective_silent_notif_apps(
                    &rage_theme::notif_sound_rules_path().unwrap_or_default(),
                )
            },
            silent_notif_mtime: 0,
            osd: None,
            osd_buf: None,
            screenshot_preview: None,
            screenshot_preview_buf: None,
            topbar_regions: None,
            dock_mag_ramp: 0.0,
            dock_mag_target: 0.0,
            dock_mag_focus_x: layout.dock.size.w as f32 * 0.5,
            dock_mag_target_x: layout.dock.size.w as f32 * 0.5,
            dock_hide_offset: 0.0,
            dock_last_tick: now,
            dock_leave_at: None,
            dock_pressed_idx: None,
            dock_bounces: HashMap::new(),
            ui_dirty: true,
            topbar_dirty: true,
            dock_dirty: true,
            popup_dirty: true,
            overlay_dirty: true,
            toasts_dirty: true,
            osd_dirty: false,
            screenshot_preview_dirty: false,
            backdrop_dirty: true,
            backdrop_content_dirty: false,
            backdrop_stale: false,
            backdrop_overlay_active: false,
            backdrop_dock_was_hidden: false,
            last_launcher_hover: None,
            last_launcher_caret_visible: true,
            last_lock_hover: 0,
            last_popup_hover: None,
            last_topbar_hover: None,
            last_overlay_hovered: false,
            launchpad_item_count: 0,
            launchpad_folder_len: 0,
            lock_auth_rx: None,
            snap_preview: None,
            active_workspace: 0,
            workspace_counts: [0; 4],
            switcher_entries: Vec::new(),
            switcher_selected: 0,
            last_switcher_hover: None,
            overview_cards: Vec::new(),
            overview_selected: None,
            last_overview_hover: None,
            clipboard_entries: Vec::new(),
            clipboard_selected: 0,
            last_clipboard_hover: None,
            not_responding: None,
            last_not_resp_hover: None,
            confirm_dialog: None,
            last_confirm_hover: None,
            pending_confirmed_power: None,
            pending_confirmed_logout: false,
            wifi_password: None,
            last_wifi_modal_hover: None,
            last_wifi_caret_visible: true,
            power_splash: None,
            last_power_splash_frame: 0,
            pending_focus_window_key: None,
            pending_clipboard_select: None,
            pending_hot_corner: None,
            hot_corner_enter: None,
            hot_corner_fired: false,
            last_backdrop_update: now - Duration::from_secs(1),
            last_clock_tick: now,
            backdrop_tiers_valid: false,
            apps_tx,
            apps_rx,
            apps_scan_in_flight: false,
            last_focused_raw_title: String::new(),
            power_rx,
            net_rx,
            wifi_scan_tx,
            wifi_scan_rx,
            wifi_scan_in_flight: false,
            wifi_connect_tx,
            wifi_connect_rx,
            power_profile_rx,
            init_vol_rx,
            volume_tx,
            backlight_tx,
        };
        state.rebuild_dock_slots(theme, &[]);
        state
    }

    pub fn init_shaders(&mut self, shaders: ShellShaders, theme: &RageTheme) {
        self.wallpaper_elem = Some(PixelShaderElement::new(
            shaders.wallpaper.clone(),
            self.layout.fullscreen,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.dock_shadow_elem = Some(PixelShaderElement::new(
            shaders.drop_shadow.clone(),
            expand_rect(self.layout.dock, 16, 6),
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.cc_shadow_elem = Some(PixelShaderElement::new(
            shaders.drop_shadow.clone(),
            expand_rect(self.layout.control_center, 18, 6),
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.nc_shadow_elem = Some(PixelShaderElement::new(
            shaders.drop_shadow.clone(),
            expand_rect(self.layout.notification_center, 18, 6),
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.polkit_shadow_elem = Some(PixelShaderElement::new(
            shaders.drop_shadow.clone(),
            expand_rect(self.layout.polkit_dialog, 22, 6),
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.popup_shadow_elem = Some(PixelShaderElement::new(
            shaders.drop_shadow.clone(),
            Rectangle::from_size((180, 120).into()),
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        let prog = &shaders.rounded_glass;
        self.topbar_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.topbar,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.dock_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.dock,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.control_center_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.control_center,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.nc_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.notification_center,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.polkit_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.polkit_dialog,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.popup_elem = Some(PixelShaderElement::new(
            prog.clone(),
            Rectangle::from_size((180, 120).into()),
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.launcher_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.launcher,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.lock_elem = Some(PixelShaderElement::new(
            prog.clone(),
            self.layout.fullscreen,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.night_color_elem = Some(PixelShaderElement::new(
            shaders.night_color.clone(),
            self.layout.fullscreen,
            None,
            1.0,
            vec![Uniform::new(
                "u_strength",
                if self.model.night_color { 1.0_f32 } else { 0.0_f32 },
            )],
            Kind::Unspecified,
        ));
        self.shaders = Some(shaders);
        self.sync_theme_and_size(theme, self.output_size);
    }

    /// Triggers an asynchronous XDG `.desktop` scan so the compositor main thread never blocks on disk I/O.
    pub fn trigger_apps_refresh_async(&mut self, force: bool) {
        if self.apps_scan_in_flight {
            return;
        }
        self.apps_scan_in_flight = true;
        let prev_fp = self.apps_fingerprint;
        let tx = self.apps_tx.clone();
        std::thread::spawn(move || {
            rage_sys::scheduler::apply_background_priority_current_thread();
            let fp = applications_fingerprint();
            if force || fp != prev_fp {
                rage_ui::invalidate_missing_icons();
                let fresh = scan_applications();
                let _ = tx.send((fp, fresh));
            } else {
                let _ = tx.send((fp, Vec::new()));
            }
        });
    }

    fn apply_scanned_apps(&mut self, fp: u64, fresh: Vec<DesktopEntry>) -> bool {
        self.apps_scan_in_flight = false;
        let changed_fp = fp != self.apps_fingerprint;
        self.apps_fingerprint = fp;
        if (fresh.is_empty() && !changed_fp) || fresh == self.apps {
            return false;
        }
        if !fresh.is_empty() || changed_fp {
            self.apps = fresh;
            if !self.last_focused_raw_title.is_empty() || self.model.focused_app_id.is_some() {
                let raw = self.last_focused_raw_title.clone();
                let id = self.model.focused_app_id.clone();
                let resolved = resolve_focused_app_name(&raw, id.as_deref(), &self.apps);
                if self.model.focused_app_name != resolved {
                    self.model.focused_app_name = resolved;
                    self.topbar_dirty = true;
                }
            }
            let items = self.build_launchpad_items();
            let m = LaunchpadMetrics::compute(
                self.layout.launcher.size.w as f32,
                self.layout.launcher.size.h as f32,
            );
            let total_pages = items.len().div_ceil(m.per_page).max(1);
            if self.launchpad_page >= total_pages {
                self.launchpad_page = total_pages.saturating_sub(1);
            }
            if let Some(folder_idx) = self.launchpad_folder_open {
                if !matches!(items.get(folder_idx), Some(LaunchpadItem::Folder { .. })) {
                    self.launchpad_folder_open = None;
                }
            }
            self.overlay_dirty = true;
            self.dock_dirty = true;
            return true;
        }
        false
    }

    /// Rescans XDG `.desktop` directories when files changed (or unconditionally when `force` is true),
    /// invalidating missing icon cache entries so newly installed apps appear immediately without rebooting.
    pub fn refresh_apps(&mut self, force: bool) -> bool {
        let fp = applications_fingerprint();
        if !force && fp == self.apps_fingerprint {
            return false;
        }
        self.apps_fingerprint = fp;
        rage_ui::invalidate_missing_icons();
        let fresh = scan_applications();
        if fresh != self.apps {
            self.apps = fresh;
            let items = self.build_launchpad_items();
            let m = LaunchpadMetrics::compute(
                self.layout.launcher.size.w as f32,
                self.layout.launcher.size.h as f32,
            );
            let total_pages = items.len().div_ceil(m.per_page).max(1);
            if self.launchpad_page >= total_pages {
                self.launchpad_page = total_pages.saturating_sub(1);
            }
            if let Some(folder_idx) = self.launchpad_folder_open {
                if !matches!(items.get(folder_idx), Some(LaunchpadItem::Folder { .. })) {
                    self.launchpad_folder_open = None;
                }
            }
            self.overlay_dirty = true;
            self.dock_dirty = true;
            return true;
        }
        false
    }

    pub fn toggle_overlay(&mut self, target: ActiveOverlay) {
        if self.overlay == ActiveOverlay::PowerSplash {
            return;
        }
        self.open_menu = None;
        self.last_popup_hover = None;
        self.last_launcher_hover = None;
        self.last_lock_hover = 0;
        self.last_switcher_hover = None;
        self.last_overview_hover = None;
        self.last_clipboard_hover = None;
        self.last_not_resp_hover = None;
        self.last_confirm_hover = None;
        self.last_wifi_modal_hover = None;
        self.last_overlay_hovered = false;
        self.hot_corner_enter = None;
        self.lock_auth_rx = None;
        let next = if self.overlay == target {
            ActiveOverlay::None
        } else {
            target
        };
        if self.overlay == ActiveOverlay::PolkitAuth && next != ActiveOverlay::PolkitAuth {
            if let Some(p) = self.polkit_prompt.take() {
                self.pending_polkit_cancel = Some(p.cookie);
            }
        }
        if self.overlay == ActiveOverlay::ConfirmDialog && next != ActiveOverlay::ConfirmDialog {
            self.confirm_dialog = None;
        }
        if self.overlay == ActiveOverlay::WifiPassword && next != ActiveOverlay::WifiPassword {
            self.wifi_password = None;
        }
        if self.overlay == ActiveOverlay::ScreenshotSelect && next != ActiveOverlay::ScreenshotSelect {
            self.screenshot_select = None;
            self.screenshot_cancelled = true;
        }
        self.overlay = next;
        if self.overlay == ActiveOverlay::Launcher {
            self.ui.reset_caret_blink();
            self.last_launcher_caret_visible = true;
            self.trigger_apps_refresh_async(true);
        } else {
            self.model.launcher_query.clear();
            self.launchpad_page = 0;
            self.launchpad_folder_open = None;
            self.launchpad_folder_len = 0;
        }
        if self.overlay != ActiveOverlay::ControlCenter {
            self.cc_subpanel = ControlCenterSubpanel::Main;
        }
        if self.overlay == ActiveOverlay::LockScreen {
            let (date_text, time_text) = current_date_and_time();
            self.auth_model.date_text = date_text;
            self.auth_model.time_text = time_text;
            self.auth_model.battery_pct = self.model.battery_pct;
            self.auth_model.wifi_on = self.model.wifi_enabled;
            self.auth_model.keyboard_layout = self.model.keyboard_layout.clone();
            self.auth_model.clear_sensitive();
        } else {
            self.auth_model.clear_sensitive();
        }
        self.ui_dirty = true;
    }

    /// Starts native interactive fullscreen region/window screenshot selection overlay.
    pub fn begin_screenshot_select(
        &mut self,
        mode: ScreenshotSelectMode,
        dest_path: String,
        include_pointer: bool,
    ) {
        self.begin_screenshot_select_configured(
            mode,
            dest_path,
            include_pointer,
            0,
            ScreenshotSaveTarget::FileAndClipboard,
            false,
        );
    }

    /// Starts native Region / Window screenshot selection with explicit timer, destination and preview policy.
    pub fn begin_screenshot_select_configured(
        &mut self,
        mode: ScreenshotSelectMode,
        dest_path: String,
        include_pointer: bool,
        delay_secs: u8,
        save_target: ScreenshotSaveTarget,
        suppress_preview_card: bool,
    ) {
        if self.overlay == ActiveOverlay::LockScreen {
            self.screenshot_cancelled = true;
            return;
        }
        self.open_menu = None;
        self.completed_screenshot = None;
        self.screenshot_cancelled = false;
        self.dismiss_screenshot_preview();
        self.screenshot_select = Some(ScreenshotSelectState {
            mode,
            dest_path,
            include_pointer,
            delay_secs,
            save_target,
            suppress_preview_card,
            drag_start: None,
            drag_current: None,
            locked_rect: None,
            active_handle: None,
            hovered_handle: None,
            last_box_click: None,
            hovered_window_rect: None,
            hovered_window_key: None,
            hovered_window_title: None,
            countdown_until: None,
            countdown_last_rem: 0,
            countdown_crop: None,
            countdown_window_key: None,
        });
        self.overlay = ActiveOverlay::ScreenshotSelect;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    /// Updates hovered window highlight and window key during `ScreenshotSelectMode::Window`.
    pub fn update_screenshot_hovered_window(
        &mut self,
        rect: Option<Rect>,
        title: Option<String>,
        window_key: Option<u64>,
    ) {
        if self.overlay != ActiveOverlay::ScreenshotSelect {
            return;
        }
        if let Some(sel) = &mut self.screenshot_select {
            if sel.mode == ScreenshotSelectMode::Window
                && (sel.hovered_window_rect != rect
                    || sel.hovered_window_key != window_key
                    || sel.hovered_window_title != title)
            {
                sel.hovered_window_rect = rect;
                sel.hovered_window_key = window_key;
                sel.hovered_window_title = title;
                self.overlay_dirty = true;
            }
        }
    }

    /// Cancels active screenshot selection overlay and restores normal shell state.
    pub fn cancel_screenshot_select(&mut self) {
        if self.overlay == ActiveOverlay::ScreenshotSelect || self.screenshot_select.is_some() {
            self.screenshot_select = None;
            if self.overlay == ActiveOverlay::ScreenshotSelect {
                self.overlay = ActiveOverlay::None;
            }
            self.screenshot_cancelled = true;
            self.overlay_dirty = true;
            self.ui_dirty = true;
        }
    }

    fn request_screenshot_capture(&mut self, crop: Option<Rect>, target_window_key: Option<u64>) {
        let Some(sel) = &mut self.screenshot_select else {
            return;
        };
        if sel.delay_secs > 0 {
            let secs = sel.delay_secs;
            sel.drag_start = None;
            sel.drag_current = None;
            sel.active_handle = None;
            sel.countdown_until = Some(Instant::now() + Duration::from_secs(secs as u64));
            sel.countdown_last_rem = secs;
            sel.countdown_crop = crop;
            sel.countdown_window_key = target_window_key;
            self.overlay_dirty = true;
            self.ui_dirty = true;
            return;
        }
        self.commit_screenshot_select(crop, target_window_key);
    }

    fn commit_screenshot_select(&mut self, crop: Option<Rect>, target_window_key: Option<u64>) {
        if let Some(sel) = self.screenshot_select.take() {
            self.completed_screenshot = Some(CompletedScreenshotSelection {
                path: sel.dest_path,
                crop,
                include_pointer: sel.include_pointer,
                save_target: sel.save_target,
                suppress_preview_card: sel.suppress_preview_card,
                target_window_key,
            });
        }
        if self.overlay == ActiveOverlay::ScreenshotSelect {
            self.overlay = ActiveOverlay::None;
        }
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    pub fn take_completed_screenshot(&mut self) -> Option<CompletedScreenshotSelection> {
        self.completed_screenshot.take()
    }

    pub fn take_screenshot_cancelled(&mut self) -> bool {
        std::mem::take(&mut self.screenshot_cancelled)
    }

    /// Logical bounds of the floating bottom-right Quick Screenshot Preview Card.
    pub fn screenshot_preview_rect(&self) -> Rect {
        let w = 300.0_f32;
        let h = 196.0_f32;
        let x = (self.output_size.w as f32 - w - 18.0).max(12.0);
        let dock_right = (self.layout.dock.loc.x + self.layout.dock.size.w) as f32;
        let y_bottom = if !self.dock_is_hidden() && x < dock_right + 14.0 {
            self.layout.dock.loc.y as f32 - h - 14.0
        } else {
            self.output_size.h as f32 - h - 18.0
        };
        let y = y_bottom.max(self.layout.topbar.size.h as f32 + 12.0);
        Rect::new(x, y, w, h)
    }

    fn screenshot_preview_rect_i(&self) -> Option<Rectangle<i32, Logical>> {
        self.screenshot_preview.as_ref().map(|_| {
            let r = self.screenshot_preview_rect();
            Rectangle::new(
                (r.x.round() as i32, r.y.round() as i32).into(),
                (r.w.round() as i32, r.h.round() as i32).into(),
            )
        })
    }

    /// Opens the floating bottom-right Quick Screenshot Preview Card for a saved PNG.
    pub fn show_screenshot_preview(&mut self, path: PathBuf, auto_copied: bool) {
        let dims = image_dimensions(&path);
        let thumbnail = load_image_file(&path, 552, 268, false);
        let now = Instant::now();
        self.screenshot_preview = Some(ActiveScreenshotPreview {
            path,
            copied_at: auto_copied.then_some(now),
            dims,
            thumbnail,
            created_at: now,
            hovered: false,
        });
        self.screenshot_preview_dirty = true;
        self.backdrop_dirty = true;
    }

    /// Dismisses the Quick Screenshot Preview Card cleanly.
    pub fn dismiss_screenshot_preview(&mut self) {
        if self.screenshot_preview.take().is_some() {
            self.screenshot_preview_buf = None;
            self.screenshot_preview_shadow_elem = None;
            self.screenshot_preview_dirty = false;
            self.backdrop_dirty = true;
            self.ui_dirty = true;
        }
    }

    pub fn matches_focused_info(&self, name: &str, app_id: Option<&str>) -> bool {
        self.last_focused_raw_title == name && self.model.focused_app_id.as_deref() == app_id
    }

    pub fn has_running_app_id(&self, app_id: &str) -> bool {
        self.last_running_app_ids.iter().any(|id| id == app_id)
    }

    pub fn set_focused_app_info(&mut self, name: &str, app_id: Option<&str>) -> bool {
        self.last_focused_raw_title = name.to_string();
        let clean = resolve_focused_app_name(name, app_id, &self.apps);
        let next_id = app_id.map(str::to_string);
        if self.model.focused_app_name != clean || self.model.focused_app_id != next_id {
            self.model.focused_app_name = clean;
            self.model.focused_app_id = next_id;
            self.topbar_dirty = true;
            return true;
        }
        false
    }

    fn build_keyboard_popup_items(&self) -> Vec<PopupMenuItem> {
        let is_ru = self.model.keyboard_layout.eq_ignore_ascii_case("RU");
        let layout_item = |active: bool, label: &str, idx: usize| {
            let txt = if active {
                format!("✓ {label}")
            } else {
                format!("   {label}")
            };
            PopupMenuItem::item(txt, PopupAction::SetKeyboardLayout(idx))
        };
        vec![
            layout_item(!is_ru, "English (US)", 0),
            layout_item(is_ru, "Russian", 1),
            PopupMenuItem::separator(),
            PopupMenuItem::item(
                if self.model.show_input_name {
                    "✓ Show Input Source Name"
                } else {
                    "   Show Input Source Name"
                },
                PopupAction::ToggleShowInputName,
            ),
            PopupMenuItem::separator(),
            PopupMenuItem::item(
                "Input Settings...",
                PopupAction::LaunchExec("rage-settings --tab input".into()),
            ),
        ]
    }

    fn build_battery_popup_items(&self) -> Vec<PopupMenuItem> {
        let batt_line = if self.model.battery_present {
            format!("Battery: {}% • {}", self.model.battery_pct, self.model.battery_status_text)
        } else {
            "AC Power (No Battery)".into()
        };
        let src_line = if self.model.battery_ac_online || !self.model.battery_present {
            "Power Source: Power Adapter"
        } else {
            "Power Source: Battery"
        };
        let profile_item = |id: &str, label: &str| {
            let active = self.model.power_profile.eq_ignore_ascii_case(id);
            let txt = if active {
                format!("✓ {label}")
            } else {
                format!("   {label}")
            };
            PopupMenuItem::item(txt, PopupAction::SetPowerProfile(id.to_string()))
        };
        vec![
            PopupMenuItem::header(batt_line),
            PopupMenuItem::header(src_line),
            PopupMenuItem::separator(),
            profile_item("power-saver", "Power Saver"),
            profile_item("balanced", "Balanced"),
            profile_item("performance", "Performance"),
            PopupMenuItem::separator(),
            PopupMenuItem::toggle("Show Percentage", self.model.show_battery_pct, PopupAction::ToggleBatteryPct),
            PopupMenuItem::separator(),
            PopupMenuItem::item(
                "Battery Settings...",
                PopupAction::LaunchExec("rage-settings --tab battery".into()),
            ),
        ]
    }

    fn build_wifi_popup_items(&self) -> Vec<PopupMenuItem> {
        let mut items = vec![PopupMenuItem::toggle(
            "Wi-Fi",
            self.model.wifi_enabled,
            PopupAction::ToggleWifi,
        )];
        if self.model.ethernet_connected {
            items.push(PopupMenuItem::header("Ethernet: Connected"));
        }
        items.push(PopupMenuItem::separator());
        if !self.model.wifi_enabled {
            if !self.model.ethernet_connected {
                items.push(PopupMenuItem::header("Wi-Fi is Turned Off"));
                items.push(PopupMenuItem::separator());
            }
        } else if self.model.wifi_networks.is_empty() {
            items.push(PopupMenuItem::header("Scanning networks..."));
            items.push(PopupMenuItem::separator());
        } else {
            for net in &self.model.wifi_networks {
                let prefix = if net.active { "✓" } else { "  " };
                items.push(PopupMenuItem::item(
                    format!("{prefix} {} ({}%)", net.ssid, net.signal),
                    PopupAction::ConnectWifi(net.ssid.clone()),
                ));
            }
            items.push(PopupMenuItem::separator());
        }
        if self.model.ethernet_connected {
            items.push(PopupMenuItem::item(
                "Network Settings...",
                PopupAction::LaunchExec("rage-settings --tab wifi".into()),
            ));
        }
        items.push(PopupMenuItem::item(
            "Wi-Fi Settings...",
            PopupAction::LaunchExec("rage-settings --tab wifi".into()),
        ));
        items
    }

    fn rebuild_open_popup_for_tag(&self, tag: &str) -> Option<Vec<PopupMenuItem>> {
        match tag {
            "wifi" => Some(self.build_wifi_popup_items()),
            "battery" => Some(self.build_battery_popup_items()),
            "kbd" => Some(self.build_keyboard_popup_items()),
            _ => None,
        }
    }

    fn trigger_wifi_scan_async(&mut self) {
        if self.wifi_scan_in_flight || cfg!(test) {
            return;
        }
        self.wifi_scan_in_flight = true;
        let tx = self.wifi_scan_tx.clone();
        std::thread::spawn(move || {
            let res = scan_wifi_networks_nmcli();
            let _ = tx.send(res);
        });
    }

    pub fn tick_clock(&mut self) -> bool {
        if self.last_clock_tick.elapsed() >= Duration::from_secs(1) {
            self.last_clock_tick = Instant::now();
            let now_lbl = current_clock_label_fmt(self.model.clock_24h);
            if self.model.clock_text != now_lbl {
                self.model.clock_text = now_lbl;
                let (date_text, time_text) = current_date_and_time();
                self.auth_model.date_text = date_text;
                self.auth_model.time_text = time_text;
                self.topbar_dirty = true;
                return true;
            }
        }
        false
    }

    /// Advances smooth Dock magnification, launch bounce, auto-hide slide, and LockScreen shake.
    pub fn tick_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.dock_last_tick).as_secs_f32().min(0.05);
        self.dock_last_tick = now;
        let mut dock_changed = false;
        let mut overlay_changed = false;
        let mut toasts_changed = false;

        let ramp_target = self.dock_mag_target;
        let ramp_diff = ramp_target - self.dock_mag_ramp;
        if ramp_diff.abs() > 0.002 {
            let alpha = 1.0 - (-dt / 0.065).exp();
            self.dock_mag_ramp += ramp_diff * alpha.clamp(0.05, 1.0);
            dock_changed = true;
        } else if ramp_diff.abs() > 0.0 {
            self.dock_mag_ramp = ramp_target;
            dock_changed = true;
        }

        let focus_diff = self.dock_mag_target_x - self.dock_mag_focus_x;
        if focus_diff.abs() > 0.3 {
            let alpha = 1.0 - (-dt / 0.024).exp();
            self.dock_mag_focus_x += focus_diff * alpha.clamp(0.15, 1.0);
            dock_changed = true;
        } else if focus_diff.abs() > 0.0 {
            self.dock_mag_focus_x = self.dock_mag_target_x;
            dock_changed = true;
        }

        let full_hide = (self.layout.dock.size.h as f32 + 20.0).max(24.0);
        let at_bottom_edge = self.ui.pointer_y >= (self.output_size.h as f32 - 3.0).max(0.0);
        let top_pad = if self.dock_mag_ramp > 0.05 { 28.0 } else { 14.0 };
        let in_dock_zone = self.ui.pointer_y >= (self.layout.dock.loc.y as f32 - top_pad)
            && self.ui.pointer_x >= self.layout.dock.loc.x as f32 - 24.0
            && self.ui.pointer_x <= (self.layout.dock.loc.x + self.layout.dock.size.w) as f32 + 24.0;
        let menu_open = self
            .open_menu
            .as_ref()
            .is_some_and(|m| m.tag.starts_with("dock:"));
        let mut waiting_dwell = false;
        let want_hidden = if !self.dock_auto_hide || self.overlay != ActiveOverlay::None {
            self.dock_leave_at = None;
            false
        } else if menu_open || at_bottom_edge {
            self.dock_leave_at = None;
            false
        } else if self.dock_hide_offset <= 10.0 && in_dock_zone {
            self.dock_leave_at = None;
            false
        } else if self.dock_hide_offset <= 10.0 {
            let leave_at = *self.dock_leave_at.get_or_insert(now);
            if now.duration_since(leave_at) >= Duration::from_millis(260) {
                true
            } else {
                waiting_dwell = true;
                false
            }
        } else {
            self.dock_leave_at = None;
            true
        };
        let hide_target = if want_hidden { full_hide } else { 0.0 };
        let hide_diff = hide_target - self.dock_hide_offset;
        if hide_diff.abs() > 0.4 {
            let tau = if hide_target < self.dock_hide_offset { 0.075 } else { 0.085 };
            let alpha = 1.0 - (-dt / tau).exp();
            self.dock_hide_offset += hide_diff * alpha.clamp(0.05, 1.0);
            dock_changed = true;
        } else if hide_diff.abs() > 0.0 {
            self.dock_hide_offset = hide_target;
            dock_changed = true;
        }

        let prev_bounces = self.dock_bounces.len();
        self.dock_bounces.retain(|_, b| {
            let elapsed = now.duration_since(b.started).as_secs_f32();
            if b.launching {
                elapsed < 1.92
            } else {
                elapsed < b.stop_at.unwrap_or(0.64)
            }
        });
        if !self.dock_bounces.is_empty() || self.dock_bounces.len() != prev_bounces {
            dock_changed = true;
        }

        if self.overlay == ActiveOverlay::LockScreen
            && self
                .auth_model
                .shake_start
                .is_some_and(|s| now.duration_since(s).as_secs_f32() < 0.45)
        {
            overlay_changed = true;
        }
        let mut lock_auth_pending = false;
        let lock_outcome = if let Some(rx) = &self.lock_auth_rx {
            match rx.try_recv() {
                Ok(ok) => Some(ok),
                Err(mpsc::TryRecvError::Empty) => {
                    lock_auth_pending = true;
                    None
                }
                Err(mpsc::TryRecvError::Disconnected) => Some(false),
            }
        } else {
            None
        };
        if let Some(ok) = lock_outcome {
            self.lock_auth_rx = None;
            self.auth_model.hint_text = None;
            if ok {
                self.overlay = ActiveOverlay::None;
                self.auth_model.clear_sensitive();
                self.last_lock_hover = 0;
                self.ui_dirty = true;
                self.mark_backdrop_dirty();
            } else {
                self.auth_model.trigger_error_shake("Incorrect password");
                overlay_changed = true;
            }
        }
        if self.overlay == ActiveOverlay::PolkitAuth
            && self
                .polkit_prompt
                .as_ref()
                .and_then(|p| p.shake_start)
                .is_some_and(|s| now.duration_since(s).as_secs_f32() < 0.45)
        {
            overlay_changed = true;
        }
        if self.overlay == ActiveOverlay::WifiPassword {
            self.ui.now = now;
            let caret_vis = self.ui.caret_visible();
            if caret_vis != self.last_wifi_caret_visible {
                self.last_wifi_caret_visible = caret_vis;
                overlay_changed = true;
            }
            if self
                .wifi_password
                .as_ref()
                .and_then(|w| w.shake_start)
                .is_some_and(|s| now.duration_since(s).as_secs_f32() < 0.45)
            {
                overlay_changed = true;
            }
        }
        if self.overlay == ActiveOverlay::PowerSplash {
            if let Some(ps) = &self.power_splash {
                let frame = (now.saturating_duration_since(ps.started_at).as_millis() / 80) as u64;
                if frame != self.last_power_splash_frame {
                    self.last_power_splash_frame = frame;
                    overlay_changed = true;
                }
            }
        }
        if self.overlay == ActiveOverlay::Launcher {
            self.ui.now = now;
            let caret_vis = self.ui.caret_visible();
            if caret_vis != self.last_launcher_caret_visible {
                self.last_launcher_caret_visible = caret_vis;
                overlay_changed = true;
            }
        }

        let prev_toasts = self.toasts.len();
        let mut expired_cmds = Vec::new();
        let mut toasts_moving = false;
        let top_y0 = self.layout.topbar.size.h as f32 + 10.0;
        let mut target_y = top_y0;
        let off_x = TOAST_WIDTH + 24.0;

        for t in &mut self.toasts {
            let dt_s = now.saturating_duration_since(t.last_tick).as_secs_f32().clamp(0.0, 0.05);
            let dt_ms = dt_s * 1000.0;
            t.last_tick = now;

            if !t.exiting {
                if t.expire_ms > 0 && !t.hovered {
                    t.elapsed_ms += dt_ms;
                    let bucket = (t.elapsed_ms / 50.0).floor() as u32;
                    if bucket != t.last_timer_bucket {
                        t.last_timer_bucket = bucket;
                        toasts_changed = true;
                    }
                    if t.elapsed_ms >= t.expire_ms as f32 {
                        t.exiting = true;
                        toasts_changed = true;
                        if t.transient && t.id != 0 {
                            expired_cmds.push(NotifShellCommand::Dismiss { id: t.id, reason: 1 });
                        }
                    }
                }
            }

            let step = 1.0 - (-dt_s * 15.0).exp();
            if t.exiting {
                if (t.anim_x - off_x).abs() > 0.5 {
                    t.anim_x += (off_x - t.anim_x) * step;
                    toasts_moving = true;
                } else {
                    t.anim_x = off_x;
                }
            } else {
                if t.anim_x.abs() > 0.5 {
                    t.anim_x *= 1.0 - step;
                    toasts_moving = true;
                } else {
                    t.anim_x = 0.0;
                }
                if (t.anim_y - target_y).abs() > 0.5 {
                    t.anim_y += (target_y - t.anim_y) * step;
                    toasts_moving = true;
                } else {
                    t.anim_y = target_y;
                }
                target_y += t.card_h + 8.0;
            }
        }
        self.toasts.retain(|t| !(t.exiting && t.anim_x >= TOAST_WIDTH + 16.0));
        if !expired_cmds.is_empty() {
            self.pending_notif_actions.extend(expired_cmds);
        }
        if toasts_moving || self.toasts.len() != prev_toasts {
            toasts_changed = true;
        }
        let mut osd_changed = false;
        if let Some(osd) = &self.osd {
            if now >= osd.expires_at {
                self.osd = None;
                osd_changed = true;
            }
        }

        let mut screenshot_countdown_active = false;
        let mut countdown_done: Option<(Option<Rect>, Option<u64>)> = None;
        if self.overlay == ActiveOverlay::ScreenshotSelect {
            if let Some(sel) = &mut self.screenshot_select {
                if let Some(deadline) = sel.countdown_until {
                    if now >= deadline {
                        countdown_done = Some((sel.countdown_crop, sel.countdown_window_key));
                        sel.countdown_until = None;
                    } else {
                        screenshot_countdown_active = true;
                        let rem = deadline.duration_since(now).as_secs_f32().ceil().max(1.0) as u8;
                        if rem != sel.countdown_last_rem {
                            sel.countdown_last_rem = rem;
                            overlay_changed = true;
                        }
                    }
                }
            }
        }
        if let Some((crop, wkey)) = countdown_done {
            self.commit_screenshot_select(crop, wkey);
            overlay_changed = true;
        }

        let mut preview_changed = false;
        if let Some(preview) = &mut self.screenshot_preview {
            if preview.hovered {
                preview.created_at = now;
            }
            if preview
                .copied_at
                .is_some_and(|t| now.duration_since(t) >= Duration::from_secs(3))
            {
                preview.copied_at = None;
                self.screenshot_preview_dirty = true;
                preview_changed = true;
            }
            if !preview.hovered && now.duration_since(preview.created_at) >= Duration::from_secs(9)
            {
                self.dismiss_screenshot_preview();
                preview_changed = true;
            }
        }

        let mut vol_changed = false;
        while let Ok(v) = self.init_vol_rx.try_recv() {
            if (self.model.volume - v).abs() > 0.005 {
                self.model.volume = v;
                self.topbar_dirty = true;
                vol_changed = true;
            }
        }

        let mut status_changed = self.tick_clock();
        while let Ok(batt) = self.power_rx.try_recv() {
            if self.model.battery_pct != batt.percent
                || self.model.battery_charging != batt.charging
                || self.model.battery_ac_online != batt.ac_online
                || self.model.battery_present != batt.present
                || self.model.battery_status_text != batt.status
            {
                self.model.battery_pct = batt.percent;
                self.model.battery_charging = batt.charging;
                self.model.battery_ac_online = batt.ac_online;
                self.model.battery_present = batt.present;
                self.model.battery_status_text = batt.status;
                self.auth_model.battery_pct = batt.percent;
                self.topbar_dirty = true;
                status_changed = true;
                if let Some(menu) = &self.open_menu {
                    if menu.tag == "battery" {
                        let x = menu.rect.x;
                        let y = menu.rect.y;
                        let w = menu.rect.w;
                        self.open_menu = Some(PopupMenu::new(
                            "battery",
                            x,
                            y,
                            w,
                            self.output_size,
                            self.build_battery_popup_items(),
                        ));
                        self.popup_dirty = true;
                    }
                }
            }
        }
        while let Ok(net) = self.net_rx.try_recv() {
            let prev_kind = IconKind::wifi_for_signal(
                self.model.wifi_enabled,
                self.model.wifi_connected,
                self.model.wifi_signal_pct,
            );
            let next_kind = IconKind::wifi_for_signal(
                self.model.wifi_enabled,
                net.wifi_connected,
                net.wifi_signal_pct,
            );
            if self.model.wifi_connected != net.wifi_connected
                || self.model.ethernet_connected != net.ethernet_connected
                || prev_kind != next_kind
            {
                self.topbar_dirty = true;
                status_changed = true;
            }
            self.model.wifi_connected = net.wifi_connected;
            self.model.ethernet_connected = net.ethernet_connected;
            self.model.wifi_signal_pct = net.wifi_signal_pct;
        }
        while let Ok((en_opt, nets)) = self.wifi_scan_rx.try_recv() {
            self.wifi_scan_in_flight = false;
            if let Some(en) = en_opt {
                if self.model.wifi_enabled != en {
                    self.model.wifi_enabled = en;
                    self.topbar_dirty = true;
                    status_changed = true;
                }
            }
            if let Some(active) = nets.iter().find(|n| n.active) {
                let prev_kind = IconKind::wifi_for_signal(
                    self.model.wifi_enabled,
                    self.model.wifi_connected,
                    self.model.wifi_signal_pct,
                );
                let next_kind = IconKind::wifi_for_signal(self.model.wifi_enabled, true, active.signal);
                self.model.wifi_connected = true;
                self.model.wifi_signal_pct = active.signal;
                if prev_kind != next_kind {
                    self.topbar_dirty = true;
                    status_changed = true;
                }
            }
            if self.model.wifi_networks != nets {
                self.model.wifi_networks = nets;
                status_changed = true;
            }
            if let Some(menu) = &self.open_menu {
                if menu.tag == "wifi" {
                    let x = menu.rect.x;
                    let y = menu.rect.y;
                    let w = menu.rect.w;
                    self.open_menu = Some(PopupMenu::new(
                        "wifi",
                        x,
                        y,
                        w,
                        self.output_size,
                        self.build_wifi_popup_items(),
                    ));
                    self.popup_dirty = true;
                }
            }
        }
        while let Ok(res) = self.wifi_connect_rx.try_recv() {
            if res.ok {
                if self.overlay == ActiveOverlay::WifiPassword
                    && self.wifi_password.as_ref().is_some_and(|w| w.ssid == res.ssid)
                {
                    self.wifi_password = None;
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                }
                self.topbar_dirty = true;
                status_changed = true;
            } else if res.was_saved_attempt {
                self.open_wifi_password_modal(
                    res.ssid,
                    res.security,
                    res.error_msg
                        .or_else(|| Some("Could not connect with saved credentials".into())),
                );
                status_changed = true;
            } else if self.overlay == ActiveOverlay::WifiPassword
                && self.wifi_password.as_ref().is_some_and(|w| w.ssid == res.ssid)
            {
                if let Some(w) = &mut self.wifi_password {
                    w.connecting = false;
                    w.error = Some(
                        res.error_msg
                            .unwrap_or_else(|| "Incorrect password or connection failed".into()),
                    );
                    w.shake_start = Some(Instant::now());
                }
                self.overlay_dirty = true;
                status_changed = true;
            }
        }
        while let Ok(prof) = self.power_profile_rx.try_recv() {
            if self.model.power_profile != prof {
                self.model.power_profile = prof;
                self.topbar_dirty = true;
                status_changed = true;
                if let Some(menu) = &self.open_menu {
                    if menu.tag == "battery" {
                        let x = menu.rect.x;
                        let y = menu.rect.y;
                        let w = menu.rect.w;
                        self.open_menu = Some(PopupMenu::new(
                            "battery",
                            x,
                            y,
                            w,
                            self.output_size,
                            self.build_battery_popup_items(),
                        ));
                        self.popup_dirty = true;
                    }
                }
            }
        }

        let mut apps_changed = false;
        while let Ok((fp, fresh)) = self.apps_rx.try_recv() {
            if self.apply_scanned_apps(fp, fresh) {
                apps_changed = true;
            }
        }
        if now.duration_since(self.last_apps_check) >= Duration::from_secs(15) {
            self.last_apps_check = now;
            self.trigger_apps_refresh_async(false);
        }

        let mut hot_corner_waiting = false;
        if let Some((corner, entered_at)) = self.hot_corner_enter {
            if !self.hot_corner_fired {
                if now.duration_since(entered_at) >= Duration::from_millis(240) {
                    self.hot_corner_fired = true;
                    self.pending_hot_corner = Some(corner);
                } else {
                    hot_corner_waiting = true;
                }
            }
        }

        if dock_changed {
            self.dock_dirty = true;
        }
        self.ui.now = now;
        let ui_anim_active = self.ui.any_animations_active() || self.ui.active_switch.is_some();
        if ui_anim_active {
            if self.open_menu.is_some() {
                self.popup_dirty = true;
            }
            if matches!(
                self.overlay,
                ActiveOverlay::WifiPassword | ActiveOverlay::ControlCenter
            ) {
                overlay_changed = true;
            }
        }
        if overlay_changed {
            self.overlay_dirty = true;
        }
        if toasts_changed {
            self.toasts_dirty = true;
        }
        if osd_changed {
            self.osd_dirty = true;
        }
        dock_changed
            || ui_anim_active
            || waiting_dwell
            || hot_corner_waiting
            || overlay_changed
            || toasts_changed
            || osd_changed
            || preview_changed
            || screenshot_countdown_active
            || apps_changed
            || vol_changed
            || status_changed
            || lock_auth_pending
    }

    pub fn set_snap_preview(&mut self, preview: Option<(crate::handlers::WindowSnap, Rect)>) {
        if self.snap_preview != preview {
            self.snap_preview = preview;
            self.backdrop_dirty = true;
        }
    }

    pub fn set_active_workspace(&mut self, active: usize, counts: [usize; 4]) {
        self.active_workspace = active.min(3);
        self.workspace_counts = counts;
        if self.overlay == ActiveOverlay::Overview {
            self.overlay_dirty = true;
        }
    }

    pub fn take_hot_corner_trigger(&mut self) -> Option<HotCorner> {
        self.pending_hot_corner.take()
    }

    pub fn push_clipboard_entry(&mut self, raw: String) {
        let cleaned = raw.trim_matches('\0').to_string();
        if cleaned.trim().is_empty() {
            return;
        }
        if self.clipboard_entries.first().is_some_and(|e| e.text == cleaned) {
            return;
        }
        self.clipboard_entries.retain(|e| e.text != cleaned);
        let preview = cleaned
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let char_count = cleaned.chars().count();
        self.clipboard_entries.insert(
            0,
            ClipboardEntry {
                text: cleaned,
                preview,
                char_count,
            },
        );
        self.clipboard_entries.truncate(20);
        self.clipboard_selected = 0;
        if self.overlay == ActiveOverlay::ClipboardHistory {
            self.overlay_dirty = true;
        }
    }

    pub fn open_window_switcher(&mut self, entries: Vec<SwitcherEntry>, reverse: bool) {
        if entries.is_empty() {
            return;
        }
        self.open_menu = None;
        self.switcher_entries = entries;
        self.switcher_selected = if self.switcher_entries.len() == 1 {
            0
        } else if reverse {
            self.switcher_entries.len() - 1
        } else {
            1
        };
        self.last_switcher_hover = None;
        self.overlay = ActiveOverlay::WindowSwitcher;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    pub fn step_window_switcher(&mut self, reverse: bool) {
        if self.switcher_entries.is_empty() {
            return;
        }
        let n = self.switcher_entries.len();
        self.switcher_selected = if reverse {
            (self.switcher_selected + n - 1) % n
        } else {
            (self.switcher_selected + 1) % n
        };
        self.overlay_dirty = true;
    }

    pub fn take_switcher_commit(&mut self) -> Option<u32> {
        if self.overlay != ActiveOverlay::WindowSwitcher {
            return None;
        }
        let key = self
            .switcher_entries
            .get(self.switcher_selected)
            .map(|e| e.window_key);
        self.overlay = ActiveOverlay::None;
        self.switcher_entries.clear();
        self.last_switcher_hover = None;
        self.overlay_dirty = true;
        self.ui_dirty = true;
        key
    }

    pub fn open_overview(&mut self, active_ws: usize, ws_counts: [usize; 4], cards: Vec<OverviewCard>) {
        self.open_menu = None;
        self.active_workspace = active_ws.min(3);
        self.workspace_counts = ws_counts;
        self.overview_cards = cards;
        self.overview_selected = (!self.overview_cards.is_empty()).then_some(0);
        self.last_overview_hover = None;
        self.overlay = ActiveOverlay::Overview;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    pub fn refresh_overview(&mut self, active_ws: usize, ws_counts: [usize; 4], cards: Vec<OverviewCard>) {
        self.active_workspace = active_ws.min(3);
        self.workspace_counts = ws_counts;
        self.overview_cards = cards;
        self.overview_selected = self
            .overview_selected
            .filter(|i| *i < self.overview_cards.len())
            .or_else(|| (!self.overview_cards.is_empty()).then_some(0));
        if self.overlay == ActiveOverlay::Overview {
            self.overlay_dirty = true;
        }
    }

    pub fn show_not_responding(&mut self, nr: NotRespondingState) {
        self.open_menu = None;
        self.not_responding = Some(nr);
        self.last_not_resp_hover = None;
        self.overlay = ActiveOverlay::NotResponding;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    pub fn dismiss_not_responding_for(&mut self, window_key: u32) {
        if self
            .not_responding
            .as_ref()
            .is_some_and(|n| n.window_key == window_key)
        {
            self.not_responding = None;
            if self.overlay == ActiveOverlay::NotResponding {
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
            }
        }
    }

    pub fn open_confirm_dialog(&mut self, kind: ConfirmDialogKind) {
        if matches!(self.overlay, ActiveOverlay::LockScreen | ActiveOverlay::PowerSplash) {
            return;
        }
        self.open_menu = None;
        self.confirm_dialog = Some(ConfirmDialogState { kind });
        self.last_confirm_hover = None;
        self.pending_confirmed_power = None;
        self.pending_confirmed_logout = false;
        self.overlay = ActiveOverlay::ConfirmDialog;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    /// Shows the opaque fullscreen power/reboot transition splash (`#0b0d12`) matching Plymouth.
    pub fn show_power_splash(&mut self, label: impl Into<String>) {
        self.open_menu = None;
        self.confirm_dialog = None;
        self.wifi_password = None;
        self.not_responding = None;
        self.osd = None;
        let now = Instant::now();
        self.power_splash = Some(PowerSplashState {
            label: label.into(),
            started_at: now,
        });
        self.last_power_splash_frame = 0;
        self.overlay = ActiveOverlay::PowerSplash;
        self.ui_dirty = true;
        self.overlay_dirty = true;
    }

    pub fn open_wifi_password_modal(
        &mut self,
        ssid: String,
        security: String,
        error: Option<String>,
    ) {
        if self.overlay == ActiveOverlay::LockScreen {
            return;
        }
        self.open_menu = None;
        let shake_start = error.as_ref().map(|_| Instant::now());
        self.wifi_password = Some(WifiPasswordState {
            ssid,
            security,
            password: String::new(),
            show_password: false,
            connecting: false,
            error,
            shake_start,
        });
        self.last_wifi_modal_hover = None;
        self.ui.reset_caret_blink();
        self.last_wifi_caret_visible = true;
        self.overlay = ActiveOverlay::WifiPassword;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    pub fn take_confirmed_power_action(&mut self) -> Option<PowerAction> {
        self.pending_confirmed_power.take()
    }

    pub fn take_confirmed_logout(&mut self) -> bool {
        std::mem::take(&mut self.pending_confirmed_logout)
    }

    fn submit_wifi_password(&mut self) {
        let Some(modal) = &mut self.wifi_password else {
            return;
        };
        if modal.connecting {
            return;
        }
        if modal.password.is_empty() {
            modal.error = Some("Password cannot be empty".into());
            modal.shake_start = Some(Instant::now());
            self.overlay_dirty = true;
            return;
        }
        modal.connecting = true;
        modal.error = None;
        let ssid = modal.ssid.clone();
        let security = modal.security.clone();
        let pass = modal.password.clone();
        self.overlay_dirty = true;
        if !cfg!(test) {
            let scan_tx = self.wifi_scan_tx.clone();
            let conn_tx = self.wifi_connect_tx.clone();
            std::thread::spawn(move || {
                let out = Command::new("nmcli")
                    .args(["dev", "wifi", "connect", &ssid, "password", &pass])
                    .output();
                let (ok, error_msg) = match out {
                    Ok(o) if o.status.success() => (true, None),
                    Ok(o) => {
                        let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        let msg = if !stderr.is_empty() { stderr } else { stdout };
                        (false, (!msg.is_empty()).then_some(msg))
                    }
                    Err(e) => (false, Some(e.to_string())),
                };
                let _ = conn_tx.send(WifiConnectResult {
                    ssid,
                    security,
                    ok,
                    error_msg,
                    was_saved_attempt: false,
                });
                let res = scan_wifi_networks_nmcli();
                let _ = scan_tx.send(res);
            });
        }
    }

    fn toast_rect_xy(out_w: i32, anim_x: f32, anim_y: f32, card_h: f32) -> Rect {
        let base_x = (out_w as f32 - (TOAST_WIDTH + 14.0)).max(12.0);
        Rect::new(base_x + anim_x, anim_y, TOAST_WIDTH, card_h.max(72.0))
    }

    fn toast_rect_of(&self, t: &ActiveToast) -> Rect {
        Self::toast_rect_xy(self.output_size.w, t.anim_x, t.anim_y, t.card_h)
    }

    fn toast_alpha_of(t: &ActiveToast) -> f32 {
        (1.0 - (t.anim_x / (TOAST_WIDTH + 24.0)))
            .clamp(0.0, 1.0)
            .powf(0.75)
    }

    #[cfg(test)]
    fn toast_rect(&self, idx: usize) -> Rect {
        self.toasts
            .get(idx)
            .map(|t| self.toast_rect_of(t))
            .unwrap_or_else(|| Self::toast_rect_xy(self.output_size.w, 0.0, self.layout.topbar.size.h as f32 + 10.0, 76.0))
    }

    fn osd_rect(&self) -> Rect {
        let ow = 224.0;
        let oh = 54.0;
        let ox = ((self.output_size.w as f32 - ow) * 0.5).max(12.0);
        let oy = (self.layout.dock.loc.y as f32 - oh - 46.0)
            .max(self.layout.topbar.size.h as f32 + 16.0);
        Rect::new(ox, oy, ow, oh)
    }

    pub fn dock_is_hidden(&self) -> bool {
        self.dock_auto_hide && self.dock_hide_offset >= (self.layout.dock.size.h as f32 + 18.0)
    }

    fn backdrop_has_extra_frosted(&self) -> bool {
        self.overlay != ActiveOverlay::None
            || self.open_menu.is_some()
            || !self.toasts.is_empty()
            || self.osd.is_some()
            || self.screenshot_preview.is_some()
            || self.snap_preview.is_some()
    }

    fn needs_medium_deep_tiers(&self) -> bool {
        self.overlay != ActiveOverlay::None
            || self.open_menu.is_some()
            || !self.toasts.is_empty()
            || self.osd.is_some()
    }

    fn backdrop_promotion_needed(&self) -> bool {
        let dock_revealed = self.backdrop_dock_was_hidden && !self.dock_is_hidden();
        let overlay_entered = !self.backdrop_overlay_active && self.backdrop_has_extra_frosted();
        dock_revealed || overlay_entered
    }

    pub fn mark_backdrop_dirty(&mut self) {
        self.backdrop_dirty = true;
        self.backdrop_content_dirty = false;
        self.backdrop_stale = false;
    }

    pub fn mark_backdrop_content_dirty(&mut self) {
        if !self.backdrop_dirty {
            self.backdrop_content_dirty = true;
        }
    }

    pub fn mark_backdrop_stale(&mut self) {
        self.backdrop_stale = true;
        self.backdrop_tiers_valid = false;
    }

    /// Returns true if `rect` intersects any currently visible frosted-glass panel or active overlay.
    pub fn rect_overlaps_frosted_panels(
        &self,
        rect: Rectangle<i32, Logical>,
        panels_hidden: bool,
    ) -> bool {
        if panels_hidden {
            return false;
        }
        match self.overlay {
            ActiveOverlay::Launcher
            | ActiveOverlay::Overview
            | ActiveOverlay::LockScreen
            | ActiveOverlay::WindowSwitcher
            | ActiveOverlay::ClipboardHistory
            | ActiveOverlay::NotResponding
            | ActiveOverlay::ConfirmDialog
            | ActiveOverlay::WifiPassword
            | ActiveOverlay::PowerSplash
            | ActiveOverlay::ScreenshotSelect => return true,
            ActiveOverlay::ControlCenter => {
                if rects_overlap(rect, self.layout.control_center) {
                    return true;
                }
            }
            ActiveOverlay::NotificationCenter => {
                if rects_overlap(
                    rect,
                    self.layout
                        .notification_center_rect_for(self.model.dnd_enabled, &self.notif_history, &self.nc_expanded_groups),
                ) {
                    return true;
                }
            }
            ActiveOverlay::PolkitAuth => {
                if rects_overlap(rect, self.layout.polkit_dialog) {
                    return true;
                }
            }
            ActiveOverlay::None => {}
        }
        if (self.overlay != ActiveOverlay::None || self.topbar_scrim_buf.is_none())
            && rects_overlap(rect, self.layout.topbar)
        {
            return true;
        }
        if !self.dock_is_hidden() {
            let hide_y = self.dock_hide_offset.round() as i32;
            let dock_rect = Rectangle::new(
                (self.layout.dock.loc.x, self.layout.dock.loc.y + hide_y).into(),
                self.layout.dock.size,
            );
            if rects_overlap(rect, dock_rect) {
                return true;
            }
        }
        if let Some(menu) = &self.open_menu {
            let mr = Rectangle::new(
                (menu.rect.x.floor() as i32, menu.rect.y.floor() as i32).into(),
                (menu.rect.w.ceil() as i32, menu.rect.h.ceil() as i32).into(),
            );
            if rects_overlap(rect, mr) {
                return true;
            }
        }
        if self.osd.is_some() {
            let or = self.osd_rect();
            let osd_i = Rectangle::new(
                (or.x.floor() as i32, or.y.floor() as i32).into(),
                (or.w.ceil() as i32, or.h.ceil() as i32).into(),
            );
            if rects_overlap(rect, osd_i) {
                return true;
            }
        }
        for t in &self.toasts {
            let tr = self.toast_rect_of(t);
            let toast_i = Rectangle::new(
                (tr.x.floor() as i32, tr.y.floor() as i32).into(),
                (tr.w.ceil() as i32, tr.h.ceil() as i32).into(),
            );
            if rects_overlap(rect, toast_i) {
                return true;
            }
        }
        if let Some((_, sr)) = self.snap_preview {
            let snap_i = Rectangle::new(
                (sr.x.floor() as i32, sr.y.floor() as i32).into(),
                (sr.w.ceil() as i32, sr.h.ceil() as i32).into(),
            );
            if rects_overlap(rect, snap_i) {
                return true;
            }
        }
        if let Some(preview_i) = self.screenshot_preview_rect_i() {
            if rects_overlap(rect, preview_i) {
                return true;
            }
        }
        false
    }

    pub fn needs_redraw(&self) -> bool {
        self.ui_dirty
            || self.topbar_dirty
            || self.dock_dirty
            || self.popup_dirty
            || self.overlay_dirty
            || self.toasts_dirty
            || self.osd_dirty
            || self.screenshot_preview_dirty
            || self.backdrop_dirty
            || (self.backdrop_content_dirty
                && self.last_backdrop_update.elapsed() >= Duration::from_millis(80))
            || (self.backdrop_stale && self.backdrop_promotion_needed())
            || (self.needs_medium_deep_tiers() && !self.backdrop_tiers_valid)
    }

    pub fn set_keyboard_layout(&mut self, label: impl Into<String>) {
        let lbl = label.into();
        if self.model.keyboard_layout != lbl {
            self.model.keyboard_layout = lbl.clone();
            self.topbar_dirty = true;
        }
        if self.auth_model.keyboard_layout != lbl {
            self.auth_model.keyboard_layout = lbl.clone();
            if self.overlay == ActiveOverlay::LockScreen {
                self.overlay_dirty = true;
            }
        }
        if self.overlay != ActiveOverlay::LockScreen {
            self.show_osd(IconKind::Settings, format!("Layout: {lbl}"), None);
        }
    }

    pub fn set_tray_items(&mut self, items: Vec<TrayItem>) {
        if self.model.tray_items != items {
            if items.len() <= 4 {
                self.model.tray_overflow_expanded = false;
            }
            self.model.tray_items = items;
            self.topbar_dirty = true;
        }
    }

    pub fn open_tray_menu(&mut self, tag: String, anchor_x: f32, items: Vec<PopupMenuItem>) {
        if items.is_empty() || self.overlay != ActiveOverlay::None {
            return;
        }
        let top_y = self.layout.topbar.size.h as f32 + 4.0;
        self.open_menu = Some(PopupMenu::new(
            tag,
            anchor_x - 95.0,
            top_y,
            215.0,
            self.output_size,
            items,
        ));
        self.popup_dirty = true;
        self.topbar_dirty = true;
        self.ui_dirty = true;
    }

    pub fn show_osd(&mut self, icon: IconKind, label: impl Into<String>, value: Option<f32>) {
        self.osd = Some(ActiveOsd {
            icon,
            label: label.into(),
            value,
            expires_at: Instant::now() + Duration::from_millis(1800),
        });
        self.osd_dirty = true;
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        let next = (self.model.volume + delta).clamp(0.0, 1.0);
        self.model.volume = next;
        let _ = self.volume_tx.send((next, Some(false)));
        self.topbar_dirty = true;
        if self.overlay == ActiveOverlay::ControlCenter {
            self.overlay_dirty = true;
        }
        self.show_osd(IconKind::Volume, "Volume", Some(next));
    }

    pub fn toggle_volume_mute(&mut self) {
        let muting = self.model.volume > 0.01;
        if muting {
            self.model.volume = 0.0;
        } else {
            self.model.volume = 0.5;
        }
        let next = self.model.volume;
        let _ = self.volume_tx.send((next, Some(muting)));
        self.topbar_dirty = true;
        if self.overlay == ActiveOverlay::ControlCenter {
            self.overlay_dirty = true;
        }
        let lbl = if muting { "Muted" } else { "Volume" };
        self.show_osd(IconKind::Volume, lbl, Some(next));
    }

    pub fn adjust_brightness(&mut self, delta: f32) {
        let next = (self.model.brightness + delta).clamp(0.05, 1.0);
        self.model.brightness = next;
        if let Some(bl) = self.backlights.first().cloned() {
            let _ = self.backlight_tx.send((bl, next));
        }
        if self.overlay == ActiveOverlay::ControlCenter {
            self.overlay_dirty = true;
        }
        self.show_osd(IconKind::Brightness, "Brightness", Some(next));
    }

    /// Convenience test helper pushing a notification with default hints.
    #[cfg(test)]
    pub fn push_notification(
        &mut self,
        id: u32,
        app_name: String,
        summary: String,
        body: String,
        raw_actions: Vec<String>,
    ) {
        self.push_notification_record(NotificationRecord {
            id,
            app_name,
            summary,
            body,
            actions: raw_actions,
            ..NotificationRecord::default()
        });
    }

    /// Marks any active floating toast with `id` to slide out smoothly.
    fn start_toast_exit(&mut self, id: u32) {
        let mut changed = false;
        for t in &mut self.toasts {
            if t.id == id && !t.exiting {
                t.exiting = true;
                t.hovered = false;
                changed = true;
            }
        }
        if changed {
            self.toasts_dirty = true;
        }
    }

    fn refresh_muted_notif_apps(&mut self) {
        sync_notif_rule_file(
            rage_theme::notif_rules_path(),
            &mut self.muted_notif_mtime,
            &mut self.muted_notif_apps,
            rage_theme::load_muted_notif_apps_from,
        );
    }

    pub(crate) fn should_play_notification_sound(
        &mut self,
        desktop_entry: &str,
        app_name: &str,
        urgency: u8,
        suppress_sound: bool,
        is_new_toast: bool,
    ) -> bool {
        if !is_new_toast || !self.model.notif_sound || suppress_sound || urgency == 0 {
            return false;
        }
        if self.model.dnd_enabled && urgency < 2 {
            return false;
        }
        sync_notif_rule_file(
            rage_theme::notif_sound_rules_path(),
            &mut self.silent_notif_mtime,
            &mut self.silent_notif_apps,
            load_effective_silent_notif_apps,
        );
        !rage_theme::is_notif_app_muted(&self.silent_notif_apps, desktop_entry, app_name)
    }

    fn dismiss_notif_group(&mut self, app_key: &str) {
        let mut removed_ids = Vec::new();
        self.notif_history.retain(|item| {
            if crate::shell_ui::notification_app_key(&item.desktop_entry, &item.app_name) == app_key {
                if item.id != 0 {
                    removed_ids.push(item.id);
                }
                false
            } else {
                true
            }
        });
        self.nc_expanded_groups.remove(app_key);
        self.model.notif_unread_count = self.notif_history.len();
        for id in removed_ids {
            self.start_toast_exit(id);
            self.pending_notif_actions.push(NotifShellCommand::Dismiss { id, reason: 2 });
        }
        self.topbar_dirty = true;
        self.overlay_dirty = true;
    }

    /// Processes a full FreeDesktop notification record (`hints`, `urgency`, `expire_timeout`, `actions`).
    pub fn push_notification_record(&mut self, rec: NotificationRecord) {
        let (default_action, actions) = parse_notification_actions(&rec.actions);
        let now = Instant::now();
        let time_label = if self.model.clock_24h {
            current_date_and_time().1
        } else {
            let full = current_clock_label_fmt(false);
            let parts: Vec<&str> = full.split_whitespace().collect();
            if parts.len() >= 2 {
                format!("{} {}", parts[parts.len() - 2], parts[parts.len() - 1])
            } else {
                current_date_and_time().1
            }
        };
        let progress = (0..=100).contains(&rec.progress).then_some(rec.progress as u8);
        let default_ms = (i32::from(self.model.notif_duration_secs.clamp(2, 30))) * 1000;
        let expire_ms = if rec.urgency >= 2 || rec.expire_timeout == 0 {
            0
        } else if rec.expire_timeout > 0 {
            rec.expire_timeout.clamp(2000, 30_000)
        } else {
            default_ms
        };
        let thumbnail = (!rec.image_path.trim().is_empty())
            .then(|| load_image_file(Path::new(&rec.image_path), 96, 96, false).map(Arc::new))
            .flatten();

        let nc_card_w = (self.layout.notification_center.size.w as f32 - 28.0).max(180.0);
        let (hist_lines, hist_h) = compute_notification_body_and_height(
            &mut self.fonts,
            nc_card_w,
            &rec.body,
            actions.len(),
            progress.is_some(),
            thumbnail.is_some(),
            3,
            false,
        );

        if !rec.transient {
            if let Some(existing) = self
                .notif_history
                .iter_mut()
                .find(|n| n.id == rec.id && rec.id != 0)
            {
                existing.app_name = rec.app_name.clone();
                existing.app_icon = rec.app_icon.clone();
                existing.desktop_entry = rec.desktop_entry.clone();
                existing.image_path = rec.image_path.clone();
                existing.thumbnail = thumbnail.clone();
                existing.summary = rec.summary.clone();
                existing.body = rec.body.clone();
                existing.body_lines = hist_lines;
                existing.card_h = hist_h;
                existing.actions = actions.clone();
                existing.default_action = default_action.clone();
                existing.urgency = rec.urgency;
                existing.resident = rec.resident;
                existing.progress = progress;
                existing.category = rec.category.clone();
                existing.time_label = time_label.clone();
                existing.created_at = now;
            } else {
                self.notif_history.insert(
                    0,
                    NotificationHistoryItem {
                        id: rec.id,
                        app_name: rec.app_name.clone(),
                        app_icon: rec.app_icon.clone(),
                        desktop_entry: rec.desktop_entry.clone(),
                        image_path: rec.image_path.clone(),
                        thumbnail: thumbnail.clone(),
                        summary: rec.summary.clone(),
                        body: rec.body.clone(),
                        body_lines: hist_lines,
                        card_h: hist_h,
                        actions: actions.clone(),
                        default_action: default_action.clone(),
                        urgency: rec.urgency,
                        resident: rec.resident,
                        progress,
                        category: rec.category.clone(),
                        time_label: time_label.clone(),
                        created_at: now,
                    },
                );
                if self.notif_history.len() > 48 {
                    self.notif_history.truncate(48);
                }
            }
            self.model.notif_unread_count = self.notif_history.len();
            self.topbar_dirty = true;
            if self.overlay == ActiveOverlay::NotificationCenter {
                self.overlay_dirty = true;
            }
        }

        self.refresh_muted_notif_apps();
        let app_muted = rage_theme::is_notif_app_muted(
            &self.muted_notif_apps,
            &rec.desktop_entry,
            &rec.app_name,
        );
        if (app_muted || self.model.dnd_enabled) && rec.urgency < 2 {
            return;
        }
        if !self.model.notif_banners {
            return;
        }
        let on_lock = self.overlay == ActiveOverlay::LockScreen;
        let lock_mode = if self.model.notif_lockscreen {
            self.model.notif_lockscreen_mode
        } else {
            0
        };
        if on_lock && lock_mode == 0 {
            return;
        }
        let redact_lock = on_lock && lock_mode == 1;
        let (toast_summary, toast_body, toast_actions, toast_def, toast_prog, toast_thumb) =
            if redact_lock {
                (
                    "Notification".to_string(),
                    "Unlock to view notification".to_string(),
                    Vec::new(),
                    None,
                    None,
                    None,
                )
            } else {
                (
                    rec.summary,
                    rec.body,
                    actions,
                    default_action,
                    progress,
                    thumbnail,
                )
            };

        let (toast_lines, toast_h) = compute_notification_body_and_height(
            &mut self.fonts,
            TOAST_WIDTH,
            &toast_body,
            toast_actions.len(),
            toast_prog.is_some(),
            toast_thumb.is_some(),
            2,
            expire_ms > 0,
        );

        let sound_allowed = self.should_play_notification_sound(
            &rec.desktop_entry,
            &rec.app_name,
            rec.urgency,
            rec.suppress_sound,
            true,
        );
        let sound_file = rec.sound_file;

        let is_new_toast = if let Some(existing) = self.toasts.iter_mut().find(|t| t.id == rec.id && rec.id != 0) {
            existing.app_name = rec.app_name;
            existing.app_icon = rec.app_icon;
            existing.desktop_entry = rec.desktop_entry;
            existing.image_path = rec.image_path;
            existing.thumbnail = toast_thumb;
            existing.summary = toast_summary;
            existing.body = toast_body;
            existing.body_lines = toast_lines;
            existing.card_h = toast_h;
            existing.actions = toast_actions;
            existing.default_action = toast_def;
            existing.urgency = rec.urgency;
            existing.expire_ms = expire_ms;
            existing.transient = rec.transient;
            existing.resident = rec.resident;
            existing.progress = toast_prog;
            existing.category = rec.category;
            existing.time_label = time_label;
            existing.exiting = false;
            existing.elapsed_ms = 0.0;
            existing.last_timer_bucket = 0;
            existing.last_tick = now;
            existing.created_at = now;
            false
        } else {
            let mut next_y = self.layout.topbar.size.h as f32 + 10.0;
            for t in &self.toasts {
                if !t.exiting {
                    next_y += t.card_h + 8.0;
                }
            }
            self.toasts.push(ActiveToast {
                id: rec.id,
                app_name: rec.app_name,
                app_icon: rec.app_icon,
                desktop_entry: rec.desktop_entry,
                image_path: rec.image_path,
                thumbnail: toast_thumb,
                summary: toast_summary,
                body: toast_body,
                body_lines: toast_lines,
                card_h: toast_h,
                actions: toast_actions,
                default_action: toast_def,
                urgency: rec.urgency,
                expire_ms,
                transient: rec.transient,
                resident: rec.resident,
                progress: toast_prog,
                category: rec.category,
                time_label,
                hovered: false,
                elapsed_ms: 0.0,
                anim_x: TOAST_WIDTH + 24.0,
                anim_y: next_y,
                exiting: false,
                last_timer_bucket: 0,
                last_tick: now,
                created_at: now,
            });
            let active_cnt = self.toasts.iter().filter(|t| !t.exiting).count();
            if active_cnt > 3 {
                if let Some(oldest) = self.toasts.iter_mut().find(|t| !t.exiting) {
                    oldest.exiting = true;
                }
            }
            if self.toasts.len() > 6 {
                let extra = self.toasts.len() - 6;
                self.toasts.drain(0..extra);
            }
            true
        };
        if !cfg!(test) && is_new_toast && sound_allowed {
            if !sound_file.is_empty() && std::path::Path::new(&sound_file).is_file() {
                rage_sys::dbus_clients::play_notification_sound_file(&sound_file);
            } else {
                rage_sys::dbus_clients::play_notification_chime();
            }
        }
        self.toasts_dirty = true;
        self.ui_dirty = true;
    }

    /// Removes a notification from history and smoothly dismisses any visible floating banner.
    pub fn dismiss_notification(&mut self, id: u32) {
        self.start_toast_exit(id);
        let prev_h = self.notif_history.len();
        self.notif_history.retain(|n| n.id != id);
        self.model.notif_unread_count = self.notif_history.len();
        if self.notif_history.len() != prev_h {
            self.topbar_dirty = true;
            if self.overlay == ActiveOverlay::NotificationCenter {
                self.overlay_dirty = true;
            }
        }
    }

    /// Clears all notifications from banners and Notification Center, queuing D-Bus closes.
    pub fn clear_notifications(&mut self) {
        for item in self.notif_history.drain(..) {
            if item.id != 0 {
                self.pending_notif_actions.push(NotifShellCommand::Dismiss {
                    id: item.id,
                    reason: 2,
                });
            }
        }
        self.toasts.clear();
        self.nc_scroll_y = 0.0;
        self.nc_expanded_groups.clear();
        self.model.notif_unread_count = 0;
        self.topbar_dirty = true;
        self.toasts_dirty = true;
        self.overlay_dirty = true;
    }

    /// Drains queued user notification dismissals/action invocations for D-Bus dispatch.
    pub fn take_notif_actions(&mut self) -> Vec<NotifShellCommand> {
        std::mem::take(&mut self.pending_notif_actions)
    }

    pub fn open_polkit_prompt(
        &mut self,
        cookie: String,
        user: String,
        action_id: String,
        message: String,
    ) {
        if self.overlay == ActiveOverlay::LockScreen {
            return;
        }
        self.open_menu = None;
        self.polkit_prompt = Some(PolkitPromptState {
            cookie,
            user,
            action_id,
            message,
            password: String::new(),
            error: None,
            submitting: false,
            shake_start: None,
        });
        self.overlay = ActiveOverlay::PolkitAuth;
        self.ui_dirty = true;
    }

    pub fn dismiss_polkit_prompt(&mut self, cookie: &str) -> bool {
        if self
            .polkit_prompt
            .as_ref()
            .is_some_and(|p| p.cookie == cookie)
        {
            self.polkit_prompt = None;
            if self.overlay == ActiveOverlay::PolkitAuth {
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
                return true;
            }
        }
        false
    }

    pub fn complete_polkit_auth(&mut self, cookie: &str, ok: bool) -> bool {
        let Some(p) = &mut self.polkit_prompt else {
            return false;
        };
        if p.cookie != cookie {
            return false;
        }
        if ok {
            self.polkit_prompt = None;
            if self.overlay == ActiveOverlay::PolkitAuth {
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
                return true;
            }
        } else {
            p.submitting = false;
            p.password.clear();
            p.error = Some("Incorrect password. Try again.".into());
            p.shake_start = Some(Instant::now());
            self.overlay_dirty = true;
        }
        false
    }

    pub fn take_polkit_submit(&mut self) -> Option<(String, String)> {
        self.pending_polkit_submit.take()
    }

    pub fn take_polkit_cancel(&mut self) -> Option<String> {
        self.pending_polkit_cancel.take()
    }

    fn cancel_active_polkit(&mut self) {
        if let Some(p) = self.polkit_prompt.take() {
            self.pending_polkit_cancel = Some(p.cookie);
        }
        if self.overlay == ActiveOverlay::PolkitAuth {
            self.overlay = ActiveOverlay::None;
        }
        self.ui_dirty = true;
    }

    fn submit_active_polkit(&mut self) {
        if let Some(p) = &mut self.polkit_prompt {
            if p.submitting || p.password.is_empty() {
                return;
            }
            p.submitting = true;
            p.error = None;
            self.pending_polkit_submit = Some((p.cookie.clone(), p.password.clone()));
            self.overlay_dirty = true;
        }
    }

    /// Resolves the context-aware detailed RageOS cursor shape for the current shell & client state.
    pub fn effective_cursor_shape(
        &self,
        theme: &RageTheme,
        client_status: &CursorImageStatus,
        panels_hidden: bool,
    ) -> Option<CursorShape> {
        let px = self.ui.pointer_x;
        let py = self.ui.pointer_y;

        if self.overlay == ActiveOverlay::ScreenshotSelect {
            let wf = self.output_size.w.max(1) as f32;
            let hf = self.output_size.h.max(1) as f32;
            let tb = ScreenshotToolbarRegions::compute(wf, hf);
            let active_drag = self
                .screenshot_select
                .as_ref()
                .is_some_and(|s| s.drag_start.is_some() || s.active_handle.is_some());
            let dragging_over_bar = active_drag && py >= tb.bar.y - 12.0;
            if !dragging_over_bar && tb.bar.contains(px, py) {
                return Some(CursorShape::Pointer);
            }
            if let Some(sel) = &self.screenshot_select {
                if sel.mode == ScreenshotSelectMode::Region {
                    if let Some((h, _, _)) = sel.active_handle {
                        return Some(region_handle_cursor(h));
                    }
                    if let Some(r) = sel.locked_rect {
                        if !active_drag && region_capture_pill_rect(r, wf, hf).contains(px, py) {
                            return Some(CursorShape::Pointer);
                        }
                        if !active_drag {
                            if let Some(h) = hit_test_region_handle(r, px, py) {
                                return Some(region_handle_cursor(h));
                            }
                        }
                    }
                    return Some(CursorShape::Crosshair);
                }
                return Some(CursorShape::Pointer);
            }
            return Some(CursorShape::Crosshair);
        }

        if self.overlay == ActiveOverlay::None && self.screenshot_preview.is_some() {
            let card = self.screenshot_preview_rect();
            if card.contains(px, py) {
                return Some(CursorShape::Pointer);
            }
        }

        if self.overlay == ActiveOverlay::LockScreen {
            return Some(CursorShape::Default);
        }

        if self.overlay == ActiveOverlay::PolkitAuth {
            let r = self.layout.polkit_dialog;
            let reg = PolkitDialogRegions::compute(r.size.w as f32, r.size.h as f32);
            let lx = px - r.loc.x as f32;
            let ly = py - r.loc.y as f32;
            if reg.cancel_btn.contains(lx, ly) || reg.auth_btn.contains(lx, ly) {
                return Some(CursorShape::Pointer);
            }
            return Some(CursorShape::Default);
        }

        if let Some(menu) = &self.open_menu {
            if menu.item_at(px, py).is_some() {
                return Some(CursorShape::Pointer);
            }
            return Some(CursorShape::Default);
        }

        if self.overlay == ActiveOverlay::Launcher {
            return Some(CursorShape::Default);
        }

        if !panels_hidden && self.overlay == ActiveOverlay::None {
            if py <= self.layout.topbar.size.h as f32 {
                if let Some(tb) = &self.topbar_regions {
                    if tb.user_btn.contains(px, py)
                        || tb.app_btn.contains(px, py)
                        || tb.overflow_btn.contains(px, py)
                        || tb.kbd_btn.contains(px, py)
                        || tb.tray_cluster.contains(px, py)
                        || tb.batt_icon.contains(px, py)
                        || tb.wifi_icon.contains(px, py)
                        || tb.dnd_icon.contains(px, py)
                        || tb.search_icon.contains(px, py)
                        || tb.cc_icon.contains(px, py)
                        || tb.clock_btn.contains(px, py)
                        || tb.menus.iter().any(|(_, r)| r.contains(px, py))
                    {
                        return Some(CursorShape::Pointer);
                    }
                }
                return Some(CursorShape::Default);
            }
            if self.dock_slot_at(theme, px, py).is_some() {
                return Some(CursorShape::Pointer);
            }
        }

        match client_status {
            CursorImageStatus::Hidden => None,
            CursorImageStatus::Named(icon) => Some(CursorShape::from_cursor_icon(*icon)),
            CursorImageStatus::Surface(_) => Some(CursorShape::Default),
        }
    }

    pub fn cursor_element(
        &mut self,
        renderer: &mut GlesRenderer,
        loc: Point<f64, Logical>,
        theme: &RageTheme,
        client_status: &CursorImageStatus,
        panels_hidden: bool,
        output_scale: f64,
    ) -> Option<ShellRenderElement> {
        let shape = self.effective_cursor_shape(theme, client_status, panels_hidden)?;
        self.cursor_theme
            .render_element(renderer, shape, loc, output_scale)
            .map(ShellRenderElement::Ui)
    }

    fn compute_bounce_lifts(&self) -> Vec<f32> {
        let now = Instant::now();
        self.dock_slots
            .iter()
            .map(|slot| {
                let key = dock_slot_key(slot);
                let Some(bounce) = key.and_then(|k| self.dock_bounces.get(&k)) else {
                    return 0.0;
                };
                let t = now.duration_since(bounce.started).as_secs_f32();
                let end_t = if bounce.launching {
                    1.92
                } else {
                    bounce.stop_at.unwrap_or(0.64)
                };
                if t >= end_t {
                    return 0.0;
                }
                let hop_idx = (t / 0.64).floor() as i32;
                let u = (t % 0.64) / 0.64;
                let amp = match hop_idx {
                    0 => 22.0,
                    1 => 19.0,
                    _ => 16.0,
                };
                amp * (std::f32::consts::PI * u).sin().powf(0.85)
            })
            .collect()
    }

    pub fn is_app_pinned(&self, app_id: &str) -> bool {
        self.pinned_apps
            .iter()
            .any(|p| dock_app_matches(app_id, p))
    }

    pub fn toggle_pin_app(&mut self, app_id: &str, theme: &RageTheme) {
        if let Some(pos) = self
            .pinned_apps
            .iter()
            .position(|p| dock_app_matches(app_id, p))
        {
            self.pinned_apps.remove(pos);
        } else {
            self.pinned_apps.push(app_id.to_string());
        }
        save_pinned_apps(&self.pinned_apps);
        let running = self.last_running_app_ids.clone();
        self.rebuild_dock_slots(theme, &running);
    }

    /// Updates Dock running indicators & launch bounces only when the active app list actually changed.
    pub fn sync_dock_running_apps(&mut self, theme: &RageTheme, running_app_ids: &[String]) -> bool {
        let now = Instant::now();
        let mut bounce_updated = false;
        for (key, b) in self.dock_bounces.iter_mut() {
            if b.launching && running_app_ids.iter().any(|r| dock_app_matches(r, key)) {
                b.launching = false;
                let elapsed = now.duration_since(b.started).as_secs_f32();
                b.stop_at = Some(((elapsed / 0.64).floor() + 1.0) * 0.64);
                bounce_updated = true;
            }
        }
        if self.last_running_app_ids == running_app_ids && !self.dock_slots.is_empty() {
            if bounce_updated {
                self.dock_dirty = true;
            }
            return false;
        }
        self.rebuild_dock_slots(theme, running_app_ids);
        true
    }

    pub fn rebuild_dock_slots(&mut self, theme: &RageTheme, running_app_ids: &[String]) {
        self.last_running_app_ids = running_app_ids.to_vec();
        let now = Instant::now();
        for (key, b) in self.dock_bounces.iter_mut() {
            if b.launching && running_app_ids.iter().any(|r| dock_app_matches(r, key)) {
                b.launching = false;
                let elapsed = now.duration_since(b.started).as_secs_f32();
                b.stop_at = Some(((elapsed / 0.64).floor() + 1.0) * 0.64);
            }
        }

        let icon_sz = theme.shell.dock_icon_size as f32;
        let gap = (icon_sz * 16.0 / 54.0).round().max(8.0);
        let divider_w = (gap * 1.5).round().max(16.0);

        let pinned_ids = self.pinned_apps.clone();
        let mut unpinned: Vec<String> = Vec::new();
        for rid in running_app_ids {
            let is_pinned = pinned_ids.iter().any(|pid| dock_app_matches(rid, pid));
            if !is_pinned && !unpinned.iter().any(|u| dock_app_matches(u, rid)) {
                unpinned.push(rid.clone());
            }
        }

        let divider_count = if unpinned.is_empty() { 1 } else { 2 };
        let icon_count = 1 + pinned_ids.len() + unpinned.len() + 1;
        self.layout =
            ShellLayout::compute_with_dividers(theme, self.output_size, icon_count, divider_count);

        let total_slots = icon_count + divider_count;
        let gaps_count = icon_count.saturating_sub(1 + divider_count) as f32;
        let content_w =
            icon_count as f32 * icon_sz + gaps_count * gap + divider_count as f32 * divider_w;
        let mut x =
            self.layout.dock.loc.x as f32 + (self.layout.dock.size.w as f32 - content_w) * 0.5;
        let y = self.layout.dock.loc.y as f32
            + 16.0_f32.min((self.layout.dock.size.h as f32 - icon_sz) * 0.5);

        let mut slots = Vec::with_capacity(total_slots);
        slots.push(DockSlot {
            rect: Rect::new(x, y, icon_sz, icon_sz),
            icon: IconKind::Launcher,
            desktop_icon: None,
            tooltip: "Launcher".into(),
            running: self.overlay == ActiveOverlay::Launcher,
            is_divider: false,
            action: DockAction::ToggleLauncher,
        });
        x += icon_sz;
        if !pinned_ids.is_empty() || !unpinned.is_empty() {
            x += gap;
        }

        for (i, id) in pinned_ids.iter().enumerate() {
            let running = running_app_ids.iter().any(|r| dock_app_matches(r, id));
            let matched_app = self.apps.iter().find(|a| {
                dock_app_matches(&a.id, id)
                    || a.clean_exec()
                        .split_whitespace()
                        .next()
                        .is_some_and(|bin| dock_app_matches(bin, id))
            });
            let (tooltip, icon, desktop_icon) = if let Some((name, curated_icon)) = curated_dock_meta(id) {
                (name.to_string(), curated_icon, None)
            } else {
                let label = matched_app
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| {
                        id.trim_end_matches(".desktop")
                            .rsplit('.')
                            .next()
                            .unwrap_or(id)
                            .to_string()
                    });
                (
                    label,
                    IconKind::from_app_id(id),
                    matched_app.and_then(|a| a.icon.clone()),
                )
            };
            let exec = matched_app
                .map(|a| a.clean_exec())
                .unwrap_or_else(|| id.clone());
            slots.push(DockSlot {
                rect: Rect::new(x, y, icon_sz, icon_sz),
                icon,
                desktop_icon,
                tooltip,
                running,
                is_divider: false,
                action: DockAction::LaunchOrFocus {
                    app_id: id.clone(),
                    exec,
                },
            });
            x += icon_sz;
            if i + 1 < pinned_ids.len() {
                x += gap;
            }
        }

        if !unpinned.is_empty() {
            if !pinned_ids.is_empty() {
                slots.push(DockSlot {
                    rect: Rect::new(x, y, divider_w, icon_sz),
                    icon: IconKind::Trash,
                    desktop_icon: None,
                    tooltip: String::new(),
                    running: false,
                    is_divider: true,
                    action: DockAction::Divider,
                });
                x += divider_w;
            }
            for (j, rid) in unpinned.iter().enumerate() {
                let matched_app = self.apps.iter().find(|a| {
                    dock_app_matches(&a.id, rid)
                        || a.clean_exec()
                            .split_whitespace()
                            .next()
                            .is_some_and(|bin| dock_app_matches(bin, rid))
                });
                let label = matched_app
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| {
                        rid.trim_end_matches(".desktop")
                            .rsplit('.')
                            .next()
                            .unwrap_or(rid)
                            .to_string()
                    });
                let desktop_icon = matched_app.and_then(|a| a.icon.clone());
                let exec = matched_app
                    .map(|a| a.clean_exec())
                    .unwrap_or_else(|| rid.clone());
                let icon = IconKind::from_app_id(rid);
                slots.push(DockSlot {
                    rect: Rect::new(x, y, icon_sz, icon_sz),
                    icon,
                    desktop_icon,
                    tooltip: label,
                    running: true,
                    is_divider: false,
                    action: DockAction::LaunchOrFocus {
                        app_id: rid.clone(),
                        exec,
                    },
                });
                x += icon_sz;
                if j + 1 < unpinned.len() {
                    x += gap;
                }
            }
        }

        slots.push(DockSlot {
            rect: Rect::new(x, y, divider_w, icon_sz),
            icon: IconKind::Trash,
            desktop_icon: None,
            tooltip: String::new(),
            running: false,
            is_divider: true,
            action: DockAction::Divider,
        });
        x += divider_w;

        slots.push(DockSlot {
            rect: Rect::new(x, y, icon_sz, icon_sz),
            icon: IconKind::Trash,
            desktop_icon: None,
            tooltip: "Trash".into(),
            running: false,
            is_divider: false,
            action: DockAction::OpenTrash,
        });

        self.dock_slots = slots;
        self.dock_dirty = true;
    }

    fn build_launchpad_items(&self) -> Vec<LaunchpadItem> {
        let filtered = search_applications(&self.apps, &self.model.launcher_query);
        if !self.model.launcher_query.trim().is_empty() {
            return filtered
                .into_iter()
                .cloned()
                .map(LaunchpadItem::App)
                .collect();
        }
        let mut main_apps = Vec::new();
        let mut utility_apps = Vec::new();
        for app in filtered {
            let lower_name = app.name.to_ascii_lowercase();
            let is_utility = app.categories.iter().any(|c| {
                c.eq_ignore_ascii_case("System") || c.eq_ignore_ascii_case("Utility")
            }) || lower_name.contains("screenshot")
                || lower_name.contains("calculator")
                || lower_name.contains("monitor");
            if is_utility {
                utility_apps.push(app.clone());
            } else {
                main_apps.push(LaunchpadItem::App(app.clone()));
            }
        }
        if utility_apps.len() >= 2 {
            main_apps.push(LaunchpadItem::Folder {
                title: "System Tools".into(),
                entries: utility_apps,
            });
        } else {
            main_apps.extend(utility_apps.into_iter().map(LaunchpadItem::App));
        }
        main_apps
    }

    fn ensure_wallpaper_loaded(&mut self, theme: &RageTheme) {
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let fill_idx = theme.prefs.wallpaper_fill.min(3);
        let scale_pct = theme.prefs.display_scale_pct.clamp(100, 200);
        let floating = matches!(theme.shell.dock_style, DockStyle::Floating);
        let reduce_transparency = theme.prefs.reduce_transparency;
        let key = (
            theme.wallpaper_path.clone(),
            self.output_size,
            is_dark,
            fill_idx,
            scale_pct,
            reduce_transparency,
            floating,
        );
        if self.wallpaper_loaded_key == key {
            return;
        }
        self.wallpaper_loaded_key = key;
        self.wallpaper_buf = None;
        self.topbar_scrim_buf = None;
        self.mark_backdrop_dirty();
        self.topbar_dirty = true;
        self.dock_dirty = true;
        self.ui_dirty = true;

        let scale = scale_pct as f64 / 100.0;
        let phys_w = ((self.output_size.w.max(1) as f64) * scale).round().max(1.0) as i32;
        let phys_h = ((self.output_size.h.max(1) as f64) * scale).round().max(1.0) as i32;
        let letterbox_bg = if is_dark {
            Color::from_rgb_hex(0x0D0E12)
        } else {
            Color::from_rgb_hex(0x14151A)
        };
        let fill = WallpaperFill::from_index(fill_idx);

        if let Some(path) = resolve_asset_path("wallpapers", &theme.wallpaper_path) {
            if let Some(img) = load_wallpaper_file(&path, phys_w, phys_h, fill, letterbox_bg) {
                let strip_h_phys =
                    ((theme.shell.topbar_height as f64) * scale).round().max(1.0) as i32;
                let dock_h_phys =
                    ((theme.shell.dock_height as f64) * scale).round().max(1.0) as i32;
                if reduce_transparency {
                    self.model.top_light_fg = is_dark;
                    self.model.top_gradient = false;
                } else {
                    let (light_fg, gradient) = analyze_wallpaper_top_strip(&img, strip_h_phys);
                    self.model.top_light_fg = light_fg;
                    self.model.top_gradient = gradient;
                    if gradient {
                        self.topbar_scrim_buf =
                            Some(render_topbar_scrim(self.output_size.w, light_fg));
                    }
                }
                self.model.dock_light_fg = analyze_wallpaper_dock_strip(
                    &img,
                    dock_h_phys,
                    is_dark,
                    floating,
                    reduce_transparency,
                );
                self.wallpaper_buf = Some(MemoryRenderBuffer::from_slice(
                    &img.data,
                    Fourcc::Argb8888,
                    (img.width, img.height),
                    1,
                    Transform::Normal,
                    None,
                ));
                return;
            }
        }
        self.model.top_light_fg = is_dark;
        self.model.top_gradient = false;
        self.model.dock_light_fg = is_dark;
    }

    pub fn sync_theme_and_size(&mut self, theme: &RageTheme, output_size: Size<i32, Logical>) {
        self.output_size = output_size;
        self.dock_auto_hide = theme.shell.dock_auto_hide;
        self.dock_magnify = theme.shell.dock_magnify;
        if !self.dock_magnify {
            self.dock_mag_target = 0.0;
        }
        if !self.dock_auto_hide {
            self.dock_leave_at = None;
        }
        apply_theme_prefs_to_model(&mut self.model, theme);
        let running = self.last_running_app_ids.clone();
        self.rebuild_dock_slots(theme, &running);
        self.ensure_wallpaper_loaded(theme);

        let palette = theme.palette();
        let glass = palette.shell_glass_bg.to_array();
        let border = palette.shell_border.to_array();
        let elevated = palette.elevated_bg.to_array();
        let bw = theme.geometry.border_width;
        let is_dark = if matches!(theme.mode, ThemeMode::Dark) { 1.0_f32 } else { 0.0_f32 };

        if let Some(wp) = &mut self.wallpaper_elem {
            wp.resize(self.layout.fullscreen, None);
            wp.update_uniforms(vec![
                Uniform::new("u_dark", is_dark),
                Uniform::new("u_preset", 0.0_f32),
            ]);
        }

        if let Some(sh) = &mut self.dock_shadow_elem {
            sh.resize(expand_rect(self.layout.dock, 16, 4), None);
            sh.update_uniforms(vec![
                Uniform::new("u_radius", self.layout.dock_radius),
                Uniform::new("u_spread", 16.0_f32),
                Uniform::new("u_opacity", 0.24_f32),
                Uniform::new("u_contact", 0.0_f32),
            ]);
        }

        if let Some(sh) = &mut self.cc_shadow_elem {
            sh.resize(expand_rect(self.layout.control_center, 20, 4), None);
            sh.update_uniforms(vec![
                Uniform::new("u_radius", 16.0_f32),
                Uniform::new("u_spread", 20.0_f32),
                Uniform::new("u_opacity", 0.34_f32),
                Uniform::new("u_contact", 0.75_f32),
            ]);
        }
        if let Some(sh) = &mut self.nc_shadow_elem {
            sh.resize(expand_rect(self.layout.notification_center, 20, 4), None);
            sh.update_uniforms(vec![
                Uniform::new("u_radius", 16.0_f32),
                Uniform::new("u_spread", 20.0_f32),
                Uniform::new("u_opacity", 0.34_f32),
                Uniform::new("u_contact", 0.75_f32),
            ]);
        }

        if let Some(sh) = &mut self.polkit_shadow_elem {
            sh.resize(expand_rect(self.layout.polkit_dialog, 22, 6), None);
            sh.update_uniforms(vec![
                Uniform::new("u_radius", 22.0_f32),
                Uniform::new("u_spread", 22.0_f32),
                Uniform::new("u_opacity", 0.36_f32),
                Uniform::new("u_contact", 0.75_f32),
            ]);
        }

        if let Some(elem) = &mut self.topbar_elem {
            elem.resize(self.layout.topbar, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", glass),
                Uniform::new("u_border_color", palette.header_separator.to_array()),
                Uniform::new("u_radius", 0.0_f32),
                Uniform::new("u_border_width", 0.5_f32),
            ]);
        }

        if let Some(elem) = &mut self.dock_elem {
            elem.resize(self.layout.dock, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", glass),
                Uniform::new("u_border_color", border),
                Uniform::new("u_radius", self.layout.dock_radius),
                Uniform::new("u_border_width", bw),
            ]);
        }

        if let Some(elem) = &mut self.control_center_elem {
            elem.resize(self.layout.control_center, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", elevated),
                Uniform::new("u_border_color", border),
                Uniform::new("u_radius", 16.0_f32),
                Uniform::new("u_border_width", bw),
            ]);
        }
        if let Some(elem) = &mut self.nc_elem {
            elem.resize(self.layout.notification_center, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", elevated),
                Uniform::new("u_border_color", border),
                Uniform::new("u_radius", 16.0_f32),
                Uniform::new("u_border_width", bw),
            ]);
        }

        if let Some(elem) = &mut self.polkit_elem {
            elem.resize(self.layout.polkit_dialog, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", elevated),
                Uniform::new("u_border_color", border),
                Uniform::new("u_radius", 16.0_f32),
                Uniform::new("u_border_width", bw),
            ]);
        }

        if let Some(elem) = &mut self.launcher_elem {
            let backdrop = palette.window_bg.with_alpha(0.72).to_array();
            elem.resize(self.layout.launcher, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", backdrop),
                Uniform::new("u_border_color", [0.0, 0.0, 0.0, 0.0]),
                Uniform::new("u_radius", 0.0_f32),
                Uniform::new("u_border_width", 0.0_f32),
            ]);
        }

        if let Some(elem) = &mut self.lock_elem {
            let lock_bg = palette.window_bg.with_alpha(0.84).to_array();
            elem.resize(self.layout.fullscreen, None);
            elem.update_uniforms(vec![
                Uniform::new("u_bg_color", lock_bg),
                Uniform::new("u_border_color", [0.0, 0.0, 0.0, 0.0]),
                Uniform::new("u_radius", 0.0_f32),
                Uniform::new("u_border_width", 0.0_f32),
            ]);
        }
        if let Some(elem) = &mut self.night_color_elem {
            elem.resize(self.layout.fullscreen, None);
            elem.update_uniforms(vec![Uniform::new(
                "u_strength",
                if self.model.night_color { 1.0_f32 } else { 0.0_f32 },
            )]);
        }
        self.ui_dirty = true;
        self.toasts_dirty = true;
        self.osd_dirty = true;
        self.backdrop_dirty = true;
        self.blur_commit.increment();
    }

    /// Runs the offscreen Kawase Blur pipeline ONLY when visible frosted backdrops changed:
    /// structural changes update at ~60Hz, overlapping surface-content commits throttle to ~12Hz,
    /// and non-overlapping window commits are skipped cleanly until an overlay or panel covers them.
    pub fn prepare_backdrop(
        &mut self,
        renderer: &mut GlesRenderer,
        output_phys: Size<i32, Physical>,
        output_scale: f64,
        space_elems: &[SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>],
    ) {
        let need_medium_deep = self.needs_medium_deep_tiers();
        let overlay_entered = !self.backdrop_overlay_active && self.backdrop_has_extra_frosted();
        let dock_revealed = self.backdrop_dock_was_hidden && !self.dock_is_hidden();
        let promoted = self.backdrop_stale && (overlay_entered || dock_revealed);
        if promoted {
            self.backdrop_dirty = true;
        }
        let missing_tiers = need_medium_deep && !self.backdrop_tiers_valid;
        let elapsed = self.last_backdrop_update.elapsed();
        let structural_due = self.backdrop_dirty
            && (self.blur_tex.is_none()
                || promoted
                || missing_tiers
                || elapsed >= Duration::from_millis(16));
        let content_due = self.backdrop_content_dirty
            && (self.blur_tex.is_none() || elapsed >= Duration::from_millis(80));
        if self.blur_tex.is_some() && !missing_tiers && !structural_due && !content_due {
            self.backdrop_overlay_active = self.backdrop_has_extra_frosted();
            self.backdrop_dock_was_hidden = self.dock_is_hidden();
            return;
        }
        let wp = self.wallpaper_element(renderer);
        if let (Some(shaders), Some(wp_el)) = (&self.shaders, &wp) {
            self.blur_tex = self.blur_pipeline.update_backdrop(
                renderer,
                shaders,
                output_phys,
                output_scale,
                wp_el,
                space_elems,
                need_medium_deep,
            );
            self.backdrop_tiers_valid = need_medium_deep;
            self.blur_commit.increment();
            self.backdrop_dirty = false;
            self.backdrop_content_dirty = false;
            self.backdrop_stale = false;
            self.backdrop_overlay_active = self.backdrop_has_extra_frosted();
            self.backdrop_dock_was_hidden = self.dock_is_hidden();
            self.last_backdrop_update = Instant::now();
        }
    }

    pub fn wallpaper_element(&self, renderer: &mut GlesRenderer) -> Option<ShellRenderElement> {
        if let Some(buf) = &self.wallpaper_buf {
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                Point::from((0.0, 0.0)),
                buf,
                None,
                None,
                Some(self.output_size),
                Kind::Unspecified,
            ) {
                return Some(ShellRenderElement::Ui(elem));
            }
        }
        self.wallpaper_elem.clone().map(ShellRenderElement::Glass)
    }

    /// Returns a fullscreen warm amber Night Color veil element when enabled in preferences.
    pub fn night_color_element(&self) -> Option<ShellRenderElement> {
        if !self.model.night_color {
            return None;
        }
        self.night_color_elem.clone().map(ShellRenderElement::Glass)
    }

    /// Generates 3-lobe Gaussian-style GPU drop-shadow elements behind each mapped Wayland window,
    /// preserving stable element IDs and commit counters for unchanged windows so partial damage works.
    pub fn window_shadow_elements(
        &mut self,
        space: &smithay::desktop::Space<smithay::desktop::Window>,
        theme: &RageTheme,
    ) -> Vec<PixelShaderElement> {
        let Some(shaders) = &self.shaders else {
            return Vec::new();
        };
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let radius = theme.geometry.window_radius;
        let count = space.elements().count();
        let mut out = Vec::with_capacity(count);
        let mut active_keys = Vec::with_capacity(count);
        for (idx, win) in space.elements().rev().enumerate() {
            let Some(win_rect) = space.element_geometry(win) else {
                continue;
            };
            let Some(wkey) = shadow_window_key(win) else {
                continue;
            };
            active_keys.push(wkey);
            let is_active = idx == 0;
            let (spread, pad, opacity, contact, offset_y) = if is_active {
                (26.0_f32, 26_i32, if is_dark { 0.42 } else { 0.24 }, 0.85_f32, 6)
            } else {
                (18.0_f32, 18_i32, if is_dark { 0.24 } else { 0.14 }, 0.40_f32, 3)
            };
            let area = expand_rect(win_rect, pad, offset_y);
            let style = ShadowStyleKey::new(radius, spread, opacity, contact);
            let uniforms = || {
                vec![
                    Uniform::new("u_radius", radius),
                    Uniform::new("u_spread", spread),
                    Uniform::new("u_opacity", opacity),
                    Uniform::new("u_contact", contact),
                ]
            };
            let elem = match self.window_shadows.get_mut(&wkey) {
                Some(cached) => {
                    cached.elem.resize(area, None);
                    if cached.style != style {
                        cached.elem.update_uniforms(uniforms());
                        cached.style = style;
                    }
                    cached.elem.clone()
                }
                None => {
                    let elem = PixelShaderElement::new(
                        shaders.drop_shadow.clone(),
                        area,
                        None,
                        1.0,
                        uniforms(),
                        Kind::Unspecified,
                    );
                    self.window_shadows.insert(
                        wkey,
                        CachedShadowElem {
                            elem: elem.clone(),
                            style,
                        },
                    );
                    elem
                }
            };
            out.push(elem);
        }
        self.window_shadows.retain(|k, _| active_keys.contains(k));
        out
    }

    /// Builds an isolated drop shadow element and padded logical crop box for a single captured window.
    pub fn single_window_shadow_element(
        &self,
        win_geo: Rectangle<i32, Logical>,
        theme: &RageTheme,
    ) -> Option<(PixelShaderElement, Rect)> {
        let shaders = self.shaders.as_ref()?;
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let radius = theme.geometry.window_radius;
        let pad = 16_i32;
        let offset_y = 6_i32;
        let area = expand_rect(win_geo, pad, offset_y);
        let elem = PixelShaderElement::new(
            shaders.drop_shadow.clone(),
            area,
            None,
            1.0,
            vec![
                Uniform::new("u_radius", radius),
                Uniform::new("u_spread", 18.0_f32),
                Uniform::new("u_opacity", if is_dark { 0.42_f32 } else { 0.24_f32 }),
                Uniform::new("u_contact", 0.80_f32),
            ],
            Kind::Unspecified,
        );
        let crop_x = (win_geo.loc.x - pad).max(0) as f32;
        let crop_y = (win_geo.loc.y - (pad - 3)).max(0) as f32;
        let crop_r = (win_geo.loc.x + win_geo.size.w + pad) as f32;
        let crop_b = (win_geo.loc.y + win_geo.size.h + pad + offset_y) as f32;
        Some((
            elem,
            Rect::new(crop_x, crop_y, (crop_r - crop_x).max(1.0), (crop_b - crop_y).max(1.0)),
        ))
    }

    fn start_lock_verification(&mut self) {
        if self.lock_auth_rx.is_some() {
            return;
        }
        let username = self.auth_model.username.clone();
        let password = self.auth_model.password.clone();
        let (tx, rx) = mpsc::channel();
        self.lock_auth_rx = Some(rx);
        self.auth_model.error_message = None;
        self.auth_model.hint_text = Some("Verifying...".into());
        self.overlay_dirty = true;
        std::thread::spawn(move || {
            let ok = verify_user_password(&username, &password);
            let _ = tx.send(ok);
        });
    }

    fn launcher_hover_target(&self, px: f32, py: f32) -> Option<usize> {
        let w = self.layout.launcher.size.w as f32;
        let h = self.layout.launcher.size.h as f32;
        let m = LaunchpadMetrics::compute(w, h);
        if self.launchpad_folder_open.is_some() {
            let len = self.launchpad_folder_len.max(1);
            let fcols = m.cols.min(4).max(2);
            let frows = len.div_ceil(fcols).max(1);
            let fw = (fcols as f32 * 112.0 + 48.0).min(w - 48.0);
            let fh = (frows as f32 * 104.0 + 92.0).min(h - 120.0);
            let fx = (w - fw) * 0.5;
            let fy = (h - fh) * 0.5;
            if px < fx || px > fx + fw || py < fy || py > fy + fh {
                return None;
            }
            let lx = px - (fx + 24.0);
            let ly = py - (fy + 64.0);
            if lx < 0.0 || ly < 0.0 {
                return None;
            }
            let c = (lx / 112.0).floor() as usize;
            let r = (ly / 104.0).floor() as usize;
            if c >= fcols || r >= frows {
                return None;
            }
            if (lx - c as f32 * 112.0) <= 108.0 && (ly - r as f32 * 104.0) <= 98.0 {
                let idx = r * fcols + c;
                if idx < len {
                    return Some(20_000 + idx);
                }
            }
            return None;
        }
        let step_x = m.cell_w + m.gap;
        let step_y = m.cell_h + m.gap;
        let lx = px - m.start_x;
        let ly = py - m.start_y;
        if lx >= 0.0 && ly >= 0.0 {
            let c = (lx / step_x).floor() as usize;
            let r = (ly / step_y).floor() as usize;
            if c < m.cols && r < m.rows {
                if (lx - c as f32 * step_x) <= m.cell_w && (ly - r as f32 * step_y) <= m.cell_h {
                    let slot = r * m.cols + c;
                    if self.launchpad_item_count == 0
                        || self.launchpad_page * m.per_page + slot < self.launchpad_item_count
                    {
                        return Some(slot);
                    }
                }
            }
        }
        if self.launchpad_item_count > m.per_page && (py - m.dots_y).abs() <= 14.0 {
            let total_pages = self.launchpad_item_count.div_ceil(m.per_page).max(1);
            let total_dots_w = total_pages as f32 * m.dot_size
                + (total_pages - 1) as f32 * (m.dot_step - m.dot_size);
            let dx0 = (w - total_dots_w) * 0.5;
            if px >= dx0 - 8.0 && px <= dx0 + total_dots_w + 8.0 {
                let p = (((px - dx0) / m.dot_step).floor().max(0.0) as usize).min(total_pages - 1);
                return Some(10_000 + p);
            }
        }
        None
    }

    fn lock_hover_target(&self, px: f32, py: f32) -> u8 {
        rage_ui::AuthHitRegions::compute(
            self.output_size.w as f32,
            self.output_size.h as f32,
            &self.auth_model,
        )
        .hover_code(px, py, &self.auth_model)
    }

    fn topbar_right_hover_code(&self, px: f32, py: f32) -> Option<u16> {
        let top_h = self.layout.topbar.size.h as f32;
        if py < 0.0 || py > top_h {
            return None;
        }
        let tb = self.topbar_regions.as_ref()?;
        if tb.clock_btn.contains(px, py) {
            Some(1)
        } else if tb.cc_icon.contains(px, py) {
            Some(2)
        } else if self.model.show_search && tb.search_icon.contains(px, py) {
            Some(3)
        } else if self.model.dnd_enabled && tb.dnd_icon.contains(px, py) {
            Some(4)
        } else if (self.model.show_wifi || self.model.ethernet_connected)
            && tb.wifi_icon.contains(px, py)
        {
            Some(5)
        } else if self.model.show_battery && tb.batt_icon.contains(px, py) {
            Some(6)
        } else if tb.kbd_btn.contains(px, py) {
            Some(7)
        } else if tb.overflow_btn.w > 0.0 && tb.overflow_btn.contains(px, py) {
            Some(8)
        } else if let Some((idx, _)) = tb.tray_items.iter().find(|(_, r)| r.contains(px, py)) {
            Some(100 + *idx as u16)
        } else {
            None
        }
    }

    pub fn handle_pointer_motion(&mut self, px: f32, py: f32, theme: &RageTheme, panels_hidden: bool) -> bool {
        if self.overlay == ActiveOverlay::PowerSplash {
            self.ui.pointer_x = px;
            self.ui.pointer_y = py;
            return true;
        }
        if self.overlay == ActiveOverlay::LockScreen {
            self.ui.pointer_x = px;
            self.ui.pointer_y = py;
            self.blur_commit.increment();
            let hov = self.lock_hover_target(px, py);
            if hov != self.last_lock_hover {
                self.last_lock_hover = hov;
                self.overlay_dirty = true;
            }
            return true;
        }

        let top_h = self.layout.topbar.size.h as f32;
        let was_in_top = self.ui.pointer_y >= 0.0 && self.ui.pointer_y <= top_h;
        let now_in_top = py >= 0.0 && py <= top_h;

        let dock_band = if self.dock_mag_ramp > 0.0
            || py >= self.layout.dock.loc.y as f32 - 40.0
            || self.ui.pointer_y >= self.layout.dock.loc.y as f32 - 40.0
        {
            let mag_layout = compute_dock_mag_layout(
                &self.layout,
                theme,
                &self.dock_slots,
                self.dock_mag_ramp,
                self.dock_mag_focus_x,
                &[],
                self.dock_hide_offset,
            );
            let top_pad = if self.dock_mag_ramp > 0.05 { 28.0 } else { 14.0 };
            Rect::new(
                self.layout.dock.loc.x as f32 - mag_layout.left_expand - 16.0,
                self.layout.dock.loc.y as f32 - top_pad,
                self.layout.dock.size.w as f32
                    + mag_layout.left_expand
                    + mag_layout.right_expand
                    + 32.0,
                self.layout.dock.size.h as f32 + top_pad + 16.0,
            )
        } else {
            Rect::new(0.0, -100.0, 0.0, 0.0)
        };
        let was_in_dock = dock_band.contains(self.ui.pointer_x, self.ui.pointer_y);
        let now_in_dock = dock_band.contains(px, py);

        self.ui.pointer_x = px;
        self.ui.pointer_y = py;

        if !panels_hidden && self.dock_magnify && now_in_dock && self.dock_hide_offset < 12.0 && self.overlay == ActiveOverlay::None {
            self.dock_mag_target = 1.0;
            self.dock_mag_target_x = px - self.layout.dock.loc.x as f32;
        } else {
            self.dock_mag_target = 0.0;
        }
        let at_bottom_edge = py >= (self.output_size.h as f32 - 3.0).max(0.0);
        let menu_open = self
            .open_menu
            .as_ref()
            .is_some_and(|m| m.tag.starts_with("dock:"));
        if !self.dock_auto_hide || now_in_dock || at_bottom_edge || menu_open {
            self.dock_leave_at = None;
        } else if self.dock_hide_offset < 12.0 && self.dock_leave_at.is_none() {
            self.dock_leave_at = Some(Instant::now());
        }

        let now_topbar_hover = if !panels_hidden && now_in_top {
            self.topbar_right_hover_code(px, py)
        } else {
            None
        };
        if !panels_hidden && (was_in_top != now_in_top || now_topbar_hover != self.last_topbar_hover) {
            self.topbar_dirty = true;
        }
        self.last_topbar_hover = now_topbar_hover;
        if !panels_hidden && self.overlay == ActiveOverlay::None && (was_in_dock || now_in_dock) {
            self.dock_dirty = true;
            self.blur_commit.increment();
        }
        if self.open_menu.is_some()
            || matches!(
                self.overlay,
                ActiveOverlay::ControlCenter
                    | ActiveOverlay::NotificationCenter
                    | ActiveOverlay::PolkitAuth
                    | ActiveOverlay::WindowSwitcher
                    | ActiveOverlay::ClipboardHistory
                    | ActiveOverlay::NotResponding
                    | ActiveOverlay::ConfirmDialog
                    | ActiveOverlay::WifiPassword
            )
        {
            self.blur_commit.increment();
        }
        if self.ui.update_switch_drag(px) {
            if self
                .ui
                .active_switch
                .as_ref()
                .is_some_and(|s| s.id.starts_with("popup:"))
            {
                self.popup_dirty = true;
            } else {
                self.overlay_dirty = true;
            }
            self.blur_commit.increment();
            return true;
        }
        if let Some(menu) = &self.open_menu {
            let ph = menu.item_index_at(px, py);
            if ph != self.last_popup_hover {
                self.last_popup_hover = ph;
                self.popup_dirty = true;
            }
        } else if self.last_popup_hover.is_some() {
            self.last_popup_hover = None;
        }
        match self.overlay {
            ActiveOverlay::None | ActiveOverlay::LockScreen | ActiveOverlay::PowerSplash => {}
            ActiveOverlay::Launcher => {
                let lh = self.launcher_hover_target(px, py);
                if lh != self.last_launcher_hover {
                    self.last_launcher_hover = lh;
                    self.overlay_dirty = true;
                }
            }
            ActiveOverlay::ScreenshotSelect => {
                let wf = self.output_size.w.max(1) as f32;
                let hf = self.output_size.h.max(1) as f32;
                let tb = ScreenshotToolbarRegions::compute(wf, hf);
                if let Some(sel) = &mut self.screenshot_select {
                    if sel.countdown_until.is_some() {
                        return true;
                    }
                    if sel.active_handle.is_some() {
                        sel.apply_handle_drag(px, py, wf, hf);
                        self.overlay_dirty = true;
                    } else if sel.mode == ScreenshotSelectMode::Region && sel.drag_start.is_some() {
                        sel.drag_current = Some((px, py));
                        self.overlay_dirty = true;
                    } else {
                        let on_pill = sel.mode == ScreenshotSelectMode::Region
                            && sel
                                .locked_rect
                                .is_some_and(|r| region_capture_pill_rect(r, wf, hf).contains(px, py));
                        let in_hud = tb.bar.contains(px, py) || on_pill;
                        let next_hov = if sel.mode == ScreenshotSelectMode::Region && !in_hud {
                            sel.locked_rect
                                .and_then(|r| hit_test_region_handle(r, px, py))
                        } else {
                            None
                        };
                        if next_hov != sel.hovered_handle || in_hud || self.last_overlay_hovered {
                            sel.hovered_handle = next_hov;
                            self.last_overlay_hovered = in_hud;
                            self.overlay_dirty = true;
                        }
                    }
                }
                return true;
            }
            ActiveOverlay::ControlCenter => {
                let r = self.layout.control_center;
                let inside = Rect::new(r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32)
                    .contains(px, py);
                if inside || self.last_overlay_hovered || self.ui.active_slider_id.is_some() {
                    self.overlay_dirty = true;
                }
                self.last_overlay_hovered = inside;
            }
            ActiveOverlay::NotificationCenter => {
                let r = self
                    .layout
                    .notification_center_rect_for(self.model.dnd_enabled, &self.notif_history, &self.nc_expanded_groups);
                let inside = Rect::new(r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32)
                    .contains(px, py);
                if inside || self.last_overlay_hovered {
                    self.overlay_dirty = true;
                }
                self.last_overlay_hovered = inside;
            }
            ActiveOverlay::PolkitAuth => {
                let r = self.layout.polkit_dialog;
                let inside = Rect::new(r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32)
                    .contains(px, py);
                if inside || self.last_overlay_hovered {
                    self.overlay_dirty = true;
                }
                self.last_overlay_hovered = inside;
            }
            ActiveOverlay::WindowSwitcher => {
                let sl = SwitcherLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                    self.switcher_entries.len(),
                    self.switcher_selected,
                );
                let hov = sl
                    .card_rects
                    .iter()
                    .position(|r| r.contains(px, py))
                    .map(|i| sl.start_idx + i);
                if hov != self.last_switcher_hover {
                    self.last_switcher_hover = hov;
                    self.overlay_dirty = true;
                }
            }
            ActiveOverlay::Overview => {
                let ol = OverviewLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                    4,
                    self.overview_cards.len(),
                );
                let hov = ol.hover_target(px, py);
                if hov != self.last_overview_hover {
                    self.last_overview_hover = hov;
                    self.overlay_dirty = true;
                }
            }
            ActiveOverlay::ClipboardHistory => {
                let cl = ClipboardLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                    self.clipboard_entries.len(),
                );
                let hov = if cl.clear_btn.contains(px, py) {
                    Some(100)
                } else {
                    cl.item_rects.iter().position(|r| r.contains(px, py))
                };
                if hov != self.last_clipboard_hover {
                    self.last_clipboard_hover = hov;
                    self.overlay_dirty = true;
                }
            }
            ActiveOverlay::NotResponding => {
                let nl = NotRespondingLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                );
                let hov = if nl.wait_btn.contains(px, py) {
                    Some(1)
                } else if nl.force_quit_btn.contains(px, py) {
                    Some(2)
                } else {
                    None
                };
                if hov != self.last_not_resp_hover {
                    self.last_not_resp_hover = hov;
                    self.overlay_dirty = true;
                }
            }
            ActiveOverlay::ConfirmDialog => {
                let cl = ConfirmDialogLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                );
                let hov = if cl.cancel_btn.contains(px, py) {
                    Some(1)
                } else if cl.confirm_btn.contains(px, py) {
                    Some(2)
                } else {
                    None
                };
                if hov != self.last_confirm_hover {
                    self.last_confirm_hover = hov;
                    self.overlay_dirty = true;
                }
            }
            ActiveOverlay::WifiPassword => {
                let wl = WifiModalLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                );
                let hov = if wl.close_btn.contains(px, py) {
                    Some(1)
                } else if wl.cancel_btn.contains(px, py) {
                    Some(2)
                } else if wl.connect_btn.contains(px, py) {
                    Some(3)
                } else if wl.toggle_row.contains(px, py) {
                    Some(4)
                } else {
                    None
                };
                if hov != self.last_wifi_modal_hover {
                    self.last_wifi_modal_hover = hov;
                    self.overlay_dirty = true;
                }
            }
        }

        let toasts_visible = !panels_hidden
            && !self.toasts.is_empty()
            && self.overlay != ActiveOverlay::ControlCenter
            && self.overlay != ActiveOverlay::NotificationCenter
            && (self.overlay != ActiveOverlay::LockScreen || self.model.notif_lockscreen);
        let new_toast_hover = if toasts_visible {
            let now = Instant::now();
            let out_w = self.output_size.w;
            let mut found = None;
            for t in &mut self.toasts {
                if t.exiting {
                    t.hovered = false;
                    continue;
                }
                let r = Self::toast_rect_xy(out_w, t.anim_x, t.anim_y, t.card_h);
                let is_hov = r.contains(px, py);
                if t.hovered != is_hov {
                    t.hovered = is_hov;
                    t.last_tick = now;
                }
                if is_hov && found.is_none() {
                    let reg = ToastHitRegions::compute(
                        r,
                        t.body_lines.len(),
                        t.actions.len(),
                        t.progress.is_some(),
                        t.thumbnail.is_some(),
                        t.expire_ms > 0,
                    );
                    let hov_cls = reg.close_btn.contains(px, py);
                    let hov_act = reg.action_btns.iter().position(|ab| ab.contains(px, py));
                    found = Some((t.id, hov_cls, hov_act));
                }
            }
            found
        } else {
            for t in &mut self.toasts {
                t.hovered = false;
            }
            None
        };
        if new_toast_hover != self.last_toast_hover {
            self.last_toast_hover = new_toast_hover;
            self.toasts_dirty = true;
        }

        if !panels_hidden
            && self.overlay == ActiveOverlay::None
            && self.open_menu.is_none()
            && self.snap_preview.is_none()
        {
            let out_w = self.output_size.w.max(1) as f32;
            let out_h = self.output_size.h.max(1) as f32;
            let corner = if px <= 4.0 && py <= 4.0 {
                Some(HotCorner::TopLeft)
            } else if px >= out_w - 5.0 && py >= out_h - 5.0 {
                Some(HotCorner::BottomRight)
            } else {
                None
            };
            match corner {
                Some(c) => {
                    if self.hot_corner_enter.is_none_or(|(prev, _)| prev != c) {
                        self.hot_corner_enter = Some((c, Instant::now()));
                        self.hot_corner_fired = false;
                    }
                }
                None => {
                    self.hot_corner_enter = None;
                    self.hot_corner_fired = false;
                }
            }
        } else {
            self.hot_corner_enter = None;
            self.hot_corner_fired = false;
        }

        if self.overlay == ActiveOverlay::ControlCenter && self.cc_subpanel == ControlCenterSubpanel::Main {
            if let Some(active) = self.ui.active_slider_id.clone() {
                let reg = ControlCenterRegions::compute(&self.layout);
                let lx = px - self.layout.control_center.loc.x as f32;
                if active == "cc_brightness" {
                    let v = ((lx - reg.brightness_slider.x) / reg.brightness_slider.w.max(1.0))
                        .clamp(0.0, 1.0);
                    self.model.brightness = v;
                    if let Some(bl) = self.backlights.first().cloned() {
                        let _ = self.backlight_tx.send((bl, v));
                    }
                    self.overlay_dirty = true;
                    return true;
                } else if active == "cc_volume" {
                    let v = ((lx - reg.volume_slider.x) / reg.volume_slider.w.max(1.0))
                        .clamp(0.0, 1.0);
                    self.model.volume = v;
                    let _ = self.volume_tx.send((v, None));
                    self.overlay_dirty = true;
                    return true;
                }
            }
        }
        let preview_hit = !panels_hidden
            && self.overlay == ActiveOverlay::None
            && self.screenshot_preview.as_ref().is_some_and(|_| {
                self.screenshot_preview_rect().contains(px, py)
            });
        if let Some(preview) = &mut self.screenshot_preview {
            let was = preview.hovered;
            if preview_hit || was {
                preview.hovered = preview_hit;
                self.screenshot_preview_dirty = true;
            }
        }
        self.overlay != ActiveOverlay::None
            || self.open_menu.is_some()
            || preview_hit
            || (!panels_hidden && (now_in_top || (self.dock_hide_offset < 18.0 && now_in_dock)))
    }

    pub fn handle_pointer_release(&mut self, theme: &mut RageTheme) -> Option<ShellClickResult> {
        if self.overlay == ActiveOverlay::ScreenshotSelect {
            let out_w = self.output_size.w.max(1) as f32;
            let out_h = self.output_size.h.max(1) as f32;
            if let Some(sel) = &mut self.screenshot_select {
                if sel.active_handle.take().is_some() {
                    self.overlay_dirty = true;
                    return None;
                }
                if sel.mode == ScreenshotSelectMode::Region && sel.drag_start.is_some() {
                    let finalized = sel
                        .selection_rect(out_w, out_h)
                        .filter(|r| r.w >= 8.0 && r.h >= 8.0);
                    sel.drag_start = None;
                    sel.drag_current = None;
                    if let Some(rect) = finalized {
                        sel.locked_rect = Some(rect);
                    }
                    self.overlay_dirty = true;
                }
            }
            return None;
        }
        if self.dock_pressed_idx.take().is_some() {
            self.dock_dirty = true;
            self.blur_commit.increment();
        }
        if let Some((sw_id, new_checked, changed)) = self.ui.finish_switch_drag() {
            let mut out_click = None;
            if sw_id == "wifi_modal:show_pass" {
                if let Some(w) = &mut self.wifi_password {
                    if changed {
                        w.show_password = new_checked;
                    }
                }
                self.overlay_dirty = true;
            } else if sw_id.starts_with("cc_sub:") {
                if changed {
                    match self.cc_subpanel {
                        ControlCenterSubpanel::Wifi => {
                            self.model.wifi_enabled = new_checked;
                            if !cfg!(test) {
                                std::thread::spawn(move || {
                                    let _ = futures_lite::future::block_on(set_wifi_enabled_dbus(
                                        new_checked,
                                    ));
                                });
                            }
                        }
                        ControlCenterSubpanel::Bluetooth => {
                            self.model.bluetooth_enabled = new_checked;
                            if !cfg!(test) {
                                std::thread::spawn(move || {
                                    let _ = futures_lite::future::block_on(
                                        set_bluetooth_powered_dbus(new_checked),
                                    );
                                });
                            }
                        }
                        ControlCenterSubpanel::Sound => {
                            self.model.volume = if new_checked { 0.60 } else { 0.0 };
                        }
                        ControlCenterSubpanel::Main => {}
                    }
                    self.topbar_dirty = true;
                }
                self.overlay_dirty = true;
            } else if let Some(rest) = sw_id.strip_prefix("popup:") {
                if changed {
                    if let Some((tag, idx_str)) = rest.rsplit_once(':') {
                        if let Ok(idx) = idx_str.parse::<usize>() {
                            if let Some(menu) = self.open_menu.clone() {
                                if menu.tag == tag {
                                    if let Some(item) = menu.items.get(idx) {
                                        let click = self.execute_popup_action(item.action.clone(), theme);
                                        if let Some(items) = self.rebuild_open_popup_for_tag(&menu.tag) {
                                            self.open_menu = Some(PopupMenu::new(
                                                menu.tag,
                                                menu.rect.x,
                                                menu.rect.y,
                                                menu.rect.w,
                                                self.output_size,
                                                items,
                                            ));
                                        }
                                        self.topbar_dirty = true;
                                        out_click = Some(click);
                                    }
                                }
                            }
                        }
                    }
                }
                self.popup_dirty = true;
            }
            self.blur_commit.increment();
            return out_click;
        }
        if self.ui.pressed_id.is_some() || self.ui.active_slider_id.is_some() {
            if self.ui.active_slider_id.is_some() && self.overlay == ActiveOverlay::ControlCenter {
                self.overlay_dirty = true;
            }
            self.ui.pressed_id = None;
            self.ui.active_slider_id = None;
            self.ui_dirty = true;
            self.blur_commit.increment();
        }
        None
    }

    pub fn handle_pointer_axis(&mut self, delta_y: f64) -> bool {
        if delta_y.abs() < 0.1 {
            return false;
        }
        if self.overlay == ActiveOverlay::NotificationCenter {
            let reg = NotificationCenterRegions::compute(
                &self.layout,
                self.model.dnd_enabled,
                &self.notif_history,
                &self.nc_expanded_groups,
                self.nc_scroll_y,
            );
            if reg.max_scroll > 0.0 {
                self.nc_scroll_y = (reg.scroll_y + delta_y as f32 * 2.2).clamp(0.0, reg.max_scroll);
                self.overlay_dirty = true;
            }
            return true;
        }
        if self.overlay == ActiveOverlay::Launcher && self.launchpad_folder_open.is_none() {
            let items = self.build_launchpad_items();
            let m = LaunchpadMetrics::compute(
                self.layout.launcher.size.w as f32,
                self.layout.launcher.size.h as f32,
            );
            let total_pages = items.len().div_ceil(m.per_page).max(1);
            if delta_y > 0.0 && self.launchpad_page + 1 < total_pages {
                self.launchpad_page += 1;
                self.ui_dirty = true;
            } else if delta_y < 0.0 && self.launchpad_page > 0 {
                self.launchpad_page -= 1;
                self.ui_dirty = true;
            }
            return true;
        }
        if self.overlay == ActiveOverlay::ControlCenter && self.cc_subpanel == ControlCenterSubpanel::Main {
            let reg = ControlCenterRegions::compute(&self.layout);
            let lx = self.ui.pointer_x - self.layout.control_center.loc.x as f32;
            let ly = self.ui.pointer_y - self.layout.control_center.loc.y as f32;
            let step = if delta_y < 0.0 { 0.05 } else { -0.05 };
            if reg.brightness_slider.contains(lx, ly) {
                self.model.brightness = (self.model.brightness + step).clamp(0.0, 1.0);
                if let Some(bl) = self.backlights.first() {
                    let _ = set_backlight_ratio(bl, self.model.brightness);
                }
                self.ui_dirty = true;
                return true;
            }
            if reg.volume_slider.contains(lx, ly) {
                let next = (self.model.volume + step).clamp(0.0, 1.0);
                self.model.volume = next;
                std::thread::spawn(move || {
                    let _ = set_sink_mute(false);
                    let _ = set_sink_volume(next);
                });
                self.ui_dirty = true;
                return true;
            }
        }
        false
    }

    #[allow(dead_code)]
    pub fn handle_pointer_press(
        &mut self,
        px: f32,
        py: f32,
        is_right_click: bool,
        theme: &mut RageTheme,
    ) -> ShellClickResult {
        self.handle_pointer_press_masked(px, py, is_right_click, theme, false)
    }

    pub fn handle_pointer_press_masked(
        &mut self,
        px: f32,
        py: f32,
        is_right_click: bool,
        theme: &mut RageTheme,
        panels_hidden: bool,
    ) -> ShellClickResult {
        self.ui.pointer_x = px;
        self.ui.pointer_y = py;

        if self.overlay == ActiveOverlay::ScreenshotSelect {
            if is_right_click {
                let canceling_countdown = self
                    .screenshot_select
                    .as_mut()
                    .is_some_and(|s| s.countdown_until.take().is_some());
                if canceling_countdown {
                    self.overlay_dirty = true;
                } else {
                    self.cancel_screenshot_select();
                }
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }
            let wf = self.output_size.w.max(1) as f32;
            let hf = self.output_size.h.max(1) as f32;
            let tb = ScreenshotToolbarRegions::compute(wf, hf);
            if self
                .screenshot_select
                .as_ref()
                .is_some_and(|s| s.countdown_until.is_some())
            {
                if tb.cancel_btn.contains(px, py) {
                    self.cancel_screenshot_select();
                } else if let Some(sel) = &mut self.screenshot_select {
                    sel.countdown_until = None;
                    self.overlay_dirty = true;
                }
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }

            if tb.cancel_btn.contains(px, py) {
                self.cancel_screenshot_select();
            } else if tb.fullscreen_btn.contains(px, py) {
                self.request_screenshot_capture(None, None);
            } else if tb.region_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.mode = ScreenshotSelectMode::Region;
                    sel.drag_start = None;
                    sel.drag_current = None;
                    sel.active_handle = None;
                    self.overlay_dirty = true;
                }
            } else if tb.window_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.mode = ScreenshotSelectMode::Window;
                    sel.drag_start = None;
                    sel.drag_current = None;
                    sel.locked_rect = None;
                    sel.active_handle = None;
                    sel.hovered_handle = None;
                    self.overlay_dirty = true;
                }
            } else if tb.delay_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.delay_secs = match sel.delay_secs {
                        0 => 3,
                        3 => 5,
                        _ => 0,
                    };
                    self.overlay_dirty = true;
                }
            } else if tb.pointer_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.include_pointer = !sel.include_pointer;
                    self.overlay_dirty = true;
                }
            } else if tb.target_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.save_target = match sel.save_target {
                        ScreenshotSaveTarget::FileAndClipboard => {
                            ScreenshotSaveTarget::ClipboardOnly
                        }
                        ScreenshotSaveTarget::ClipboardOnly => ScreenshotSaveTarget::FileOnly,
                        ScreenshotSaveTarget::FileOnly => ScreenshotSaveTarget::FileAndClipboard,
                    };
                    self.overlay_dirty = true;
                }
            } else if tb.capture_btn.contains(px, py) {
                let target = self.screenshot_select.as_ref().map(|sel| match sel.mode {
                    ScreenshotSelectMode::Region => (sel.active_region_rect(wf, hf), None),
                    ScreenshotSelectMode::Window => {
                        (sel.hovered_window_rect, sel.hovered_window_key)
                    }
                });
                if let Some((crop, wkey)) = target {
                    self.request_screenshot_capture(crop, wkey);
                }
            } else if tb.bar.contains(px, py) {
                // Absorb click on HUD pill body.
            } else if let Some(mode) = self.screenshot_select.as_ref().map(|s| s.mode) {
                match mode {
                    ScreenshotSelectMode::Region => {
                        let locked = self.screenshot_select.as_ref().and_then(|s| s.locked_rect);
                        if let Some(r) = locked {
                            if region_capture_pill_rect(r, wf, hf).contains(px, py) {
                                self.request_screenshot_capture(Some(r), None);
                                return ShellClickResult {
                                    consumed: true,
                                    ..Default::default()
                                };
                            }
                            if let Some(handle) = hit_test_region_handle(r, px, py) {
                                let now = Instant::now();
                                let dbl = handle == RegionHandle::Move
                                    && self
                                        .screenshot_select
                                        .as_ref()
                                        .and_then(|s| s.last_box_click)
                                        .is_some_and(|t| {
                                            now.duration_since(t) <= Duration::from_millis(320)
                                        });
                                if dbl {
                                    self.request_screenshot_capture(Some(r), None);
                                } else if let Some(sel) = &mut self.screenshot_select {
                                    sel.last_box_click = Some(now);
                                    sel.active_handle = Some((handle, (px, py), r));
                                    self.overlay_dirty = true;
                                }
                                return ShellClickResult {
                                    consumed: true,
                                    ..Default::default()
                                };
                            }
                        }
                        if let Some(sel) = &mut self.screenshot_select {
                            sel.locked_rect = None;
                            sel.active_handle = None;
                            sel.hovered_handle = None;
                            sel.drag_start = Some((px, py));
                            sel.drag_current = Some((px, py));
                            self.overlay_dirty = true;
                        }
                    }
                    ScreenshotSelectMode::Window => {
                        let win_target = self
                            .screenshot_select
                            .as_ref()
                            .and_then(|s| s.hovered_window_rect.map(|r| (r, s.hovered_window_key)));
                        if let Some((r, wkey)) = win_target {
                            self.request_screenshot_capture(Some(r), wkey);
                        }
                    }
                }
            }
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        if self.overlay == ActiveOverlay::PowerSplash {
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        if self.overlay == ActiveOverlay::LockScreen {
            let reg = rage_ui::AuthHitRegions::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
                &self.auth_model,
            );
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            match reg.hit_test(px, py, &self.auth_model) {
                rage_ui::AuthClickAction::SwitchLayout => {
                    res.switch_keyboard_layout = true;
                }
                rage_ui::AuthClickAction::Submit => {
                    self.start_lock_verification();
                }
                rage_ui::AuthClickAction::ToggleUserGrid => {
                    if self.lock_auth_rx.is_none() {
                        self.auth_model.selecting_user = !self.auth_model.selecting_user;
                        self.last_lock_hover = 0;
                        self.overlay_dirty = true;
                    }
                }
                rage_ui::AuthClickAction::SelectUser(u) => {
                    if self.lock_auth_rx.is_none() {
                        self.auth_model.username = u;
                        self.auth_model.password.clear();
                        self.auth_model.selecting_user = false;
                        self.last_lock_hover = 0;
                        self.overlay_dirty = true;
                    }
                }
                rage_ui::AuthClickAction::Restart => {
                    res.power_action = Some(PowerAction::Restart);
                }
                rage_ui::AuthClickAction::PowerOff => {
                    res.power_action = Some(PowerAction::PowerOff);
                }
                rage_ui::AuthClickAction::None => {}
            }
            return res;
        }

        if self.overlay == ActiveOverlay::PolkitAuth {
            let r = self.layout.polkit_dialog;
            let reg = PolkitDialogRegions::compute(r.size.w as f32, r.size.h as f32);
            let lx = px - r.loc.x as f32;
            let ly = py - r.loc.y as f32;
            if reg.cancel_btn.contains(lx, ly) {
                self.cancel_active_polkit();
            } else if reg.auth_btn.contains(lx, ly) {
                self.submit_active_polkit();
            }
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        if self.overlay == ActiveOverlay::NotResponding {
            let nl = NotRespondingLayout::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
            );
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            if nl.wait_btn.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                self.not_responding = None;
                res.wait_not_responding = true;
                self.ui_dirty = true;
            } else if nl.force_quit_btn.contains(px, py) {
                if let Some(nr) = self.not_responding.take() {
                    res.force_quit_window_key = Some(nr.window_key);
                }
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
            }
            return res;
        }

        if self.overlay == ActiveOverlay::ConfirmDialog {
            let cl = ConfirmDialogLayout::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
            );
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            if cl.confirm_btn.contains(px, py) {
                if let Some(dialog) = self.confirm_dialog.take() {
                    match dialog.kind {
                        ConfirmDialogKind::Restart => res.power_action = Some(PowerAction::Restart),
                        ConfirmDialogKind::PowerOff => res.power_action = Some(PowerAction::PowerOff),
                        ConfirmDialogKind::Logout => res.logout = true,
                    }
                }
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
            } else if cl.cancel_btn.contains(px, py) || !cl.panel_rect.contains(px, py) {
                self.confirm_dialog = None;
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
            }
            return res;
        }

        if self.overlay == ActiveOverlay::WifiPassword {
            let wl = WifiModalLayout::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
            );
            let connecting = self.wifi_password.as_ref().is_some_and(|w| w.connecting);
            if wl.close_btn.contains(px, py)
                || wl.cancel_btn.contains(px, py)
                || (!connecting && !wl.panel_rect.contains(px, py))
            {
                if !connecting {
                    self.wifi_password = None;
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                }
            } else if wl.toggle_switch.contains(px, py) {
                let checked = self.wifi_password.as_ref().is_some_and(|w| w.show_password);
                self.ui
                    .begin_switch_drag("wifi_modal:show_pass", wl.toggle_switch, checked, px);
                self.overlay_dirty = true;
            } else if wl.toggle_row.contains(px, py) {
                if let Some(w) = &mut self.wifi_password {
                    w.show_password = !w.show_password;
                    self.ui.now = Instant::now();
                    self.overlay_dirty = true;
                }
            } else if wl.connect_btn.contains(px, py) {
                self.submit_wifi_password();
            }
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        if self.overlay == ActiveOverlay::WindowSwitcher {
            let sl = SwitcherLayout::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
                self.switcher_entries.len(),
                self.switcher_selected,
            );
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            if let Some(vis_idx) = sl.card_rects.iter().position(|r| r.contains(px, py)) {
                if let Some(entry) = self.switcher_entries.get(sl.start_idx + vis_idx) {
                    res.focus_window_key = Some(entry.window_key);
                }
            }
            self.overlay = ActiveOverlay::None;
            self.switcher_entries.clear();
            self.last_switcher_hover = None;
            self.ui_dirty = true;
            return res;
        }

        if self.overlay == ActiveOverlay::ClipboardHistory {
            let cl = ClipboardLayout::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
                self.clipboard_entries.len(),
            );
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            if cl.clear_btn.contains(px, py) {
                self.clipboard_entries.clear();
                self.clipboard_selected = 0;
                self.overlay_dirty = true;
                return res;
            }
            if let Some(idx) = cl.item_rects.iter().position(|r| r.contains(px, py)) {
                if let Some(entry) = self.clipboard_entries.get(idx) {
                    res.clipboard_select = Some(entry.text.clone());
                }
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
                return res;
            }
            self.overlay = ActiveOverlay::None;
            self.ui_dirty = true;
            return res;
        }

        if self.overlay == ActiveOverlay::Overview {
            let ol = OverviewLayout::compute(
                self.output_size.w as f32,
                self.output_size.h as f32,
                4,
                self.overview_cards.len(),
            );
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            for (ws, pill) in ol.workspace_pills.iter().enumerate() {
                if pill.contains(px, py) {
                    res.switch_workspace = Some(ws);
                    return res;
                }
            }
            for (idx, (card_r, close_r)) in ol.cards.iter().enumerate() {
                if close_r.contains(px, py) {
                    if let Some(card) = self.overview_cards.get(idx) {
                        res.close_window_key = Some(card.window_key);
                    }
                    return res;
                }
                if card_r.contains(px, py) {
                    if let Some(card) = self.overview_cards.get(idx) {
                        res.focus_window_key = Some(card.window_key);
                    }
                    self.overlay = ActiveOverlay::None;
                    self.overview_cards.clear();
                    self.ui_dirty = true;
                    return res;
                }
            }
            self.overlay = ActiveOverlay::None;
            self.overview_cards.clear();
            self.ui_dirty = true;
            return res;
        }

        // Open floating PopupMenu gets priority over panels underneath
        let mut dismissed_menu_tag: Option<String> = None;
        if let Some(menu) = self.open_menu.clone() {
            if let Some(item_idx) = menu.item_index_at(px, py) {
                let item = &menu.items[item_idx];
                let action = item.action.clone();
                if let Some(on) = item.toggle_state {
                    let y_off: f32 = 6.0 + menu.items[..item_idx].iter().map(popup_item_height).sum::<f32>();
                    let row_h = popup_item_height(item);
                    let tw_track = 36.0_f32;
                    let th_track = 20.0_f32;
                    let sw_rect = Rect::new(
                        menu.rect.x + menu.rect.w - 15.0 - tw_track,
                        menu.rect.y + y_off + (row_h - th_track) * 0.5,
                        tw_track,
                        th_track,
                    );
                    if sw_rect.contains(px, py) {
                        self.ui.begin_switch_drag(
                            &format!("popup:{}:{item_idx}", menu.tag),
                            sw_rect,
                            on,
                            px,
                        );
                        self.popup_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                }
                let is_toggle = item.toggle_state.is_some();
                let res = self.execute_popup_action(action, theme);
                if is_toggle {
                    if let Some(items) = self.rebuild_open_popup_for_tag(&menu.tag) {
                        self.open_menu = Some(PopupMenu::new(
                            menu.tag,
                            menu.rect.x,
                            menu.rect.y,
                            menu.rect.w,
                            self.output_size,
                            items,
                        ));
                    } else {
                        self.open_menu = None;
                    }
                    self.popup_dirty = true;
                    self.topbar_dirty = true;
                } else {
                    self.open_menu = None;
                }
                self.ui_dirty = true;
                return res;
            }
            self.open_menu = None;
            self.ui_dirty = true;
            if !menu.rect.contains(px, py) {
                dismissed_menu_tag = Some(menu.tag);
                // Allow clicking directly onto another TopBar/Dock item seamlessly
            } else {
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }
        }

        // 0. Floating Notification Toasts (RMB quick-dismiss, action pills, close, default action & app focus)
        if self.overlay != ActiveOverlay::ControlCenter
            && self.overlay != ActiveOverlay::NotificationCenter
            && (self.overlay != ActiveOverlay::LockScreen || self.model.notif_lockscreen)
        {
            enum ToastClickKind {
                Close,
                Action(String, bool),
                FocusApp(String),
                DismissOnly,
            }
            let hit = self.toasts.iter().find_map(|t| {
                if t.exiting {
                    return None;
                }
                let r = self.toast_rect_of(t);
                let reg = ToastHitRegions::compute(
                    r,
                    t.body_lines.len(),
                    t.actions.len(),
                    t.progress.is_some(),
                    t.thumbnail.is_some(),
                    t.expire_ms > 0,
                );
                if !reg.card.contains(px, py) {
                    return None;
                }
                let kind = if is_right_click || reg.close_btn.contains(px, py) {
                    ToastClickKind::Close
                } else if let Some(ai) = reg.action_btns.iter().position(|ab| ab.contains(px, py)) {
                    let key = t.actions.get(ai).map(|(k, _)| k.clone()).unwrap_or_default();
                    ToastClickKind::Action(key, t.resident)
                } else if let Some(def_key) = &t.default_action {
                    ToastClickKind::Action(def_key.clone(), t.resident)
                } else if let Some(target) = notification_focus_target(&t.desktop_entry, &t.app_name) {
                    ToastClickKind::FocusApp(target)
                } else {
                    ToastClickKind::DismissOnly
                };
                Some((t.id, t.transient, kind))
            });
            if let Some((id, transient, kind)) = hit {
                let mut res = ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
                match kind {
                    ToastClickKind::Close => {
                        self.dismiss_notification(id);
                        if id != 0 {
                            self.pending_notif_actions
                                .push(NotifShellCommand::Dismiss { id, reason: 2 });
                        }
                    }
                    ToastClickKind::Action(key, resident) => {
                        if !resident {
                            self.dismiss_notification(id);
                        }
                        if id != 0 && !key.is_empty() {
                            self.pending_notif_actions.push(NotifShellCommand::InvokeAction {
                                id,
                                action_key: key,
                            });
                        }
                    }
                    ToastClickKind::FocusApp(target) => {
                        self.start_toast_exit(id);
                        if transient && id != 0 {
                            self.pending_notif_actions
                                .push(NotifShellCommand::Dismiss { id, reason: 2 });
                        }
                        res.focus_app_id = Some(target);
                    }
                    ToastClickKind::DismissOnly => {
                        self.dismiss_notification(id);
                        if id != 0 {
                            self.pending_notif_actions
                                .push(NotifShellCommand::Dismiss { id, reason: 2 });
                        }
                    }
                }
                return res;
            }
        }

        // 0b. Floating Quick Screenshot Preview Card
        if !panels_hidden
            && self.overlay == ActiveOverlay::None
            && self.screenshot_preview.is_some()
        {
            let card = self.screenshot_preview_rect();
            if card.contains(px, py) {
                let reg = ScreenshotPreviewRegions::compute(card);
                if reg.close_btn.contains(px, py) {
                    self.dismiss_screenshot_preview();
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                }
                if let Some(preview) = &mut self.screenshot_preview {
                    let path = preview.path.clone();
                    let path_str = path.to_string_lossy().into_owned();
                    if reg.copy_btn.contains(px, py) {
                        clipboard_set_png_file(&path);
                        preview.copied_at = Some(Instant::now());
                        preview.created_at = Instant::now();
                        self.screenshot_preview_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                    if reg.delete_btn.contains(px, py) {
                        let _ = std::fs::remove_file(&path);
                        self.dismiss_screenshot_preview();
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                    if reg.folder_btn.contains(px, py) {
                        let dir = path
                            .parent()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or(path_str);
                        self.dismiss_screenshot_preview();
                        return ShellClickResult {
                            consumed: true,
                            launch_args: Some(("rage-files".into(), vec![dir])),
                            ..Default::default()
                        };
                    }
                    if reg.edit_btn.contains(px, py) || reg.thumb.contains(px, py) {
                        self.dismiss_screenshot_preview();
                        return ShellClickResult {
                            consumed: true,
                            launch_args: Some((
                                "rage-screenshot".into(),
                                vec!["--edit".into(), path_str],
                            )),
                            ..Default::default()
                        };
                    }
                }
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }
        }

        // 1. TopBar interaction (suppressed when hidden behind active fullscreen window)
        let topbar_rect = Rect::new(
            0.0,
            0.0,
            self.layout.topbar.size.w as f32,
            self.layout.topbar.size.h as f32,
        );
        if !panels_hidden && topbar_rect.contains(px, py) {
            let reg = self
                .topbar_regions
                .clone()
                .unwrap_or_else(|| TopBarRegions::compute(&self.layout, &mut self.fonts, &self.model));
            let top_y = (self.layout.topbar.size.h + 4) as f32;

            if reg.user_btn.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                let items = vec![
                    PopupMenuItem::item("About RageOS", PopupAction::LaunchExec("rage-settings".into())),
                    PopupMenuItem::item("System Settings...", PopupAction::LaunchExec("rage-settings".into())),
                    PopupMenuItem::separator(),
                    PopupMenuItem::item("Lock Screen", PopupAction::LockScreen),
                    PopupMenuItem::item("Sleep", PopupAction::Sleep),
                    PopupMenuItem::item("Restart...", PopupAction::Restart),
                    PopupMenuItem::destructive("Shut Down...", PopupAction::PowerOff),
                    PopupMenuItem::separator(),
                    PopupMenuItem::destructive("Log Out...", PopupAction::Logout),
                ];
                self.open_menu = Some(PopupMenu::new("user", reg.user_btn.x, top_y, 200.0, self.output_size, items));
            } else if reg.kbd_btn.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                if is_right_click {
                    self.open_menu = None;
                    self.topbar_dirty = true;
                    return ShellClickResult {
                        consumed: true,
                        switch_keyboard_layout: true,
                        ..Default::default()
                    };
                }
                let was_open = dismissed_menu_tag.as_deref() == Some("kbd");
                if !was_open {
                    let w = 220.0;
                    let anchor_x = reg.kbd_btn.x + reg.kbd_btn.w - w;
                    self.open_menu = Some(PopupMenu::new(
                        "kbd",
                        anchor_x,
                        top_y,
                        w,
                        self.output_size,
                        self.build_keyboard_popup_items(),
                    ));
                }
                self.topbar_dirty = true;
                self.popup_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            } else if reg.app_btn.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                let quit_label = format!("Quit {}", self.model.focused_app_name);
                let mut items = vec![
                    PopupMenuItem::item("Minimize Window", PopupAction::MinimizeFocused),
                    PopupMenuItem::item("Toggle Maximize", PopupAction::MaximizeFocused),
                ];
                if let Some(app_id) = self.model.focused_app_id.clone() {
                    items.push(PopupMenuItem::separator());
                    items.push(PopupMenuItem::destructive(quit_label, PopupAction::QuitApp(app_id)));
                }
                self.open_menu = Some(PopupMenu::new("app", reg.app_btn.x, top_y, 190.0, self.output_size, items));
            } else if let Some((name, r)) = reg.menus.iter().find(|(_, r)| r.contains(px, py)) {
                self.overlay = ActiveOverlay::None;
                let items = match name.as_str() {
                    "File" => vec![
                        PopupMenuItem::item("New File / Window", PopupAction::ToggleLauncher),
                        PopupMenuItem::separator(),
                        PopupMenuItem::item("Close Window", PopupAction::CloseFocused),
                    ],
                    "Edit" => vec![
                        PopupMenuItem::item("Clipboard History...", PopupAction::OpenClipboardHistory),
                        PopupMenuItem::separator(),
                        PopupMenuItem::item("Preferences...", PopupAction::LaunchExec("rage-settings".into())),
                    ],
                    "View" => vec![
                        PopupMenuItem::item("Overview", PopupAction::OpenOverview),
                        PopupMenuItem::item("Toggle Dark Appearance", PopupAction::ToggleDarkMode),
                        PopupMenuItem::item(
                            if self.dock_auto_hide { "Show Dock Always" } else { "Auto-Hide Dock" },
                            PopupAction::ToggleDockAutoHide,
                        ),
                    ],
                    _ => vec![
                        PopupMenuItem::item("Overview & Workspaces", PopupAction::OpenOverview),
                        PopupMenuItem::item("Show Desktop", PopupAction::ToggleShowDesktop),
                        PopupMenuItem::item(
                            format!("Next Desktop ({}/4)", ((self.active_workspace + 1) % 4) + 1),
                            PopupAction::SwitchWorkspace((self.active_workspace + 1) % 4),
                        ),
                        PopupMenuItem::separator(),
                        PopupMenuItem::item("Minimize", PopupAction::MinimizeFocused),
                        PopupMenuItem::item("Zoom / Maximize", PopupAction::MaximizeFocused),
                        PopupMenuItem::separator(),
                        PopupMenuItem::item("Close", PopupAction::CloseFocused),
                    ],
                };
                self.open_menu = Some(PopupMenu::new(
                    format!("menu:{name}"),
                    r.x,
                    top_y,
                    195.0,
                    self.output_size,
                    items,
                ));
            } else if reg.clock_btn.contains(px, py) {
                if is_right_click {
                    self.overlay = ActiveOverlay::None;
                    let items = vec![
                        PopupMenuItem::item("Open Calendar", PopupAction::LaunchExec("rage-calendar".into()))
                            .with_icon(IconKind::Calendar),
                        PopupMenuItem::item("Open Clock & Timers", PopupAction::LaunchExec("rage-clock".into()))
                            .with_icon(IconKind::Clock),
                        PopupMenuItem::separator(),
                        PopupMenuItem::item("Date & Time Settings...", PopupAction::LaunchExec("rage-settings".into()))
                            .with_icon(IconKind::Settings),
                    ];
                    self.open_menu = Some(PopupMenu::new(
                        "clock",
                        reg.clock_btn.x + reg.clock_btn.w - 200.0,
                        top_y,
                        200.0,
                        self.output_size,
                        items,
                    ));
                } else {
                    self.toggle_overlay(ActiveOverlay::NotificationCenter);
                }
            } else if reg.overflow_btn.w > 0.0 && reg.overflow_btn.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                let was_open = dismissed_menu_tag.as_deref() == Some("tray_overflow");
                if !self.model.tray_overflow_expanded {
                    let mut test_model = self.model.clone();
                    test_model.tray_overflow_expanded = true;
                    let next_reg = TopBarRegions::compute(&self.layout, &mut self.fonts, &test_model);
                    if next_reg.tray_items.len() > reg.tray_items.len()
                        && next_reg.hidden_tray_indices.is_empty()
                    {
                        self.model.tray_overflow_expanded = true;
                        self.open_menu = None;
                    } else if !was_open && !reg.hidden_tray_indices.is_empty() {
                        let items = reg
                            .hidden_tray_indices
                            .iter()
                            .filter_map(|&idx| {
                                let item = self.model.tray_items.get(idx)?;
                                let title = if !item.title.is_empty() {
                                    item.title.clone()
                                } else {
                                    item.id.clone()
                                };
                                Some(PopupMenuItem::item(title, PopupAction::ActivateTrayOverflow(idx)))
                            })
                            .collect::<Vec<_>>();
                        let w = 210.0;
                        let anchor_x = reg.overflow_btn.x;
                        self.open_menu = Some(PopupMenu::new(
                            "tray_overflow",
                            anchor_x,
                            top_y,
                            w,
                            self.output_size,
                            items,
                        ));
                    }
                } else {
                    self.model.tray_overflow_expanded = false;
                    self.open_menu = None;
                }
                self.topbar_dirty = true;
                self.popup_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            } else if let Some((idx, r)) = reg
                .tray_items
                .iter()
                .find(|(_, r)| r.contains(px, py))
                .copied()
            {
                self.overlay = ActiveOverlay::None;
                let tag = format!("tray:{}", self.model.tray_items[idx].service);
                if self.open_menu.as_ref().is_some_and(|m| m.tag == tag) {
                    self.open_menu = None;
                    self.popup_dirty = true;
                    self.ui_dirty = true;
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                }
                self.open_menu = None;
                self.popup_dirty = true;
                self.ui_dirty = true;
                let item = self.model.tray_items[idx].clone();
                return ShellClickResult {
                    consumed: true,
                    tray_click: Some(TrayClickAction {
                        item,
                        x: px.round() as i32,
                        y: py.round() as i32,
                        anchor_x: r.x + r.w * 0.5,
                        is_right_click,
                    }),
                    ..Default::default()
                };
            } else if reg.tray_cluster.contains(px, py) {
                if is_right_click {
                    self.overlay = ActiveOverlay::None;
                    let items = vec![
                        PopupMenuItem::item("System Settings...", PopupAction::LaunchExec("rage-settings".into()))
                            .with_icon(IconKind::Settings),
                        PopupMenuItem::item("Toggle Dark Appearance", PopupAction::ToggleDarkMode)
                            .with_icon(IconKind::DarkMode),
                        PopupMenuItem::item(
                            if self.dock_auto_hide { "Show Dock Always" } else { "Auto-Hide Dock" },
                            PopupAction::ToggleDockAutoHide,
                        )
                        .with_icon(IconKind::Dock),
                        PopupMenuItem::separator(),
                        PopupMenuItem::item("Take Screenshot", PopupAction::LaunchExec("rage-screenshot".into()))
                            .with_icon(IconKind::Screenshot),
                    ];
                    self.open_menu = Some(PopupMenu::new("tray_ctx", px - 180.0, top_y, 200.0, self.output_size, items));
                } else if self.model.show_battery && reg.batt_icon.contains(px, py) {
                    self.overlay = ActiveOverlay::None;
                    let was_open = dismissed_menu_tag.as_deref() == Some("battery");
                    if !was_open {
                        let w = 232.0;
                        let anchor_x = reg.batt_icon.x + reg.batt_icon.w - w;
                        self.open_menu = Some(PopupMenu::new(
                            "battery",
                            anchor_x,
                            top_y,
                            w,
                            self.output_size,
                            self.build_battery_popup_items(),
                        ));
                    }
                    self.topbar_dirty = true;
                    self.popup_dirty = true;
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                } else if (self.model.show_wifi || self.model.ethernet_connected)
                    && reg.wifi_icon.contains(px, py)
                {
                    self.overlay = ActiveOverlay::None;
                    let was_open = dismissed_menu_tag.as_deref() == Some("wifi");
                    if !was_open {
                        let w = 240.0;
                        let anchor_x = reg.wifi_icon.x + reg.wifi_icon.w - w;
                        self.open_menu = Some(PopupMenu::new(
                            "wifi",
                            anchor_x,
                            top_y,
                            w,
                            self.output_size,
                            self.build_wifi_popup_items(),
                        ));
                        self.trigger_wifi_scan_async();
                    }
                    self.topbar_dirty = true;
                    self.popup_dirty = true;
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                } else if self.model.dnd_enabled && reg.dnd_icon.contains(px, py) {
                    self.overlay = ActiveOverlay::None;
                    let was_open = dismissed_menu_tag.as_deref() == Some("dnd");
                    if !was_open {
                        let w = 216.0;
                        let anchor_x = reg.dnd_icon.x + reg.dnd_icon.w - w;
                        let items = vec![
                            PopupMenuItem::header("Focus: Do Not Disturb"),
                            PopupMenuItem::separator(),
                            PopupMenuItem::item("Turn Off Do Not Disturb", PopupAction::ToggleDnd),
                            PopupMenuItem::item(
                                "Notification Settings...",
                                PopupAction::LaunchExec("rage-settings --tab notifications".into()),
                            ),
                        ];
                        self.open_menu = Some(PopupMenu::new(
                            "dnd",
                            anchor_x,
                            top_y,
                            w,
                            self.output_size,
                            items,
                        ));
                    }
                    self.topbar_dirty = true;
                    self.popup_dirty = true;
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                } else if self.model.show_search && reg.search_icon.contains(px, py) {
                    self.open_menu = None;
                    self.toggle_overlay(ActiveOverlay::Launcher);
                } else {
                    self.cc_subpanel = ControlCenterSubpanel::Main;
                    self.toggle_overlay(ActiveOverlay::ControlCenter);
                }
            }
            self.ui_dirty = true;
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        // 2. Dock interaction (skip clicks if hidden behind fullscreen or auto-hidden)
        let mag_layout = compute_dock_mag_layout(
            &self.layout,
            theme,
            &self.dock_slots,
            self.dock_mag_ramp,
            self.dock_mag_focus_x,
            &[],
            self.dock_hide_offset,
        );
        let dock_y_eff = self.layout.dock.loc.y as f32 + self.dock_hide_offset;
        let dock_hit_rect = Rect::new(
            self.layout.dock.loc.x as f32 - mag_layout.left_expand,
            dock_y_eff - 26.0,
            self.layout.dock.size.w as f32 + mag_layout.left_expand + mag_layout.right_expand,
            self.layout.dock.size.h as f32 + 26.0,
        );
        if !panels_hidden && self.dock_hide_offset < 18.0 && dock_hit_rect.contains(px, py) {
            if let Some((slot_idx, slot)) = self.dock_slot_at(theme, px, py) {
                let slot_clone = slot.clone();
                if is_right_click {
                    self.overlay = ActiveOverlay::None;
                    let mut items = Vec::new();
                    match &slot_clone.action {
                        DockAction::ToggleLauncher => {
                            items.push(PopupMenuItem::item("Open Launcher", PopupAction::ToggleLauncher));
                        }
                        DockAction::LaunchOrFocus { app_id, exec } => {
                            let is_pinned = self.is_app_pinned(app_id);
                            if slot_clone.running {
                                items.push(PopupMenuItem::item(
                                    "New Window",
                                    PopupAction::LaunchExec(exec.clone()),
                                ));
                                items.push(PopupMenuItem::item(
                                    "Show",
                                    PopupAction::FocusApp(app_id.clone()),
                                ));
                                items.push(PopupMenuItem::item(
                                    "Hide",
                                    PopupAction::MinimizeApp(app_id.clone()),
                                ));
                                items.push(PopupMenuItem::separator());
                                items.push(PopupMenuItem::item(
                                    if is_pinned { "Remove from Dock" } else { "Keep in Dock" },
                                    PopupAction::TogglePinApp(app_id.clone()),
                                ));
                                items.push(PopupMenuItem::separator());
                                items.push(PopupMenuItem::destructive(
                                    "Quit",
                                    PopupAction::QuitApp(app_id.clone()),
                                ));
                            } else {
                                items.push(PopupMenuItem::item(
                                    "Open",
                                    PopupAction::LaunchExec(exec.clone()),
                                ));
                                items.push(PopupMenuItem::item(
                                    "Remove from Dock",
                                    PopupAction::TogglePinApp(app_id.clone()),
                                ));
                            }
                        }
                        DockAction::OpenTrash => {
                            items.push(
                                PopupMenuItem::item("Open Trash", PopupAction::LaunchExec("rage-files --trash".into()))
                                    .with_icon(IconKind::Trash),
                            );
                            let trash_empty = list_trash().map(|v| v.is_empty()).unwrap_or(true);
                            if trash_empty {
                                items.push(PopupMenuItem::disabled("Empty Trash").with_icon(IconKind::Clear));
                            } else {
                                items.push(
                                    PopupMenuItem::destructive("Empty Trash", PopupAction::EmptyTrash)
                                        .with_icon(IconKind::Clear),
                                );
                            }
                        }
                        DockAction::Divider => {}
                    }
                    items.push(PopupMenuItem::separator());
                    items.push(
                        PopupMenuItem::item(
                            if self.dock_auto_hide { "Turn Hiding Off" } else { "Turn Hiding On" },
                            PopupAction::ToggleDockAutoHide,
                        )
                        .with_icon(IconKind::Dock),
                    );
                    items.push(PopupMenuItem::item(
                        if self.dock_magnify { "Turn Magnification Off" } else { "Turn Magnification On" },
                        PopupAction::ToggleDockMagnify,
                    ));
                    let est_h: f32 = 12.0 + items.iter().map(|it| if it.is_separator { 10.0 } else { 26.0 }).sum::<f32>();
                    let mx = slot_clone.rect.x + slot_clone.rect.w * 0.5 - 95.0;
                    let my = dock_y_eff - 12.0 - est_h;
                    self.open_menu = Some(PopupMenu::new(
                        format!("dock:{}", slot_clone.tooltip),
                        mx,
                        my,
                        190.0,
                        self.output_size,
                        items,
                    ));
                    self.popup_dirty = true;
                    self.ui_dirty = true;
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                }

                self.dock_pressed_idx = Some(slot_idx);
                self.dock_dirty = true;
                self.blur_commit.increment();
                if let Some(key) = dock_slot_key(&slot_clone) {
                    let launching = matches!(slot_clone.action, DockAction::LaunchOrFocus { .. }) && !slot_clone.running;
                    if launching || !matches!(slot_clone.action, DockAction::LaunchOrFocus { .. }) {
                        self.dock_bounces.insert(
                            key,
                            DockBounce {
                                started: Instant::now(),
                                launching,
                                stop_at: if launching { None } else { Some(0.54) },
                            },
                        );
                    }
                }
                match slot_clone.action {
                    DockAction::ToggleLauncher => self.toggle_overlay(ActiveOverlay::Launcher),
                    DockAction::LaunchOrFocus { app_id, exec } => {
                        self.overlay = ActiveOverlay::None;
                        self.ui_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            dock_click_app_id: Some(app_id),
                            launch_exec: Some(exec),
                            ..Default::default()
                        };
                    }
                    DockAction::OpenTrash => {
                        self.overlay = ActiveOverlay::None;
                        self.ui_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            launch_exec: Some("rage-files --trash".into()),
                            ..Default::default()
                        };
                    }
                    DockAction::Divider => {}
                }
            } else if is_right_click {
                self.overlay = ActiveOverlay::None;
                let items = vec![
                    PopupMenuItem::item(
                        if self.dock_auto_hide { "Turn Hiding Off" } else { "Turn Hiding On" },
                        PopupAction::ToggleDockAutoHide,
                    ),
                    PopupMenuItem::item(
                        if self.dock_magnify { "Turn Magnification Off" } else { "Turn Magnification On" },
                        PopupAction::ToggleDockMagnify,
                    ),
                    PopupMenuItem::separator(),
                    PopupMenuItem::item("Dock Settings...", PopupAction::LaunchExec("rage-settings".into())),
                ];
                let est_h: f32 = 12.0 + items.iter().map(|it| if it.is_separator { 10.0 } else { 26.0 }).sum::<f32>();
                self.open_menu = Some(PopupMenu::new(
                    "dock:options",
                    px - 95.0,
                    dock_y_eff - 12.0 - est_h,
                    190.0,
                    self.output_size,
                    items,
                ));
                self.popup_dirty = true;
                self.ui_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        // 3. Control Center clicks (Main + Drill-down Subpanels)
        if self.overlay == ActiveOverlay::ControlCenter {
            let cc_rect = Rect::new(
                self.layout.control_center.loc.x as f32,
                self.layout.control_center.loc.y as f32,
                self.layout.control_center.size.w as f32,
                self.layout.control_center.size.h as f32,
            );
            if !cc_rect.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                self.cc_subpanel = ControlCenterSubpanel::Main;
                self.ui_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }

            let reg = ControlCenterRegions::compute(&self.layout);
            let lx = px - cc_rect.x;
            let ly = py - cc_rect.y;
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };

            if self.cc_subpanel != ControlCenterSubpanel::Main {
                if reg.sub_back.contains(lx, ly) {
                    self.cc_subpanel = ControlCenterSubpanel::Main;
                } else if reg.sub_primary_toggle.contains(lx, ly) {
                    let enabled = match self.cc_subpanel {
                        ControlCenterSubpanel::Wifi => self.model.wifi_enabled,
                        ControlCenterSubpanel::Bluetooth => self.model.bluetooth_enabled,
                        ControlCenterSubpanel::Sound => self.model.volume > 0.01,
                        ControlCenterSubpanel::Main => false,
                    };
                    let cc_rect = self.layout.control_center;
                    let global_tr = Rect::new(
                        cc_rect.loc.x as f32 + reg.sub_primary_toggle.x,
                        cc_rect.loc.y as f32 + reg.sub_primary_toggle.y,
                        reg.sub_primary_toggle.w,
                        reg.sub_primary_toggle.h,
                    );
                    self.ui.begin_switch_drag(
                        &format!("cc_sub:{:?}", self.cc_subpanel),
                        global_tr,
                        enabled,
                        px,
                    );
                    self.overlay_dirty = true;
                    return res;
                } else if reg.sub_open_settings.contains(lx, ly) {
                    let tab = match self.cc_subpanel {
                        ControlCenterSubpanel::Wifi => "wifi",
                        ControlCenterSubpanel::Bluetooth => "bluetooth",
                        ControlCenterSubpanel::Sound => "sound",
                        ControlCenterSubpanel::Main => "appearance",
                    };
                    self.overlay = ActiveOverlay::None;
                    self.cc_subpanel = ControlCenterSubpanel::Main;
                    res.launch_exec = Some(format!("rage-settings --tab {tab}"));
                }
                self.ui_dirty = true;
                return res;
            }

            if reg.wifi_detail.contains(lx, ly) {
                self.cc_subpanel = ControlCenterSubpanel::Wifi;
            } else if reg.wifi_toggle.contains(lx, ly) {
                self.model.wifi_enabled = !self.model.wifi_enabled;
                let en = self.model.wifi_enabled;
                std::thread::spawn(move || {
                    let _ = futures_lite::future::block_on(set_wifi_enabled_dbus(en));
                });
            } else if reg.bt_detail.contains(lx, ly) {
                self.cc_subpanel = ControlCenterSubpanel::Bluetooth;
            } else if reg.bt_toggle.contains(lx, ly) {
                self.model.bluetooth_enabled = !self.model.bluetooth_enabled;
                let en = self.model.bluetooth_enabled;
                std::thread::spawn(move || {
                    let _ = futures_lite::future::block_on(set_bluetooth_powered_dbus(en));
                });
            } else if reg.dark_mode.contains(lx, ly) {
                theme.mode = theme.mode.toggled();
                self.sync_theme_and_size(theme, self.output_size);
                res.theme_changed = true;
            } else if reg.dnd.contains(lx, ly) {
                self.model.dnd_enabled = !self.model.dnd_enabled;
                theme.prefs.dnd_enabled = self.model.dnd_enabled;
                res.dnd_changed = Some(self.model.dnd_enabled);
            } else if reg.camera.contains(lx, ly) {
                self.model.camera_enabled = !self.model.camera_enabled;
            } else if reg.mic.contains(lx, ly) {
                self.model.mic_enabled = !self.model.mic_enabled;
                let muted = !self.model.mic_enabled;
                std::thread::spawn(move || {
                    let _ = set_source_mute(muted);
                });
            } else if reg.brightness_slider.contains(lx, ly) {
                self.ui.active_slider_id = Some("cc_brightness".into());
                let v = ((lx - reg.brightness_slider.x) / reg.brightness_slider.w.max(1.0))
                    .clamp(0.0, 1.0);
                self.model.brightness = v;
                if let Some(bl) = self.backlights.first().cloned() {
                    let _ = self.backlight_tx.send((bl, v));
                }
            } else if reg.volume_slider.contains(lx, ly) {
                if lx >= reg.volume_slider.x + reg.volume_slider.w - 30.0 {
                    self.cc_subpanel = ControlCenterSubpanel::Sound;
                } else {
                    self.ui.active_slider_id = Some("cc_volume".into());
                    let v = ((lx - reg.volume_slider.x) / reg.volume_slider.w.max(1.0))
                        .clamp(0.0, 1.0);
                    self.model.volume = v;
                    let _ = self.volume_tx.send((v, Some(v <= 0.005)));
                }
            } else if reg.media_prev.contains(lx, ly) {
                std::thread::spawn(|| {
                    let _ = futures_lite::future::block_on(send_mpris_command("Previous"));
                });
            } else if reg.media_next.contains(lx, ly) {
                std::thread::spawn(|| {
                    let _ = futures_lite::future::block_on(send_mpris_command("Next"));
                });
            } else if reg.media_toggle.contains(lx, ly) {
                self.model.media_playing = !self.model.media_playing;
                std::thread::spawn(|| {
                    let _ = futures_lite::future::block_on(send_mpris_command("PlayPause"));
                });
            } else if reg.screenshot.contains(lx, ly) {
                self.overlay = ActiveOverlay::None;
                res.launch_exec = Some("rage-screenshot".into());
            } else if reg.settings.contains(lx, ly) {
                self.overlay = ActiveOverlay::None;
                res.launch_exec = Some("rage-settings".into());
            } else if reg.lock.contains(lx, ly) {
                self.toggle_overlay(ActiveOverlay::LockScreen);
                res.lock_changed = Some(true);
            } else if reg.power.contains(lx, ly) {
                self.overlay = ActiveOverlay::None;
                res.launch_exec = Some("systemctl poweroff".into());
            }
            self.ui_dirty = true;
            return res;
        }

        // 3b. Notification Center clicks (DND quick toggle, grouped stacks, scrolled list, actions & app focus)
        if self.overlay == ActiveOverlay::NotificationCenter {
            let r = self
                .layout
                .notification_center_rect_for(self.model.dnd_enabled, &self.notif_history, &self.nc_expanded_groups);
            let nc_rect = Rect::new(r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32);
            if !nc_rect.contains(px, py) {
                self.overlay = ActiveOverlay::None;
                self.ui_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }
            let reg = NotificationCenterRegions::compute(
                &self.layout,
                self.model.dnd_enabled,
                &self.notif_history,
                &self.nc_expanded_groups,
                self.nc_scroll_y,
            );
            self.nc_scroll_y = reg.scroll_y;
            let lx = px - nc_rect.x;
            let ly = py - nc_rect.y;
            let mut res = ShellClickResult {
                consumed: true,
                ..Default::default()
            };
            if reg.dnd_btn.contains(lx, ly)
                || reg.dnd_banner_btn.is_some_and(|br| br.contains(lx, ly))
            {
                self.model.dnd_enabled = !self.model.dnd_enabled;
                self.topbar_dirty = true;
                res.dnd_changed = Some(self.model.dnd_enabled);
            } else if reg.calendar_btn.contains(lx, ly) {
                self.overlay = ActiveOverlay::None;
                res.launch_exec = Some("rage-calendar".into());
            } else if reg.clock_btn.contains(lx, ly) {
                self.overlay = ActiveOverlay::None;
                res.launch_exec = Some("rage-clock".into());
            } else if reg.clear_btn.contains(lx, ly) {
                self.clear_notifications();
            } else if reg.list_rect.contains(lx, ly) {
                enum NcHitOutcome {
                    ToggleExpand(String, bool),
                    ClearGroup(String),
                    DismissId(u32),
                    Action(u32, String, bool),
                    FocusApp(u32, String),
                }
                let outcome = reg.entries.iter().find_map(|entry| match entry {
                    NcRegionEntry::GroupHeader {
                        app_key,
                        row,
                        collapse_btn,
                        clear_btn,
                        ..
                    } => {
                        if !row.contains(lx, ly) {
                            return None;
                        }
                        if clear_btn.contains(lx, ly) {
                            Some(NcHitOutcome::ClearGroup(app_key.clone()))
                        } else if collapse_btn.contains(lx, ly) || row.contains(lx, ly) {
                            Some(NcHitOutcome::ToggleExpand(app_key.clone(), false))
                        } else {
                            None
                        }
                    }
                    NcRegionEntry::CollapsedStack {
                        app_key,
                        card,
                        close_btn,
                        ..
                    } => {
                        if !card.contains(lx, ly) {
                            return None;
                        }
                        if close_btn.contains(lx, ly) {
                            Some(NcHitOutcome::ClearGroup(app_key.clone()))
                        } else {
                            Some(NcHitOutcome::ToggleExpand(app_key.clone(), true))
                        }
                    }
                    NcRegionEntry::Single {
                        hist_idx,
                        card,
                        close_btn,
                        action_btns,
                    } => {
                        if !card.contains(lx, ly) {
                            return None;
                        }
                        let item = &self.notif_history[*hist_idx];
                        if close_btn.contains(lx, ly) {
                            Some(NcHitOutcome::DismissId(item.id))
                        } else if let Some(ai) =
                            action_btns.iter().position(|ab| ab.contains(lx, ly))
                        {
                            let key = item
                                .actions
                                .get(ai)
                                .map(|(k, _)| k.clone())
                                .unwrap_or_default();
                            Some(NcHitOutcome::Action(item.id, key, item.resident))
                        } else if let Some(def_key) = &item.default_action {
                            Some(NcHitOutcome::Action(item.id, def_key.clone(), item.resident))
                        } else if let Some(target) =
                            notification_focus_target(&item.desktop_entry, &item.app_name)
                        {
                            Some(NcHitOutcome::FocusApp(item.id, target))
                        } else {
                            Some(NcHitOutcome::DismissId(item.id))
                        }
                    }
                });

                if let Some(hit) = outcome {
                    match hit {
                        NcHitOutcome::ToggleExpand(key, expand) => {
                            if expand {
                                self.nc_expanded_groups.insert(key);
                            } else {
                                self.nc_expanded_groups.remove(&key);
                            }
                        }
                        NcHitOutcome::ClearGroup(key) => {
                            self.dismiss_notif_group(&key);
                        }
                        NcHitOutcome::DismissId(id) => {
                            self.dismiss_notification(id);
                            if id != 0 {
                                self.pending_notif_actions
                                    .push(NotifShellCommand::Dismiss { id, reason: 2 });
                            }
                        }
                        NcHitOutcome::Action(id, key, resident) => {
                            if !resident {
                                self.dismiss_notification(id);
                            }
                            if id != 0 && !key.is_empty() {
                                self.pending_notif_actions.push(NotifShellCommand::InvokeAction {
                                    id,
                                    action_key: key,
                                });
                            }
                        }
                        NcHitOutcome::FocusApp(id, target) => {
                            self.dismiss_notification(id);
                            if id != 0 {
                                self.pending_notif_actions
                                    .push(NotifShellCommand::Dismiss { id, reason: 2 });
                            }
                            self.overlay = ActiveOverlay::None;
                            res.focus_app_id = Some(target);
                        }
                    }
                }
            }
            self.ui_dirty = true;
            return res;
        }

        // 4. Adaptive Launchpad clicks (apps, System Tools folder, pagination dots)
        if self.overlay == ActiveOverlay::Launcher {
            let items = self.build_launchpad_items();
            let w = self.layout.launcher.size.w as f32;
            let h = self.layout.launcher.size.h as f32;
            let m = LaunchpadMetrics::compute(w, h);

            if let Some(folder_idx) = self.launchpad_folder_open {
                if let Some(LaunchpadItem::Folder { entries, .. }) = items.get(folder_idx) {
                    let fcols = m.cols.min(4).max(2);
                    let frows = entries.len().div_ceil(fcols).max(1);
                    let fw = (fcols as f32 * 112.0 + 48.0).min(w - 48.0);
                    let fh = (frows as f32 * 104.0 + 92.0).min(h - 120.0);
                    let fx = (w - fw) * 0.5;
                    let fy = (h - fh) * 0.5;
                    if !Rect::new(fx, fy, fw, fh).contains(px, py) {
                        self.launchpad_folder_open = None;
                        self.ui_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                    for (idx, app) in entries.iter().enumerate() {
                        let r = idx / fcols;
                        let c = idx % fcols;
                        let cell = Rect::new(
                            fx + 24.0 + c as f32 * 112.0,
                            fy + 64.0 + r as f32 * 104.0,
                            108.0,
                            98.0,
                        );
                        if cell.contains(px, py) {
                            let exec = app.clean_exec();
                            self.overlay = ActiveOverlay::None;
                            self.launchpad_folder_open = None;
                            self.model.launcher_query.clear();
                            self.ui_dirty = true;
                            return ShellClickResult {
                                consumed: true,
                                launch_exec: Some(exec),
                                ..Default::default()
                            };
                        }
                    }
                } else {
                    self.launchpad_folder_open = None;
                }
                self.ui_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }

            let total_pages = items.len().div_ceil(m.per_page).max(1);
            let cur_page = self.launchpad_page.min(total_pages - 1);
            if total_pages > 1 {
                let total_dots_w = total_pages as f32 * m.dot_size
                    + (total_pages - 1) as f32 * (m.dot_step - m.dot_size);
                let dx0 = (w - total_dots_w) * 0.5;
                for p in 0..total_pages {
                    let dot_hit = Rect::new(
                        dx0 + p as f32 * m.dot_step - 6.0,
                        m.dots_y - 12.0,
                        m.dot_size + 12.0,
                        24.0,
                    );
                    if dot_hit.contains(px, py) {
                        self.launchpad_page = p;
                        self.ui_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                }
            }

            let start = cur_page * m.per_page;
            for (i, item) in items.iter().skip(start).take(m.per_page).enumerate() {
                let r = i / m.cols;
                let c = i % m.cols;
                let tile = Rect::new(
                    m.start_x + c as f32 * (m.cell_w + m.gap),
                    m.start_y + r as f32 * (m.cell_h + m.gap),
                    m.cell_w,
                    m.cell_h,
                );
                if tile.contains(px, py) {
                    match item {
                        LaunchpadItem::App(app) => {
                            let exec = app.clean_exec();
                            self.overlay = ActiveOverlay::None;
                            self.model.launcher_query.clear();
                            self.ui_dirty = true;
                            return ShellClickResult {
                                consumed: true,
                                launch_exec: Some(exec),
                                ..Default::default()
                            };
                        }
                        LaunchpadItem::Folder { .. } => {
                            self.launchpad_folder_open = Some(start + i);
                            self.ui_dirty = true;
                            return ShellClickResult {
                                consumed: true,
                                ..Default::default()
                            };
                        }
                    }
                }
            }

            if m.search_rect.contains(px, py) {
                self.ui.reset_caret_blink();
                self.last_launcher_caret_visible = true;
                if !self.model.launcher_query.is_empty()
                    && px >= m.search_rect.x + m.search_rect.w - 34.0
                {
                    self.model.launcher_query.clear();
                    self.launchpad_page = 0;
                }
                self.ui_dirty = true;
                self.overlay_dirty = true;
            } else {
                self.overlay = ActiveOverlay::None;
                self.model.launcher_query.clear();
                self.ui_dirty = true;
            }
            return ShellClickResult {
                consumed: true,
                ..Default::default()
            };
        }

        ShellClickResult::default()
    }

    /// Opens the desktop background right-click context menu at `(px, py)`.
    pub fn open_desktop_context_menu(&mut self, px: f32, py: f32) {
        if self.overlay != ActiveOverlay::None {
            return;
        }
        let items = vec![
            PopupMenuItem::item("Open Terminal", PopupAction::LaunchExec("rage-terminal".into())),
            PopupMenuItem::item("Open Files", PopupAction::LaunchExec("rage-files".into())),
            PopupMenuItem::item("Take Screenshot", PopupAction::LaunchExec("rage-screenshot".into())),
            PopupMenuItem::separator(),
            PopupMenuItem::item("Change Wallpaper...", PopupAction::LaunchExec("rage-settings".into())),
            PopupMenuItem::item("Toggle Dark Appearance", PopupAction::ToggleDarkMode),
            PopupMenuItem::item(
                if self.dock_auto_hide { "Show Dock Always" } else { "Auto-Hide Dock" },
                PopupAction::ToggleDockAutoHide,
            ),
            PopupMenuItem::separator(),
            PopupMenuItem::item("Lock Screen", PopupAction::LockScreen),
        ];
        self.open_menu = Some(PopupMenu::new(
            "desktop",
            px,
            py,
            210.0,
            self.output_size,
            items,
        ));
        self.popup_dirty = true;
    }

    fn execute_popup_action(&mut self, action: PopupAction, theme: &mut RageTheme) -> ShellClickResult {
        match action {
            PopupAction::LaunchExec(exec) => ShellClickResult {
                consumed: true,
                launch_exec: Some(exec),
                ..Default::default()
            },
            PopupAction::FocusApp(app_id) => ShellClickResult {
                consumed: true,
                focus_app_id: Some(app_id),
                ..Default::default()
            },
            PopupAction::MinimizeApp(app_id) => ShellClickResult {
                consumed: true,
                minimize_app_id: Some(app_id),
                ..Default::default()
            },
            PopupAction::QuitApp(app_id) => ShellClickResult {
                consumed: true,
                quit_app_id: Some(app_id),
                ..Default::default()
            },
            PopupAction::TogglePinApp(app_id) => {
                self.toggle_pin_app(&app_id, theme);
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::TrayMenuEvent {
                bus_name,
                menu_path,
                item_id,
            } => ShellClickResult {
                consumed: true,
                tray_menu_event: Some((bus_name, menu_path, item_id)),
                ..Default::default()
            },
            PopupAction::ActivateTrayOverflow(idx) => {
                if let Some(item) = self.model.tray_items.get(idx).cloned() {
                    let anchor_x = self
                        .topbar_regions
                        .as_ref()
                        .map(|tb| tb.overflow_btn.x + tb.overflow_btn.w * 0.5)
                        .unwrap_or(self.output_size.w as f32 * 0.7);
                    ShellClickResult {
                        consumed: true,
                        tray_click: Some(TrayClickAction {
                            item,
                            x: anchor_x.round() as i32,
                            y: self.layout.topbar.size.h + 4,
                            anchor_x,
                            is_right_click: false,
                        }),
                        ..Default::default()
                    }
                } else {
                    ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    }
                }
            }
            PopupAction::SetKeyboardLayout(idx) => {
                self.topbar_dirty = true;
                ShellClickResult {
                    consumed: true,
                    set_keyboard_layout_index: Some(idx),
                    ..Default::default()
                }
            }
            PopupAction::ToggleShowInputName => {
                self.model.show_input_name = !self.model.show_input_name;
                theme.prefs.show_input_name = self.model.show_input_name;
                self.topbar_dirty = true;
                ShellClickResult {
                    consumed: true,
                    show_input_name_changed: Some(self.model.show_input_name),
                    ..Default::default()
                }
            }
            PopupAction::ToggleBatteryPct => {
                self.model.show_battery_pct = !self.model.show_battery_pct;
                theme.prefs.show_battery_pct = self.model.show_battery_pct;
                self.topbar_dirty = true;
                ShellClickResult {
                    consumed: true,
                    show_battery_pct_changed: Some(self.model.show_battery_pct),
                    ..Default::default()
                }
            }
            PopupAction::ToggleDnd => {
                self.model.dnd_enabled = !self.model.dnd_enabled;
                theme.prefs.dnd_enabled = self.model.dnd_enabled;
                self.topbar_dirty = true;
                self.ui_dirty = true;
                ShellClickResult {
                    consumed: true,
                    dnd_changed: Some(self.model.dnd_enabled),
                    ..Default::default()
                }
            }
            PopupAction::ToggleWifi => {
                self.model.wifi_enabled = !self.model.wifi_enabled;
                let en = self.model.wifi_enabled;
                let tx = self.wifi_scan_tx.clone();
                if !cfg!(test) {
                    std::thread::spawn(move || {
                        let _ = futures_lite::future::block_on(set_wifi_enabled_dbus(en));
                        if en {
                            std::thread::sleep(Duration::from_millis(600));
                            let res = scan_wifi_networks_nmcli();
                            let _ = tx.send(res);
                        }
                    });
                }
                self.topbar_dirty = true;
                self.popup_dirty = true;
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::ConnectWifi(ssid) => {
                let entry = self
                    .model
                    .wifi_networks
                    .iter()
                    .find(|n| n.ssid == ssid)
                    .cloned();
                if entry.as_ref().is_some_and(|e| e.active) {
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                }
                if let Some(e) = &entry {
                    if e.is_secured() && !e.saved {
                        self.open_wifi_password_modal(e.ssid.clone(), e.security.clone(), None);
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                }
                let security = entry.as_ref().map(|e| e.security.clone()).unwrap_or_default();
                let was_saved_attempt = entry.as_ref().is_some_and(|e| e.is_secured() && e.saved);
                if !cfg!(test) {
                    let scan_tx = self.wifi_scan_tx.clone();
                    let conn_tx = self.wifi_connect_tx.clone();
                    std::thread::spawn(move || {
                        let out = if was_saved_attempt {
                            Command::new("nmcli")
                                .args(["connection", "up", &ssid])
                                .output()
                        } else {
                            Command::new("nmcli")
                                .args(["dev", "wifi", "connect", &ssid])
                                .output()
                        };
                        let (ok, error_msg) = match out {
                            Ok(o) if o.status.success() => (true, None),
                            Ok(o) => {
                                let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                                let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
                                let msg = if !stderr.is_empty() { stderr } else { stdout };
                                (false, (!msg.is_empty()).then_some(msg))
                            }
                            Err(e) => (false, Some(e.to_string())),
                        };
                        let _ = conn_tx.send(WifiConnectResult {
                            ssid,
                            security,
                            ok,
                            error_msg,
                            was_saved_attempt,
                        });
                        let res = scan_wifi_networks_nmcli();
                        let _ = scan_tx.send(res);
                    });
                }
                self.topbar_dirty = true;
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::SetPowerProfile(profile) => {
                self.model.power_profile = profile.clone();
                if !cfg!(test) {
                    std::thread::spawn(move || {
                        let _ = Command::new("powerprofilesctl")
                            .args(["set", &profile])
                            .status();
                    });
                }
                self.topbar_dirty = true;
                self.popup_dirty = true;
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::MinimizeFocused => ShellClickResult {
                consumed: true,
                minimize_focused_window: true,
                ..Default::default()
            },
            PopupAction::MaximizeFocused => ShellClickResult {
                consumed: true,
                maximize_focused_window: true,
                ..Default::default()
            },
            PopupAction::CloseFocused => ShellClickResult {
                consumed: true,
                close_focused_window: true,
                ..Default::default()
            },
            PopupAction::ToggleLauncher => {
                self.toggle_overlay(ActiveOverlay::Launcher);
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::OpenOverview => ShellClickResult {
                consumed: true,
                open_overview: true,
                ..Default::default()
            },
            PopupAction::ToggleShowDesktop => ShellClickResult {
                consumed: true,
                toggle_show_desktop: true,
                ..Default::default()
            },
            PopupAction::OpenClipboardHistory => {
                self.toggle_overlay(ActiveOverlay::ClipboardHistory);
                self.clipboard_selected = 0;
                self.last_clipboard_hover = None;
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::SwitchWorkspace(ws) => ShellClickResult {
                consumed: true,
                switch_workspace: Some(ws),
                ..Default::default()
            },
            PopupAction::ToggleDockAutoHide => {
                self.dock_auto_hide = !self.dock_auto_hide;
                theme.shell.dock_auto_hide = self.dock_auto_hide;
                if !self.dock_auto_hide {
                    self.dock_leave_at = None;
                }
                self.dock_dirty = true;
                self.ui_dirty = true;
                ShellClickResult {
                    consumed: true,
                    dock_auto_hide_changed: Some(self.dock_auto_hide),
                    ..Default::default()
                }
            }
            PopupAction::ToggleDockMagnify => {
                self.dock_magnify = !self.dock_magnify;
                theme.shell.dock_magnify = self.dock_magnify;
                if !self.dock_magnify {
                    self.dock_mag_target = 0.0;
                }
                self.dock_dirty = true;
                self.ui_dirty = true;
                ShellClickResult {
                    consumed: true,
                    dock_magnify_changed: Some(self.dock_magnify),
                    ..Default::default()
                }
            }
            PopupAction::ToggleDarkMode => {
                theme.mode = theme.mode.toggled();
                self.sync_theme_and_size(theme, self.output_size);
                ShellClickResult {
                    consumed: true,
                    theme_changed: true,
                    ..Default::default()
                }
            }
            PopupAction::EmptyTrash => {
                let _ = empty_trash();
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::LockScreen => {
                self.toggle_overlay(ActiveOverlay::LockScreen);
                ShellClickResult {
                    consumed: true,
                    lock_changed: Some(true),
                    ..Default::default()
                }
            }
            PopupAction::Sleep => ShellClickResult {
                consumed: true,
                power_action: Some(PowerAction::Sleep),
                ..Default::default()
            },
            PopupAction::Restart => {
                self.open_confirm_dialog(ConfirmDialogKind::Restart);
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::PowerOff => {
                self.open_confirm_dialog(ConfirmDialogKind::PowerOff);
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::Logout => {
                self.open_confirm_dialog(ConfirmDialogKind::Logout);
                ShellClickResult {
                    consumed: true,
                    ..Default::default()
                }
            }
            PopupAction::Noop => ShellClickResult {
                consumed: true,
                ..Default::default()
            },
        }
    }

    pub fn handle_overlay_key(&mut self, sym: Keysym, ch: Option<char>) -> bool {
        if self.open_menu.is_some() && sym == keysyms::KEY_Escape.into() {
            self.open_menu = None;
            self.ui_dirty = true;
            return true;
        }
        match self.overlay {
            ActiveOverlay::None => false,
            ActiveOverlay::ControlCenter => {
                if sym == keysyms::KEY_Escape.into() {
                    if self.cc_subpanel != ControlCenterSubpanel::Main {
                        self.cc_subpanel = ControlCenterSubpanel::Main;
                    } else {
                        self.overlay = ActiveOverlay::None;
                    }
                    self.ui_dirty = true;
                    return true;
                }
                false
            }
            ActiveOverlay::NotificationCenter => {
                if sym == keysyms::KEY_Escape.into() {
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                    return true;
                }
                false
            }
            ActiveOverlay::Launcher => {
                if sym == keysyms::KEY_Escape.into() {
                    if self.launchpad_folder_open.is_some() {
                        self.launchpad_folder_open = None;
                    } else {
                        self.overlay = ActiveOverlay::None;
                        self.model.launcher_query.clear();
                    }
                } else if sym == keysyms::KEY_Left.into() && self.launchpad_page > 0 {
                    self.launchpad_page -= 1;
                } else if sym == keysyms::KEY_Right.into() {
                    let items = self.build_launchpad_items();
                    let m = LaunchpadMetrics::compute(
                        self.layout.launcher.size.w as f32,
                        self.layout.launcher.size.h as f32,
                    );
                    let total_pages = items.len().div_ceil(m.per_page).max(1);
                    if self.launchpad_page + 1 < total_pages {
                        self.launchpad_page += 1;
                    }
                } else if sym == keysyms::KEY_BackSpace.into() {
                    self.model.launcher_query.pop();
                    self.launchpad_folder_open = None;
                    self.launchpad_page = 0;
                    self.ui.reset_caret_blink();
                    self.last_launcher_caret_visible = true;
                } else if let Some(c) = ch.filter(|c| !c.is_control()) {
                    self.model.launcher_query.push(c);
                    self.launchpad_folder_open = None;
                    self.launchpad_page = 0;
                    self.ui.reset_caret_blink();
                    self.last_launcher_caret_visible = true;
                }
                self.last_launcher_hover = None;
                if self.overlay == ActiveOverlay::None {
                    self.ui_dirty = true;
                } else {
                    self.overlay_dirty = true;
                }
                true
            }
            ActiveOverlay::LockScreen => {
                if self.lock_auth_rx.is_some() {
                    return true;
                }
                if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    self.start_lock_verification();
                } else if sym == keysyms::KEY_BackSpace.into() {
                    self.auth_model.password.pop();
                    self.auth_model.error_message = None;
                    self.overlay_dirty = true;
                } else if let Some(c) = ch.filter(|c| !c.is_control()) {
                    self.auth_model.password.push(c);
                    self.auth_model.error_message = None;
                    self.overlay_dirty = true;
                }
                true
            }
            ActiveOverlay::PolkitAuth => {
                if sym == keysyms::KEY_Escape.into() {
                    self.cancel_active_polkit();
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    self.submit_active_polkit();
                } else if sym == keysyms::KEY_BackSpace.into() {
                    if let Some(p) = &mut self.polkit_prompt {
                        if !p.submitting {
                            p.password.pop();
                            p.error = None;
                        }
                    }
                    self.overlay_dirty = true;
                } else if let Some(c) = ch.filter(|c| !c.is_control()) {
                    if let Some(p) = &mut self.polkit_prompt {
                        if !p.submitting {
                            p.password.push(c);
                            p.error = None;
                        }
                    }
                    self.overlay_dirty = true;
                }
                true
            }
            ActiveOverlay::ScreenshotSelect => {
                let out_w = self.output_size.w.max(1) as f32;
                let out_h = self.output_size.h.max(1) as f32;
                if sym == keysyms::KEY_Escape.into() {
                    let cancel_cd = self
                        .screenshot_select
                        .as_mut()
                        .is_some_and(|s| s.countdown_until.take().is_some());
                    if cancel_cd {
                        self.overlay_dirty = true;
                    } else {
                        self.cancel_screenshot_select();
                    }
                } else if self
                    .screenshot_select
                    .as_ref()
                    .is_some_and(|s| s.countdown_until.is_some())
                {
                    // Ignore other keys while countdown is running.
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    let target = self.screenshot_select.as_ref().map(|sel| match sel.mode {
                        ScreenshotSelectMode::Region => (sel.active_region_rect(out_w, out_h), None),
                        ScreenshotSelectMode::Window => {
                            (sel.hovered_window_rect, sel.hovered_window_key)
                        }
                    });
                    if let Some((crop, wkey)) = target {
                        self.request_screenshot_capture(crop, wkey);
                    }
                } else if ch == Some('1') {
                    if let Some(sel) = &mut self.screenshot_select {
                        sel.mode = ScreenshotSelectMode::Region;
                        sel.drag_start = None;
                        sel.drag_current = None;
                        sel.active_handle = None;
                        self.overlay_dirty = true;
                    }
                } else if ch == Some('2') {
                    if let Some(sel) = &mut self.screenshot_select {
                        sel.mode = ScreenshotSelectMode::Window;
                        sel.drag_start = None;
                        sel.drag_current = None;
                        sel.locked_rect = None;
                        sel.active_handle = None;
                        sel.hovered_handle = None;
                        self.overlay_dirty = true;
                    }
                } else if ch == Some('3') {
                    self.request_screenshot_capture(None, None);
                } else if matches!(
                    sym.raw(),
                    keysyms::KEY_Left | keysyms::KEY_Right | keysyms::KEY_Up | keysyms::KEY_Down
                ) {
                    let (dx, dy) = match sym.raw() {
                        keysyms::KEY_Left => (-2.0, 0.0),
                        keysyms::KEY_Right => (2.0, 0.0),
                        keysyms::KEY_Up => (0.0, -2.0),
                        _ => (0.0, 2.0),
                    };
                    if let Some(sel) = &mut self.screenshot_select {
                        if sel.mode == ScreenshotSelectMode::Region
                            && sel.nudge_locked_rect(dx, dy, out_w, out_h)
                        {
                            self.overlay_dirty = true;
                        }
                    }
                }
                true
            }
            ActiveOverlay::WindowSwitcher => {
                if sym == keysyms::KEY_Escape.into() {
                    self.overlay = ActiveOverlay::None;
                    self.switcher_entries.clear();
                    self.ui_dirty = true;
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    if let Some(key) = self.take_switcher_commit() {
                        self.pending_focus_window_key = Some(key);
                    }
                } else if sym == keysyms::KEY_Left.into() || sym == keysyms::KEY_ISO_Left_Tab.into() {
                    self.step_window_switcher(true);
                } else if sym == keysyms::KEY_Right.into() || sym == keysyms::KEY_Tab.into() {
                    self.step_window_switcher(false);
                }
                true
            }
            ActiveOverlay::Overview => {
                if sym == keysyms::KEY_Escape.into() {
                    self.overlay = ActiveOverlay::None;
                    self.overview_cards.clear();
                    self.ui_dirty = true;
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    if let Some(idx) = self.overview_selected {
                        if let Some(card) = self.overview_cards.get(idx) {
                            self.pending_focus_window_key = Some(card.window_key);
                        }
                    }
                    self.overlay = ActiveOverlay::None;
                    self.overview_cards.clear();
                    self.ui_dirty = true;
                } else if !self.overview_cards.is_empty() {
                    let n = self.overview_cards.len();
                    let cur = self.overview_selected.unwrap_or(0);
                    if sym == keysyms::KEY_Left.into() || sym == keysyms::KEY_Up.into() {
                        self.overview_selected = Some((cur + n - 1) % n);
                        self.overlay_dirty = true;
                    } else if sym == keysyms::KEY_Right.into() || sym == keysyms::KEY_Down.into() {
                        self.overview_selected = Some((cur + 1) % n);
                        self.overlay_dirty = true;
                    }
                }
                true
            }
            ActiveOverlay::ClipboardHistory => {
                if sym == keysyms::KEY_Escape.into() {
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    if let Some(entry) = self.clipboard_entries.get(self.clipboard_selected) {
                        self.pending_clipboard_select = Some(entry.text.clone());
                    }
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                } else if !self.clipboard_entries.is_empty() {
                    let visible = self.clipboard_entries.len().min(8);
                    if sym == keysyms::KEY_Up.into() {
                        self.clipboard_selected = (self.clipboard_selected + visible - 1) % visible;
                        self.overlay_dirty = true;
                    } else if sym == keysyms::KEY_Down.into() {
                        self.clipboard_selected = (self.clipboard_selected + 1) % visible;
                        self.overlay_dirty = true;
                    }
                }
                true
            }
            ActiveOverlay::NotResponding => {
                if sym == keysyms::KEY_Escape.into() {
                    self.overlay = ActiveOverlay::None;
                    self.not_responding = None;
                    self.ui_dirty = true;
                }
                true
            }
            ActiveOverlay::ConfirmDialog => {
                if sym == keysyms::KEY_Escape.into() {
                    self.confirm_dialog = None;
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    if let Some(dialog) = self.confirm_dialog.take() {
                        match dialog.kind {
                            ConfirmDialogKind::Restart => {
                                self.pending_confirmed_power = Some(PowerAction::Restart);
                            }
                            ConfirmDialogKind::PowerOff => {
                                self.pending_confirmed_power = Some(PowerAction::PowerOff);
                            }
                            ConfirmDialogKind::Logout => {
                                self.pending_confirmed_logout = true;
                            }
                        }
                    }
                    self.overlay = ActiveOverlay::None;
                    self.ui_dirty = true;
                }
                true
            }
            ActiveOverlay::WifiPassword => {
                let connecting = self.wifi_password.as_ref().is_some_and(|w| w.connecting);
                if sym == keysyms::KEY_Escape.into() {
                    if !connecting {
                        self.wifi_password = None;
                        self.overlay = ActiveOverlay::None;
                        self.ui_dirty = true;
                    }
                } else if sym == keysyms::KEY_Return.into() || sym == keysyms::KEY_KP_Enter.into() {
                    self.submit_wifi_password();
                } else if !connecting {
                    if sym == keysyms::KEY_BackSpace.into() {
                        if let Some(w) = &mut self.wifi_password {
                            w.password.pop();
                            w.error = None;
                        }
                        self.ui.reset_caret_blink();
                        self.last_wifi_caret_visible = true;
                        self.overlay_dirty = true;
                    } else if let Some(c) = ch.filter(|c| !c.is_control()) {
                        if let Some(w) = &mut self.wifi_password {
                            w.password.push(c);
                            w.error = None;
                        }
                        self.ui.reset_caret_blink();
                        self.last_wifi_caret_visible = true;
                        self.overlay_dirty = true;
                    }
                }
                true
            }
            ActiveOverlay::PowerSplash => true,
        }
    }

    fn refresh_ui_buffers(&mut self, theme: &RageTheme) {
        if self.ui_dirty {
            self.topbar_dirty = true;
            self.dock_dirty = true;
            self.popup_dirty = true;
            self.overlay_dirty = true;
            self.toasts_dirty = true;
            self.ui_dirty = false;
        }
        if self.topbar_dirty {
            let (tb_buf, tb_reg) = render_topbar_buffer(
                &self.layout,
                theme,
                &mut self.fonts,
                &self.model,
                self.overlay,
                self.open_menu.as_ref(),
                self.user_avatar.as_ref(),
                self.ui.pointer_x,
                self.ui.pointer_y,
            );
            self.topbar_ui_buf = Some(tb_buf);
            self.topbar_regions = Some(tb_reg);
            self.topbar_dirty = false;
        }

        if self.dock_dirty {
            let hovered_dock_idx = if self.overlay == ActiveOverlay::None && self.open_menu.is_none() {
                self.dock_slot_at(theme, self.ui.pointer_x, self.ui.pointer_y)
                    .map(|(idx, _)| idx)
            } else {
                None
            };
            let bounce_lifts = self.compute_bounce_lifts();
            self.dock_ui_buf = Some(render_dock_buffer(
                &self.layout,
                theme,
                &mut self.fonts,
                &self.dock_slots,
                self.dock_mag_ramp,
                self.dock_mag_focus_x,
                hovered_dock_idx,
                self.dock_pressed_idx,
                &bounce_lifts,
                self.dock_hide_offset,
                self.model.dock_light_fg,
            ));
            self.dock_dirty = false;
        }

        if self.popup_dirty {
            self.popup_ui_buf = self.open_menu.as_ref().map(|menu| {
                let rect_i = Rectangle::new(
                    (menu.rect.x.round() as i32, menu.rect.y.round() as i32).into(),
                    (menu.rect.w.round() as i32, menu.rect.h.round() as i32).into(),
                );
                let is_dark = matches!(theme.mode, ThemeMode::Dark);
                if let Some(el) = &mut self.popup_elem {
                    el.resize(rect_i, None);
                    let bg = if is_dark {
                        rage_theme::Color::from_rgba8(28, 30, 36, 178)
                    } else {
                        rage_theme::Color::from_rgba8(255, 255, 255, 224)
                    };
                    let rim = if is_dark {
                        rage_theme::Color::from_rgba8(255, 255, 255, 42)
                    } else {
                        rage_theme::Color::from_rgba8(0, 0, 0, 18)
                    };
                    el.update_uniforms(vec![
                        Uniform::new("u_bg_color", bg.to_array()),
                        Uniform::new("u_border_color", rim.to_array()),
                        Uniform::new("u_radius", 20.0_f32),
                        Uniform::new("u_border_width", 1.0_f32),
                    ]);
                }
                if let Some(sh) = &mut self.popup_shadow_elem {
                    sh.resize(expand_rect(rect_i, 18, 6), None);
                    sh.update_uniforms(vec![
                        Uniform::new("u_radius", 20.0_f32),
                        Uniform::new("u_spread", 18.0_f32),
                        Uniform::new("u_opacity", if is_dark { 0.34_f32 } else { 0.14_f32 }),
                        Uniform::new("u_contact", if is_dark { 0.55_f32 } else { 0.25_f32 }),
                    ]);
                }
                render_popup_menu_buffer(menu, &self.ui, theme, &mut self.fonts, self.ui.pointer_x, self.ui.pointer_y)
            });
            self.popup_dirty = false;
        }

        let has_glass_pill = self.blur_tex.is_some() && !self.model.reduce_transparency;
        if self.overlay == ActiveOverlay::LockScreen && self.auth_model.backdrop_glass_pill != has_glass_pill {
            self.auth_model.backdrop_glass_pill = has_glass_pill;
            self.overlay_dirty = true;
        }

        if self.overlay_dirty {
            let out_w = self.output_size.w.max(1) as f32;
            let out_h = self.output_size.h.max(1) as f32;
            self.overlay_ui_buf = match self.overlay {
                ActiveOverlay::None => None,
                ActiveOverlay::WindowSwitcher => Some(render_switcher_buffer(
                    out_w,
                    out_h,
                    &self.switcher_entries,
                    self.switcher_selected,
                    self.last_switcher_hover,
                    theme,
                    &mut self.fonts,
                )),
                ActiveOverlay::Overview => Some(render_overview_buffer(
                    out_w,
                    out_h,
                    self.active_workspace,
                    &self.workspace_counts,
                    &self.overview_cards,
                    self.overview_selected,
                    self.last_overview_hover,
                    theme,
                    &mut self.fonts,
                )),
                ActiveOverlay::ClipboardHistory => Some(render_clipboard_buffer(
                    out_w,
                    out_h,
                    &self.clipboard_entries,
                    self.clipboard_selected,
                    self.last_clipboard_hover,
                    theme,
                    &mut self.fonts,
                )),
                ActiveOverlay::NotResponding => self.not_responding.as_ref().map(|nr| {
                    render_not_responding_buffer(
                        out_w,
                        out_h,
                        nr,
                        self.last_not_resp_hover,
                        theme,
                        &mut self.fonts,
                    )
                }),
                ActiveOverlay::ConfirmDialog => self.confirm_dialog.as_ref().map(|cd| {
                    render_confirm_dialog_buffer(
                        out_w,
                        out_h,
                        cd,
                        self.last_confirm_hover,
                        theme,
                        &mut self.fonts,
                    )
                }),
                ActiveOverlay::WifiPassword => self.wifi_password.as_ref().map(|wm| {
                    render_wifi_modal_buffer(
                        out_w,
                        out_h,
                        wm,
                        self.last_wifi_modal_hover,
                        self.last_wifi_caret_visible,
                        self.ui.now,
                        &self.ui,
                        theme,
                        &mut self.fonts,
                    )
                }),
                ActiveOverlay::PowerSplash => self.power_splash.as_ref().map(|ps| {
                    render_power_splash_buffer(out_w, out_h, ps, Instant::now(), &mut self.fonts)
                }),
                _ => {
                    let launchpad_items = if self.overlay == ActiveOverlay::Launcher {
                        let items = self.build_launchpad_items();
                        self.launchpad_item_count = items.len();
                        self.launchpad_folder_len = self
                            .launchpad_folder_open
                            .and_then(|fi| match items.get(fi) {
                                Some(LaunchpadItem::Folder { entries, .. }) => Some(entries.len()),
                                _ => None,
                            })
                            .unwrap_or(0);
                        items
                    } else {
                        Vec::new()
                    };
                    render_overlay_buffer(
                        self.overlay,
                        &self.layout,
                        theme,
                        &mut self.fonts,
                        &self.model,
                        self.cc_subpanel,
                        &launchpad_items,
                        self.launchpad_page,
                        self.launchpad_folder_open,
                        &mut self.auth_model,
                        self.polkit_prompt.as_ref(),
                        self.screenshot_select.as_ref(),
                        &self.notif_history,
                        &self.nc_expanded_groups,
                        self.nc_scroll_y,
                        &self.ui,
                        Instant::now(),
                    )
                }
            };
            self.overlay_dirty = false;
        }

        if self.toasts_dirty {
            self.toast_bufs.clear();
            let now = Instant::now();
            for t in &self.toasts {
                let r = self.toast_rect_of(t);
                let alpha = Self::toast_alpha_of(t);
                let timer_fraction = (t.expire_ms > 0)
                    .then(|| (1.0 - t.elapsed_ms / t.expire_ms as f32).clamp(0.0, 1.0));
                let reg = ToastHitRegions::compute(
                    r,
                    t.body_lines.len(),
                    t.actions.len(),
                    t.progress.is_some(),
                    t.thumbnail.is_some(),
                    timer_fraction.is_some(),
                );
                let hov_act = (!t.exiting)
                    .then(|| {
                        reg.action_btns
                            .iter()
                            .position(|ab| ab.contains(self.ui.pointer_x, self.ui.pointer_y))
                    })
                    .flatten();
                let hov_cls = !t.exiting && reg.close_btn.contains(self.ui.pointer_x, self.ui.pointer_y);
                let rel_time = format_relative_notif_time(t.created_at, now, &t.time_label);
                let buf = render_notification_toast(
                    &t.app_name,
                    &t.app_icon,
                    &t.desktop_entry,
                    &t.summary,
                    &t.body_lines,
                    &t.actions,
                    t.urgency,
                    t.progress,
                    t.thumbnail.as_deref(),
                    &rel_time,
                    r.w,
                    r.h,
                    t.hovered,
                    hov_act,
                    hov_cls,
                    timer_fraction,
                    alpha,
                    theme,
                    &mut self.fonts,
                );
                self.toast_bufs.push((r, alpha, buf));
            }
            self.toasts_dirty = false;
        }

        if self.osd_dirty {
            self.osd_buf = if let Some(osd) = &self.osd {
                let r = self.osd_rect();
                let buf = render_osd_capsule(osd.icon, &osd.label, osd.value, theme, &mut self.fonts);
                Some((r, buf))
            } else {
                None
            };
            self.osd_dirty = false;
        }

        if self.screenshot_preview_dirty {
            self.screenshot_preview_buf = if let Some(preview) = &self.screenshot_preview {
                let card = self.screenshot_preview_rect();
                let local_ui = UiInteraction {
                    pointer_x: self.ui.pointer_x - card.x,
                    pointer_y: self.ui.pointer_y - card.y,
                    ..UiInteraction::default()
                };
                let buf = render_screenshot_preview_card(
                    preview,
                    (card.w.round() as i32, card.h.round() as i32),
                    &local_ui,
                    theme,
                    &mut self.fonts,
                    Instant::now(),
                );
                Some((card, buf))
            } else {
                None
            };
            self.screenshot_preview_dirty = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_frosted_panel(
        &self,
        id: Id,
        area: Rectangle<i32, Logical>,
        bg_color: [f32; 4],
        border_color: [f32; 4],
        radius: f32,
        border_width: f32,
        glass_params: [f32; 4],
        lens_params: [f32; 4],
        tier: BackdropTier,
        fallback: Option<&PixelShaderElement>,
    ) -> Option<ShellRenderElement> {
        let (eff_bg, eff_glass, eff_lens) = if self.model.reduce_transparency {
            (
                [bg_color[0], bg_color[1], bg_color[2], bg_color[3].max(0.86)],
                [0.0, 0.0, 1.05, (glass_params[3] * 0.45).min(0.45)],
                [1.0, 0.0, 0.0, 0.0],
            )
        } else {
            (bg_color, glass_params, lens_params)
        };
        let pointer_local = if !self.model.reduce_transparency && eff_glass[0] > 0.5 {
            let lx = self.ui.pointer_x - area.loc.x as f32;
            let ly = self.ui.pointer_y - area.loc.y as f32;
            let pad = 28.0_f32;
            let in_zone = lx >= -pad
                && ly >= -pad
                && lx <= area.size.w as f32 + pad
                && ly <= area.size.h as f32 + pad;
            let hover_s = if in_zone { 1.0_f32 } else { 0.0 };
            let press_s = if in_zone
                && (self.dock_pressed_idx.is_some()
                    || self.ui.pressed_id.is_some()
                    || self.ui.active_slider_id.is_some())
            {
                1.0_f32
            } else {
                0.0
            };
            [lx, ly, hover_s, press_s]
        } else {
            [0.0; 4]
        };
        if let (Some(backdrops), Some(shaders)) = (&self.blur_tex, &self.shaders) {
            let tex = match tier {
                BackdropTier::Clear => &backdrops.clear,
                BackdropTier::Crisp => &backdrops.crisp,
                BackdropTier::Medium => &backdrops.medium,
                BackdropTier::Deep => &backdrops.deep,
            };
            return Some(ShellRenderElement::Frosted(BlurredGlassElement {
                id,
                commit: self.blur_commit,
                area,
                output_size: self.output_size,
                tex: tex.clone(),
                program: shaders.frosted_panel.clone(),
                bg_color: eff_bg,
                border_color,
                radius,
                border_width,
                glass_params: eff_glass,
                lens_params: eff_lens,
                pointer_local,
            }));
        }
        fallback.cloned().map(ShellRenderElement::Glass)
    }

    pub fn render_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        theme: &RageTheme,
        output_scale: f64,
    ) -> Vec<ShellRenderElement> {
        self.tick_clock();
        self.refresh_ui_buffers(theme);
        let scale = output_scale.max(0.5);
        let phys_pt = |x: f64, y: f64| Point::from((x * scale, y * scale));

        let palette = theme.palette();
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let no_border = [0.0_f32, 0.0, 0.0, 0.0];

        // Calibrated crystal glass presets: Clear (Floating Dock/Lock Pill), Regular (Panels/OSD/Toasts), Control (Popup menus)
        let dock_tint = if matches!(theme.shell.dock_style, DockStyle::Floating) {
            if is_dark { [0.12, 0.13, 0.16, 0.18] } else { [0.99, 0.99, 1.0, 0.10] }
        } else if is_dark {
            [0.15, 0.16, 0.18, 0.44]
        } else {
            [0.86, 0.88, 0.92, 0.28]
        };
        let dock_optics = if matches!(theme.shell.dock_style, DockStyle::Floating) {
            [18.0_f32, 28.0, 1.72, 1.18]
        } else {
            [4.0_f32, 6.0, 1.25, 0.5]
        };
        let dock_lens = if matches!(theme.shell.dock_style, DockStyle::Floating) {
            [1.06_f32 + 0.05 * self.dock_mag_ramp, 1.16, 1.32, 0.46 + 0.36 * self.dock_mag_ramp]
        } else {
            [1.0_f32, 1.0, 1.0, 0.0]
        };
        let cc_tint = if is_dark { [0.12, 0.13, 0.16, 0.38] } else { [0.98, 0.99, 1.0, 0.34] };
        let cc_optics = [16.0_f32, 24.0, 1.58, 1.12];
        let popup_tint = if is_dark { [0.11, 0.12, 0.15, 0.44] } else { [1.0, 1.0, 1.0, 0.72] };
        let popup_optics = [14.0_f32, 20.0, 1.52, 1.08];
        let osd_tint = if is_dark { [0.11, 0.12, 0.15, 0.42] } else { [0.96, 0.97, 0.99, 0.36] };
        let toast_tint = if is_dark { [0.13, 0.14, 0.17, 0.42] } else { [0.98, 0.99, 1.0, 0.38] };
        let panel_optics = [16.0_f32, 22.0, 1.55, 1.10];
        let panel_lens = [1.04_f32, 1.10, 1.24, 0.30];
        let topbar_tint = if is_dark { [0.14, 0.16, 0.19, 0.30] } else { [0.80, 0.84, 0.88, 0.18] };
        let flat_blur_optics = [0.0_f32, 0.0, 1.15, 0.0];
        let flat_lens = [1.0_f32, 1.0, 1.0, 0.0];

        let mut out = Vec::with_capacity(20);

        if self.overlay == ActiveOverlay::PowerSplash {
            if let Some((rect, buf)) = &self.overlay_ui_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, rect.y as f64),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            }
            return out;
        }

        if self.overlay == ActiveOverlay::LockScreen {
            if let Some((rect, buf)) = &self.overlay_ui_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, rect.y as f64),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            }
            if !self.auth_model.selecting_user && !self.model.reduce_transparency {
                let ow = self.output_size.w.max(1) as f32;
                let oh = self.output_size.h.max(1) as f32;
                let reg = rage_ui::AuthHitRegions::compute(ow, oh, &self.auth_model);
                let shake = self.auth_model.shake_offset_x(Instant::now());
                let pr = reg.password_pill;
                let pill_area = Rectangle::new(
                    ((pr.x + shake).round() as i32, pr.y.round() as i32).into(),
                    (pr.w.round() as i32, pr.h.round() as i32).into(),
                );
                if let Some(el) = self.make_frosted_panel(
                    self.lock_pill_id.clone(),
                    pill_area,
                    [0.42, 0.44, 0.48, 0.18],
                    [0.0, 0.0, 0.0, 0.20],
                    pr.h * 0.5,
                    0.75,
                    [14.0, 24.0, 1.80, 1.10],
                    [1.04, 1.12, 1.24, 0.45],
                    BackdropTier::Clear,
                    None,
                ) {
                    out.push(el);
                }
            }
            if let Some(el) = self.make_frosted_panel(
                self.lock_id.clone(),
                self.layout.fullscreen,
                [0.08, 0.09, 0.12, 0.58],
                no_border,
                0.0,
                0.0,
                [0.0, 0.0, 1.10, 0.0],
                flat_lens,
                BackdropTier::Deep,
                self.lock_elem.as_ref(),
            ) {
                out.push(el);
            }
            return out;
        }

        if self.overlay == ActiveOverlay::ScreenshotSelect {
            if let Some((rect, buf)) = &self.overlay_ui_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, rect.y as f64),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            }
        }

        // Floating Context / TopBar PopupMenu on very top
        if let (Some(menu), Some(buf)) = (&self.open_menu, &self.popup_ui_buf) {
            let menu_rect_i = Rectangle::new(
                (menu.rect.x.round() as i32, menu.rect.y.round() as i32).into(),
                (menu.rect.w.round() as i32, menu.rect.h.round() as i32).into(),
            );
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                phys_pt(menu_rect_i.loc.x as f64, menu_rect_i.loc.y as f64),
                buf,
                None,
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(ShellRenderElement::Ui(elem));
            }
            if let Some(el) = self.make_frosted_panel(
                self.popup_menu_id.clone(),
                menu_rect_i,
                popup_tint,
                no_border,
                20.0,
                0.0,
                popup_optics,
                panel_lens,
                BackdropTier::Crisp,
                self.popup_elem.as_ref(),
            ) {
                out.push(el);
            }
            if let Some(sh) = &self.popup_shadow_elem {
                out.push(ShellRenderElement::Glass(sh.clone()));
            }
        }

        // Floating OSD Capsule (foreground over translucent glass + drop shadow)
        if let Some((rect, buf)) = &self.osd_buf {
            let osd_rect_i = Rectangle::new(
                (rect.x.round() as i32, rect.y.round() as i32).into(),
                (rect.w.round() as i32, rect.h.round() as i32).into(),
            );
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                phys_pt(rect.x as f64, rect.y as f64),
                buf,
                None,
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(ShellRenderElement::Ui(elem));
            }
            if let Some(el) = self.make_frosted_panel(
                self.osd_id.clone(),
                osd_rect_i,
                osd_tint,
                no_border,
                16.0,
                0.0,
                panel_optics,
                panel_lens,
                BackdropTier::Medium,
                None,
            ) {
                out.push(el);
            }
            if let Some(sh_prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                let sh = sync_cached_shadow(
                    &mut self.osd_shadow_elem,
                    &sh_prog,
                    expand_rect(osd_rect_i, 14, 4),
                    16.0,
                    14.0,
                    if is_dark { 0.36_f32 } else { 0.24_f32 },
                    0.65_f32,
                );
                out.push(ShellRenderElement::Glass(sh));
            }
        }

        // Bottom-right Quick Screenshot Preview Card (foreground over optical glass + shadow)
        if self.overlay != ActiveOverlay::LockScreen {
            if let Some((rect, buf)) = &self.screenshot_preview_buf {
                let card_rect_i = Rectangle::new(
                    (rect.x.round() as i32, rect.y.round() as i32).into(),
                    (rect.w.round() as i32, rect.h.round() as i32).into(),
                );
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, rect.y as f64),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
                if let Some(el) = self.make_frosted_panel(
                    self.screenshot_preview_id.clone(),
                    card_rect_i,
                    toast_tint,
                    no_border,
                    14.0,
                    0.0,
                    panel_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(sh_prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.screenshot_preview_shadow_elem,
                        &sh_prog,
                        expand_rect(card_rect_i, 16, 5),
                        14.0,
                        16.0,
                        if is_dark { 0.40_f32 } else { 0.25_f32 },
                        0.72_f32,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
        }

        // Floating Notification Toasts (foreground over translucent glass + drop shadow)
        if self.overlay != ActiveOverlay::ControlCenter
            && self.overlay != ActiveOverlay::NotificationCenter
            && (self.overlay != ActiveOverlay::LockScreen || self.model.notif_lockscreen)
        {
            let sh_prog = self.shaders.as_ref().map(|s| s.drop_shadow.clone());
            if self.toast_shadow_elems.len() < self.toast_bufs.len() {
                self.toast_shadow_elems.resize_with(self.toast_bufs.len(), || None);
            }
            for idx in 0..self.toast_bufs.len() {
                let (rect, alpha, buf) = &self.toast_bufs[idx];
                let mut card_tint = toast_tint;
                card_tint[3] *= *alpha;
                let toast_rect_i = Rectangle::new(
                    (rect.x.round() as i32, rect.y.round() as i32).into(),
                    (rect.w.round() as i32, rect.h.round() as i32).into(),
                );
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, rect.y as f64),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
                let toast_id = self.toast_ids.get(idx).cloned().unwrap_or_else(Id::new);
                if let Some(el) = self.make_frosted_panel(
                    toast_id,
                    toast_rect_i,
                    card_tint,
                    no_border,
                    14.0,
                    0.0,
                    panel_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(prog) = &sh_prog {
                    let sh = sync_cached_shadow(
                        &mut self.toast_shadow_elems[idx],
                        prog,
                        expand_rect(toast_rect_i, 14, 4),
                        14.0,
                        14.0,
                        (if is_dark { 0.34_f32 } else { 0.22_f32 }) * *alpha,
                        0.65_f32,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
        }

        // TopBar UI + Adaptive Scrim / Frosted Backdrop (consistent even when overlays are open)
        if let Some(buf) = &self.topbar_ui_buf {
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                Point::from((0.0, 0.0)),
                buf,
                None,
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(ShellRenderElement::Ui(elem));
            }
        }
        if self.overlay == ActiveOverlay::None && self.topbar_scrim_buf.is_some() {
            if let Some(scrim) = &self.topbar_scrim_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((0.0, 0.0)),
                    scrim,
                    None,
                    None,
                    Some(Size::from((self.output_size.w.max(1), 96))),
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            }
        } else if !matches!(self.overlay, ActiveOverlay::Launcher | ActiveOverlay::Overview) {
            if let Some(el) = self.make_frosted_panel(
                self.topbar_id.clone(),
                self.layout.topbar,
                topbar_tint,
                palette.separator.to_array(),
                0.0,
                0.5,
                flat_blur_optics,
                flat_lens,
                BackdropTier::Crisp,
                self.topbar_elem.as_ref(),
            ) {
                out.push(el);
            }
        }

        // Dock UI (with headroom/overhang + dynamic expanding frosted glass pill + Drop Shadow)
        if !matches!(self.overlay, ActiveOverlay::Launcher | ActiveOverlay::Overview)
            && self.dock_hide_offset < (self.layout.dock.size.h as f32 + 18.0)
        {
            let hide_y = self.dock_hide_offset.round() as i32;
            if let Some(buf) = &self.dock_ui_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(
                        (self.layout.dock.loc.x - DOCK_HORIZ_OVERHANG) as f64,
                        (self.layout.dock.loc.y - DOCK_TOOLTIP_HEADROOM) as f64,
                    ),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            }
            let eff_dock = if matches!(theme.shell.dock_style, DockStyle::Floating) {
                let mag_layout = compute_dock_mag_layout(
                    &self.layout,
                    theme,
                    &self.dock_slots,
                    self.dock_mag_ramp,
                    self.dock_mag_focus_x,
                    &[],
                    self.dock_hide_offset,
                );
                let lx = mag_layout.left_expand.round() as i32;
                let rx = mag_layout.right_expand.round() as i32;
                let nx = (self.layout.dock.loc.x - lx).max(6);
                let nw = (self.layout.dock.size.w + lx + rx).min((self.output_size.w - nx - 6).max(120));
                Rectangle::new((nx, self.layout.dock.loc.y + hide_y).into(), (nw, self.layout.dock.size.h).into())
            } else {
                Rectangle::new(
                    (self.layout.dock.loc.x, self.layout.dock.loc.y + hide_y).into(),
                    self.layout.dock.size,
                )
            };
            let dock_corner_r = if matches!(theme.shell.dock_style, DockStyle::Floating) {
                ((self.layout.dock_radius * 0.76).min(eff_dock.size.h as f32 * 0.42)).max(6.0)
            } else {
                0.0
            };
            let dock_tier = if matches!(theme.shell.dock_style, DockStyle::Floating) {
                BackdropTier::Clear
            } else {
                BackdropTier::Crisp
            };
            if let Some(el) = self.make_frosted_panel(
                self.dock_id.clone(),
                eff_dock,
                dock_tint,
                no_border,
                dock_corner_r,
                0.0,
                dock_optics,
                dock_lens,
                dock_tier,
                self.dock_elem.as_ref(),
            ) {
                out.push(el);
            }
            if matches!(theme.shell.dock_style, DockStyle::Floating) && hide_y < 16 {
                if let Some(sh) = &mut self.dock_shadow_elem {
                    sh.resize(expand_rect(eff_dock, 16, 4), None);
                    out.push(ShellRenderElement::Glass(sh.clone()));
                }
            }
        }

        // Overlay (Control Center or Launchpad + Folder Glass) UI + Frosted Backdrop + Drop Shadow
        if self.overlay != ActiveOverlay::ScreenshotSelect {
            if let Some((rect, buf)) = &self.overlay_ui_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, rect.y as f64),
                    buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            }
        }
        match self.overlay {
            ActiveOverlay::None => {
                if let Some((_, snap_r)) = self.snap_preview {
                    let area = Rectangle::new(
                        (snap_r.x.round() as i32, snap_r.y.round() as i32).into(),
                        (snap_r.w.round() as i32, snap_r.h.round() as i32).into(),
                    );
                    let ac = theme.palette().accent;
                    if let Some(el) = self.make_frosted_panel(
                        self.snap_preview_id.clone(),
                        area,
                        [ac.r, ac.g, ac.b, 0.22],
                        [ac.r, ac.g, ac.b, 0.85],
                        14.0,
                        1.5,
                        [8.0, 14.0, 1.15, 0.7],
                        flat_lens,
                        BackdropTier::Crisp,
                        None,
                    ) {
                        out.push(el);
                    }
                }
            }
            ActiveOverlay::LockScreen | ActiveOverlay::ScreenshotSelect | ActiveOverlay::PowerSplash => {}
            ActiveOverlay::WindowSwitcher => {
                let sl = SwitcherLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                    self.switcher_entries.len(),
                    self.switcher_selected,
                );
                let area = Rectangle::new(
                    (sl.panel_rect.x.round() as i32, sl.panel_rect.y.round() as i32).into(),
                    (sl.panel_rect.w.round() as i32, sl.panel_rect.h.round() as i32).into(),
                );
                if let Some(el) = self.make_frosted_panel(
                    self.switcher_id.clone(),
                    area,
                    cc_tint,
                    no_border,
                    theme.geometry.overlay_radius,
                    0.0,
                    cc_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.switcher_shadow_elem,
                        &prog,
                        expand_rect(area, 20, 6),
                        theme.geometry.overlay_radius,
                        20.0,
                        0.36,
                        0.65,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
            ActiveOverlay::Overview => {
                if let Some(el) = self.make_frosted_panel(
                    self.overview_id.clone(),
                    self.layout.fullscreen,
                    [0.06, 0.08, 0.12, 0.46],
                    no_border,
                    0.0,
                    0.0,
                    flat_blur_optics,
                    flat_lens,
                    BackdropTier::Deep,
                    self.launcher_elem.as_ref(),
                ) {
                    out.push(el);
                }
            }
            ActiveOverlay::ClipboardHistory => {
                let cl = ClipboardLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                    self.clipboard_entries.len(),
                );
                let area = Rectangle::new(
                    (cl.panel_rect.x.round() as i32, cl.panel_rect.y.round() as i32).into(),
                    (cl.panel_rect.w.round() as i32, cl.panel_rect.h.round() as i32).into(),
                );
                if let Some(el) = self.make_frosted_panel(
                    self.clipboard_id.clone(),
                    area,
                    cc_tint,
                    no_border,
                    16.0,
                    0.0,
                    cc_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.clipboard_shadow_elem,
                        &prog,
                        expand_rect(area, 18, 6),
                        16.0,
                        18.0,
                        0.36,
                        0.65,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
            ActiveOverlay::NotResponding => {
                let nl = NotRespondingLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                );
                let area = Rectangle::new(
                    (nl.panel_rect.x.round() as i32, nl.panel_rect.y.round() as i32).into(),
                    (nl.panel_rect.w.round() as i32, nl.panel_rect.h.round() as i32).into(),
                );
                if let Some(el) = self.make_frosted_panel(
                    self.not_resp_id.clone(),
                    area,
                    popup_tint,
                    no_border,
                    20.0,
                    0.0,
                    panel_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.not_resp_shadow_elem,
                        &prog,
                        expand_rect(area, 20, 6),
                        20.0,
                        20.0,
                        0.42,
                        0.65,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
            ActiveOverlay::ConfirmDialog => {
                let cl = ConfirmDialogLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                );
                let area = Rectangle::new(
                    (cl.panel_rect.x.round() as i32, cl.panel_rect.y.round() as i32).into(),
                    (cl.panel_rect.w.round() as i32, cl.panel_rect.h.round() as i32).into(),
                );
                if let Some(el) = self.make_frosted_panel(
                    self.confirm_id.clone(),
                    area,
                    popup_tint,
                    no_border,
                    24.0,
                    0.0,
                    panel_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.confirm_shadow_elem,
                        &prog,
                        expand_rect(area, 22, 6),
                        24.0,
                        22.0,
                        0.44,
                        0.68,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
            ActiveOverlay::WifiPassword => {
                let wl = WifiModalLayout::compute(
                    self.output_size.w as f32,
                    self.output_size.h as f32,
                );
                let area = Rectangle::new(
                    (wl.panel_rect.x.round() as i32, wl.panel_rect.y.round() as i32).into(),
                    (wl.panel_rect.w.round() as i32, wl.panel_rect.h.round() as i32).into(),
                );
                if let Some(el) = self.make_frosted_panel(
                    self.wifi_modal_id.clone(),
                    area,
                    popup_tint,
                    no_border,
                    26.0,
                    0.0,
                    panel_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.wifi_modal_shadow_elem,
                        &prog,
                        expand_rect(area, 24, 8),
                        26.0,
                        24.0,
                        0.46,
                        0.70,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
            ActiveOverlay::ControlCenter => {
                if let Some(el) = self.make_frosted_panel(
                    self.cc_id.clone(),
                    self.layout.control_center,
                    cc_tint,
                    no_border,
                    16.0_f32,
                    0.0,
                    cc_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    self.control_center_elem.as_ref(),
                ) {
                    out.push(el);
                }
                if let Some(sh) = &self.cc_shadow_elem {
                    out.push(ShellRenderElement::Glass(sh.clone()));
                }
            }
            ActiveOverlay::PolkitAuth => {
                if let Some(el) = self.make_frosted_panel(
                    self.polkit_id.clone(),
                    self.layout.polkit_dialog,
                    popup_tint,
                    no_border,
                    22.0_f32,
                    0.0,
                    panel_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    self.polkit_elem.as_ref(),
                ) {
                    out.push(el);
                }
                if let Some(sh) = &self.polkit_shadow_elem {
                    out.push(ShellRenderElement::Glass(sh.clone()));
                }
            }
            ActiveOverlay::NotificationCenter => {
                let nc_rect = self
                    .layout
                    .notification_center_rect_for(self.model.dnd_enabled, &self.notif_history, &self.nc_expanded_groups);
                if let Some(el) = self.make_frosted_panel(
                    self.nc_id.clone(),
                    nc_rect,
                    cc_tint,
                    no_border,
                    16.0_f32,
                    0.0,
                    cc_optics,
                    panel_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(sh) = &mut self.nc_shadow_elem {
                    sh.resize(expand_rect(nc_rect, 20, 4), None);
                    sh.update_uniforms(vec![
                        Uniform::new("u_radius", 16.0_f32),
                        Uniform::new("u_spread", 20.0_f32),
                        Uniform::new("u_opacity", if is_dark { 0.36_f32 } else { 0.24_f32 }),
                        Uniform::new("u_contact", 0.65_f32),
                    ]);
                    out.push(ShellRenderElement::Glass(sh.clone()));
                }
            }
            ActiveOverlay::Launcher => {
                if let Some(folder_idx) = self.launchpad_folder_open {
                    let items = self.build_launchpad_items();
                    if let Some(LaunchpadItem::Folder { entries, .. }) = items.get(folder_idx) {
                        let lw = self.layout.launcher.size.w as f32;
                        let lh = self.layout.launcher.size.h as f32;
                        let m = LaunchpadMetrics::compute(lw, lh);
                        let fcols = m.cols.min(4).max(2);
                        let frows = entries.len().div_ceil(fcols).max(1);
                        let fw = ((fcols as f32 * 112.0 + 48.0).min(lw - 48.0)).round() as i32;
                        let fh = ((frows as f32 * 104.0 + 92.0).min(lh - 120.0)).round() as i32;
                        let fx = ((lw - fw as f32) * 0.5).round() as i32;
                        let fy = ((lh - fh as f32) * 0.5).round() as i32;
                        let folder_rect = Rectangle::new((fx, fy).into(), (fw, fh).into());
                        if let Some(el) = self.make_frosted_panel(
                            self.folder_id.clone(),
                            folder_rect,
                            [0.95, 0.97, 1.0, 0.22],
                            no_border,
                            20.0,
                            0.0,
                            [16.0, 28.0, 1.32, 1.0],
                            [1.06_f32, 1.15, 1.30, 0.12],
                            BackdropTier::Medium,
                            None,
                        ) {
                            out.push(el);
                        }
                        if let Some(prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                            let sh = sync_cached_shadow(
                                &mut self.folder_shadow_elem,
                                &prog,
                                expand_rect(folder_rect, 20, 6),
                                20.0,
                                20.0,
                                0.38,
                                0.65,
                            );
                            out.push(ShellRenderElement::Glass(sh));
                        }
                    }
                }
                if let Some(el) = self.make_frosted_panel(
                    self.launcher_id.clone(),
                    self.layout.launcher,
                    [0.06, 0.08, 0.12, 0.44],
                    no_border,
                    0.0,
                    0.0,
                    flat_blur_optics,
                    flat_lens,
                    BackdropTier::Deep,
                    self.launcher_elem.as_ref(),
                ) {
                    out.push(el);
                }
            }
        }

        out
    }

    fn dock_slot_at(&self, theme: &RageTheme, px: f32, py: f32) -> Option<(usize, &DockSlot)> {
        if self.dock_hide_offset >= 18.0 {
            return None;
        }
        let bounce_lifts = self.compute_bounce_lifts();
        let mag_layout = compute_dock_mag_layout(
            &self.layout,
            theme,
            &self.dock_slots,
            self.dock_mag_ramp,
            self.dock_mag_focus_x,
            &bounce_lifts,
            self.dock_hide_offset,
        );
        self.dock_slots.iter().enumerate().find(|(idx, s)| {
            if s.is_divider {
                return false;
            }
            let (cx, top_y, size) = mag_layout.slots[*idx];
            Rect::new(cx - size * 0.5, top_y, size, size + 16.0).contains(px, py)
        })
    }
}

fn default_pinned_apps() -> Vec<String> {
    [
        "rage-files",
        "rage-store",
        "rage-terminal",
        "rage-settings",
        "rage-editor",
        "rage-preview",
        "rage-calc",
        "rage-monitor",
        "rage-screenshot",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

fn curated_dock_meta(id: &str) -> Option<(&'static str, IconKind)> {
    match id {
        "rage-files" => Some(("Files", IconKind::Files)),
        "rage-store" => Some(("App Store", IconKind::Store)),
        "rage-terminal" => Some(("Terminal", IconKind::Terminal)),
        "rage-settings" => Some(("Settings", IconKind::Settings)),
        "rage-editor" => Some(("Text Editor", IconKind::Editor)),
        "rage-preview" => Some(("Preview", IconKind::Preview)),
        "rage-calc" => Some(("Calculator", IconKind::Calculator)),
        "rage-monitor" => Some(("System Monitor", IconKind::Monitor)),
        "rage-screenshot" => Some(("Screenshot", IconKind::Screenshot)),
        _ => None,
    }
}

fn dock_app_matches(a: &str, b: &str) -> bool {
    crate::handlers::app_ids_match(a, b)
}

pub fn dock_config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("rageos").join("dock.conf"))
}

pub fn parse_pinned_apps(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn serialize_pinned_apps(apps: &[String]) -> String {
    let mut out = String::from("# RageOS Dock pinned apps\n");
    for id in apps {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}

fn load_pinned_apps() -> Vec<String> {
    if cfg!(test) {
        return default_pinned_apps();
    }
    let Some(path) = dock_config_path() else {
        return default_pinned_apps();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return default_pinned_apps();
    };
    parse_pinned_apps(&raw)
}

fn save_pinned_apps(apps: &[String]) {
    if cfg!(test) {
        return;
    }
    let Some(path) = dock_config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, serialize_pinned_apps(apps));
}

fn dock_slot_key(slot: &DockSlot) -> Option<String> {
    match &slot.action {
        DockAction::ToggleLauncher => Some("launcher".into()),
        DockAction::LaunchOrFocus { app_id, .. } => Some(app_id.clone()),
        DockAction::OpenTrash => Some("trash".into()),
        DockAction::Divider => None,
    }
}

fn analyze_wallpaper_top_strip(img: &PremulImage, strip_h: i32) -> (bool, bool) {
    let w = img.width.max(1);
    let h = strip_h.clamp(1, img.height.max(1));
    let left_end = (w as f64 * 0.40).round() as i32;
    let right_start = (w as f64 * 0.60).round() as i32;

    let mut all_sum = 0.0_f64;
    let mut all_cnt = 0_u64;
    let mut left_sum = 0.0_f64;
    let mut left_cnt = 0_u64;
    let mut right_sum = 0.0_f64;
    let mut right_cnt = 0_u64;
    let mut detail_sum = 0.0_f64;
    let mut detail_cnt = 0_u64;

    let luma_at = |x: i32, y: i32| -> f64 {
        let idx = ((y * img.width + x) * 4) as usize;
        let Some(px) = img.data.get(idx..idx + 4) else {
            return 0.0;
        };
        0.2126 * px[2] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[0] as f64
    };

    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(4) {
            let l = luma_at(x, y);
            all_sum += l;
            all_cnt += 1;
            if x < left_end {
                left_sum += l;
                left_cnt += 1;
            } else if x >= right_start {
                right_sum += l;
                right_cnt += 1;
            }
            if x + 4 < w && y + 2 < h {
                let d = (l - luma_at(x + 4, y)).abs() + (l - luma_at(x, y + 2)).abs();
                detail_sum += d * 0.5;
                detail_cnt += 1;
            }
        }
    }

    let all_lum = if all_cnt > 0 { all_sum / all_cnt as f64 } else { 0.0 };
    let left_lum = if left_cnt > 0 { left_sum / left_cnt as f64 } else { all_lum };
    let right_lum = if right_cnt > 0 { right_sum / right_cnt as f64 } else { all_lum };
    let zone_cnt = left_cnt + right_cnt;
    let zones_lum = if zone_cnt > 0 {
        (left_sum + right_sum) / zone_cnt as f64
    } else {
        all_lum
    };
    let min_zone_lum = left_lum.min(right_lum);
    let contrast_span = (left_lum - right_lum).abs();
    let avg_detail = if detail_cnt > 0 {
        detail_sum / detail_cnt as f64
    } else {
        0.0
    };
    let light_fg = zones_lum < 155.0
        || min_zone_lum < 115.0
        || avg_detail > 12.0
        || (contrast_span > 70.0 && zones_lum < 185.0);
    (light_fg, true)
}

fn analyze_wallpaper_dock_strip(
    img: &PremulImage,
    dock_h_phys: i32,
    is_dark: bool,
    floating: bool,
    reduce_transparency: bool,
) -> bool {
    if reduce_transparency || !floating {
        return is_dark;
    }
    if is_dark {
        return true;
    }
    let w = img.width.max(1);
    let h = img.height.max(1);
    let x0 = (w / 4).clamp(0, w - 1);
    let x1 = ((3 * w) / 4).max(x0 + 1).min(w);
    let y0 = (h - dock_h_phys - 16).clamp(0, h - 1);

    let mut lum_sum = 0.0_f64;
    let mut lum_cnt = 0_u64;
    for y in (y0..h).step_by(2) {
        for x in (x0..x1).step_by(4) {
            let idx = ((y * w + x) * 4) as usize;
            if let Some(px) = img.data.get(idx..idx + 4) {
                let l = 0.2126 * px[2] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[0] as f64;
                lum_sum += l;
                lum_cnt += 1;
            }
        }
    }
    let avg_lum = if lum_cnt > 0 { lum_sum / lum_cnt as f64 } else { 255.0 };
    let effective_lum = avg_lum * 0.90 + 255.0 * 0.10;
    effective_lum < 155.0
}

fn resolve_user_avatar_path() -> Option<String> {
    if let Ok(home) = std::env::var("HOME") {
        for name in [".face", ".face.icon"] {
            let p = std::path::PathBuf::from(&home).join(name);
            if p.exists() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    resolve_asset_path("avatars", "1.jpg").map(|p| p.to_string_lossy().into_owned())
}

fn load_user_avatar_image() -> Option<PremulImage> {
    let path = resolve_user_avatar_path()?;
    load_image_file(std::path::Path::new(&path), 64, 64, true)
}

fn expand_rect(rect: Rectangle<i32, Logical>, pad: i32, offset_y: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (rect.loc.x - pad, rect.loc.y - pad + offset_y).into(),
        (rect.size.w + pad * 2, rect.size.h + pad * 2).into(),
    )
}

fn region_handle_cursor(handle: RegionHandle) -> CursorShape {
    match handle {
        RegionHandle::TopLeft | RegionHandle::BottomRight => CursorShape::ResizeNWSE,
        RegionHandle::TopRight | RegionHandle::BottomLeft => CursorShape::ResizeNESW,
        RegionHandle::Top | RegionHandle::Bottom => CursorShape::ResizeNS,
        RegionHandle::Left | RegionHandle::Right => CursorShape::ResizeEW,
        RegionHandle::Move => CursorShape::Move,
    }
}

pub fn spawn_app_command(exec: &str, wayland_socket: &str) {
    let mut parts = exec.split_whitespace();
    let Some(cmd) = parts.next() else {
        return;
    };
    let args: Vec<String> = parts.map(str::to_string).collect();
    spawn_app_with_args(cmd, &args, wayland_socket);
}

/// Spawns a desktop application passing explicit argument vector (preserving spaces in file paths).
pub fn spawn_app_with_args(cmd: &str, args: &[String], wayland_socket: &str) {
    let mut command = Command::new(cmd);
    command.args(args).env("WAYLAND_DISPLAY", wayland_socket);
    rage_sys::scheduler::configure_child_normal_priority(&mut command);
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => {
            tracing::warn!(%cmd, ?args, ?err, "Failed to launch application from shell");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_topbar_and_dynamic_floating_dock_geometry() {
        let mut theme = RageTheme::default();
        let layout = ShellLayout::compute(&theme, Size::from((1280, 800)), 6);
        assert_eq!(layout.topbar.size.h, theme.shell.topbar_height);
        assert_eq!(layout.dock.size.h, theme.shell.dock_height);
        // 6 icons (54px) + 4 gaps (16px) + divider (24px) + 2*padding (32px) = 444px
        assert_eq!(layout.dock.size.w, 444);
        assert_eq!(layout.dock.loc.x, (1280 - 444) / 2);
        assert_eq!(layout.dock_radius, theme.geometry.dock_radius);

        theme.shell.dock_style = DockStyle::FullPanel;
        let full = ShellLayout::compute(&theme, Size::from((1280, 800)), 6);
        assert_eq!(full.dock.size.w, 1280);
        assert_eq!(full.dock.loc.x, 0);
        assert_eq!(full.dock_radius, 0.0);
    }

    #[test]
    fn toggles_control_center_and_dark_mode_on_clicks() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Click Control Center icon in TopBar -> opens Control Center
        let top_reg = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        let top_click = shell.handle_pointer_press(
            top_reg.cc_icon.x + top_reg.cc_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(top_click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::ControlCenter);

        // Click Dark Mode tile inside Control Center 2x3 grid
        let reg = ControlCenterRegions::compute(&shell.layout);
        let tile_x = shell.layout.control_center.loc.x as f32 + reg.dark_mode.x + 20.0;
        let tile_y = shell.layout.control_center.loc.y as f32 + reg.dark_mode.y + 20.0;
        let cc_click = shell.handle_pointer_press(tile_x, tile_y, false, &mut theme);
        assert!(cc_click.consumed);
        assert!(cc_click.theme_changed);
        assert_eq!(theme.mode, ThemeMode::Dark);
    }

    #[test]
    fn dock_magnification_raises_cosine_bell_around_cursor() {
        let theme = RageTheme::default();
        let shell = ShellState::new(&theme);
        let first_x = shell.dock_slots[0].rect.x + 27.0 - shell.layout.dock.loc.x as f32;
        let mags = dock_slot_magnification(
            &shell.dock_slots,
            shell.layout.dock.loc.x as f32,
            54.0,
            16.0,
            1.0,
            first_x,
        );
        assert!(mags[0].1 > 1.20);
        assert!(mags[0].1 > mags[1].1);
        assert!(mags[1].1 > mags[2].1);
    }

    #[test]
    fn dock_divider_stays_centered_between_neighbors_during_magnification() {
        let theme = RageTheme::default();
        let shell = ShellState::new(&theme);
        let div_idx = shell
            .dock_slots
            .iter()
            .position(|s| s.is_divider)
            .expect("dock should contain a divider");
        assert!(div_idx > 1 && div_idx + 1 < shell.dock_slots.len());

        let dock_x = shell.layout.dock.loc.x as f32;
        let test_cases = [
            (0usize, 0.0f32),
            (0usize, 1.0f32),
            (div_idx - 2, 1.0f32),
            (div_idx - 1, 1.0f32),
            (div_idx + 1, 1.0f32),
        ];

        for (focus_idx, ramp) in test_cases {
            let slot = &shell.dock_slots[focus_idx];
            let focus_x = (slot.rect.x - dock_x) + slot.rect.w * 0.5;
            let layout = compute_dock_mag_layout(
                &shell.layout,
                &theme,
                &shell.dock_slots,
                ramp,
                focus_x,
                &[],
                0.0,
            );
            let (prev_cx, _, prev_sz) = layout.slots[div_idx - 1];
            let (div_cx, _, _) = layout.slots[div_idx];
            let (next_cx, _, next_sz) = layout.slots[div_idx + 1];

            let left_gap = div_cx - (prev_cx + prev_sz * 0.5);
            let right_gap = (next_cx - next_sz * 0.5) - div_cx;
            assert!(
                left_gap > 4.0 && right_gap > 4.0,
                "divider collapsed toward neighbor (focus={focus_idx}, ramp={ramp}): left_gap={left_gap}, right_gap={right_gap}"
            );
            assert!(
                (left_gap - right_gap).abs() < 0.01,
                "divider off-center (focus={focus_idx}, ramp={ramp}): left_gap={left_gap}, right_gap={right_gap}"
            );
        }
    }

    #[test]
    fn dock_magnify_disabled_keeps_target_zero_on_hover() {
        let mut theme = RageTheme::default();
        theme.shell.dock_magnify = false;
        let mut shell = ShellState::new(&theme);
        assert!(!shell.dock_magnify);
        let slot = &shell.dock_slots[1];
        shell.handle_pointer_motion(
            slot.rect.x + slot.rect.w * 0.5,
            slot.rect.y + slot.rect.h * 0.5,
            &theme,
            false,
        );
        assert_eq!(shell.dock_mag_target, 0.0);
    }

    #[test]
    fn dock_pinned_apps_roundtrip_and_dual_divider_for_unpinned_running() {
        let sample = ["rage-files".to_string(), "org.example.App".to_string()];
        let encoded = serialize_pinned_apps(&sample);
        assert_eq!(parse_pinned_apps(&encoded), sample);

        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        assert_eq!(shell.dock_slots.iter().filter(|s| s.is_divider).count(), 1);

        shell.rebuild_dock_slots(&theme, &["firefox".to_string()]);
        assert_eq!(shell.dock_slots.iter().filter(|s| s.is_divider).count(), 2);

        shell.toggle_pin_app("firefox", &theme);
        assert!(shell.is_app_pinned("firefox"));
        assert_eq!(shell.dock_slots.iter().filter(|s| s.is_divider).count(), 1);
    }

    #[test]
    fn dock_autohide_respects_grace_dwell_and_edge_reveal() {
        let mut theme = RageTheme::default();
        theme.shell.dock_auto_hide = true;
        let mut shell = ShellState::new(&theme);
        shell.dock_last_tick = Instant::now() - Duration::from_millis(16);
        shell.handle_pointer_motion(400.0, 120.0, &theme, false);
        assert!(shell.dock_leave_at.is_some());

        // Within 260ms grace dwell, Dock does not immediately slide away
        shell.tick_animations();
        assert_eq!(shell.dock_hide_offset, 0.0);

        // After dwell expires, Dock begins hiding smoothly
        shell.dock_leave_at = Some(Instant::now() - Duration::from_millis(300));
        shell.dock_last_tick = Instant::now() - Duration::from_millis(20);
        shell.tick_animations();
        assert!(shell.dock_hide_offset > 0.0);

        // Moving pointer to bottom 2px edge reveals Dock cleanly
        shell.dock_hide_offset = 80.0;
        shell.handle_pointer_motion(400.0, (shell.output_size.h - 1) as f32, &theme, false);
        shell.dock_last_tick = Instant::now() - Duration::from_millis(20);
        shell.tick_animations();
        assert!(shell.dock_hide_offset < 80.0);
    }

    #[test]
    fn dock_launch_bounce_only_triggers_for_unrunning_apps_and_stops_on_map() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        let slot = shell.dock_slots[1].clone();
        let cx = slot.rect.x + slot.rect.w * 0.5;
        let cy = slot.rect.y + slot.rect.h * 0.5;

        let click = shell.handle_pointer_press(cx, cy, false, &mut theme);
        assert_eq!(click.dock_click_app_id.as_deref(), Some("rage-files"));
        assert!(shell.dock_bounces.get("rage-files").is_some_and(|b| b.launching));

        // When window maps, rebuild stops launch flag cleanly to finish current hop
        shell.rebuild_dock_slots(&theme, &["rage-files".to_string()]);
        assert!(shell.dock_bounces.get("rage-files").is_some_and(|b| !b.launching));

        // Clicking an already-running app does not re-trigger launch bounce
        shell.dock_bounces.clear();
        let click2 = shell.handle_pointer_press(cx, cy, false, &mut theme);
        assert_eq!(click2.dock_click_app_id.as_deref(), Some("rage-files"));
        assert!(!shell.dock_bounces.contains_key("rage-files"));
    }

    #[test]
    fn polkit_prompt_handles_password_typing_submit_and_escape_cancel() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.open_polkit_prompt(
            "ck-1".into(),
            "anc".into(),
            "org.freedesktop.policykit.exec".into(),
            "Authentication is needed to run a privileged command".into(),
        );
        assert_eq!(shell.overlay, ActiveOverlay::PolkitAuth);

        assert!(shell.handle_overlay_key(keysyms::KEY_a.into(), Some('s')));
        assert!(shell.handle_overlay_key(keysyms::KEY_b.into(), Some('e')));
        assert!(shell.handle_overlay_key(keysyms::KEY_c.into(), Some('c')));
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), None));
        assert_eq!(
            shell.take_polkit_submit(),
            Some(("ck-1".into(), "sec".into()))
        );

        // Wrong password clears entry and exposes retry error without closing dialog
        assert!(!shell.complete_polkit_auth("ck-1", false));
        assert_eq!(shell.overlay, ActiveOverlay::PolkitAuth);
        let p = shell.polkit_prompt.as_ref().unwrap();
        assert!(p.password.is_empty());
        assert!(p.error.is_some());

        // Escape cancels prompt cleanly
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert_eq!(shell.take_polkit_cancel(), Some("ck-1".into()));
    }

    #[test]
    fn topbar_respects_visibility_flags_and_12h_clock() {
        let mut theme = RageTheme::default();
        theme.prefs.show_battery = false;
        theme.prefs.show_wifi = false;
        theme.prefs.show_search = false;
        theme.prefs.clock_24h = false;

        let shell = ShellState::new(&theme);
        assert!(!shell.model.show_battery);
        assert!(!shell.model.show_wifi);
        assert!(!shell.model.show_search);
        assert!(!shell.model.clock_24h);
        assert!(
            shell.model.clock_text.ends_with(" AM") || shell.model.clock_text.ends_with(" PM"),
            "expected 12h clock suffix, got {}",
            shell.model.clock_text
        );

        let mut fonts = FontCache::new();
        let reg = crate::shell_ui::TopBarRegions::compute(&shell.layout, &mut fonts, &shell.model);
        assert_eq!(reg.batt_icon.w, 0.0);
        assert_eq!(reg.wifi_icon.w, 0.0);
        assert_eq!(reg.search_icon.w, 0.0);
        assert!(reg.cc_icon.w > 0.0);
    }

    #[test]
    fn notification_history_dnd_and_center_actions() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Under DND, notification still enters history for Notification Center without popping a toast
        shell.model.dnd_enabled = true;
        shell.push_notification(
            11,
            "rage-files".into(),
            "Copy Complete".into(),
            "3 files copied".into(),
            vec!["open".into(), "Open".into()],
        );
        assert!(shell.toasts.is_empty());
        assert_eq!(shell.notif_history.len(), 1);
        assert_eq!(shell.model.notif_unread_count, 1);

        // Normal notification shows a toast with clickable action button
        shell.model.dnd_enabled = false;
        shell.push_notification(
            12,
            "rage-updater".into(),
            "Updates Ready".into(),
            "4 packages available".into(),
            vec!["view".into(), "View".into()],
        );
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.notif_history.len(), 2);

        let r = shell.toast_rect(0);
        let t0 = &shell.toasts[0];
        let toast_reg = ToastHitRegions::compute(
            r,
            t0.body_lines.len(),
            t0.actions.len(),
            t0.progress.is_some(),
            t0.thumbnail.is_some(),
            t0.expire_ms > 0,
        );
        let ab = toast_reg.action_btns.first().copied().expect("toast action hitbox");
        let click = shell.handle_pointer_press(ab.x + 8.0, ab.y + 8.0, false, &mut theme);
        assert!(click.consumed);
        assert!(!shell.toasts.iter().any(|t| !t.exiting));
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::InvokeAction {
                id: 12,
                action_key: "view".into()
            }]
        );

        // Open Notification Center via TopBar Clock and clear remaining history
        let mut fonts = FontCache::new();
        let tb = TopBarRegions::compute(&shell.layout, &mut fonts, &shell.model);
        shell.handle_pointer_press(tb.clock_btn.x + 6.0, tb.clock_btn.y + 8.0, false, &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::NotificationCenter);

        let nc = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        let cx = shell.layout.notification_center.loc.x as f32 + nc.clear_btn.x + 6.0;
        let cy = shell.layout.notification_center.loc.y as f32 + nc.clear_btn.y + 6.0;
        shell.handle_pointer_press(cx, cy, false, &mut theme);
        assert!(shell.notif_history.is_empty());
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 11, reason: 2 }]
        );
    }

    #[test]
    fn critical_urgency_bypasses_dnd_and_persists() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.dnd_enabled = true;
        shell.push_notification_record(NotificationRecord {
            id: 21,
            app_name: "System".into(),
            summary: "Critical Battery".into(),
            body: "3% remaining".into(),
            urgency: 2,
            expire_timeout: 5000,
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.toasts[0].expire_ms, 0);

        // Simulated aging beyond normal 5s should NOT expire a critical banner.
        shell.toasts[0].last_tick = Instant::now() - Duration::from_secs(10);
        shell.tick_animations();
        assert_eq!(shell.toasts.len(), 1);
        assert!(!shell.toasts[0].exiting);
    }

    #[test]
    fn hover_pauses_expiry_and_transient_emits_expired_dismiss() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.push_notification_record(NotificationRecord {
            id: 31,
            app_name: "Volume".into(),
            summary: "Transient".into(),
            body: "Muted".into(),
            transient: true,
            expire_timeout: 2000,
            ..NotificationRecord::default()
        });
        assert!(shell.notif_history.is_empty());
        assert_eq!(shell.toasts.len(), 1);

        // Hover over toast -> pointer motion sets hovered and tick does not advance elapsed_ms.
        let r = shell.toast_rect(0);
        shell.handle_pointer_motion(r.x + 20.0, r.y + 20.0, &theme, false);
        assert!(shell.toasts[0].hovered);
        shell.toasts[0].last_tick = Instant::now() - Duration::from_secs(4);
        shell.tick_animations();
        assert_eq!(shell.toasts.len(), 1);
        assert!(!shell.toasts[0].exiting);

        // Leave toast -> elapsed_ms accumulates past expire_ms -> begins exit animation & queues Dismiss(reason=1).
        shell.handle_pointer_motion(10.0, 10.0, &theme, false);
        assert!(!shell.toasts[0].hovered);
        shell.toasts[0].elapsed_ms = 2100.0;
        shell.toasts[0].last_tick = Instant::now() - Duration::from_millis(50);
        shell.tick_animations();
        assert!(shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 31, reason: 1 }]
        );
        // Advancing slide-out animation removes the expired toast cleanly.
        for _ in 0..40 {
            if shell.toasts.is_empty() {
                break;
            }
            shell.toasts[0].last_tick = Instant::now() - Duration::from_millis(32);
            shell.tick_animations();
        }
        assert!(shell.toasts.is_empty());
    }

    #[test]
    fn multi_action_default_resident_and_focus_fallback() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.push_notification_record(NotificationRecord {
            id: 41,
            app_name: "rage-files".into(),
            desktop_entry: "org.rageos.Files.desktop".into(),
            summary: "Archive".into(),
            body: "Done".into(),
            resident: true,
            actions: vec![
                "default".into(),
                "".into(),
                "open".into(),
                "Open".into(),
                "reveal".into(),
                "Show".into(),
                "copy".into(),
                "Copy".into(),
                "ignored".into(),
                "Extra".into(),
            ],
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts[0].actions.len(), 3);
        assert_eq!(shell.toasts[0].default_action.as_deref(), Some("default"));

        let r = shell.toast_rect(0);
        let t0 = &shell.toasts[0];
        let reg = ToastHitRegions::compute(
            r,
            t0.body_lines.len(),
            t0.actions.len(),
            t0.progress.is_some(),
            t0.thumbnail.is_some(),
            t0.expire_ms > 0,
        );
        // Click 2nd pill ("reveal") -> resident keeps toast & history intact.
        let click2 = shell.handle_pointer_press(
            reg.action_btns[1].x + 6.0,
            reg.action_btns[1].y + 6.0,
            false,
            &mut theme,
        );
        assert!(click2.consumed);
        assert!(!shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::InvokeAction {
                id: 41,
                action_key: "reveal".into()
            }]
        );

        // Click card body -> fires default action while resident still holds banner.
        let click_body = shell.handle_pointer_press(r.x + 24.0, r.y + 24.0, false, &mut theme);
        assert!(click_body.consumed);
        assert!(!shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::InvokeAction {
                id: 41,
                action_key: "default".into()
            }]
        );

        // Click close button -> starts exit animation and sends Dismiss(reason=2).
        let click_close = shell.handle_pointer_press(
            reg.close_btn.x + 4.0,
            reg.close_btn.y + 4.0,
            false,
            &mut theme,
        );
        assert!(click_close.consumed);
        assert!(shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 41, reason: 2 }]
        );

        // Notification without default action focuses desktop_entry app on body click.
        shell.push_notification_record(NotificationRecord {
            id: 42,
            app_name: "Files".into(),
            desktop_entry: "org.rageos.Files.desktop".into(),
            summary: "Copy".into(),
            body: "Finished".into(),
            ..NotificationRecord::default()
        });
        let r2 = shell.toast_rect(shell.toasts.len() - 1);
        let click_focus = shell.handle_pointer_press(r2.x + 20.0, r2.y + 20.0, false, &mut theme);
        assert_eq!(click_focus.focus_app_id.as_deref(), Some("org.rageos.Files"));
    }

    #[test]
    fn wrap_notification_body_wraps_and_elides_cleanly() {
        let mut fonts = FontCache::new();
        let text = "Extracted twelve archive entries cleanly into Documents folder\nReady to inspect next batch of files";
        let lines = crate::shell_ui::wrap_notification_body(&mut fonts, text, 190.0, 12.0, 2);
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].is_empty());
        assert!(lines[1].ends_with("..."));
    }

    #[test]
    fn notification_card_height_grows_for_multiline_progress_and_actions() {
        let mut fonts = FontCache::new();
        let (_, compact_h) = compute_notification_body_and_height(
            &mut fonts,
            TOAST_WIDTH,
            "Short msg",
            0,
            false,
            false,
            2,
            true,
        );
        let (wrapped, rich_h) = compute_notification_body_and_height(
            &mut fonts,
            TOAST_WIDTH,
            "Long transfer message that definitely wraps across two visible lines in toast",
            2,
            true,
            true,
            2,
            true,
        );
        assert_eq!(wrapped.len(), 2);
        assert!(rich_h > compact_h + 30.0, "compact={compact_h}, rich={rich_h}");
    }

    #[test]
    fn toast_animations_slide_in_reflow_and_slide_out_on_rmb_dismiss() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.push_notification_record(NotificationRecord {
            id: 101,
            app_name: "Files".into(),
            summary: "First".into(),
            body: "Done".into(),
            ..NotificationRecord::default()
        });
        shell.push_notification_record(NotificationRecord {
            id: 102,
            app_name: "Files".into(),
            summary: "Second".into(),
            body: "Downloading update package\nSecond line of text".into(),
            actions: vec!["open".into(), "Open".into()],
            ..NotificationRecord::default()
        });
        assert!(shell.toasts[0].anim_x > 100.0);
        // Settle slide-in animation.
        for _ in 0..40 {
            for t in &mut shell.toasts {
                t.last_tick = Instant::now() - Duration::from_millis(24);
            }
            if !shell.tick_animations() {
                break;
            }
        }
        assert!(shell.toasts.iter().all(|t| t.anim_x.abs() < 1.0));
        let second_y_before = shell.toasts[1].anim_y;
        assert!(second_y_before > shell.toasts[0].anim_y + 60.0);

        // Right-click first toast triggers smooth slide-out and emits Dismiss(reason=2).
        let r0 = shell.toast_rect(0);
        let rmb = shell.handle_pointer_press(r0.x + 20.0, r0.y + 20.0, true, &mut theme);
        assert!(rmb.consumed);
        assert!(shell.toasts[0].exiting);
        assert_eq!(
            shell.take_notif_actions(),
            vec![NotifShellCommand::Dismiss { id: 101, reason: 2 }]
        );

        // Advancing ticks removes exited card and smoothly reflows second card upward to y0.
        for _ in 0..50 {
            for t in &mut shell.toasts {
                t.last_tick = Instant::now() - Duration::from_millis(24);
            }
            shell.tick_animations();
        }
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.toasts[0].id, 102);
        assert!(shell.toasts[0].anim_y < second_y_before - 40.0);
    }

    #[test]
    fn notification_center_grouping_expand_collapse_and_scrolling() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        for (id, app, sum) in [
            (201, "Files", "Copy 1"),
            (202, "Files", "Copy 2"),
            (203, "Files", "Copy 3"),
            (204, "Store", "Update 1"),
            (205, "Store", "Update 2"),
            (206, "System", "Low Disk"),
            (207, "Monitor", "High CPU"),
            (208, "Terminal", "Build Finished"),
        ] {
            shell.push_notification_record(NotificationRecord {
                id,
                app_name: app.into(),
                summary: sum.into(),
                body: "Details line for scrollable Notification Center testing".into(),
                ..NotificationRecord::default()
            });
        }
        shell.overlay = ActiveOverlay::NotificationCenter;
        let reg0 = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        // 5 distinct apps -> 2 collapsed stacks + 3 single cards
        assert_eq!(reg0.entries.len(), 5);
        assert!(matches!(
            reg0.entries.iter().find(|e| matches!(e, NcRegionEntry::CollapsedStack { app_key, .. } if app_key == "files")),
            Some(NcRegionEntry::CollapsedStack { indices, .. }) if indices.len() == 3
        ));

        // Clicking collapsed Files stack expands it into GroupHeader + 3 Single items
        let nc_rect = shell.layout.notification_center_rect_for(
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
        );
        let files_card = reg0
            .entries
            .iter()
            .find_map(|e| match e {
                NcRegionEntry::CollapsedStack { app_key, card, .. } if app_key == "files" => Some(*card),
                _ => None,
            })
            .unwrap();
        let expand_click = shell.handle_pointer_press(
            nc_rect.loc.x as f32 + files_card.x + 24.0,
            nc_rect.loc.y as f32 + files_card.y + 24.0,
            false,
            &mut theme,
        );
        assert!(expand_click.consumed);
        assert!(shell.nc_expanded_groups.contains("files"));

        // Expanded list exceeds NC viewport height and scrolls cleanly on wheel events
        assert!(shell.handle_pointer_axis(16.0));
        assert!(shell.nc_scroll_y > 0.0);

        // Scroll back to top and click Clear on Files GroupHeader to dismiss all 3 Files items
        shell.nc_scroll_y = 0.0;
        let reg1 = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        let clear_files_btn = reg1
            .entries
            .iter()
            .find_map(|e| match e {
                NcRegionEntry::GroupHeader { app_key, clear_btn, .. } if app_key == "files" => {
                    Some(*clear_btn)
                }
                _ => None,
            })
            .unwrap();
        let nc_rect1 = shell.layout.notification_center_rect_for(
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
        );
        shell.handle_pointer_press(
            nc_rect1.loc.x as f32 + clear_files_btn.x + 8.0,
            nc_rect1.loc.y as f32 + clear_files_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert_eq!(shell.notif_history.len(), 5);
        assert_eq!(shell.take_notif_actions().len(), 3);
    }

    #[test]
    fn notification_center_dnd_toggle_and_lockscreen_privacy_and_muted_app() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.overlay = ActiveOverlay::NotificationCenter;
        let nc_rect = shell.layout.notification_center_rect_for(
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
        );
        let reg = NotificationCenterRegions::compute(
            &shell.layout,
            shell.model.dnd_enabled,
            &shell.notif_history,
            &shell.nc_expanded_groups,
            shell.nc_scroll_y,
        );
        let dnd_click = shell.handle_pointer_press(
            nc_rect.loc.x as f32 + reg.dnd_btn.x + 8.0,
            nc_rect.loc.y as f32 + reg.dnd_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert_eq!(dnd_click.dnd_changed, Some(true));
        assert!(shell.model.dnd_enabled);
        shell.model.dnd_enabled = false;
        shell.overlay = ActiveOverlay::None;

        // Per-app mute silences normal banners while preserving Critical & history
        shell.muted_notif_apps = vec!["store".into()];
        shell.push_notification_record(NotificationRecord {
            id: 301,
            app_name: "Software Store".into(),
            desktop_entry: "org.rageos.Store".into(),
            summary: "Promo".into(),
            body: "Muted banner".into(),
            ..NotificationRecord::default()
        });
        assert!(shell.toasts.is_empty());
        assert_eq!(shell.notif_history.len(), 1);

        shell.push_notification_record(NotificationRecord {
            id: 302,
            app_name: "Software Store".into(),
            desktop_entry: "org.rageos.Store".into(),
            summary: "Security Patch".into(),
            body: "Important fix".into(),
            urgency: 2,
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts.len(), 1);
        shell.toasts.clear();

        // LockScreen mode 1 (Private) redacts toast content while keeping full history intact
        shell.muted_notif_apps.clear();
        shell.overlay = ActiveOverlay::LockScreen;
        shell.model.notif_lockscreen = true;
        shell.model.notif_lockscreen_mode = 1;
        shell.push_notification_record(NotificationRecord {
            id: 303,
            app_name: "Mail".into(),
            summary: "Private Message".into(),
            body: "Secret code 4910".into(),
            actions: vec!["reply".into(), "Reply".into()],
            progress: 50,
            ..NotificationRecord::default()
        });
        assert_eq!(shell.toasts.len(), 1);
        assert_eq!(shell.toasts[0].summary, "Notification");
        assert_eq!(shell.toasts[0].body, "Unlock to view notification");
        assert!(shell.toasts[0].actions.is_empty());
        assert!(shell.toasts[0].progress.is_none());
        assert_eq!(shell.notif_history[0].summary, "Private Message");
    }

    #[test]
    fn notification_sound_honors_suppress_hint_low_urgency_and_app_rules() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.notif_sound = true;
        shell.model.dnd_enabled = false;

        // Regular normal notification plays system chime
        assert!(shell.should_play_notification_sound("org.rageos.Files", "Files", 1, false, true));
        // Updated existing toast does not double-chime
        assert!(!shell.should_play_notification_sound("org.rageos.Files", "Files", 1, false, false));
        // App passing FreeDesktop suppress-sound hint silences server chime
        assert!(!shell.should_play_notification_sound("org.example.Chat", "Chat", 1, true, true));
        // Low-urgency notifications remain silent
        assert!(!shell.should_play_notification_sound("org.rageos.Files", "Files", 0, false, true));
        // App listed in silent_notif_apps suppresses server chime even without hint
        shell.silent_notif_apps = vec!["web-browser".into(), "chatclient".into()];
        assert!(!shell.should_play_notification_sound("web-browser", "Web Browser", 1, false, true));
        assert!(!shell.should_play_notification_sound("", "Chat Client", 1, false, true));
    }

    #[test]
    fn screenshot_region_drag_commits_crop_and_uses_crosshair_cursor() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_select(
            ScreenshotSelectMode::Region,
            "region-test.png".into(),
            false,
        );
        assert_eq!(shell.overlay, ActiveOverlay::ScreenshotSelect);

        assert!(shell.handle_pointer_motion(120.0, 180.0, &theme, false));
        assert_eq!(
            shell.effective_cursor_shape(&theme, &CursorImageStatus::default_named(), false),
            Some(CursorShape::Crosshair)
        );

        let press = shell.handle_pointer_press_masked(120.0, 180.0, false, &mut theme, false);
        assert!(press.consumed);
        assert!(shell.handle_pointer_motion(420.0, 380.0, &theme, false));
        shell.handle_pointer_release(&mut theme);

        // Release locks an adjustable selection box with 8 handles instead of immediately closing.
        assert_eq!(shell.overlay, ActiveOverlay::ScreenshotSelect);
        let locked = shell
            .screenshot_select
            .as_ref()
            .and_then(|s| s.locked_rect)
            .expect("release should lock adjustable region");
        assert_eq!(locked, Rect::new(120.0, 180.0, 300.0, 200.0));

        // Hover bottom-right handle -> ResizeNWSE cursor, drag +50x+30, nudge right +2px.
        assert!(shell.handle_pointer_motion(420.0, 380.0, &theme, false));
        assert_eq!(
            shell.effective_cursor_shape(&theme, &CursorImageStatus::default_named(), false),
            Some(CursorShape::ResizeNWSE)
        );
        shell.handle_pointer_press_masked(420.0, 380.0, false, &mut theme, false);
        shell.handle_pointer_motion(470.0, 410.0, &theme, false);
        shell.handle_pointer_release(&mut theme);
        assert!(shell.handle_overlay_key(keysyms::KEY_Right.into(), None));

        // Enter commits final adjusted crop.
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::None);
        let done = shell
            .take_completed_screenshot()
            .expect("Enter should commit adjusted region");
        assert_eq!(done.path, "region-test.png");
        assert!(!done.include_pointer);
        assert_eq!(done.crop, Some(Rect::new(122.0, 180.0, 350.0, 230.0)));
    }

    #[test]
    fn screenshot_select_hud_buttons_and_preview_card_actions_work() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_select(
            ScreenshotSelectMode::Region,
            "hud-test.png".into(),
            false,
        );
        let wf = shell.output_size.w as f32;
        let hf = shell.output_size.h as f32;
        let tb = ScreenshotToolbarRegions::compute(wf, hf);

        // Toggle save target button (FileAndClipboard -> ClipboardOnly) & pointer toggle.
        let p1 = shell.handle_pointer_press_masked(
            tb.target_btn.x + 6.0,
            tb.target_btn.y + 6.0,
            false,
            &mut theme,
            false,
        );
        assert!(p1.consumed);
        let p2 = shell.handle_pointer_press_masked(
            tb.pointer_btn.x + 6.0,
            tb.pointer_btn.y + 6.0,
            false,
            &mut theme,
            false,
        );
        assert!(p2.consumed);
        let sel = shell.screenshot_select.as_ref().unwrap();
        assert_eq!(sel.save_target, ScreenshotSaveTarget::ClipboardOnly);
        assert!(sel.include_pointer);

        // Fullscreen button commits immediately when delay == 0.
        shell.handle_pointer_press_masked(
            tb.fullscreen_btn.x + 6.0,
            tb.fullscreen_btn.y + 6.0,
            false,
            &mut theme,
            false,
        );
        let done = shell.take_completed_screenshot().expect("fullscreen capture");
        assert_eq!(done.crop, None);
        assert_eq!(done.save_target, ScreenshotSaveTarget::ClipboardOnly);
        assert!(done.include_pointer);

        // Open Quick Screenshot Preview Card and click Edit -> launches `--edit <path>`.
        let shot_path = std::env::temp_dir().join("rage_shot_preview_test.png");
        shell.show_screenshot_preview(shot_path.clone(), true);
        let card = shell.screenshot_preview_rect();
        let reg = ScreenshotPreviewRegions::compute(card);
        let click = shell.handle_pointer_press_masked(
            reg.edit_btn.x + 6.0,
            reg.edit_btn.y + 6.0,
            false,
            &mut theme,
            false,
        );
        assert!(click.consumed);
        assert_eq!(
            click.launch_args,
            Some((
                "rage-screenshot".into(),
                vec!["--edit".into(), shot_path.to_string_lossy().into_owned()],
            ))
        );
    }

    #[test]
    fn screenshot_select_escape_and_right_click_cancel_cleanly() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.begin_screenshot_select(
            ScreenshotSelectMode::Region,
            "/tmp/cancel.png".into(),
            true,
        );
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert!(shell.take_screenshot_cancelled());
        assert!(shell.take_completed_screenshot().is_none());

        shell.begin_screenshot_select(
            ScreenshotSelectMode::Window,
            "/tmp/cancel2.png".into(),
            true,
        );
        let rc = shell.handle_pointer_press_masked(300.0, 300.0, true, &mut theme, false);
        assert!(rc.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert!(shell.take_screenshot_cancelled());
    }

    #[test]
    fn sync_dock_running_apps_skips_rebuild_when_unchanged() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        let running = vec!["org.rageos.Terminal".to_string()];
        assert!(shell.sync_dock_running_apps(&theme, &running));
        shell.ui_dirty = false;
        shell.dock_dirty = false;
        shell.topbar_dirty = false;

        // Calling again with identical running app IDs must not rebuild or dirty any buffer
        assert!(!shell.sync_dock_running_apps(&theme, &running));
        assert!(!shell.ui_dirty);
        assert!(!shell.dock_dirty);
        assert!(!shell.topbar_dirty);

        // Changing focused app name updates only TopBar, not ui_dirty
        assert!(shell.set_focused_app_info("Terminal", Some("org.rageos.Terminal")));
        assert!(shell.topbar_dirty);
        assert!(!shell.ui_dirty);
    }

    #[test]
    fn resolves_application_name_from_app_id_and_desktop_entry_instead_of_tab_title() {
        let chrome_entry = DesktopEntry {
            id: "google-chrome".into(),
            name: "Google Chrome".into(),
            comment: "Web Browser".into(),
            exec: "/usr/bin/google-chrome-stable %U".into(),
            icon: Some("google-chrome".into()),
            startup_wm_class: Some("Google-chrome".into()),
            categories: vec!["Network".into(), "WebBrowser".into()],
            terminal: false,
            desktop_path: PathBuf::from("/usr/share/applications/google-chrome.desktop"),
        };
        let apps = vec![chrome_entry];
        let long_tab = "Задачи #5444841: ОТП GSM установка - WORK.BINOTEL.COM - Google Chrome";

        assert_eq!(
            resolve_focused_app_name(long_tab, Some("google-chrome"), &apps),
            "Google Chrome"
        );
        assert_eq!(
            resolve_focused_app_name(long_tab, Some("Google-chrome"), &apps),
            "Google Chrome"
        );
        assert_eq!(
            resolve_focused_app_name(long_tab, Some("google-chrome"), &[]),
            "Google Chrome"
        );
        assert_eq!(
            resolve_focused_app_name("Some Page - Mozilla Firefox", None, &apps),
            "Mozilla Firefox"
        );
        assert_eq!(
            resolve_focused_app_name("Discover", Some("org.rageos.Store"), &apps),
            "App Store"
        );
    }

    #[test]
    fn topbar_battery_and_wifi_clicks_open_dedicated_popups_instead_of_control_center() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.show_battery = true;
        shell.model.show_wifi = true;
        let top_reg = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);

        let batt_click = shell.handle_pointer_press(
            top_reg.batt_icon.x + top_reg.batt_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(batt_click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert_eq!(shell.open_menu.as_ref().map(|m| m.tag.as_str()), Some("battery"));

        let batt_close = shell.handle_pointer_press(
            top_reg.batt_icon.x + top_reg.batt_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(batt_close.consumed);
        assert!(shell.open_menu.is_none());

        let wifi_click = shell.handle_pointer_press(
            top_reg.wifi_icon.x + top_reg.wifi_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(wifi_click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert_eq!(shell.open_menu.as_ref().map(|m| m.tag.as_str()), Some("wifi"));
    }

    #[test]
    fn launcher_and_lock_pointer_motion_only_dirties_overlay_when_target_changes() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.overlay = ActiveOverlay::Launcher;
        shell.apps = vec![
            DesktopEntry {
                id: "org.rageos.Files".into(),
                name: "Files".into(),
                comment: String::new(),
                exec: "rage-files".into(),
                icon: None,
                startup_wm_class: None,
                categories: vec![],
                terminal: false,
                desktop_path: PathBuf::from("/usr/share/applications/org.rageos.Files.desktop"),
            },
            DesktopEntry {
                id: "org.rageos.Terminal".into(),
                name: "Terminal".into(),
                comment: String::new(),
                exec: "rage-terminal".into(),
                icon: None,
                startup_wm_class: None,
                categories: vec![],
                terminal: false,
                desktop_path: PathBuf::from("/usr/share/applications/org.rageos.Terminal.desktop"),
            },
        ];
        shell.launchpad_item_count = 2;
        shell.ui_dirty = false;
        shell.overlay_dirty = false;
        shell.dock_dirty = false;
        shell.topbar_dirty = false;

        let m = LaunchpadMetrics::compute(
            shell.layout.launcher.size.w as f32,
            shell.layout.launcher.size.h as f32,
        );
        let c0x = m.start_x + 20.0;
        let c0y = m.start_y + 20.0;

        // First move onto cell 0 marks overlay_dirty, never dock_dirty
        shell.handle_pointer_motion(c0x, c0y, &theme, false);
        assert!(shell.overlay_dirty);
        assert!(!shell.dock_dirty);
        shell.overlay_dirty = false;

        // Moving inside the same cell must NOT trigger redraws
        shell.handle_pointer_motion(c0x + 8.0, c0y + 8.0, &theme, false);
        assert!(!shell.overlay_dirty);
        assert!(!shell.dock_dirty);

        // Moving to cell 1 marks overlay_dirty once
        shell.handle_pointer_motion(m.start_x + m.cell_w + m.gap + 20.0, c0y, &theme, false);
        assert!(shell.overlay_dirty);
        shell.overlay_dirty = false;

        // LockScreen empty-space motion never dirties topbar/dock/overlay
        shell.overlay = ActiveOverlay::LockScreen;
        shell.handle_pointer_motion(200.0, 300.0, &theme, false);
        assert!(!shell.overlay_dirty);
        assert!(!shell.topbar_dirty);
        assert!(!shell.dock_dirty);

        // Moving onto LockScreen layout pill dirties overlay once
        let lp = rage_ui::AuthHitRegions::layout_pill_rect(shell.output_size.w as f32);
        shell.handle_pointer_motion(lp.x + 8.0, lp.y + 8.0, &theme, false);
        assert!(shell.overlay_dirty);
        shell.overlay_dirty = false;
        shell.handle_pointer_motion(lp.x + 12.0, lp.y + 10.0, &theme, false);
        assert!(!shell.overlay_dirty);
    }

    #[test]
    fn clipboard_history_overview_hover_and_snap_preview_behave_cleanly() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Clipboard deduplication and cap at 20
        for i in 0..24 {
            shell.push_clipboard_entry(format!("item {i}"));
        }
        assert_eq!(shell.clipboard_entries.len(), 20);
        assert_eq!(shell.clipboard_entries[0].text, "item 23");
        shell.push_clipboard_entry("item 10".into());
        assert_eq!(shell.clipboard_entries.len(), 20);
        assert_eq!(shell.clipboard_entries[0].text, "item 10");

        // Drag-to-snap preview toggles backdrop_dirty only on change
        shell.backdrop_dirty = false;
        let preview = Some((
            crate::handlers::WindowSnap::Left,
            Rect::new(8.0, 36.0, 628.0, 756.0),
        ));
        shell.set_snap_preview(preview);
        assert!(shell.backdrop_dirty);
        shell.backdrop_dirty = false;
        shell.set_snap_preview(preview);
        assert!(!shell.backdrop_dirty);
        shell.set_snap_preview(None);
        assert!(shell.backdrop_dirty);

        // Overview & WindowSwitcher hover dirtying only on transition
        shell.open_overview(
            0,
            [1, 0, 0, 0],
            vec![OverviewCard {
                window_key: 42,
                title: "Notes".into(),
                app_name: "Editor".into(),
                app_id: Some("org.rageos.Editor".into()),
                icon: None,
                minimized: false,
            }],
        );
        shell.overlay_dirty = false;
        shell.handle_pointer_motion(10.0, 400.0, &theme, false);
        assert!(!shell.overlay_dirty);
        let ov = OverviewLayout::compute(
            shell.output_size.w as f32,
            shell.output_size.h as f32,
            4,
            1,
        );
        let p1 = ov.workspace_pills[1];
        shell.handle_pointer_motion(p1.x + 10.0, p1.y + 10.0, &theme, false);
        assert!(shell.overlay_dirty);
        shell.overlay_dirty = false;
        shell.handle_pointer_motion(p1.x + 14.0, p1.y + 12.0, &theme, false);
        assert!(!shell.overlay_dirty);
    }

    #[test]
    fn non_overlapping_work_area_commits_skip_eager_backdrop_invalidation() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.ui_dirty = false;
        shell.topbar_dirty = false;
        shell.dock_dirty = false;
        shell.popup_dirty = false;
        shell.overlay_dirty = false;
        shell.toasts_dirty = false;
        shell.osd_dirty = false;
        shell.backdrop_dirty = false;
        shell.backdrop_content_dirty = false;
        shell.backdrop_stale = false;
        shell.backdrop_overlay_active = false;

        // Window strictly inside center work_area does not touch TopBar or Dock
        let work_rect = Rectangle::new((60, shell.layout.topbar.size.h + 10).into(), (600, 400).into());
        assert!(!shell.rect_overlaps_frosted_panels(work_rect, false));
        shell.mark_backdrop_stale();
        assert!(!shell.backdrop_dirty);
        assert!(!shell.needs_redraw());

        // Window overlapping Dock IS detected, unless fullscreen panels are hidden
        let dock_rect = shell.layout.dock;
        assert!(shell.rect_overlaps_frosted_panels(dock_rect, false));
        assert!(!shell.rect_overlaps_frosted_panels(dock_rect, true));

        // Opening an overlay promotes stale backdrop cleanly
        shell.overlay = ActiveOverlay::ControlCenter;
        assert!(shell.backdrop_promotion_needed());
        assert!(shell.needs_redraw());
    }

    #[test]
    fn medium_deep_tiers_invalidate_on_stale_and_trigger_redraw_on_popup() {
        let theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.ui_dirty = false;
        shell.topbar_dirty = false;
        shell.dock_dirty = false;
        shell.popup_dirty = false;
        shell.overlay_dirty = false;
        shell.toasts_dirty = false;
        shell.osd_dirty = false;
        shell.backdrop_dirty = false;
        shell.backdrop_content_dirty = false;
        shell.backdrop_stale = false;
        shell.backdrop_overlay_active = false;
        shell.backdrop_tiers_valid = true;

        // Mark backdrop stale when no popup/overlay is visible: tiers invalidate without eager redraw
        shell.mark_backdrop_stale();
        assert!(!shell.backdrop_tiers_valid);
        assert!(!shell.needs_redraw());

        // Even if backdrop_stale was cleared by a Clear/Crisp-only update, missing medium/deep tiers
        // still trigger redraw when a popup toast or overlay opens.
        shell.backdrop_stale = false;
        shell.toasts.push(ActiveToast {
            id: 1,
            app_name: "Test".into(),
            app_icon: String::new(),
            desktop_entry: String::new(),
            image_path: String::new(),
            thumbnail: None,
            summary: "Title".into(),
            body: "Body".into(),
            body_lines: vec!["Body".into()],
            card_h: 76.0,
            actions: Vec::new(),
            default_action: None,
            urgency: 1,
            expire_ms: 5000,
            transient: false,
            resident: false,
            progress: None,
            category: String::new(),
            time_label: "now".into(),
            hovered: false,
            elapsed_ms: 0.0,
            anim_x: 0.0,
            anim_y: 42.0,
            exiting: false,
            last_timer_bucket: 0,
            last_tick: Instant::now(),
            created_at: Instant::now(),
        });
        assert!(shell.needs_medium_deep_tiers());
        assert!(shell.needs_redraw());

        shell.toasts.clear();
        shell.overlay = ActiveOverlay::ControlCenter;
        assert!(shell.needs_medium_deep_tiers());
        assert!(shell.needs_redraw());
    }

    #[test]
    fn right_topbar_battery_pct_ethernet_dnd_and_overflow_behave_cleanly() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        let reg_compact = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(!shell.model.show_battery_pct);
        assert_eq!(reg_compact.dnd_icon.w, 0.0);

        // Enabling DND exposes Focus icon; toggling Battery % widens pill hitbox without moving left menus
        shell.model.dnd_enabled = true;
        shell.model.show_battery_pct = true;
        shell.model.battery_pct = 42;
        let reg_pct = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg_pct.batt_icon.w > reg_compact.batt_icon.w + 15.0);
        assert!(reg_pct.dnd_icon.w > 0.0);
        assert_eq!(reg_pct.menus, reg_compact.menus);
        assert_eq!(reg_pct.app_btn, reg_compact.app_btn);
        assert_eq!(reg_pct.user_btn, reg_compact.user_btn);

        // Wired Ethernet keeps network slot visible even when Wi-Fi indicator toggle is disabled
        shell.model.show_wifi = false;
        shell.model.ethernet_connected = true;
        let reg_eth = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg_eth.wifi_icon.w > 0.0);

        // Overflow chevron collapses tray items beyond 4 and expands cleanly on click
        let tray: Vec<TrayItem> = (0..6)
            .map(|i| TrayItem {
                service: format!("org.test.Tray{i}"),
                bus_name: format!(":1.{i}"),
                object_path: "/StatusNotifierItem".into(),
                id: format!("app-{i}"),
                title: format!("App {i}"),
                icon_pixmap: None,
                menu_path: None,
                item_is_menu: false,
            })
            .collect();
        shell.set_tray_items(tray);
        let reg_ov = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert_eq!(reg_ov.tray_items.len(), 4);
        assert_eq!(reg_ov.hidden_tray_indices, vec![4, 5]);
        assert!(reg_ov.overflow_btn.w > 0.0);

        let click_ov = shell.handle_pointer_press(
            reg_ov.overflow_btn.x + reg_ov.overflow_btn.w * 0.5,
            reg_ov.overflow_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert!(click_ov.consumed);
        assert!(shell.model.tray_overflow_expanded);

        // ToggleBatteryPct popup action syncs model and theme preference
        let pct_res = shell.execute_popup_action(PopupAction::ToggleBatteryPct, &mut theme);
        assert!(pct_res.consumed);
        assert_eq!(pct_res.show_battery_pct_changed, Some(false));
        assert!(!shell.model.show_battery_pct);
        assert!(!theme.prefs.show_battery_pct);

        // Exercise TopBar rasterizer and verify monochrome AC-full cutout bolt vs low-battery red
        shell.model.show_battery_pct = true;
        shell.model.top_light_fg = true;
        shell.model.battery_pct = 100;
        shell.model.battery_charging = false;
        shell.model.battery_ac_online = true;
        shell.model.power_profile = "balanced".into();
        let (ac_px, reg_ac) = crate::shell_ui::rasterize_topbar_pixels(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.model,
            ActiveOverlay::None,
            None,
            None,
            0.0,
            0.0,
        );
        let top_w = shell.layout.topbar.size.w;
        let rx0 = (reg_ac.batt_icon.x.floor() as i32).max(0);
        let rx1 = ((reg_ac.batt_icon.x + reg_ac.batt_icon.w).ceil() as i32).min(top_w);
        let mut has_green_cast = false;
        for py in 0..shell.layout.topbar.size.h {
            for px in rx0..rx1 {
                let i = ((py * top_w + px) * 4) as usize;
                let (b, g, r, a) = (ac_px[i], ac_px[i + 1], ac_px[i + 2], ac_px[i + 3]);
                if a > 20 && g > r.saturating_add(20) && g > b.saturating_add(20) {
                    has_green_cast = true;
                }
            }
        }
        assert!(!has_green_cast, "AC/full battery capsule must remain monochrome without green tint");

        shell.model.battery_ac_online = false;
        shell.model.battery_pct = 15;
        let (low_px, reg_low) = crate::shell_ui::rasterize_topbar_pixels(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.model,
            ActiveOverlay::None,
            None,
            None,
            0.0,
            0.0,
        );
        let lx0 = (reg_low.batt_icon.x.floor() as i32).max(0);
        let lx1 = ((reg_low.batt_icon.x + reg_low.batt_icon.w).ceil() as i32).min(top_w);
        let mut has_red = false;
        for py in 0..shell.layout.topbar.size.h {
            for px in lx0..lx1 {
                let i = ((py * top_w + px) * 4) as usize;
                let (b, g, r, a) = (low_px[i], low_px[i + 1], low_px[i + 2], low_px[i + 3]);
                if a > 80 && r > g.saturating_add(80) && r > b.saturating_add(80) {
                    has_red = true;
                }
            }
        }
        assert!(has_red, "discharging <=20% battery should highlight in red");
    }

    #[test]
    fn wireless_signal_tiers_and_proc_parser_behave_accurately() {
        let sample = "Inter-| sta-|   Quality        |   Discarded packets\n face | tus | link  level  noise |  nwid\n wlan0: 0000   56.  -54.  -256        0\n";
        let pct = rage_sys::system_info::parse_proc_net_wireless(sample);
        assert_eq!(pct, 80);
        assert_eq!(IconKind::wifi_for_signal(true, true, 80), IconKind::Wifi);
        assert_eq!(IconKind::wifi_for_signal(true, true, 50), IconKind::WifiGood);
        assert_eq!(IconKind::wifi_for_signal(true, true, 20), IconKind::WifiWeak);
        assert_eq!(IconKind::wifi_for_signal(false, false, 0), IconKind::WifiOffline);
    }

    #[test]
    fn popup_menu_disabled_items_and_reduce_transparency_sync_cleanly() {
        let mut theme = RageTheme::default();
        theme.prefs.reduce_transparency = true;
        let mut shell = ShellState::new(&theme);
        assert!(shell.model.reduce_transparency);

        let items = vec![
            PopupMenuItem::header("Actions"),
            PopupMenuItem::item("Open", PopupAction::ToggleLauncher).with_icon(IconKind::Launcher),
            PopupMenuItem::disabled("Unavailable").with_icon(IconKind::Clear),
            PopupMenuItem::separator(),
            PopupMenuItem::destructive("Delete", PopupAction::EmptyTrash),
        ];
        let menu = PopupMenu::new("ctx_test", 100.0, 100.0, 200.0, shell.output_size, items);
        // Header (row 0) and disabled item (row 2) must not dispatch click targets
        assert_eq!(menu.item_index_at(140.0, 106.0 + 10.0), None);
        assert_eq!(menu.item_index_at(140.0, 106.0 + 26.0 + 10.0), Some(1));
        assert_eq!(menu.item_index_at(140.0, 106.0 + 26.0 + 34.0 + 10.0), None);
        let _buf = render_popup_menu_buffer(&menu, &shell.ui, &theme, &mut shell.fonts, 140.0, 106.0 + 36.0);
    }

    #[test]
    fn topbar_keyboard_indicator_keycap_and_popup_menu() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        let reg_compact = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(!shell.model.show_input_name);
        assert!(reg_compact.kbd_btn.w >= 28.0);

        // Left-click opens dedicated "kbd" popup menu instead of cycling directly
        let open = shell.handle_pointer_press(
            reg_compact.kbd_btn.x + reg_compact.kbd_btn.w * 0.5,
            reg_compact.kbd_btn.y + 8.0,
            false,
            &mut theme,
        );
        assert!(open.consumed);
        assert!(!open.switch_keyboard_layout);
        assert_eq!(shell.open_menu.as_ref().map(|m| m.tag.as_str()), Some("kbd"));

        // Selecting layout index emits explicit layout change
        let pick_ru = shell.execute_popup_action(PopupAction::SetKeyboardLayout(1), &mut theme);
        assert!(pick_ru.consumed);
        assert_eq!(pick_ru.set_keyboard_layout_index, Some(1));

        // Toggling Show Input Source Name widens indicator hitbox and syncs theme pref
        let toggle_name = shell.execute_popup_action(PopupAction::ToggleShowInputName, &mut theme);
        assert!(toggle_name.consumed);
        assert_eq!(toggle_name.show_input_name_changed, Some(true));
        assert!(shell.model.show_input_name);
        assert!(theme.prefs.show_input_name);
        let reg_named = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg_named.kbd_btn.w > reg_compact.kbd_btn.w + 14.0);

        // Right-click on kbd_btn cycles layout immediately
        let rclick = shell.handle_pointer_press(
            reg_named.kbd_btn.x + 8.0,
            reg_named.kbd_btn.y + 8.0,
            true,
            &mut theme,
        );
        assert!(rclick.consumed);
        assert!(rclick.switch_keyboard_layout);

        let _px = crate::shell_ui::rasterize_topbar_pixels(
            &shell.layout,
            &theme,
            &mut shell.fonts,
            &shell.model,
            ActiveOverlay::None,
            shell.open_menu.as_ref(),
            None,
            reg_named.kbd_btn.x + 10.0,
            reg_named.kbd_btn.y + 8.0,
        );
    }

    #[test]
    fn topbar_right_cluster_order_and_live_toggle_popovers() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.show_battery = true;
        shell.model.show_wifi = true;
        shell.model.show_search = true;

        let reg = TopBarRegions::compute(&shell.layout, &mut shell.fonts, &shell.model);
        assert!(reg.batt_icon.x < reg.wifi_icon.x);
        assert!(reg.wifi_icon.x < reg.kbd_btn.x);
        assert!(reg.kbd_btn.x < reg.search_icon.x);
        assert!(reg.search_icon.x < reg.cc_icon.x);
        assert!(reg.cc_icon.x < reg.clock_btn.x);

        // Open Wi-Fi popover and click its native toggle row without closing the popover
        let open_wifi = shell.handle_pointer_press(
            reg.wifi_icon.x + reg.wifi_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(open_wifi.consumed);
        let menu = shell.open_menu.as_ref().expect("wifi menu");
        assert_eq!(menu.items[0].toggle_state, Some(true));
        let toggle_res = shell.handle_pointer_press(
            menu.rect.x + menu.rect.w - 20.0,
            menu.rect.y + 18.0,
            false,
            &mut theme,
        );
        assert!(toggle_res.consumed);
        assert!(shell.ui.active_switch.is_some(), "pressing switch pill should start drag/lift");
        assert!(shell.model.wifi_enabled, "wifi should remain until pointer release");
        shell.handle_pointer_release(&mut theme);
        assert!(!shell.model.wifi_enabled);
        let updated_menu = shell.open_menu.as_ref().expect("toggle keeps wifi popover open");
        assert_eq!(updated_menu.items[0].toggle_state, Some(false));

        // Open Battery popover and click its Show Percentage toggle row
        let open_batt = shell.handle_pointer_press(
            reg.batt_icon.x + reg.batt_icon.w * 0.5,
            14.0,
            false,
            &mut theme,
        );
        assert!(open_batt.consumed);
        let batt_menu = shell.open_menu.as_ref().expect("battery menu");
        let pct_idx = batt_menu
            .items
            .iter()
            .position(|i| i.action == PopupAction::ToggleBatteryPct)
            .expect("battery percentage toggle row");
        assert_eq!(batt_menu.items[pct_idx].toggle_state, Some(false));
        let y_off: f32 = 6.0 + batt_menu.items[..pct_idx].iter().map(popup_item_height).sum::<f32>() + 16.0;
        let click_pct = shell.handle_pointer_press(
            batt_menu.rect.x + 40.0,
            batt_menu.rect.y + y_off,
            false,
            &mut theme,
        );
        assert!(click_pct.consumed);
        assert!(shell.model.show_battery_pct);
        assert_eq!(
            shell.open_menu.as_ref().unwrap().items[pct_idx].toggle_state,
            Some(true)
        );
    }

    #[test]
    fn power_and_logout_menu_items_require_confirmation_dialog() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);

        // Restart popup action opens ConfirmDialog instead of immediate reboot
        let res = shell.execute_popup_action(PopupAction::Restart, &mut theme);
        assert!(res.consumed);
        assert!(res.power_action.is_none());
        assert_eq!(shell.overlay, ActiveOverlay::ConfirmDialog);
        assert_eq!(
            shell.confirm_dialog.as_ref().map(|d| d.kind),
            Some(ConfirmDialogKind::Restart)
        );

        // Cancel button aborts without emitting PowerAction
        let cl = ConfirmDialogLayout::compute(1280.0, 800.0);
        let cancel = shell.handle_pointer_press(
            cl.cancel_btn.x + 10.0,
            cl.cancel_btn.y + 10.0,
            false,
            &mut theme,
        );
        assert!(cancel.consumed);
        assert!(cancel.power_action.is_none());
        assert_eq!(shell.overlay, ActiveOverlay::None);

        // Shut Down opens destructive ConfirmDialog and clicking confirm returns PowerOff
        let res_off = shell.execute_popup_action(PopupAction::PowerOff, &mut theme);
        assert!(res_off.power_action.is_none());
        assert_eq!(shell.overlay, ActiveOverlay::ConfirmDialog);
        assert!(shell.confirm_dialog.as_ref().unwrap().is_destructive());
        let confirm = shell.handle_pointer_press(
            cl.confirm_btn.x + 10.0,
            cl.confirm_btn.y + 10.0,
            false,
            &mut theme,
        );
        assert_eq!(confirm.power_action, Some(PowerAction::PowerOff));
        assert_eq!(shell.overlay, ActiveOverlay::None);

        // Log Out confirms via Return key and Escape dismisses
        let res_lo = shell.execute_popup_action(PopupAction::Logout, &mut theme);
        assert!(!res_lo.logout);
        assert_eq!(shell.overlay, ActiveOverlay::ConfirmDialog);
        assert!(shell.handle_overlay_key(keysyms::KEY_Return.into(), Some('\r')));
        assert!(shell.take_confirmed_logout());
        assert_eq!(shell.overlay, ActiveOverlay::None);

        shell.open_confirm_dialog(ConfirmDialogKind::Restart);
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert!(shell.take_confirmed_power_action().is_none());
        assert_eq!(shell.overlay, ActiveOverlay::None);
    }

    #[test]
    fn wifi_connect_opens_password_modal_for_unsaved_secured_network() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.model.wifi_networks = vec![
            WifiNetworkEntry {
                active: false,
                ssid: "Home_5G".into(),
                signal: 88,
                security: "WPA2".into(),
                saved: false,
            },
            WifiNetworkEntry {
                active: false,
                ssid: "Cafe_Free".into(),
                signal: 72,
                security: "--".into(),
                saved: false,
            },
        ];

        // Open network does not open password modal
        shell.execute_popup_action(PopupAction::ConnectWifi("Cafe_Free".into()), &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::None);

        // Unsaved WPA2 network opens WifiPassword modal
        shell.execute_popup_action(PopupAction::ConnectWifi("Home_5G".into()), &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::WifiPassword);
        assert_eq!(
            shell.wifi_password.as_ref().map(|w| w.ssid.as_str()),
            Some("Home_5G")
        );

        // Toggle show_password by label, and verify switch press-hold lifts without immediate flip until release
        let wl = WifiModalLayout::compute(1280.0, 800.0);
        shell.handle_pointer_press(wl.toggle_row.x + 12.0, wl.toggle_row.y + 8.0, false, &mut theme);
        assert!(shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_pointer_press(
            wl.toggle_switch.x + wl.toggle_switch.w * 0.5,
            wl.toggle_switch.y + wl.toggle_switch.h * 0.5,
            false,
            &mut theme,
        );
        assert!(shell.ui.active_switch.is_some());
        assert!(shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_pointer_release(&mut theme);
        assert!(!shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_pointer_press(wl.toggle_row.x + 12.0, wl.toggle_row.y + 8.0, false, &mut theme);
        assert!(shell.wifi_password.as_ref().unwrap().show_password);
        shell.handle_overlay_key(keysyms::KEY_a.into(), Some('s'));
        shell.handle_overlay_key(keysyms::KEY_b.into(), Some('e'));
        shell.handle_overlay_key(keysyms::KEY_c.into(), Some('c'));
        shell.handle_overlay_key(keysyms::KEY_Return.into(), Some('\r'));
        assert_eq!(shell.wifi_password.as_ref().unwrap().password, "sec");
        assert!(shell.wifi_password.as_ref().unwrap().connecting);

        // Close via Close button when not connecting
        shell.wifi_password.as_mut().unwrap().connecting = false;
        shell.handle_pointer_press(wl.close_btn.x + 12.0, wl.close_btn.y + 12.0, false, &mut theme);
        assert_eq!(shell.overlay, ActiveOverlay::None);
        assert!(shell.wifi_password.is_none());
    }

    #[test]
    fn parse_nmcli_wifi_list_handles_colons_security_and_saved_profiles() {
        let raw = "yes:90:WPA2:Home\\:Net\nno:65:WPA2 WPA3:Office_5G\nno:40:--:Cafe_Free\n";
        let mut saved = std::collections::HashSet::new();
        saved.insert("Home:Net".to_string());
        let nets = parse_nmcli_wifi_list(raw, &saved);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[0].ssid, "Home:Net");
        assert!(nets[0].active);
        assert!(nets[0].saved);
        assert!(nets[0].is_secured());
        assert_eq!(nets[1].ssid, "Office_5G");
        assert!(!nets[1].saved);
        assert!(nets[1].is_secured());
        assert_eq!(nets[2].ssid, "Cafe_Free");
        assert!(!nets[2].is_secured());
    }

    #[test]
    fn power_splash_suppresses_input_and_renders_fullscreen() {
        let mut theme = RageTheme::default();
        let mut shell = ShellState::new(&theme);
        shell.show_power_splash("Shutting down...");
        assert_eq!(shell.overlay, ActiveOverlay::PowerSplash);
        assert!(shell.handle_overlay_key(keysyms::KEY_Escape.into(), None));
        assert_eq!(shell.overlay, ActiveOverlay::PowerSplash);
        let click = shell.handle_pointer_press(100.0, 100.0, false, &mut theme);
        assert!(click.consumed);
        assert_eq!(shell.overlay, ActiveOverlay::PowerSplash);

        if let Ok(path) = std::env::var("RAGE_DUMP_POWERSPLASH_PNG") {
            let ps = shell.power_splash.as_ref().unwrap();
            let mut pixels =
                render_power_splash_pixels(1280, 800, ps, Instant::now(), &mut shell.fonts);
            for px in pixels.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            let _ = rage_ui::save_rgba_png(std::path::Path::new(&path), 1280, 800, &pixels, false);
        }
    }

    #[test]
    fn analyzes_topbar_and_dock_contrast_from_wallpaper_regions() {
        let mk_img = |w: i32, h: i32, fill_fn: &dyn Fn(i32, i32) -> [u8; 3]| -> PremulImage {
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let rgb = fill_fn(x, y);
                    data.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
                }
            }
            PremulImage { width: w, height: h, data }
        };

        // 1. Dark smooth top & dark bottom -> white fg for both topbar & floating light dock
        let dark_smooth = mk_img(100, 100, &|_, _| [20, 40, 70]);
        assert_eq!(analyze_wallpaper_top_strip(&dark_smooth, 32), (true, true));
        assert!(analyze_wallpaper_dock_strip(&dark_smooth, 68, false, true, false));
        assert!(!analyze_wallpaper_dock_strip(&dark_smooth, 68, false, false, false));
        assert!(!analyze_wallpaper_dock_strip(&dark_smooth, 68, false, true, true));

        // 2. Bright center + dark corners in top strip -> left/right corner sampling picks white fg
        let split_top = mk_img(100, 100, &|x, _| {
            if (38..62).contains(&x) {
                [255, 220, 120]
            } else {
                [25, 45, 75]
            }
        });
        assert_eq!(analyze_wallpaper_top_strip(&split_top, 32), (true, true));

        // 3. Uniformly bright smooth wallpaper -> dark ink for both topbar & dock
        let bright_smooth = mk_img(100, 100, &|_, _| [240, 244, 248]);
        assert_eq!(analyze_wallpaper_top_strip(&bright_smooth, 32), (false, true));
        assert!(!analyze_wallpaper_dock_strip(&bright_smooth, 68, false, true, false));
    }
}

/// Parses FreeDesktop `[key, label, ...]` action pairs, extracting an optional `"default"` key and up to 3 buttons.
fn parse_notification_actions(raw: &[String]) -> (Option<String>, Vec<(String, String)>) {
    let mut default_action = None;
    let mut buttons = Vec::new();
    for pair in raw.chunks_exact(2) {
        let key = pair[0].trim();
        let label = pair[1].trim();
        if key.is_empty() {
            continue;
        }
        if key == "default" {
            default_action = Some(key.to_string());
        } else if !label.is_empty() && buttons.len() < 3 {
            buttons.push((key.to_string(), label.to_string()));
        }
    }
    (default_action, buttons)
}

fn notification_focus_target(desktop_entry: &str, app_name: &str) -> Option<String> {
    let de = desktop_entry.trim().trim_end_matches(".desktop");
    if !de.is_empty() {
        return Some(de.to_string());
    }
    let an = app_name.trim();
    if !an.is_empty() {
        return Some(an.to_string());
    }
    None
}

/// Resolves the friendly application name shown in the TopBar instead of window/tab titles.
pub fn resolve_focused_app_name(
    title: &str,
    app_id: Option<&str>,
    apps: &[DesktopEntry],
) -> String {
    if let Some(raw_id) = app_id.map(str::trim).filter(|s| !s.is_empty()) {
        let base = raw_id.trim_end_matches(".desktop");
        let tail = base.rsplit('.').next().unwrap_or(base);
        let rage_norm = tail.trim_start_matches("rage-");
        match rage_norm.to_ascii_lowercase().as_str() {
            "settings" => return "Settings".into(),
            "files" => return "Files".into(),
            "terminal" => return "Terminal".into(),
            "editor" => return "Text Editor".into(),
            "calc" | "calculator" => return "Calculator".into(),
            "calendar" => return "Calendar".into(),
            "clock" => return "Clock".into(),
            "disks" => return "Disks".into(),
            "monitor" => return "System Monitor".into(),
            "preview" => return "Preview".into(),
            "screenshot" => return "Screenshot".into(),
            "player" => return "Media Player".into(),
            "store" => return "App Store".into(),
            _ => {}
        }

        for entry in apps {
            let entry_base = entry.id.trim_end_matches(".desktop");
            let entry_tail = entry_base.rsplit('.').next().unwrap_or(entry_base);
            if entry.id.eq_ignore_ascii_case(base) || entry_tail.eq_ignore_ascii_case(tail) {
                return entry.name.clone();
            }
            if entry
                .startup_wm_class
                .as_deref()
                .is_some_and(|wc| wc.eq_ignore_ascii_case(raw_id) || wc.eq_ignore_ascii_case(tail))
            {
                return entry.name.clone();
            }
            if let Some(exec_bin) = entry
                .clean_exec()
                .split_whitespace()
                .next()
                .and_then(|p| p.rsplit('/').next())
            {
                if exec_bin.eq_ignore_ascii_case(base)
                    || exec_bin.eq_ignore_ascii_case(tail)
                    || exec_bin
                        .trim_end_matches("-stable")
                        .eq_ignore_ascii_case(tail)
                {
                    return entry.name.clone();
                }
            }
        }
        return humanize_app_id(raw_id);
    }

    let trimmed = title.trim();
    if trimmed.is_empty() {
        return "RageOS".into();
    }
    for sep in [" — ", " – ", " - "] {
        if let Some((_, suffix)) = trimmed.rsplit_once(sep) {
            let s = suffix.trim();
            if !s.is_empty() && s.chars().count() <= 32 {
                return s.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn humanize_app_id(raw: &str) -> String {
    let clean = raw.trim().trim_end_matches(".desktop");
    let segment = if clean.contains('.') && !clean.contains(' ') {
        clean.rsplit('.').next().unwrap_or(clean)
    } else {
        clean
    };
    let mut words = Vec::new();
    for part in segment.split(['-', '_']).filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            let mut w = String::new();
            w.extend(first.to_uppercase());
            w.push_str(chars.as_str());
            words.push(w);
        }
    }
    if words.is_empty() {
        "RageOS".into()
    } else {
        words.join(" ")
    }
}

/// Synchronizes shell model preferences and refreshes clock formatting when 24h mode changes.
fn apply_theme_prefs_to_model(model: &mut ShellModel, theme: &RageTheme) {
    let clock_changed = model.clock_24h != theme.prefs.clock_24h;
    model.show_battery = theme.prefs.show_battery;
    model.show_battery_pct = theme.prefs.show_battery_pct;
    model.show_input_name = theme.prefs.show_input_name;
    model.show_wifi = theme.prefs.show_wifi;
    model.show_search = theme.prefs.show_search;
    model.clock_24h = theme.prefs.clock_24h;
    model.dnd_enabled = theme.prefs.dnd_enabled;
    model.notif_banners = theme.prefs.notif_banners;
    model.notif_lockscreen = theme.prefs.notif_lockscreen;
    model.notif_lockscreen_mode = theme.prefs.notif_lockscreen_mode.min(2);
    model.notif_duration_secs = theme.prefs.notif_duration_secs.clamp(2, 30);
    model.notif_sound = theme.prefs.notif_sound;
    model.night_color = theme.prefs.night_color;
    model.reduce_transparency = theme.prefs.reduce_transparency;
    if clock_changed {
        model.clock_text = current_clock_label_fmt(model.clock_24h);
    }
}
