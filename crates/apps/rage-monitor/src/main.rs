//! RageOS System Monitor reading live `/proc` and filesystem metrics with sparklines & per-core view.

use std::fs;

use rage_sys::system_info::{read_memory_info, sample_disk_mounts, terminate_process, DiskMountInfo};
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, clipboard_set, draw_glyph_icon, run_app, ActionValue, Canvas, FontCache,
    IconKind, KeyInput, Keysym, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction, Widget,
    WidgetAction,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcRow {
    pub pid: u32,
    pub name: String,
    pub rss_kb: u64,
}

pub fn parse_cpu_idle_ratio(proc_stat: &str) -> Option<f32> {
    let line = proc_stat.lines().find(|l| l.starts_with("cpu "))?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    if vals.len() < 4 {
        return None;
    }
    let total: u64 = vals.iter().sum();
    let idle = vals[3];
    if total == 0 {
        None
    } else {
        Some(((total - idle) as f32 / total as f32).clamp(0.0, 1.0))
    }
}

fn parse_per_core_ratios(proc_stat: &str) -> Vec<f32> {
    let mut out = Vec::new();
    for line in proc_stat.lines() {
        if !line.starts_with("cpu") || line.starts_with("cpu ") {
            continue;
        }
        let vals: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|s| s.parse().ok())
            .collect();
        if vals.len() >= 4 {
            let total: u64 = vals.iter().sum();
            let idle = vals[3];
            if total > 0 {
                out.push(((total - idle) as f32 / total as f32).clamp(0.0, 1.0));
            }
        }
    }
    out
}

pub fn sample_top_processes(limit: usize) -> Vec<ProcRow> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let p = entry.path();
        let Ok(name) = fs::read_to_string(p.join("comm")) else {
            continue;
        };
        let rss_pages = fs::read_to_string(p.join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .unwrap_or(0);
        rows.push(ProcRow {
            pid,
            name: name.trim().to_string(),
            rss_kb: rss_pages * 4,
        });
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.rss_kb));
    rows.truncate(limit);
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorPage {
    Processes,
    Cpu,
    Memory,
    Disk,
}

impl MonitorPage {
    const ALL: [Self; 4] = [Self::Processes, Self::Cpu, Self::Memory, Self::Disk];
}

struct MonitorApp {
    theme: RageTheme,
    page: MonitorPage,
    cpu_usage: f32,
    core_usages: Vec<f32>,
    cpu_history: Vec<f32>,
    mem_used_ratio: f32,
    mem_history: Vec<f32>,
    mem_used_gb: f32,
    mem_total_gb: f32,
    procs: Vec<ProcRow>,
    disks: Vec<DiskMountInfo>,
    proc_filter: String,
    selected_pid: Option<u32>,
    confirm_end_pid: Option<(u32, String)>,
    ctx_menu: Option<(f32, f32, u32)>,
    scroll_row: usize,
    status: String,
    prev_cpu: Option<(u64, u64)>,
    last_refresh: std::time::Instant,
}

impl MonitorApp {
    fn sample() -> Self {
        let mut app = Self {
            theme: RageTheme::default(),
            page: MonitorPage::Processes,
            cpu_usage: 0.0,
            core_usages: Vec::new(),
            cpu_history: vec![0.12; 32],
            mem_used_ratio: 0.0,
            mem_history: vec![0.4; 32],
            mem_used_gb: 0.0,
            mem_total_gb: 0.0,
            procs: Vec::new(),
            disks: sample_disk_mounts(),
            proc_filter: String::new(),
            selected_pid: None,
            confirm_end_pid: None,
            ctx_menu: None,
            scroll_row: 0,
            status: "Live metrics (auto-refresh 1s)".into(),
            prev_cpu: None,
            last_refresh: std::time::Instant::now(),
        };
        app.refresh();
        app
    }

