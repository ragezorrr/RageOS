//! Standalone file & directory Properties window (`--properties <path>`).

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};

use rage_sys::{
    desktop_apps::{
        apps_for_mime, default_app_id_for_mime, guess_mime_type, scan_applications,
        set_default_app_for_mime, DesktopEntry,
    },
    hash::sha256_file,
};
use rage_theme::RageTheme;
use rage_ui::{
    apply_theme_snapshot, clipboard_set, draw_squircle_icon, ActionValue, Canvas, FontCache,
    IconKind, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction, Widget, WidgetAction,
};

use crate::ops::{
    format_modified, format_permissions, format_size, has_exec_bit, icon_for_file,
    item_kind_label, measure_dir_stats, metadata_modified_secs, FileItem,
};

const PERM_BITS: [(&str, u32); 9] = [
    ("props_perm_ur", 0o400),
    ("props_perm_uw", 0o200),
    ("props_perm_ux", 0o100),
    ("props_perm_gr", 0o040),
    ("props_perm_gw", 0o020),
    ("props_perm_gx", 0o010),
    ("props_perm_or", 0o004),
    ("props_perm_ow", 0o002),
    ("props_perm_ox", 0o001),
];

pub(crate) struct PropertiesApp {
    pub(crate) theme: RageTheme,
    pub(crate) target: PathBuf,
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) size_lbl: String,
    pub(crate) modified_lbl: String,
    pub(crate) perm_lbl: String,
    pub(crate) mode_bits: u32,
    pub(crate) is_dir: bool,
    pub(crate) is_exec: bool,
    pub(crate) symlink_lbl: Option<String>,
    pub(crate) sha256_lbl: Option<String>,
    pub(crate) sha256_hash: Option<String>,
    pub(crate) mime_type: String,
    pub(crate) default_app_lbl: String,
    pub(crate) candidate_apps: Vec<DesktopEntry>,
    pub(crate) candidate_idx: usize,
    pub(crate) icon: IconKind,
    pub(crate) stats_cancel: Arc<AtomicBool>,
    pub(crate) stats_rx: Option<mpsc::Receiver<(usize, u64)>>,
    pub(crate) hash_rx: Option<mpsc::Receiver<Option<String>>>,
    pub(crate) chmod_rx: Option<mpsc::Receiver<Result<usize, String>>>,
    pub(crate) status: String,
}

impl PropertiesApp {
    pub(crate) fn new(target: PathBuf) -> Self {
        let mut app = Self {
            theme: RageTheme::default(),
            target,
            title: String::from("Properties"),
            name: String::new(),
            kind: String::new(),
            size_lbl: String::new(),
            modified_lbl: String::new(),
            perm_lbl: String::new(),
            mode_bits: 0,
            is_dir: false,
            is_exec: false,
            symlink_lbl: None,
            sha256_lbl: None,
            sha256_hash: None,
            mime_type: String::new(),
            default_app_lbl: String::new(),
            candidate_apps: Vec::new(),
            candidate_idx: 0,
            icon: IconKind::FileDoc,
            stats_cancel: Arc::new(AtomicBool::new(false)),
            stats_rx: None,
            hash_rx: None,
            chmod_rx: None,
            status: String::new(),
        };
        app.refresh();
        app
    }

    pub(crate) fn refresh(&mut self) {
        self.stats_cancel.store(true, Ordering::Relaxed);
        self.stats_cancel = Arc::new(AtomicBool::new(false));
        self.stats_rx = None;
        self.hash_rx = None;

        let lmeta = fs::symlink_metadata(&self.target).ok();
        let tmeta = fs::metadata(&self.target).ok();
        let name = self
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.target.display().to_string());
        let item = FileItem::from_path_meta(
            name.clone(),
            self.target.clone(),
            lmeta.as_ref(),
            tmeta.as_ref(),
        );
        let is_dir = item.is_dir;
        self.icon = icon_for_file(&item);
        self.is_dir = is_dir;
        self.is_exec = !is_dir && has_exec_bit(&self.target);
        self.symlink_lbl = item.symlink_target.as_ref().map(|t| {
            if item.is_broken_symlink {
                format!("{} (broken)", t.display())
            } else {
                t.display().to_string()
            }
        });
        self.title = format!("{name} — Properties");
        self.name = name;
        self.kind = item_kind_label(&item).to_string();

