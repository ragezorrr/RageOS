//! Wayland client event loop and CSD window host for `rage-ui` applications.

use std::{
    sync::{mpsc, Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};

use rage_proto::{
    dbus::{THEME_PATH, THEME_SERVICE},
    ThemeSnapshot,
};
use rage_theme::{AccentPreset, DockStyle, RageTheme, ThemeMode, WindowButtonsSide};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Surface},
    data_device_manager::{
        data_device::{DataDevice, DataDeviceData, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{CopyPasteSource, DataSourceHandler, DragSource},
        DataDeviceManagerState, WritePipe,
    },
    delegate_compositor, delegate_data_device, delegate_keyboard, delegate_output,
    delegate_pointer, delegate_registry, delegate_seat, delegate_shm, delegate_xdg_popup,
    delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{EventLoop, LoopHandle},
        calloop_wayland_source::WaylandSource,
        protocols::xdg::shell::client::{
            xdg_positioner::{Anchor, ConstraintAdjustment, Gravity},
            xdg_toplevel::ResizeEdge,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgPositioner, XdgShell, XdgSurface,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{
        wl_data_device, wl_data_device_manager::DndAction, wl_data_source, wl_keyboard, wl_output,
        wl_pointer, wl_seat, wl_shm, wl_surface,
    },
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    text_input::zv3::client::{
        zwp_text_input_manager_v3::ZwpTextInputManagerV3,
        zwp_text_input_v3::{self, ZwpTextInputV3},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

use crate::{
    canvas::{Canvas, FontCache},
    widgets::{
        collect_focusable_ids, context_menu_total_height, ctx_menu_disabled,
        draw_context_menu_items_hovered, draw_context_menu_shell, find_text_input_at,
        find_text_input_rect_by_id, find_text_input_text_by_id, handle_pointer_motion,
        handle_pointer_press, handle_pointer_release, hit_test_context_menu, ActionValue, Rect,
        UiInteraction, Widget, WidgetAction, WindowOp,
    },
};

/// Context passed to `RageApp::view` each frame.
#[derive(Debug, Clone, Copy)]
pub struct UiContext {
    pub width: f32,
    pub height: f32,
    pub titlebar_height: f32,
    pub titlebar_left_inset: f32,
    pub titlebar_right_inset: f32,
}

/// High-level text editing events forwarded to the focused `TextInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyInput {
    Char(char),
    Backspace,
    Enter,
}

/// Outgoing Wayland file drag-and-drop payload requested by a `RageApp`.
#[derive(Debug, Clone)]
pub struct OutgoingDnd {
    pub paths: Vec<std::path::PathBuf>,
    pub allow_move: bool,
}

/// Trait implemented by RageOS native Wayland applications.
pub trait RageApp {
    fn title(&self) -> &str;
    fn app_id(&self) -> &str;
    fn theme(&self) -> &RageTheme;
    fn view(&mut self, ctx: &UiContext) -> Vec<Widget>;
    fn on_action(&mut self, action: WidgetAction);
    fn on_text_input(&mut self, _input_id: &str, _key: KeyInput) {}
    fn on_scroll(&mut self, _delta_y: f64) {}
    /// Pointer-location-aware scroll hook; defaults to [`RageApp::on_scroll`].
    fn on_scroll_at(&mut self, delta_y: f64, _px: f32, _py: f32) {
        self.on_scroll(delta_y);
    }
    fn on_theme_sync(&mut self, _snap: ThemeSnapshot) {}
    /// Optional full-height split-view sidebar width extending behind the titlebar.
    fn split_sidebar_width(&self) -> Option<f32> {
        None
    }
    /// Enables borderless fullscreen presentation (used by `rage-greeter`).
    fn frameless_fullscreen(&self) -> bool {
        false
    }
    /// Locks the window to a fixed non-resizable logical size (e.g. `Some((880, 560))`).
    fn fixed_size(&self) -> Option<(u32, u32)> {
        None
    }
    /// Controls whether compositor or app close requests are allowed (e.g. false during install).
    fn allow_close(&self) -> bool {
        true
    }
    /// Optional custom frame canvas draw (returns `true` to bypass default widget tree drawing).
    fn custom_draw(
        &mut self,
        _canvas: &mut Canvas<'_>,
        _fonts: &mut FontCache,
        _ui: &UiInteraction,
        _width: f32,
        _height: f32,
    ) -> bool {
        false
    }
    /// Direct pointer press hook for frameless custom-drawn apps; returns true if handled.
    fn custom_pointer_press(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Direct pointer release hook for frameless custom-drawn apps; returns true if handled.
    fn custom_pointer_release(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Optional window operation requested by a custom-drawn app (e.g. `WindowOp::Move` or `WindowOp::Close`).
    fn take_window_op(&mut self) -> Option<WindowOp> {
        None
    }
    /// Returns true if an ongoing custom animation needs continuous 60fps redraws.
    fn custom_animating(&self) -> bool {
        false
    }
    /// Returns true when custom-rendered UI holds an active text caret outside `Widget::TextInput`.
    fn has_active_text_caret(&self) -> bool {
        false
    }
    /// Polls non-visual background channels/timers without forcing continuous frame redraws;
    /// returns `true` when state changed and a redraw is needed.
    fn poll_background(&mut self) -> bool {
        false
    }
    /// Returns `true` when background work is active so `poll_background` is checked promptly.
    fn has_pending_background(&self) -> bool {
        false
    }
    /// Notifies the application when the active XKB keyboard layout group changes.
    fn on_keyboard_layout(&mut self, _layout_idx: u32) {}
    /// Notifies the application when `Ctrl` or `Shift` modifier state changes.
    fn on_modifiers_changed(&mut self, _ctrl: bool, _shift: bool) {}
    /// Returns `true` when custom hover rendering depends on pointer coordinates outside widgets.
    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Optional overlay paint invoked AFTER the CSD window background and `view()` widgets render.
    fn paint_overlay(
        &mut self,
        _canvas: &mut Canvas<'_>,
        _fonts: &mut FontCache,
        _ui: &UiInteraction,
        _width: f32,
        _height: f32,
    ) {
    }
    /// Optional viewport click hook invoked when clicking below TitleBar and not handled by widgets.
    fn on_viewport_press(&mut self, _px: f32, _py: f32, _button: u32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Optional viewport pointer motion hook invoked when pointer moves inside the window.
    fn on_viewport_motion(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Optional viewport pointer release hook invoked when pointer button releases inside the window.
    fn on_viewport_release(&mut self, _px: f32, _py: f32, _button: u32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Optional raw key/shortcut hook (`Ctrl+S`, arrows, `Escape`); returns `true` if handled.
    fn on_shortcut_key(&mut self, _sym: Keysym, _ctrl: bool) -> bool {
        false
    }
    /// Extended shortcut hook providing `shift` and currently focused input ID.
    fn on_shortcut_key_ex(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        _shift: bool,
        _focused_input: Option<&str>,
    ) -> bool {
        self.on_shortcut_key(sym, ctrl)
    }
    /// Allows apps to programmatically focus a `TextInput` by ID after an action or shortcut.
    fn take_focus_request(&mut self) -> Option<String> {
        None
    }
    /// Returns an outgoing Wayland file drag-and-drop payload to start on the active pointer press.
    fn take_dnd_start(&mut self) -> Option<OutgoingDnd> {
        None
    }
    /// Called when an external Wayland file drag enters the application surface.
    fn on_external_dnd_enter(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Called when an external Wayland file drag moves over the application surface.
    fn on_external_dnd_motion(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        false
    }
    /// Called when an external Wayland file drag leaves the application surface.
    fn on_external_dnd_leave(&mut self) -> bool {
        false
    }
    /// Called when an external Wayland file drop completes with decoded local paths.
    fn on_external_dnd_drop(
        &mut self,
        _paths: Vec<std::path::PathBuf>,
        _px: f32,
        _py: f32,
        _w: f32,
        _h: f32,
        _is_move: bool,
    ) -> bool {
        false
    }
    /// Called when an outgoing Wayland drag initiated via `take_dnd_start` ends or is canceled.
    fn on_outgoing_dnd_finished(&mut self, _moved: bool) {}
}

/// Applies a D-Bus `ThemeSnapshot` onto a `RageTheme`.
pub fn apply_theme_snapshot(theme: &mut RageTheme, snap: &ThemeSnapshot) {
    theme.mode = if snap.dark_mode {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    theme.accent = AccentPreset::from_index(snap.accent_id);
    theme.shell.dock_style = if snap.dock_floating {
        DockStyle::Floating
    } else {
        DockStyle::FullPanel
    };
    theme.shell.dock_auto_hide = snap.dock_auto_hide;
    theme.shell.dock_magnify = snap.dock_magnify;
    if snap.dock_icon_size >= 36 {
        theme.shell.dock_icon_size = (snap.dock_icon_size as i32).clamp(36, 72);
        theme.shell.dock_height = theme.shell.dock_icon_size + 32;
    }
    theme.shell.buttons_side = if snap.buttons_left {
        WindowButtonsSide::Left
    } else {
        WindowButtonsSide::Right
    };
    theme.geometry.colored_window_controls = snap.colored_window_controls;
    if !snap.wallpaper_path.is_empty() {
        theme.wallpaper_path = snap.wallpaper_path.clone();
    }
    theme.prefs.show_battery = snap.show_battery;
    theme.prefs.show_battery_pct = snap.show_battery_pct;
    theme.prefs.show_input_name = snap.show_input_name;
    theme.prefs.show_wifi = snap.show_wifi;
    theme.prefs.show_search = snap.show_search;
    theme.prefs.clock_24h = snap.clock_24h;
    theme.prefs.dnd_enabled = snap.dnd_enabled;
    theme.prefs.notif_banners = snap.notif_banners;
    theme.prefs.notif_lockscreen = snap.notif_lockscreen;
    theme.prefs.notif_lockscreen_mode = snap.notif_lockscreen_mode.min(2);
    theme.prefs.notif_duration_secs = snap.notif_duration_secs.clamp(2, 30);
    theme.prefs.notif_sound = snap.notif_sound;
    theme.prefs.night_color = snap.night_color;
    theme.prefs.reduce_transparency = snap.reduce_transparency;
    theme.prefs.natural_scroll = snap.natural_scroll;
    theme.prefs.tap_to_click = snap.tap_to_click;
    theme.prefs.pointer_speed = snap.pointer_speed.clamp(0, 100);
    theme.prefs.display_scale_pct = snap.display_scale_pct.clamp(100, 200);
    theme.prefs.wallpaper_fill = snap.wallpaper_fill.min(3);
}

fn spawn_theme_listener() -> mpsc::Receiver<ThemeSnapshot> {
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

static FALLBACK_CLIPBOARD: OnceLock<Mutex<String>> = OnceLock::new();
static FALLBACK_URI_CLIPBOARD: OnceLock<Mutex<String>> = OnceLock::new();
static NATIVE_CLIPBOARD: OnceLock<(Mutex<NativeClipboardState>, Condvar)> = OnceLock::new();

#[derive(Default)]
struct NativeClipboardState {
    active_host: bool,
    owned_payloads: Vec<(String, Vec<u8>)>,
    owned_active: bool,
    pending_publish: bool,
    cached_text: Option<String>,
    cached_uris: Option<String>,
    fetching_text: bool,
    fetching_uris: bool,
}

impl NativeClipboardState {
    fn set_owned_payloads(&mut self, payloads: Vec<(String, Vec<u8>)>) {
        self.owned_payloads = payloads;
        self.owned_active = true;
        self.pending_publish = true;
        self.fetching_text = false;
        self.fetching_uris = false;
        self.cached_text = self.owned_text();
        self.cached_uris = self.owned_uris();
    }

    fn lookup_owned_payload(&self, mime: &str) -> Option<&[u8]> {
        self.owned_payloads
            .iter()
            .find(|(m, _)| m == mime)
            .map(|(_, bytes)| bytes.as_slice())
    }

    fn owned_text(&self) -> Option<String> {
        for mime in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"] {
            if let Some(bytes) = self.lookup_owned_payload(mime) {
                if let Ok(text) = std::str::from_utf8(bytes) {
                    if !text.is_empty() {
                        return Some(text.to_string());
                    }
                }
            }
        }
        None
    }

    fn owned_uris(&self) -> Option<String> {
        self.lookup_owned_payload("text/uri-list")
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }
}

fn native_clipboard() -> &'static (Mutex<NativeClipboardState>, Condvar) {
    NATIVE_CLIPBOARD.get_or_init(|| (Mutex::new(NativeClipboardState::default()), Condvar::new()))
}

fn set_native_clipboard_host_active(active: bool) {
    let (lock, cvar) = native_clipboard();
    if let Ok(mut guard) = lock.lock() {
        guard.active_host = active;
        if !active {
            guard.owned_active = false;
            guard.pending_publish = false;
            guard.fetching_text = false;
            guard.fetching_uris = false;
            cvar.notify_all();
        }
    }
}

struct ClipboardHostGuard;

impl Drop for ClipboardHostGuard {
    fn drop(&mut self) {
        set_native_clipboard_host_active(false);
    }
}

fn spawn_wl_copy(args: &'static [&'static str], payload: Vec<u8>) {
    std::thread::spawn(move || {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if let Ok(mut child) = Command::new("wl-copy")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&payload);
            }
            let _ = child.wait();
        }
    });
}

fn run_wl_paste(args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new("wl-paste")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(120);
    let mut exited = false;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let mut out = child.stdout.take()?;
    let mut buf = String::new();
    if out.read_to_string(&mut buf).is_ok() && !buf.is_empty() {
        Some(buf)
    } else {
        None
    }
}

/// Copies UTF-8 text to the Wayland clipboard (`wl_data_device` when running in `AppHost`,
/// otherwise `wl-copy`), keeping an in-process fallback.
pub fn clipboard_set(text: &str) {
    if let Ok(mut guard) = FALLBACK_CLIPBOARD
        .get_or_init(|| Mutex::new(String::new()))
        .lock()
    {
        *guard = text.to_string();
    }
    let bytes = text.as_bytes().to_vec();
    let (lock, cvar) = native_clipboard();
    if let Ok(mut guard) = lock.lock() {
        if guard.active_host {
            guard.set_owned_payloads(vec![
                ("text/plain;charset=utf-8".into(), bytes.clone()),
                ("text/plain".into(), bytes.clone()),
                ("UTF8_STRING".into(), bytes),
            ]);
            cvar.notify_all();
            return;
        }
    }
    spawn_wl_copy(&[], bytes);
}

/// Copies raw PNG bytes to the Wayland clipboard (`image/png`).
pub fn clipboard_set_png_bytes(png_bytes: Vec<u8>) {
    if png_bytes.is_empty() {
        return;
    }
    let (lock, cvar) = native_clipboard();
    if let Ok(mut guard) = lock.lock() {
        if guard.active_host {
            guard.set_owned_payloads(vec![("image/png".into(), png_bytes)]);
            cvar.notify_all();
            return;
        }
    }
    spawn_wl_copy(&["--type", "image/png"], png_bytes);
}

/// Reads a PNG file and copies it to the Wayland clipboard (`image/png`).
pub fn clipboard_set_png_file(path: &std::path::Path) {
    if let Ok(bytes) = std::fs::read(path) {
        clipboard_set_png_bytes(bytes);
    }
}

/// Reads UTF-8 text from the Wayland clipboard (`wl_data_device` in `AppHost`, otherwise `wl-paste`)
/// with a non-hanging timeout, falling back to the in-process buffer if unavailable.
pub fn clipboard_get() -> Option<String> {
    let (lock, cvar) = native_clipboard();
    if let Ok(guard) = lock.lock() {
        if guard.active_host {
            if guard.owned_active {
                return guard.owned_text();
            }
            let guard = if guard.fetching_text {
                cvar.wait_timeout_while(guard, Duration::from_millis(150), |s| s.fetching_text)
                    .map(|(g, _)| g)
                    .ok()
            } else {
                Some(guard)
            };
            if let Some(g) = guard {
                if let Some(txt) = g.cached_text.as_ref().filter(|s| !s.is_empty()) {
                    return Some(txt.clone());
                }
            }
            return None;
        }
    }
    if let Some(buf) = run_wl_paste(&["--no-newline"]) {
        return Some(buf);
    }
    FALLBACK_CLIPBOARD
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.clone()))
        .filter(|s| !s.is_empty())
}

/// Encodes local filesystem paths into a standard RFC 2483 `text/uri-list` payload.
pub fn encode_file_uri_list(paths: &[std::path::PathBuf]) -> String {
    let mut out = String::new();
    for p in paths {
        let raw = p.to_string_lossy();
        out.push_str("file://");
        for b in raw.as_bytes() {
            let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/');
            if unreserved {
                out.push(*b as char);
            } else {
                out.push('%');
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
        out.push_str("\r\n");
    }
    out
}

/// Parses an RFC 2483 `text/uri-list` payload into local filesystem paths.
pub fn decode_file_uri_list(raw: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let rest = if let Some(s) = trimmed.strip_prefix("file://localhost/") {
            s
        } else if let Some(s) = trimmed.strip_prefix("file://") {
            s
        } else {
            continue;
        };
        let bytes = rest.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let (Some(hi), Some(lo)) = (
                    (bytes[i + 1] as char).to_digit(16),
                    (bytes[i + 2] as char).to_digit(16),
                ) {
                    decoded.push(((hi << 4) | lo) as u8);
                    i += 3;
                    continue;
                }
            }
            decoded.push(bytes[i]);
            i += 1;
        }
        let path_str = String::from_utf8_lossy(&decoded);
        let full = if trimmed.starts_with("file://localhost/") {
            format!("/{path_str}")
        } else {
            path_str.into_owned()
        };
        if !full.is_empty() {
            out.push(std::path::PathBuf::from(full));
        }
    }
    out
}

/// Copies a list of filesystem paths to the Wayland clipboard as `text/uri-list`.
pub fn clipboard_set_file_uris(paths: &[std::path::PathBuf]) {
    let encoded = encode_file_uri_list(paths);
    if let Ok(mut guard) = FALLBACK_URI_CLIPBOARD
        .get_or_init(|| Mutex::new(String::new()))
        .lock()
    {
        *guard = encoded.clone();
    }
    if encoded.is_empty() {
        return;
    }
    let (lock, cvar) = native_clipboard();
    if let Ok(mut guard) = lock.lock() {
        if guard.active_host {
            guard.set_owned_payloads(vec![("text/uri-list".into(), encoded.into_bytes())]);
            cvar.notify_all();
            return;
        }
    }
    spawn_wl_copy(&["--type", "text/uri-list"], encoded.into_bytes());
}

/// Reads a `text/uri-list` payload from the Wayland clipboard (`wl_data_device` in `AppHost`,
/// otherwise `wl-paste`).
pub fn clipboard_get_file_uris() -> Option<Vec<std::path::PathBuf>> {
    let (lock, cvar) = native_clipboard();
    if let Ok(guard) = lock.lock() {
        if guard.active_host {
            if guard.owned_active {
                return guard
                    .owned_uris()
                    .map(|raw| decode_file_uri_list(&raw))
                    .filter(|v| !v.is_empty());
            }
            let guard = if guard.fetching_uris {
                cvar.wait_timeout_while(guard, Duration::from_millis(150), |s| s.fetching_uris)
                    .map(|(g, _)| g)
                    .ok()
            } else {
                Some(guard)
            };
            if let Some(g) = guard {
                if let Some(raw) = g.cached_uris.as_deref() {
                    let parsed = decode_file_uri_list(raw);
                    if !parsed.is_empty() {
                        return Some(parsed);
                    }
                }
            }
            return None;
        }
    }
    if let Some(raw) = run_wl_paste(&["--type", "text/uri-list"]) {
        let parsed = decode_file_uri_list(&raw);
        if !parsed.is_empty() {
            return Some(parsed);
        }
    }
    FALLBACK_URI_CLIPBOARD
        .get()
        .and_then(|m| m.lock().ok().map(|g| decode_file_uri_list(&g)))
        .filter(|v| !v.is_empty())
}

fn resolve_rage_files_bin() -> std::path::PathBuf {
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join("rage-files");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    std::path::PathBuf::from("rage-files")
}

fn spawn_file_picker_cmd(args: Vec<String>) -> mpsc::Receiver<Option<std::path::PathBuf>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use std::process::{Command, Stdio};
        let bin = resolve_rage_files_bin();
        let chosen = Command::new(bin)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                (!s.is_empty()).then(|| std::path::PathBuf::from(s))
            });
        let _ = tx.send(chosen);
    });
    rx
}

