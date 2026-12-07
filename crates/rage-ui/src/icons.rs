//! XDG SVG icon theme loader (pure-Rust `resvg`) with crisp procedural vector fallbacks.

use rage_theme::Color;

use crate::{canvas::Canvas, media::load_cached_icon_arc, widgets::Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Launcher,
    Files,
    Terminal,
    Settings,
    Editor,
    Calculator,
    Calendar,
    Monitor,
    Preview,
    Screenshot,
    Player,
    Clock,
    Stopwatch,
    Timer,
    Disks,
    DriveRemovable,
    Store,
    Trash,
    Folder,
    Home,
    Desktop,
    Download,
    FileDoc,
    Wifi,
    WifiGood,
    WifiWeak,
    WifiOffline,
    Ethernet,
    Network,
    Bluetooth,
    Volume,
    VolumeMuted,
    VolumeLow,
    VolumeMedium,
    ControlCenter,
    Dock,
    Wallpaper,
    Input,
    Info,
    General,
    Update,
    Notifications,
    Fonts,
    Brightness,
    Battery,
    BatteryCharging,
    DarkMode,
    DoNotDisturb,
    Camera,
    Mic,
    Lock,
    Search,
    Power,
    Close,
    Minimize,
    Maximize,
    Restore,
    ArrowLeft,
    ArrowRight,
    ChevronDown,
    ChevronRight,
    Check,
    Clear,
}

impl IconKind {
    pub fn wifi_for_signal(enabled: bool, connected: bool, signal_pct: u8) -> Self {
        if !enabled {
            return Self::WifiOffline;
        }
        if !connected || signal_pct >= 66 {
            Self::Wifi
        } else if signal_pct >= 33 {
            Self::WifiGood
        } else {
            Self::WifiWeak
        }
    }

    pub fn volume_for_level(level: f32) -> Self {
        if level <= 0.01 {
            Self::VolumeMuted
        } else if level < 0.34 {
            Self::VolumeLow
        } else if level < 0.67 {
            Self::VolumeMedium
        } else {
            Self::Volume
        }
    }

    /// Maps an application name or desktop ID to its matching icon.
    pub fn from_app_id(id_or_name: &str) -> Self {
        let lower = id_or_name.to_lowercase();
        if lower.contains("file") || lower.contains("folder") {
            Self::Files
        } else if lower.contains("term") || lower.contains("console") || lower.contains("shell") {
            Self::Terminal
        } else if lower.contains("setting") || lower.contains("control") {
            Self::Settings
        } else if lower.contains("edit") || lower.contains("code") || lower.contains("note") {
            Self::Editor
        } else if lower.contains("calc") {
            Self::Calculator
        } else if lower.contains("cal") {
            Self::Calendar
        } else if lower.contains("clock") || lower.contains("alarm") || lower.contains("timer") {
            Self::Clock
        } else if lower.contains("disk") || lower.contains("storage") {
            Self::Disks
        } else if lower.contains("monit") || lower.contains("proc") || lower.contains("system") {
            Self::Monitor
        } else if lower.contains("prev") || lower.contains("image") || lower.contains("pdf") {
            Self::Preview
        } else if lower.contains("screen") || lower.contains("shot") {
            Self::Screenshot
        } else if lower.contains("play") || lower.contains("video") || lower.contains("music") {
            Self::Player
        } else if lower.contains("store") || lower.contains("software") || lower.contains("pacman") {
            Self::Store
        } else if lower.contains("install") {
            Self::Launcher
        } else if lower.contains("trash") {
            Self::Trash
        } else {
            Self::FileDoc
        }
    }

