use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Command,
    sync::{mpsc, Arc},
    time::{Duration, Instant, UNIX_EPOCH},
};

use rage_sys::{
    audio::{get_sink_volume, set_sink_mute, set_sink_volume, set_source_mute},
    dbus_clients::{
        connect_wifi_network_dbus, dispatch_power_profile, get_power_profile_dbus,
        send_mpris_command, set_bluetooth_powered_dbus, set_wifi_enabled_dbus,
    },
    desktop_apps::{applications_fingerprint, scan_applications, search_applications, DesktopEntry},
    system_info::{
        current_clock_label_fmt, current_date_and_time, is_live_session, list_backlights,
        list_local_users, set_backlight_ratio, verify_user_password, BacklightDevice,
        BatteryInfo, NetworkBarStatus,
    },
    trash::{empty_trash, list_trash},
};
use rage_proto::NotificationRecord;
use rage_theme::{DockStyle, RageTheme, ThemeMode};
use rage_ui::{
    clipboard_set_png_file, image_dimensions, load_image_file, AuthModel, FontCache, IconKind,
    PremulImage, Rect, UiInteraction,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                texture::{TextureBuffer, TextureRenderElement},
                Id, Kind,
            },
            gles::{element::PixelShaderElement, GlesRenderer, GlesTexture, Uniform},
            utils::CommitCounter,
        },
    },
    input::{
        keyboard::{keysyms, Keysym},
        pointer::CursorImageStatus,
    },
    render_elements,
    utils::{Logical, Point, Rectangle, Size, Transform},
};

use crate::{
    cursor::{CursorShape, CursorTheme},
    shaders::{BackdropTextures, BlurPipeline, BlurredGlassElement, ShellShaders},
    shell_ui::{
        compute_dock_mag_layout, compute_notification_body_and_height, format_relative_notif_time,
        hit_test_region_handle, osd_capsule_size, rasterize_dock_icon_rgba, region_capture_pill_rect,
        render_dock_overlay_buffer_into, render_notification_toast, render_osd_capsule,
        render_overlay_buffer, render_popup_menu_buffer, render_screenshot_dnd_ghost,
        render_screenshot_hud_buffer, render_screenshot_options_buffer,
        render_screenshot_preview_card, render_screenshot_select_badges, render_topbar_buffer_into,
        screenshot_hud_hover_index, ControlCenterRegions, LauncherGridMetrics, NcRegionEntry,
        NotificationCenterRegions, PolkitDialogRegions, ScreenshotOptionAction,
        ScreenshotOptionsMenu, ScreenshotPreviewRegions, ScreenshotToolbarRegions, ToastHitRegions,
        TopBarRegions, DOCK_HORIZ_OVERHANG, DOCK_TOOLTIP_HEADROOM, TOAST_WIDTH,
    },
    state::WakeSignal,
    wm_ui::{
        render_clipboard_buffer, render_confirm_dialog_buffer, render_not_responding_buffer,
        render_overview_buffer, render_power_splash_buffer, render_switcher_buffer,
        render_wifi_modal_buffer, ClipboardEntry, ClipboardLayout, ConfirmDialogKind,
        ConfirmDialogLayout, ConfirmDialogState, HotCorner, NotRespondingLayout,
        NotRespondingState, OverviewCard, OverviewLayout, PowerSplashState, SwitcherEntry,
        SwitcherLayout, WifiModalLayout, WifiPasswordState,
    },
};

mod dock;
mod types;
mod wallpaper;
mod workers;
#[cfg(test)]
mod tests;

pub use types::*;
pub use workers::{set_worker_xwayland_display, spawn_app_command, spawn_app_with_args};

use dock::{dock_slot_key, load_pinned_apps};
use wallpaper::load_user_avatar_image;
use workers::{
    scan_wifi_networks_nmcli, spawn_backlight_worker, spawn_network_watcher,
    spawn_power_watcher, spawn_volume_worker,
};

render_elements! {
    pub ShellRenderElement<=GlesRenderer>;
    Frosted=BlurredGlassElement,
    Glass=PixelShaderElement,
    Ui=MemoryRenderBufferRenderElement<GlesRenderer>,
    Tex=TextureRenderElement<GlesTexture>,
}

/// Per-output shell geometry, wallpaper/scrim buffers, shaders, and Kawase backdrop state.
pub struct OutputShellView {
    #[allow(dead_code)]
    pub name: String,
    pub size: Size<i32, Logical>,
    pub scale: f64,
    pub is_primary: bool,
    pub gpu_id: u64,
    pub layout: ShellLayout,
    pub shaders: Option<ShellShaders>,
    pub blur_pipeline: BlurPipeline,
    pub blur_tex: Option<BackdropTextures>,
    pub blur_commit: CommitCounter,
    pub wallpaper_elem: Option<PixelShaderElement>,
    pub wallpaper_buf: Option<MemoryRenderBuffer>,
    pub wallpaper_loaded_key: (String, Size<i32, Logical>, bool, u8, u16, bool, bool),
    pub topbar_scrim_buf: Option<MemoryRenderBuffer>,
    pub topbar_ui_buf: Option<MemoryRenderBuffer>,
    pub topbar_pixels: Vec<u8>,
    pub topbar_elem: Option<PixelShaderElement>,
    pub lock_elem: Option<PixelShaderElement>,
    pub night_color_elem: Option<PixelShaderElement>,
    pub topbar_dirty: bool,
    pub backdrop_dirty: bool,
    pub backdrop_content_dirty: bool,
    pub backdrop_stale: bool,
    pub backdrop_tiers_valid: bool,
    pub last_backdrop_update: Instant,
    pub backdrop_overlay_active: bool,
    pub backdrop_dock_was_hidden: bool,
    pub topbar_id: Id,
    pub lock_id: Id,
}

impl OutputShellView {
    fn empty(
        name: impl Into<String>,
        size: Size<i32, Logical>,
        scale: f64,
        is_primary: bool,
        gpu_id: u64,
        theme: &RageTheme,
        dock_count: usize,
    ) -> Self {
        Self {
            name: name.into(),
            size,
            scale,
            is_primary,
            gpu_id,
            layout: ShellLayout::compute(theme, size, dock_count),
            shaders: None,
            blur_pipeline: BlurPipeline::default(),
            blur_tex: None,
            blur_commit: CommitCounter::default(),
            wallpaper_elem: None,
            wallpaper_buf: None,
            wallpaper_loaded_key: (String::new(), Size::from((0, 0)), false, 0, 100, false, true),
            topbar_scrim_buf: None,
            topbar_ui_buf: None,
            topbar_pixels: Vec::new(),
            topbar_elem: None,
            lock_elem: None,
            night_color_elem: None,
            topbar_dirty: true,
            backdrop_dirty: true,
            backdrop_content_dirty: false,
            backdrop_stale: false,
            backdrop_tiers_valid: false,
            last_backdrop_update: Instant::now() - Duration::from_secs(10),
            backdrop_overlay_active: false,
            backdrop_dock_was_hidden: false,
            topbar_id: Id::new(),
            lock_id: Id::new(),
        }
    }
}

/// Compositor-integrated desktop shell state.
pub struct ShellState {
    pub overlay: ActiveOverlay,
    pub cc_subpanel: ControlCenterSubpanel,
    pub output_size: Size<i32, Logical>,
    pub active_output: String,
    pub outputs: HashMap<String, OutputShellView>,
    active_gpu_id: u64,
    active_output_scale: f64,
    pub layout: ShellLayout,
    pub model: ShellModel,
    pub apps: Vec<DesktopEntry>,
    pub dock_slots: Vec<DockSlot>,
    dock_windows: Vec<DockWindowEntry>,
    last_running_app_ids: Vec<String>,
    pub ui: UiInteraction,
    pub open_menu: Option<PopupMenu>,
    pub auth_model: AuthModel,
    pub polkit_prompt: Option<PolkitPromptState>,
    pending_polkit_submit: Option<(String, String)>,
    pending_polkit_cancel: Option<String>,
    pub launcher_page: usize,
    pub launcher_folder_open: Option<usize>,
    pub dock_auto_hide: bool,
    pub dock_magnify: bool,
    pub pinned_apps: Vec<String>,
    backlights: Vec<BacklightDevice>,
    fonts: FontCache,
    shaders: Option<ShellShaders>,
    blur_pipeline: BlurPipeline,
    blur_tex: Option<BackdropTextures>,
    blur_commit: CommitCounter,
    osd_glass_commit: CommitCounter,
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
    screenshot_bar_id: Id,
    screenshot_close_id: Id,
    screenshot_options_id: Id,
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
    screenshot_bar_shadow_elem: Option<CachedShadowElem>,
    screenshot_close_shadow_elem: Option<CachedShadowElem>,
    screenshot_options_shadow_elem: Option<CachedShadowElem>,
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
    screenshot_veil_elem: Option<PixelShaderElement>,
    topbar_ui_buf: Option<MemoryRenderBuffer>,
    dock_ui_buf: Option<MemoryRenderBuffer>,
    dock_icon_tex_cache: HashMap<(String, i32), TextureBuffer<GlesTexture>>,
    topbar_pixels: Vec<u8>,
    dock_pixels: Vec<u8>,
    popup_ui_buf: Option<MemoryRenderBuffer>,
    overlay_ui_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_hud_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_cap_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_options_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_hud_key: [i32; 11],
    screenshot_veil_key: [i32; 11],
    screenshot_veil_dirty: bool,
    screenshot_options_dirty: bool,
    screenshot_prefs: ScreenshotPrefs,
    cursor_theme: CursorTheme,
    pub ssd_cursor_override: Option<CursorShape>,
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
    silent_notif_apps: Vec<String>,
    notif_rules_trigger_tx: mpsc::Sender<()>,
    notif_rules_rx: mpsc::Receiver<(Option<Vec<String>>, Option<Vec<String>>)>,
    osd: Option<ActiveOsd>,
    osd_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_preview: Option<ActiveScreenshotPreview>,
    screenshot_preview_buf: Option<(Rect, MemoryRenderBuffer)>,
    screenshot_preview_drag: Option<ScreenshotPreviewDrag>,
    pending_screenshot_dnd: Option<ScreenshotDragRequest>,
    screenshot_dnd_ghost_buf: Option<(Rect, MemoryRenderBuffer)>,
    topbar_regions: Option<TopBarRegions>,
    dock_mag_ramp: f32,
    dock_mag_target: f32,
    dock_mag_focus_x: f32,
    dock_mag_target_x: f32,
    dock_hide_offset: f32,
    dock_last_tick: Instant,
    dock_leave_at: Option<Instant>,
    dock_pressed_idx: Option<usize>,
    dock_drag: Option<DockDragState>,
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
    launcher_item_count: usize,
    launcher_folder_len: usize,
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
    pub pending_focus_window_key: Option<u64>,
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
    wake: WakeSignal,
}

fn load_effective_silent_notif_apps(path: &std::path::Path) -> Vec<String> {
    let defaults = rage_sys::desktop_apps::scan_self_voicing_notif_identifiers();
    rage_theme::load_effective_silent_notif_apps_from(path, &defaults)
}

fn file_mtime_secs(path: &std::path::Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .and_then(|t| t.duration_since(UNIX_EPOCH).map_err(|_| std::io::Error::other("time")))
        .map(|d| d.as_secs() as i64)
        .unwrap_or(-1)
}

fn spawn_notif_rules_watcher(
    wake: WakeSignal,
) -> (
    mpsc::Sender<()>,
    mpsc::Receiver<(Option<Vec<String>>, Option<Vec<String>>)>,
) {
    let (trig_tx, trig_rx) = mpsc::channel::<()>();
    let (res_tx, res_rx) = mpsc::channel::<(Option<Vec<String>>, Option<Vec<String>>)>();
    if !cfg!(test) {
        std::thread::spawn(move || {
            rage_sys::scheduler::apply_background_priority_current_thread();
            let mut muted_mtime = i64::MIN;
            let mut silent_mtime = i64::MIN;
            let mut last_check = Instant::now() - Duration::from_secs(10);
            loop {
                if last_check.elapsed() >= Duration::from_secs(1) {
                    last_check = Instant::now();
                    let next_muted = rage_theme::notif_rules_path().and_then(|p| {
                        let mt = file_mtime_secs(&p);
                        if mt != muted_mtime {
                            muted_mtime = mt;
                            Some(rage_theme::load_muted_notif_apps_from(&p))
                        } else {
                            None
                        }
                    });
                    let next_silent = rage_theme::notif_sound_rules_path().and_then(|p| {
                        let mt = file_mtime_secs(&p);
                        if mt != silent_mtime {
                            silent_mtime = mt;
                            Some(load_effective_silent_notif_apps(&p))
                        } else {
                            None
                        }
                    });
                    if next_muted.is_some() || next_silent.is_some() {
                        if res_tx.send((next_muted, next_silent)).is_ok() {
                            wake.notify();
                        } else {
                            break;
                        }
                    }
                }
                if trig_rx.recv().is_err() {
                    break;
                }
                while trig_rx.try_recv().is_ok() {}
            }
        });
    }
    (trig_tx, res_rx)
}

impl ShellState {
    #[cfg(test)]
    pub fn new(theme: &RageTheme) -> Self {
        Self::new_with_wake(theme, WakeSignal::default())
    }