/// Launches the native `rage-files` Open File dialog asynchronously and returns a receiver for the chosen path.
pub fn spawn_open_file_picker(
    dir: Option<&std::path::Path>,
    filter_exts: Option<&str>,
    title: Option<&str>,
) -> mpsc::Receiver<Option<std::path::PathBuf>> {
    let mut args = vec!["--pick-file".to_string()];
    if let Some(d) = dir {
        args.push("--dir".into());
        args.push(d.to_string_lossy().into_owned());
    }
    if let Some(f) = filter_exts {
        args.push("--filter".into());
        args.push(f.into());
    }
    if let Some(t) = title {
        args.push("--title".into());
        args.push(t.into());
    }
    spawn_file_picker_cmd(args)
}

/// Launches the native `rage-files` Save File dialog asynchronously and returns a receiver for the target path.
pub fn spawn_save_file_picker(
    dir: Option<&std::path::Path>,
    default_name: Option<&str>,
    title: Option<&str>,
) -> mpsc::Receiver<Option<std::path::PathBuf>> {
    let mut args = vec!["--save-file".to_string()];
    if let Some(d) = dir {
        args.push("--dir".into());
        args.push(d.to_string_lossy().into_owned());
    }
    if let Some(n) = default_name {
        args.push("--name".into());
        args.push(n.into());
    }
    if let Some(t) = title {
        args.push("--title".into());
        args.push(t.into());
    }
    spawn_file_picker_cmd(args)
}

/// Applies a desktop wallpaper (built-in asset name or absolute image path) via `org.rageos.Theme.SetWallpaper`.
pub fn set_desktop_wallpaper(path: &str) {
    let wp = path.trim();
    if wp.is_empty() {
        return;
    }
    rage_sys::dbus_clients::push_theme_str("SetWallpaper", wp);
}

/// Maps Cyrillic keysyms to their QWERTY Latin equivalents when `Ctrl` is held so shortcuts
/// (`Ctrl+C`, `Ctrl+V`, `Ctrl+S`, `Ctrl+Z`, `Ctrl+F`, `Ctrl+D`, etc.) work under Russian layout.
fn normalize_ctrl_keysym(sym: Keysym) -> Keysym {
    match sym {
        Keysym::Cyrillic_es => Keysym::c,
        Keysym::Cyrillic_ES => Keysym::C,
        Keysym::Cyrillic_em => Keysym::v,
        Keysym::Cyrillic_EM => Keysym::V,
        Keysym::Cyrillic_che => Keysym::x,
        Keysym::Cyrillic_CHE => Keysym::X,
        Keysym::Cyrillic_yeru => Keysym::s,
        Keysym::Cyrillic_YERU => Keysym::S,
        Keysym::Cyrillic_ya => Keysym::z,
        Keysym::Cyrillic_YA => Keysym::Z,
        Keysym::Cyrillic_en => Keysym::y,
        Keysym::Cyrillic_EN => Keysym::Y,
        Keysym::Cyrillic_a => Keysym::f,
        Keysym::Cyrillic_A => Keysym::F,
        Keysym::Cyrillic_ve => Keysym::d,
        Keysym::Cyrillic_VE => Keysym::D,
        Keysym::Cyrillic_ef => Keysym::a,
        Keysym::Cyrillic_EF => Keysym::A,
        Keysym::Cyrillic_te => Keysym::n,
        Keysym::Cyrillic_TE => Keysym::N,
        Keysym::Cyrillic_shcha => Keysym::o,
        Keysym::Cyrillic_SHCHA => Keysym::O,
        Keysym::Cyrillic_ie => Keysym::t,
        Keysym::Cyrillic_IE => Keysym::T,
        Keysym::Cyrillic_tse => Keysym::w,
        Keysym::Cyrillic_TSE => Keysym::W,
        Keysym::Cyrillic_shorti => Keysym::q,
        Keysym::Cyrillic_SHORTI => Keysym::Q,
        Keysym::Cyrillic_el => Keysym::k,
        Keysym::Cyrillic_EL => Keysym::K,
        Keysym::Cyrillic_de => Keysym::l,
        Keysym::Cyrillic_DE => Keysym::L,
        Keysym::Cyrillic_er => Keysym::h,
        Keysym::Cyrillic_ER => Keysym::H,
        Keysym::Cyrillic_ka => Keysym::r,
        Keysym::Cyrillic_KA => Keysym::R,
        _ => sym,
    }
}