    fn refresh(&mut self) {
        self.last_refresh = std::time::Instant::now();
        let stat = fs::read_to_string("/proc/stat").unwrap_or_default();
        // Real delta CPU utilization between samples instead of lifetime boot average
        if let Some(line) = stat.lines().find(|l| l.starts_with("cpu ")) {
            let vals: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .filter_map(|s| s.parse().ok())
                .collect();
            if vals.len() >= 4 {
                let total: u64 = vals.iter().sum();
                let idle = vals[3];
                if let Some((pt, pi)) = self.prev_cpu {
                    let dt = total.saturating_sub(pt);
                    let di = idle.saturating_sub(pi);
                    if dt > 0 {
                        self.cpu_usage = ((dt - di) as f32 / dt as f32).clamp(0.0, 1.0);
                    }
                } else {
                    self.cpu_usage = parse_cpu_idle_ratio(&stat).unwrap_or(0.0);
                }
                self.prev_cpu = Some((total, idle));
            }
        }
        self.core_usages = parse_per_core_ratios(&stat);
        self.cpu_history.push(self.cpu_usage);
        if self.cpu_history.len() > 36 {
            self.cpu_history.remove(0);
        }

        if let Ok(m) = read_memory_info() {
            if m.total_kb > 0 {
                let used = m.total_kb.saturating_sub(m.available_kb);
                self.mem_used_ratio = (used as f32 / m.total_kb as f32).clamp(0.0, 1.0);
                self.mem_used_gb = used as f32 / 1_048_576.0;
                self.mem_total_gb = m.total_kb as f32 / 1_048_576.0;
            }
        }
        self.mem_history.push(self.mem_used_ratio);
        if self.mem_history.len() > 36 {
            self.mem_history.remove(0);
        }

        self.procs = sample_top_processes(120);
        self.disks = sample_disk_mounts();
    }

    fn filtered_procs(&self) -> Vec<&ProcRow> {
        let q = self.proc_filter.trim().to_ascii_lowercase();
        self.procs
            .iter()
            .filter(|p| q.is_empty() || p.name.to_ascii_lowercase().contains(&q))
            .collect()
    }
}

fn draw_sparkline(canvas: &mut Canvas<'_>, rect: Rect, points: &[f32], color: Color) {
    if points.len() < 2 {
        return;
    }
    let step = rect.w / (points.len() - 1) as f32;
    for i in 0..points.len() - 1 {
        let x0 = rect.x + i as f32 * step;
        let x1 = rect.x + (i + 1) as f32 * step;
        let y0 = rect.y + rect.h - points[i].clamp(0.0, 1.0) * rect.h;
        let y1 = rect.y + rect.h - points[i + 1].clamp(0.0, 1.0) * rect.h;
        canvas.draw_line(x0, y0, x1, y1, 1.6, color);
    }
}

impl RageApp for MonitorApp {
    fn title(&self) -> &str {
        match self.page {
            MonitorPage::Processes => "Processes",
            MonitorPage::Cpu => "CPU",
            MonitorPage::Memory => "Memory",
            MonitorPage::Disk => "Disk Storage",
        }
    }