        let eff_meta = tmeta.as_ref().or(lmeta.as_ref());
        self.size_lbl = if is_dir {
            let cnt = fs::read_dir(&self.target).map(|rd| rd.count()).unwrap_or(0);
            let cancel = self.stats_cancel.clone();
            let dir = self.target.clone();
            let (tx, rx) = mpsc::channel();
            self.stats_rx = Some(rx);
            std::thread::spawn(move || {
                let stats = measure_dir_stats(&dir, &cancel);
                if !cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(stats);
                }
            });
            format!("{cnt} items (calculating size...)")
        } else {
            format_size(item.size_bytes)
        };
        self.modified_lbl = format_modified(metadata_modified_secs(eff_meta));
        let mode = eff_meta.map(|m| m.permissions().mode()).unwrap_or(0);
        self.mode_bits = mode & 0o7777;
        self.perm_lbl = format_permissions(mode);

        if !is_dir && tmeta.as_ref().is_some_and(|m| m.is_file()) {
            self.sha256_hash = None;
            self.sha256_lbl = Some("Calculating...".into());
            let cancel = self.stats_cancel.clone();
            let file_path = self.target.clone();
            let (tx, rx) = mpsc::channel();
            self.hash_rx = Some(rx);
            std::thread::spawn(move || {
                let res = sha256_file(&file_path, &cancel).ok().flatten();
                let _ = tx.send(res);
            });
        } else {
            self.sha256_hash = None;
            self.sha256_lbl = None;
        }

        self.mime_type = guess_mime_type(&self.target);
        let all_apps = scan_applications();
        let mut cands: Vec<DesktopEntry> = apps_for_mime(&all_apps, &self.mime_type)
            .into_iter()
            .cloned()
            .collect();
        for a in all_apps {
            if !cands.iter().any(|x| x.id == a.id) {
                cands.push(a);
            }
        }
        self.candidate_apps = cands;
        let def_id = default_app_id_for_mime(&self.mime_type);
        self.candidate_idx = def_id
            .as_deref()
            .and_then(|d| {
                let stem = d.strip_suffix(".desktop").unwrap_or(d);
                self.candidate_apps
                    .iter()
                    .position(|a| a.id.eq_ignore_ascii_case(stem))
            })
            .unwrap_or(0);
        self.default_app_lbl = def_id
            .and_then(|d| {
                let stem = d.strip_suffix(".desktop").unwrap_or(&d);
                self.candidate_apps
                    .iter()
                    .find(|a| a.id.eq_ignore_ascii_case(stem))
                    .map(|a| a.name.clone())
                    .or(Some(d))
            })
            .unwrap_or_else(|| "System Default".into());
    }

    fn toggle_perm_bit(&mut self, bit: u32, enabled: bool) {
        if let Ok(meta) = fs::metadata(&self.target) {
            let mut perms = meta.permissions();
            let mut mode = perms.mode();
            if enabled {
                mode |= bit;
            } else {
                mode &= !bit;
            }
            perms.set_mode(mode);
            match fs::set_permissions(&self.target, perms) {
                Ok(()) => {
                    self.mode_bits = mode & 0o7777;
                    self.perm_lbl = format_permissions(mode);
                    self.is_exec = !self.is_dir && (mode & 0o111) != 0;
                    self.status = format!("Permissions: {}", self.perm_lbl);
                }
                Err(e) => self.status = format!("Permission change failed: {e}"),
            }
        }
    }
}