const POPUP_SHADOW_PAD: i32 = 20;
const TEXT_INPUT_CTX_ID: &str = "__rage_text_input_ctx__";

struct TextInputPopupState {
    input_id: String,
    anchor: (f32, f32),
    items: Vec<(String, bool)>,
}

struct ActiveContextPopup {
    popup: Popup,
    viewport: Option<WpViewport>,
    buffers: [Option<Buffer>; 2],
    id: String,
    anchor: (i32, i32),
    menu_w: f32,
    menu_h: f32,
    items: Vec<(String, bool)>,
    hovered_idx: Option<usize>,
    base_pixels: Option<Vec<u8>>,
    base_theme_key: Option<(bool, bool, u16)>,
    configured: bool,
}

pub(crate) fn effective_scale_from(
    fractional_120: Option<u32>,
    integer_scale: i32,
    has_viewport: bool,
) -> f32 {
    if has_viewport {
        if let Some(s120) = fractional_120 {
            return (s120 as f32 / 120.0).clamp(1.0, 4.0);
        }
    }
    (integer_scale.max(1) as f32).clamp(1.0, 4.0)
}

pub(crate) fn compute_physical_buffer_size(
    logical_w: u32,
    logical_h: u32,
    scale: f32,
) -> (i32, i32, usize) {
    let eff = scale.clamp(1.0, 4.0);
    let phys_w = ((logical_w.max(1) as f32) * eff).round().max(1.0) as i32;
    let phys_h = ((logical_h.max(1) as f32) * eff).round().max(1.0) as i32;
    let needed = (phys_w as usize).saturating_mul(4).saturating_mul(phys_h as usize);
    (phys_w, phys_h, needed)
}

const FRAME_CALLBACK_FALLBACK_MS: u64 = 120;

fn should_draw_now(
    dirty: bool,
    animating: bool,
    first_configure: bool,
    frame_callback_pending: bool,
    since_last_draw: Duration,
) -> bool {
    if first_configure || (!dirty && !animating) {
        return false;
    }
    if !frame_callback_pending {
        return true;
    }
    dirty && since_last_draw >= Duration::from_millis(FRAME_CALLBACK_FALLBACK_MS)
}

fn app_dispatch_timeout(
    dirty: bool,
    animating: bool,
    first_configure: bool,
    frame_callback_pending: bool,
    caret_active: bool,
    millis_until_caret: u64,
    has_pending_background: bool,
) -> Duration {
    if !first_configure && (dirty || animating) && !frame_callback_pending {
        Duration::ZERO
    } else if caret_active {
        let max_wait = if has_pending_background { 33 } else { 100 };
        Duration::from_millis(millis_until_caret.clamp(12, max_wait))
    } else if has_pending_background {
        Duration::from_millis(33)
    } else {
        Duration::from_millis(100)
    }
}

struct AppHost<A: RageApp> {
    app: A,
    registry_state: RegistryState,
    compositor_state: CompositorState,
    xdg_shell: XdgShell,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    popup_pool: SlotPool,
    buffers: [Option<Buffer>; 2],
    prev_frame_pixels: Vec<u8>,
    scratch_frame_pixels: Vec<u8>,
    window: Window,
    #[allow(dead_code)]
    fractional_scale_mgr: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
    #[allow(dead_code)]
    fractional_scale: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    fractional_scale_120: Option<u32>,
    text_input_mgr: Option<ZwpTextInputManagerV3>,
    text_input: Option<ZwpTextInputV3>,
    text_input_enabled: bool,
    ime_pending_commit: Option<String>,
    ime_pending_delete: Option<(u32, u32)>,
    #[allow(dead_code)]
    ime_pending_preedit: Option<String>,
    active_popup: Option<ActiveContextPopup>,
    text_input_popup: Option<TextInputPopupState>,
    width: u32,
    height: u32,
    scale_factor: i32,
    maximized: bool,
    exit: bool,
    first_configure: bool,
    frame_callback_pending: bool,
    dirty: bool,
    widgets_dirty: bool,
    seat: Option<wl_seat::WlSeat>,
    data_device_manager: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    copy_source: Option<CopyPasteSource>,
    drag_source: Option<DragSource>,
    drag_payload: Option<Vec<u8>>,
    drag_action: DndAction,
    incoming_dnd_pos: Option<(f32, f32)>,
    incoming_dnd_uris: bool,
    incoming_dnd_action: DndAction,
    dnd_drop_rx: Option<mpsc::Receiver<(Vec<std::path::PathBuf>, f32, f32, bool)>>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    last_press_serial: Option<u32>,
    last_input_serial: u32,
    fonts: FontCache,
    ui: UiInteraction,
    cached_widgets: Vec<Widget>,
    theme_rx: mpsc::Receiver<ThemeSnapshot>,
    synced_theme: Option<ThemeSnapshot>,
    loop_handle: LoopHandle<'static, AppHost<A>>,
    last_title: String,
    last_titlebar_click: Option<Instant>,
    last_draw: Instant,
    last_caret_visible: bool,
    ctrl_down: bool,
    shift_down: bool,
    keyboard_layout: u32,
}

/// Launches a RageOS Wayland application window and runs its event loop.
pub fn run_app<A: RageApp + 'static>(
    app: A,
    initial_width: u32,
    initial_height: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();

    let mut event_loop: EventLoop<AppHost<A>> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue).insert(loop_handle.clone())?;

    let compositor = CompositorState::bind(&globals, &qh)?;
    let xdg_shell = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let data_device_manager = DataDeviceManagerState::bind(&globals, &qh).ok();
    let fractional_scale_mgr = globals
        .bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ())
        .ok();
    let viewporter = globals
        .bind::<WpViewporter, _, _>(&qh, 1..=1, ())
        .ok();
    let text_input_mgr = globals
        .bind::<ZwpTextInputManagerV3, _, _>(&qh, 1..=1, ())
        .ok();

    let surface = compositor.create_surface(&qh);
    let fractional_scale = fractional_scale_mgr
        .as_ref()
        .map(|m| m.get_fractional_scale(&surface, &qh, ()));
    let viewport = viewporter
        .as_ref()
        .map(|v| v.get_viewport(&surface, &qh, ()));
    let window = xdg_shell.create_window(surface, WindowDecorations::None, &qh);
    window.set_title(app.title());
    window.set_app_id(app.app_id());
    if let Some((fw, fh)) = app.fixed_size() {
        window.set_min_size(Some((fw, fh)));
        window.set_max_size(Some((fw, fh)));
    } else {
        window.set_min_size(Some((360, 260)));
    }
    if app.frameless_fullscreen() {
        window.set_fullscreen(None);
    }
    window.commit();

    let pool = SlotPool::new((initial_width * initial_height * 4) as usize * 2, &shm)?;
    let popup_pool = SlotPool::new(260 * 440 * 4, &shm)?;

    let initial_title = app.title().to_string();
    let mut host = AppHost {
        app,
        registry_state: RegistryState::new(&globals),
        compositor_state: compositor,
        xdg_shell,
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        popup_pool,
        buffers: [None, None],
        prev_frame_pixels: Vec::new(),
        scratch_frame_pixels: Vec::new(),
        window,
        fractional_scale_mgr,
        viewporter,
        fractional_scale,
        viewport,
        fractional_scale_120: None,
        text_input_mgr,
        text_input: None,
        text_input_enabled: false,
        ime_pending_commit: None,
        ime_pending_delete: None,
        ime_pending_preedit: None,
        active_popup: None,
        text_input_popup: None,
        width: initial_width,
        height: initial_height,
        scale_factor: 1,
        maximized: false,
        exit: false,
        first_configure: true,
        frame_callback_pending: false,
        dirty: true,
        widgets_dirty: true,
        seat: None,
        data_device_manager,
        data_device: None,
        copy_source: None,
        drag_source: None,
        drag_payload: None,
        drag_action: DndAction::None,
        incoming_dnd_pos: None,
        incoming_dnd_uris: false,
        incoming_dnd_action: DndAction::Copy,
        dnd_drop_rx: None,
        keyboard: None,
        pointer: None,
        last_press_serial: None,
        last_input_serial: 0,
        fonts: FontCache::new(),
        ui: UiInteraction::default(),
        cached_widgets: Vec::new(),
        theme_rx: spawn_theme_listener(),
        synced_theme: None,
        loop_handle,
        last_title: initial_title,
        last_titlebar_click: None,
        last_draw: Instant::now() - Duration::from_secs(1),
        last_caret_visible: false,
        ctrl_down: false,
        shift_down: false,
        keyboard_layout: 0,
    };

    let _clipboard_guard = ClipboardHostGuard;
    let mut prev_animating = false;
    loop {
        let caret_active = host.ui.active_window
            && (host.ui.focused_input_id.is_some() || host.app.has_active_text_caret());
        let timeout = app_dispatch_timeout(
            host.dirty,
            prev_animating,
            host.first_configure,
            host.frame_callback_pending,
            caret_active,
            host.ui.millis_until_caret_toggle(),
            host.app.has_pending_background(),
        );
        event_loop.dispatch(timeout, &mut host)?;
        host.flush_pending_clipboard(&qh, &conn);
        host.maybe_start_outgoing_dnd(&conn, &qh);
        host.poll_incoming_dnd_drops();
        host.sync_text_input_state();
        while let Ok(snap) = host.theme_rx.try_recv() {
            host.synced_theme = Some(snap.clone());
            host.app.on_theme_sync(snap);
            host.dirty = true;
            host.widgets_dirty = true;
        }
        if host.app.poll_background() {
            host.dirty = true;
            host.widgets_dirty = true;
        }
        host.flush_pending_clipboard(&qh, &conn);
        host.sync_text_input_state();
        host.ui.now = Instant::now();
        let caret_now_active = host.ui.active_window
            && (host.ui.focused_input_id.is_some() || host.app.has_active_text_caret());
        let caret_vis = caret_now_active && host.ui.caret_visible();
        if caret_vis != host.last_caret_visible {
            host.last_caret_visible = caret_vis;
            host.dirty = true;
        }
        let animating = host.ui.any_animations_active()
            || host.app.custom_animating()
            || has_active_spinner(&host.cached_widgets);
        prev_animating = animating;
        let mut need_flush = false;
        if should_draw_now(
            host.dirty,
            animating,
            host.first_configure,
            host.frame_callback_pending,
            host.last_draw.elapsed(),
        ) {
            host.draw(&qh);
            need_flush = true;
        }
        if let Some(op) = host.app.take_window_op() {
            host.apply_window_op(op, None);
            need_flush = true;
        }
        let cur_title = host.app.title();
        if cur_title != host.last_title {
            host.last_title = cur_title.to_string();
            host.window.set_title(cur_title);
            need_flush = true;
        }
        if need_flush {
            let _ = conn.flush();
        }
        if host.exit {
            break;
        }
    }

    Ok(())
}

