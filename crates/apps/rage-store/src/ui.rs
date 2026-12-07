//! Liquid Glass App Store UI renderer and hit-testing for `rage-store`.

use std::{collections::HashSet, time::Instant};

use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{draw_glyph_icon, draw_radial_spinner, Canvas, FontCache, IconKind, Rect, UiInteraction};

use crate::{
    backend::{InstalledSnapshot, PackageDetails, PackageSource, PackageSummary, StoreUpdate},
    catalog::{find_curated, Category, CURATED_APPS},
    i18n::{tr, Lang},
};

pub const SIDEBAR_WIDTH: f32 = 220.0;
const WHITE: Color = Color::from_rgba8(255, 255, 255, 255);

#[inline]
fn center_baseline(rect: Rect, px: f32) -> f32 {
    rect.y + rect.h * 0.5 + px * 0.34
}

#[inline]
fn line_baseline(top_y: f32, px: f32) -> f32 {
    top_y + px * 0.85
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSection {
    Discover,
    Category(Category),
    Search,
    Installed,
    Updates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFilter {
    All,
    Arch,
    Aur,
    RageOs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledFilter {
    Apps,
    Aur,
    RageOs,
    All,
}

#[derive(Debug, Clone)]
pub enum HitAction {
    SelectNav(NavSection),
    SetSourceFilter(SourceFilter),
    SetInstalledFilter(InstalledFilter),
    OpenDetail { name: String, source: PackageSource },
    CloseDetail,
    InstallPkg { name: String, source: PackageSource },
    RemovePkg { name: String },
    UpdatePkg { name: String, source: PackageSource },
    LaunchApp { exec: String },
    RefreshUpdates,
    UpdateAll,
    InstallYay,
    ToggleLog,
    DismissTask,
    QuickSearch(String),
    ConfirmPendingTask,
    CancelPendingTask,
}

#[derive(Debug, Clone)]
pub struct PendingConfirmView<'a> {
    pub title: &'a str,
    pub message: &'a str,
    pub confirm_label: &'a str,
    pub destructive: bool,
    pub preview_lines: &'a [String],
    pub loading_preview: bool,
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub rect: Rect,
    pub action: HitAction,
}

#[derive(Debug, Clone)]
pub struct ActiveTaskUi {
    pub title: String,
    pub running: bool,
    pub ok: Option<bool>,
    pub summary: String,
    pub logs: Vec<String>,
    pub show_log: bool,
}

pub struct StoreViewModel<'a> {
    pub lang: Lang,
    pub nav: NavSection,
    pub search_query: &'a str,
    pub searching: bool,
    pub search_results: &'a [PackageSummary],
    pub source_filter: SourceFilter,
    pub installed_filter: InstalledFilter,
    pub installed_snap: &'a InstalledSnapshot,
    pub installed_list: &'a [PackageSummary],
    pub updates: &'a [StoreUpdate],
    pub checking_updates: bool,
    pub detail_target: Option<(&'a str, PackageSource)>,
    pub detail_data: Option<&'a PackageDetails>,
    pub detail_loading: bool,
    pub active_task: Option<&'a ActiveTaskUi>,
    pub confirm_modal: Option<PendingConfirmView<'a>>,
    pub scroll_y: f32,
    pub anim_phase: f32,
}

pub struct RenderOutput {
    pub hits: Vec<HitRegion>,
    pub max_scroll: f32,
}

struct StorePalette {
    dark: bool,
    card_bg: Color,
    card_hover: Color,
    card_border: Color,
    pill_bg: Color,
    text: Color,
    text_sec: Color,
    text_muted: Color,
    accent: Color,
    accent_soft: Color,
    nav_selected: Color,
    danger: Color,
    danger_bg: Color,
    success: Color,
    warning_bg: Color,
    warning_text: Color,
    log_bg: Color,
}

impl StorePalette {
    fn from_theme(theme: &RageTheme) -> Self {
        let dark = matches!(theme.mode, ThemeMode::Dark);
        let palette = theme.palette();
        let accent = palette.accent;
        Self {
            dark,
            card_bg: palette.surface_bg.with_alpha(if dark { 0.55 } else { 0.92 }),
            card_hover: if dark {
                palette.alt_surface_bg
            } else {
                palette.surface_bg
            },
            card_border: palette.shell_border,
            pill_bg: palette.control_bg,
            text: palette.text_primary,
            text_sec: palette.text_secondary,
            text_muted: palette.text_muted,
            accent,
            accent_soft: accent.with_alpha(if dark { 0.19 } else { 0.12 }),
            nav_selected: accent.with_alpha(if dark { 0.25 } else { 0.15 }),
            danger: palette.destructive,
            danger_bg: palette.destructive.with_alpha(if dark { 0.16 } else { 0.10 }),
            success: palette.success,
            warning_bg: palette.warning.with_alpha(0.16),
            warning_text: palette.warning,
            log_bg: Color::from_rgb_hex(0x16181F),
        }
    }
}

pub fn render_store(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    theme: &RageTheme,
    ui: &UiInteraction,
    width: f32,
    height: f32,
    vm: &StoreViewModel<'_>,
) -> RenderOutput {
    let pal = StorePalette::from_theme(theme);
    let mut hits = Vec::new();
    let ptr = (ui.pointer_x, ui.pointer_y);

    render_sidebar(canvas, fonts, &pal, ptr, height, vm, &mut hits);

    let content_x = SIDEBAR_WIDTH + 1.0;
    let content_w = (width - content_x).max(320.0);
    let top_y = 44.0;
    let task_h = match vm.active_task {
        Some(t) if t.show_log => 210.0,
        Some(_) => 58.0,
        None => 0.0,
    };
    let viewport = Rect::new(
        content_x,
        top_y,
        content_w,
        (height - top_y - task_h).max(120.0),
    );

    let prev_clip = canvas.push_clip(viewport.x, viewport.y, viewport.w, viewport.h);
    let content_h = if vm.detail_target.is_some() {
        render_detail_view(canvas, fonts, &pal, ptr, viewport, vm, ui.now, &mut hits)
    } else {
        match vm.nav {
            NavSection::Discover => {
                render_discover_view(canvas, fonts, &pal, ptr, viewport, vm, &mut hits)
            }
            NavSection::Category(cat) => {
                render_category_view(canvas, fonts, &pal, ptr, viewport, cat, vm, &mut hits)
            }
            NavSection::Search => {
                render_search_view(canvas, fonts, &pal, ptr, viewport, vm, ui.now, &mut hits)
            }
            NavSection::Installed => {
                render_installed_view(canvas, fonts, &pal, ptr, viewport, vm, &mut hits)
            }
            NavSection::Updates => {
                render_updates_view(canvas, fonts, &pal, ptr, viewport, vm, ui.now, &mut hits)
            }
        }
    };
    canvas.restore_clip(prev_clip);

    let max_scroll = (content_h - viewport.h).max(0.0);
    if max_scroll > 1.0 {
        let track_h = viewport.h - 16.0;
        let thumb_h = ((viewport.h / content_h) * track_h).clamp(28.0, track_h);
        let ratio = (vm.scroll_y / max_scroll).clamp(0.0, 1.0);
        let thumb_y = viewport.y + 8.0 + ratio * (track_h - thumb_h);
        let bar_col = if pal.dark {
            Color::from_rgba8(255, 255, 255, 64)
        } else {
            Color::from_rgba8(15, 23, 42, 56)
        };
        canvas.fill_rounded_rect(
            viewport.x + viewport.w - 8.0,
            thumb_y,
            4.0,
            thumb_h,
            2.0,
            bar_col,
        );
    }

    if let Some(task) = vm.active_task {
        let drawer = Rect::new(content_x, height - task_h, content_w, task_h);
        render_task_drawer(
            canvas,
            fonts,
            &pal,
            ptr,
            drawer,
            task,
            vm.lang,
            vm.anim_phase,
            &mut hits,
        );
    }

    if let Some(ref modal) = vm.confirm_modal {
        hits.clear();
        canvas.fill_rounded_rect(0.0, 0.0, width, height, 0.0, Color::from_rgba8(0, 0, 0, 128));
        let has_preview = modal.loading_preview || !modal.preview_lines.is_empty();
        let mw = (if has_preview { 540.0_f32 } else { 420.0_f32 }).min((width - 40.0).max(260.0));
        let mh = (if has_preview { 340.0_f32 } else { 184.0_f32 }).min((height - 40.0).max(160.0));
        let mrect = Rect::new((width - mw) * 0.5, (height - mh) * 0.5, mw, mh);
        canvas.fill_continuous_rect(mrect.x, mrect.y, mrect.w, mrect.h, 16.0, pal.card_bg);
        canvas.stroke_continuous_rect(mrect.x, mrect.y, mrect.w, mrect.h, 16.0, 1.0, pal.card_border);

        canvas.draw_text_bold(
            fonts,
            modal.title,
            mrect.x + 22.0,
            line_baseline(mrect.y + 20.0, 16.0),
            16.0,
            pal.text,
        );
        let msg_elided = fonts.elide_text(modal.message, mrect.w - 44.0, 13.0, false);
        canvas.draw_text(
            fonts,
            &msg_elided,
            mrect.x + 22.0,
            line_baseline(mrect.y + 48.0, 13.0),
            13.0,
            pal.text_sec,
        );

        if has_preview {
            let box_r = Rect::new(mrect.x + 20.0, mrect.y + 78.0, mrect.w - 40.0, (mh - 144.0).max(60.0));
            canvas.fill_continuous_rect(box_r.x, box_r.y, box_r.w, box_r.h, 10.0, pal.log_bg);
            if modal.loading_preview {
                canvas.draw_text(
                    fonts,
                    "Loading PKGBUILD...",
                    box_r.x + 12.0,
                    line_baseline(box_r.y + 12.0, 12.0),
                    12.0,
                    Color::from_rgb_hex(0x9BA4B5),
                );
            } else {
                let prev = canvas.push_clip(box_r.x + 8.0, box_r.y + 6.0, box_r.w - 16.0, box_r.h - 12.0);
                let mut ly = box_r.y + 10.0;
                for line in modal.preview_lines.iter().take(12) {
                    let s = fonts.elide_text(line, box_r.w - 22.0, 11.5, false);
                    canvas.draw_text_mono(
                        fonts,
                        &s,
                        box_r.x + 10.0,
                        line_baseline(ly, 11.5),
                        11.5,
                        Color::from_rgb_hex(0xD4DAE6),
                    );
                    ly += 16.0;
                }
                canvas.restore_clip(prev);
            }
        }

        let by = mrect.y + mrect.h - 52.0;
        let cancel_r = Rect::new(mrect.x + mrect.w - 224.0, by, 96.0, 32.0);
        let ok_r = Rect::new(mrect.x + mrect.w - 118.0, by, 98.0, 32.0);
        draw_pill_button(
            canvas,
            fonts,
            cancel_r,
            "Cancel",
            false,
            false,
            &pal,
            cancel_r.contains(ptr.0, ptr.1),
        );
        draw_pill_button(
            canvas,
            fonts,
            ok_r,
            modal.confirm_label,
            !modal.destructive,
            modal.destructive,
            &pal,
            ok_r.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: cancel_r,
            action: HitAction::CancelPendingTask,
        });
        hits.push(HitRegion {
            rect: ok_r,
            action: HitAction::ConfirmPendingTask,
        });
    }

    RenderOutput { hits, max_scroll }
}

fn render_sidebar(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    height: f32,
    vm: &StoreViewModel<'_>,
    hits: &mut Vec<HitRegion>,
) {
    let x = 12.0;
    let w = SIDEBAR_WIDTH - 24.0;
    let mut y = 90.0;

    let top_items: [(NavSection, &str, u32, IconKind, Option<usize>); 3] = [
        (
            NavSection::Discover,
            tr(vm.lang, "nav_discover"),
            0x0A84FF,
            IconKind::Launcher,
            None,
        ),
        (
            NavSection::Installed,
            tr(vm.lang, "nav_installed"),
            0x30D158,
            IconKind::Check,
            Some(vm.installed_snap.versions.len()),
        ),
        (
            NavSection::Updates,
            tr(vm.lang, "nav_updates"),
            0xFF9F0A,
            IconKind::Update,
            if vm.updates.is_empty() {
                None
            } else {
                Some(vm.updates.len())
            },
        ),
    ];

    for (sec, label, badge_hex, icon, badge_num) in top_items {
        let rect = Rect::new(x, y, w, 34.0);
        let active = vm.detail_target.is_none() && vm.nav == sec;
        let hovered = rect.contains(ptr.0, ptr.1);
        if active {
            canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h, 9.0, pal.nav_selected);
        } else if hovered {
            canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h, 9.0, pal.pill_bg);
        }

        let icon_bg = Color::from_rgb_hex(badge_hex);
        canvas.fill_continuous_rect(rect.x + 8.0, rect.y + 6.0, 22.0, 22.0, 6.0, icon_bg);
        draw_glyph_icon(canvas, rect.x + 19.0, rect.y + 17.0, 13.0, icon, WHITE);

        let text_col = if active { pal.accent } else { pal.text };
        let ty = center_baseline(rect, 13.5);
        if active {
            canvas.draw_text_bold(fonts, label, rect.x + 38.0, ty, 13.5, text_col);
        } else {
            canvas.draw_text(fonts, label, rect.x + 38.0, ty, 13.5, text_col);
        }

        if let Some(count) = badge_num {
            let txt = count.to_string();
            let tw = fonts.measure_width_bold(&txt, 11.0);
            let pw = (tw + 12.0).max(22.0);
            let pill = Rect::new(rect.x + rect.w - pw - 8.0, rect.y + 8.0, pw, 18.0);
            let is_upd = sec == NavSection::Updates;
            let bg = if is_upd {
                Color::from_rgb_hex(0xFF3B30)
            } else {
                pal.pill_bg
            };
            let fg = if is_upd { WHITE } else { pal.text_sec };
            canvas.fill_rounded_rect(pill.x, pill.y, pill.w, pill.h, 9.0, bg);
            canvas.draw_text_bold(
                fonts,
                &txt,
                pill.x + (pill.w - tw) * 0.5,
                center_baseline(pill, 11.0),
                11.0,
                fg,
            );
        }

        hits.push(HitRegion {
            rect,
            action: HitAction::SelectNav(sec),
        });
        y += 38.0;
    }

    y += 12.0;
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "nav_categories"),
        x + 10.0,
        line_baseline(y, 10.5),
        10.5,
        pal.text_muted,
    );
    y += 18.0;

    for cat in Category::ALL {
        let rect = Rect::new(x, y, w, 30.0);
        let active = vm.detail_target.is_none() && vm.nav == NavSection::Category(cat);
        let hovered = rect.contains(ptr.0, ptr.1);
        if active {
            canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h, 8.0, pal.nav_selected);
        } else if hovered {
            canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h, 8.0, pal.pill_bg);
        }

        canvas.fill_circle(
            rect.x + 16.0,
            rect.y + 15.0,
            4.5,
            Color::from_rgb_hex(cat.badge_hex()),
        );
        let label = tr(vm.lang, cat.i18n_key());
        let col = if active { pal.accent } else { pal.text };
        let ty = center_baseline(rect, 13.0);
        if active {
            canvas.draw_text_bold(fonts, label, rect.x + 30.0, ty, 13.0, col);
        } else {
            canvas.draw_text(fonts, label, rect.x + 30.0, ty, 13.0, col);
        }

        hits.push(HitRegion {
            rect,
            action: HitAction::SelectNav(NavSection::Category(cat)),
        });
        y += 33.0;
    }

    // Bottom engine status pill (`pacman + yay ready` or quick `Install yay`)
    let footer_h = if vm.installed_snap.yay_available {
        38.0
    } else {
        68.0
    };
    let footer = Rect::new(x, height - footer_h - 12.0, w, footer_h);
    canvas.fill_continuous_rect(footer.x, footer.y, footer.w, footer.h, 11.0, pal.card_bg);
    canvas.stroke_continuous_rect(
        footer.x,
        footer.y,
        footer.w,
        footer.h,
        11.0,
        1.0,
        pal.card_border,
    );

    let dot_col = if vm.installed_snap.yay_available {
        pal.success
    } else {
        Color::from_rgb_hex(0xF59E0B)
    };
    let status_row = Rect::new(footer.x, footer.y, footer.w, 38.0);
    canvas.fill_circle(status_row.x + 15.0, status_row.y + 19.0, 4.0, dot_col);
    let status_txt = if vm.installed_snap.yay_available {
        tr(vm.lang, "status_yay_ready")
    } else {
        tr(vm.lang, "status_pacman_only")
    };
    let elided = fonts.elide_text(status_txt, footer.w - 34.0, 11.5, false);
    canvas.draw_text(
        fonts,
        &elided,
        status_row.x + 25.0,
        center_baseline(status_row, 11.5),
        11.5,
        pal.text_sec,
    );

    if !vm.installed_snap.yay_available {
        let btn = Rect::new(footer.x + 10.0, footer.y + 36.0, footer.w - 20.0, 24.0);
        draw_pill_button(
            canvas,
            fonts,
            btn,
            tr(vm.lang, "btn_install_yay"),
            true,
            false,
            pal,
            btn.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: btn,
            action: HitAction::InstallYay,
        });
    }
}

