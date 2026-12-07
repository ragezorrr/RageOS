//! Native Wayland UI toolkit for RageOS with continuous superellipse geometry,
//! pure-Rust SVG/image rendering, animation curves, and 1:1 visual parity with `rage-theme`.

pub mod animation;
pub mod app;
pub mod auth_ui;
pub mod canvas;
pub mod icons;
pub mod media;
pub mod widgets;

pub use animation::{AnimatedValue, AnimationState, Easing};
pub use app::{
    apply_theme_snapshot, clipboard_get, clipboard_get_file_uris, clipboard_set,
    clipboard_set_file_uris, clipboard_set_png_bytes, clipboard_set_png_file, decode_file_uri_list,
    encode_file_uri_list, run_app, set_desktop_wallpaper, spawn_open_file_picker,
    spawn_save_file_picker, KeyInput, OutgoingDnd, RageApp, UiContext,
};
pub use auth_ui::{render_auth_screen, AuthClickAction, AuthHitRegions, AuthModel};
pub use canvas::{Canvas, FontCache};
pub use icons::{
    draw_desktop_app_icon, draw_desktop_app_icon_cached, draw_glyph_icon, draw_squircle_icon,
    draw_squircle_icon_cached, IconKind,
};
pub use media::{
    encode_rgba_png, encode_rgba_png_with_text, image_dimensions, invalidate_missing_icons,
    load_cached_icon, load_cached_icon_arc, load_image_file, load_wallpaper_file,
    read_png_text_chunk, render_font_specimen, render_svg_bytes, resolve_asset_path, save_rgba_png,
    save_rgba_png_cropped, PremulImage,
};
pub use rage_proto::ThemeSnapshot;
pub use smithay_client_toolkit::seat::keyboard::Keysym;
pub use widgets::{
    caret_blink_visible, ctx_menu_disabled, draw_animated_switch, draw_glass_pill_lens,
    draw_radial_spinner, draw_text_field, handle_pointer_release, is_search_field,
    millis_until_caret_toggle_at, split_sidebar_hit_index, switch_thumb_w, ActionValue, Rect,
    SwitchDragState, UiInteraction, Widget, WidgetAction, WindowOp,
};