impl<A: RageApp + 'static> AppHost<A> {
    fn flush_pending_clipboard(&mut self, qh: &QueueHandle<Self>, conn: &Connection) {
        let mimes: Option<Vec<String>> = {
            let (lock, _) = native_clipboard();
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            if !guard.pending_publish {
                None
            } else {
                guard.pending_publish = false;
                Some(guard.owned_payloads.iter().map(|(m, _)| m.clone()).collect())
            }
        };
        let Some(mimes) = mimes else {
            return;
        };
        let (Some(mgr), Some(dev)) = (&self.data_device_manager, &self.data_device) else {
            return;
        };
        let src = mgr.create_copy_paste_source(qh, mimes);
        src.set_selection(dev, self.last_input_serial);
        self.copy_source = Some(src);
        let _ = conn.flush();
    }

    fn maybe_start_outgoing_dnd(&mut self, conn: &Connection, qh: &QueueHandle<Self>) {
        let Some(dnd) = self.app.take_dnd_start() else {
            return;
        };
        if dnd.paths.is_empty() {
            return;
        }
        let (Some(mgr), Some(dev), Some(serial)) = (
            &self.data_device_manager,
            &self.data_device,
            self.last_press_serial,
        ) else {
            return;
        };
        let payload = encode_file_uri_list(&dnd.paths).into_bytes();
        let actions = if dnd.allow_move {
            DndAction::Copy | DndAction::Move
        } else {
            DndAction::Copy
        };
        let drag_src = mgr.create_drag_and_drop_source(qh, ["text/uri-list"], actions);
        self.drag_payload = Some(payload);
        self.drag_action = DndAction::None;
        drag_src.start_drag(dev, self.window.wl_surface(), None, serial);
        self.drag_source = Some(drag_src);
        let _ = conn.flush();
    }

    fn poll_incoming_dnd_drops(&mut self) {
        let Some(rx) = &self.dnd_drop_rx else {
            return;
        };
        let mut drops = Vec::new();
        while let Ok(item) = rx.try_recv() {
            drops.push(item);
        }
        if drops.is_empty() {
            return;
        }
        let w = self.width as f32;
        let h = self.height as f32;
        for (paths, px, py, is_move) in drops {
            if self.app.on_external_dnd_drop(paths, px, py, w, h, is_move) {
                self.dirty = true;
                self.widgets_dirty = true;
            }
        }
    }

    fn effective_theme(&self) -> RageTheme {
        self.app.theme().clone()
    }

    fn apply_window_op(&mut self, op: WindowOp, serial: Option<u32>) {
        match op {
            WindowOp::Move => {
                if let (Some(seat), Some(ser)) = (&self.seat, serial) {
                    self.window.move_(seat, ser);
                }
            }
            WindowOp::Minimize => self.window.set_minimized(),
            WindowOp::ToggleMaximize => {
                if self.app.fixed_size().is_none() {
                    if self.maximized {
                        self.window.unset_maximized();
                    } else {
                        self.window.set_maximized();
                    }
                    self.maximized = !self.maximized;
                }
            }
            WindowOp::Close => {
                if self.app.allow_close() {
                    self.exit = true;
                }
            }
        }
    }

    fn rebuild_widgets(&mut self) {
        let theme = self.effective_theme();
        let right_btns = matches!(theme.shell.buttons_side, rage_theme::WindowButtonsSide::Right);
        self.ui.viewport_height = self.height as f32;
        let ctx = UiContext {
            width: self.width as f32,
            height: self.height as f32,
            titlebar_height: theme.geometry.titlebar_height,
            titlebar_left_inset: if right_btns { 14.0 } else { 92.0 },
            titlebar_right_inset: if right_btns { 92.0 } else { 14.0 },
        };
        let mut widgets = Vec::with_capacity(16);
        widgets.push(Widget::TitleBar {
            rect: Rect::new(0.0, 0.0, ctx.width, ctx.titlebar_height),
            title: self.app.title().to_string(),
            split_sidebar: self.app.split_sidebar_width(),
        });
        widgets.extend(self.app.view(&ctx));
        self.cached_widgets = widgets;
        if let Some(ref fid) = self.ui.focused_input_id {
            if !is_text_input_id(&self.cached_widgets, fid) {
                self.ui.focused_input_id = None;
            }
        }
    }

    fn effective_scale(&self) -> f32 {
        effective_scale_from(
            self.fractional_scale_120,
            self.scale_factor,
            self.viewport.is_some(),
        )
    }

    fn draw_active_popup(&mut self) {
        let theme = self.app.theme().clone();
        let scale = self.effective_scale();
        let has_global_vp = self.viewport.is_some();
        let Some(p) = &mut self.active_popup else {
            return;
        };
        if !p.configured {
            return;
        }
        let surf_w = (p.menu_w.ceil() as i32 + POPUP_SHADOW_PAD * 2).max(16);
        let surf_h = (p.menu_h.ceil() as i32 + POPUP_SHADOW_PAD * 2).max(16);
        let eff_scale = if p.viewport.is_some() && has_global_vp {
            scale
        } else {
            (self.scale_factor.max(1) as f32).clamp(1.0, 4.0)
        };
        let (phys_w, phys_h, needed) =
            compute_physical_buffer_size(surf_w as u32, surf_h as u32, eff_scale);
        let stride = phys_w * 4;
        if self.popup_pool.len() < needed * 2 {
            let _ = self.popup_pool.resize(needed * 2);
        }
        let free_slot = if p.buffers[0]
            .as_ref()
            .is_some_and(|b| {
                b.stride() == stride
                    && b.height() == phys_h
                    && self.popup_pool.canvas(b).is_some()
            }) {
            Some(0)
        } else if p.buffers[1]
            .as_ref()
            .is_some_and(|b| {
                b.stride() == stride
                    && b.height() == phys_h
                    && self.popup_pool.canvas(b).is_some()
            }) {
            Some(1)
        } else {
            p.buffers = [None, None];
            None
        };
        let slot = match free_slot {
            Some(idx) => idx,
            None => {
                let idx = if p.buffers[0].is_none() {
                    0
                } else if p.buffers[1].is_none() {
                    1
                } else {
                    0
                };
                let (buf, _) = self
                    .popup_pool
                    .create_buffer(phys_w, phys_h, stride, wl_shm::Format::Argb8888)
                    .expect("create popup shm buffer");
                p.buffers[idx] = Some(buf);
                idx
            }
        };
        let pixels = self
            .popup_pool
            .canvas(p.buffers[slot].as_ref().expect("popup slot buffer"))
            .expect("acquired popup buffer canvas");
        let scale_key = (eff_scale * 100.0).round() as u16;
        let theme_key = (
            matches!(theme.mode, rage_theme::ThemeMode::Dark),
            theme.geometry.continuous_corners,
            scale_key,
        );
        if p.base_pixels.as_ref().is_none_or(|b| b.len() != needed)
            || p.base_theme_key != Some(theme_key)
        {
            let mut base = vec![0u8; needed];
            {
                let mut base_canvas = Canvas::new_scaled(phys_w, phys_h, eff_scale, &mut base);
                draw_context_menu_shell(
                    &mut base_canvas,
                    &theme,
                    POPUP_SHADOW_PAD as f32,
                    POPUP_SHADOW_PAD as f32,
                    p.menu_w,
                    &p.items,
                );
            }
            p.base_pixels = Some(base);
            p.base_theme_key = Some(theme_key);
        }
        if let Some(base) = &p.base_pixels {
            pixels.copy_from_slice(base);
        }
        let mut canvas = Canvas::new_scaled(phys_w, phys_h, eff_scale, pixels);
        draw_context_menu_items_hovered(
            &mut canvas,
            &mut self.fonts,
            &theme,
            POPUP_SHADOW_PAD as f32,
            POPUP_SHADOW_PAD as f32,
            p.menu_w,
            &p.items,
            p.hovered_idx,
        );
        let surface = p.popup.wl_surface();
        if let Some(vp) = &p.viewport {
            vp.set_destination(surf_w, surf_h);
        } else {
            surface.set_buffer_scale(eff_scale.round().clamp(1.0, 4.0) as i32);
        }
        surface.damage_buffer(0, 0, phys_w, phys_h);
        if let Some(buf) = p.buffers[slot].as_ref() {
            let _ = buf.attach_to(surface);
        }
        surface.commit();
    }

    fn dismiss_active_popup(&mut self) -> bool {
        self.text_input_popup = None;
        if let Some(p) = self.active_popup.take() {
            if let Some(vp) = p.viewport {
                vp.destroy();
            }
            if p.id != TEXT_INPUT_CTX_ID {
                self.app.on_action(WidgetAction {
                    id: p.id,
                    value: ActionValue::Bool(false),
                });
            }
            self.dirty = true;
            return true;
        }
        false
    }

    fn clear_focused_text_input(&mut self, input_id: &str, count: usize) {
        for _ in 0..count {
            self.app.on_text_input(input_id, KeyInput::Backspace);
        }
    }

    fn handle_text_input_ctx_action(&mut self, input_id: &str, hit_idx: Option<usize>) {
        let cur = find_text_input_text_by_id(&self.cached_widgets, input_id).unwrap_or_default();
        let is_secret = input_id.to_ascii_lowercase().contains("pass");
        let mut modified = false;
        match hit_idx {
            Some(0) if !cur.is_empty() && !is_secret => {
                clipboard_set(&cur);
                self.clear_focused_text_input(input_id, cur.chars().count());
                modified = true;
            }
            Some(1) if !cur.is_empty() && !is_secret => {
                clipboard_set(&cur);
            }
            Some(2) => {
                if let Some(clip) = clipboard_get() {
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        self.app.on_text_input(input_id, KeyInput::Char(ch));
                        modified = true;
                    }
                }
            }
            Some(4) if !cur.is_empty() => {
                self.clear_focused_text_input(input_id, cur.chars().count());
                modified = true;
            }
            _ => {}
        }
        if modified {
            self.ui.reset_caret_blink();
            self.last_caret_visible = true;
        }
        self.dirty = true;
    }

    fn sync_context_popup(&mut self, qh: &QueueHandle<Self>) {
        let menu = self
            .cached_widgets
            .iter()
            .find_map(|w| match w {
                Widget::ContextMenu { rect, id, items } if !items.is_empty() => {
                    Some((*rect, id.clone(), items.clone()))
                }
                _ => None,
            })
            .or_else(|| {
                self.text_input_popup.as_ref().map(|tp| {
                    (
                        Rect::new(tp.anchor.0, tp.anchor.1, 188.0, 0.0),
                        TEXT_INPUT_CTX_ID.to_string(),
                        tp.items.clone(),
                    )
                })
            });
        let Some((rect, id, items)) = menu else {
            self.active_popup = None;
            return;
        };
        let menu_w = rect.w.max(120.0);
        let menu_h = context_menu_total_height(&items).max(rect.h);
        let anchor = (rect.x.round() as i32, rect.y.round() as i32);
        let scale_key = (self.effective_scale() * 100.0).round() as u16;
        let theme_key = {
            let t = self.app.theme();
            (
                matches!(t.mode, rage_theme::ThemeMode::Dark),
                t.geometry.continuous_corners,
                scale_key,
            )
        };
        let unchanged = self.active_popup.as_ref().is_some_and(|p| {
            p.id == id && p.anchor == anchor && p.items == items && (p.menu_w - menu_w).abs() < 0.5
        });
        if unchanged {
            let needs_theme_redraw = self
                .active_popup
                .as_ref()
                .is_some_and(|p| p.base_theme_key != Some(theme_key));
            if needs_theme_redraw {
                self.draw_active_popup();
            }
            return;
        }
        self.active_popup = None;
        let Ok(positioner) = XdgPositioner::new(&self.xdg_shell) else {
            return;
        };
        let surf_w = menu_w.ceil() as i32 + POPUP_SHADOW_PAD * 2;
        let surf_h = menu_h.ceil() as i32 + POPUP_SHADOW_PAD * 2;
        positioner.set_size(surf_w, surf_h);
        positioner.set_anchor_rect(anchor.0, anchor.1, 1, 1);
        positioner.set_offset(-POPUP_SHADOW_PAD, -POPUP_SHADOW_PAD);
        positioner.set_anchor(Anchor::TopLeft);
        positioner.set_gravity(Gravity::BottomRight);
        positioner.set_constraint_adjustment(
            ConstraintAdjustment::FlipX
                | ConstraintAdjustment::FlipY
                | ConstraintAdjustment::SlideX
                | ConstraintAdjustment::SlideY,
        );
        let Ok(surf) = Surface::new(&self.compositor_state, qh) else {
            return;
        };
        let Ok(popup) = Popup::from_surface(
            Some(self.window.xdg_surface()),
            &positioner,
            qh,
            surf,
            &self.xdg_shell,
        ) else {
            return;
        };
        if let (Some(seat), Some(serial)) = (&self.seat, self.last_press_serial) {
            popup.xdg_popup().grab(seat, serial);
        }
        let popup_viewport = self
            .viewporter
            .as_ref()
            .map(|v| v.get_viewport(popup.wl_surface(), qh, ()));
        popup.wl_surface().commit();
        self.active_popup = Some(ActiveContextPopup {
            popup,
            viewport: popup_viewport,
            buffers: [None, None],
            id,
            anchor,
            menu_w,
            menu_h,
            items,
            hovered_idx: None,
            base_pixels: None,
            base_theme_key: None,
            configured: false,
        });
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if self.widgets_dirty {
            self.rebuild_widgets();
            self.widgets_dirty = false;
        }
        self.sync_context_popup(qh);
        let width = self.width.max(1);
        let height = self.height.max(1);
        let scale = self.effective_scale();
        let (phys_w, phys_h, needed) = compute_physical_buffer_size(width, height, scale);
        let stride = phys_w * 4;
        if self.pool.len() < needed * 2 {
            let _ = self.pool.resize(needed * 2);
        }

        if self.buffers[0]
            .as_ref()
            .is_some_and(|b| b.stride() != stride || b.height() != phys_h)
        {
            self.buffers[0] = None;
        }
        if self.buffers[1]
            .as_ref()
            .is_some_and(|b| b.stride() != stride || b.height() != phys_h)
        {
            self.buffers[1] = None;
        }
        let free_slot = if self.buffers[0]
            .as_ref()
            .is_some_and(|b| self.pool.canvas(b).is_some())
        {
            0
        } else if self.buffers[1]
            .as_ref()
            .is_some_and(|b| self.pool.canvas(b).is_some())
        {
            1
        } else if self.buffers[0].is_none() {
            let (b, _) = self
                .pool
                .create_buffer(phys_w, phys_h, stride, wl_shm::Format::Argb8888)
                .expect("create primary shm buffer");
            self.buffers[0] = Some(b);
            0
        } else if self.buffers[1].is_none() {
            let (b, _) = self
                .pool
                .create_buffer(phys_w, phys_h, stride, wl_shm::Format::Argb8888)
                .expect("create secondary shm buffer");
            self.buffers[1] = Some(b);
            1
        } else {
            let (b, _) = self
                .pool
                .create_buffer(phys_w, phys_h, stride, wl_shm::Format::Argb8888)
                .expect("replace busy shm buffer");
            self.buffers[0] = Some(b);
            0
        };

        self.scratch_frame_pixels.resize(needed, 0);
        self.scratch_frame_pixels.fill(0);
        let custom_drawn = {
            let mut canvas =
                Canvas::new_scaled(phys_w, phys_h, scale, &mut self.scratch_frame_pixels);
            self.ui.now = Instant::now();
            self.app
                .custom_draw(&mut canvas, &mut self.fonts, &self.ui, width as f32, height as f32)
        };

        if !custom_drawn {
            let theme = self.app.theme().clone();
            let palette = theme.palette();
            let mut canvas =
                Canvas::new_scaled(phys_w, phys_h, scale, &mut self.scratch_frame_pixels);
            let win_radius = if self.maximized {
                0.0
            } else {
                theme.geometry.window_radius
            };

            if theme.geometry.continuous_corners {
                canvas.fill_continuous_rect(
                    0.0,
                    0.0,
                    width as f32,
                    height as f32,
                    win_radius,
                    palette.window_bg,
                );
            } else {
                canvas.fill_rounded_rect(
                    0.0,
                    0.0,
                    width as f32,
                    height as f32,
                    win_radius,
                    palette.window_bg,
                );
            }

            if let Some(sb_w) = self.app.split_sidebar_width() {
                let sb_w = sb_w.clamp(120.0, (width as f32 - 120.0).max(120.0));
                let sb_bg = match theme.mode {
                    ThemeMode::Light => rage_theme::Color::from_rgb_hex(0xEDEEF3),
                    ThemeMode::Dark => rage_theme::Color::from_rgb_hex(0x18181A),
                };
                if theme.geometry.continuous_corners {
                    canvas.fill_continuous_rect(0.0, 0.0, sb_w, height as f32, win_radius, sb_bg);
                } else {
                    canvas.fill_rounded_rect(0.0, 0.0, sb_w, height as f32, win_radius, sb_bg);
                }
                let sq_w = (win_radius * 1.5).min(sb_w * 0.5);
                if sq_w > 0.0 {
                    canvas.fill_rounded_rect(sb_w - sq_w, 0.0, sq_w, height as f32, 0.0, sb_bg);
                }
                canvas.fill_rounded_rect(sb_w, 0.0, 1.0, height as f32, 0.0, palette.separator);
            }

            for w in &self.cached_widgets {
                w.draw(&mut canvas, &mut self.fonts, &theme, &self.ui);
            }

            self.app
                .paint_overlay(&mut canvas, &mut self.fonts, &self.ui, width as f32, height as f32);

            for w in &self.cached_widgets {
                if self.active_popup.is_some() && matches!(w, Widget::ContextMenu { .. }) {
                    continue;
                }
                w.draw_popups(&mut canvas, &mut self.fonts, &theme, &self.ui);
            }

            if win_radius > 0.0 {
                canvas.clip_to_window_shape(win_radius, theme.geometry.continuous_corners);
                let is_dark = matches!(theme.mode, ThemeMode::Dark);
                let outer_col = if is_dark {
                    rage_theme::Color::from_rgba8(0, 0, 0, 178)
                } else {
                    rage_theme::Color::from_rgba8(0, 0, 0, 28)
                };
                let inner_highlight =
                    rage_theme::Color::from_rgba8(255, 255, 255, if is_dark { 51 } else { 38 });
                if theme.geometry.continuous_corners {
                    canvas.stroke_continuous_rect(
                        1.0,
                        1.0,
                        (width as f32 - 2.0).max(1.0),
                        (height as f32 - 2.0).max(1.0),
                        (win_radius - 1.0).max(0.0),
                        1.0,
                        inner_highlight,
                    );
                    canvas.stroke_continuous_rect(
                        0.0,
                        0.0,
                        width as f32,
                        height as f32,
                        win_radius,
                        theme.geometry.border_width,
                        outer_col,
                    );
                } else {
                    canvas.stroke_rounded_rect(
                        0.0,
                        0.0,
                        width as f32,
                        height as f32,
                        win_radius,
                        theme.geometry.border_width,
                        outer_col,
                    );
                }
            }
        }

        let first_frame = self.prev_frame_pixels.len() != needed;
        let damage_rects = compute_damage_rects(
            &self.prev_frame_pixels,
            &self.scratch_frame_pixels,
            phys_w,
            phys_h,
        );
        if damage_rects.is_empty() && !first_frame {
            self.dirty = false;
            return;
        }

        let buffer = self.buffers[free_slot]
            .as_ref()
            .expect("allocated ping-pong shm buffer");
        let shm_pixels = self
            .pool
            .canvas(buffer)
            .expect("free ping-pong buffer must yield writable canvas");
        shm_pixels[..needed].copy_from_slice(&self.scratch_frame_pixels);
        if first_frame {
            self.prev_frame_pixels.resize(needed, 0);
            self.prev_frame_pixels
                .copy_from_slice(&self.scratch_frame_pixels);
        } else {
            let stride_u = stride as usize;
            for &(_, ry, _, rh) in &damage_rects {
                let start = (ry.max(0) as usize) * stride_u;
                let end = (((ry + rh).min(phys_h)) as usize) * stride_u;
                if start < end && end <= needed {
                    self.prev_frame_pixels[start..end]
                        .copy_from_slice(&self.scratch_frame_pixels[start..end]);
                }
            }
        }

        let surface = self.window.wl_surface();
        if let Some(vp) = &self.viewport {
            vp.set_destination(width as i32, height as i32);
        } else {
            surface.set_buffer_scale(scale.round().clamp(1.0, 4.0) as i32);
        }
        for (rx, ry, rw, rh) in damage_rects {
            surface.damage_buffer(rx, ry, rw, rh);
        }
        surface.frame(qh, surface.clone());
        buffer.attach_to(surface).expect("attach buffer");
        self.window.commit();
        self.frame_callback_pending = true;
        self.last_draw = Instant::now();
        self.dirty = false;
    }
}