    pub fn new_with_wake(theme: &RageTheme, wake: WakeSignal) -> Self {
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
            let wake_v = wake.clone();
            std::thread::spawn(move || {
                if let Some(aud) = get_sink_volume() {
                    let v = if aud.muted { 0.0 } else { aud.volume.clamp(0.0, 1.0) };
                    if init_vol_tx.send(v).is_ok() {
                        wake_v.notify();
                    }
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
        let power_rx = spawn_power_watcher(init_batt, wake.clone());
        let init_net = NetworkBarStatus {
            wifi_connected: model.wifi_connected,
            ethernet_connected: model.ethernet_connected,
            wifi_signal_pct: model.wifi_signal_pct,
        };
        let net_rx = spawn_network_watcher(init_net, wake.clone());
        let (wifi_scan_tx, wifi_scan_rx) = mpsc::channel();
        let (wifi_connect_tx, wifi_connect_rx) = mpsc::channel();
        let (power_profile_tx, power_profile_rx) = mpsc::channel();
        if !cfg!(test) {
            let w_tx = wifi_scan_tx.clone();
            let wake_w = wake.clone();
            std::thread::spawn(move || {
                let (en, nets) = scan_wifi_networks_nmcli();
                if w_tx.send((en, nets)).is_ok() {
                    wake_w.notify();
                }
            });
            let wake_p = wake.clone();
            std::thread::spawn(move || {
                let profile = futures_lite::future::block_on(get_power_profile_dbus()).or_else(|| {
                    let out = Command::new("powerprofilesctl").arg("get").output().ok()?;
                    out.status
                        .success()
                        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
                        .filter(|s| !s.is_empty())
                });
                if let Some(p) = profile {
                    if power_profile_tx.send(p).is_ok() {
                        wake_p.notify();
                    }
                }
            });
        }
        let (apps_tx, apps_rx) = mpsc::channel();
        let (notif_rules_trigger_tx, notif_rules_rx) = spawn_notif_rules_watcher(wake.clone());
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
            active_output: String::new(),
            outputs: HashMap::new(),
            active_gpu_id: 0,
            active_output_scale: (theme.prefs.display_scale_pct.clamp(100, 200) as f64) / 100.0,
            layout,
            model,
            apps,
            dock_slots: Vec::new(),
            dock_windows: Vec::new(),
            last_running_app_ids: Vec::new(),
            ui: UiInteraction::default(),
            open_menu: None,
            auth_model,
            polkit_prompt: None,
            pending_polkit_submit: None,
            pending_polkit_cancel: None,
            launcher_page: 0,
            launcher_folder_open: None,
            dock_auto_hide: theme.shell.dock_auto_hide,
            dock_magnify: theme.shell.dock_magnify,
            pinned_apps: load_pinned_apps(),
            backlights,
            fonts: FontCache::new(),
            shaders: None,
            blur_pipeline: BlurPipeline::default(),
            blur_tex: None,
            blur_commit: CommitCounter::default(),
            osd_glass_commit: CommitCounter::default(),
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
            screenshot_bar_id: Id::new(),
            screenshot_close_id: Id::new(),
            screenshot_options_id: Id::new(),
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
            screenshot_bar_shadow_elem: None,
            screenshot_close_shadow_elem: None,
            screenshot_options_shadow_elem: None,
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
            screenshot_veil_elem: None,
            topbar_ui_buf: None,
            dock_ui_buf: None,
            dock_icon_tex_cache: HashMap::new(),
            topbar_pixels: Vec::new(),
            dock_pixels: Vec::new(),
            popup_ui_buf: None,
            overlay_ui_buf: None,
            screenshot_hud_buf: None,
            screenshot_cap_buf: None,
            screenshot_options_buf: None,
            screenshot_hud_key: [0; 11],
            screenshot_veil_key: [0; 11],
            screenshot_veil_dirty: false,
            screenshot_options_dirty: false,
            screenshot_prefs: ScreenshotPrefs::default(),
            cursor_theme: CursorTheme::new(),
            ssd_cursor_override: None,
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
            muted_notif_apps: Vec::new(),
            silent_notif_apps: Vec::new(),
            notif_rules_trigger_tx,
            notif_rules_rx,
            osd: None,
            osd_buf: None,
            screenshot_preview: None,
            screenshot_preview_buf: None,
            screenshot_preview_drag: None,
            pending_screenshot_dnd: None,
            screenshot_dnd_ghost_buf: None,
            topbar_regions: None,
            dock_mag_ramp: 0.0,
            dock_mag_target: 0.0,
            dock_mag_focus_x: layout.dock.size.w as f32 * 0.5,
            dock_mag_target_x: layout.dock.size.w as f32 * 0.5,
            dock_hide_offset: 0.0,
            dock_last_tick: now,
            dock_leave_at: None,
            dock_pressed_idx: None,
            dock_drag: None,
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
            launcher_item_count: 0,
            launcher_folder_len: 0,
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
            wake,
        };
        state.rebuild_dock_slots(theme, &[]);
        state
    }

    fn init_output_shader_elements(&mut self, shaders: &ShellShaders) {
        self.wallpaper_elem = Some(PixelShaderElement::new(
            shaders.wallpaper.clone(),
            self.layout.fullscreen,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.topbar_elem = Some(PixelShaderElement::new(
            shaders.rounded_glass.clone(),
            self.layout.topbar,
            None,
            1.0,
            vec![],
            Kind::Unspecified,
        ));
        self.lock_elem = Some(PixelShaderElement::new(
            shaders.rounded_glass.clone(),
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
    }

    fn rebuild_overlay_shader_elements(&mut self, shaders: &ShellShaders, theme: &RageTheme) {
        self.window_shadows.clear();
        self.osd_shadow_elem = None;
        self.toast_shadow_elems.clear();
        self.screenshot_preview_shadow_elem = None;
        self.screenshot_bar_shadow_elem = None;
        self.screenshot_close_shadow_elem = None;
        self.screenshot_options_shadow_elem = None;
        self.switcher_shadow_elem = None;
        self.clipboard_shadow_elem = None;
        self.not_resp_shadow_elem = None;
        self.confirm_shadow_elem = None;
        self.wifi_modal_shadow_elem = None;
        self.folder_shadow_elem = None;
        self.dock_icon_tex_cache.clear();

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
        self.screenshot_veil_elem = Some(PixelShaderElement::new(
            shaders.screenshot_veil.clone(),
            self.layout.fullscreen,
            None,
            1.0,
            vec![
                Uniform::new("u_sel_rect", [0.0_f32, 0.0, 0.0, 0.0]),
                Uniform::new("u_pointer", [-1.0_f32, -1.0]),
                Uniform::new("u_accent", theme.palette().accent.to_array()),
                Uniform::new("u_flags", [0.0_f32, 0.0, 1.0, -1.0]),
            ],
            Kind::Unspecified,
        ));
    }

    pub fn init_shaders(&mut self, shaders: ShellShaders, theme: &RageTheme) {
        self.init_output_shader_elements(&shaders);
        self.rebuild_overlay_shader_elements(&shaders, theme);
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
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            rage_sys::scheduler::apply_background_priority_current_thread();
            let fp = applications_fingerprint();
            if force || fp != prev_fp {
                rage_ui::invalidate_missing_icons();
                let fresh = scan_applications();
                if tx.send((fp, fresh)).is_ok() {
                    wake.notify();
                }
            } else if tx.send((fp, Vec::new())).is_ok() {
                wake.notify();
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
            let items = self.build_launcher_items();
            let m = LauncherGridMetrics::compute(
                self.layout.launcher.size.w as f32,
                self.layout.launcher.size.h as f32,
            );
            let total_pages = items.len().div_ceil(m.per_page).max(1);
            if self.launcher_page >= total_pages {
                self.launcher_page = total_pages.saturating_sub(1);
            }
            if let Some(folder_idx) = self.launcher_folder_open {
                if !matches!(items.get(folder_idx), Some(LauncherGridItem::Folder { .. })) {
                    self.launcher_folder_open = None;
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
            let items = self.build_launcher_items();
            let m = LauncherGridMetrics::compute(
                self.layout.launcher.size.w as f32,
                self.layout.launcher.size.h as f32,
            );
            let total_pages = items.len().div_ceil(m.per_page).max(1);
            if self.launcher_page >= total_pages {
                self.launcher_page = total_pages.saturating_sub(1);
            }
            if let Some(folder_idx) = self.launcher_folder_open {
                if !matches!(items.get(folder_idx), Some(LauncherGridItem::Folder { .. })) {
                    self.launcher_folder_open = None;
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
            self.launcher_page = 0;
            self.launcher_folder_open = None;
            self.launcher_folder_len = 0;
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
    #[allow(dead_code)]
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

    /// Starts interactive screenshot selection using remembered mode and HUD options.
    pub fn begin_screenshot_interactive(
        &mut self,
        dest_path: String,
        include_pointer: bool,
        suppress_preview_card: bool,
    ) {
        let mode = if !suppress_preview_card && self.screenshot_prefs.has_custom {
            self.screenshot_prefs.last_mode
        } else {
            ScreenshotSelectMode::Region
        };
        let ptr = if !suppress_preview_card && self.screenshot_prefs.has_custom {
            self.screenshot_prefs.include_pointer
        } else {
            include_pointer
        };
        let delay = if !suppress_preview_card && self.screenshot_prefs.has_custom {
            self.screenshot_prefs.delay_secs
        } else {
            0
        };
        let save_target = if suppress_preview_card {
            ScreenshotSaveTarget::FileOnly
        } else if self.screenshot_prefs.has_custom {
            self.screenshot_prefs.save_target
        } else {
            ScreenshotSaveTarget::FileAndClipboard
        };
        self.begin_screenshot_select_configured(
            mode,
            dest_path,
            ptr,
            delay,
            save_target,
            suppress_preview_card,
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
        let show_floating_thumbnail = if suppress_preview_card {
            false
        } else if self.screenshot_prefs.has_custom {
            self.screenshot_prefs.show_floating_thumbnail
        } else {
            true
        };
        let remember_selection = if !suppress_preview_card && self.screenshot_prefs.has_custom {
            self.screenshot_prefs.remember_selection
        } else {
            true
        };
        let wf = self.output_size.w.max(1) as f32;
        let hf = self.output_size.h.max(1) as f32;
        let locked_rect = if mode == ScreenshotSelectMode::Region
            && !suppress_preview_card
            && remember_selection
        {
            clamp_remembered_region(self.screenshot_prefs.last_region, wf, hf)
        } else {
            None
        };
        self.screenshot_select = Some(ScreenshotSelectState {
            mode,
            dest_path,
            include_pointer,
            delay_secs,
            save_target,
            show_floating_thumbnail,
            remember_selection,
            suppress_preview_card,
            options_open: false,
            hovered_option: None,
            drag_start: None,
            drag_current: None,
            locked_rect,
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
        self.screenshot_options_dirty = false;
        self.overlay_dirty = true;
        self.screenshot_veil_dirty = true;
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
            self.screenshot_options_buf = None;
            self.screenshot_options_dirty = false;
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
            if !sel.suppress_preview_card {
                self.screenshot_prefs.has_custom = true;
                self.screenshot_prefs.last_mode = sel.mode;
                self.screenshot_prefs.delay_secs = sel.delay_secs;
                self.screenshot_prefs.include_pointer = sel.include_pointer;
                self.screenshot_prefs.save_target = sel.save_target;
                self.screenshot_prefs.show_floating_thumbnail = sel.show_floating_thumbnail;
                self.screenshot_prefs.remember_selection = sel.remember_selection;
                if sel.mode == ScreenshotSelectMode::Region {
                    self.screenshot_prefs.last_region = if sel.remember_selection {
                        crop
                    } else {
                        None
                    };
                }
            }
            self.completed_screenshot = Some(CompletedScreenshotSelection {
                path: sel.dest_path,
                crop,
                include_pointer: sel.include_pointer,
                save_target: sel.save_target,
                suppress_preview_card: sel.suppress_preview_card || !sel.show_floating_thumbnail,
                target_window_key,
            });
        }
        if self.overlay == ActiveOverlay::ScreenshotSelect {
            self.overlay = ActiveOverlay::None;
        }
        self.screenshot_options_buf = None;
        self.screenshot_options_dirty = false;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    fn apply_screenshot_option(&mut self, action: ScreenshotOptionAction) {
        let Some(sel) = &mut self.screenshot_select else {
            return;
        };
        match action {
            ScreenshotOptionAction::SaveTarget(t) => sel.save_target = t,
            ScreenshotOptionAction::Timer(d) => sel.delay_secs = d,
            ScreenshotOptionAction::ToggleFloatingThumbnail => {
                sel.show_floating_thumbnail = !sel.show_floating_thumbnail;
            }
            ScreenshotOptionAction::ToggleRememberSelection => {
                sel.remember_selection = !sel.remember_selection;
                if !sel.remember_selection {
                    self.screenshot_prefs.last_region = None;
                }
            }
            ScreenshotOptionAction::ToggleShowPointer => {
                sel.include_pointer = !sel.include_pointer;
            }
        }
        if !sel.suppress_preview_card {
            self.screenshot_prefs.has_custom = true;
            self.screenshot_prefs.delay_secs = sel.delay_secs;
            self.screenshot_prefs.include_pointer = sel.include_pointer;
            self.screenshot_prefs.save_target = sel.save_target;
            self.screenshot_prefs.show_floating_thumbnail = sel.show_floating_thumbnail;
            self.screenshot_prefs.remember_selection = sel.remember_selection;
        }
        self.screenshot_options_dirty = true;
        self.screenshot_veil_dirty = true;
        self.overlay_dirty = true;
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
        self.screenshot_preview_drag = None;
        self.pending_screenshot_dnd = None;
        self.screenshot_dnd_ghost_buf = None;
        if self.screenshot_preview.take().is_some() {
            self.screenshot_preview_buf = None;
            self.screenshot_preview_shadow_elem = None;
            self.screenshot_preview_dirty = false;
            self.backdrop_dirty = true;
            self.ui_dirty = true;
        }
    }

    /// Takes a pending Wayland DnD start request triggered by dragging the Quick Preview Card thumbnail.
    pub fn take_pending_screenshot_dnd(&mut self) -> Option<ScreenshotDragRequest> {
        self.pending_screenshot_dnd.take()
    }

    pub fn is_screenshot_dnd_active(&self) -> bool {
        self.screenshot_preview_drag.as_ref().is_some_and(|d| d.active)
    }

    pub fn update_screenshot_dnd_pos(&mut self, px: f32, py: f32) {
        if let Some(drag) = &mut self.screenshot_preview_drag {
            if drag.active && ((drag.cur_x - px).abs() >= 0.5 || (drag.cur_y - py).abs() >= 0.5) {
                drag.cur_x = px;
                drag.cur_y = py;
                self.ui_dirty = true;
            }
        }
    }

    pub fn set_screenshot_dnd_accepted(&mut self, accepted: bool) {
        if let Some(drag) = &mut self.screenshot_preview_drag {
            if drag.accepted != accepted {
                drag.accepted = accepted;
                self.ui_dirty = true;
            }
        }
    }

    pub fn finish_screenshot_preview_drag(&mut self, dropped: bool) {
        self.screenshot_preview_drag = None;
        self.pending_screenshot_dnd = None;
        self.screenshot_dnd_ghost_buf = None;
        if dropped {
            self.dismiss_screenshot_preview();
        } else {
            if let Some(preview) = &mut self.screenshot_preview {
                preview.created_at = Instant::now();
                preview.hovered = false;
            }
            self.screenshot_preview_dirty = true;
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

    pub fn set_dock_windows(&mut self, windows: Vec<DockWindowEntry>) {
        self.dock_windows = windows;
    }

    fn build_dock_options_popup_items(&self) -> Vec<PopupMenuItem> {
        vec![
            PopupMenuItem::toggle(
                "Auto-Hide Dock",
                self.dock_auto_hide,
                PopupAction::ToggleDockAutoHide,
            ),
            PopupMenuItem::toggle(
                "Magnification",
                self.dock_magnify,
                PopupAction::ToggleDockMagnify,
            ),
            PopupMenuItem::separator(),
            PopupMenuItem::item(
                "Dock Settings...",
                PopupAction::LaunchExec("rage-settings --tab dockdesktop".into()),
            ),
        ]
    }

    fn rebuild_open_popup_for_tag(&self, tag: &str) -> Option<Vec<PopupMenuItem>> {
        match tag {
            "wifi" => Some(self.build_wifi_popup_items()),
            "battery" => Some(self.build_battery_popup_items()),
            "kbd" => Some(self.build_keyboard_popup_items()),
            "dock:options" => Some(self.build_dock_options_popup_items()),
            _ => None,
        }
    }

    fn trigger_wifi_scan_async(&mut self) {
        if self.wifi_scan_in_flight || cfg!(test) {
            return;
        }
        self.wifi_scan_in_flight = true;
        let tx = self.wifi_scan_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let res = scan_wifi_networks_nmcli();
            if tx.send(res).is_ok() {
                wake.notify();
            }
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
            .is_some_and(|m| m.tag.starts_with("dock:"))
            || self.dock_drag.is_some();
        let mut waiting_dwell = false;
        let want_hidden = if !self.dock_auto_hide
            || self.overlay != ActiveOverlay::None
            || menu_open
            || at_bottom_edge
            || (self.dock_hide_offset <= 10.0 && in_dock_zone)
        {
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

            if !t.exiting && t.expire_ms > 0 && !t.hovered {
                t.elapsed_ms += dt_ms;
                let bucket = (t.elapsed_ms / 50.0).floor() as u32;
                if bucket != t.last_timer_bucket {
                    t.last_timer_bucket = bucket;
                }
                if t.elapsed_ms >= t.expire_ms as f32 {
                    t.exiting = true;
                    toasts_changed = true;
                    if t.transient && t.id != 0 {
                        expired_cmds.push(NotifShellCommand::Dismiss { id: t.id, reason: 1 });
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
        let mut osd_animating = false;
        let mut osd_buf_changed = false;
        if let Some(osd) = &mut self.osd {
            if now >= osd.expires_at {
                self.osd = None;
                self.osd_buf = None;
                self.osd_shadow_elem = None;
                self.osd_dirty = false;
                osd_changed = true;
                self.osd_glass_commit.increment();
            } else {
                if osd.anim_in < 0.999 {
                    let spring = (1.0 - (-dt / 0.045).exp()).clamp(0.08, 1.0);
                    osd.anim_in += (1.0 - osd.anim_in) * spring;
                    if osd.anim_in > 0.995 {
                        osd.anim_in = 1.0;
                    }
                    osd_animating = true;
                }
                let rem_ms = osd.expires_at.saturating_duration_since(now).as_secs_f32() * 1000.0;
                let fade_ms = (osd.fade_out_ms.max(1)) as f32;
                let exit_t = if rem_ms < fade_ms {
                    osd_animating = true;
                    (1.0 - (rem_ms / fade_ms)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let new_alpha = (osd.anim_in * 1.15).clamp(0.0, 1.0) * (1.0 - exit_t * exit_t);
                let new_y_off = -(1.0 - osd.anim_in) * 8.0 - exit_t * exit_t * 5.0;
                if (new_alpha - osd.alpha).abs() > 0.002 || (new_y_off - osd.y_offset).abs() > 0.05 {
                    osd.alpha = new_alpha;
                    osd.y_offset = new_y_off;
                    self.osd_glass_commit.increment();
                    osd_animating = true;
                }
                if let OsdKind::Meter {
                    value,
                    display_value,
                    ..
                } = &mut osd.kind
                {
                    if (*value - *display_value).abs() > 0.002 {
                        let fill_alpha = (1.0 - (-dt / 0.045).exp()).clamp(0.12, 1.0);
                        *display_value += (*value - *display_value) * fill_alpha;
                        if (*value - *display_value).abs() <= 0.002 {
                            *display_value = *value;
                        }
                        osd_buf_changed = true;
                        osd_animating = true;
                    }
                }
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

        while let Ok((next_muted, next_silent)) = self.notif_rules_rx.try_recv() {
            if let Some(m) = next_muted {
                self.muted_notif_apps = m;
            }
            if let Some(s) = next_silent {
                self.silent_notif_apps = s;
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
        if osd_changed || osd_buf_changed {
            self.osd_dirty = true;
        }
        dock_changed
            || ui_anim_active
            || waiting_dwell
            || hot_corner_waiting
            || overlay_changed
            || toasts_changed
            || osd_changed
            || osd_animating
            || osd_buf_changed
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

    pub fn take_switcher_commit(&mut self) -> Option<u64> {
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

    pub fn dismiss_not_responding_for(&mut self, window_key: u64) {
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
            let wake = self.wake.clone();
            std::thread::spawn(move || {
                let (ok, error_msg) = match futures_lite::future::block_on(
                    connect_wifi_network_dbus(&ssid, Some(&pass), false),
                ) {
                    Ok(()) => (true, None),
                    Err(e) => (false, (!e.is_empty()).then_some(e)),
                };
                if conn_tx
                    .send(WifiConnectResult {
                        ssid,
                        security,
                        ok,
                        error_msg,
                        was_saved_attempt: false,
                    })
                    .is_ok()
                {
                    wake.notify();
                }
                let res = scan_wifi_networks_nmcli();
                if scan_tx.send(res).is_ok() {
                    wake.notify();
                }
            });
        }
    }

    fn toast_rect_xy(out_w: i32, anim_x: f32, anim_y: f32, card_h: f32) -> Rect {
        let base_x = (out_w as f32 - (TOAST_WIDTH + 14.0)).max(12.0);
        Rect::new(base_x + anim_x, anim_y, TOAST_WIDTH, card_h.max(62.0))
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
        let (ow, oh) = self
            .osd
            .as_ref()
            .map(|o| (o.size.0 as f32, o.size.1 as f32))
            .unwrap_or((236.0, 46.0));
        let oy = self.layout.topbar.size.h as f32 + 10.0;
        let max_x = (self.output_size.w as f32 - ow - 14.0).max(12.0);
        let ox = if let Some(osd) = &self.osd {
            match osd.kind {
                OsdKind::Layout { .. } => self
                    .topbar_regions
                    .as_ref()
                    .map(|reg| (reg.kbd_btn.x + reg.kbd_btn.w * 0.5 - ow * 0.5).clamp(12.0, max_x))
                    .unwrap_or(max_x),
                OsdKind::Meter { .. } => self
                    .topbar_regions
                    .as_ref()
                    .map(|reg| (reg.cc_icon.x + reg.cc_icon.w * 0.5 - ow * 0.5).clamp(12.0, max_x))
                    .unwrap_or(max_x),
                OsdKind::Workspace { .. } | OsdKind::Status => max_x,
            }
        } else {
            max_x
        };
        Rect::new(ox, oy, ow, oh)
    }

    /// Returns the logical center point of the Dock slot matching `app_id`, falling back to the Dock center.
    pub fn dock_icon_center_for_app(&self, app_id: Option<&str>) -> Point<i32, Logical> {
        if let Some(id) = app_id {
            if let Some(slot) = self.dock_slots.iter().find(|s| {
                !s.is_divider
                    && dock_slot_key(s).is_some_and(|k| crate::handlers::app_ids_match(&k, id))
            }) {
                return Point::from((
                    (slot.rect.x + slot.rect.w * 0.5).round() as i32,
                    (slot.rect.y + slot.rect.h * 0.5).round() as i32,
                ));
            }
        }
        Point::from((
            self.layout.dock.loc.x + self.layout.dock.size.w / 2,
            self.layout.dock.loc.y + self.layout.dock.size.h / 2,
        ))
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
            || self.screenshot_veil_dirty
            || self.screenshot_options_dirty
            || self.toasts_dirty
            || self.osd_dirty
            || self.screenshot_preview_dirty
            || self.backdrop_dirty
            || (self.backdrop_content_dirty
                && self.last_backdrop_update.elapsed() >= Duration::from_millis(80))
            || (self.backdrop_stale && self.backdrop_promotion_needed())
            || (self.needs_medium_deep_tiers() && !self.backdrop_tiers_valid)
    }

    /// Computes how long the event loop may sleep when idle before the next shell timer expires.
    pub fn next_idle_timeout(&self) -> Duration {
        let mut max_wait = Duration::from_secs(1)
            .saturating_sub(self.last_clock_tick.elapsed())
            .clamp(Duration::from_millis(100), Duration::from_millis(1000));

        if self.hot_corner_enter.is_some() {
            max_wait = max_wait.min(Duration::from_millis(50));
        }
        if self.backdrop_content_dirty || (self.backdrop_stale && self.backdrop_promotion_needed())
        {
            max_wait = max_wait.min(Duration::from_millis(80));
        }
        if self.osd.as_ref().is_some_and(|o| o.is_animating(Instant::now())) {
            max_wait = max_wait.min(Duration::from_millis(16));
        } else if self.osd.is_some()
            || self.screenshot_preview.is_some()
            || !self.toasts.is_empty()
            || !self.dock_bounces.is_empty()
            || self.power_splash.is_some()
        {
            max_wait = max_wait.min(Duration::from_millis(100));
        }
        if self.overlay == ActiveOverlay::LockScreen
            || self.overlay == ActiveOverlay::Launcher
            || self.wifi_password.is_some()
        {
            max_wait = max_wait.min(Duration::from_millis(250));
        }
        max_wait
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
            self.show_layout_osd(&lbl);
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
        let max_chars = items
            .iter()
            .filter(|i| !i.is_separator)
            .map(|i| i.label.chars().count())
            .max()
            .unwrap_or(14) as f32;
        let width = (max_chars * 7.5 + 48.0).clamp(195.0, 300.0);
        let top_y = self.layout.topbar.size.h as f32 + 4.0;
        self.open_menu = Some(PopupMenu::new(
            tag,
            anchor_x - width * 0.5,
            top_y,
            width,
            self.output_size,
            items,
        ));
        self.popup_dirty = true;
        self.topbar_dirty = true;
        self.ui_dirty = true;
    }

    fn volume_icon(level: f32, muted: bool) -> IconKind {
        if muted || level <= 0.005 {
            IconKind::VolumeMuted
        } else if level <= 0.34 {
            IconKind::VolumeLow
        } else if level <= 0.67 {
            IconKind::VolumeMedium
        } else {
            IconKind::Volume
        }
    }

    fn push_osd(&mut self, icon: IconKind, label: String, mut kind: OsdKind, duration_ms: u64) {
        let (anim_in, alpha, y_offset) = if let Some(prev) = &self.osd {
            if let (
                OsdKind::Meter {
                    display_value: prev_disp,
                    ..
                },
                OsdKind::Meter {
                    display_value: new_disp,
                    ..
                },
            ) = (&prev.kind, &mut kind)
            {
                let prev_is_vol = matches!(
                    prev.icon,
                    IconKind::Volume | IconKind::VolumeLow | IconKind::VolumeMedium | IconKind::VolumeMuted
                );
                let next_is_vol = matches!(
                    icon,
                    IconKind::Volume | IconKind::VolumeLow | IconKind::VolumeMedium | IconKind::VolumeMuted
                );
                if (prev_is_vol && next_is_vol) || (prev.icon == icon) {
                    *new_disp = *prev_disp;
                }
            }
            (prev.anim_in, prev.alpha, prev.y_offset)
        } else {
            (0.0, 0.0, -8.0)
        };
        let mut osd = ActiveOsd {
            icon,
            label,
            kind,
            size: (224, 50),
            anim_in,
            alpha,
            y_offset,
            fade_out_ms: 220,
            expires_at: Instant::now() + Duration::from_millis(duration_ms),
        };
        osd.size = osd_capsule_size(&osd, &mut self.fonts);
        self.osd = Some(osd);
        self.osd_dirty = true;
        self.osd_glass_commit.increment();
    }

    pub fn show_osd(&mut self, icon: IconKind, label: impl Into<String>, value: Option<f32>) {
        let (kind, dur) = match value {
            Some(v) => {
                let c = v.clamp(0.0, 1.0);
                (
                    OsdKind::Meter {
                        value: c,
                        display_value: c,
                        muted: c <= 0.001,
                    },
                    1650,
                )
            }
            None => (OsdKind::Status, 1450),
        };
        self.push_osd(icon, label.into(), kind, dur);
    }

    pub fn show_meter_osd(
        &mut self,
        icon: IconKind,
        label: impl Into<String>,
        value: f32,
        muted: bool,
    ) {
        let v = value.clamp(0.0, 1.0);
        self.push_osd(
            icon,
            label.into(),
            OsdKind::Meter {
                value: v,
                display_value: v,
                muted,
            },
            1650,
        );
    }

    pub fn show_layout_osd(&mut self, code: &str) {
        let active_idx = if code.eq_ignore_ascii_case("RU") { 1 } else { 0 };
        let name = if active_idx == 1 { "Russian" } else { "English" };
        let upper = code.to_uppercase();
        self.push_osd(
            IconKind::Input,
            name.to_string(),
            OsdKind::Layout {
                active_idx,
                code: upper,
                name: name.to_string(),
            },
            1450,
        );
    }

    pub fn show_workspace_osd(&mut self, active: usize, total: usize, moved: bool) {
        let label = if moved {
            format!("Moved to Desktop {}", active + 1)
        } else {
            format!("Desktop {}", active + 1)
        };
        self.push_osd(
            IconKind::Desktop,
            label,
            OsdKind::Workspace {
                active,
                total: total.max(1),
            },
            1350,
        );
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        let next = (self.model.volume + delta).clamp(0.0, 1.0);
        self.model.volume = next;
        let _ = self.volume_tx.send((next, Some(false)));
        self.topbar_dirty = true;
        if self.overlay == ActiveOverlay::ControlCenter {
            self.overlay_dirty = true;
        }
        let muted = next <= 0.005;
        self.show_meter_osd(Self::volume_icon(next, muted), "Volume", next, muted);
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
        self.show_meter_osd(Self::volume_icon(next, muting), "Volume", next, muting);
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
        self.show_meter_osd(IconKind::Brightness, "Brightness", next, false);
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
        while let Ok((next_muted, next_silent)) = self.notif_rules_rx.try_recv() {
            if let Some(m) = next_muted {
                self.muted_notif_apps = m;
            }
            if let Some(s) = next_silent {
                self.silent_notif_apps = s;
            }
        }
        let _ = self.notif_rules_trigger_tx.send(());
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
        self.refresh_muted_notif_apps();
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
            .then(|| {
                load_image_file(Path::new(&rec.image_path), 96, 96, false)
                    .filter(|img| img.data.as_chunks::<4>().0.iter().any(|px| px[3] >= 8))
                    .map(Arc::new)
            })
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

        if self.is_screenshot_dnd_active() {
            return Some(CursorShape::Grabbing);
        }

        if self.overlay == ActiveOverlay::ScreenshotSelect {
            let wf = self.output_size.w.max(1) as f32;
            let hf = self.output_size.h.max(1) as f32;
            let tb = ScreenshotToolbarRegions::compute(wf, hf);
            let active_drag = self
                .screenshot_select
                .as_ref()
                .is_some_and(|s| s.drag_start.is_some() || s.active_handle.is_some());
            let dragging_over_bar = active_drag && py >= tb.bar.y - 12.0;
            if let Some(sel) = &self.screenshot_select {
                if sel.options_open {
                    let menu = ScreenshotOptionsMenu::compute(wf, &tb, sel);
                    if menu.hit_test(px, py).is_some() {
                        return Some(CursorShape::Pointer);
                    }
                    if menu.rect.contains(px, py) {
                        return Some(CursorShape::Default);
                    }
                }
                if !dragging_over_bar && (tb.bar.contains(px, py) || tb.close_pill.contains(px, py)) {
                    return Some(CursorShape::Pointer);
                }
                match sel.mode {
                    ScreenshotSelectMode::Fullscreen => return Some(CursorShape::Crosshair),
                    ScreenshotSelectMode::Window => return Some(CursorShape::Pointer),
                    ScreenshotSelectMode::Region => {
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
                }
            }
            return Some(CursorShape::Crosshair);
        }

        if self.overlay == ActiveOverlay::None && self.screenshot_preview.is_some() {
            let card = self.screenshot_preview_rect();
            if card.contains(px, py) {
                let reg = ScreenshotPreviewRegions::compute(card);
                if reg.thumb.contains(px, py) && !reg.close_btn.contains(px, py) {
                    return Some(CursorShape::Grab);
                }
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
            if let Some(shape) = self.ssd_cursor_override {
                return Some(shape);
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

    fn build_launcher_items(&self) -> Vec<LauncherGridItem> {
        let filtered = search_applications(&self.apps, &self.model.launcher_query);
        if !self.model.launcher_query.trim().is_empty() {
            return filtered
                .into_iter()
                .cloned()
                .map(LauncherGridItem::App)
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
                main_apps.push(LauncherGridItem::App(app.clone()));
            }
        }
        if utility_apps.len() >= 2 {
            main_apps.push(LauncherGridItem::Folder {
                title: "System Tools".into(),
                entries: utility_apps,
            });
        } else {
            main_apps.extend(utility_apps.into_iter().map(LauncherGridItem::App));
        }
        main_apps
    }

    fn swap_with_output_view(&mut self, view: &mut OutputShellView) {
        std::mem::swap(&mut self.output_size, &mut view.size);
        std::mem::swap(&mut self.active_output_scale, &mut view.scale);
        std::mem::swap(&mut self.active_gpu_id, &mut view.gpu_id);
        std::mem::swap(&mut self.layout, &mut view.layout);
        std::mem::swap(&mut self.shaders, &mut view.shaders);
        std::mem::swap(&mut self.blur_pipeline, &mut view.blur_pipeline);
        std::mem::swap(&mut self.blur_tex, &mut view.blur_tex);
        std::mem::swap(&mut self.blur_commit, &mut view.blur_commit);
        std::mem::swap(&mut self.wallpaper_elem, &mut view.wallpaper_elem);
        std::mem::swap(&mut self.wallpaper_buf, &mut view.wallpaper_buf);
        std::mem::swap(&mut self.wallpaper_loaded_key, &mut view.wallpaper_loaded_key);
        std::mem::swap(&mut self.topbar_scrim_buf, &mut view.topbar_scrim_buf);
        std::mem::swap(&mut self.topbar_ui_buf, &mut view.topbar_ui_buf);
        std::mem::swap(&mut self.topbar_pixels, &mut view.topbar_pixels);
        std::mem::swap(&mut self.topbar_elem, &mut view.topbar_elem);
        std::mem::swap(&mut self.lock_elem, &mut view.lock_elem);
        std::mem::swap(&mut self.night_color_elem, &mut view.night_color_elem);
        std::mem::swap(&mut self.topbar_dirty, &mut view.topbar_dirty);
        std::mem::swap(&mut self.backdrop_dirty, &mut view.backdrop_dirty);
        std::mem::swap(&mut self.backdrop_content_dirty, &mut view.backdrop_content_dirty);
        std::mem::swap(&mut self.backdrop_stale, &mut view.backdrop_stale);
        std::mem::swap(&mut self.backdrop_tiers_valid, &mut view.backdrop_tiers_valid);
        std::mem::swap(&mut self.last_backdrop_update, &mut view.last_backdrop_update);
        std::mem::swap(&mut self.backdrop_overlay_active, &mut view.backdrop_overlay_active);
        std::mem::swap(&mut self.backdrop_dock_was_hidden, &mut view.backdrop_dock_was_hidden);
        std::mem::swap(&mut self.topbar_id, &mut view.topbar_id);
        std::mem::swap(&mut self.lock_id, &mut view.lock_id);
    }

    pub(super) fn with_output_view<R>(
        &mut self,
        output_name: &str,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if output_name.is_empty()
            || output_name == self.active_output
            || !self.outputs.contains_key(output_name)
        {
            return f(self);
        }
        let Some(mut view) = self.outputs.remove(output_name) else {
            return f(self);
        };
        self.swap_with_output_view(&mut view);
        let res = f(self);
        self.swap_with_output_view(&mut view);
        self.outputs.insert(output_name.to_string(), view);
        res
    }

    fn sync_output_uniforms(&mut self, theme: &RageTheme) {
        let palette = theme.palette();
        let glass = palette.shell_glass_bg.to_array();
        let is_dark = if matches!(theme.mode, ThemeMode::Dark) { 1.0_f32 } else { 0.0_f32 };
        if let Some(wp) = &mut self.wallpaper_elem {
            wp.resize(self.layout.fullscreen, None);
            wp.update_uniforms(vec![
                Uniform::new("u_dark", is_dark),
                Uniform::new("u_preset", 0.0_f32),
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
    }

    /// Registers or updates a physical/virtual output's shell view and GPU shaders without overwriting other GPUs.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_output(
        &mut self,
        name: &str,
        size: Size<i32, Logical>,
        scale: f64,
        is_primary: bool,
        gpu_id: u64,
        shaders: Option<&ShellShaders>,
        theme: &RageTheme,
    ) {
        let eff_scale = scale.max(0.5);
        let dock_count = self.dock_slots.len().max(DEFAULT_DOCK_ICON_COUNT);
        if self.active_output.is_empty() {
            self.active_output = name.to_string();
            self.outputs.insert(
                name.to_string(),
                OutputShellView::empty(name, size, eff_scale, is_primary, gpu_id, theme, dock_count),
            );
            self.active_output_scale = eff_scale;
            self.active_gpu_id = gpu_id;
            if let Some(sh) = shaders {
                self.output_size = size;
                self.init_shaders(sh.clone(), theme);
            } else {
                self.sync_theme_and_size(theme, size);
            }
            return;
        }

        if let Some(meta) = self.outputs.get_mut(name) {
            meta.size = size;
            meta.scale = eff_scale;
            meta.is_primary = is_primary;
            meta.gpu_id = gpu_id;
            meta.layout = ShellLayout::compute(theme, size, dock_count);
        } else {
            self.outputs.insert(
                name.to_string(),
                OutputShellView::empty(name, size, eff_scale, is_primary, gpu_id, theme, dock_count),
            );
        }

        if self.active_output == name {
            let gpu_changed = self.active_gpu_id != gpu_id;
            self.active_output_scale = eff_scale;
            self.active_gpu_id = gpu_id;
            if let Some(sh) = shaders {
                if self.shaders.is_none() || gpu_changed {
                    self.output_size = size;
                    self.init_shaders(sh.clone(), theme);
                    return;
                }
            }
            self.sync_theme_and_size(theme, size);
        } else {
            self.with_output_view(name, |s| {
                let gpu_changed = s.active_gpu_id != gpu_id;
                s.output_size = size;
                s.active_output_scale = eff_scale;
                s.active_gpu_id = gpu_id;
                s.layout = ShellLayout::compute(theme, size, dock_count);
                if let Some(sh) = shaders {
                    if s.shaders.is_none() || gpu_changed {
                        s.init_output_shader_elements(sh);
                        s.shaders = Some(sh.clone());
                    }
                }
                s.ensure_wallpaper_loaded(theme);
                s.sync_output_uniforms(theme);
                s.topbar_dirty = true;
                s.backdrop_dirty = true;
                s.blur_commit.increment();
            });
        }
    }

    /// Switches the active interactive shell output (hosting dock, launcher, and panels).
    pub fn set_active_output(&mut self, name: &str, theme: &RageTheme) -> bool {
        if name.is_empty() || self.active_output == name || !self.outputs.contains_key(name) {
            return false;
        }
        let prev_gpu_id = self.active_gpu_id;
        let old_active = self.active_output.clone();
        let dock_count = self.dock_slots.len().max(DEFAULT_DOCK_ICON_COUNT);
        if let Some(mut next_view) = self.outputs.remove(name) {
            let next_meta_size = next_view.size;
            let next_meta_scale = next_view.scale;
            let next_meta_primary = next_view.is_primary;
            let next_meta_gpu = next_view.gpu_id;
            if !old_active.is_empty() {
                let mut old_view = self.outputs.remove(&old_active).unwrap_or_else(|| {
                    OutputShellView::empty(
                        &old_active,
                        self.output_size,
                        self.active_output_scale,
                        false,
                        self.active_gpu_id,
                        theme,
                        dock_count,
                    )
                });
                let old_is_primary = old_view.is_primary;
                self.swap_with_output_view(&mut old_view);
                old_view.is_primary = old_is_primary;
                self.outputs.insert(old_active, old_view);
            }
            self.swap_with_output_view(&mut next_view);
            self.active_output = name.to_string();
            self.outputs.insert(
                name.to_string(),
                OutputShellView::empty(
                    name,
                    next_meta_size,
                    next_meta_scale,
                    next_meta_primary,
                    next_meta_gpu,
                    theme,
                    dock_count,
                ),
            );
            if prev_gpu_id != self.active_gpu_id {
                if let Some(sh) = self.shaders.clone() {
                    self.rebuild_overlay_shader_elements(&sh, theme);
                }
            }
            self.sync_theme_and_size(theme, self.output_size);
            return true;
        }
        false
    }

    /// Removes a disconnected output's resources, migrating `active_output` if needed.
    pub fn remove_output(&mut self, name: &str, theme: &RageTheme) {
        if name == self.active_output {
            let replacement = self
                .outputs
                .iter()
                .filter(|(k, _)| k.as_str() != name)
                .max_by_key(|(_, v)| v.is_primary)
                .map(|(k, _)| k.clone());
            if let Some(next) = replacement {
                let _ = self.set_active_output(&next, theme);
            } else {
                self.active_output.clear();
            }
        }
        self.outputs.remove(name);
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
        if let Some(meta) = self.outputs.get_mut(&self.active_output) {
            meta.size = output_size;
            meta.scale = self.active_output_scale;
            meta.layout = self.layout.clone();
        }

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
        if let Some(elem) = &mut self.screenshot_veil_elem {
            elem.resize(self.layout.fullscreen, None);
        }
        self.screenshot_hud_key = [0; 11];
        self.screenshot_veil_dirty = true;
        self.ui_dirty = true;
        self.toasts_dirty = true;
        self.osd_dirty = true;
        self.backdrop_dirty = true;
        self.blur_commit.increment();
        self.osd_glass_commit.increment();

        let other_names: Vec<String> = self
            .outputs
            .keys()
            .filter(|k| k.as_str() != self.active_output)
            .cloned()
            .collect();
        let slot_count = self.dock_slots.len().max(DEFAULT_DOCK_ICON_COUNT);
        for other_name in other_names {
            self.with_output_view(&other_name, |s| {
                s.layout = ShellLayout::compute(theme, s.output_size, slot_count);
                s.ensure_wallpaper_loaded(theme);
                s.sync_output_uniforms(theme);
                s.topbar_dirty = true;
                s.backdrop_dirty = true;
                s.blur_commit.increment();
            });
        }
    }

    /// Returns a fullscreen warm amber Night Color veil element when enabled in preferences.
    pub fn night_color_element(&self) -> Option<ShellRenderElement> {
        if !self.model.night_color {
            return None;
        }
        self.night_color_elem.clone().map(ShellRenderElement::Glass)
    }

    /// Returns the Night Color veil element sized for `output_name`.
    pub fn night_color_element_for_output(&self, output_name: &str) -> Option<ShellRenderElement> {
        if !self.model.night_color {
            return None;
        }
        if output_name != self.active_output {
            if let Some(view) = self.outputs.get(output_name) {
                return view.night_color_elem.clone().map(ShellRenderElement::Glass);
            }
        }
        self.night_color_elem.clone().map(ShellRenderElement::Glass)
    }

    /// Returns the lockscreen blur/dim backdrop element for `output_name`.
    pub fn lock_backdrop_element_for_output(&self, output_name: &str) -> Option<ShellRenderElement> {
        if output_name != self.active_output {
            if let Some(view) = self.outputs.get(output_name) {
                if let (Some(backdrops), Some(shaders)) = (&view.blur_tex, &view.shaders) {
                    return Some(ShellRenderElement::Frosted(BlurredGlassElement {
                        id: view.lock_id.clone(),
                        commit: view.blur_commit,
                        area: view.layout.fullscreen,
                        output_size: view.size,
                        tex: backdrops.deep.clone(),
                        program: shaders.frosted_panel.clone(),
                        bg_color: [0.06, 0.08, 0.12, 0.44],
                        border_color: [0.0; 4],
                        radius: 0.0,
                        border_width: 0.0,
                        glass_params: [0.0, 0.0, 1.15, 0.0],
                        lens_params: [1.0, 1.0, 1.0, 0.0],
                        pointer_local: [0.0; 4],
                        alpha: 1.0,
                    }));
                }
                return view.lock_elem.clone().map(ShellRenderElement::Glass);
            }
        }
        if let (Some(backdrops), Some(shaders)) = (&self.blur_tex, &self.shaders) {
            return Some(ShellRenderElement::Frosted(BlurredGlassElement {
                id: self.lock_id.clone(),
                commit: self.blur_commit,
                area: self.layout.fullscreen,
                output_size: self.output_size,
                tex: backdrops.deep.clone(),
                program: shaders.frosted_panel.clone(),
                bg_color: [0.06, 0.08, 0.12, 0.44],
                border_color: [0.0; 4],
                radius: 0.0,
                border_width: 0.0,
                glass_params: [0.0, 0.0, 1.15, 0.0],
                lens_params: [1.0, 1.0, 1.0, 0.0],
                pointer_local: [0.0; 4],
                alpha: 1.0,
            }));
        }
        self.lock_elem.clone().map(ShellRenderElement::Glass)
    }

    /// Renders shell chrome elements scoped to `output_name`: full interactive UI on `active_output`,
    /// or TopBar + frosted scrim on secondary outputs.
    pub fn render_elements_for_output(
        &mut self,
        output_name: &str,
        renderer: &mut GlesRenderer,
        theme: &RageTheme,
        output_scale: f64,
        hide_chrome: bool,
    ) -> Vec<ShellRenderElement> {
        if output_name.is_empty()
            || output_name == self.active_output
            || !self.outputs.contains_key(output_name)
        {
            return if hide_chrome {
                Vec::new()
            } else {
                self.render_elements(renderer, theme, output_scale)
            };
        }
        if hide_chrome {
            return Vec::new();
        }
        self.with_output_view(output_name, |s| {
            s.tick_clock();
            if s.topbar_dirty || s.topbar_ui_buf.is_none() {
                let (tb_buf, _) = render_topbar_buffer_into(
                    &s.layout,
                    theme,
                    &mut s.fonts,
                    &s.model,
                    ActiveOverlay::None,
                    None,
                    s.user_avatar.as_ref(),
                    -1.0,
                    -1.0,
                    &mut s.topbar_pixels,
                );
                s.topbar_ui_buf = Some(tb_buf);
                s.topbar_dirty = false;
            }
            let palette = theme.palette();
            let is_dark = matches!(theme.mode, ThemeMode::Dark);
            let topbar_tint = if is_dark { [0.14, 0.16, 0.19, 0.30] } else { [0.80, 0.84, 0.88, 0.18] };
            let flat_blur_optics = [0.0_f32, 0.0, 1.15, 0.0];
            let flat_lens = [1.0_f32, 1.0, 1.0, 0.0];
            let mut out = Vec::with_capacity(4);
            if let Some(buf) = &s.topbar_ui_buf {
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
            if let Some(scrim) = &s.topbar_scrim_buf {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((0.0, 0.0)),
                    scrim,
                    None,
                    None,
                    Some(Size::from((s.output_size.w.max(1), 96))),
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
            } else if let Some(el) = s.make_frosted_panel(
                s.topbar_id.clone(),
                s.layout.topbar,
                topbar_tint,
                palette.separator.to_array(),
                0.0,
                0.5,
                flat_blur_optics,
                flat_lens,
                BackdropTier::Crisp,
                s.topbar_elem.as_ref(),
            ) {
                out.push(el);
            }
            out
        })
    }

    /// Generates 3-lobe Gaussian-style GPU drop-shadow elements behind each mapped Wayland window,
    /// Builds or reuses a cached per-window drop shadow for `frame_rect` keyed by `wkey`.
    pub fn window_shadow_element_for(
        &mut self,
        wkey: u64,
        frame_rect: Rectangle<i32, Logical>,
        is_active: bool,
        theme: &RageTheme,
        alpha: f32,
    ) -> Option<PixelShaderElement> {
        let shaders = self.shaders.as_ref()?;
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let radius = theme.geometry.window_radius;
        let a = alpha.clamp(0.0, 1.0);
        let (spread, pad, base_opacity, base_contact, offset_y) = if is_active {
            (26.0_f32, 26_i32, if is_dark { 0.42 } else { 0.24 }, 0.85_f32, 6)
        } else {
            (18.0_f32, 18_i32, if is_dark { 0.24 } else { 0.14 }, 0.40_f32, 3)
        };
        let opacity = base_opacity * a;
        let contact = base_contact * a;
        let area = expand_rect(frame_rect, pad, offset_y);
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
        Some(elem)
    }

    /// Drops cached window drop shadows for windows that are no longer mapped.
    pub fn retain_window_shadows(&mut self, active_keys: &[u64]) {
        self.window_shadows.retain(|k, _| active_keys.contains(k));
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
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let ok = verify_user_password(&username, &password);
            if tx.send(ok).is_ok() {
                wake.notify();
            }
        });
    }

    fn launcher_hover_target(&self, px: f32, py: f32) -> Option<usize> {
        let w = self.layout.launcher.size.w as f32;
        let h = self.layout.launcher.size.h as f32;
        let m = LauncherGridMetrics::compute(w, h);
        if self.launcher_folder_open.is_some() {
            let fcols = m.cols.clamp(2, 4);
            let len = self.launcher_folder_len.max(1);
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
            if c < m.cols
                && r < m.rows
                && (lx - c as f32 * step_x) <= m.cell_w
                && (ly - r as f32 * step_y) <= m.cell_h
            {
                let slot = r * m.cols + c;
                if self.launcher_item_count == 0
                    || self.launcher_page * m.per_page + slot < self.launcher_item_count
                {
                    return Some(slot);
                }
            }
        }
        if self.launcher_item_count > m.per_page && (py - m.dots_y).abs() <= 14.0 {
            let total_pages = self.launcher_item_count.div_ceil(m.per_page).max(1);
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

        if let Some(drag) = self.dock_drag.as_mut() {
            drag.cur_x = px;
            drag.cur_y = py;
            self.ui.pointer_x = px;
            self.ui.pointer_y = py;
            if !drag.active && (px - drag.start_x).hypot(py - drag.start_y) >= 8.0 {
                drag.active = true;
                self.dock_pressed_idx = None;
                self.dock_mag_target = 0.0;
            }
            if drag.active {
                drag.will_unpin = py < self.layout.dock.loc.y as f32 - 72.0;
                let app_id = drag.app_id.clone();
                let will_unpin = drag.will_unpin;
                if !will_unpin && self.pinned_apps.len() > 1 {
                    if let Some(cur_pin) = self
                        .pinned_apps
                        .iter()
                        .position(|p| dock::dock_app_matches(&app_id, p))
                    {
                        let pinned_count = self.pinned_apps.len();
                        let mut target_pin = cur_pin;
                        let mut best_dist = f32::MAX;
                        for p_idx in 0..pinned_count {
                            if let Some(slot) = self.dock_slots.get(1 + p_idx) {
                                let cx = slot.rect.x + slot.rect.w * 0.5;
                                let dist = (px - cx).abs();
                                if dist < best_dist {
                                    best_dist = dist;
                                    target_pin = p_idx;
                                }
                            }
                        }
                        if target_pin != cur_pin {
                            let moved = self.pinned_apps.remove(cur_pin);
                            self.pinned_apps.insert(target_pin, moved);
                            if let Some(d) = self.dock_drag.as_mut() {
                                d.slot_idx = 1 + target_pin;
                            }
                            let running = self.last_running_app_ids.clone();
                            self.rebuild_dock_slots(theme, &running);
                        }
                    }
                }
                self.dock_leave_at = None;
                self.dock_dirty = true;
                self.blur_commit.increment();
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
            .is_some_and(|m| m.tag.starts_with("dock:"))
            || self.dock_drag.is_some();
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
                let hud_hov = screenshot_hud_hover_index(&self.layout, px, py)
                    .map(|i| i as i32)
                    .unwrap_or(-1);
                if let Some(sel) = &mut self.screenshot_select {
                    if sel.countdown_until.is_some() {
                        return true;
                    }
                    if sel.options_open {
                        let menu = ScreenshotOptionsMenu::compute(wf, &tb, sel);
                        let next_opt = menu.hit_test(px, py).map(|(i, _)| i);
                        if next_opt != sel.hovered_option {
                            sel.hovered_option = next_opt;
                            self.screenshot_options_dirty = true;
                        }
                        if hud_hov != self.screenshot_hud_key[7] {
                            self.screenshot_veil_dirty = true;
                        }
                        return true;
                    }
                    if sel.active_handle.is_some() {
                        sel.apply_handle_drag(px, py, wf, hf);
                        self.overlay_dirty = true;
                        self.screenshot_veil_dirty = true;
                    } else if sel.mode == ScreenshotSelectMode::Region && sel.drag_start.is_some() {
                        sel.drag_current = Some((px, py));
                        self.overlay_dirty = true;
                        self.screenshot_veil_dirty = true;
                    } else {
                        let on_pill = sel.mode == ScreenshotSelectMode::Region
                            && sel
                                .locked_rect
                                .is_some_and(|r| region_capture_pill_rect(r, wf, hf).contains(px, py));
                        let in_hud = tb.bar.contains(px, py) || tb.close_pill.contains(px, py) || on_pill;
                        let next_hov = if sel.mode == ScreenshotSelectMode::Region && !in_hud {
                            sel.locked_rect
                                .and_then(|r| hit_test_region_handle(r, px, py))
                        } else {
                            None
                        };
                        if next_hov != sel.hovered_handle {
                            sel.hovered_handle = next_hov;
                            self.screenshot_veil_dirty = true;
                        }
                        if on_pill || (self.last_overlay_hovered && !in_hud) {
                            self.overlay_dirty = true;
                        }
                        if hud_hov != self.screenshot_hud_key[7] {
                            self.screenshot_veil_dirty = true;
                        }
                        self.last_overlay_hovered = on_pill;
                        if sel.mode == ScreenshotSelectMode::Region && sel.locked_rect.is_none() {
                            self.screenshot_veil_dirty = true;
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
        if let Some(drag) = &mut self.screenshot_preview_drag {
            drag.cur_x = px;
            drag.cur_y = py;
            if !drag.active && (px - drag.start_x).hypot(py - drag.start_y) >= 6.0 {
                drag.active = true;
                self.pending_screenshot_dnd = Some(ScreenshotDragRequest {
                    path: drag.path.clone(),
                });
                self.screenshot_preview_dirty = true;
            }
            if drag.active {
                self.ui_dirty = true;
            }
            return true;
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
        if let Some(drag) = self.screenshot_preview_drag.take() {
            self.screenshot_dnd_ghost_buf = None;
            if !drag.active {
                self.dismiss_screenshot_preview();
                return Some(ShellClickResult {
                    consumed: true,
                    launch_args: Some((
                        "rage-screenshot".into(),
                        vec!["--edit".into(), drag.path.to_string_lossy().into_owned()],
                    )),
                    ..Default::default()
                });
            }
            self.finish_screenshot_preview_drag(false);
            return None;
        }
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
        if let Some(drag) = self.dock_drag.take() {
            self.dock_pressed_idx = None;
            self.dock_dirty = true;
            self.blur_commit.increment();
            if drag.active {
                if drag.will_unpin {
                    let app_id = drag.app_id;
                    self.pinned_apps
                        .retain(|p| !dock::dock_app_matches(&app_id, p));
                    dock::save_pinned_apps(&self.pinned_apps);
                    let running = self.last_running_app_ids.clone();
                    self.rebuild_dock_slots(theme, &running);
                } else {
                    dock::save_pinned_apps(&self.pinned_apps);
                }
                return None;
            }
            if !drag.was_running {
                self.dock_bounces.insert(
                    drag.app_id.clone(),
                    DockBounce {
                        started: Instant::now(),
                        launching: true,
                        stop_at: None,
                    },
                );
            }
            self.overlay = ActiveOverlay::None;
            self.ui_dirty = true;
            return Some(ShellClickResult {
                consumed: true,
                dock_click_app_id: Some(drag.app_id),
                launch_exec: Some(drag.exec),
                ..Default::default()
            });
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
        if self.overlay == ActiveOverlay::Launcher && self.launcher_folder_open.is_none() {
            let items = self.build_launcher_items();
            let m = LauncherGridMetrics::compute(
                self.layout.launcher.size.w as f32,
                self.layout.launcher.size.h as f32,
            );
            let total_pages = items.len().div_ceil(m.per_page).max(1);
            if delta_y > 0.0 && self.launcher_page + 1 < total_pages {
                self.launcher_page += 1;
                self.ui_dirty = true;
            } else if delta_y < 0.0 && self.launcher_page > 0 {
                self.launcher_page -= 1;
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
                if let Some(sel) = &mut self.screenshot_select {
                    if sel.options_open {
                        sel.options_open = false;
                        sel.hovered_option = None;
                        self.screenshot_options_dirty = true;
                        self.screenshot_veil_dirty = true;
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                }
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

            if self
                .screenshot_select
                .as_ref()
                .is_some_and(|s| s.options_open)
            {
                let opt_menu = self
                    .screenshot_select
                    .as_ref()
                    .map(|sel| ScreenshotOptionsMenu::compute(wf, &tb, sel));
                if let Some(menu) = opt_menu {
                    if let Some((_, action)) = menu.hit_test(px, py) {
                        self.apply_screenshot_option(action);
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                    if menu.rect.contains(px, py) {
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
                }
                if let Some(sel) = &mut self.screenshot_select {
                    sel.options_open = false;
                    sel.hovered_option = None;
                    self.screenshot_options_dirty = true;
                    self.screenshot_veil_dirty = true;
                }
                if tb.options_btn.contains(px, py)
                    || (!tb.bar.contains(px, py) && !tb.close_pill.contains(px, py))
                {
                    return ShellClickResult {
                        consumed: true,
                        ..Default::default()
                    };
                }
            }

            if tb.cancel_btn.contains(px, py) {
                self.cancel_screenshot_select();
            } else if tb.fullscreen_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.mode = ScreenshotSelectMode::Fullscreen;
                    sel.drag_start = None;
                    sel.drag_current = None;
                    sel.active_handle = None;
                    sel.hovered_handle = None;
                    self.overlay_dirty = true;
                    self.screenshot_veil_dirty = true;
                }
            } else if tb.region_btn.contains(px, py) {
                let remembered = self.screenshot_prefs.last_region;
                if let Some(sel) = &mut self.screenshot_select {
                    sel.mode = ScreenshotSelectMode::Region;
                    sel.drag_start = None;
                    sel.drag_current = None;
                    sel.active_handle = None;
                    if sel.locked_rect.is_none() && sel.remember_selection {
                        sel.locked_rect = clamp_remembered_region(remembered, wf, hf);
                    }
                    self.overlay_dirty = true;
                    self.screenshot_veil_dirty = true;
                }
            } else if tb.window_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.mode = ScreenshotSelectMode::Window;
                    sel.drag_start = None;
                    sel.drag_current = None;
                    sel.active_handle = None;
                    sel.hovered_handle = None;
                    self.overlay_dirty = true;
                    self.screenshot_veil_dirty = true;
                }
            } else if tb.options_btn.contains(px, py) {
                if let Some(sel) = &mut self.screenshot_select {
                    sel.options_open = !sel.options_open;
                    sel.hovered_option = None;
                    self.screenshot_options_dirty = true;
                    self.screenshot_veil_dirty = true;
                }
            } else if tb.capture_btn.contains(px, py) {
                let target = self.screenshot_select.as_ref().and_then(|sel| match sel.mode {
                    ScreenshotSelectMode::Fullscreen => Some((None, None)),
                    ScreenshotSelectMode::Region => sel.locked_rect.map(|r| (Some(r), None)),
                    ScreenshotSelectMode::Window => sel
                        .hovered_window_rect
                        .map(|r| (Some(r), sel.hovered_window_key)),
                });
                if let Some((crop, wkey)) = target {
                    self.request_screenshot_capture(crop, wkey);
                }
            } else if tb.bar.contains(px, py) || tb.close_pill.contains(px, py) {
                // Absorb click on HUD pill body.
            } else if let Some(mode) = self.screenshot_select.as_ref().map(|s| s.mode) {
                match mode {
                    ScreenshotSelectMode::Fullscreen => {
                        self.request_screenshot_capture(None, None);
                    }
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
                            self.screenshot_veil_dirty = true;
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
                    if reg.edit_btn.contains(px, py) {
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
                    if reg.thumb.contains(px, py) {
                        self.screenshot_preview_drag = Some(ScreenshotPreviewDrag {
                            path,
                            thumbnail: preview.thumbnail.clone(),
                            start_x: px,
                            start_y: py,
                            cur_x: px,
                            cur_y: py,
                            active: false,
                            accepted: false,
                        });
                        return ShellClickResult {
                            consumed: true,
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
                            let matching_wins: Vec<&DockWindowEntry> = self
                                .dock_windows
                                .iter()
                                .filter(|w| dock::dock_app_matches(&w.app_id, app_id))
                                .collect();
                            if slot_clone.running {
                                if matching_wins.len() > 1 {
                                    for w in matching_wins.iter().take(8) {
                                        let label = if w.focused {
                                            format!("✓ {}", w.title)
                                        } else if w.minimized {
                                            format!("− {}", w.title)
                                        } else {
                                            w.title.clone()
                                        };
                                        items.push(PopupMenuItem::item(
                                            label,
                                            PopupAction::FocusWindow(w.key),
                                        ));
                                    }
                                    items.push(PopupMenuItem::separator());
                                }
                                items.push(PopupMenuItem::item(
                                    "New Window",
                                    PopupAction::LaunchExec(exec.clone()),
                                ));
                                if !matching_wins.is_empty()
                                    && matching_wins.iter().all(|w| w.minimized)
                                {
                                    items.push(PopupMenuItem::item(
                                        "Show",
                                        PopupAction::FocusApp(app_id.clone()),
                                    ));
                                } else {
                                    items.push(PopupMenuItem::item(
                                        "Hide",
                                        PopupAction::MinimizeApp(app_id.clone()),
                                    ));
                                }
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
                            items.push(PopupMenuItem::item(
                                "Open Trash",
                                PopupAction::LaunchExec("rage-files --trash".into()),
                            ));
                            let trash_empty = list_trash().map(|v| v.is_empty()).unwrap_or(true);
                            if trash_empty {
                                items.push(PopupMenuItem::disabled("Empty Trash"));
                            } else {
                                items.push(PopupMenuItem::destructive(
                                    "Empty Trash",
                                    PopupAction::EmptyTrash,
                                ));
                            }
                        }
                        DockAction::Divider => {}
                    }
                    let has_win_list = items
                        .iter()
                        .any(|it| matches!(it.action, PopupAction::FocusWindow(_)));
                    let menu_w = if has_win_list { 230.0 } else { 200.0 };
                    let est_h: f32 = 12.0 + items.iter().map(popup_item_height).sum::<f32>();
                    let (anchor_cx, anchor_top_y, _) =
                        mag_layout.slots.get(slot_idx).copied().unwrap_or((
                            slot_clone.rect.x + slot_clone.rect.w * 0.5,
                            dock_y_eff,
                            slot_clone.rect.w,
                        ));
                    let mx = anchor_cx - menu_w * 0.5;
                    let my = anchor_top_y.min(dock_y_eff) - 12.0 - est_h;
                    self.open_menu = Some(PopupMenu::new(
                        format!("dock:{}", slot_clone.tooltip),
                        mx,
                        my,
                        menu_w,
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

                if let DockAction::LaunchOrFocus { app_id, exec } = &slot_clone.action {
                    if self.is_app_pinned(app_id) {
                        self.dock_pressed_idx = Some(slot_idx);
                        self.dock_drag = Some(DockDragState {
                            app_id: app_id.clone(),
                            exec: exec.clone(),
                            slot_idx,
                            start_x: px,
                            start_y: py,
                            cur_x: px,
                            cur_y: py,
                            active: false,
                            will_unpin: false,
                            was_running: slot_clone.running,
                            icon: slot_clone.icon,
                            desktop_icon: slot_clone.desktop_icon.clone(),
                            tooltip: slot_clone.tooltip.clone(),
                        });
                        self.dock_dirty = true;
                        self.blur_commit.increment();
                        return ShellClickResult {
                            consumed: true,
                            ..Default::default()
                        };
                    }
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
                let items = self.build_dock_options_popup_items();
                let menu_w = 210.0;
                let est_h: f32 = 12.0 + items.iter().map(popup_item_height).sum::<f32>();
                self.open_menu = Some(PopupMenu::new(
                    "dock:options",
                    px - menu_w * 0.5,
                    dock_y_eff - 12.0 - est_h,
                    menu_w,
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

        // 4. Adaptive App Launcher clicks (apps, System Tools folder, pagination dots)
        if self.overlay == ActiveOverlay::Launcher {
            let items = self.build_launcher_items();
            let w = self.layout.launcher.size.w as f32;
            let h = self.layout.launcher.size.h as f32;
            let m = LauncherGridMetrics::compute(w, h);

            if let Some(folder_idx) = self.launcher_folder_open {
                if let Some(LauncherGridItem::Folder { entries, .. }) = items.get(folder_idx) {
                    let fcols = m.cols.clamp(2, 4);
                    let frows = entries.len().div_ceil(fcols).max(1);
                    let fw = (fcols as f32 * 112.0 + 48.0).min(w - 48.0);
                    let fh = (frows as f32 * 104.0 + 92.0).min(h - 120.0);
                    let fx = (w - fw) * 0.5;
                    let fy = (h - fh) * 0.5;
                    if !Rect::new(fx, fy, fw, fh).contains(px, py) {
                        self.launcher_folder_open = None;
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
                            self.launcher_folder_open = None;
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
                    self.launcher_folder_open = None;
                }
                self.ui_dirty = true;
                return ShellClickResult {
                    consumed: true,
                    ..Default::default()
                };
            }

            let total_pages = items.len().div_ceil(m.per_page).max(1);
            let cur_page = self.launcher_page.min(total_pages - 1);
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
                        self.launcher_page = p;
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
                        LauncherGridItem::App(app) => {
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
                        LauncherGridItem::Folder { .. } => {
                            self.launcher_folder_open = Some(start + i);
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
                    self.launcher_page = 0;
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
            PopupAction::FocusWindow(key) => ShellClickResult {
                consumed: true,
                focus_window_key: Some(key),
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
            PopupAction::TrayActivate {
                bus_name,
                object_path,
            } => ShellClickResult {
                consumed: true,
                tray_activate: Some((bus_name, object_path)),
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
                let wake = self.wake.clone();
                if !cfg!(test) {
                    std::thread::spawn(move || {
                        let _ = futures_lite::future::block_on(set_wifi_enabled_dbus(en));
                        if en {
                            std::thread::sleep(Duration::from_millis(600));
                            let res = scan_wifi_networks_nmcli();
                            if tx.send(res).is_ok() {
                                wake.notify();
                            }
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
                    let wake = self.wake.clone();
                    std::thread::spawn(move || {
                        let (ok, error_msg) = match futures_lite::future::block_on(
                            connect_wifi_network_dbus(&ssid, None, was_saved_attempt),
                        ) {
                            Ok(()) => (true, None),
                            Err(e) => (false, (!e.is_empty()).then_some(e)),
                        };
                        if conn_tx
                            .send(WifiConnectResult {
                                ssid,
                                security,
                                ok,
                                error_msg,
                                was_saved_attempt,
                            })
                            .is_ok()
                        {
                            wake.notify();
                        }
                        let res = scan_wifi_networks_nmcli();
                        if scan_tx.send(res).is_ok() {
                            wake.notify();
                        }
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
                    dispatch_power_profile(profile);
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
                    if self.launcher_folder_open.is_some() {
                        self.launcher_folder_open = None;
                    } else {
                        self.overlay = ActiveOverlay::None;
                        self.model.launcher_query.clear();
                    }
                } else if sym == keysyms::KEY_Left.into() && self.launcher_page > 0 {
                    self.launcher_page -= 1;
                } else if sym == keysyms::KEY_Right.into() {
                    let items = self.build_launcher_items();
                    let m = LauncherGridMetrics::compute(
                        self.layout.launcher.size.w as f32,
                        self.layout.launcher.size.h as f32,
                    );
                    let total_pages = items.len().div_ceil(m.per_page).max(1);
                    if self.launcher_page + 1 < total_pages {
                        self.launcher_page += 1;
                    }
                } else if sym == keysyms::KEY_BackSpace.into() {
                    self.model.launcher_query.pop();
                    self.launcher_folder_open = None;
                    self.launcher_page = 0;
                    self.ui.reset_caret_blink();
                    self.last_launcher_caret_visible = true;
                } else if let Some(c) = ch.filter(|c| !c.is_control()) {
                    self.model.launcher_query.push(c);
                    self.launcher_folder_open = None;
                    self.launcher_page = 0;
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
                    if let Some(sel) = &mut self.screenshot_select {
                        if sel.options_open {
                            sel.options_open = false;
                            sel.hovered_option = None;
                            self.screenshot_options_dirty = true;
                            self.screenshot_veil_dirty = true;
                            return true;
                        }
                    }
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
                    let target = self.screenshot_select.as_ref().and_then(|sel| match sel.mode {
                        ScreenshotSelectMode::Fullscreen => Some((None, None)),
                        ScreenshotSelectMode::Region => sel.locked_rect.map(|r| (Some(r), None)),
                        ScreenshotSelectMode::Window => sel
                            .hovered_window_rect
                            .map(|r| (Some(r), sel.hovered_window_key)),
                    });
                    if let Some((crop, wkey)) = target {
                        self.request_screenshot_capture(crop, wkey);
                    }
                } else if ch == Some('1') {
                    let remembered = self.screenshot_prefs.last_region;
                    if let Some(sel) = &mut self.screenshot_select {
                        sel.mode = ScreenshotSelectMode::Region;
                        sel.drag_start = None;
                        sel.drag_current = None;
                        sel.active_handle = None;
                        if sel.locked_rect.is_none() && sel.remember_selection {
                            sel.locked_rect = clamp_remembered_region(remembered, out_w, out_h);
                        }
                        self.overlay_dirty = true;
                        self.screenshot_veil_dirty = true;
                    }
                } else if ch == Some('2') {
                    if let Some(sel) = &mut self.screenshot_select {
                        sel.mode = ScreenshotSelectMode::Window;
                        sel.drag_start = None;
                        sel.drag_current = None;
                        sel.active_handle = None;
                        sel.hovered_handle = None;
                        self.overlay_dirty = true;
                        self.screenshot_veil_dirty = true;
                    }
                } else if ch == Some('3') {
                    if let Some(sel) = &mut self.screenshot_select {
                        sel.mode = ScreenshotSelectMode::Fullscreen;
                        sel.drag_start = None;
                        sel.drag_current = None;
                        sel.active_handle = None;
                        sel.hovered_handle = None;
                        self.overlay_dirty = true;
                        self.screenshot_veil_dirty = true;
                    }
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
                            self.screenshot_veil_dirty = true;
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
            let (tb_buf, tb_reg) = render_topbar_buffer_into(
                &self.layout,
                theme,
                &mut self.fonts,
                &self.model,
                self.overlay,
                self.open_menu.as_ref(),
                self.user_avatar.as_ref(),
                self.ui.pointer_x,
                self.ui.pointer_y,
                &mut self.topbar_pixels,
            );
            self.topbar_ui_buf = Some(tb_buf);
            self.topbar_regions = Some(tb_reg);
            self.topbar_dirty = false;
        }

        if self.dock_dirty {
            let drag_active = self.dock_drag.as_ref().is_some_and(|d| d.active);
            let hovered_dock_idx =
                if !drag_active && self.overlay == ActiveOverlay::None && self.open_menu.is_none() {
                    self.dock_slot_at(theme, self.ui.pointer_x, self.ui.pointer_y)
                        .map(|(idx, _)| idx)
                } else {
                    None
                };
            let bounce_lifts = self.compute_bounce_lifts();
            self.dock_ui_buf = Some(render_dock_overlay_buffer_into(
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
                &mut self.dock_pixels,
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

        if self.overlay == ActiveOverlay::ScreenshotSelect {
            if self.overlay_dirty || self.screenshot_veil_dirty || self.screenshot_options_dirty {
                if let Some(sel) = &self.screenshot_select {
                    let wf = self.output_size.w.max(1) as f32;
                    let hf = self.output_size.h.max(1) as f32;
                    let is_countdown = sel.countdown_until.is_some();
                    let active_rect = if is_countdown {
                        sel.countdown_crop
                    } else {
                        match sel.mode {
                            ScreenshotSelectMode::Fullscreen => None,
                            ScreenshotSelectMode::Region => sel.active_region_rect(wf, hf),
                            ScreenshotSelectMode::Window => sel.hovered_window_rect.map(|r| {
                                let x0 = r.x.clamp(0.0, wf);
                                let y0 = r.y.clamp(0.0, hf);
                                let x1 = (r.x + r.w).clamp(x0, wf);
                                let y1 = (r.y + r.h).clamp(y0, hf);
                                Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
                            }),
                        }
                    };
                    let is_win = !is_countdown && sel.mode == ScreenshotSelectMode::Window;
                    let is_locked = !is_countdown && !is_win && sel.locked_rect.is_some() && active_rect.is_some();
                    let flag_z = !is_countdown && !is_win && sel.mode == ScreenshotSelectMode::Region;
                    let active_or_hov = sel.active_handle.map(|a| a.0).or(sel.hovered_handle);
                    let hov_idx: i32 = match active_or_hov {
                        Some(RegionHandle::TopLeft) => 0,
                        Some(RegionHandle::Top) => 1,
                        Some(RegionHandle::TopRight) => 2,
                        Some(RegionHandle::Left) => 3,
                        Some(RegionHandle::Right) => 4,
                        Some(RegionHandle::BottomLeft) => 5,
                        Some(RegionHandle::Bottom) => 6,
                        Some(RegionHandle::BottomRight) => 7,
                        _ => -1,
                    };
                    let (rx, ry, rw, rh) = active_rect
                        .map(|r| (r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32))
                        .unwrap_or((0, 0, 0, 0));
                    let (px_i, py_i) = if active_rect.is_none() && flag_z {
                        (self.ui.pointer_x.round() as i32, self.ui.pointer_y.round() as i32)
                    } else {
                        (-1, -1)
                    };
                    let acc = theme.palette().accent.to_array();
                    let acc_bits = ((acc[0] * 255.0) as i32) << 16
                        | ((acc[1] * 255.0) as i32) << 8
                        | ((acc[2] * 255.0) as i32);
                    let veil_key = [
                        self.output_size.w,
                        self.output_size.h,
                        rx,
                        ry,
                        rw,
                        rh,
                        px_i,
                        py_i,
                        (is_win as i32) | ((is_locked as i32) << 1) | ((flag_z as i32) << 2),
                        hov_idx,
                        acc_bits,
                    ];
                    if veil_key != self.screenshot_veil_key {
                        self.screenshot_veil_key = veil_key;
                        if let Some(el) = &mut self.screenshot_veil_elem {
                            el.resize(self.layout.fullscreen, None);
                            el.update_uniforms(vec![
                                Uniform::new("u_sel_rect", [rx as f32, ry as f32, rw as f32, rh as f32]),
                                Uniform::new("u_pointer", [px_i as f32, py_i as f32]),
                                Uniform::new("u_accent", acc),
                                Uniform::new(
                                    "u_flags",
                                    [
                                        if is_win { 1.0_f32 } else { 0.0_f32 },
                                        if is_locked { 1.0_f32 } else { 0.0_f32 },
                                        if flag_z { 1.0_f32 } else { 0.0_f32 },
                                        hov_idx as f32,
                                    ],
                                ),
                            ]);
                        }
                    }

                    let tb = ScreenshotToolbarRegions::compute(wf, hf);
                    let dragging_over_bar = (sel.drag_start.is_some() || sel.active_handle.is_some())
                        && active_rect.is_some_and(|r| r.y + r.h > tb.bar.y - 10.0);
                    let show_hint = !is_countdown
                        && !sel.options_open
                        && sel.drag_start.is_none()
                        && sel.active_handle.is_none();
                    let can_capture = match sel.mode {
                        ScreenshotSelectMode::Fullscreen => true,
                        ScreenshotSelectMode::Region => sel.locked_rect.is_some(),
                        ScreenshotSelectMode::Window => sel.hovered_window_rect.is_some(),
                    };
                    let hud_hov = screenshot_hud_hover_index(&self.layout, self.ui.pointer_x, self.ui.pointer_y)
                        .map(|i| i as i32)
                        .unwrap_or(-1);
                    let dark_bit = if matches!(theme.mode, ThemeMode::Dark) { 1 << 25 } else { 0 };
                    let hud_key = [
                        self.output_size.w,
                        self.output_size.h,
                        sel.mode as i32 + 1,
                        sel.delay_secs as i32,
                        (sel.include_pointer as i32) | ((sel.options_open as i32) << 1),
                        sel.save_target as i32,
                        can_capture as i32,
                        hud_hov,
                        dragging_over_bar as i32,
                        show_hint as i32,
                        acc_bits | dark_bit | if is_countdown { 1 << 24 } else { 0 },
                    ];
                    if hud_key != self.screenshot_hud_key {
                        self.screenshot_hud_key = hud_key;
                        self.screenshot_hud_buf = render_screenshot_hud_buffer(
                            &self.layout,
                            theme,
                            &mut self.fonts,
                            sel,
                            &self.ui,
                        );
                    }
                    if sel.options_open {
                        if self.screenshot_options_dirty || self.screenshot_options_buf.is_none() {
                            let menu = ScreenshotOptionsMenu::compute(wf, &tb, sel);
                            self.screenshot_options_buf = Some(render_screenshot_options_buffer(
                                &menu,
                                theme,
                                &mut self.fonts,
                                sel.hovered_option,
                            ));
                        }
                    } else {
                        self.screenshot_options_buf = None;
                        self.screenshot_options_shadow_elem = None;
                    }
                }
                self.screenshot_options_dirty = false;
                self.screenshot_veil_dirty = false;
            }
        } else {
            self.screenshot_hud_buf = None;
            self.screenshot_cap_buf = None;
            self.screenshot_options_buf = None;
            self.screenshot_bar_shadow_elem = None;
            self.screenshot_close_shadow_elem = None;
            self.screenshot_options_shadow_elem = None;
            self.screenshot_options_dirty = false;
            self.screenshot_hud_key = [0; 11];
            self.screenshot_veil_key = [0; 11];
            self.screenshot_veil_dirty = false;
        }

        if self.overlay_dirty {
            let out_w = self.output_size.w.max(1) as f32;
            let out_h = self.output_size.h.max(1) as f32;
            if self.overlay == ActiveOverlay::ScreenshotSelect {
                if let Some(sel) = &self.screenshot_select {
                    let (badge, cap) = render_screenshot_select_badges(
                        &self.layout,
                        theme,
                        &mut self.fonts,
                        sel,
                        &self.ui,
                        Instant::now(),
                    );
                    self.overlay_ui_buf = badge;
                    self.screenshot_cap_buf = cap;
                } else {
                    self.overlay_ui_buf = None;
                    self.screenshot_cap_buf = None;
                }
                self.overlay_dirty = false;
            } else {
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
                    let launcher_items = if self.overlay == ActiveOverlay::Launcher {
                        let items = self.build_launcher_items();
                        self.launcher_item_count = items.len();
                        self.launcher_folder_len = self
                            .launcher_folder_open
                            .and_then(|fi| match items.get(fi) {
                                Some(LauncherGridItem::Folder { entries, .. }) => Some(entries.len()),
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
                        &launcher_items,
                        self.launcher_page,
                        self.launcher_folder_open,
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
        }

        if self.toasts_dirty {
            self.toast_bufs.clear();
            let now = Instant::now();
            for t in &self.toasts {
                let r = self.toast_rect_of(t);
                let alpha = Self::toast_alpha_of(t);
                let reg = ToastHitRegions::compute(
                    r,
                    t.body_lines.len(),
                    t.actions.len(),
                    t.progress.is_some(),
                    t.thumbnail.is_some(),
                    false,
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
                    None,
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
                let sz = osd.size;
                let r = self.osd_rect();
                let buf = render_osd_capsule(osd, sz, theme, &mut self.fonts);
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

        self.screenshot_dnd_ghost_buf = self
            .screenshot_preview_drag
            .as_ref()
            .filter(|d| d.active)
            .map(|drag| {
                render_screenshot_dnd_ghost(
                    drag.thumbnail.as_ref(),
                    drag.cur_x,
                    drag.cur_y,
                    drag.accepted,
                    theme,
                )
            });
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
        self.make_frosted_panel_ext(
            id,
            area,
            bg_color,
            border_color,
            radius,
            border_width,
            glass_params,
            lens_params,
            tier,
            fallback,
            1.0,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn make_frosted_panel_ext(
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
        alpha: f32,
        custom_commit: Option<CommitCounter>,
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
                commit: custom_commit.unwrap_or(self.blur_commit),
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
                alpha: alpha.clamp(0.0, 1.0),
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
        let osd_tint = if is_dark { [0.12, 0.13, 0.16, 0.24] } else { [0.98, 0.99, 1.0, 0.22] };
        let osd_optics = [16.0_f32, 26.0, 1.78, 1.32];
        let osd_lens = [1.06_f32, 1.24, 1.42, 0.45];
        let toast_tint = if is_dark { [0.13, 0.14, 0.17, 0.42] } else { [0.98, 0.99, 1.0, 0.38] };
        let panel_optics = [16.0_f32, 22.0, 1.55, 1.10];
        let panel_lens = [1.04_f32, 1.10, 1.24, 0.30];
        let topbar_tint = if is_dark { [0.14, 0.16, 0.19, 0.30] } else { [0.80, 0.84, 0.88, 0.18] };
        let flat_blur_optics = [0.0_f32, 0.0, 1.15, 0.0];
        let flat_lens = [1.0_f32, 1.0, 1.0, 0.0];

        let mut out = Vec::with_capacity(24);

        if let Some((rect, buf)) = &self.screenshot_dnd_ghost_buf {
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
            let hud_tint = if is_dark { [0.13, 0.14, 0.17, 0.48] } else { [0.98, 0.99, 1.0, 0.56] };
            let opt_tint = if is_dark { [0.12, 0.13, 0.16, 0.54] } else { [0.99, 0.99, 1.0, 0.74] };
            let hud_optics = [16.0_f32, 24.0, 1.62, 1.14];
            let hud_lens = [1.05_f32, 1.12, 1.26, 0.36];

            if let Some((opt_rect, opt_buf)) = &self.screenshot_options_buf {
                let opt_i = Rectangle::new(
                    (opt_rect.x.round() as i32, opt_rect.y.round() as i32).into(),
                    (opt_rect.w.round() as i32, opt_rect.h.round() as i32).into(),
                );
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(opt_rect.x as f64, opt_rect.y as f64),
                    opt_buf,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
                if let Some(el) = self.make_frosted_panel(
                    self.screenshot_options_id.clone(),
                    opt_i,
                    opt_tint,
                    no_border,
                    18.0,
                    0.0,
                    popup_optics,
                    panel_lens,
                    BackdropTier::Crisp,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(sh_prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.screenshot_options_shadow_elem,
                        &sh_prog,
                        expand_rect(opt_i, 16, 5),
                        18.0,
                        16.0,
                        if is_dark { 0.42_f32 } else { 0.24_f32 },
                        0.72_f32,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }

            for item in [
                self.overlay_ui_buf.as_ref(),
                self.screenshot_cap_buf.as_ref(),
                self.screenshot_hud_buf.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                let (rect, buf) = item;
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

            if self.screenshot_hud_buf.is_some() {
                let tb = ScreenshotToolbarRegions::compute(
                    self.output_size.w.max(1) as f32,
                    self.output_size.h.max(1) as f32,
                );
                let bar_i = Rectangle::new(
                    (tb.bar.x.round() as i32, tb.bar.y.round() as i32).into(),
                    (tb.bar.w.round() as i32, tb.bar.h.round() as i32).into(),
                );
                let close_i = Rectangle::new(
                    (tb.close_pill.x.round() as i32, tb.close_pill.y.round() as i32).into(),
                    (tb.close_pill.w.round() as i32, tb.close_pill.h.round() as i32).into(),
                );
                let bar_r = tb.bar.h * 0.5;
                let close_r = tb.close_pill.w * 0.5;
                if let Some(el) = self.make_frosted_panel(
                    self.screenshot_bar_id.clone(),
                    bar_i,
                    hud_tint,
                    no_border,
                    bar_r,
                    0.0,
                    hud_optics,
                    hud_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(el) = self.make_frosted_panel(
                    self.screenshot_close_id.clone(),
                    close_i,
                    hud_tint,
                    no_border,
                    close_r,
                    0.0,
                    hud_optics,
                    hud_lens,
                    BackdropTier::Medium,
                    None,
                ) {
                    out.push(el);
                }
                if let Some(sh_prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh_bar = sync_cached_shadow(
                        &mut self.screenshot_bar_shadow_elem,
                        &sh_prog,
                        expand_rect(bar_i, 14, 4),
                        bar_r,
                        14.0,
                        if is_dark { 0.42_f32 } else { 0.24_f32 },
                        0.72_f32,
                    );
                    let sh_close = sync_cached_shadow(
                        &mut self.screenshot_close_shadow_elem,
                        &sh_prog,
                        expand_rect(close_i, 12, 4),
                        close_r,
                        12.0,
                        if is_dark { 0.42_f32 } else { 0.24_f32 },
                        0.72_f32,
                    );
                    out.push(ShellRenderElement::Glass(sh_bar));
                    out.push(ShellRenderElement::Glass(sh_close));
                }
            }

            if let Some(el) = &self.screenshot_veil_elem {
                out.push(ShellRenderElement::Glass(el.clone()));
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

        // Floating OSD Capsule (foreground over translucent crystal glass + drop shadow)
        if let (Some(osd), Some((rect, buf))) = (&self.osd, &self.osd_buf) {
            let alpha = osd.alpha.clamp(0.0, 1.0);
            if alpha > 0.005 {
                let ry = rect.y + osd.y_offset;
                let radius = rect.h * 0.5;
                let osd_rect_i = Rectangle::new(
                    (rect.x.round() as i32, ry.round() as i32).into(),
                    (rect.w.round() as i32, rect.h.round() as i32).into(),
                );
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    phys_pt(rect.x as f64, ry as f64),
                    buf,
                    Some(alpha),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(ShellRenderElement::Ui(elem));
                }
                if let Some(el) = self.make_frosted_panel_ext(
                    self.osd_id.clone(),
                    osd_rect_i,
                    osd_tint,
                    no_border,
                    radius,
                    0.0,
                    osd_optics,
                    osd_lens,
                    BackdropTier::Clear,
                    None,
                    alpha,
                    Some(self.osd_glass_commit),
                ) {
                    out.push(el);
                }
                if let Some(sh_prog) = self.shaders.as_ref().map(|s| s.drop_shadow.clone()) {
                    let sh = sync_cached_shadow(
                        &mut self.osd_shadow_elem,
                        &sh_prog,
                        expand_rect(osd_rect_i, 16, 5),
                        radius,
                        16.0,
                        (if is_dark { 0.44_f32 } else { 0.22_f32 }) * alpha,
                        0.62_f32,
                    );
                    out.push(ShellRenderElement::Glass(sh));
                }
            }
        }

        // Bottom-right Quick Screenshot Preview Card (foreground over optical glass + shadow)
        if self.overlay != ActiveOverlay::LockScreen && !self.is_screenshot_dnd_active() {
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

        // Dock UI (floating dragged icon -> lightweight overlay chrome -> GPU-cached icons -> dynamic frosted pill -> Drop Shadow)
        if !matches!(self.overlay, ActiveOverlay::Launcher | ActiveOverlay::Overview)
            && self.dock_hide_offset < (self.layout.dock.size.h as f32 + 18.0)
        {
            let hide_y = self.dock_hide_offset.round() as i32;
            let mag_raster_px = (((theme.shell.dock_icon_size as f32 * 1.65) * (64.0 / 56.0)) * scale as f32)
                .round()
                .clamp(16.0, 512.0) as i32;
            let mut active_icon_keys = Vec::with_capacity(self.dock_slots.len() + 1);
            let active_drag = self.dock_drag.as_ref().filter(|d| d.active).cloned();
            if let Some(drag) = &active_drag {
                let drag_key = (
                    format!(
                        "{:?}|{}|{}",
                        drag.icon,
                        drag.desktop_icon.as_deref().unwrap_or(""),
                        drag.tooltip
                    ),
                    mag_raster_px,
                );
                if !self.dock_icon_tex_cache.contains_key(&drag_key) {
                    let temp_slot = DockSlot {
                        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                        icon: drag.icon,
                        desktop_icon: drag.desktop_icon.clone(),
                        tooltip: drag.tooltip.clone(),
                        running: drag.was_running,
                        is_divider: false,
                        action: DockAction::Divider,
                    };
                    let (px, rgba) = rasterize_dock_icon_rgba(&temp_slot, mag_raster_px);
                    if let Ok(tex_buf) = TextureBuffer::from_memory(
                        renderer,
                        &rgba,
                        Fourcc::Argb8888,
                        (px, px),
                        false,
                        1,
                        Transform::Normal,
                        None,
                    ) {
                        self.dock_icon_tex_cache.insert(drag_key.clone(), tex_buf);
                    }
                }
                if let Some(tex_buf) = self.dock_icon_tex_cache.get(&drag_key) {
                    let float_sz =
                        (theme.shell.dock_icon_size as f32 * (64.0 / 56.0) * 1.12)
                            .round()
                            .max(1.0) as i32;
                    let float_x = drag.cur_x - float_sz as f32 * 0.5;
                    let float_y = drag.cur_y - float_sz as f32 * 0.5;
                    let alpha = if drag.will_unpin { 0.45 } else { 0.96 };
                    out.push(ShellRenderElement::Tex(
                        TextureRenderElement::from_texture_buffer(
                            phys_pt(float_x as f64, float_y as f64),
                            tex_buf,
                            Some(alpha),
                            Some(Rectangle::from_size(Size::from((
                                mag_raster_px as f64,
                                mag_raster_px as f64,
                            )))),
                            Some(Size::from((float_sz, float_sz))),
                            Kind::Unspecified,
                        ),
                    ));
                }
                active_icon_keys.push(drag_key);
            }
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
            for (idx, slot) in self.dock_slots.iter().enumerate() {
                if slot.is_divider || active_drag.as_ref().is_some_and(|d| d.slot_idx == idx) {
                    continue;
                }
                let (cx, iy, size) = mag_layout.slots[idx];
                let draw_sz = if slot.icon == IconKind::Trash {
                    size
                } else {
                    size * (64.0 / 56.0)
                };
                let press_shift = if self.dock_pressed_idx == Some(idx) { 1.5 } else { 0.0 };
                let ix = cx - draw_sz * 0.5;
                let draw_iy = iy + press_shift - (draw_sz - size) * 0.5;
                let tex_key = (
                    format!(
                        "{:?}|{}|{}",
                        slot.icon,
                        slot.desktop_icon.as_deref().unwrap_or(""),
                        slot.tooltip
                    ),
                    mag_raster_px,
                );
                if !self.dock_icon_tex_cache.contains_key(&tex_key) {
                    let (px, rgba) = rasterize_dock_icon_rgba(slot, mag_raster_px);
                    if let Ok(tex_buf) = TextureBuffer::from_memory(
                        renderer,
                        &rgba,
                        Fourcc::Argb8888,
                        (px, px),
                        false,
                        1,
                        Transform::Normal,
                        None,
                    ) {
                        self.dock_icon_tex_cache.insert(tex_key.clone(), tex_buf);
                    }
                }
                if let Some(tex_buf) = self.dock_icon_tex_cache.get(&tex_key) {
                    let sz_i = draw_sz.round().max(1.0) as i32;
                    out.push(ShellRenderElement::Tex(
                        TextureRenderElement::from_texture_buffer(
                            phys_pt(ix as f64, draw_iy as f64),
                            tex_buf,
                            None,
                            Some(Rectangle::from_size(Size::from((mag_raster_px as f64, mag_raster_px as f64)))),
                            Some(Size::from((sz_i, sz_i))),
                            Kind::Unspecified,
                        ),
                    ));
                }
                active_icon_keys.push(tex_key);
            }
            self.dock_icon_tex_cache.retain(|k, _| active_icon_keys.contains(k));

            let eff_dock = if matches!(theme.shell.dock_style, DockStyle::Floating) {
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

        // Overlay (Control Center or App Launcher + Folder Glass) UI + Frosted Backdrop + Drop Shadow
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
                if let Some(folder_idx) = self.launcher_folder_open {
                    let items = self.build_launcher_items();
                    if let Some(LauncherGridItem::Folder { entries, .. }) = items.get(folder_idx) {
                        let lw = self.layout.launcher.size.w as f32;
                        let lh = self.layout.launcher.size.h as f32;
                        let m = LauncherGridMetrics::compute(lw, lh);
                        let fcols = m.cols.clamp(2, 4);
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
}

fn expand_rect(rect: Rectangle<i32, Logical>, pad: i32, offset_y: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (rect.loc.x - pad, rect.loc.y - pad + offset_y).into(),
        (rect.size.w + pad * 2, rect.size.h + pad * 2).into(),
    )
}

fn clamp_remembered_region(rect: Option<Rect>, wf: f32, hf: f32) -> Option<Rect> {
    let r = rect?;
    let x0 = r.x.clamp(0.0, (wf - 12.0).max(0.0));
    let y0 = r.y.clamp(0.0, (hf - 12.0).max(0.0));
    let w = r.w.min((wf - x0).max(0.0));
    let h = r.h.min((hf - y0).max(0.0));
    if w >= 12.0 && h >= 12.0 {
        Some(Rect::new(x0, y0, w, h))
    } else {
        None
    }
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

/// Parses FreeDesktop `[key, label, ...]` action pairs, extracting an optional `"default"` key and up to 3 buttons.
fn parse_notification_actions(raw: &[String]) -> (Option<String>, Vec<(String, String)>) {
    let mut default_action = None;
    let mut buttons = Vec::new();
    for pair in raw.as_chunks::<2>().0 {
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


