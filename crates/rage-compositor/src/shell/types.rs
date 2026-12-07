//! Core data models, layout metrics, and overlay types for the compositor shell.

use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Instant};

use rage_sys::{
    desktop_apps::DesktopEntry,
    system_info::{
        current_clock_label, current_username, read_battery_info, read_network_bar_status,
        NetworkBarStatus,
    },
};
use rage_theme::{DockStyle, RageTheme};
use rage_ui::{IconKind, PremulImage, Rect};
use smithay::{
    backend::renderer::{
        element::Kind,
        gles::{element::PixelShaderElement, GlesPixelProgram, Uniform},
    },
    utils::{Logical, Rectangle, Size},
};

use crate::shell_ui::{build_nc_display_entries, NcDisplayEntry};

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
    Fullscreen,
    Window,
    Region,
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
    pub show_floating_thumbnail: bool,
    pub remember_selection: bool,
    pub suppress_preview_card: bool,
    pub options_open: bool,
    pub hovered_option: Option<usize>,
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

    pub(super) fn apply_handle_drag(&mut self, px: f32, py: f32, max_w: f32, max_h: f32) {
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

    pub(super) fn nudge_locked_rect(&mut self, dx: f32, dy: f32, max_w: f32, max_h: f32) -> bool {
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

/// Persistent user preferences for the native interactive screenshot HUD.
#[derive(Debug, Clone)]
pub struct ScreenshotPrefs {
    pub has_custom: bool,
    pub last_mode: ScreenshotSelectMode,
    pub last_region: Option<Rect>,
    pub remember_selection: bool,
    pub show_floating_thumbnail: bool,
    pub delay_secs: u8,
    pub include_pointer: bool,
    pub save_target: ScreenshotSaveTarget,
}

impl Default for ScreenshotPrefs {
    fn default() -> Self {
        Self {
            has_custom: false,
            last_mode: ScreenshotSelectMode::Region,
            last_region: None,
            remember_selection: true,
            show_floating_thumbnail: true,
            delay_secs: 0,
            include_pointer: false,
            save_target: ScreenshotSaveTarget::FileAndClipboard,
        }
    }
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

/// Active pointer drag state for dragging a screenshot thumbnail directly into apps.
#[derive(Debug, Clone)]
pub(crate) struct ScreenshotPreviewDrag {
    pub path: PathBuf,
    pub thumbnail: Option<PremulImage>,
    pub start_x: f32,
    pub start_y: f32,
    pub cur_x: f32,
    pub cur_y: f32,
    pub active: bool,
    pub accepted: bool,
}

/// Server-initiated Wayland DnD payload triggered when dragging the preview card thumbnail.
#[derive(Debug, Clone)]
pub struct ScreenshotDragRequest {
    pub path: PathBuf,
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

/// App Launcher grid entry: standalone application or grouped folder.
#[derive(Debug, Clone)]
pub enum LauncherGridItem {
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
pub struct DockWindowEntry {
    pub key: u64,
    pub app_id: String,
    pub title: String,
    pub minimized: bool,
    pub focused: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct DockDragState {
    pub app_id: String,
    pub exec: String,
    pub slot_idx: usize,
    pub start_x: f32,
    pub start_y: f32,
    pub cur_x: f32,
    pub cur_y: f32,
    pub active: bool,
    pub will_unpin: bool,
    pub was_running: bool,
    pub icon: IconKind,
    pub desktop_icon: Option<String>,
    pub tooltip: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupAction {
    LaunchExec(String),
    FocusApp(String),
    FocusWindow(u64),
    MinimizeApp(String),
    QuitApp(String),
    TogglePinApp(String),
    TrayMenuEvent {
        bus_name: String,
        menu_path: String,
        item_id: i32,
    },
    TrayActivate {
        bus_name: String,
        object_path: String,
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
pub(super) struct WifiConnectResult {
    pub(super) ssid: String,
    pub(super) security: String,
    pub(super) ok: bool,
    pub(super) error_msg: Option<String>,
    pub(super) was_saved_attempt: bool,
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
                    NcDisplayEntry::Single(idx) => {
                        history.get(*idx).map_or(62.0, |h| h.card_h.max(62.0))
                    }
                    NcDisplayEntry::CollapsedStack { indices, .. } => indices
                        .first()
                        .and_then(|&i| history.get(i))
                        .map_or(72.0, |h| h.card_h.max(62.0) + 10.0),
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
pub(super) struct DockBounce {
    pub(super) started: Instant,
    pub(super) launching: bool,
    pub(super) stop_at: Option<f32>,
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
    pub tray_activate: Option<(String, String)>,
    pub focus_window_key: Option<u64>,
    pub close_window_key: Option<u64>,
    pub switch_workspace: Option<usize>,
    pub open_overview: bool,
    pub toggle_show_desktop: bool,
    pub clipboard_select: Option<String>,
    pub force_quit_window_key: Option<u64>,
    pub wait_not_responding: bool,
    pub launch_args: Option<(String, Vec<String>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum BackdropTier {
    Clear,
    Crisp,
    Medium,
    Deep,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ShadowStyleKey([u32; 4]);

impl ShadowStyleKey {
    pub(super) fn new(radius: f32, spread: f32, opacity: f32, contact: f32) -> Self {
        Self([
            radius.to_bits(),
            spread.to_bits(),
            opacity.to_bits(),
            contact.to_bits(),
        ])
    }
}

pub(super) struct CachedShadowElem {
    pub(super) elem: PixelShaderElement,
    pub(super) style: ShadowStyleKey,
}

pub(super) fn sync_cached_shadow(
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
    crate::state::window_key(win)
}

pub(super) fn rects_overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> bool {
    a.loc.x < b.loc.x + b.size.w
        && a.loc.x + a.size.w > b.loc.x
        && a.loc.y < b.loc.y + b.size.h
        && a.loc.y + a.size.h > b.loc.y
}


#[derive(Debug, Clone, PartialEq)]
pub enum OsdKind {
    Meter {
        value: f32,
        display_value: f32,
        muted: bool,
    },
    Layout {
        active_idx: usize,
        code: String,
        name: String,
    },
    Workspace {
        active: usize,
        total: usize,
    },
    Status,
}

#[derive(Debug, Clone)]
pub struct ActiveOsd {
    pub icon: IconKind,
    pub label: String,
    pub kind: OsdKind,
    pub size: (i32, i32),
    pub anim_in: f32,
    pub alpha: f32,
    pub y_offset: f32,
    pub fade_out_ms: u64,
    pub expires_at: Instant,
}

impl ActiveOsd {
    pub fn is_animating(&self, now: Instant) -> bool {
        if self.anim_in < 0.995 {
            return true;
        }
        let rem_ms = self.expires_at.saturating_duration_since(now).as_secs_f32() * 1000.0;
        if rem_ms <= self.fade_out_ms as f32 + 16.0 {
            return true;
        }
        if let OsdKind::Meter {
            value,
            display_value,
            ..
        } = self.kind
        {
            return (value - display_value).abs() > 0.002;
        }
        false
    }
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

pub(super) const DEFAULT_DOCK_ICON_COUNT: usize = 10; // Launcher + 8 pinned + Trash