/// Computes tight `(x, y, w, h)` dirty rectangles between two ARGB8888 frames in 32-row bands.
pub(crate) fn compute_damage_rects(
    prev: &[u8],
    curr: &[u8],
    width: i32,
    height: i32,
) -> Vec<(i32, i32, i32, i32)> {
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    let stride = (width as usize) * 4;
    let expected = stride * (height as usize);
    if prev.len() != expected || curr.len() != expected {
        return vec![(0, 0, width, height)];
    }
    if prev == curr {
        return Vec::new();
    }

    const BAND_ROWS: i32 = 32;
    let mut rects: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut y = 0_i32;
    while y < height {
        let y_end = (y + BAND_ROWS).min(height);
        let b_start = (y as usize) * stride;
        let b_end = (y_end as usize) * stride;
        if prev[b_start..b_end] != curr[b_start..b_end] {
            let mut min_x = width;
            let mut max_x = -1_i32;
            let mut first_row = y_end;
            let mut last_row = y - 1;
            for row in y..y_end {
                let r_start = (row as usize) * stride;
                let r_end = r_start + stride;
                let pr = &prev[r_start..r_end];
                let cr = &curr[r_start..r_end];
                if pr != cr {
                    if row < first_row {
                        first_row = row;
                    }
                    last_row = row;
                    if let Some(lx) = (0..width).find(|&x| {
                        let o = (x as usize) * 4;
                        pr[o..o + 4] != cr[o..o + 4]
                    }) {
                        min_x = min_x.min(lx);
                    }
                    if let Some(rx) = (0..width).rev().find(|&x| {
                        let o = (x as usize) * 4;
                        pr[o..o + 4] != cr[o..o + 4]
                    }) {
                        max_x = max_x.max(rx);
                    }
                }
            }
            if max_x >= min_x && last_row >= first_row {
                let rect = (min_x, first_row, max_x - min_x + 1, last_row - first_row + 1);
                if let Some(prev_r) = rects.last_mut() {
                    if prev_r.1 + prev_r.3 >= rect.1
                        && rect.0 <= prev_r.0 + prev_r.2
                        && rect.0 + rect.2 >= prev_r.0
                    {
                        let nx0 = prev_r.0.min(rect.0);
                        let ny0 = prev_r.1.min(rect.1);
                        let nx1 = (prev_r.0 + prev_r.2).max(rect.0 + rect.2);
                        let ny1 = (prev_r.1 + prev_r.3).max(rect.1 + rect.3);
                        *prev_r = (nx0, ny0, nx1 - nx0, ny1 - ny0);
                        y = y_end;
                        continue;
                    }
                }
                rects.push(rect);
                if rects.len() > 8 {
                    let mut ux0 = rects[0].0;
                    let mut uy0 = rects[0].1;
                    let mut ux1 = rects[0].0 + rects[0].2;
                    let mut uy1 = rects[0].1 + rects[0].3;
                    for &(rx, ry, rw, rh) in &rects[1..] {
                        ux0 = ux0.min(rx);
                        uy0 = uy0.min(ry);
                        ux1 = ux1.max(rx + rw);
                        uy1 = uy1.max(ry + rh);
                    }
                    return vec![(ux0, uy0, ux1 - ux0, uy1 - uy0)];
                }
            }
        }
        y = y_end;
    }
    rects
}