    /// Candidate XDG icon names (`.svg`) looked up inside `assets/icons` and `/usr/share/icons/RageOS`.
    pub fn xdg_names(self) -> &'static [&'static str] {
        match self {
            Self::Launcher => &["rage-launcher", "view-app-grid-symbolic"],
            Self::Files => &["rage-files", "file-manager", "system-file-manager"],
            Self::Folder => &["folder", "inode-directory"],
            Self::Terminal => &["rage-terminal", "terminal", "utilities-terminal"],
            Self::Settings => &["rage-settings", "preferences-system"],
            Self::Editor => &["rage-editor", "text-editor", "accessories-text-editor"],
            Self::Calculator => &["rage-calc", "calc", "accessories-calculator"],
            Self::Calendar => &["rage-calendar", "calendar"],
            Self::Monitor => &["rage-monitor", "utilities-system-monitor"],
            Self::Preview => &["rage-preview", "image-x-generic"],
            Self::Screenshot => &["rage-screenshot", "accessories-screenshot"],
            Self::Player => &["rage-player", "multimedia-video-player"],
            Self::Clock => &["rage-clock", "preferences-system-time"],
            Self::Stopwatch => &["stopwatch-symbolic", "preferences-system-time"],
            Self::Timer => &["alarm-symbolic", "preferences-system-time"],
            Self::Disks => &["rage-disks", "drive-harddisk-system", "drive-harddisk"],
            Self::DriveRemovable => &["drive-removable-media", "drive-harddisk"],
            Self::Store => &["rage-store", "system-software-install"],
            Self::Trash => &["user-trash", "rage-trash"],
            Self::Home => &["user-home"],
            Self::Desktop => &["user-desktop", "folder-desktop"],
            Self::Download => &["folder-download"],
            Self::FileDoc => &["text-x-generic", "application-octet-stream"],
            Self::Wifi => &["network-wireless-signal-excellent-symbolic", "network-wireless-symbolic"],
            Self::WifiGood => &["network-wireless-signal-good-symbolic", "network-wireless-signal-excellent-symbolic"],
            Self::WifiWeak => &["network-wireless-signal-weak-symbolic", "network-wireless-signal-excellent-symbolic"],
            Self::WifiOffline => &["network-wireless-offline-symbolic", "network-wireless-signal-excellent-symbolic"],
            Self::Ethernet => &[],
            Self::Network => &["network-wired-symbolic"],
            Self::Bluetooth => &["bluetooth-active-symbolic", "bluetooth-symbolic"],
            Self::Volume => &["audio-volume-high-symbolic"],
            Self::VolumeMuted => &["audio-volume-muted-symbolic"],
            Self::VolumeLow => &["audio-volume-low-symbolic"],
            Self::VolumeMedium => &["audio-volume-medium-symbolic"],
            Self::ControlCenter => &["control-center-symbolic"],
            Self::Dock => &["dock-symbolic"],
            Self::Wallpaper => &["wallpaper-symbolic"],
            Self::Input => &["input-keyboard-symbolic"],
            Self::Info => &["dialog-information-symbolic"],
            Self::General => &["preferences-system-symbolic"],
            Self::Update => &["software-update-available-symbolic"],
            Self::Notifications => &["preferences-system-notifications-symbolic"],
            Self::Fonts => &["preferences-desktop-font-symbolic"],
            Self::Brightness => &["display-brightness-symbolic"],
            Self::Battery => &["battery-full-symbolic"],
            Self::BatteryCharging => &["battery-full-charging-symbolic", "battery-full-symbolic"],
            Self::DarkMode => &["weather-clear-night-symbolic", "night-light-symbolic"],
            Self::DoNotDisturb => &["notifications-disabled-symbolic"],
            Self::Camera => &["camera-photo-symbolic"],
            Self::Mic => &["audio-input-microphone-symbolic"],
            Self::Lock => &["system-lock-screen-symbolic"],
            Self::Search => &["edit-find-symbolic", "system-search-symbolic"],
            Self::Power => &["system-shutdown-symbolic"],
            Self::Close => &["window-close-symbolic"],
            Self::Minimize => &["window-minimize-symbolic"],
            Self::Maximize => &["window-maximize-symbolic"],
            Self::Restore => &["window-restore-symbolic"],
            Self::ArrowLeft => &["go-previous-symbolic"],
            Self::ArrowRight => &["go-next-symbolic"],
            Self::ChevronDown => &["pan-down-symbolic"],
            Self::ChevronRight => &["pan-end-symbolic"],
            Self::Check => &["object-select-symbolic"],
            Self::Clear => &["edit-clear-symbolic"],
        }
    }

    /// Candidate strictly monochrome `-symbolic` XDG icon names safe for tinted `draw_glyph_icon`.
    pub fn symbolic_xdg_names(self) -> &'static [&'static str] {
        match self {
            Self::Launcher => &["view-grid-symbolic"],
            Self::Editor => &["document-edit-symbolic"],
            Self::Player => &["media-playback-start-symbolic"],
            Self::Clock => &["alarm-symbolic"],
            Self::Home => &["user-home-symbolic"],
            Self::Desktop => &["user-desktop-symbolic"],
            Self::FileDoc => &["folder-documents-symbolic"],
            Self::Download => &["folder-download-symbolic"],
            Self::Preview => &["folder-pictures-symbolic"],
            Self::Folder | Self::Files => &["folder-symbolic"],
            Self::Trash => &["user-trash-symbolic", "edit-delete-symbolic"],
            Self::Disks => &["drive-harddisk-symbolic"],
            Self::DriveRemovable => &["drive-removable-media-symbolic", "drive-harddisk-symbolic"],
            Self::Monitor => &["utilities-system-monitor-symbolic"],
            // App/hardware kinds without dedicated `-symbolic` SVGs use procedural vector outlines below
            // instead of tinting full-color squircle assets into solid squares.
            Self::Terminal
            | Self::Settings
            | Self::Calculator
            | Self::Calendar
            | Self::Screenshot
            | Self::Store
            | Self::Stopwatch
            | Self::Timer
            | Self::Battery
            | Self::BatteryCharging
            | Self::Clear => &[],
            _ => self.xdg_names(),
        }
    }
}

/// Renders an application icon from its `.desktop` `Icon=` entry (XDG theme or absolute path),
/// falling back seamlessly to RageOS's built-in squircle icon art.
pub fn draw_desktop_app_icon(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    desktop_icon: Option<&str>,
    app_id: &str,
    app_name: &str,
) {
    let px = rect.w.max(rect.h).round() as i32;
    draw_desktop_app_icon_cached(canvas, rect, desktop_icon, app_id, app_name, px);
}

/// Variant of [`draw_desktop_app_icon`] accepting a fixed `raster_px` cache size so animated
/// Dock magnification scales one high-res cached icon instead of re-rasterizing per pixel.
pub fn draw_desktop_app_icon_cached(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    desktop_icon: Option<&str>,
    app_id: &str,
    app_name: &str,
    raster_px: i32,
) {
    if rect.w.max(rect.h).round() as i32 >= 16 {
        let mut candidates: Vec<&str> = Vec::with_capacity(3);
        if let Some(ic) = desktop_icon.map(str::trim).filter(|s| !s.is_empty()) {
            candidates.push(ic);
        }
        let id_clean = app_id.trim();
        if !id_clean.is_empty() && !candidates.contains(&id_clean) {
            candidates.push(id_clean);
        }
        if !candidates.is_empty() {
            if let Some(img) = load_cached_icon_arc(&candidates, raster_px.max(16), None) {
                canvas.blit_premul_bgra(rect.x, rect.y, rect.w, rect.h, &img, 1.0);
                return;
            }
        }
    }
    let kind = {
        let by_id = IconKind::from_app_id(app_id);
        if by_id != IconKind::FileDoc {
            by_id
        } else {
            IconKind::from_app_id(app_name)
        }
    };
    draw_squircle_icon_cached(canvas, rect, kind, raster_px);
}

/// Renders an application squircle icon from the XDG SVG theme (`resvg`), falling back to procedural canvas art.
pub fn draw_squircle_icon(canvas: &mut Canvas<'_>, rect: Rect, kind: IconKind) {
    let px = rect.w.max(rect.h).round() as i32;
    draw_squircle_icon_cached(canvas, rect, kind, px);
}