fn render_discover_view(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    vm: &StoreViewModel<'_>,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let pad = 24.0;
    let inner_w = (vp.w - pad * 2.0).max(280.0);
    let x = vp.x + pad;
    let mut y = vp.y + 14.0 - vm.scroll_y;
    let start_y = y;

    // Hero Featured Card
    let hero = Rect::new(x, y, inner_w, 154.0);
    canvas.fill_continuous_gradient(
        hero.x,
        hero.y,
        hero.w,
        hero.h,
        18.0,
        Color::from_rgb_hex(0x0A7CFF),
        Color::from_rgb_hex(0x5B4BFF),
    );
    let prev = canvas.push_clip(hero.x, hero.y, hero.w, hero.h);
    canvas.fill_circle(
        hero.x + hero.w - 72.0,
        hero.y + 36.0,
        92.0,
        Color::from_rgba8(255, 255, 255, 28),
    );
    canvas.fill_circle(
        hero.x + hero.w - 156.0,
        hero.y + 134.0,
        64.0,
        Color::from_rgba8(0, 224, 255, 36),
    );
    canvas.restore_clip(prev);
    canvas.stroke_continuous_rect(
        hero.x,
        hero.y,
        hero.w,
        hero.h,
        18.0,
        1.0,
        Color::from_rgba8(255, 255, 255, 64),
    );

    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "hero_badge"),
        hero.x + 24.0,
        line_baseline(hero.y + 20.0, 11.0),
        11.0,
        Color::from_rgba8(255, 255, 255, 210),
    );
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "hero_title"),
        hero.x + 24.0,
        line_baseline(hero.y + 40.0, 26.0),
        26.0,
        WHITE,
    );
    let sub = fonts.elide_text(tr(vm.lang, "hero_sub"), hero.w - 140.0, 13.5, false);
    canvas.draw_text(
        fonts,
        &sub,
        hero.x + 24.0,
        line_baseline(hero.y + 76.0, 13.5),
        13.5,
        Color::from_rgba8(240, 246, 255, 225),
    );

    let mut chip_x = hero.x + 24.0;
    let chip_y = hero.y + 108.0;
    for tag in ["firefox", "code", "spotify", "steam", "obs-studio"] {
        let tw = fonts.measure_width_bold(tag, 11.5);
        let chip = Rect::new(chip_x, chip_y, tw + 22.0, 26.0);
        if chip.x + chip.w > hero.x + hero.w - 20.0 {
            break;
        }
        let hov = chip.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
        canvas.fill_rounded_rect(
            chip.x,
            chip.y,
            chip.w,
            chip.h,
            13.0,
            Color::from_rgba8(255, 255, 255, if hov { 66 } else { 42 }),
        );
        canvas.draw_text_bold(
            fonts,
            tag,
            chip.x + 11.0,
            center_baseline(chip, 11.5),
            11.5,
            WHITE,
        );
        hits.push(HitRegion {
            rect: chip,
            action: HitAction::QuickSearch(tag.to_string()),
        });
        chip_x += chip.w + 8.0;
    }

    y += hero.h + 24.0;

    // Section 1: Essential Official Arch Apps
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "section_featured"),
        x,
        line_baseline(y, 17.5),
        17.5,
        pal.text,
    );
    y += 28.0;
    let featured_official: Vec<_> = CURATED_APPS
        .iter()
        .filter(|a| a.featured && !a.source.is_aur() && a.source != PackageSource::RageOs)
        .collect();
    y = render_curated_grid(
        canvas,
        fonts,
        pal,
        ptr,
        vp,
        x,
        y,
        inner_w,
        &featured_official,
        vm,
        hits,
    );

    y += 22.0;

    // Section 2: Popular from AUR
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "section_aur_picks"),
        x,
        line_baseline(y, 17.5),
        17.5,
        pal.text,
    );
    y += 28.0;
    let aur_picks: Vec<_> = CURATED_APPS.iter().filter(|a| a.source.is_aur()).collect();
    y = render_curated_grid(
        canvas,
        fonts,
        pal,
        ptr,
        vp,
        x,
        y,
        inner_w,
        &aur_picks,
        vm,
        hits,
    );

    y += 22.0;

    // Section 3: RageOS Ecosystem
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "section_rageos"),
        x,
        line_baseline(y, 17.5),
        17.5,
        pal.text,
    );
    y += 28.0;
    let rageos_pkgs: Vec<_> = CURATED_APPS
        .iter()
        .filter(|a| a.source == PackageSource::RageOs)
        .collect();
    y = render_curated_grid(
        canvas,
        fonts,
        pal,
        ptr,
        vp,
        x,
        y,
        inner_w,
        &rageos_pkgs,
        vm,
        hits,
    );

    (y - start_y) + 28.0
}