impl<A: RageApp + 'static> CompositorHandler for AppHost<A> {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if surface == self.window.wl_surface() {
            let clamped = new_factor.max(1);
            if self.scale_factor != clamped {
                self.scale_factor = clamped;
                if self.fractional_scale_120.is_none() || self.viewport.is_none() {
                    self.buffers = [None, None];
                    self.prev_frame_pixels.clear();
                    self.ui.scale_factor = clamped;
                }
                self.dirty = true;
                self.widgets_dirty = true;
            }
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if surface == self.window.wl_surface() {
            self.frame_callback_pending = false;
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl<A: RageApp + 'static> OutputHandler for AppHost<A> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl<A: RageApp + 'static> WindowHandler for AppHost<A> {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        if self.app.allow_close() {
            self.exit = true;
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let mut size_changed = false;
        if let Some((fw, fh)) = self.app.fixed_size() {
            if self.width != fw || self.height != fh {
                self.width = fw;
                self.height = fh;
                size_changed = true;
            }
            self.maximized = false;
        } else {
            if let (Some(w), Some(h)) = configure.new_size {
                let nw = w.get();
                let nh = h.get();
                if nw != self.width || nh != self.height {
                    self.width = nw;
                    self.height = nh;
                    size_changed = true;
                }
            }
            self.maximized = configure.is_maximized();
        }
        if size_changed || self.first_configure {
            self.buffers = [None, None];
            self.prev_frame_pixels.clear();
            self.frame_callback_pending = false;
        }
        let was_active = self.ui.active_window;
        self.ui.active_window = configure.is_activated();
        if !was_active
            && self.ui.active_window
            && (self.ui.focused_input_id.is_some() || self.app.has_active_text_caret())
        {
            self.ui.reset_caret_blink();
            self.last_caret_visible = true;
        }
        self.dirty = true;
        self.widgets_dirty = true;
        self.sync_text_input_state();
        if self.first_configure {
            self.first_configure = false;
            self.draw(qh);
        }
    }
}

impl<A: RageApp + 'static> SeatHandler for AppHost<A> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.seat.is_none() {
            self.seat = Some(seat.clone());
        }
        if self.text_input.is_none() {
            self.text_input = self
                .text_input_mgr
                .as_ref()
                .map(|m| m.get_text_input(&seat, qh, ()));
        }
        if self.data_device.is_none() {
            if let Some(mgr) = &self.data_device_manager {
                self.data_device = Some(mgr.get_data_device(qh, &seat));
                set_native_clipboard_host_active(true);
            }
        }
    }

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        self.seat = Some(seat.clone());
        if self.text_input.is_none() {
            self.text_input = self
                .text_input_mgr
                .as_ref()
                .map(|m| m.get_text_input(&seat, qh, ()));
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self
                .seat_state
                .get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(|host, _, ev| {
                        host.handle_key_press_event(ev);
                    }),
                )
                .ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl<A: RageApp + 'static> AppHost<A> {
    fn sync_text_input_state(&mut self) {
        let Some(ti) = &self.text_input else {
            return;
        };
        let want_enable = self.ui.active_window
            && (self.ui.focused_input_id.is_some() || self.app.has_active_text_caret());
        if want_enable == self.text_input_enabled {
            return;
        }
        if want_enable {
            ti.enable();
            let rect = self
                .ui
                .focused_input_id
                .as_deref()
                .and_then(|id| find_text_input_rect_by_id(&self.cached_widgets, id));
            let (rx, ry, rw, rh) = rect
                .map(|r| (r.x as i32, r.y as i32, (r.w as i32).max(1), (r.h as i32).max(20)))
                .unwrap_or((0, 0, 1, 20));
            ti.set_cursor_rectangle(rx, ry, rw, rh);
            ti.commit();
            self.text_input_enabled = true;
        } else {
            ti.disable();
            ti.commit();
            self.text_input_enabled = false;
        }
    }

    fn handle_key_press_event(&mut self, event: KeyEvent) {
        let sym = if self.ctrl_down {
            normalize_ctrl_keysym(event.keysym)
        } else {
            event.keysym
        };
        if sym == Keysym::Escape && self.dismiss_active_popup() {
            return;
        }
        if self.app.on_shortcut_key_ex(
            sym,
            self.ctrl_down,
            self.shift_down,
            self.ui.focused_input_id.as_deref(),
        ) {
            if let Some(req) = self.app.take_focus_request() {
                self.ui.focused_input_id = Some(req.clone());
                self.ui.focused_widget_id = Some(req);
                self.ui.reset_caret_blink();
                self.last_caret_visible = true;
            } else if self.ui.focused_input_id.is_some() || self.app.has_active_text_caret() {
                self.ui.reset_caret_blink();
                self.last_caret_visible = true;
            }
            self.dirty = true;
            self.widgets_dirty = true;
            return;
        }
        if self.ctrl_down {
            if let Some(input_id) = self.ui.focused_input_id.clone() {
                let is_secret = input_id.to_ascii_lowercase().contains("pass");
                if (sym == Keysym::c || sym == Keysym::C) && !is_secret {
                    if let Some(cur) = find_text_input_text_by_id(&self.cached_widgets, &input_id) {
                        if !cur.is_empty() {
                            clipboard_set(&cur);
                        }
                    }
                } else if (sym == Keysym::x || sym == Keysym::X) && !is_secret {
                    if let Some(cur) = find_text_input_text_by_id(&self.cached_widgets, &input_id) {
                        if !cur.is_empty() {
                            clipboard_set(&cur);
                            self.clear_focused_text_input(&input_id, cur.chars().count());
                            self.ui.reset_caret_blink();
                            self.last_caret_visible = true;
                            self.dirty = true;
                            self.widgets_dirty = true;
                        }
                    }
                } else if sym == Keysym::v || sym == Keysym::V {
                    if let Some(clip) = clipboard_get() {
                        for ch in clip.chars().filter(|c| !c.is_control()) {
                            self.app.on_text_input(&input_id, KeyInput::Char(ch));
                        }
                        self.ui.reset_caret_blink();
                        self.last_caret_visible = true;
                        self.dirty = true;
                        self.widgets_dirty = true;
                    }
                }
            }
            return;
        }
        let input_id = self.ui.focused_input_id.clone().unwrap_or_default();
        if sym == Keysym::BackSpace {
            self.app.on_text_input(&input_id, KeyInput::Backspace);
            if self.ui.focused_input_id.is_some() || self.app.has_active_text_caret() {
                self.ui.reset_caret_blink();
                self.last_caret_visible = true;
            }
            self.dirty = true;
            self.widgets_dirty = true;
        } else if sym == Keysym::Return {
            self.app.on_text_input(&input_id, KeyInput::Enter);
            if self.ui.focused_input_id.is_some() || self.app.has_active_text_caret() {
                self.ui.reset_caret_blink();
                self.last_caret_visible = true;
            }
            self.dirty = true;
            self.widgets_dirty = true;
        } else if sym == Keysym::Tab {
            let mut ids = Vec::new();
            collect_focusable_ids(&self.cached_widgets, &mut ids);
            if !ids.is_empty() {
                let next_idx = self
                    .ui
                    .focused_widget_id
                    .as_deref()
                    .and_then(|cur| ids.iter().position(|id| id == cur))
                    .map(|i| (i + 1) % ids.len())
                    .unwrap_or(0);
                let next = ids[next_idx].clone();
                self.ui.keyboard_focus = true;
                self.ui.focused_widget_id = Some(next.clone());
                if is_text_input_id(&self.cached_widgets, &next) {
                    self.ui.focused_input_id = Some(next);
                    self.ui.reset_caret_blink();
                    self.last_caret_visible = true;
                } else {
                    self.ui.focused_input_id = None;
                }
                self.dirty = true;
            }
        } else if let Some(txt) = event.utf8 {
            for ch in txt.chars().filter(|c| !c.is_control()) {
                self.app.on_text_input(&input_id, KeyInput::Char(ch));
                if self.ui.focused_input_id.is_some() || self.app.has_active_text_caret() {
                    self.ui.reset_caret_blink();
                    self.last_caret_visible = true;
                }
                self.dirty = true;
                self.widgets_dirty = true;
            }
        }
    }
}

impl<A: RageApp + 'static> KeyboardHandler for AppHost<A> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        serial: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.last_input_serial = serial;
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.ctrl_down = false;
        self.shift_down = false;
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.last_input_serial = serial;
        self.handle_key_press_event(event);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        _: KeyEvent,
    ) {
        self.last_input_serial = serial;
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        layout: u32,
    ) {
        self.ctrl_down = modifiers.ctrl;
        self.shift_down = modifiers.shift;
        self.app.on_modifiers_changed(self.ctrl_down, self.shift_down);
        if self.keyboard_layout != layout {
            self.keyboard_layout = layout;
            self.app.on_keyboard_layout(layout);
            self.dirty = true;
            self.widgets_dirty = true;
        }
    }
}