/// Variant of [`draw_squircle_icon`] using a fixed `raster_px` SVG cache size.
pub fn draw_squircle_icon_cached(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    kind: IconKind,
    raster_px: i32,
) {
    if rect.w.max(rect.h).round() as i32 >= 16 {
        if let Some(svg_img) = load_cached_icon_arc(kind.xdg_names(), raster_px.max(16), None) {
            canvas.blit_premul_bgra(rect.x, rect.y, rect.w, rect.h, &svg_img, 1.0);
            return;
        }
    }

    let (top_col, bot_col) = match kind {
        IconKind::Launcher => (Color::from_rgb_hex(0x4D94FF), Color::from_rgb_hex(0x2563EB)),
        IconKind::Files | IconKind::Folder => (Color::from_rgb_hex(0x52A8FF), Color::from_rgb_hex(0x2D76F7)),
        IconKind::Terminal => (Color::from_rgb_hex(0x474747), Color::from_rgb_hex(0x28282B)),
        IconKind::Settings => (Color::from_rgb_hex(0x7472F2), Color::from_rgb_hex(0x4B49C8)),
        IconKind::Editor => (Color::from_rgb_hex(0xFFB340), Color::from_rgb_hex(0xF57C00)),
        IconKind::Calculator => (Color::from_rgb_hex(0x4A8DFF), Color::from_rgb_hex(0x1D5ED6)),
        IconKind::Calendar => (Color::from_rgb_hex(0xFFFFFF), Color::from_rgb_hex(0xECEFF5)),
        IconKind::Clock => (Color::from_rgb_hex(0x2C2C2E), Color::from_rgb_hex(0x18181A)),
        IconKind::Disks | IconKind::DriveRemovable => (Color::from_rgb_hex(0x8E95A3), Color::from_rgb_hex(0x5E6470)),
        IconKind::Store => (Color::from_rgb_hex(0x1EC8FF), Color::from_rgb_hex(0x2253E6)),
        IconKind::Monitor => (Color::from_rgb_hex(0x2C2F3A), Color::from_rgb_hex(0x171920)),
        IconKind::Preview => (Color::from_rgb_hex(0xC66BFF), Color::from_rgb_hex(0x8E35D6)),
        IconKind::Screenshot => (Color::from_rgb_hex(0x64D2FF), Color::from_rgb_hex(0x1AA3E8)),
        IconKind::Player => (Color::from_rgb_hex(0xFF4F79), Color::from_rgb_hex(0xD91B4C)),
        IconKind::Trash => (Color::from_rgb_hex(0x9BA1AD), Color::from_rgb_hex(0x6B7280)),
        _ => (Color::from_rgb_hex(0x5B8DEF), Color::from_rgb_hex(0x3264D6)),
    };

    let r = (rect.w * 0.24).clamp(6.0, 16.0);
    canvas.fill_continuous_rect(
        rect.x,
        rect.y + 1.5,
        rect.w,
        rect.h,
        r,
        Color::from_rgba8(0, 0, 0, 52),
    );
    canvas.fill_continuous_gradient(rect.x, rect.y, rect.w, rect.h, r, top_col, bot_col);
    canvas.stroke_continuous_rect(
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        r,
        1.0,
        Color::from_rgba8(255, 255, 255, 72),
    );

    let cx = rect.x + rect.w * 0.5;
    let cy = rect.y + rect.h * 0.5;
    let s = rect.w * 0.26;
    let white = Color::from_rgb_hex(0xFFFFFF);

    match kind {
        IconKind::Launcher => {
            let dot_r = (rect.w * 0.055).max(1.8);
            let step = rect.w * 0.18;
            for gy in [-1.0_f32, 0.0, 1.0] {
                for gx in [-1.0_f32, 0.0, 1.0] {
                    canvas.fill_circle(cx + gx * step, cy + gy * step, dot_r, white);
                }
            }
        }
        IconKind::Files | IconKind::Folder => {
            let fw = rect.w * 0.56;
            let fh = rect.h * 0.42;
            let fx = cx - fw * 0.5;
            let fy = cy - fh * 0.42;
            canvas.fill_rounded_rect(fx, fy - 3.0, fw * 0.45, 7.0, 3.0, white.with_alpha(0.85));
            canvas.fill_rounded_rect(fx, fy, fw, fh, 5.0, white);
        }
        IconKind::Terminal => {
            let cyan = Color::from_rgb_hex(0x5AC8FA);
            canvas.draw_line(cx - s, cy - s * 0.65, cx - s * 0.15, cy, 2.2, cyan);
            canvas.draw_line(cx - s * 0.15, cy, cx - s, cy + s * 0.65, 2.2, cyan);
            canvas.draw_line(cx + s * 0.1, cy + s * 0.65, cx + s, cy + s * 0.65, 2.2, white);
        }
        IconKind::Settings => {
            canvas.stroke_circle(cx, cy, s * 0.85, 3.0, white);
            canvas.fill_circle(cx, cy, s * 0.32, white);
            for i in 0..6 {
                let ang = i as f32 * std::f32::consts::PI / 3.0;
                let tx = cx + ang.cos() * s * 1.05;
                let ty = cy + ang.sin() * s * 1.05;
                canvas.fill_circle(tx, ty, 2.2, white);
            }
        }
        IconKind::Editor | IconKind::FileDoc => {
            canvas.draw_line(cx - s, cy - s * 0.6, cx + s, cy - s * 0.6, 2.2, white);
            canvas.draw_line(cx - s, cy, cx + s, cy, 2.2, white);
            canvas.draw_line(cx - s, cy + s * 0.6, cx + s * 0.4, cy + s * 0.6, 2.2, white);
        }
        IconKind::Calculator => {
            canvas.draw_line(cx - s * 0.8, cy - s * 0.5, cx - s * 0.2, cy - s * 0.5, 2.0, white);
            canvas.draw_line(cx - s * 0.5, cy - s * 0.8, cx - s * 0.5, cy - s * 0.2, 2.0, white);
            canvas.draw_line(cx + s * 0.2, cy - s * 0.5, cx + s * 0.8, cy - s * 0.5, 2.0, white);
            canvas.draw_line(cx - s * 0.7, cy + s * 0.35, cx + s * 0.7, cy + s * 0.35, 2.0, white);
            canvas.draw_line(cx - s * 0.7, cy + s * 0.68, cx + s * 0.7, cy + s * 0.68, 2.0, white);
        }
        IconKind::Calendar => {
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h * 0.28, r, Color::from_rgb_hex(0xFF3B30));
            canvas.fill_rounded_rect(rect.x, rect.y + rect.h * 0.16, rect.w, rect.h * 0.12, 0.0, Color::from_rgb_hex(0xFF3B30));
            canvas.fill_circle(cx - s * 0.5, cy + s * 0.3, 2.5, Color::from_rgb_hex(0x1D1D1F));
            canvas.fill_circle(cx + s * 0.5, cy + s * 0.3, 2.5, Color::from_rgb_hex(0x3277FF));
        }
        IconKind::Monitor => {
            let green = Color::from_rgb_hex(0x34C759);
            canvas.draw_line(cx - s * 1.1, cy + s * 0.2, cx - s * 0.45, cy + s * 0.2, 2.2, green);
            canvas.draw_line(cx - s * 0.45, cy + s * 0.2, cx - s * 0.1, cy - s * 0.75, 2.2, green);
            canvas.draw_line(cx - s * 0.1, cy - s * 0.75, cx + s * 0.28, cy + s * 0.65, 2.2, green);
            canvas.draw_line(cx + s * 0.28, cy + s * 0.65, cx + s * 0.6, cy, 2.2, green);
            canvas.draw_line(cx + s * 0.6, cy, cx + s * 1.1, cy, 2.2, green);
        }
        IconKind::Preview => {
            canvas.fill_circle(cx - s * 0.5, cy - s * 0.5, s * 0.28, white);
            canvas.fill_triangle(
                (cx - s, cy + s * 0.8),
                (cx - s * 0.1, cy - s * 0.2),
                (cx + s * 0.9, cy + s * 0.8),
                white.with_alpha(0.92),
            );
        }
        IconKind::Screenshot => {
            canvas.stroke_circle(cx, cy, s * 0.85, 2.4, white);
            canvas.fill_circle(cx, cy, s * 0.35, white);
        }
        IconKind::Player => {
            canvas.fill_triangle(
                (cx - s * 0.5, cy - s * 0.75),
                (cx + s * 0.85, cy),
                (cx - s * 0.5, cy + s * 0.75),
                white,
            );
        }
        IconKind::Clock => {
            canvas.stroke_circle(cx, cy, s * 0.9, 2.2, white);
            canvas.draw_line(cx, cy, cx, cy - s * 0.55, 2.2, white);
            canvas.draw_line(cx, cy, cx + s * 0.42, cy + s * 0.12, 2.0, white);
            canvas.fill_circle(cx, cy, 2.0, white);
        }
        IconKind::Disks | IconKind::DriveRemovable => {
            let bw = rect.w * 0.54;
            let bh = rect.h * 0.34;
            canvas.fill_rounded_rect(cx - bw * 0.5, cy - bh * 0.5, bw, bh, 4.0, white.with_alpha(0.92));
            canvas.fill_circle(cx + bw * 0.3, cy, 2.2, Color::from_rgb_hex(0x3385FF));
        }
        IconKind::Store => {
            canvas.draw_line(cx, cy - s * 0.72, cx - s * 0.62, cy + s * 0.62, 2.6, white);
            canvas.draw_line(cx, cy - s * 0.72, cx + s * 0.62, cy + s * 0.62, 2.6, white);
            canvas.draw_line(cx - s * 0.72, cy + s * 0.25, cx + s * 0.72, cy + s * 0.25, 2.6, white);
        }
        IconKind::Trash => {
            let bw = rect.w * 0.42;
            let bh = rect.h * 0.44;
            canvas.draw_line(cx - bw * 0.6, cy - bh * 0.52, cx + bw * 0.6, cy - bh * 0.52, 2.4, white);
            canvas.fill_rounded_rect(cx - bw * 0.5, cy - bh * 0.36, bw, bh, 4.0, white.with_alpha(0.92));
        }
        _ => {}
    }
}

