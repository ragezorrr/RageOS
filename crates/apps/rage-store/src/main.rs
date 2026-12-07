//! RageOS App Store (`rage-store`) — pure-Rust Wayland GUI for `pacman`, `[rageos]`, and AUR (`yay`).

mod backend;
mod catalog;
mod i18n;
mod json;
mod ui;

use std::{sync::mpsc, time::Instant};

use rage_theme::{RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, run_app, save_rgba_png, ActionValue, Canvas, FontCache, KeyInput,
    Keysym, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

use crate::{
    backend::{
        check_all_updates, fetch_package_details, launch_desktop_exec, list_installed_packages,
        load_installed_snapshot, search_aur, search_pacman, spawn_package_task, InstalledSnapshot,
        PackageDetails, PackageSource, PackageSummary, StoreUpdate, TaskKind, TaskMessage,
    },
    i18n::{tr, Lang},
    ui::{
        render_store, ActiveTaskUi, HitAction, HitRegion, InstalledFilter, NavSection,
        SourceFilter, StoreViewModel, SIDEBAR_WIDTH,
    },
};

struct RageStoreApp {
    theme: RageTheme,
    lang: Lang,
    nav: NavSection,
    search_query: String,
    search_results: Vec<PackageSummary>,
    searching: bool,
    search_rx: Option<mpsc::Receiver<Vec<PackageSummary>>>,
    source_filter: SourceFilter,
    installed_filter: InstalledFilter,
    installed_snap: InstalledSnapshot,
    installed_list: Vec<PackageSummary>,
    installed_rx: Option<mpsc::Receiver<(InstalledSnapshot, Vec<PackageSummary>)>>,
    updates: Vec<StoreUpdate>,
    checking_updates: bool,
    updates_rx: Option<mpsc::Receiver<Vec<StoreUpdate>>>,
    detail_target: Option<(String, PackageSource)>,
    detail_data: Option<PackageDetails>,
    detail_loading: bool,
    detail_rx: Option<mpsc::Receiver<Option<PackageDetails>>>,
    active_task: Option<ActiveTaskUi>,
    task_rx: Option<mpsc::Receiver<TaskMessage>>,
    pending_confirm: Option<PendingConfirmState>,
    pkgbuild_rx: Option<mpsc::Receiver<Vec<String>>>,
    scroll_y: f32,
    max_scroll: f32,
    hits: Vec<HitRegion>,
    focus_request: Option<String>,
    anim_start: Instant,
}

struct PendingConfirmState {
    kind: TaskKind,
    title: String,
    message: String,
    confirm_label: String,
    destructive: bool,
    preview_lines: Vec<String>,
    loading_preview: bool,
}

impl RageStoreApp {
    fn new(start_updates: bool, initial_search: Option<String>) -> Self {
        let mut app = Self {
            theme: RageTheme::default(),
            lang: Lang::detect(),
            nav: if start_updates {
                NavSection::Updates
            } else {
                NavSection::Discover
            },
            search_query: String::new(),
            search_results: Vec::new(),
            searching: false,
            search_rx: None,
            source_filter: SourceFilter::All,
            installed_filter: InstalledFilter::Apps,
            installed_snap: InstalledSnapshot::default(),
            installed_list: Vec::new(),
            installed_rx: None,
            updates: Vec::new(),
            checking_updates: false,
            updates_rx: None,
            detail_target: None,
            detail_data: None,
            detail_loading: false,
            detail_rx: None,
            active_task: None,
            task_rx: None,
            pending_confirm: None,
            pkgbuild_rx: None,
            scroll_y: 0.0,
            max_scroll: 0.0,
            hits: Vec::new(),
            focus_request: None,
            anim_start: Instant::now(),
        };
        app.refresh_installed_async();
        app.refresh_updates_async();
        if let Some(q) = initial_search {
            app.search_query = q;
            app.trigger_search();
        }
        app
    }

    fn refresh_installed_async(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.installed_rx = Some(rx);
        std::thread::spawn(move || {
            let snap = load_installed_snapshot();
            let list = list_installed_packages(&snap);
            let _ = tx.send((snap, list));
        });
    }

    fn refresh_updates_async(&mut self) {
        if self.checking_updates {
            return;
        }
        self.checking_updates = true;
        let snap = if self.installed_snap.versions.is_empty() {
            None
        } else {
            Some(self.installed_snap.clone())
        };
        let (tx, rx) = mpsc::channel();
        self.updates_rx = Some(rx);
        std::thread::spawn(move || {
            let s = snap.unwrap_or_else(load_installed_snapshot);
            let updates = check_all_updates(&s);
            let _ = tx.send(updates);
        });
    }

    fn trigger_search(&mut self) {
        let q = self.search_query.trim().to_string();
        self.nav = NavSection::Search;
        self.detail_target = None;
        self.scroll_y = 0.0;
        if q.is_empty() {
            self.search_results.clear();
            self.searching = false;
            self.search_rx = None;
            return;
        }
        self.searching = true;
        let installed = self.installed_snap.versions.clone();
        let (tx, rx) = mpsc::channel();
        self.search_rx = Some(rx);
        std::thread::spawn(move || {
            let mut results = search_pacman(&q, &installed);
            let aur = search_aur(&q, &installed);
            let mut seen: std::collections::HashSet<String> =
                results.iter().map(|r| r.name.clone()).collect();
            for item in aur {
                if seen.insert(item.name.clone()) {
                    results.push(item);
                }
            }
            let _ = tx.send(results);
        });
    }

    fn open_detail(&mut self, name: String, source: PackageSource) {
        self.detail_target = Some((name.clone(), source));
        self.detail_data = None;
        self.detail_loading = true;
        self.scroll_y = 0.0;
        let snap = self.installed_snap.clone();
        let (tx, rx) = mpsc::channel();
        self.detail_rx = Some(rx);
        std::thread::spawn(move || {
            let details = fetch_package_details(&name, source, &snap);
            let _ = tx.send(details);
        });
    }

    fn start_task(&mut self, kind: TaskKind) {
        if self.active_task.as_ref().is_some_and(|t| t.running) {
            return;
        }
        let title = match &kind {
            TaskKind::Install { name, .. } => {
                format!("{} {name}...", tr(self.lang, "task_installing"))
            }
            TaskKind::Remove { name } => format!("{} {name}...", tr(self.lang, "task_removing")),
            TaskKind::UpdateOne { name, .. } => {
                format!("{} {name}...", tr(self.lang, "task_updating"))
            }
            TaskKind::UpdateAll { .. } => tr(self.lang, "task_upgrading_all").to_string(),
        };
        let rx = spawn_package_task(kind, self.installed_snap.yay_available);
        self.task_rx = Some(rx);
        self.active_task = Some(ActiveTaskUi {
            title,
            running: true,
            ok: None,
            summary: String::new(),
            logs: Vec::new(),
            show_log: false,
        });
    }

    fn poll_background(&mut self) -> bool {
        let mut changed = false;
        if let Some(rx) = &self.pkgbuild_rx {
            if let Ok(lines) = rx.try_recv() {
                if let Some(c) = self.pending_confirm.as_mut() {
                    c.preview_lines = lines;
                    c.loading_preview = false;
                }
                self.pkgbuild_rx = None;
                changed = true;
            }
        }
        if let Some(rx) = &self.installed_rx {
            if let Ok((snap, list)) = rx.try_recv() {
                self.installed_snap = snap;
                self.installed_list = list;
                self.installed_rx = None;
                changed = true;
            }
        }
        if let Some(rx) = &self.search_rx {
            if let Ok(results) = rx.try_recv() {
                self.search_results = results;
                self.searching = false;
                self.search_rx = None;
                changed = true;
            }
        }
        if let Some(rx) = &self.updates_rx {
            if let Ok(updates) = rx.try_recv() {
                self.updates = updates;
                self.checking_updates = false;
                self.updates_rx = None;
                changed = true;
            }
        }
        if let Some(rx) = &self.detail_rx {
            if let Ok(details) = rx.try_recv() {
                self.detail_data = details;
                self.detail_loading = false;
                self.detail_rx = None;
                changed = true;
            }
        }
        let mut finished_ok: Option<bool> = None;
        if let Some(rx) = &self.task_rx {
            while let Ok(msg) = rx.try_recv() {
                changed = true;
                if let Some(task) = self.active_task.as_mut() {
                    match msg {
                        TaskMessage::LogLine(line) => {
                            task.logs.push(line);
                            if task.logs.len() > 400 {
                                let drain = task.logs.len() - 400;
                                task.logs.drain(..drain);
                            }
                        }
                        TaskMessage::Finished { ok, summary } => {
                            task.running = false;
                            task.ok = Some(ok);
                            task.summary = if ok {
                                tr(self.lang, "task_done").to_string()
                            } else {
                                format!("{}: {summary}", tr(self.lang, "task_failed"))
                            };
                            if !ok {
                                task.show_log = true;
                            }
                            finished_ok = Some(ok);
                        }
                    }
                }
            }
        }
        if let Some(ok) = finished_ok {
            let task_title = self
                .active_task
                .as_ref()
                .map(|t| t.title.clone())
                .unwrap_or_else(|| "Package Task".into());
            let task_summary = self
                .active_task
                .as_ref()
                .map(|t| t.summary.clone())
                .unwrap_or_default();
            self.task_rx = None;
            if !cfg!(test) {
                rage_sys::dbus_clients::send_desktop_notification(
                    rage_sys::dbus_clients::DesktopNotification {
                        app_name: "Software Store".into(),
                        app_icon: "rage-store".into(),
                        desktop_entry: "org.rageos.Store".into(),
                        summary: task_title,
                        body: task_summary,
                        urgency: if ok { 1 } else { 2 },
                        ..Default::default()
                    },
                );
            }
            if ok {
                rage_sys::dbus_clients::notify_shell_refresh_apps();
                self.refresh_installed_async();
                self.refresh_updates_async();
                if let Some((name, src)) = self.detail_target.clone() {
                    self.open_detail(name, src);
                }
            }
        }
        changed
    }

    fn execute_hit(&mut self, action: HitAction) {
        match action {
            HitAction::SelectNav(sec) => {
                self.nav = sec;
                self.detail_target = None;
                self.scroll_y = 0.0;
                if sec == NavSection::Updates && self.updates.is_empty() && !self.checking_updates {
                    self.refresh_updates_async();
                }
            }
            HitAction::SetSourceFilter(f) => {
                self.source_filter = f;
                self.scroll_y = 0.0;
            }
            HitAction::SetInstalledFilter(f) => {
                self.installed_filter = f;
                self.scroll_y = 0.0;
            }
            HitAction::OpenDetail { name, source } => self.open_detail(name, source),
            HitAction::CloseDetail => {
                self.detail_target = None;
                self.scroll_y = 0.0;
            }
            HitAction::InstallPkg { name, source } => {
                if source.is_aur() {
                    let pkg = name.clone();
                    let (tx, rx) = mpsc::channel();
                    self.pkgbuild_rx = Some(rx);
                    self.pending_confirm = Some(PendingConfirmState {
                        kind: TaskKind::Install {
                            name: name.clone(),
                            source,
                        },
                        title: format!("Build & Install AUR Package \"{name}\"?"),
                        message: "AUR PKGBUILDs are community-maintained. Review before building:"
                            .into(),
                        confirm_label: "Build & Install".into(),
                        destructive: false,
                        preview_lines: Vec::new(),
                        loading_preview: true,
                    });
                    std::thread::spawn(move || {
                        let url = format!(
                            "https://aur.archlinux.org/cgit/aur.git/plain/PKGBUILD?h={pkg}"
                        );
                        let lines = std::process::Command::new("curl")
                            .args(["-fsSL", "--max-time", "5", &url])
                            .output()
                            .ok()
                            .filter(|o| o.status.success())
                            .map(|o| {
                                String::from_utf8_lossy(&o.stdout)
                                    .lines()
                                    .take(40)
                                    .map(str::to_string)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_else(|| {
                                vec!["(Could not fetch PKGBUILD preview)".to_string()]
                            });
                        let _ = tx.send(lines);
                    });
                } else {
                    self.start_task(TaskKind::Install { name, source });
                }
            }
            HitAction::RemovePkg { name } => {
                self.pkgbuild_rx = None;
                self.pending_confirm = Some(PendingConfirmState {
                    kind: TaskKind::Remove { name: name.clone() },
                    title: format!("Remove Package \"{name}\"?"),
                    message: format!("This runs pacman -Rns on \"{name}\" and unused dependencies."),
                    confirm_label: "Remove".into(),
                    destructive: true,
                    preview_lines: Vec::new(),
                    loading_preview: false,
                });
            }
            HitAction::ConfirmPendingTask => {
                self.pkgbuild_rx = None;
                if let Some(conf) = self.pending_confirm.take() {
                    self.start_task(conf.kind);
                }
            }
            HitAction::CancelPendingTask => {
                self.pkgbuild_rx = None;
                self.pending_confirm = None;
            }
            HitAction::UpdatePkg { name, source } => {
                self.start_task(TaskKind::UpdateOne { name, source });
            }
            HitAction::LaunchApp { exec } => {
                launch_desktop_exec(&exec);
            }
            HitAction::RefreshUpdates => self.refresh_updates_async(),
            HitAction::UpdateAll => {
                let has_aur = self.updates.iter().any(|u| u.source.is_aur());
                self.start_task(TaskKind::UpdateAll { has_aur });
            }
            HitAction::InstallYay => {
                self.start_task(TaskKind::Install {
                    name: "yay-bin".into(),
                    source: PackageSource::RageOs,
                });
            }
            HitAction::ToggleLog => {
                if let Some(task) = self.active_task.as_mut() {
                    task.show_log = !task.show_log;
                }
            }
            HitAction::DismissTask => {
                if self.active_task.as_ref().is_some_and(|t| !t.running) {
                    self.active_task = None;
                }
            }
            HitAction::QuickSearch(q) => {
                self.search_query = q;
                self.trigger_search();
            }
        }
    }

    fn build_view_model(&self) -> StoreViewModel<'_> {
        StoreViewModel {
            lang: self.lang,
            nav: self.nav,
            search_query: &self.search_query,
            searching: self.searching,
            search_results: &self.search_results,
            source_filter: self.source_filter,
            installed_filter: self.installed_filter,
            installed_snap: &self.installed_snap,
            installed_list: &self.installed_list,
            updates: &self.updates,
            checking_updates: self.checking_updates,
            detail_target: self
                .detail_target
                .as_ref()
                .map(|(n, s)| (n.as_str(), *s)),
            detail_data: self.detail_data.as_ref(),
            detail_loading: self.detail_loading,
            active_task: self.active_task.as_ref(),
            confirm_modal: self.pending_confirm.as_ref().map(|c| ui::PendingConfirmView {
                title: &c.title,
                message: &c.message,
                confirm_label: &c.confirm_label,
                destructive: c.destructive,
                preview_lines: &c.preview_lines,
                loading_preview: c.loading_preview,
            }),
            scroll_y: self.scroll_y,
            anim_phase: (self.anim_start.elapsed().as_secs_f32() * 0.65) % 1.0,
        }
    }
}

impl RageApp for RageStoreApp {
    fn title(&self) -> &str {
        tr(self.lang, "app_title")
    }

    fn app_id(&self) -> &str {
        "rage-store"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(SIDEBAR_WIDTH)
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn view(&mut self, _ctx: &UiContext) -> Vec<Widget> {
        vec![Widget::TextInput {
            rect: Rect::new(12.0, 46.0, SIDEBAR_WIDTH - 24.0, 32.0),
            id: "store_search".into(),
            text: self.search_query.clone(),
            placeholder: tr(self.lang, "search_placeholder").into(),
        }]
    }

    fn on_action(&mut self, action: WidgetAction) {
        if let ("store_search", ActionValue::Text(t)) = (action.id.as_str(), action.value) {
            self.search_query = t;
            self.trigger_search();
        }
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id != "store_search" {
            return;
        }
        match key {
            KeyInput::Char(ch) if !ch.is_control() => {
                if self.search_query.chars().count() < 64 {
                    self.search_query.push(ch);
                }
            }
            KeyInput::Backspace => {
                self.search_query.pop();
            }
            KeyInput::Enter => {
                self.trigger_search();
            }
            _ => {}
        }
    }

    fn on_scroll_at(&mut self, delta_y: f64, px: f32, _py: f32) {
        if px > SIDEBAR_WIDTH {
            self.scroll_y = (self.scroll_y + (delta_y as f32) * 3.2).clamp(0.0, self.max_scroll);
        }
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn has_pending_background(&self) -> bool {
        self.searching
            || self.checking_updates
            || self.detail_loading
            || self.installed_rx.is_some()
            || self.pkgbuild_rx.is_some()
            || self.active_task.as_ref().is_some_and(|t| t.running)
    }

    fn poll_background(&mut self) -> bool {
        RageStoreApp::poll_background(self)
    }

    fn custom_animating(&self) -> bool {
        self.searching
            || self.detail_loading
            || (self.checking_updates && self.nav == NavSection::Updates)
            || self.active_task.as_ref().is_some_and(|t| t.running)
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        self.poll_background();
        let vm = self.build_view_model();
        let out = render_store(canvas, fonts, &self.theme, ui, width, height, &vm);
        self.hits = out.hits;
        self.max_scroll = out.max_scroll;
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, _w: f32, _h: f32) -> bool {
        if button != 0x110 {
            return false;
        }
        for hit in self.hits.clone() {
            if hit.rect.contains(px, py) {
                self.execute_hit(hit.action);
                return true;
            }
        }
        false
    }

    fn on_shortcut_key(&mut self, sym: Keysym, ctrl: bool) -> bool {
        if sym == Keysym::Escape && self.pending_confirm.take().is_some() {
            self.pkgbuild_rx = None;
            return true;
        }
        if ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.focus_request = Some("store_search".into());
            return true;
        }
        if sym == Keysym::Escape && self.detail_target.is_some() {
            self.detail_target = None;
            return true;
        }
        false
    }

    fn take_focus_request(&mut self) -> Option<String> {
        self.focus_request.take()
    }
}

fn render_offscreen_png(path: &str, view_name: &str, dark: bool) {
    let w = 1040u32;
    let h = 680u32;
    let mut app = RageStoreApp {
        theme: RageTheme::default(),
        lang: Lang::En,
        nav: match view_name {
            "updates" => NavSection::Updates,
            "search" => NavSection::Search,
            "installed" => NavSection::Installed,
            _ => NavSection::Discover,
        },
        search_query: if view_name == "search" {
            "browser".into()
        } else {
            String::new()
        },
        search_results: vec![
            PackageSummary {
                name: "firefox".into(),
                version: "136.0-1".into(),
                description: "Fast, Private & Safe Web Browser".into(),
                source: PackageSource::Extra,
                installed: true,
                votes: None,
                popularity: None,
                out_of_date: false,
            },
            PackageSummary {
                name: "google-chrome".into(),
                version: "134.0.6998.88-1".into(),
                description: "The popular web browser by Google (Stable Channel)".into(),
                source: PackageSource::Aur,
                installed: false,
                votes: Some(2384),
                popularity: Some(152.4),
                out_of_date: false,
            },
            PackageSummary {
                name: "brave-bin".into(),
                version: "1.76.74-1".into(),
                description: "Web browser that blocks ads and trackers by default".into(),
                source: PackageSource::Aur,
                installed: false,
                votes: Some(1590),
                popularity: Some(98.1),
                out_of_date: false,
            },
        ],
        searching: false,
        search_rx: None,
        source_filter: SourceFilter::All,
        installed_filter: InstalledFilter::Apps,
        installed_snap: InstalledSnapshot {
            versions: [("firefox".into(), "136.0-1".into()), ("rage-desktop".into(), "0.1.1-1".into())]
                .into_iter()
                .collect(),
            foreign: std::collections::HashSet::new(),
            launch_map: [("firefox".into(), "firefox".into())].into_iter().collect(),
            yay_available: true,
        },
        installed_list: Vec::new(),
        installed_rx: None,
        updates: vec![
            StoreUpdate {
                name: "rage-compositor".into(),
                old_version: "0.1.0-1".into(),
                new_version: "0.1.1-1".into(),
                source: PackageSource::RageOs,
            },
            StoreUpdate {
                name: "firefox".into(),
                old_version: "135.0-1".into(),
                new_version: "136.0-1".into(),
                source: PackageSource::Extra,
            },
            StoreUpdate {
                name: "spotify".into(),
                old_version: "1.2.52-1".into(),
                new_version: "1.2.56-1".into(),
                source: PackageSource::Aur,
            },
        ],
        checking_updates: false,
        updates_rx: None,
        detail_target: None,
        detail_data: None,
        detail_loading: false,
        detail_rx: None,
        active_task: None,
        task_rx: None,
        pending_confirm: None,
        pkgbuild_rx: None,
        scroll_y: 0.0,
        max_scroll: 0.0,
        hits: Vec::new(),
        focus_request: None,
        anim_start: Instant::now(),
    };
    app.theme.mode = if dark { ThemeMode::Dark } else { ThemeMode::Light };

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas::new(w as i32, h as i32, &mut pixels);
    let mut fonts = FontCache::new();
    let pal = app.theme.palette();
    let r = app.theme.geometry.window_radius;
    canvas.fill_continuous_rect(0.0, 0.0, w as f32, h as f32, r, pal.window_bg);
    let sb_bg = if dark { pal.surface_bg } else { pal.alt_surface_bg };
    canvas.fill_continuous_rect(0.0, 0.0, SIDEBAR_WIDTH, h as f32, r, sb_bg);
    canvas.fill_rounded_rect(SIDEBAR_WIDTH - 24.0, 0.0, 24.0, h as f32, 0.0, sb_bg);
    canvas.fill_rounded_rect(SIDEBAR_WIDTH, 0.0, 1.0, h as f32, 0.0, pal.separator);

    let ctx = UiContext {
        width: w as f32,
        height: h as f32,
        titlebar_height: 40.0,
        titlebar_left_inset: 76.0,
        titlebar_right_inset: 16.0,
    };
    let ui_state = UiInteraction::default();
    let titlebar = Widget::TitleBar {
        rect: Rect::new(0.0, 0.0, w as f32, 40.0),
        title: "App Store".into(),
        split_sidebar: Some(SIDEBAR_WIDTH),
    };
    titlebar.draw(&mut canvas, &mut fonts, &app.theme, &ui_state);
    for widget in app.view(&ctx) {
        widget.draw(&mut canvas, &mut fonts, &app.theme, &ui_state);
    }
    app.paint_overlay(&mut canvas, &mut fonts, &ui_state, w as f32, h as f32);

    // BGRA -> RGBA for PNG export
    let mut rgba = vec![0u8; pixels.len()];
    for (src, dst) in pixels.as_chunks::<4>().0.iter().zip(rgba.as_chunks_mut::<4>().0) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    save_rgba_png(std::path::Path::new(path), w, h, &rgba, false).expect("save preview png");
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--render-png") {
        if let Some(path) = args.get(pos + 1) {
            let view = args
                .iter()
                .position(|a| a == "--view")
                .and_then(|i| args.get(i + 1))
                .map(String::as_str)
                .unwrap_or("discover");
            let dark = args.iter().any(|a| a == "--dark");
            render_offscreen_png(path, view, dark);
            return;
        }
    }

    let start_updates = args.iter().any(|a| a == "--updates");
    let initial_search = args
        .iter()
        .position(|a| a == "--search")
        .and_then(|i| args.get(i + 1))
        .cloned();

    let app = RageStoreApp::new(start_updates, initial_search);
    if let Err(err) = run_app(app, 1040, 680) {
        tracing::error!("rage-store exited with error: {err}");
    }
}