fn apply_mode_recursive(dir: &Path, mode_bits: u32) -> Result<usize, String> {
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let rd = fs::read_dir(&cur).map_err(|e| e.to_string())?;
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let mut perms = meta.permissions();
            let mut target_mode = mode_bits;
            if meta.is_dir() {
                // Keep directory traversal bit matching read bit
                if target_mode & 0o400 != 0 {
                    target_mode |= 0o100;
                }
                if target_mode & 0o040 != 0 {
                    target_mode |= 0o010;
                }
                if target_mode & 0o004 != 0 {
                    target_mode |= 0o001;
                }
                stack.push(p.clone());
            }
            perms.set_mode((perms.mode() & !0o777) | (target_mode & 0o777));
            fs::set_permissions(&p, perms).map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    Ok(count)
}

impl RageApp for PropertiesApp {
    fn title(&self) -> &str {
        &self.title
    }

    fn app_id(&self) -> &str {
        "org.rageos.Files.Properties"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        apply_theme_snapshot(&mut self.theme, &snap);
    }

    fn has_pending_background(&self) -> bool {
        self.stats_rx.is_some() || self.hash_rx.is_some() || self.chmod_rx.is_some()
    }

    fn poll_background(&mut self) -> bool {
        let mut dirty = false;
        if let Some(ref rx) = self.stats_rx {
            match rx.try_recv() {
                Ok((items, bytes)) => {
                    self.stats_rx = None;
                    self.size_lbl = format!("{items} items, {}", format_size(bytes));
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.stats_rx = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(ref rx) = self.hash_rx {
            match rx.try_recv() {
                Ok(hash) => {
                    self.hash_rx = None;
                    self.sha256_lbl = Some(
                        hash.as_deref()
                            .map(|h| format!("{}…{}", &h[..12], &h[h.len() - 8..]))
                            .unwrap_or_else(|| "Unavailable".into()),
                    );
                    self.sha256_hash = hash;
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.hash_rx = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(ref rx) = self.chmod_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.chmod_rx = None;
                    self.status = match res {
                        Ok(n) => format!("Updated permissions on {n} subitems"),
                        Err(e) => format!("Recursive chmod failed: {e}"),
                    };
                    dirty = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.chmod_rx = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        dirty
    }

    fn allow_close(&self) -> bool {
        self.stats_cancel.store(true, Ordering::Relaxed);
        true
    }

    fn view(&mut self, ctx: &UiContext) -> Vec<Widget> {
        let top = ctx.titlebar_height + 10.0;
        let w = (ctx.width - 28.0).max(260.0);
        let accent = self.theme.palette().accent;
        let card_y = top + 58.0;

        let mut card_children = vec![
            Widget::Label {
                rect: Rect::new(28.0, card_y + 12.0, w - 28.0, 20.0),
                text: format!("Location: {}", self.target.display()),
                size: 12.5,
                secondary: false,
            },
            Widget::Label {
                rect: Rect::new(28.0, card_y + 38.0, w - 28.0, 20.0),
                text: format!("Modified: {}", self.modified_lbl),
                size: 12.5,
                secondary: true,
            },
        ];
        let mut cur_y = card_y + 64.0;
        if let Some(ref target_lbl) = self.symlink_lbl {
            card_children.push(Widget::Label {
                rect: Rect::new(28.0, cur_y, w - 28.0, 20.0),
                text: format!("Target: {target_lbl}"),
                size: 12.5,
                secondary: false,
            });
            cur_y += 26.0;
        }
        if let Some(ref hash_lbl) = self.sha256_lbl {
            card_children.push(Widget::Label {
                rect: Rect::new(28.0, cur_y, w - 120.0, 20.0),
                text: format!("SHA-256: {hash_lbl}"),
                size: 12.0,
                secondary: true,
            });
            if self.sha256_hash.is_some() {
                card_children.push(Widget::GlassButton {
                    rect: Rect::new(14.0 + w - 98.0, cur_y - 3.0, 84.0, 24.0),
                    id: "props_copy_sha".into(),
                    label: "Copy Hash".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                });
            }
            cur_y += 28.0;
        }
        if !self.is_dir {
            card_children.push(Widget::Label {
                rect: Rect::new(28.0, cur_y, w - 130.0, 20.0),
                text: format!("Default App ({}): {}", self.mime_type, self.default_app_lbl),
                size: 12.0,
                secondary: true,
            });
            if !self.candidate_apps.is_empty() {
                card_children.push(Widget::GlassButton {
                    rect: Rect::new(14.0 + w - 98.0, cur_y - 3.0, 84.0, 24.0),
                    id: "props_cycle_app".into(),
                    label: "Change…".into(),
                    tint: None,
                    icon: None,
                    destructive: false,
                    loading: false,
                });
            }
            cur_y += 28.0;
        }
        if !self.is_dir {
            card_children.push(Widget::Label {
                rect: Rect::new(28.0, cur_y + 2.0, w - 92.0, 22.0),
                text: "Allow executing file as program".into(),
                size: 12.5,
                secondary: false,
            });
            card_children.push(Widget::Toggle {
                rect: Rect::new(14.0 + w - 62.0, cur_y, 48.0, 24.0),
                id: "props_exec".into(),
                checked: self.is_exec,
            });
            cur_y += 30.0;
        }

        let card_h = (cur_y - card_y + 10.0).max(86.0);

        // Permissions rwx matrix card
        let perm_y = card_y + card_h + 10.0;
        let perm_h = if self.is_dir { 142.0 } else { 112.0 };
        let mut perm_children = vec![Widget::Label {
            rect: Rect::new(28.0, perm_y + 10.0, w - 28.0, 18.0),
            text: format!("Permissions: {}", self.perm_lbl),
            size: 12.5,
            secondary: false,
        }];
        let roles = [("Owner", 0), ("Group", 3), ("Others", 6)];
        let cols = ["R", "W", "X"];
        for (c_idx, col_lbl) in cols.iter().enumerate() {
            let cx = 136.0 + c_idx as f32 * 76.0;
            perm_children.push(Widget::Label {
                rect: Rect::new(cx + 16.0, perm_y + 30.0, 24.0, 16.0),
                text: (*col_lbl).into(),
                size: 11.5,
                secondary: true,
            });
        }
        for (r_idx, (role_lbl, base_idx)) in roles.iter().enumerate() {
            let ry = perm_y + 48.0 + r_idx as f32 * 22.0;
            perm_children.push(Widget::Label {
                rect: Rect::new(28.0, ry + 2.0, 86.0, 18.0),
                text: (*role_lbl).into(),
                size: 12.0,
                secondary: true,
            });
            for c_idx in 0..3 {
                let (id, bit) = PERM_BITS[base_idx + c_idx];
                let cx = 136.0 + c_idx as f32 * 76.0;
                perm_children.push(Widget::Toggle {
                    rect: Rect::new(cx, ry, 44.0, 20.0),
                    id: id.into(),
                    checked: (self.mode_bits & bit) != 0,
                });
            }
        }
        if self.is_dir {
            perm_children.push(Widget::GlassButton {
                rect: Rect::new(28.0, perm_y + 112.0, 152.0, 24.0),
                id: "props_apply_subitems".into(),
                label: "Apply to Subitems".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: self.chmod_rx.is_some(),
            });
        }

        let btn_y = (ctx.height - 44.0).max(perm_y + perm_h + 26.0);
        let mut widgets = vec![
            Widget::Label {
                rect: Rect::new(74.0, top + 6.0, (ctx.width - 92.0).max(160.0), 22.0),
                text: self.name.clone(),
                size: 15.5,
                secondary: false,
            },
            Widget::Label {
                rect: Rect::new(74.0, top + 28.0, (ctx.width - 92.0).max(160.0), 18.0),
                text: format!("{}   •   {}", self.kind, self.size_lbl),
                size: 12.5,
                secondary: true,
            },
            Widget::Card {
                rect: Rect::new(14.0, card_y, w, card_h),
                children: card_children,
            },
            Widget::Card {
                rect: Rect::new(14.0, perm_y, w, perm_h),
                children: perm_children,
            },
            Widget::GlassButton {
                rect: Rect::new(14.0, btn_y, 102.0, 30.0),
                id: "props_copy_path".into(),
                label: "Copy Path".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(124.0, btn_y, 118.0, 30.0),
                id: "props_open_parent".into(),
                label: "Show in Files".into(),
                tint: None,
                icon: None,
                destructive: false,
                loading: false,
            },
            Widget::GlassButton {
                rect: Rect::new(ctx.width - 98.0, btn_y, 84.0, 30.0),
                id: "props_refresh".into(),
                label: "Refresh".into(),
                tint: Some(accent),
                icon: None,
                destructive: false,
                loading: false,
            },
        ];
        if !self.status.is_empty() {
            widgets.push(Widget::Label {
                rect: Rect::new(16.0, perm_y + perm_h + 6.0, w, 18.0),
                text: self.status.clone(),
                size: 12.0,
                secondary: true,
            });
        }
        widgets
    }

    fn paint_overlay(
        &mut self,
        canvas: &mut Canvas<'_>,
        _fonts: &mut FontCache,
        _ui: &UiInteraction,
        _width: f32,
        _height: f32,
    ) {
        let top = self.theme.geometry.titlebar_height + 14.0;
        draw_squircle_icon(canvas, Rect::new(18.0, top, 44.0, 44.0), self.icon);
    }

    fn on_action(&mut self, action: WidgetAction) {
        match (action.id.as_str(), action.value) {
            ("props_exec", ActionValue::Bool(exec)) => {
                self.toggle_perm_bit(0o111, exec);
            }
            (id, ActionValue::Bool(checked)) => {
                if let Some((_, bit)) = PERM_BITS.iter().find(|(pid, _)| *pid == id) {
                    self.toggle_perm_bit(*bit, checked);
                }
            }
            ("props_apply_subitems", ActionValue::Trigger) => {
                if self.is_dir && self.chmod_rx.is_none() {
                    let dir = self.target.clone();
                    let bits = self.mode_bits;
                    let (tx, rx) = mpsc::channel();
                    self.chmod_rx = Some(rx);
                    self.status = "Applying permissions recursively...".into();
                    std::thread::spawn(move || {
                        let res = apply_mode_recursive(&dir, bits);
                        let _ = tx.send(res);
                    });
                }
            }
            ("props_copy_sha", ActionValue::Trigger) => {
                if let Some(ref h) = self.sha256_hash {
                    clipboard_set(h);
                    self.status = "SHA-256 copied to clipboard".into();
                }
            }
            ("props_cycle_app", ActionValue::Trigger) => {
                if !self.candidate_apps.is_empty() {
                    self.candidate_idx = (self.candidate_idx + 1) % self.candidate_apps.len();
                    let chosen = self.candidate_apps[self.candidate_idx].clone();
                    let desktop_id = chosen
                        .desktop_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&chosen.id);
                    match set_default_app_for_mime(&self.mime_type, desktop_id) {
                        Ok(()) => {
                            self.default_app_lbl = chosen.name.clone();
                            self.status = format!("Default set to {}", chosen.name);
                        }
                        Err(e) => self.status = format!("Failed to update default: {e}"),
                    }
                }
            }
            ("props_copy_path", ActionValue::Trigger) => {
                let s = self.target.display().to_string();
                clipboard_set(&s);
                self.status = "Path copied to clipboard".into();
            }
            ("props_open_parent", ActionValue::Trigger) => {
                let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rage-files"));
                let _ = Command::new(exe).arg(&self.target).spawn();
            }
            ("props_refresh", ActionValue::Trigger) => {
                self.refresh();
                self.status = "Updated".into();
            }
            _ => {}
        }
    }
}
