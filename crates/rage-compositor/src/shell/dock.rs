//! Dock geometry, pinned-app persistence, magnification, running indicators, and launch bounce animations.

use std::{path::PathBuf, time::Instant};

use rage_theme::RageTheme;
use rage_ui::{IconKind, Rect};

use super::{ActiveOverlay, DockAction, DockSlot, ShellLayout, ShellState};
use crate::shell_ui::compute_dock_mag_layout;

impl ShellState {
    pub fn dock_is_hidden(&self) -> bool {
        self.dock_auto_hide && self.dock_hide_offset >= (self.layout.dock.size.h as f32 + 18.0)
    }


    pub(super) fn compute_bounce_lifts(&self) -> Vec<f32> {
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


    pub(super) fn dock_slot_at(&self, theme: &RageTheme, px: f32, py: f32) -> Option<(usize, &DockSlot)> {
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

pub(super) fn default_pinned_apps() -> Vec<String> {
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

pub(super) fn curated_dock_meta(id: &str) -> Option<(&'static str, IconKind)> {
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

pub(super) fn dock_app_matches(a: &str, b: &str) -> bool {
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

pub(super) fn load_pinned_apps() -> Vec<String> {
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

pub(super) fn save_pinned_apps(apps: &[String]) {
    if cfg!(test) {
        return;
    }
    let Some(path) = dock_config_path() else {
        return;
    };
    let serialized = serialize_pinned_apps(apps);
    std::thread::spawn(move || {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, serialized);
    });
}

pub(super) fn dock_slot_key(slot: &DockSlot) -> Option<String> {
    match &slot.action {
        DockAction::ToggleLauncher => Some("launcher".into()),
        DockAction::LaunchOrFocus { app_id, .. } => Some(app_id.clone()),
        DockAction::OpenTrash => Some("trash".into()),
        DockAction::Divider => None,
    }
}