impl<A: RageApp + 'static> PointerHandler for AppHost<A> {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let mut popup_dirty = false;
        for event in events {
            match event.kind {
                PointerEventKind::Enter { serial }
                | PointerEventKind::Leave { serial }
                | PointerEventKind::Press { serial, .. }
                | PointerEventKind::Release { serial, .. } => {
                    self.last_input_serial = serial;
                }
                PointerEventKind::Motion { .. } | PointerEventKind::Axis { .. } => {}
            }
            let is_popup_surface = self
                .active_popup
                .as_ref()
                .is_some_and(|p| p.popup.wl_surface() == &event.surface);
            if is_popup_surface {
                let (px, py) = (event.position.0 as f32, event.position.1 as f32);
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(p) = &mut self.active_popup {
                            let new_hov = hit_test_context_menu(
                                &p.items,
                                p.menu_w,
                                px - POPUP_SHADOW_PAD as f32,
                                py - POPUP_SHADOW_PAD as f32,
                            );
                            if p.hovered_idx != new_hov {
                                p.hovered_idx = new_hov;
                                popup_dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(p) = &mut self.active_popup {
                            if p.hovered_idx.take().is_some() {
                                popup_dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press { button, serial, .. } => {
                        self.last_press_serial = Some(serial);
                        popup_dirty = false;
                        if button == 0x110 {
                            let hit_idx = self.active_popup.as_ref().and_then(|p| {
                                hit_test_context_menu(
                                    &p.items,
                                    p.menu_w,
                                    px - POPUP_SHADOW_PAD as f32,
                                    py - POPUP_SHADOW_PAD as f32,
                                )
                            });
                            let popup_id = self.active_popup.take().map(|p| p.id);
                            let tp = self.text_input_popup.take();
                            if let Some(id) = popup_id {
                                if id == TEXT_INPUT_CTX_ID {
                                    if let Some(tp) = tp {
                                        self.handle_text_input_ctx_action(&tp.input_id, hit_idx);
                                    }
                                    self.dirty = true;
                                    self.widgets_dirty = true;
                                } else {
                                    let value = hit_idx
                                        .map(ActionValue::Index)
                                        .unwrap_or(ActionValue::Bool(false));
                                    self.app.on_action(WidgetAction { id, value });
                                    self.dirty = true;
                                    self.widgets_dirty = true;
                                }
                            }
                        } else {
                            self.dismiss_active_popup();
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            let (px, py) = (event.position.0 as f32, event.position.1 as f32);
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let prev_hovered = self.ui.hovered_id.clone();
                    let w = self.width as f32;
                    let h = self.height as f32;
                    let mut viewport_dirty = self.app.on_viewport_motion(px, py, w, h);
                    let mut action_triggered = false;
                    if let Some(act) = handle_pointer_motion(&self.cached_widgets, &mut self.ui, px, py) {
                        self.app.on_action(act);
                        viewport_dirty = true;
                        action_triggered = true;
                    }
                    if viewport_dirty {
                        self.widgets_dirty = true;
                    }
                    if viewport_dirty
                        || action_triggered
                        || matches!(event.kind, PointerEventKind::Enter { .. })
                        || self.ui.hovered_id != prev_hovered
                        || self.ui.active_slider_id.is_some()
                        || self.ui.active_switch.is_some()
                        || self.ui.pressed_id.is_some()
                        || self.app.hover_motion_needs_redraw(px, py, w, h)
                    {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.ui.hovered_id = None;
                    self.ui.pressed_id = None;
                    self.ui.active_slider_id = None;
                    self.ui.active_switch = None;
                    self.ui.pointer_x = -1.0;
                    self.ui.pointer_y = -1.0;
                    self.dirty = true;
                }
                PointerEventKind::Press { serial, button, .. } => {
                    self.last_press_serial = Some(serial);
                    self.ui.keyboard_focus = false;
                    self.dismiss_active_popup();
                    const BTN_LEFT: u32 = 0x110;
                    const BTN_RIGHT: u32 = 0x111;
                    if button != BTN_LEFT {
                        if button == BTN_RIGHT {
                            if let Some((input_id, text)) = find_text_input_at(&self.cached_widgets, px, py) {
                                self.ui.focused_input_id = Some(input_id.clone());
                                self.ui.focused_widget_id = Some(input_id.clone());
                                self.ui.reset_caret_blink();
                                self.last_caret_visible = true;
                                let is_secret = input_id.to_ascii_lowercase().contains("pass");
                                let has_text = !text.is_empty();
                                let has_clip = clipboard_get().is_some_and(|c| !c.is_empty());
                                let items = vec![
                                    if has_text && !is_secret { ("Cut".into(), false) } else { ctx_menu_disabled("Cut") },
                                    if has_text && !is_secret { ("Copy".into(), false) } else { ctx_menu_disabled("Copy") },
                                    if has_clip { ("Paste".into(), false) } else { ctx_menu_disabled("Paste") },
                                    ("---".into(), false),
                                    if has_text { ("Clear".into(), true) } else { ctx_menu_disabled("Clear") },
                                ];
                                self.text_input_popup = Some(TextInputPopupState {
                                    input_id,
                                    anchor: (px, py),
                                    items,
                                });
                                self.dirty = true;
                                self.widgets_dirty = true;
                                continue;
                            }
                        }
                        let theme = self.app.theme().clone();
                        if py > theme.geometry.titlebar_height
                            && self.app.on_viewport_press(
                                px,
                                py,
                                button,
                                self.width as f32,
                                self.height as f32,
                            )
                        {
                            self.dirty = true;
                            self.widgets_dirty = true;
                        }
                        continue;
                    }
                    if !self.app.frameless_fullscreen()
                        && self.app.fixed_size().is_none()
                        && !self.maximized
                    {
                        if let Some(edge) =
                            detect_resize_edge(px, py, self.width as f32, self.height as f32)
                        {
                            if let Some(seat) = &self.seat {
                                self.window.resize(seat, serial, edge);
                                continue;
                            }
                        }
                    }
                    if self
                        .app
                        .custom_pointer_press(px, py, self.width as f32, self.height as f32)
                    {
                        if let Some(op) = self.app.take_window_op() {
                            self.apply_window_op(op, Some(serial));
                        }
                        if self.app.has_active_text_caret() {
                            self.ui.reset_caret_blink();
                            self.last_caret_visible = true;
                        }
                        self.dirty = true;
                        self.widgets_dirty = true;
                        continue;
                    }
                    let theme = self.effective_theme();
                    let hit = handle_pointer_press(&self.cached_widgets, &theme, &mut self.ui, px, py);
                    if hit.window_op.is_none()
                        && hit.action.is_none()
                        && py > theme.geometry.titlebar_height
                        && self.app.on_viewport_press(
                            px,
                            py,
                            button,
                            self.width as f32,
                            self.height as f32,
                        )
                    {
                        self.dirty = true;
                        self.widgets_dirty = true;
                        continue;
                    }
                    if let Some(op) = hit.window_op {
                        match op {
                            WindowOp::Move => {
                                let now = Instant::now();
                                let is_double = self
                                    .last_titlebar_click
                                    .is_some_and(|t| now.duration_since(t) <= Duration::from_millis(400));
                                if is_double {
                                    self.last_titlebar_click = None;
                                    if self.app.fixed_size().is_none() {
                                        if self.maximized {
                                            self.window.unset_maximized();
                                        } else {
                                            self.window.set_maximized();
                                        }
                                    }
                                } else {
                                    self.last_titlebar_click = Some(now);
                                    if let Some(seat) = &self.seat {
                                        self.window.move_(seat, serial);
                                    }
                                }
                            }
                            WindowOp::Minimize => self.window.set_minimized(),
                            WindowOp::ToggleMaximize => {
                                if self.app.fixed_size().is_none() {
                                    if self.maximized {
                                        self.window.unset_maximized();
                                    } else {
                                        self.window.set_maximized();
                                    }
                                }
                            }
                            WindowOp::Close => {
                                if self.app.allow_close() {
                                    self.exit = true;
                                }
                            }
                        }
                    }
                    if let Some(act) = hit.action {
                        self.app.on_action(act);
                    }
                    if let Some(req) = self.app.take_focus_request() {
                        self.ui.focused_input_id = Some(req.clone());
                        self.ui.focused_widget_id = Some(req);
                        self.ui.reset_caret_blink();
                        self.last_caret_visible = true;
                    } else if self.ui.focused_input_id.is_some() {
                        self.last_caret_visible = self.ui.caret_visible();
                    }
                    if hit.needs_redraw {
                        self.dirty = true;
                        self.widgets_dirty = true;
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    if let Some(act) = handle_pointer_release(&mut self.ui) {
                        self.app.on_action(act);
                    }
                    let _ = self.app.on_viewport_release(
                        px,
                        py,
                        button,
                        self.width as f32,
                        self.height as f32,
                    );
                    if self
                        .app
                        .custom_pointer_release(px, py, self.width as f32, self.height as f32)
                    {
                        if let Some(op) = self.app.take_window_op() {
                            self.apply_window_op(op, None);
                        }
                    }
                    self.dirty = true;
                    self.widgets_dirty = true;
                }
                PointerEventKind::Axis { vertical, .. } => {
                    self.ui.pointer_x = px;
                    self.ui.pointer_y = py;
                    let delta = if vertical.absolute.abs() > 0.01 {
                        vertical.absolute
                    } else if vertical.discrete != 0 {
                        vertical.discrete as f64 * 18.0
                    } else {
                        0.0
                    };
                    if delta.abs() > 0.01 {
                        self.app.on_scroll_at(delta, px, py);
                        self.dirty = true;
                        self.widgets_dirty = true;
                    }
                }
            }
        }
        if popup_dirty {
            self.draw_active_popup();
        }
    }
}

impl<A: RageApp + 'static> PopupHandler for AppHost<A> {
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        popup: &Popup,
        _config: PopupConfigure,
    ) {
        if let Some(p) = &mut self.active_popup {
            if p.popup.wl_surface() == popup.wl_surface() {
                p.configured = true;
            }
        }
        self.draw_active_popup();
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        if self
            .active_popup
            .as_ref()
            .is_some_and(|p| p.popup.wl_surface() == popup.wl_surface())
        {
            self.dismiss_active_popup();
        }
    }
}

impl<A: RageApp + 'static> ShmHandler for AppHost<A> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl<A: RageApp + 'static> ProvidesRegistryState for AppHost<A> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

impl<A: RageApp + 'static> DataDeviceHandler for AppHost<A> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        data_device: &wl_data_device::WlDataDevice,
        x: f64,
        y: f64,
        _: &wl_surface::WlSurface,
    ) {
        self.incoming_dnd_uris = false;
        self.incoming_dnd_pos = None;
        self.incoming_dnd_action = DndAction::Copy;
        let Some(data) = data_device.data::<DataDeviceData>() else {
            return;
        };
        let Some(offer) = data.drag_offer() else {
            return;
        };
        let has_uris = offer.with_mime_types(|mimes| mimes.iter().any(|m| m == "text/uri-list"));
        if !has_uris {
            offer.accept_mime_type(offer.serial, None);
            return;
        }
        offer.accept_mime_type(offer.serial, Some("text/uri-list".into()));
        offer.set_actions(DndAction::Copy | DndAction::Move, DndAction::Copy);
        let (px, py) = (x as f32, y as f32);
        self.incoming_dnd_uris = true;
        self.incoming_dnd_pos = Some((px, py));
        if self.app.on_external_dnd_enter(px, py, self.width as f32, self.height as f32) {
            self.dirty = true;
            self.widgets_dirty = true;
        }
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {
        if self.incoming_dnd_uris {
            self.incoming_dnd_uris = false;
            self.incoming_dnd_pos = None;
            if self.app.on_external_dnd_leave() {
                self.dirty = true;
                self.widgets_dirty = true;
            }
        }
    }

    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
        x: f64,
        y: f64,
    ) {
        if !self.incoming_dnd_uris {
            return;
        }
        let (px, py) = (x as f32, y as f32);
        self.incoming_dnd_pos = Some((px, py));
        if self.app.on_external_dnd_motion(px, py, self.width as f32, self.height as f32) {
            self.dirty = true;
            self.widgets_dirty = true;
        }
    }

    fn drop_performed(
        &mut self,
        conn: &Connection,
        _: &QueueHandle<Self>,
        data_device: &wl_data_device::WlDataDevice,
    ) {
        if !self.incoming_dnd_uris {
            return;
        }
        let (px, py) = self.incoming_dnd_pos.unwrap_or((0.0, 0.0));
        let is_move = self.incoming_dnd_action == DndAction::Move;
        self.incoming_dnd_uris = false;
        self.incoming_dnd_pos = None;

        let Some(data) = data_device.data::<DataDeviceData>() else {
            return;
        };
        let Some(offer) = data.drag_offer() else {
            return;
        };
        let Ok(mut pipe) = offer.receive("text/uri-list".into()) else {
            offer.finish();
            return;
        };
        let _ = conn.flush();
        let (tx, rx) = mpsc::channel();
        self.dnd_drop_rx = Some(rx);
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = pipe.by_ref().take(1024 * 1024).read_to_end(&mut buf);
            let paths = String::from_utf8(buf)
                .map(|raw| decode_file_uri_list(&raw))
                .unwrap_or_default();
            if !paths.is_empty() {
                let _ = tx.send((paths, px, py, is_move));
            }
        });
        offer.finish();
        let _ = conn.flush();
    }

    fn selection(
        &mut self,
        conn: &Connection,
        _: &QueueHandle<Self>,
        data_device: &wl_data_device::WlDataDevice,
    ) {
        let Some(data) = data_device.data::<DataDeviceData>() else {
            return;
        };
        let Some(offer) = data.selection_offer() else {
            return;
        };
        let (lock, cvar) = native_clipboard();
        let (pick_text, pick_uris) = offer.with_mime_types(|mimes| {
            let text_mime = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"]
                .iter()
                .find(|m| mimes.iter().any(|avail| avail == *m))
                .map(|s| (*s).to_string());
            let has_uris = mimes.iter().any(|m| m == "text/uri-list");
            (text_mime, has_uris)
        });

        let should_fetch = if let Ok(mut guard) = lock.lock() {
            if guard.owned_active {
                false
            } else {
                guard.cached_text = None;
                guard.cached_uris = None;
                guard.fetching_text = pick_text.is_some();
                guard.fetching_uris = pick_uris;
                true
            }
        } else {
            false
        };
        if !should_fetch {
            return;
        }

        let text_pipe = pick_text.and_then(|mime| offer.receive(mime).ok());
        let uri_pipe = if pick_uris {
            offer.receive("text/uri-list".into()).ok()
        } else {
            None
        };
        let _ = conn.flush();

        if let Some(mut pipe) = text_pipe {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = Vec::new();
                let _ = pipe.by_ref().take(1024 * 1024).read_to_end(&mut buf);
                let text = String::from_utf8(buf).ok().filter(|s| !s.is_empty());
                let (lock, cvar) = native_clipboard();
                if let Ok(mut guard) = lock.lock() {
                    if !guard.owned_active {
                        guard.cached_text = text;
                    }
                    guard.fetching_text = false;
                    cvar.notify_all();
                }
            });
        } else if let Ok(mut guard) = lock.lock() {
            guard.fetching_text = false;
            cvar.notify_all();
        }

        if let Some(mut pipe) = uri_pipe {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = Vec::new();
                let _ = pipe.by_ref().take(1024 * 1024).read_to_end(&mut buf);
                let uris = String::from_utf8(buf).ok().filter(|s| !s.is_empty());
                let (lock, cvar) = native_clipboard();
                if let Ok(mut guard) = lock.lock() {
                    if !guard.owned_active {
                        guard.cached_uris = uris;
                    }
                    guard.fetching_uris = false;
                    cvar.notify_all();
                }
            });
        } else if let Ok(mut guard) = lock.lock() {
            guard.fetching_uris = false;
            cvar.notify_all();
        }
    }
}

impl<A: RageApp + 'static> DataSourceHandler for AppHost<A> {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
        mime: String,
        mut fd: WritePipe,
    ) {
        let bytes = if self
            .drag_source
            .as_ref()
            .is_some_and(|s| s.inner() == source)
            && mime == "text/uri-list"
        {
            self.drag_payload.clone()
        } else {
            let (lock, _) = native_clipboard();
            lock.lock()
                .ok()
                .and_then(|g| g.lookup_owned_payload(&mime).map(|s| s.to_vec()))
        };
        if let Some(payload) = bytes {
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = fd.write_all(&payload);
            });
        }
    }

    fn cancelled(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        if self.copy_source.as_ref().is_some_and(|s| s.inner() == source) {
            self.copy_source = None;
            let (lock, cvar) = native_clipboard();
            if let Ok(mut guard) = lock.lock() {
                guard.owned_active = false;
                cvar.notify_all();
            }
        } else if self.drag_source.as_ref().is_some_and(|s| s.inner() == source) {
            self.drag_source = None;
            self.drag_payload = None;
            self.drag_action = DndAction::None;
            self.app.on_outgoing_dnd_finished(false);
            self.dirty = true;
            self.widgets_dirty = true;
        } else {
            source.destroy();
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource) {}

    fn dnd_finished(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        if self.drag_source.as_ref().is_some_and(|s| s.inner() == source) {
            let moved = self.drag_action == DndAction::Move;
            self.drag_source = None;
            self.drag_payload = None;
            self.drag_action = DndAction::None;
            self.app.on_outgoing_dnd_finished(moved);
            self.dirty = true;
            self.widgets_dirty = true;
        }
    }

    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
        action: DndAction,
    ) {
        if self.drag_source.as_ref().is_some_and(|s| s.inner() == source) {
            self.drag_action = action;
        }
    }
}