#[allow(clippy::too_many_arguments)]
fn render_category_view(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    cat: Category,
    vm: &StoreViewModel<'_>,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let pad = 24.0;
    let inner_w = (vp.w - pad * 2.0).max(280.0);
    let x = vp.x + pad;
    let mut y = vp.y + 18.0 - vm.scroll_y;
    let start_y = y;

    let badge = Rect::new(x, y, 36.0, 36.0);
    canvas.fill_continuous_rect(
        badge.x,
        badge.y,
        badge.w,
        badge.h,
        10.0,
        Color::from_rgb_hex(cat.badge_hex()),
    );
    let title = tr(vm.lang, cat.i18n_key());
    let mono: String = title.chars().take(1).collect();
    let mw = fonts.measure_width_bold(&mono, 18.0);
    canvas.draw_text_bold(
        fonts,
        &mono,
        badge.x + (badge.w - mw) * 0.5,
        center_baseline(badge, 18.0),
        18.0,
        WHITE,
    );
    canvas.draw_text_bold(fonts, title, x + 48.0, center_baseline(badge, 22.0), 22.0, pal.text);
    y += 52.0;

    let apps: Vec<_> = CURATED_APPS.iter().filter(|a| a.category == cat).collect();
    y = render_curated_grid(canvas, fonts, pal, ptr, vp, x, y, inner_w, &apps, vm, hits);

    (y - start_y) + 32.0
}