    fn app_id(&self) -> &str {
        "org.rageos.Monitor"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn split_sidebar_width(&self) -> Option<f32> {
        Some(220.0)
    }

    fn custom_animating(&self) -> bool {
        self.last_refresh.elapsed() >= std::time::Duration::from_millis(1200)
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        if self.last_refresh.elapsed() >= std::time::Duration::from_millis(1200) {
            self.refresh();
        }
        let sb_w = 220.0;
        let top = ctx.titlebar_height + 10.0;
        let cx = sb_w + 18.0;
        let cw = (ctx.width - cx - 18.0).max(240.0);

        let mut widgets = vec![Widget::GlassButton {
            rect: Rect::new(ctx.width - ctx.titlebar_right_inset - 84.0, 6.0, 84.0, 28.0),
            id: "refresh".into(),
            label: "Refresh".into(),
            tint: None,
            icon: None,
            destructive: false,
            loading: false,
        }];

        match self.page {
            MonitorPage::Processes => {
                widgets.push(Widget::TextInput {
                    rect: Rect::new(cx, top, (cw - 118.0).max(120.0), 30.0),
                    id: "proc_search".into(),
                    text: self.proc_filter.clone(),
                    placeholder: "Search processes...".into(),
                });
                widgets.push(Widget::GlassButton {
                    rect: Rect::new(cx + cw - 106.0, top, 106.0, 30.0),
                    id: "end_task".into(),
                    label: "End Process".into(),
                    tint: None,
                    icon: None,
                    destructive: self.selected_pid.is_some(),
                    loading: false,
                });
                let table_y = top + 40.0;
                let table_h = (ctx.height - table_y - 34.0).max(140.0);
                widgets.push(Widget::Card {
                    rect: Rect::new(cx, table_y, cw, table_h),
                    children: vec![],
                });
                let visible_rows = ((table_h - 36.0) / 30.0).floor().max(1.0) as usize;
                let filtered_len = self.filtered_procs().len();
                let max_scroll = filtered_len.saturating_sub(visible_rows);
                if self.scroll_row > max_scroll {
                    self.scroll_row = max_scroll;
                }
                let ratio = if max_scroll == 0 {
                    0.0
                } else {
                    self.scroll_row as f32 / max_scroll as f32
                };
                let vis = if filtered_len == 0 {
                    1.0
                } else {
                    (visible_rows as f32 / filtered_len as f32).min(1.0)
                };
                widgets.push(Widget::ScrollBar {
                    rect: Rect::new(cx + cw - 8.0, table_y + 34.0, 4.0, (table_h - 42.0).max(20.0)),
                    ratio,
                    visible_fraction: vis,
                });
                widgets.push(Widget::Label {
                    rect: Rect::new(cx, ctx.height - 24.0, cw, 18.0),
                    text: self.status.clone(),
                    size: 12.0,
                    secondary: true,
                });
            }
            MonitorPage::Cpu => {
                widgets.push(Widget::Card {
                    rect: Rect::new(cx, top, cw, 180.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(cx + 16.0, top + 14.0, 220.0, 22.0),
                            text: format!("CPU Load — {:.0}%", self.cpu_usage * 100.0),
                            size: 16.0,
                            secondary: false,
                        },
                        Widget::Label {
                            rect: Rect::new(cx + 16.0, top + 38.0, 260.0, 18.0),
                            text: format!("{} logical cores detected", self.core_usages.len().max(1)),
                            size: 12.0,
                            secondary: true,
                        },
                    ],
                });
                let core_tiles: Vec<Widget> = self
                    .core_usages
                    .iter()
                    .take(16)
                    .enumerate()
                    .map(|(i, u)| Widget::Card {
                        rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                        children: vec![
                            Widget::Label {
                                rect: Rect::new(0.0, 0.0, 100.0, 18.0),
                                text: format!("CPU {i}: {:.0}%", u * 100.0),
                                size: 12.0,
                                secondary: false,
                            },
                        ],
                    })
                    .collect();
                if !core_tiles.is_empty() {
                    let _ = core_tiles;
                }
            }
            MonitorPage::Memory => {
                widgets.push(Widget::Card {
                    rect: Rect::new(cx, top, cw, 180.0),
                    children: vec![
                        Widget::Label {
                            rect: Rect::new(cx + 16.0, top + 14.0, 320.0, 22.0),
                            text: format!(
                                "Physical Memory — {:.1} / {:.1} GiB ({:.0}%)",
                                self.mem_used_gb,
                                self.mem_total_gb,
                                self.mem_used_ratio * 100.0
                            ),
                            size: 15.0,
                            secondary: false,
                        },
                        Widget::ProgressBar {
                            rect: Rect::new(cx + 16.0, top + 46.0, cw - 32.0, 10.0),
                            value: self.mem_used_ratio,
                        },
                    ],
                });
            }
            MonitorPage::Disk => {
                let card_h = (self.disks.len() as f32 * 64.0 + 36.0).max(110.0);
                let mut children = Vec::new();
                for (i, d) in self.disks.iter().enumerate() {
                    let ry = top + 18.0 + i as f32 * 64.0;
                    let ratio = if d.total_gb > 0.01 {
                        (d.used_gb / d.total_gb).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    children.push(Widget::Label {
                        rect: Rect::new(cx + 16.0, ry, cw - 32.0, 20.0),
                        text: format!(
                            "Mount {} — {:.1} GiB / {:.1} GiB ({:.0}%)",
                            d.mount,
                            d.used_gb,
                            d.total_gb,
                            ratio * 100.0
                        ),
                        size: 13.5,
                        secondary: false,
                    });
                    children.push(Widget::ProgressBar {
                        rect: Rect::new(cx + 16.0, ry + 26.0, cw - 32.0, 10.0),
                        value: ratio,
                    });
                }
                widgets.push(Widget::Card {
                    rect: Rect::new(cx, top, cw, card_h),
                    children,
                });
            }
        }
        if let Some((mx, my, _pid)) = self.ctx_menu {
            widgets.push(Widget::ContextMenu {
                rect: Rect::new(mx, my, 196.0, 0.0),
                id: "proc_ctx".into(),
                items: vec![
                    ("Copy PID".into(), false),
                    ("Copy Process Name".into(), false),
                    ("---".into(), false),
                    ("End Process".into(), true),
                ],
            });
        }
        if let Some((pid, name)) = &self.confirm_end_pid {
            let dw = 328.0_f32.min((ctx.width - 32.0).max(240.0));
            let dh = 148.0;
            widgets.push(Widget::ConfirmDialog {
                rect: Rect::new((ctx.width - dw) * 0.5, (ctx.height - dh) * 0.5, dw, dh),
                id: "confirm_end_task".into(),
                title: format!("End \"{name}\"?"),
                message: format!("Send SIGTERM to process PID {pid}."),
                confirm_label: "End Process".into(),
                cancel_label: "Cancel".into(),
                destructive: true,
            });
        }
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) {
        let palette = self.theme.palette();
        let dark = matches!(self.theme.mode, ThemeMode::Dark);
        let sb_w = 220.0;
        let blue = Color::from_rgb_hex(0x3385FF);
        let purple = Color::from_rgb_hex(0x8266FF);
        let green = Color::from_rgb_hex(0x35BF56);

        type MonitorCard<'a> = (&'a str, String, Color, IconKind, Option<&'a [f32]>, MonitorPage);
        let cards: [MonitorCard<'_>; 4] = [
            (
                "Processes",
                format!("{} running", self.procs.len()),
                palette.accent,
                IconKind::Launcher,
                None,
                MonitorPage::Processes,
            ),
            (
                "CPU",
                format!("{:.0}% active", self.cpu_usage * 100.0),
                blue,
                IconKind::Monitor,
                Some(&self.cpu_history),
                MonitorPage::Cpu,
            ),
            (
                "Memory",
                format!("{:.1} / {:.1} GiB", self.mem_used_gb, self.mem_total_gb),
                purple,
                IconKind::Disks,
                Some(&self.mem_history),
                MonitorPage::Memory,
            ),
            (
                "Disk Storage",
                format!("{} mounts", self.disks.len()),
                green,
                IconKind::Files,
                None,
                MonitorPage::Disk,
            ),
        ];

        for (i, (title, sub, col, icon, hist, p)) in cards.iter().enumerate() {
            let cy = 54.0 + i as f32 * 88.0;
            let r = Rect::new(12.0, cy, sb_w - 24.0, 76.0);
            let sel = self.page == *p;
            let hov = r.contains(ui.pointer_x, ui.pointer_y);
            let fill = if sel {
                col.with_alpha(if dark { 0.22 } else { 0.14 })
            } else if hov {
                palette.separator
            } else {
                palette.elevated_bg
            };
            canvas.fill_continuous_rect(r.x, r.y, r.w, r.h, 10.0, fill);
            canvas.stroke_continuous_rect(
                r.x,
                r.y,
                r.w,
                r.h,
                10.0,
                1.0,
                if sel { col.with_alpha(0.65) } else { palette.separator },
            );
            draw_glyph_icon(canvas, r.x + 18.0, r.y + 20.0, 15.0, *icon, *col);
            canvas.draw_text_bold(fonts, title, r.x + 32.0, r.y + 24.0, 13.0, palette.text_primary);
            canvas.draw_text(fonts, sub, r.x + 14.0, r.y + 44.0, 11.5, palette.text_secondary);
            if let Some(pts) = hist {
                draw_sparkline(canvas, Rect::new(r.x + 14.0, r.y + 49.0, r.w - 28.0, 20.0), pts, *col);
            }
        }

        let top = self.theme.geometry.titlebar_height + 10.0;
        let cx = sb_w + 18.0;
        let cw = (width - cx - 18.0).max(240.0);

        match self.page {
            MonitorPage::Processes => {
                let table_y = top + 40.0;
                let table_h = (height - table_y - 34.0).max(140.0);
                canvas.draw_text_bold(fonts, "Process", cx + 16.0, table_y + 22.0, 12.0, palette.text_secondary);
                canvas.draw_text_bold(
                    fonts,
                    "PID",
                    cx + cw - 170.0,
                    table_y + 22.0,
                    12.0,
                    palette.text_secondary,
                );
                canvas.draw_text_bold(
                    fonts,
                    "Memory",
                    cx + cw - 98.0,
                    table_y + 22.0,
                    12.0,
                    palette.text_secondary,
                );
                canvas.fill_rounded_rect(cx + 10.0, table_y + 30.0, cw - 20.0, 1.0, 0.0, palette.separator);

                let row_h = 30.0;
                let visible_rows = ((table_h - 36.0) / row_h).floor().max(1.0) as usize;
                let filtered = self.filtered_procs();
                let white = Color::from_rgb_hex(0xFFFFFF);

                for (i, proc_row) in filtered
                    .iter()
                    .skip(self.scroll_row)
                    .take(visible_rows)
                    .enumerate()
                {
                    let ry = table_y + 34.0 + i as f32 * row_h;
                    let rr = Rect::new(cx + 8.0, ry, cw - 20.0, row_h - 2.0);
                    let sel = self.selected_pid == Some(proc_row.pid);
                    let hov = rr.contains(ui.pointer_x, ui.pointer_y);
                    if sel {
                        canvas.fill_continuous_rect(rr.x, rr.y, rr.w, rr.h, 7.0, palette.accent);
                    } else if hov {
                        canvas.fill_continuous_rect(rr.x, rr.y, rr.w, rr.h, 7.0, palette.separator);
                    } else if (i + self.scroll_row) % 2 == 1 {
                        canvas.fill_continuous_rect(
                            rr.x,
                            rr.y,
                            rr.w,
                            rr.h,
                            7.0,
                            palette.alt_surface_bg.with_alpha(0.55),
                        );
                    }
                    let fg = if sel { white } else { palette.text_primary };
                    let sec = if sel { white.with_alpha(0.85) } else { palette.text_secondary };
                    let name = fonts.elide_text(&proc_row.name, (cw - 220.0).max(80.0), 12.5, false);
                    canvas.draw_text(fonts, &name, rr.x + 10.0, rr.y + 19.0, 12.5, fg);
                    canvas.draw_text_tabular(
                        fonts,
                        &proc_row.pid.to_string(),
                        cx + cw - 170.0,
                        rr.y + 19.0,
                        12.0,
                        sec,
                        false,
                    );
                    canvas.draw_text_tabular(
                        fonts,
                        &format!("{} MiB", proc_row.rss_kb / 1024),
                        cx + cw - 98.0,
                        rr.y + 19.0,
                        12.0,
                        sec,
                        false,
                    );
                }
            }
            MonitorPage::Cpu => {
                let graph_r = Rect::new(cx + 16.0, top + 66.0, cw - 32.0, 96.0);
                canvas.fill_continuous_rect(
                    graph_r.x,
                    graph_r.y,
                    graph_r.w,
                    graph_r.h,
                    8.0,
                    palette.alt_surface_bg,
                );
                draw_sparkline(canvas, graph_r, &self.cpu_history, blue);

                let core_y = top + 194.0;
                let cols = if cw >= 480.0 { 4 } else { 2 };
                let gap = 10.0;
                let tile_w = (cw - gap * (cols - 1) as f32) / cols as f32;
                let tile_h = 54.0;
                for (i, u) in self.core_usages.iter().take(12).enumerate() {
                    let r = i / cols;
                    let c = i % cols;
                    let tx = cx + c as f32 * (tile_w + gap);
                    let ty = core_y + r as f32 * (tile_h + gap);
                    canvas.fill_continuous_rect(tx, ty, tile_w, tile_h, 8.0, palette.elevated_bg);
                    canvas.stroke_continuous_rect(tx, ty, tile_w, tile_h, 8.0, 1.0, palette.separator);
                    canvas.draw_text(fonts, &format!("Core {i}"), tx + 10.0, ty + 20.0, 12.0, palette.text_secondary);
                    canvas.draw_text_bold(fonts, &format!("{:.0}%", u * 100.0), tx + tile_w - 40.0, ty + 20.0, 12.0, palette.text_primary);
                    canvas.fill_rounded_rect(tx + 10.0, ty + 34.0, tile_w - 20.0, 6.0, 3.0, palette.alt_surface_bg);
                    let fill_w = ((tile_w - 20.0) * u.clamp(0.0, 1.0)).max(6.0);
                    canvas.fill_rounded_rect(tx + 10.0, ty + 34.0, fill_w, 6.0, 3.0, blue);
                }
            }
            MonitorPage::Memory => {
                let graph_r = Rect::new(cx + 16.0, top + 68.0, cw - 32.0, 96.0);
                canvas.fill_continuous_rect(
                    graph_r.x,
                    graph_r.y,
                    graph_r.w,
                    graph_r.h,
                    8.0,
                    palette.alt_surface_bg,
                );
                draw_sparkline(canvas, graph_r, &self.mem_history, purple);
            }
            MonitorPage::Disk => {}
        }
    }

    fn on_viewport_press(&mut self, px: f32, py: f32, button: u32, width: f32, height: f32) -> bool {
        let had_menu = self.ctx_menu.take().is_some();
        let sb_w = 220.0;
        if button != 0x111 && px < sb_w {
            for (i, p) in MonitorPage::ALL.iter().enumerate() {
                let r = Rect::new(12.0, 54.0 + i as f32 * 88.0, sb_w - 24.0, 76.0);
                if r.contains(px, py) {
                    self.page = *p;
                    self.scroll_row = 0;
                    return true;
                }
            }
            return had_menu;
        }
        if self.page == MonitorPage::Processes {
            let top = self.theme.geometry.titlebar_height + 10.0;
            let cx = sb_w + 18.0;
            let cw = (width - cx - 18.0).max(240.0);
            let table_y = top + 40.0;
            let table_h = (height - table_y - 34.0).max(140.0);
            let row_h = 30.0;
            let visible_rows = ((table_h - 36.0) / row_h).floor().max(1.0) as usize;
            if px >= cx && px <= cx + cw && py >= table_y + 34.0 {
                let row_idx = ((py - table_y - 34.0) / row_h).floor() as usize;
                if row_idx < visible_rows {
                    let picked = self
                        .filtered_procs()
                        .get(self.scroll_row + row_idx)
                        .map(|p| (p.pid, p.name.clone()));
                    if let Some((pid, name)) = picked {
                        self.selected_pid = Some(pid);
                        self.status = format!("Selected {name} (PID {pid})");
                        if button == 0x111 {
                            self.ctx_menu = Some((px, py, pid));
                        }
                        return true;
                    }
                }
            }
        }
        had_menu
    }

    fn on_scroll(&mut self, delta_y: f64) {
        if delta_y > 0.0 {
            self.scroll_row = self.scroll_row.saturating_add(2);
        } else if delta_y < 0.0 {
            self.scroll_row = self.scroll_row.saturating_sub(2);
        }
    }

    fn on_shortcut_key(&mut self, sym: Keysym, _ctrl: bool) -> bool {
        if sym == Keysym::Escape && !self.proc_filter.is_empty() {
            self.proc_filter.clear();
            return true;
        }
        false
    }

    fn on_text_input(&mut self, input_id: &str, key: KeyInput) {
        if input_id != "proc_search" {
            return;
        }
        match key {
            KeyInput::Char(c) => self.proc_filter.push(c),
            KeyInput::Backspace => {
                self.proc_filter.pop();
            }
            KeyInput::Enter => {}
        }
        self.scroll_row = 0;
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("proc_search", ActionValue::Text(t)) => {
                self.proc_filter = t;
                self.scroll_row = 0;
            }
            ("refresh", ActionValue::Trigger) => {
                self.refresh();
                self.status = "Metrics updated".into();
            }
            ("end_task", ActionValue::Trigger) => {
                if let Some(pid) = self.selected_pid {
                    let name = self
                        .procs
                        .iter()
                        .find(|p| p.pid == pid)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| format!("PID {pid}"));
                    self.confirm_end_pid = Some((pid, name));
                }
            }
            ("proc_ctx", ActionValue::Index(idx)) => {
                if let Some((_, _, pid)) = self.ctx_menu.take() {
                    let proc_name = self
                        .procs
                        .iter()
                        .find(|p| p.pid == pid)
                        .map(|p| p.name.clone())
                        .unwrap_or_else(|| format!("PID {pid}"));
                    match idx {
                        0 => {
                            clipboard_set(&pid.to_string());
                            self.status = format!("Copied PID {pid}");
                        }
                        1 => {
                            clipboard_set(&proc_name);
                            self.status = format!("Copied name: {proc_name}");
                        }
                        3 => {
                            self.confirm_end_pid = Some((pid, proc_name));
                        }
                        _ => {}
                    }
                }
            }
            ("proc_ctx", ActionValue::Bool(false)) => {
                self.ctx_menu = None;
            }
            ("confirm_end_task", ActionValue::Bool(confirmed)) => {
                if let Some((pid, _)) = self.confirm_end_pid.take() {
                    if confirmed {
                        if terminate_process(pid) {
                            self.status = format!("Sent SIGTERM to PID {pid}");
                            self.selected_pid = None;
                            self.refresh();
                        } else {
                            self.status = format!("Cannot signal PID {pid}");
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_app(MonitorApp::sample(), 907, 600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_cpu_ratio() {
        let sample = "cpu  300 0 100 600 0 0 0 0 0 0\n";
        let ratio = parse_cpu_idle_ratio(sample).unwrap();
        assert!((ratio - 0.4).abs() < 0.01);
    }
}