impl<A: RageApp + 'static> DataOfferHandler for AppHost<A> {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        action: DndAction,
    ) {
        self.incoming_dnd_action = action;
    }
}

delegate_compositor!(@<A: RageApp + 'static> AppHost<A>);
delegate_data_device!(@<A: RageApp + 'static> AppHost<A>);
delegate_output!(@<A: RageApp + 'static> AppHost<A>);
delegate_shm!(@<A: RageApp + 'static> AppHost<A>);
delegate_seat!(@<A: RageApp + 'static> AppHost<A>);
delegate_keyboard!(@<A: RageApp + 'static> AppHost<A>);
delegate_pointer!(@<A: RageApp + 'static> AppHost<A>);
delegate_xdg_shell!(@<A: RageApp + 'static> AppHost<A>);
delegate_xdg_popup!(@<A: RageApp + 'static> AppHost<A>);
delegate_xdg_window!(@<A: RageApp + 'static> AppHost<A>);
delegate_registry!(@<A: RageApp + 'static> AppHost<A>);

impl<A: RageApp + 'static> Dispatch<WpFractionalScaleManagerV1, ()> for AppHost<A> {
    fn event(
        _: &mut Self,
        _: &WpFractionalScaleManagerV1,
        _: <WpFractionalScaleManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: RageApp + 'static> Dispatch<ZwpTextInputManagerV3, ()> for AppHost<A> {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: <ZwpTextInputManagerV3 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: RageApp + 'static> Dispatch<ZwpTextInputV3, ()> for AppHost<A> {
    fn event(
        state: &mut Self,
        ti: &ZwpTextInputV3,
        event: <ZwpTextInputV3 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                state.ime_pending_commit = None;
                state.ime_pending_delete = None;
                state.ime_pending_preedit = None;
                state.text_input_enabled = false;
                state.sync_text_input_state();
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                state.ime_pending_commit = None;
                state.ime_pending_delete = None;
                state.ime_pending_preedit = None;
                state.text_input_enabled = false;
            }
            zwp_text_input_v3::Event::PreeditString { text, .. } => {
                state.ime_pending_preedit = text;
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.ime_pending_commit = text;
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state.ime_pending_delete = Some((before_length, after_length));
            }
            zwp_text_input_v3::Event::Done { .. } => {
                let input_id = state.ui.focused_input_id.clone().unwrap_or_default();
                let mut changed = false;
                if let Some((before_len, _)) = state.ime_pending_delete.take() {
                    for _ in 0..before_len.min(64) {
                        state.app.on_text_input(&input_id, KeyInput::Backspace);
                        changed = true;
                    }
                }
                if let Some(txt) = state.ime_pending_commit.take() {
                    for ch in txt.chars().filter(|c| !c.is_control()) {
                        state.app.on_text_input(&input_id, KeyInput::Char(ch));
                        changed = true;
                    }
                }
                if changed {
                    if state.ui.focused_input_id.is_some() || state.app.has_active_text_caret() {
                        state.ui.reset_caret_blink();
                        state.last_caret_visible = true;
                    }
                    state.dirty = true;
                    state.widgets_dirty = true;
                }
                let _ = ti;
            }
            _ => {}
        }
    }
}

impl<A: RageApp + 'static> Dispatch<WpFractionalScaleV1, ()> for AppHost<A> {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let next = Some(scale.clamp(60, 480));
            if state.fractional_scale_120 != next {
                state.fractional_scale_120 = next;
                state.ui.scale_factor =
                    ((scale as f32 / 120.0).round() as i32).clamp(1, 4);
                state.buffers = [None, None];
                state.prev_frame_pixels.clear();
                state.dirty = true;
                state.widgets_dirty = true;
            }
        }
    }
}

impl<A: RageApp + 'static> Dispatch<WpViewporter, ()> for AppHost<A> {
    fn event(
        _: &mut Self,
        _: &WpViewporter,
        _: <WpViewporter as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: RageApp + 'static> Dispatch<WpViewport, ()> for AppHost<A> {
    fn event(
        _: &mut Self,
        _: &WpViewport,
        _: <WpViewport as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn detect_resize_edge(px: f32, py: f32, w: f32, h: f32) -> Option<ResizeEdge> {
    const M: f32 = 6.0;
    let left = px <= M;
    let right = px >= (w - M);
    let top = py <= M;
    let bottom = py >= (h - M);
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeEdge::TopLeft),
        (_, true, true, _) => Some(ResizeEdge::TopRight),
        (true, _, _, true) => Some(ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(ResizeEdge::BottomRight),
        (true, _, _, _) => Some(ResizeEdge::Left),
        (_, true, _, _) => Some(ResizeEdge::Right),
        (_, _, true, _) => Some(ResizeEdge::Top),
        (_, _, _, true) => Some(ResizeEdge::Bottom),
        _ => None,
    }
}

fn is_text_input_id(widgets: &[Widget], target: &str) -> bool {
    for w in widgets {
        match w {
            Widget::TextInput { id, .. } if id == target => return true,
            Widget::Card { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. }
            | Widget::Modal { children, .. }
            | Widget::Sheet { children, .. }
                if is_text_input_id(children, target) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn has_active_spinner(widgets: &[Widget]) -> bool {
    for w in widgets {
        match w {
            Widget::Spinner { .. } | Widget::GlassButton { loading: true, .. } => return true,
            Widget::Card { children, .. }
            | Widget::ScrollArea { children, .. }
            | Widget::Grid { children, .. }
            | Widget::Popover { children, .. }
            | Widget::Modal { children, .. }
            | Widget::Sheet { children, .. }
                if has_active_spinner(children) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn file_uri_list_roundtrip_handles_spaces_and_unicode() {
        let paths = vec![
            PathBuf::from("/home/user/My Documents/отчёт 2026.pdf"),
            PathBuf::from("/tmp/archive (1).zip"),
        ];
        let encoded = encode_file_uri_list(&paths);
        assert!(encoded.contains("file:///home/user/My%20Documents/"));
        let decoded = decode_file_uri_list(&format!("# comment\r\n{encoded}\r\nfile://localhost/var/log/a%20b.log\r\n"));
        assert_eq!(
            decoded,
            vec![
                paths[0].clone(),
                paths[1].clone(),
                PathBuf::from("/var/log/a b.log"),
            ]
        );
    }

    #[test]
    fn native_clipboard_state_serves_owned_mime_payloads() {
        let mut st = NativeClipboardState {
            active_host: true,
            ..Default::default()
        };
        st.set_owned_payloads(vec![
            ("text/plain;charset=utf-8".into(), b"hello rageos".to_vec()),
            ("UTF8_STRING".into(), b"hello rageos".to_vec()),
        ]);
        assert!(st.owned_active);
        assert!(st.pending_publish);
        assert_eq!(st.owned_text().as_deref(), Some("hello rageos"));
        assert_eq!(
            st.lookup_owned_payload("text/plain;charset=utf-8"),
            Some(b"hello rageos".as_slice())
        );
        assert_eq!(st.owned_uris(), None);

        let uris = encode_file_uri_list(&[PathBuf::from("/tmp/doc 1.txt")]);
        st.set_owned_payloads(vec![("text/uri-list".into(), uris.as_bytes().to_vec())]);
        assert_eq!(st.owned_text(), None);
        assert_eq!(
            decode_file_uri_list(&st.owned_uris().expect("uri list")),
            vec![PathBuf::from("/tmp/doc 1.txt")]
        );
    }

    #[test]
    fn wl_surface_frame_pacing_allows_high_refresh_and_gates_occluded_animations() {
        assert!(!should_draw_now(true, true, true, false, Duration::from_secs(1)));
        assert!(!should_draw_now(false, false, false, false, Duration::from_secs(1)));

        // At 144Hz/240Hz (1ms-6ms intervals), draw proceeds immediately once frame callback arrives.
        assert!(should_draw_now(true, false, false, false, Duration::from_millis(1)));
        assert!(should_draw_now(false, true, false, false, Duration::from_millis(4)));

        // While awaiting compositor frame callback (e.g. occluded window), continuous animations pause cleanly.
        assert!(!should_draw_now(false, true, false, true, Duration::from_millis(500)));

        // Explicit dirty input uses the safety fallback after 120ms if frame callback is stalled.
        assert!(!should_draw_now(true, false, false, true, Duration::from_millis(50)));
        assert!(should_draw_now(true, false, false, true, Duration::from_millis(120)));
    }

    #[test]
    fn app_dispatch_timeout_avoids_busy_polling_while_waiting_for_frame_callback() {
        assert_eq!(
            app_dispatch_timeout(true, false, false, false, false, 500, false),
            Duration::ZERO
        );
        assert_eq!(
            app_dispatch_timeout(false, true, false, false, false, 500, false),
            Duration::ZERO
        );
        assert_eq!(
            app_dispatch_timeout(false, true, false, true, false, 500, false),
            Duration::from_millis(100)
        );
        assert_eq!(
            app_dispatch_timeout(false, true, false, true, true, 40, false),
            Duration::from_millis(40)
        );
        assert_eq!(
            app_dispatch_timeout(false, false, false, true, false, 500, true),
            Duration::from_millis(33)
        );
    }

    #[test]
    fn compute_damage_rects_detects_empty_partial_multi_and_resize_diffs() {
        let w = 128;
        let h = 128;
        let base = vec![0x20u8; (w * h * 4) as usize];

        // Identical frames -> empty damage list
        assert!(compute_damage_rects(&base, &base, w, h).is_empty());

        // Size mismatch (first frame / resize) -> full rect
        assert_eq!(
            compute_damage_rects(&[], &base, w, h),
            vec![(0, 0, w, h)]
        );

        // Single localized widget change -> tight rect around (40, 10)..(50, 12)
        let mut single = base.clone();
        for y in 10..12 {
            for x in 40..50 {
                let off = ((y * w + x) * 4) as usize;
                single[off] = 0xFF;
            }
        }
        assert_eq!(
            compute_damage_rects(&base, &single, w, h),
            vec![(40, 10, 10, 2)]
        );

        // Two separated vertical changes (band 0 and band 3) -> two tight rects
        let mut multi = single.clone();
        let off2 = ((100 * w + 80) * 4) as usize;
        multi[off2] = 0xAA;
        assert_eq!(
            compute_damage_rects(&base, &multi, w, h),
            vec![(40, 10, 10, 2), (80, 100, 1, 1)]
        );
    }

    #[test]
    fn hidpi_effective_scale_and_physical_buffer_sizes() {
        // Without viewport, falls back to integer scale even if fractional_120 is present.
        assert_eq!(effective_scale_from(Some(180), 2, false), 2.0);
        // With viewport, supports exact 120-based fractional factors: 1.0x, 1.25x, 1.5x, 2.0x.
        assert!((effective_scale_from(Some(120), 1, true) - 1.0).abs() < 1e-4);
        assert!((effective_scale_from(Some(150), 1, true) - 1.25).abs() < 1e-4);
        assert!((effective_scale_from(Some(180), 1, true) - 1.5).abs() < 1e-4);
        assert!((effective_scale_from(Some(240), 1, true) - 2.0).abs() < 1e-4);

        let (pw120, ph120, n120) = compute_physical_buffer_size(800, 600, 1.0);
        assert_eq!((pw120, ph120, n120), (800, 600, 800 * 600 * 4));

        let (pw150, ph150, n150) = compute_physical_buffer_size(800, 600, 1.25);
        assert_eq!((pw150, ph150, n150), (1000, 750, 1000 * 750 * 4));

        let (pw180, ph180, n180) = compute_physical_buffer_size(800, 600, 1.5);
        assert_eq!((pw180, ph180, n180), (1200, 900, 1200 * 900 * 4));

        let (pw240, ph240, n240) = compute_physical_buffer_size(800, 600, 2.0);
        assert_eq!((pw240, ph240, n240), (1600, 1200, 1600 * 1200 * 4));
    }
}