#[allow(clippy::too_many_arguments)]
fn render_curated_grid(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    x: f32,
    mut y: f32,
    inner_w: f32,
    apps: &[&crate::catalog::CuratedApp],
    vm: &StoreViewModel<'_>,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let cols = if inner_w >= 640.0 { 2 } else { 1 };
    let gap = 14.0;
    let card_w = (inner_w - gap * (cols as f32 - 1.0)) / cols as f32;
    let card_h = 82.0;

    for (idx, app) in apps.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let cx = x + col as f32 * (card_w + gap);
        let cy = y + row as f32 * (card_h + gap);
        let card = Rect::new(cx, cy, card_w, card_h);

        if card.y + card.h >= vp.y - 10.0 && card.y <= vp.y + vp.h + 10.0 {
            let hovered = card.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
            canvas.fill_continuous_rect(
                card.x,
                card.y,
                card.w,
                card.h,
                14.0,
                if hovered { pal.card_hover } else { pal.card_bg },
            );
            canvas.stroke_continuous_rect(
                card.x,
                card.y,
                card.w,
                card.h,
                14.0,
                1.0,
                pal.card_border,
            );

            let icon_rect = Rect::new(card.x + 14.0, card.y + 17.0, 48.0, 48.0);
            draw_app_badge(canvas, fonts, icon_rect, app.badge_hex, app.monogram);

            let installed = vm.installed_snap.versions.contains_key(app.pkg_name);
            let has_update = vm.updates.iter().any(|u| u.name == app.pkg_name);
            let launch_exec = crate::backend::resolve_launch_exec(vm.installed_snap, app.pkg_name);

            let (btn_label, btn_primary, btn_action) = if has_update {
                (
                    tr(vm.lang, "btn_update"),
                    true,
                    Some(HitAction::UpdatePkg {
                        name: app.pkg_name.to_string(),
                        source: app.source,
                    }),
                )
            } else if installed {
                if let Some(exec) = launch_exec {
                    (
                        tr(vm.lang, "btn_open"),
                        false,
                        Some(HitAction::LaunchApp { exec }),
                    )
                } else {
                    (tr(vm.lang, "btn_installed"), false, None)
                }
            } else {
                (
                    tr(vm.lang, "btn_install"),
                    true,
                    Some(HitAction::InstallPkg {
                        name: app.pkg_name.to_string(),
                        source: app.source,
                    }),
                )
            };

            let btn_w = (fonts.measure_width_bold(btn_label, 12.0) + 28.0).clamp(74.0, 106.0);
            let btn = Rect::new(card.x + card.w - btn_w - 14.0, card.y + 26.0, btn_w, 30.0);
            let btn_hov = btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
            draw_pill_button(canvas, fonts, btn, btn_label, btn_primary, false, pal, btn_hov);

            if let Some(act) = btn_action {
                hits.push(HitRegion {
                    rect: btn,
                    action: act,
                });
            }

            let tx = icon_rect.x + icon_rect.w + 13.0;
            let max_tw = (btn.x - tx - 10.0).max(60.0);
            let title_str = fonts.elide_text(app.display_name, max_tw - 48.0, 14.5, true);
            canvas.draw_text_bold(
                fonts,
                &title_str,
                tx,
                line_baseline(card.y + 15.0, 14.5),
                14.5,
                pal.text,
            );

            let tw = fonts.measure_width_bold(&title_str, 14.5);
            draw_source_pill(canvas, fonts, tx + tw + 7.0, card.y + 14.0, app.source);

            let sub = fonts.elide_text(app.subtitle, max_tw, 12.0, false);
            canvas.draw_text(
                fonts,
                &sub,
                tx,
                line_baseline(card.y + 37.0, 12.0),
                12.0,
                pal.text_sec,
            );

            let pkg_hint = fonts.elide_text(app.pkg_name, max_tw, 10.5, false);
            canvas.draw_text_mono(
                fonts,
                &pkg_hint,
                tx,
                line_baseline(card.y + 56.0, 10.5),
                10.5,
                pal.text_muted,
            );

            hits.push(HitRegion {
                rect: card,
                action: HitAction::OpenDetail {
                    name: app.pkg_name.to_string(),
                    source: app.source,
                },
            });
        }
    }

    let rows = apps.len().div_ceil(cols);
    if rows > 0 {
        y += rows as f32 * (card_h + gap) - gap;
    }
    y
}

#[allow(clippy::too_many_arguments)]
fn render_search_view(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    vm: &StoreViewModel<'_>,
    now: Instant,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let pad = 24.0;
    let inner_w = (vp.w - pad * 2.0).max(280.0);
    let x = vp.x + pad;
    let mut y = vp.y + 16.0 - vm.scroll_y;
    let start_y = y;

    let heading = if vm.search_query.trim().is_empty() {
        tr(vm.lang, "search_placeholder").to_string()
    } else {
        format!("\"{}\"", vm.search_query.trim())
    };
    canvas.draw_text_bold(fonts, &heading, x, line_baseline(y, 21.0), 21.0, pal.text);
    y += 36.0;

    let filters = [
        (SourceFilter::All, tr(vm.lang, "filter_all")),
        (SourceFilter::Arch, tr(vm.lang, "filter_arch")),
        (SourceFilter::Aur, tr(vm.lang, "filter_aur")),
        (SourceFilter::RageOs, tr(vm.lang, "filter_rageos")),
    ];
    let mut fx = x;
    for (f, label) in filters {
        let tw = fonts.measure_width_bold(label, 12.0);
        let pill = Rect::new(fx, y, tw + 24.0, 28.0);
        let active = vm.source_filter == f;
        let hov = pill.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
        canvas.fill_rounded_rect(
            pill.x,
            pill.y,
            pill.w,
            pill.h,
            14.0,
            if active {
                pal.accent
            } else if hov {
                pal.card_hover
            } else {
                pal.pill_bg
            },
        );
        canvas.draw_text_bold(
            fonts,
            label,
            pill.x + 12.0,
            center_baseline(pill, 12.0),
            12.0,
            if active { WHITE } else { pal.text_sec },
        );
        hits.push(HitRegion {
            rect: pill,
            action: HitAction::SetSourceFilter(f),
        });
        fx += pill.w + 8.0;
    }

    if vm.searching {
        let search_row = Rect::new(fx + 10.0, y, 160.0, 28.0);
        draw_radial_spinner(
            canvas,
            search_row.x + 9.0,
            search_row.y + search_row.h * 0.5,
            9.0,
            pal.text_sec,
            now,
        );
        canvas.draw_text(
            fonts,
            tr(vm.lang, "searching"),
            search_row.x + 24.0,
            center_baseline(search_row, 12.5),
            12.5,
            pal.text_sec,
        );
    }
    y += 42.0;

    let filtered: Vec<&PackageSummary> = vm
        .search_results
        .iter()
        .filter(|p| match vm.source_filter {
            SourceFilter::All => true,
            SourceFilter::Arch => matches!(
                p.source,
                PackageSource::Core | PackageSource::Extra | PackageSource::Multilib
            ),
            SourceFilter::Aur => p.source == PackageSource::Aur,
            SourceFilter::RageOs => p.source == PackageSource::RageOs,
        })
        .collect();

    if filtered.is_empty() && !vm.searching {
        let msg = if vm.search_query.trim().is_empty() {
            tr(vm.lang, "try_search")
        } else {
            tr(vm.lang, "no_results")
        };
        canvas.draw_text(fonts, msg, x, line_baseline(y + 10.0, 14.0), 14.0, pal.text_sec);
        return (y - start_y) + 80.0;
    }

    for pkg in filtered {
        y = render_package_row(canvas, fonts, pal, ptr, vp, x, y, inner_w, pkg, vm, hits);
    }

    (y - start_y) + 28.0
}

fn render_installed_view(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    vm: &StoreViewModel<'_>,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let pad = 24.0;
    let inner_w = (vp.w - pad * 2.0).max(280.0);
    let x = vp.x + pad;
    let mut y = vp.y + 16.0 - vm.scroll_y;
    let start_y = y;

    let title = format!(
        "{} ({})",
        tr(vm.lang, "nav_installed"),
        vm.installed_snap.versions.len()
    );
    canvas.draw_text_bold(fonts, &title, x, line_baseline(y, 21.0), 21.0, pal.text);
    y += 36.0;

    let filters = [
        (InstalledFilter::Apps, tr(vm.lang, "filter_apps")),
        (InstalledFilter::Aur, tr(vm.lang, "filter_aur")),
        (InstalledFilter::RageOs, tr(vm.lang, "filter_rageos")),
        (InstalledFilter::All, tr(vm.lang, "filter_all")),
    ];
    let mut fx = x;
    for (f, label) in filters {
        let tw = fonts.measure_width_bold(label, 12.0);
        let pill = Rect::new(fx, y, tw + 24.0, 28.0);
        let active = vm.installed_filter == f;
        let hov = pill.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
        canvas.fill_rounded_rect(
            pill.x,
            pill.y,
            pill.w,
            pill.h,
            14.0,
            if active {
                pal.accent
            } else if hov {
                pal.card_hover
            } else {
                pal.pill_bg
            },
        );
        canvas.draw_text_bold(
            fonts,
            label,
            pill.x + 12.0,
            center_baseline(pill, 12.0),
            12.0,
            if active { WHITE } else { pal.text_sec },
        );
        hits.push(HitRegion {
            rect: pill,
            action: HitAction::SetInstalledFilter(f),
        });
        fx += pill.w + 8.0;
    }
    y += 42.0;

    let curated_set: HashSet<&str> = CURATED_APPS.iter().map(|a| a.pkg_name).collect();
    let filtered: Vec<&PackageSummary> = vm
        .installed_list
        .iter()
        .filter(|p| match vm.installed_filter {
            InstalledFilter::Apps => {
                curated_set.contains(p.name.as_str())
                    || crate::backend::resolve_launch_exec(vm.installed_snap, &p.name).is_some()
            }
            InstalledFilter::Aur => p.source == PackageSource::Aur,
            InstalledFilter::RageOs => p.source == PackageSource::RageOs,
            InstalledFilter::All => true,
        })
        .take(150)
        .collect();

    if filtered.is_empty() {
        canvas.draw_text(
            fonts,
            tr(vm.lang, "installed_empty"),
            x,
            line_baseline(y + 10.0, 14.0),
            14.0,
            pal.text_sec,
        );
        return (y - start_y) + 80.0;
    }

    for pkg in filtered {
        y = render_package_row(canvas, fonts, pal, ptr, vp, x, y, inner_w, pkg, vm, hits);
    }

    (y - start_y) + 28.0
}