/// Renders crisp monochrome symbolic SVG/vector glyphs for TopBar, Control Center, Search, TitleBar, and Sidebar.
pub fn draw_glyph_icon(
    canvas: &mut Canvas<'_>,
    cx: f32,
    cy: f32,
    size: f32,
    kind: IconKind,
    color: Color,
) {
    let px = size.round() as i32;
    if px >= 10 {
        let sym_names = kind.symbolic_xdg_names();
        if !sym_names.is_empty() {
            if let Some(svg_img) = load_cached_icon_arc(sym_names, px, Some(color)) {
                let pxf = px as f32;
                canvas.blit_premul_bgra(
                    (cx - pxf * 0.5).round(),
                    (cy - pxf * 0.5).round(),
                    pxf,
                    pxf,
                    &svg_img,
                    color.a,
                );
                return;
            }
        }
    }
    let r = size * 0.5;
    match kind {
        IconKind::Home => {
            canvas.draw_line(cx, cy - r * 0.78, cx - r * 0.85, cy - r * 0.04, 1.45, color);
            canvas.draw_line(cx, cy - r * 0.78, cx + r * 0.85, cy - r * 0.04, 1.45, color);
            canvas.draw_line(cx - r * 0.6, cy - r * 0.22, cx - r * 0.6, cy + r * 0.74, 1.4, color);
            canvas.draw_line(cx + r * 0.6, cy - r * 0.22, cx + r * 0.6, cy + r * 0.74, 1.4, color);
            canvas.draw_line(cx - r * 0.6, cy + r * 0.74, cx - r * 0.18, cy + r * 0.74, 1.4, color);
            canvas.draw_line(cx + r * 0.18, cy + r * 0.74, cx + r * 0.6, cy + r * 0.74, 1.4, color);
            canvas.draw_line(cx - r * 0.18, cy + r * 0.74, cx - r * 0.18, cy + r * 0.24, 1.35, color);
            canvas.draw_line(cx - r * 0.18, cy + r * 0.24, cx + r * 0.18, cy + r * 0.24, 1.35, color);
            canvas.draw_line(cx + r * 0.18, cy + r * 0.24, cx + r * 0.18, cy + r * 0.74, 1.35, color);
        }
        IconKind::Desktop => {
            canvas.stroke_rounded_rect(cx - r * 0.84, cy - r * 0.68, r * 1.68, r * 1.08, 1.8, 1.4, color);
            canvas.draw_line(cx, cy + r * 0.42, cx, cy + r * 0.74, 1.4, color);
            canvas.draw_line(cx - r * 0.42, cy + r * 0.74, cx + r * 0.42, cy + r * 0.74, 1.4, color);
        }
        IconKind::Download => {
            canvas.draw_line(cx, cy - r * 0.74, cx, cy + r * 0.28, 1.45, color);
            canvas.draw_line(cx - r * 0.36, cy - r * 0.06, cx, cy + r * 0.32, 1.45, color);
            canvas.draw_line(cx + r * 0.36, cy - r * 0.06, cx, cy + r * 0.32, 1.45, color);
            canvas.draw_line(cx - r * 0.72, cy + r * 0.38, cx - r * 0.72, cy + r * 0.72, 1.4, color);
            canvas.draw_line(cx - r * 0.72, cy + r * 0.72, cx + r * 0.72, cy + r * 0.72, 1.4, color);
            canvas.draw_line(cx + r * 0.72, cy + r * 0.72, cx + r * 0.72, cy + r * 0.38, 1.4, color);
        }
        IconKind::Folder | IconKind::Files => {
            canvas.stroke_rounded_rect(cx - r * 0.84, cy - r * 0.34, r * 1.68, r * 1.04, 1.8, 1.4, color);
            canvas.draw_line(cx - r * 0.74, cy - r * 0.38, cx - r * 0.62, cy - r * 0.66, 1.35, color);
            canvas.draw_line(cx - r * 0.62, cy - r * 0.66, cx - r * 0.06, cy - r * 0.66, 1.35, color);
            canvas.draw_line(cx - r * 0.06, cy - r * 0.66, cx + r * 0.14, cy - r * 0.38, 1.35, color);
        }
        IconKind::FileDoc | IconKind::Editor => {
            canvas.stroke_rounded_rect(cx - r * 0.64, cy - r * 0.8, r * 1.28, r * 1.6, 1.8, 1.4, color);
            canvas.draw_line(cx - r * 0.34, cy - r * 0.3, cx + r * 0.34, cy - r * 0.3, 1.3, color);
            canvas.draw_line(cx - r * 0.34, cy + r * 0.04, cx + r * 0.34, cy + r * 0.04, 1.3, color);
            canvas.draw_line(cx - r * 0.34, cy + r * 0.38, cx + r * 0.12, cy + r * 0.38, 1.3, color);
        }
        IconKind::Preview => {
            canvas.stroke_rounded_rect(cx - r * 0.82, cy - r * 0.66, r * 1.64, r * 1.32, 2.0, 1.4, color);
            canvas.fill_circle(cx - r * 0.36, cy - r * 0.22, r * 0.16, color);
            canvas.draw_line(cx - r * 0.56, cy + r * 0.44, cx - r * 0.08, cy - r * 0.06, 1.35, color);
            canvas.draw_line(cx - r * 0.08, cy - r * 0.06, cx + r * 0.22, cy + r * 0.24, 1.35, color);
            canvas.draw_line(cx + r * 0.14, cy + r * 0.16, cx + r * 0.38, cy - r * 0.12, 1.35, color);
            canvas.draw_line(cx + r * 0.38, cy - r * 0.12, cx + r * 0.62, cy + r * 0.44, 1.35, color);
        }
        IconKind::Trash => {
            canvas.draw_line(cx - r * 0.68, cy - r * 0.5, cx + r * 0.68, cy - r * 0.5, 1.4, color);
            canvas.draw_line(cx - r * 0.26, cy - r * 0.74, cx + r * 0.26, cy - r * 0.74, 1.35, color);
            canvas.stroke_rounded_rect(cx - r * 0.54, cy - r * 0.38, r * 1.08, r * 1.12, 1.6, 1.4, color);
            canvas.draw_line(cx - r * 0.18, cy - r * 0.12, cx - r * 0.18, cy + r * 0.48, 1.2, color);
            canvas.draw_line(cx + r * 0.18, cy - r * 0.12, cx + r * 0.18, cy + r * 0.48, 1.2, color);
        }
        IconKind::Player => {
            canvas.fill_triangle(
                (cx - r * 0.45, cy - r * 0.65),
                (cx + r * 0.68, cy),
                (cx - r * 0.45, cy + r * 0.65),
                color,
            );
        }
        IconKind::Monitor => {
            canvas.stroke_rounded_rect(cx - r * 0.82, cy - r * 0.62, r * 1.64, r * 1.24, 2.0, 1.35, color);
            canvas.draw_line(cx - r * 0.56, cy + r * 0.1, cx - r * 0.22, cy + r * 0.1, 1.3, color);
            canvas.draw_line(cx - r * 0.22, cy + r * 0.1, cx - r * 0.04, cy - r * 0.32, 1.3, color);
            canvas.draw_line(cx - r * 0.04, cy - r * 0.32, cx + r * 0.16, cy + r * 0.34, 1.3, color);
            canvas.draw_line(cx + r * 0.16, cy + r * 0.34, cx + r * 0.34, cy, 1.3, color);
            canvas.draw_line(cx + r * 0.34, cy, cx + r * 0.56, cy, 1.3, color);
        }
        IconKind::Disks => {
            canvas.stroke_rounded_rect(cx - r * 0.78, cy - r * 0.48, r * 1.56, r * 0.96, 2.2, 1.4, color);
            canvas.fill_circle(cx + r * 0.38, cy, r * 0.16, color);
        }
        IconKind::DriveRemovable => {
            canvas.stroke_rounded_rect(cx - r * 0.34, cy - r * 0.78, r * 0.68, r * 0.38, 1.0, 1.3, color);
            canvas.stroke_rounded_rect(cx - r * 0.52, cy - r * 0.36, r * 1.04, r * 1.14, 2.2, 1.4, color);
        }
        IconKind::Store => {
            canvas.draw_line(cx, cy - r * 0.68, cx - r * 0.55, cy + r * 0.58, 1.5, color);
            canvas.draw_line(cx, cy - r * 0.68, cx + r * 0.55, cy + r * 0.58, 1.5, color);
            canvas.draw_line(cx - r * 0.65, cy + r * 0.22, cx + r * 0.65, cy + r * 0.22, 1.5, color);
        }
        IconKind::Terminal => {
            canvas.draw_line(cx - r * 0.55, cy - r * 0.38, cx - r * 0.1, cy, 1.45, color);
            canvas.draw_line(cx - r * 0.1, cy, cx - r * 0.55, cy + r * 0.38, 1.45, color);
            canvas.draw_line(cx + r * 0.08, cy + r * 0.38, cx + r * 0.62, cy + r * 0.38, 1.45, color);
        }
        IconKind::Launcher => {
            let step = r * 0.5;
            for gx in [-1.0_f32, 0.0, 1.0] {
                for gy in [-1.0_f32, 0.0, 1.0] {
                    canvas.fill_circle(cx + gx * step, cy + gy * step, 1.5, color);
                }
            }
        }
        IconKind::Settings => {
            canvas.stroke_circle(cx, cy, r * 0.58, 1.8, color);
            canvas.fill_circle(cx, cy, r * 0.2, color);
        }
        IconKind::Calendar => {
            canvas.stroke_rounded_rect(cx - r * 0.72, cy - r * 0.62, r * 1.44, r * 1.34, 1.8, 1.4, color);
            canvas.draw_line(cx - r * 0.7, cy - r * 0.24, cx + r * 0.7, cy - r * 0.24, 1.3, color);
        }
        IconKind::Clock => {
            canvas.stroke_circle(cx, cy, r * 0.72, 1.45, color);
            canvas.draw_line(cx, cy, cx, cy - r * 0.42, 1.4, color);
            canvas.draw_line(cx, cy, cx + r * 0.32, cy + r * 0.12, 1.4, color);
        }
        IconKind::Stopwatch => {
            canvas.draw_line(cx - r * 0.24, cy - r * 0.72, cx + r * 0.24, cy - r * 0.72, 1.4, color);
            canvas.draw_line(cx, cy - r * 0.72, cx, cy - r * 0.54, 1.4, color);
            canvas.stroke_circle(cx, cy + r * 0.10, r * 0.64, 1.45, color);
            canvas.draw_line(cx, cy + r * 0.10, cx + r * 0.28, cy - r * 0.20, 1.4, color);
        }
        IconKind::Timer => {
            canvas.draw_line(cx - r * 0.54, cy - r * 0.70, cx + r * 0.54, cy - r * 0.70, 1.45, color);
            canvas.draw_line(cx - r * 0.54, cy + r * 0.70, cx + r * 0.54, cy + r * 0.70, 1.45, color);
            canvas.draw_line(cx - r * 0.44, cy - r * 0.68, cx + r * 0.44, cy + r * 0.68, 1.35, color);
            canvas.draw_line(cx + r * 0.44, cy - r * 0.68, cx - r * 0.44, cy + r * 0.68, 1.35, color);
        }
        IconKind::Calculator => {
            canvas.stroke_rounded_rect(cx - r * 0.66, cy - r * 0.78, r * 1.32, r * 1.56, 1.8, 1.4, color);
            canvas.draw_line(cx - r * 0.36, cy - r * 0.38, cx + r * 0.36, cy - r * 0.38, 1.3, color);
        }
        IconKind::Screenshot => {
            canvas.stroke_rounded_rect(cx - r * 0.78, cy - r * 0.62, r * 1.56, r * 1.24, 2.0, 1.4, color);
            canvas.stroke_circle(cx, cy, r * 0.32, 1.3, color);
        }
        IconKind::Wifi | IconKind::WifiGood | IconKind::WifiWeak | IconKind::WifiOffline => {
            canvas.fill_circle(cx, cy + r * 0.55, 1.5, color);
            canvas.draw_line(cx - r * 0.5, cy + r * 0.1, cx, cy - r * 0.15, 1.5, color);
            canvas.draw_line(cx, cy - r * 0.15, cx + r * 0.5, cy + r * 0.1, 1.5, color);
            canvas.draw_line(cx - r * 0.85, cy - r * 0.25, cx, cy - r * 0.65, 1.5, color);
            canvas.draw_line(cx, cy - r * 0.65, cx + r * 0.85, cy - r * 0.25, 1.5, color);
            if matches!(kind, IconKind::WifiOffline) {
                canvas.draw_line(cx - r * 0.65, cy - r * 0.65, cx + r * 0.65, cy + r * 0.65, 1.4, color);
            }
        }
        IconKind::Ethernet => {
            canvas.draw_line(cx - r * 0.62, cy - r * 0.38, cx - r * 0.96, cy, 1.45, color);
            canvas.draw_line(cx - r * 0.96, cy, cx - r * 0.62, cy + r * 0.38, 1.45, color);
            canvas.draw_line(cx + r * 0.62, cy - r * 0.38, cx + r * 0.96, cy, 1.45, color);
            canvas.draw_line(cx + r * 0.96, cy, cx + r * 0.62, cy + r * 0.38, 1.45, color);
            let dot_r = (r * 0.11).clamp(0.85, 1.35);
            canvas.fill_circle(cx - r * 0.34, cy, dot_r, color);
            canvas.fill_circle(cx, cy, dot_r, color);
            canvas.fill_circle(cx + r * 0.34, cy, dot_r, color);
        }
        IconKind::Bluetooth => {
            canvas.draw_line(cx, cy - r * 0.75, cx, cy + r * 0.75, 1.5, color);
            canvas.draw_line(cx, cy - r * 0.75, cx + r * 0.48, cy - r * 0.32, 1.4, color);
            canvas.draw_line(cx + r * 0.48, cy - r * 0.32, cx - r * 0.42, cy + r * 0.35, 1.4, color);
            canvas.draw_line(cx, cy + r * 0.75, cx + r * 0.48, cy + r * 0.32, 1.4, color);
            canvas.draw_line(cx + r * 0.48, cy + r * 0.32, cx - r * 0.42, cy - r * 0.35, 1.4, color);
        }
        IconKind::Volume => {
            canvas.fill_rounded_rect(cx - r * 0.75, cy - r * 0.28, r * 0.42, r * 0.56, 1.2, color);
            canvas.fill_triangle(
                (cx - r * 0.45, cy),
                (cx + r * 0.15, cy - r * 0.65),
                (cx + r * 0.15, cy + r * 0.65),
                color,
            );
            canvas.draw_line(cx + r * 0.42, cy - r * 0.32, cx + r * 0.56, cy, 1.45, color);
            canvas.draw_line(cx + r * 0.56, cy, cx + r * 0.42, cy + r * 0.32, 1.45, color);
            canvas.draw_line(cx + r * 0.68, cy - r * 0.56, cx + r * 0.88, cy, 1.45, color);
            canvas.draw_line(cx + r * 0.88, cy, cx + r * 0.68, cy + r * 0.56, 1.45, color);
        }
        IconKind::VolumeLow | IconKind::VolumeMedium => {
            canvas.fill_rounded_rect(cx - r * 0.75, cy - r * 0.28, r * 0.42, r * 0.56, 1.2, color);
            canvas.fill_triangle(
                (cx - r * 0.45, cy),
                (cx + r * 0.15, cy - r * 0.65),
                (cx + r * 0.15, cy + r * 0.65),
                color,
            );
            canvas.draw_line(cx + r * 0.42, cy - r * 0.30, cx + r * 0.56, cy, 1.45, color);
            canvas.draw_line(cx + r * 0.56, cy, cx + r * 0.42, cy + r * 0.30, 1.45, color);
            if matches!(kind, IconKind::VolumeMedium) {
                canvas.draw_line(cx + r * 0.64, cy - r * 0.44, cx + r * 0.80, cy, 1.4, color);
                canvas.draw_line(cx + r * 0.80, cy, cx + r * 0.64, cy + r * 0.44, 1.4, color);
            }
        }
        IconKind::VolumeMuted => {
            canvas.fill_rounded_rect(cx - r * 0.78, cy - r * 0.28, r * 0.40, r * 0.56, 1.2, color);
            canvas.fill_triangle(
                (cx - r * 0.48, cy),
                (cx + r * 0.10, cy - r * 0.62),
                (cx + r * 0.10, cy + r * 0.62),
                color,
            );
            canvas.draw_line(cx + r * 0.36, cy - r * 0.30, cx + r * 0.84, cy + r * 0.30, 1.5, color);
            canvas.draw_line(cx + r * 0.84, cy - r * 0.30, cx + r * 0.36, cy + r * 0.30, 1.5, color);
        }
        IconKind::Input => {
            canvas.stroke_rounded_rect(cx - r * 0.86, cy - r * 0.54, r * 1.72, r * 1.08, 2.2, 1.35, color);
            let dot_r = (r * 0.085).clamp(0.75, 1.2);
            for gx in [-0.52_f32, -0.17, 0.17, 0.52] {
                canvas.fill_circle(cx + gx * r, cy - r * 0.20, dot_r, color);
            }
            for gx in [-0.42_f32, 0.0, 0.42] {
                canvas.fill_circle(cx + gx * r, cy + r * 0.04, dot_r, color);
            }
            canvas.draw_line(cx - r * 0.44, cy + r * 0.30, cx + r * 0.44, cy + r * 0.30, 1.35, color);
        }
        IconKind::Info => {
            canvas.stroke_circle(cx, cy, r * 0.76, 1.4, color);
            canvas.fill_circle(cx, cy - r * 0.34, (r * 0.10).clamp(0.9, 1.4), color);
            canvas.draw_line(cx, cy - r * 0.06, cx, cy + r * 0.40, 1.5, color);
        }
        IconKind::Brightness => {
            canvas.fill_circle(cx, cy, r * 0.42, color);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                canvas.draw_line(
                    cx + a.cos() * r * 0.64,
                    cy + a.sin() * r * 0.64,
                    cx + a.cos() * r * 0.9,
                    cy + a.sin() * r * 0.9,
                    1.4,
                    color,
                );
            }
        }
        IconKind::Battery | IconKind::BatteryCharging => {
            let bw = r * 1.88;
            let bh = r * 0.98;
            canvas.draw_battery_glyph(
                cx - bw * 0.54,
                cy - bh * 0.5,
                bw,
                bh,
                1.0,
                matches!(kind, IconKind::BatteryCharging),
                color.with_alpha(color.a * 0.52),
                color.with_alpha(color.a * 0.36),
                color,
            );
        }
        IconKind::DarkMode => {
            canvas.fill_circle(cx, cy, r * 0.68, color);
            canvas.stroke_circle(cx + r * 0.35, cy - r * 0.25, r * 0.45, 2.5, Color::from_rgba8(255, 255, 255, 40));
        }
        IconKind::DoNotDisturb => {
            canvas.fill_circle(cx, cy, r * 0.65, color);
            let lum = color.r * 0.299 + color.g * 0.587 + color.b * 0.114;
            let bar_col = if lum > 0.6 {
                Color::from_rgb_hex(0x1C1C1E)
            } else {
                Color::from_rgb_hex(0xFFFFFF)
            };
            canvas.draw_line(cx - r * 0.35, cy, cx + r * 0.35, cy, 1.8, bar_col);
        }
        IconKind::Lock => {
            canvas.stroke_rounded_rect(cx - r * 0.42, cy - r * 0.72, r * 0.84, r * 0.7, 3.0, 1.5, color);
            canvas.fill_rounded_rect(cx - r * 0.58, cy - r * 0.15, r * 1.16, r * 0.82, 2.5, color);
        }
        IconKind::Search => {
            canvas.stroke_circle(cx - r * 0.18, cy - r * 0.15, r * 0.46, 1.35, color);
            canvas.draw_line(
                cx + r * 0.17,
                cy + r * 0.20,
                cx + r * 0.58,
                cy + r * 0.61,
                1.4,
                color,
            );
        }
        IconKind::Power => {
            canvas.stroke_circle(cx, cy + r * 0.08, r * 0.62, 1.6, color);
            canvas.draw_line(cx, cy - r * 0.72, cx, cy, 1.8, color);
        }
        IconKind::Close => {
            let s = r * 0.45;
            canvas.draw_line(cx - s, cy - s, cx + s, cy + s, 1.3, color);
            canvas.draw_line(cx + s, cy - s, cx - s, cy + s, 1.3, color);
        }
        IconKind::Minimize => {
            let s = r * 0.5;
            canvas.draw_line(cx - s, cy, cx + s, cy, 1.35, color);
        }
        IconKind::Maximize => {
            let s = r * 0.48;
            canvas.stroke_rounded_rect(cx - s, cy - s, s * 2.0, s * 2.0, 1.5, 1.3, color);
        }
        IconKind::Restore => {
            let s = r * 0.44;
            canvas.stroke_rounded_rect(cx - s * 0.85, cy - s * 0.35, s * 1.4, s * 1.4, 1.2, 1.25, color);
        }
        IconKind::ArrowLeft => {
            canvas.draw_line(cx + r * 0.25, cy - r * 0.48, cx - r * 0.3, cy, 1.5, color);
            canvas.draw_line(cx - r * 0.3, cy, cx + r * 0.25, cy + r * 0.48, 1.5, color);
        }
        IconKind::ArrowRight | IconKind::ChevronRight => {
            canvas.draw_line(cx - r * 0.25, cy - r * 0.48, cx + r * 0.3, cy, 1.5, color);
            canvas.draw_line(cx + r * 0.3, cy, cx - r * 0.25, cy + r * 0.48, 1.5, color);
        }
        IconKind::ChevronDown => {
            canvas.draw_line(cx - r * 0.45, cy - r * 0.2, cx, cy + r * 0.3, 1.5, color);
            canvas.draw_line(cx, cy + r * 0.3, cx + r * 0.45, cy - r * 0.2, 1.5, color);
        }
        IconKind::Check => {
            canvas.draw_line(cx - r * 0.48, cy + r * 0.05, cx - r * 0.1, cy + r * 0.42, 1.8, color);
            canvas.draw_line(cx - r * 0.1, cy + r * 0.42, cx + r * 0.52, cy - r * 0.38, 1.8, color);
        }
        IconKind::Clear => {
            let badge_r = (r * 0.94).max(5.5);
            canvas.fill_circle(cx, cy, badge_r, color);
            let luma = color.r * 0.299 + color.g * 0.587 + color.b * 0.114;
            let cut = if luma > 0.52 {
                Color::from_rgba8(24, 24, 28, 235)
            } else {
                Color::from_rgba8(255, 255, 255, 242)
            };
            let s = badge_r * 0.40;
            canvas.draw_line(cx - s, cy - s, cx + s, cy + s, 1.35, cut);
            canvas.draw_line(cx + s, cy - s, cx - s, cy + s, 1.35, cut);
        }
        IconKind::Camera => {
            canvas.stroke_rounded_rect(cx - r * 0.72, cy - r * 0.45, r * 1.44, r * 0.96, 2.5, 1.4, color);
            canvas.fill_circle(cx, cy + r * 0.05, r * 0.26, color);
        }
        IconKind::Mic => {
            canvas.fill_rounded_rect(cx - r * 0.26, cy - r * 0.72, r * 0.52, r * 0.88, r * 0.26, color);
            canvas.draw_line(cx, cy + r * 0.3, cx, cy + r * 0.72, 1.5, color);
            canvas.draw_line(cx - r * 0.32, cy + r * 0.72, cx + r * 0.32, cy + r * 0.72, 1.5, color);
        }
        _ => {
            canvas.fill_circle(cx, cy, r * 0.45, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_icons_never_tint_filled_squircles() {
        let kinds = [
            IconKind::Home,
            IconKind::Desktop,
            IconKind::FileDoc,
            IconKind::Download,
            IconKind::Preview,
            IconKind::Trash,
            IconKind::Folder,
            IconKind::Files,
            IconKind::Disks,
            IconKind::DriveRemovable,
            IconKind::Monitor,
            IconKind::Launcher,
        ];
        for kind in kinds {
            for name in kind.symbolic_xdg_names() {
                assert!(
                    name.ends_with("-symbolic"),
                    "{kind:?} returned non-symbolic icon name {name}"
                );
            }
            let mut pixels = vec![0u8; 24 * 24 * 4];
            let mut canvas = Canvas::new(24, 24, &mut pixels);
            draw_glyph_icon(&mut canvas, 12.0, 12.0, 14.0, kind, Color::from_rgb_hex(0xFFFFFF));
            let opaque = pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 20).count();
            assert!(opaque >= 12, "{kind:?} glyph painted too few pixels ({opaque})");
            assert!(
                opaque < 24 * 24 / 2,
                "{kind:?} glyph painted solid block ({opaque} pixels)"
            );
        }
    }

    #[test]
    fn sidebar_symbolic_svgs_load_and_rasterize() {
        let kinds = [
            IconKind::Home,
            IconKind::Desktop,
            IconKind::FileDoc,
            IconKind::Download,
            IconKind::Preview,
            IconKind::Folder,
            IconKind::Files,
            IconKind::Trash,
            IconKind::Disks,
            IconKind::DriveRemovable,
            IconKind::Monitor,
        ];
        let tint = Color::from_rgb_hex(0x007AFF);
        for kind in kinds {
            let names = kind.symbolic_xdg_names();
            assert!(!names.is_empty(), "{kind:?} should map to symbolic SVG");
            let img = load_cached_icon_arc(names, 16, Some(tint))
                .unwrap_or_else(|| panic!("{kind:?} failed to load symbolic SVG {names:?}"));
            let active_px = img.data.as_chunks::<4>().0.iter().filter(|p| p[3] > 16).count();
            assert!(
                (24..16 * 16).contains(&active_px),
                "{kind:?} SVG rasterized unexpected pixel count {active_px}"
            );
        }
    }
}