#[allow(clippy::too_many_arguments)]
fn render_updates_view(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    vm: &StoreViewModel<'_>,
    now: Instant,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let pad = 24.0;
    let inner_w = (vp.w - pad * 2.0).max(280.0);
    let x = vp.x + pad;
    let mut y = vp.y + 16.0 - vm.scroll_y;
    let start_y = y;

    let header_row = Rect::new(x, y, inner_w, 34.0);
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "nav_updates"),
        x,
        center_baseline(header_row, 22.0),
        22.0,
        pal.text,
    );

    let mut rx = x + inner_w;
    if !vm.updates.is_empty() {
        let lbl = tr(vm.lang, "btn_update_all");
        let bw = (fonts.measure_width_bold(lbl, 12.5) + 28.0).max(112.0);
        rx -= bw;
        let btn = Rect::new(rx, y + 1.0, bw, 32.0);
        draw_pill_button(
            canvas,
            fonts,
            btn,
            lbl,
            true,
            false,
            pal,
            btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: btn,
            action: HitAction::UpdateAll,
        });
        rx -= 10.0;
    }

    let ref_lbl = tr(vm.lang, "btn_refresh");
    let rw = (fonts.measure_width_bold(ref_lbl, 12.5) + 26.0).max(98.0);
    rx -= rw;
    let ref_btn = Rect::new(rx, y + 1.0, rw, 32.0);
    if vm.checking_updates {
        canvas.fill_rounded_rect(
            ref_btn.x,
            ref_btn.y,
            ref_btn.w,
            ref_btn.h,
            ref_btn.h * 0.5,
            pal.pill_bg,
        );
        draw_radial_spinner(
            canvas,
            ref_btn.x + ref_btn.w * 0.5,
            ref_btn.y + ref_btn.h * 0.5,
            8.0,
            pal.text_sec,
            now,
        );
    } else {
        draw_pill_button(
            canvas,
            fonts,
            ref_btn,
            ref_lbl,
            false,
            false,
            pal,
            ref_btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: ref_btn,
            action: HitAction::RefreshUpdates,
        });
    }

    y += 48.0;

    if vm.checking_updates {
        let box_rect = Rect::new(x, y + 14.0, inner_w, 176.0);
        canvas.fill_continuous_rect(
            box_rect.x,
            box_rect.y,
            box_rect.w,
            box_rect.h,
            16.0,
            pal.card_bg,
        );
        canvas.stroke_continuous_rect(
            box_rect.x,
            box_rect.y,
            box_rect.w,
            box_rect.h,
            16.0,
            1.0,
            pal.card_border,
        );
        let cx = box_rect.x + box_rect.w * 0.5;
        draw_radial_spinner(canvas, cx, box_rect.y + 62.0, 16.0, pal.text_sec, now);
        let title = tr(vm.lang, "checking_updates");
        let tw = fonts.measure_width_bold(title, 15.0);
        canvas.draw_text_bold(
            fonts,
            title,
            cx - tw * 0.5,
            line_baseline(box_rect.y + 98.0, 15.0),
            15.0,
            pal.text,
        );
        let sub = "Arch • RageOS • AUR";
        let sw = fonts.measure_width(sub, 12.5);
        canvas.draw_text(
            fonts,
            sub,
            cx - sw * 0.5,
            line_baseline(box_rect.y + 126.0, 12.5),
            12.5,
            pal.text_sec,
        );
        return (box_rect.y + box_rect.h - start_y) + 28.0;
    }

    if vm.updates.is_empty() {
        let box_rect = Rect::new(x, y + 14.0, inner_w, 176.0);
        canvas.fill_continuous_rect(
            box_rect.x,
            box_rect.y,
            box_rect.w,
            box_rect.h,
            16.0,
            pal.card_bg,
        );
        canvas.stroke_continuous_rect(
            box_rect.x,
            box_rect.y,
            box_rect.w,
            box_rect.h,
            16.0,
            1.0,
            pal.card_border,
        );
        let cx = box_rect.x + box_rect.w * 0.5;
        canvas.fill_circle(cx, box_rect.y + 52.0, 24.0, Color::from_rgba8(50, 215, 75, 42));
        draw_glyph_icon(canvas, cx, box_rect.y + 52.0, 22.0, IconKind::Check, pal.success);
        let t = tr(vm.lang, "up_to_date");
        let tw = fonts.measure_width_bold(t, 17.0);
        canvas.draw_text_bold(
            fonts,
            t,
            cx - tw * 0.5,
            line_baseline(box_rect.y + 92.0, 17.0),
            17.0,
            pal.text,
        );
        let s = tr(vm.lang, "up_to_date_sub");
        let sw = fonts.measure_width(s, 13.0);
        canvas.draw_text(
            fonts,
            s,
            cx - sw * 0.5,
            line_baseline(box_rect.y + 122.0, 13.0),
            13.0,
            pal.text_sec,
        );
        return (y - start_y) + 210.0;
    }

    let pending_sys: Vec<rage_sys::updates::PendingPackageUpdate> = vm
        .updates
        .iter()
        .map(|u| rage_sys::updates::PendingPackageUpdate {
            name: u.name.clone(),
            old_version: u.old_version.clone(),
            new_version: u.new_version.clone(),
        })
        .collect();
    if rage_sys::updates::requires_reboot(&pending_sys) {
        let banner = Rect::new(x, y, inner_w, 40.0);
        canvas.fill_continuous_rect(banner.x, banner.y, banner.w, banner.h, 11.0, pal.warning_bg);
        let warn_txt = fonts.elide_text(tr(vm.lang, "reboot_recommended"), banner.w - 28.0, 12.5, false);
        canvas.draw_text_bold(
            fonts,
            &warn_txt,
            banner.x + 14.0,
            center_baseline(banner, 12.5),
            12.5,
            pal.warning_text,
        );
        y += 52.0;
    }

    let sub_hdr = format!("{} ({})", tr(vm.lang, "updates_available"), vm.updates.len());
    canvas.draw_text_bold(
        fonts,
        &sub_hdr,
        x,
        line_baseline(y, 14.0),
        14.0,
        pal.text_sec,
    );
    y += 26.0;

    for u in vm.updates {
        let row = Rect::new(x, y, inner_w, 64.0);
        if row.y + row.h >= vp.y - 10.0 && row.y <= vp.y + vp.h + 10.0 {
            let hov = row.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
            canvas.fill_continuous_rect(
                row.x,
                row.y,
                row.w,
                row.h,
                13.0,
                if hov { pal.card_hover } else { pal.card_bg },
            );
            canvas.stroke_continuous_rect(row.x, row.y, row.w, row.h, 13.0, 1.0, pal.card_border);

            let (badge_hex, mono) = badge_for_pkg(&u.name, u.source);
            draw_app_badge(
                canvas,
                fonts,
                Rect::new(row.x + 12.0, row.y + 12.0, 40.0, 40.0),
                badge_hex,
                &mono,
            );

            let upd_lbl = tr(vm.lang, "btn_update");
            let bw = (fonts.measure_width_bold(upd_lbl, 12.0) + 28.0).max(84.0);
            let btn = Rect::new(row.x + row.w - bw - 14.0, row.y + 17.0, bw, 30.0);
            draw_pill_button(
                canvas,
                fonts,
                btn,
                upd_lbl,
                true,
                false,
                pal,
                btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
            );
            hits.push(HitRegion {
                rect: btn,
                action: HitAction::UpdatePkg {
                    name: u.name.clone(),
                    source: u.source,
                },
            });

            let tx = row.x + 64.0;
            canvas.draw_text_bold(
                fonts,
                &u.name,
                tx,
                line_baseline(row.y + 13.0, 14.0),
                14.0,
                pal.text,
            );
            let nw = fonts.measure_width_bold(&u.name, 14.0);
            draw_source_pill(canvas, fonts, tx + nw + 8.0, row.y + 12.0, u.source);

            let ver_line = format!("{}  ->  {}", u.old_version, u.new_version);
            let max_vw = (btn.x - tx - 12.0).max(80.0);
            let ver_elided = fonts.elide_text(&ver_line, max_vw, 12.0, false);
            canvas.draw_text_mono(
                fonts,
                &ver_elided,
                tx,
                line_baseline(row.y + 37.0, 12.0),
                12.0,
                pal.text_sec,
            );

            hits.push(HitRegion {
                rect: row,
                action: HitAction::OpenDetail {
                    name: u.name.clone(),
                    source: u.source,
                },
            });
        }
        y += 72.0;
    }

    (y - start_y) + 28.0
}

#[allow(clippy::too_many_arguments)]
fn render_package_row(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    x: f32,
    y: f32,
    w: f32,
    pkg: &PackageSummary,
    vm: &StoreViewModel<'_>,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let row = Rect::new(x, y, w, 68.0);
    if row.y + row.h >= vp.y - 10.0 && row.y <= vp.y + vp.h + 10.0 {
        let hov = row.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1);
        canvas.fill_continuous_rect(
            row.x,
            row.y,
            row.w,
            row.h,
            13.0,
            if hov { pal.card_hover } else { pal.card_bg },
        );
        canvas.stroke_continuous_rect(row.x, row.y, row.w, row.h, 13.0, 1.0, pal.card_border);

        let (badge_hex, mono) = badge_for_pkg(&pkg.name, pkg.source);
        draw_app_badge(
            canvas,
            fonts,
            Rect::new(row.x + 12.0, row.y + 13.0, 42.0, 42.0),
            badge_hex,
            &mono,
        );

        let installed = vm.installed_snap.versions.contains_key(&pkg.name);
        let launch_exec = crate::backend::resolve_launch_exec(vm.installed_snap, &pkg.name);
        let mut right_x = row.x + row.w - 14.0;

        if installed {
            let rem_lbl = tr(vm.lang, "btn_remove");
            let rem_w = (fonts.measure_width_bold(rem_lbl, 12.0) + 24.0).max(76.0);
            right_x -= rem_w;
            let rem_btn = Rect::new(right_x, row.y + 19.0, rem_w, 30.0);
            draw_pill_button(
                canvas,
                fonts,
                rem_btn,
                rem_lbl,
                false,
                true,
                pal,
                rem_btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
            );
            hits.push(HitRegion {
                rect: rem_btn,
                action: HitAction::RemovePkg {
                    name: pkg.name.clone(),
                },
            });
            right_x -= 8.0;

            if let Some(exec) = launch_exec {
                let open_lbl = tr(vm.lang, "btn_open");
                let open_w = (fonts.measure_width_bold(open_lbl, 12.0) + 24.0).max(70.0);
                right_x -= open_w;
                let open_btn = Rect::new(right_x, row.y + 19.0, open_w, 30.0);
                draw_pill_button(
                    canvas,
                    fonts,
                    open_btn,
                    open_lbl,
                    false,
                    false,
                    pal,
                    open_btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
                );
                hits.push(HitRegion {
                    rect: open_btn,
                    action: HitAction::LaunchApp { exec },
                });
                right_x -= 10.0;
            }
        } else {
            let inst_lbl = tr(vm.lang, "btn_install");
            let inst_w = (fonts.measure_width_bold(inst_lbl, 12.0) + 28.0).max(82.0);
            right_x -= inst_w;
            let inst_btn = Rect::new(right_x, row.y + 19.0, inst_w, 30.0);
            draw_pill_button(
                canvas,
                fonts,
                inst_btn,
                inst_lbl,
                true,
                false,
                pal,
                inst_btn.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
            );
            hits.push(HitRegion {
                rect: inst_btn,
                action: HitAction::InstallPkg {
                    name: pkg.name.clone(),
                    source: pkg.source,
                },
            });
            right_x -= 10.0;
        }

        let tx = row.x + 66.0;
        let max_tw = (right_x - tx - 8.0).max(80.0);
        let display_title = find_curated(&pkg.name)
            .map(|c| c.display_name)
            .unwrap_or(pkg.name.as_str());
        canvas.draw_text_bold(
            fonts,
            display_title,
            tx,
            line_baseline(row.y + 14.0, 14.5),
            14.5,
            pal.text,
        );
        let mut pill_x = tx + fonts.measure_width_bold(display_title, 14.5) + 8.0;
        pill_x += draw_source_pill(canvas, fonts, pill_x, row.y + 13.0, pkg.source) + 8.0;

        if !pkg.version.is_empty() && pill_x + 60.0 < right_x {
            let ver = fonts.elide_text(
                &pkg.version,
                (right_x - pill_x - 68.0).max(40.0),
                11.5,
                false,
            );
            canvas.draw_text_mono(
                fonts,
                &ver,
                pill_x,
                line_baseline(row.y + 16.0, 11.5),
                11.5,
                pal.text_muted,
            );
            pill_x += fonts.measure_width_mono(&ver, 11.5) + 10.0;
        }
        if let Some(votes) = pkg.votes {
            if pill_x + 56.0 < right_x {
                // Crisp vector gold upvote triangle + count (never relies on missing Unicode glyphs)
                let gold = Color::from_rgb_hex(0xF59E0B);
                let ty_mid = row.y + 21.5;
                canvas.fill_triangle(
                    (pill_x + 4.5, ty_mid - 4.0),
                    (pill_x + 9.0, ty_mid + 3.5),
                    (pill_x, ty_mid + 3.5),
                    gold,
                );
                let vstr = votes.to_string();
                canvas.draw_text_bold(
                    fonts,
                    &vstr,
                    pill_x + 12.0,
                    line_baseline(row.y + 16.0, 11.5),
                    11.5,
                    gold,
                );
                pill_x += 12.0 + fonts.measure_width_bold(&vstr, 11.5) + 8.0;
            }
        }
        if pkg.out_of_date && pill_x + 44.0 < right_x {
            let ood = Rect::new(pill_x, row.y + 13.0, 42.0, 18.0);
            canvas.fill_rounded_rect(ood.x, ood.y, ood.w, ood.h, 9.0, pal.danger_bg);
            canvas.draw_text_bold(
                fonts,
                "OLD",
                ood.x + 10.0,
                center_baseline(ood, 9.5),
                9.5,
                pal.danger,
            );
        }

        let desc = fonts.elide_text(&pkg.description, max_tw, 12.5, false);
        canvas.draw_text(
            fonts,
            &desc,
            tx,
            line_baseline(row.y + 40.0, 12.5),
            12.5,
            pal.text_sec,
        );

        hits.push(HitRegion {
            rect: row,
            action: HitAction::OpenDetail {
                name: pkg.name.clone(),
                source: pkg.source,
            },
        });
    }
    y + 76.0
}

#[allow(clippy::too_many_arguments)]
fn render_detail_view(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    vp: Rect,
    vm: &StoreViewModel<'_>,
    now: Instant,
    hits: &mut Vec<HitRegion>,
) -> f32 {
    let pad = 24.0;
    let inner_w = (vp.w - pad * 2.0).max(280.0);
    let x = vp.x + pad;
    let mut y = vp.y + 16.0 - vm.scroll_y;
    let start_y = y;

    let back_lbl = format!("< {}", tr(vm.lang, "btn_back"));
    let bw = fonts.measure_width_bold(&back_lbl, 12.5) + 24.0;
    let back = Rect::new(x, y, bw, 30.0);
    draw_pill_button(
        canvas,
        fonts,
        back,
        &back_lbl,
        false,
        false,
        pal,
        back.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
    );
    hits.push(HitRegion {
        rect: back,
        action: HitAction::CloseDetail,
    });
    y += 46.0;

    let Some((target_name, target_src)) = vm.detail_target else {
        return 100.0;
    };
    let curated = find_curated(target_name);
    let display_name = curated.map(|c| c.display_name).unwrap_or(target_name);
    let (badge_hex, mono) = badge_for_pkg(target_name, target_src);

    draw_app_badge(canvas, fonts, Rect::new(x, y, 72.0, 72.0), badge_hex, &mono);
    let hx = x + 88.0;
    canvas.draw_text_bold(
        fonts,
        display_name,
        hx,
        line_baseline(y + 4.0, 24.0),
        24.0,
        pal.text,
    );
    let src = vm.detail_data.map(|d| d.source).unwrap_or(target_src);
    let tw = fonts.measure_width_bold(display_name, 24.0);
    draw_source_pill(canvas, fonts, hx + tw + 10.0, y + 10.0, src);

    canvas.draw_text_mono(
        fonts,
        target_name,
        hx,
        line_baseline(y + 36.0, 12.5),
        12.5,
        pal.text_muted,
    );

    if vm.detail_data.map(|d| d.out_of_date).unwrap_or(false) {
        let ood = tr(vm.lang, "out_of_date");
        canvas.draw_text_bold(
            fonts,
            ood,
            hx,
            line_baseline(y + 55.0, 11.5),
            11.5,
            pal.danger,
        );
    }

    let installed = vm.installed_snap.versions.contains_key(target_name);
    let has_update = vm.updates.iter().any(|u| u.name == target_name);
    let launch_exec = crate::backend::resolve_launch_exec(vm.installed_snap, target_name);
    let mut rx = x + inner_w;

    if installed {
        let rem_lbl = tr(vm.lang, "btn_remove");
        let rem_w = (fonts.measure_width_bold(rem_lbl, 13.0) + 28.0).max(90.0);
        rx -= rem_w;
        let rem = Rect::new(rx, y + 18.0, rem_w, 34.0);
        draw_pill_button(
            canvas,
            fonts,
            rem,
            rem_lbl,
            false,
            true,
            pal,
            rem.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: rem,
            action: HitAction::RemovePkg {
                name: target_name.to_string(),
            },
        });
        rx -= 10.0;

        if has_update {
            let upd_lbl = tr(vm.lang, "btn_update");
            let upd_w = (fonts.measure_width_bold(upd_lbl, 13.0) + 28.0).max(96.0);
            rx -= upd_w;
            let upd = Rect::new(rx, y + 18.0, upd_w, 34.0);
            draw_pill_button(
                canvas,
                fonts,
                upd,
                upd_lbl,
                true,
                false,
                pal,
                upd.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
            );
            hits.push(HitRegion {
                rect: upd,
                action: HitAction::UpdatePkg {
                    name: target_name.to_string(),
                    source: src,
                },
            });
            rx -= 10.0;
        }

        if let Some(exec) = launch_exec {
            let open_lbl = tr(vm.lang, "btn_open");
            let open_w = (fonts.measure_width_bold(open_lbl, 13.0) + 28.0).max(86.0);
            rx -= open_w;
            let open = Rect::new(rx, y + 18.0, open_w, 34.0);
            draw_pill_button(
                canvas,
                fonts,
                open,
                open_lbl,
                !has_update,
                false,
                pal,
                open.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
            );
            hits.push(HitRegion {
                rect: open,
                action: HitAction::LaunchApp { exec },
            });
        }
    } else {
        let inst_lbl = tr(vm.lang, "btn_install");
        let inst_w = (fonts.measure_width_bold(inst_lbl, 13.0) + 34.0).max(108.0);
        rx -= inst_w;
        let inst = Rect::new(rx, y + 18.0, inst_w, 34.0);
        draw_pill_button(
            canvas,
            fonts,
            inst,
            inst_lbl,
            true,
            false,
            pal,
            inst.contains(ptr.0, ptr.1) && vp.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: inst,
            action: HitAction::InstallPkg {
                name: target_name.to_string(),
                source: src,
            },
        });
    }

    y += 92.0;

    if vm.detail_loading && vm.detail_data.is_none() {
        draw_radial_spinner(canvas, x + 10.0, y + 17.0, 9.0, pal.text_sec, now);
        canvas.draw_text(
            fonts,
            tr(vm.lang, "loading_details"),
            x + 28.0,
            line_baseline(y + 10.0, 13.5),
            13.5,
            pal.text_sec,
        );
        return (y - start_y) + 80.0;
    }

    let ver_val = vm
        .detail_data
        .map(|d| d.version.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| vm.installed_snap.versions.get(target_name).map(String::as_str))
        .unwrap_or("-");
    let third_label = if src.is_aur() {
        tr(vm.lang, "meta_votes")
    } else {
        tr(vm.lang, "meta_size")
    };
    let third_val = if src.is_aur() {
        vm.detail_data
            .and_then(|d| d.votes)
            .map(|v| format!("{v}"))
            .unwrap_or_else(|| "AUR".into())
    } else {
        vm.detail_data
            .map(|d| d.installed_size.clone())
            .unwrap_or_else(|| "-".into())
    };
    let lic_val = vm.detail_data.map(|d| d.license.as_str()).unwrap_or("-");

    let meta = [
        (tr(vm.lang, "meta_version"), ver_val),
        (tr(vm.lang, "meta_source"), src.label()),
        (third_label, third_val.as_str()),
        (tr(vm.lang, "meta_license"), lic_val),
    ];
    let gap = 12.0;
    let tile_w = (inner_w - gap * 3.0) / 4.0;
    for (i, (k, v)) in meta.iter().enumerate() {
        let tile = Rect::new(x + i as f32 * (tile_w + gap), y, tile_w, 60.0);
        canvas.fill_continuous_rect(tile.x, tile.y, tile.w, tile.h, 12.0, pal.card_bg);
        canvas.stroke_continuous_rect(tile.x, tile.y, tile.w, tile.h, 12.0, 1.0, pal.card_border);
        canvas.draw_text(
            fonts,
            k,
            tile.x + 12.0,
            line_baseline(tile.y + 11.0, 11.0),
            11.0,
            pal.text_muted,
        );
        let ve = fonts.elide_text(v, tile.w - 24.0, 13.5, true);
        canvas.draw_text_bold(
            fonts,
            &ve,
            tile.x + 12.0,
            line_baseline(tile.y + 32.0, 13.5),
            13.5,
            pal.text,
        );
    }
    y += 76.0;

    let desc = vm
        .detail_data
        .map(|d| d.description.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| curated.map(|c| c.subtitle))
        .unwrap_or("-");
    let maint = vm
        .detail_data
        .map(|d| d.maintainer.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("-");
    let url = vm.detail_data.map(|d| d.url.as_str()).unwrap_or("");

    let about_h = if url.is_empty() { 104.0 } else { 126.0 };
    let about = Rect::new(x, y, inner_w, about_h);
    canvas.fill_continuous_rect(about.x, about.y, about.w, about.h, 14.0, pal.card_bg);
    canvas.stroke_continuous_rect(
        about.x,
        about.y,
        about.w,
        about.h,
        14.0,
        1.0,
        pal.card_border,
    );
    canvas.draw_text_bold(
        fonts,
        tr(vm.lang, "meta_about"),
        about.x + 16.0,
        line_baseline(about.y + 14.0, 14.0),
        14.0,
        pal.text,
    );
    let d_el = fonts.elide_text(desc, about.w - 32.0, 13.5, false);
    canvas.draw_text(
        fonts,
        &d_el,
        about.x + 16.0,
        line_baseline(about.y + 40.0, 13.5),
        13.5,
        pal.text_sec,
    );
    let maint_line = format!("{}: {}", tr(vm.lang, "meta_maintainer"), maint);
    let m_el = fonts.elide_text(&maint_line, about.w - 32.0, 12.0, false);
    canvas.draw_text(
        fonts,
        &m_el,
        about.x + 16.0,
        line_baseline(about.y + 68.0, 12.0),
        12.0,
        pal.text_muted,
    );
    if !url.is_empty() {
        let u_el = fonts.elide_text(url, about.w - 32.0, 12.0, false);
        canvas.draw_text(
            fonts,
            &u_el,
            about.x + 16.0,
            line_baseline(about.y + 92.0, 12.0),
            12.0,
            pal.accent,
        );
    }
    y += about_h + 18.0;

    if let Some(details) = vm.detail_data {
        if !details.depends.is_empty() {
            canvas.draw_text_bold(
                fonts,
                tr(vm.lang, "meta_depends"),
                x,
                line_baseline(y, 14.0),
                14.0,
                pal.text,
            );
            y += 24.0;
            let mut cx = x;
            let mut cy = y;
            for dep in details.depends.iter().take(24) {
                let tw = fonts.measure_width_mono(dep, 11.5);
                let pw = (tw + 18.0).min(inner_w);
                if cx + pw > x + inner_w && cx > x {
                    cx = x;
                    cy += 30.0;
                }
                let chip = Rect::new(cx, cy, pw, 24.0);
                canvas.fill_rounded_rect(chip.x, chip.y, chip.w, chip.h, 7.0, pal.pill_bg);
                canvas.draw_text_mono(
                    fonts,
                    dep,
                    chip.x + 9.0,
                    center_baseline(chip, 11.5),
                    11.5,
                    pal.text_sec,
                );
                cx += pw + 8.0;
            }
            y = cy + 36.0;
        }
    }

    (y - start_y) + 24.0
}

#[allow(clippy::too_many_arguments)]
fn render_task_drawer(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    pal: &StorePalette,
    ptr: (f32, f32),
    drawer: Rect,
    task: &ActiveTaskUi,
    lang: Lang,
    anim_phase: f32,
    hits: &mut Vec<HitRegion>,
) {
    let bg = if pal.dark {
        Color::from_rgb_hex(0x1C1E26)
    } else {
        Color::from_rgb_hex(0xF5F6FA)
    };
    canvas.fill_rounded_rect(drawer.x, drawer.y, drawer.w, drawer.h, 0.0, bg);
    canvas.fill_rounded_rect(drawer.x, drawer.y, drawer.w, 1.0, 0.0, pal.card_border);

    let status_col = if task.running {
        pal.accent
    } else if task.ok == Some(true) {
        pal.success
    } else {
        pal.danger
    };
    canvas.fill_circle(drawer.x + 22.0, drawer.y + 21.0, 5.0, status_col);

    let title = fonts.elide_text(&task.title, drawer.w - 230.0, 13.5, true);
    canvas.draw_text_bold(
        fonts,
        &title,
        drawer.x + 36.0,
        line_baseline(drawer.y + 13.0, 13.5),
        13.5,
        pal.text,
    );

    if task.running {
        let bar_x = drawer.x + 36.0;
        let bar_y = drawer.y + 39.0;
        let bar_w = (drawer.w - 240.0).max(120.0);
        canvas.fill_rounded_rect(bar_x, bar_y, bar_w, 5.0, 2.5, pal.pill_bg);
        let seg_w = bar_w * 0.30;
        let pos = (anim_phase % 1.0) * (bar_w - seg_w);
        canvas.fill_rounded_rect(bar_x + pos, bar_y, seg_w, 5.0, 2.5, pal.accent);
    } else {
        let sum = fonts.elide_text(&task.summary, drawer.w - 240.0, 11.5, false);
        canvas.draw_text(
            fonts,
            &sum,
            drawer.x + 36.0,
            line_baseline(drawer.y + 34.0, 11.5),
            11.5,
            pal.text_sec,
        );
    }

    let mut rx = drawer.x + drawer.w - 16.0;
    if !task.running {
        let dis_lbl = tr(lang, "btn_dismiss");
        let dw = fonts.measure_width_bold(dis_lbl, 11.5) + 22.0;
        rx -= dw;
        let dis = Rect::new(rx, drawer.y + 15.0, dw, 28.0);
        draw_pill_button(
            canvas,
            fonts,
            dis,
            dis_lbl,
            false,
            false,
            pal,
            dis.contains(ptr.0, ptr.1),
        );
        hits.push(HitRegion {
            rect: dis,
            action: HitAction::DismissTask,
        });
        rx -= 8.0;
    }

    let log_lbl = if task.show_log {
        tr(lang, "btn_hide_log")
    } else {
        tr(lang, "btn_show_log")
    };
    let lw = fonts.measure_width_bold(log_lbl, 11.5) + 22.0;
    rx -= lw;
    let log_btn = Rect::new(rx, drawer.y + 15.0, lw, 28.0);
    draw_pill_button(
        canvas,
        fonts,
        log_btn,
        log_lbl,
        false,
        false,
        pal,
        log_btn.contains(ptr.0, ptr.1),
    );
    hits.push(HitRegion {
        rect: log_btn,
        action: HitAction::ToggleLog,
    });

    if task.show_log {
        let log_rect = Rect::new(
            drawer.x + 16.0,
            drawer.y + 56.0,
            drawer.w - 32.0,
            drawer.h - 68.0,
        );
        canvas.fill_continuous_rect(
            log_rect.x,
            log_rect.y,
            log_rect.w,
            log_rect.h,
            10.0,
            pal.log_bg,
        );
        let clip = canvas.push_clip(
            log_rect.x + 8.0,
            log_rect.y + 6.0,
            log_rect.w - 16.0,
            log_rect.h - 12.0,
        );
        let max_lines = ((log_rect.h - 16.0) / 16.0).floor().max(1.0) as usize;
        let start = task.logs.len().saturating_sub(max_lines);
        let mut ly = log_rect.y + 8.0;
        for line in &task.logs[start..] {
            let el = fonts.elide_text(line, log_rect.w - 24.0, 11.0, false);
            canvas.draw_text_mono(
                fonts,
                &el,
                log_rect.x + 12.0,
                line_baseline(ly, 11.0),
                11.0,
                Color::from_rgb_hex(0xD4DAE6),
            );
            ly += 16.0;
        }
        canvas.restore_clip(clip);
    }
}

fn draw_app_badge(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    rect: Rect,
    hex: u32,
    monogram: &str,
) {
    let top = Color::from_rgb_hex(hex);
    let bot = Color {
        r: top.r * 0.72,
        g: top.g * 0.72,
        b: top.b * 0.78,
        a: 1.0,
    };
    let r = (rect.w * 0.24).clamp(8.0, 18.0);
    canvas.fill_continuous_gradient(rect.x, rect.y, rect.w, rect.h, r, top, bot);
    let sheen = Color::from_rgba8(255, 255, 255, 42);
    canvas.fill_continuous_rect(rect.x, rect.y, rect.w, rect.h * 0.45, r, sheen);
    let px = (rect.w * 0.38).clamp(13.0, 26.0);
    let tw = fonts.measure_width_bold(monogram, px);
    canvas.draw_text_bold(
        fonts,
        monogram,
        rect.x + (rect.w - tw) * 0.5,
        center_baseline(rect, px),
        px,
        WHITE,
    );
}

fn draw_source_pill(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    x: f32,
    y: f32,
    source: PackageSource,
) -> f32 {
    let lbl = source.label();
    let tw = fonts.measure_width_bold(lbl, 10.0);
    let pill = Rect::new(x, y, tw + 12.0, 18.0);
    let col = Color::from_rgb_hex(source.badge_hex());
    canvas.fill_rounded_rect(pill.x, pill.y, pill.w, pill.h, 9.0, col.with_alpha(0.16));
    canvas.draw_text_bold(
        fonts,
        lbl,
        pill.x + 6.0,
        center_baseline(pill, 10.0),
        10.0,
        col,
    );
    pill.w
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_button(
    canvas: &mut Canvas<'_>,
    fonts: &mut FontCache,
    rect: Rect,
    label: &str,
    primary: bool,
    destructive: bool,
    pal: &StorePalette,
    hovered: bool,
) {
    let (bg, fg) = if primary {
        let base = pal.accent;
        let bg = if hovered {
            Color {
                r: (base.r + 0.07).min(1.0),
                g: (base.g + 0.07).min(1.0),
                b: (base.b + 0.07).min(1.0),
                a: 1.0,
            }
        } else {
            base
        };
        (bg, WHITE)
    } else if destructive {
        let bg = if hovered {
            Color::from_rgba8(255, 59, 48, 56)
        } else {
            pal.danger_bg
        };
        (bg, pal.danger)
    } else {
        let bg = if hovered { pal.accent_soft } else { pal.pill_bg };
        (bg, pal.accent)
    };
    let r = rect.h * 0.5;
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, r, bg);
    let tw = fonts.measure_width_bold(label, 12.0);
    canvas.draw_text_bold(
        fonts,
        label,
        rect.x + (rect.w - tw) * 0.5,
        center_baseline(rect, 12.0),
        12.0,
        fg,
    );
}

fn badge_for_pkg(pkg_name: &str, source: PackageSource) -> (u32, String) {
    if let Some(c) = find_curated(pkg_name) {
        return (c.badge_hex, c.monogram.to_string());
    }
    let hex = source.badge_hex();
    let mut chars = pkg_name.chars().filter(|c| c.is_alphanumeric());
    let first = chars
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('P');
    let second = chars.next().unwrap_or('k');
    (hex, format!("{first}{second}"))
}
