//! Native 9-step RageOS graphical system installer (`rage-installer`).

mod assets;
mod backend;
mod i18n;
mod partitioning;
mod timezones;
mod ui;
mod validation;

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use rage_sys::system_info::trigger_system_reboot;
use rage_theme::{Color, RageTheme, ThemeMode};
use rage_ui::{
    apply_theme_snapshot, clipboard_get, draw_glyph_icon, run_app, Canvas, Easing, FontCache,
    IconKind, KeyInput, Keysym, RageApp, Rect, ThemeSnapshot, UiContext, UiInteraction, Widget,
    WidgetAction, WindowOp,
};

use crate::{
    assets::{discover_account_pictures, AssetCache},
    backend::{
        spawn_install, InstallEvent, InstallOptions, INSTALL_LOG_PATH, STAGE_BOOTLOADER,
        STAGE_CONFIGURE, STAGE_COPY, STAGE_FINISH, STAGE_PREPARE,
    },
    i18n::{fmt, installer_language_for, session_language, tr, LANGUAGES},
    partitioning::{
        available_file_systems, can_keep_mount, format_size, list_disks, mount_point_name,
        read_disk_layout, DiskInfo, DiskLayout, ExistingPartition, PartitionPlan, PlannedPartition,
        GB, MIB, MINIMUM_ROOT_SIZE, MOUNT_BIOS_BOOT, MOUNT_POINTS, MOUNT_SWAP,
    },
    timezones::{city_begins_with, current_time_zone, load_time_zones, matches_time_zone, TimeZone},
    ui::*,
    validation::{
        is_system_account, is_valid_host_name, is_valid_user_name, suggested_host_name,
        suggested_user_name,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Language = 0,
    Welcome = 1,
    Disk = 2,
    Partition = 3,
    Account = 4,
    TimeZone = 5,
    Summary = 6,
    Progress = 7,
    Result = 8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusField {
    None,
    FullName,
    UserName,
    HostName,
    Password,
    ConfirmPassword,
    TzSearch,
    ModalSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollKind {
    Language,
    DiskList,
    PartitionList,
    TimeZoneList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PartitionEntry {
    /// `None` for free space, `Some(index)` into `PartitionPlan::partitions()`.
    partition: Option<usize>,
    start: u64,
    size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorMode {
    Add,
    EditNew,
    EditExisting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenCombo {
    None,
    UseAs,
    FileSystem,
}

#[derive(Debug, Clone)]
struct PartitionEditorState {
    mode: EditorMode,
    title: String,
    entry_start: u64,
    partition_idx: Option<usize>,
    maximum_size: u64,
    size_text: String,
    size_edited: bool,
    uses: Vec<String>,
    use_idx: usize,
    fs_types: Vec<String>,
    fs_idx: usize,
    format: bool,
    format_enabled: bool,
    fs_enabled: bool,
    existing_fs_type: String,
    initial_fs_type: String,
    open_combo: OpenCombo,
}

#[derive(Debug, Clone)]
enum ActiveModal {
    None,
    ConfirmNewTable,
    PartitionEditor(PartitionEditorState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitTarget {
    FooterPrimary,
    FooterBack,
    FooterOther,
    LanguageRow(usize),
    DiskItem(usize),
    PartitionBarSegment(usize),
    PartitionRow(usize),
    PartActionNewTable,
    PartActionAdd,
    PartActionEdit,
    PartActionDelete,
    AvatarButton,
    AvatarChoice(usize),
    AccountField(FocusField),
    TzSearchField,
    TzSearchClear,
    TzRow(usize),
    ModalBackdrop,
    ModalCancel,
    ModalAccept,
    ModalSizeField,
    ModalUseCombo,
    ModalUseItem(usize),
    ModalFsCombo,
    ModalFsItem(usize),
    ModalFormatCheck,
}

struct PageTransition {
    from: Step,
    direction: f32,
    started: Instant,
}

struct InstallerApp {
    theme: RageTheme,
    assets: AssetCache,
    uefi: bool,
    demo_mode: bool,

    step: Step,
    transition: Option<PageTransition>,
    manual: bool,

    // Step 1: Language
    lang_idx: usize,
    lang_scroll: f32,
    lang_scrolled_init: bool,

    // Step 3: Disk
    disks: Vec<DiskInfo>,
    disk_selected: Option<usize>,
    disk_error: Option<String>,
    disk_scroll: f32,

    // Step 4: Partition
    file_systems: Vec<String>,
    plan: PartitionPlan,
    part_entries: Vec<PartitionEntry>,
    part_selected: Option<usize>,
    part_error: Option<String>,
    part_scroll: f32,
    modal: ActiveModal,

    // Step 5: Account
    avatars: Vec<PathBuf>,
    avatar_idx: Option<usize>,
    avatar_picker_open: bool,
    full_name: String,
    user_name: String,
    host_name: String,
    password: String,
    confirm_password: String,
    user_name_edited: bool,
    host_name_edited: bool,

    // Step 6: TimeZone
    zones: Vec<TimeZone>,
    zone_selected: Option<usize>,
    tz_query: String,
    tz_shown: Vec<usize>,
    tz_scroll: f32,

    // Step 8 & 9: Progress / Result
    progress_stage: String,
    progress_fraction: f32,
    install_rx: Option<mpsc::Receiver<InstallEvent>>,
    succeeded: bool,
    install_error: String,

    // Interaction state
    focused: FocusField,
    pressed: Option<HitTarget>,
    hits: Vec<(HitTarget, Rect)>,
    scroll_target: Option<(ScrollKind, Rect, f32)>,
    pending_window_op: Option<WindowOp>,
}

impl InstallerApp {
    fn new(preview_step: Option<&str>, force_dark: bool, force_lang: Option<&str>) -> Self {
        let mut theme = RageTheme::default();
        if force_dark {
            theme.mode = ThemeMode::Dark;
        }
        let uefi = Path::new("/sys/firmware/efi").exists();
        let lang_code = force_lang
            .map(str::to_string)
            .unwrap_or_else(session_language);
        let lang_idx = installer_language_for(&lang_code);

        let avatars = discover_account_pictures();
        let avatar_idx = if avatars.is_empty() {
            None
        } else if preview_step.is_some() {
            Some(0)
        } else {
            let seed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as usize)
                .unwrap_or(0);
            Some(seed % avatars.len())
        };

        let zones = load_time_zones("/usr/share/zoneinfo");
        let cur_tz = current_time_zone("/etc/localtime");
        let zone_selected = zones
            .iter()
            .position(|z| z.id == cur_tz)
            .or(if zones.is_empty() { None } else { Some(0) });
        let tz_shown: Vec<usize> = (0..zones.len()).collect();

        let mut app = Self {
            theme,
            assets: AssetCache::default(),
            uefi,
            demo_mode: preview_step.is_some(),
            step: Step::Language,
            transition: None,
            manual: false,
            lang_idx,
            lang_scroll: 0.0,
            lang_scrolled_init: false,
            disks: Vec::new(),
            disk_selected: None,
            disk_error: None,
            disk_scroll: 0.0,
            file_systems: available_file_systems(),
            plan: PartitionPlan::default(),
            part_entries: Vec::new(),
            part_selected: None,
            part_error: None,
            part_scroll: 0.0,
            modal: ActiveModal::None,
            avatars,
            avatar_idx,
            avatar_picker_open: false,
            full_name: String::new(),
            user_name: String::new(),
            host_name: String::new(),
            password: String::new(),
            confirm_password: String::new(),
            user_name_edited: false,
            host_name_edited: false,
            zones,
            zone_selected,
            tz_query: String::new(),
            tz_shown,
            tz_scroll: 0.0,
            progress_stage: STAGE_PREPARE.into(),
            progress_fraction: 0.0,
            install_rx: None,
            succeeded: false,
            install_error: String::new(),
            focused: FocusField::None,
            pressed: None,
            hits: Vec::new(),
            scroll_target: None,
            pending_window_op: None,
        };

        if let Some(step_name) = preview_step {
            app.apply_preview_state(step_name);
        }
        app
    }

    fn apply_preview_state(&mut self, name: &str) {
        let sample_disks = vec![
            DiskInfo {
                path: "/dev/nvme0n1".into(),
                model: "Samsung SSD 980 PRO".into(),
                size: 512_110_190_592,
                removable: false,
            },
            DiskInfo {
                path: "/dev/sda".into(),
                model: "SanDisk Ultra USB".into(),
                size: 64_000_000_000,
                removable: true,
            },
            DiskInfo {
                path: "/dev/sdb".into(),
                model: "Tiny Flash".into(),
                size: 8_000_000_000,
                removable: true,
            },
        ];
        self.set_disks(sample_disks, Some("/dev/nvme0n1"));
        self.full_name = "Alex Rivera".into();
        self.user_name = "alex".into();
        self.host_name = "alex-pc".into();
        self.password = "password123".into();
        self.confirm_password = "password123".into();
        self.user_name_edited = true;
        self.host_name_edited = true;

        let sample_layout = DiskLayout {
            disk: "/dev/nvme0n1".into(),
            size: 512_110_190_592,
            sector_size: 512,
            table: "gpt".into(),
            partitions: vec![
                ExistingPartition {
                    number: 1,
                    path: "/dev/nvme0n1p1".into(),
                    start: MIB,
                    size: 536_870_912,
                    part_type: "c12a7328-f81f-11d2-ba4b-00a0c93ec93b".into(),
                    fs_type: "vfat".into(),
                    label: "EFI".into(),
                },
                ExistingPartition {
                    number: 2,
                    path: "/dev/nvme0n1p2".into(),
                    start: 513 * MIB,
                    size: 256_000_000_000,
                    part_type: "0fc63daf-8483-4772-8e79-3d69d8477de4".into(),
                    fs_type: "ext4".into(),
                    label: "System".into(),
                },
                ExistingPartition {
                    number: 3,
                    path: "/dev/nvme0n1p3".into(),
                    start: 513 * MIB + 256_000_000_000,
                    size: 160_000_000_000,
                    part_type: "0fc63daf-8483-4772-8e79-3d69d8477de4".into(),
                    fs_type: "ext4".into(),
                    label: "Home".into(),
                },
            ],
        };
        self.plan = PartitionPlan::new(sample_layout);
        self.plan.assign(0, "/boot/efi".into(), false, "vfat".into());
        self.plan.assign(1, "/".into(), true, "ext4".into());
        self.plan.assign(2, "/home".into(), false, "ext4".into());
        self.rebuild_partition_entries();
        self.part_selected = Some(1);

        match name {
            "language" => self.step = Step::Language,
            "welcome" => self.step = Step::Welcome,
            "disk" => self.step = Step::Disk,
            "partition" => {
                self.manual = true;
                self.step = Step::Partition;
            }
            "partition-edit" => {
                self.manual = true;
                self.step = Step::Partition;
                self.open_edit_partition_modal();
            }
            "account" => {
                self.step = Step::Account;
                self.focused = FocusField::FullName;
            }
            "account-avatar" => {
                self.step = Step::Account;
                self.avatar_picker_open = true;
            }
            "timezone" => {
                self.step = Step::TimeZone;
                self.scroll_tz_to_selection();
            }
            "summary" => self.step = Step::Summary,
            "summary-manual" => {
                self.manual = true;
                self.step = Step::Summary;
            }
            "progress" => {
                self.step = Step::Progress;
                self.progress_stage = STAGE_COPY.into();
                self.progress_fraction = 0.46;
            }
            "result-ok" => {
                self.step = Step::Result;
                self.succeeded = true;
            }
            "result-err" => {
                self.step = Step::Result;
                self.succeeded = false;
                self.install_error =
                    "pacstrap failed with exit code 1:\nerror: failed retrieving file 'core.db' from mirror\nerror: target not found: linux"
                        .into();
            }
            _ => self.step = Step::Language,
        }
    }

    fn lang(&self) -> &'static str {
        LANGUAGES[self.lang_idx].code
    }

    fn selected_disk(&self) -> Option<&DiskInfo> {
        self.disk_selected.and_then(|i| self.disks.get(i))
    }

    fn selected_zone(&self) -> Option<&TimeZone> {
        self.zone_selected.and_then(|i| self.zones.get(i))
    }

    fn selected_avatar(&self) -> Option<&Path> {
        self.avatar_idx
            .and_then(|i| self.avatars.get(i))
            .map(PathBuf::as_path)
    }

    fn set_disks(&mut self, disks: Vec<DiskInfo>, preferred: Option<&str>) {
        self.disks = disks;
        self.disk_error = None;
        self.disk_scroll = 0.0;

        let mut usable = None;
        let mut usable_count = 0usize;
        let mut kept = None;
        for (i, d) in self.disks.iter().enumerate() {
            if !d.is_usable() {
                continue;
            }
            if preferred.is_some_and(|p| p == d.path) {
                kept = Some(i);
            }
            if !d.removable {
                usable = Some(i);
                usable_count += 1;
            }
        }
        self.disk_selected = kept.or(if usable_count == 1 { usable } else { None });
    }

    fn load_disks(&mut self) {
        if self.demo_mode {
            return;
        }
        let preferred = self.selected_disk().map(|d| d.path.clone());
        let disks = list_disks();
        self.set_disks(disks, preferred.as_deref());
    }

    fn load_partition_layout(&mut self) {
        if self.demo_mode {
            self.rebuild_partition_entries();
            return;
        }
        let Some(disk_path) = self.selected_disk().map(|d| d.path.clone()) else {
            return;
        };
        self.file_systems = available_file_systems();
        self.part_scroll = 0.0;
        self.part_selected = None;
        self.modal = ActiveModal::None;
        match read_disk_layout(&disk_path) {
            Ok(layout) => {
                self.part_error = None;
                self.plan = PartitionPlan::new(layout);
                self.rebuild_partition_entries();
            }
            Err(err) => {
                self.part_error = Some(err);
                self.plan = PartitionPlan::default();
                self.part_entries.clear();
            }
        }
    }

    fn rebuild_partition_entries(&mut self) {
        self.part_entries.clear();
        let free = self.plan.free_regions();
        let parts = self.plan.partitions();
        let mut next = 0usize;
        for i in 0..=parts.len() {
            let before = if i < parts.len() {
                parts[i].start
            } else {
                u64::MAX
            };
            while next < free.len() && free[next].start < before {
                self.part_entries.push(PartitionEntry {
                    partition: None,
                    start: free[next].start,
                    size: free[next].size,
                });
                next += 1;
            }
            if i < parts.len() {
                self.part_entries.push(PartitionEntry {
                    partition: Some(i),
                    start: parts[i].start,
                    size: parts[i].size,
                });
            }
        }
        if let Some(sel) = self.part_selected {
            if self.part_entries.is_empty() {
                self.part_selected = None;
            } else if sel >= self.part_entries.len() {
                self.part_selected = Some(self.part_entries.len() - 1);
            }
        }
    }

    fn account_problem(&self) -> String {
        let lang = self.lang();
        if !self.user_name.is_empty() && !is_valid_user_name(&self.user_name) {
            return tr(
                lang,
                "A user name starts with a lower-case letter and uses only a–z, 0–9, “-” and “_”.",
            )
            .to_string();
        }
        if !self.user_name.is_empty() && is_system_account(&self.user_name) {
            return fmt(
                tr(
                    lang,
                    "“{name}” is taken by the system. Choose another user name.",
                ),
                &[("name", &self.user_name)],
            );
        }
        if !self.host_name.is_empty() && !is_valid_host_name(&self.host_name) {
            return tr(
                lang,
                "A computer name uses only letters, digits and hyphens, and does not start or end with a hyphen.",
            )
            .to_string();
        }
        if !self.password.is_empty() && self.password.chars().count() < 6 {
            return "Password must be at least 6 characters long.".to_string();
        }
        if !self.confirm_password.is_empty()
            && self.confirm_password != self.password
            && !self.password.starts_with(&self.confirm_password)
        {
            return tr(lang, "The passwords do not match.").to_string();
        }
        String::new()
    }

    fn account_is_complete(&self) -> bool {
        !self.full_name.trim().is_empty()
            && !self.user_name.is_empty()
            && !self.host_name.is_empty()
            && self.password.chars().count() >= 6
            && self.password == self.confirm_password
            && self.account_problem().is_empty()
    }

    fn partition_is_complete(&self) -> bool {
        self.part_error.is_none()
            && !self.plan.layout().disk.is_empty()
            && self.plan.problem(self.uefi, self.lang()).is_empty()
    }

    fn summary_erases(&self) -> bool {
        !self.manual || self.plan.has_new_table() || !self.plan.erased_partitions().is_empty()
    }

    fn summary_warning_text(&self) -> (String, bool) {
        let lang = self.lang();
        let disk_name = self
            .selected_disk()
            .map(|d| d.display_name().to_string())
            .unwrap_or_default();
        if !self.manual {
            return (
                fmt(
                    tr(
                        lang,
                        "Everything on {disk} will be erased. This cannot be undone.",
                    ),
                    &[("disk", &disk_name)],
                ),
                true,
            );
        }
        if self.plan.has_new_table() {
            return (
                fmt(
                    tr(
                        lang,
                        "Every partition on {disk} will be deleted. This cannot be undone.",
                    ),
                    &[("disk", &disk_name)],
                ),
                true,
            );
        }
        let erased = self.plan.erased_partitions();
        if !erased.is_empty() {
            let joined = erased.join(", ");
            return (
                fmt(
                    tr(
                        lang,
                        "Everything on {partitions} will be erased. This cannot be undone.",
                    ),
                    &[("partitions", &joined)],
                ),
                true,
            );
        }
        (tr(lang, "No existing partition is erased.").to_string(), false)
    }

    fn filter_timezones(&mut self) {
        self.tz_shown.clear();
        for (i, z) in self.zones.iter().enumerate() {
            if matches_time_zone(z, &self.tz_query) {
                self.tz_shown.push(i);
            }
        }
        let q = self.tz_query.clone();
        let mut prefix = Vec::new();
        let mut rest = Vec::new();
        for idx in self.tz_shown.drain(..) {
            if city_begins_with(&self.zones[idx], &q) {
                prefix.push(idx);
            } else {
                rest.push(idx);
            }
        }
        prefix.extend(rest);
        self.tz_shown = prefix;
        self.tz_scroll = 0.0;
    }

    fn scroll_tz_to_selection(&mut self) {
        let Some(sel) = self.zone_selected else {
            return;
        };
        if let Some(pos) = self.tz_shown.iter().position(|&i| i == sel) {
            let row = pos.saturating_sub(1) as f32;
            let visible = (self.tz_shown.len() as f32).clamp(1.0, TALL_ROWS_SHOWN);
            let max_s = ((self.tz_shown.len() as f32 - visible) * CHOICE_TALL_HEIGHT).max(0.0);
            self.tz_scroll = (row * CHOICE_TALL_HEIGHT).clamp(0.0, max_s);
        }
    }

    fn go(&mut self, next: Step) {
        if next == self.step {
            return;
        }
        let direction = if (next as i32) > (self.step as i32) {
            1.0
        } else {
            -1.0
        };
        self.transition = Some(PageTransition {
            from: self.step,
            direction,
            started: Instant::now(),
        });
        self.step = next;
        self.avatar_picker_open = false;
        self.modal = ActiveModal::None;
        self.pressed = None;
        self.focused = match next {
            Step::Account => FocusField::FullName,
            _ => FocusField::None,
        };
        match next {
            Step::Disk => self.load_disks(),
            Step::Partition => self.load_partition_layout(),
            Step::TimeZone => self.scroll_tz_to_selection(),
            _ => {}
        }
    }

    fn primary_enabled(&self) -> bool {
        match self.step {
            Step::Disk => self.selected_disk().is_some(),
            Step::Partition => self.partition_is_complete(),
            Step::Account => self.account_is_complete(),
            Step::TimeZone => self.selected_zone().is_some(),
            Step::Progress => false,
            _ => true,
        }
    }

    fn primary_clicked(&mut self) {
        if !self.primary_enabled() {
            return;
        }
        match self.step {
            Step::Language => self.go(Step::Welcome),
            Step::Welcome => self.go(Step::Disk),
            Step::Disk => {
                self.manual = false;
                self.go(Step::Account);
            }
            Step::Partition => self.go(Step::Account),
            Step::Account => self.go(Step::TimeZone),
            Step::TimeZone => self.go(Step::Summary),
            Step::Summary => self.start_install(),
            Step::Progress => {}
            Step::Result => {
                if self.succeeded {
                    trigger_system_reboot();
                } else {
                    self.go(Step::Summary);
                }
            }
        }
    }

    fn back_clicked(&mut self) {
        match self.step {
            Step::Language | Step::Progress | Step::Result => {}
            Step::Welcome => self.go(Step::Language),
            Step::Disk => self.go(Step::Welcome),
            Step::Partition => self.go(Step::Disk),
            Step::Account => self.go(if self.manual {
                Step::Partition
            } else {
                Step::Disk
            }),
            Step::TimeZone => self.go(Step::Account),
            Step::Summary => self.go(Step::TimeZone),
        }
    }

    fn other_clicked(&mut self) {
        match self.step {
            Step::Welcome | Step::Result => {
                self.pending_window_op = Some(WindowOp::Close);
            }
            Step::Disk if self.selected_disk().is_some() => {
                self.manual = true;
                self.go(Step::Partition);
            }
            _ => {}
        }
    }

    fn start_install(&mut self) {
        let Some(disk) = self.selected_disk().cloned() else {
            return;
        };
        let Some(zone) = self.selected_zone().cloned() else {
            return;
        };
        let plan = if self.manual {
            self.plan.clone()
        } else {
            let layout = read_disk_layout(&disk.path).unwrap_or_else(|_| DiskLayout {
                disk: disk.path.clone(),
                size: disk.size,
                sector_size: 512,
                table: String::new(),
                partitions: Vec::new(),
            });
            PartitionPlan::erase_disk(layout, self.uefi)
        };

        let opts = InstallOptions {
            disk: disk.path,
            plan,
            full_name: self.full_name.trim().to_string(),
            user_name: self.user_name.clone(),
            password: self.password.clone(),
            root_password: None,
            host_name: self.host_name.clone(),
            time_zone: zone.id,
            locale: LANGUAGES[self.lang_idx].locale.to_string(),
            picture_path: self.selected_avatar().map(Path::to_path_buf),
            uefi: self.uefi,
        };

        self.progress_stage = STAGE_PREPARE.into();
        self.progress_fraction = 0.0;
        self.install_error.clear();
        self.succeeded = false;
        self.go(Step::Progress);
        self.install_rx = Some(spawn_install(opts));
    }

    fn poll_install(&mut self) {
        let Some(rx) = &self.install_rx else {
            return;
        };
        let mut done: Option<Result<(), String>> = None;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                InstallEvent::Progress { stage, fraction } => {
                    self.progress_stage = stage;
                    self.progress_fraction = fraction;
                }
                InstallEvent::Finished(res) => {
                    done = Some(res);
                }
            }
        }
        if let Some(res) = done {
            self.install_rx = None;
            match res {
                Ok(()) => {
                    self.succeeded = true;
                    self.install_error.clear();
                }
                Err(err) => {
                    self.succeeded = false;
                    self.install_error = err;
                }
            }
            self.go(Step::Result);
        }
    }

    // --- Partition Editor Modals ---

    fn build_editor_uses(&self) -> Vec<String> {
        let gpt = self.plan.table() == "gpt";
        let mut uses = vec![String::new()];
        for &mp in MOUNT_POINTS {
            if mp == MOUNT_BIOS_BOOT && (self.uefi || !gpt) {
                continue;
            }
            uses.push(mp.to_string());
        }
        uses
    }

    fn refresh_editor_filesystems(ed: &mut PartitionEditorState, available: &[String]) {
        let current = ed
            .uses
            .get(ed.use_idx)
            .cloned()
            .unwrap_or_default();
        let can_keep = can_keep_mount(&current);
        if ed.mode == EditorMode::EditExisting {
            if current.is_empty() {
                ed.format = false;
            } else if !can_keep {
                ed.format = true;
            }
            ed.format_enabled = can_keep;
        }
        if ed.mode == EditorMode::Add && !ed.size_edited && current == "/boot/efi" {
            ed.size_text = "0.5".into();
            ed.size_edited = true;
        }
        if current == MOUNT_BIOS_BOOT {
            ed.size_text = "0.001".into();
        }
        let will_format = ed.mode != EditorMode::EditExisting || ed.format;
        ed.fs_types.clear();
        if !will_format || current.is_empty() || current == MOUNT_BIOS_BOOT {
            let shown = if !will_format && !current.is_empty() {
                ed.existing_fs_type.clone()
            } else {
                String::new()
            };
            ed.fs_types.push(shown);
            ed.fs_idx = 0;
            ed.fs_enabled = false;
            return;
        }
        for fs in available {
            let fits = match current.as_str() {
                "/boot/efi" => fs == "vfat",
                MOUNT_SWAP => fs == "swap",
                _ => matches!(fs.as_str(), "ext4" | "btrfs" | "xfs"),
            };
            if fits {
                ed.fs_types.push(fs.clone());
            }
        }
        ed.fs_enabled = ed.fs_types.len() > 1;
        ed.fs_idx = ed
            .fs_types
            .iter()
            .position(|t| t == &ed.initial_fs_type)
            .unwrap_or(0);
    }

    fn open_add_partition_modal(&mut self) {
        let Some(sel) = self.part_selected else {
            return;
        };
        let Some(&entry) = self.part_entries.get(sel) else {
            return;
        };
        if entry.partition.is_some() {
            return;
        }
        let uses = self.build_editor_uses();
        let has_root = self.plan.partitions().iter().any(|p| p.mount_point == "/");
        let default_use = if has_root { "" } else { "/" };
        let use_idx = uses.iter().position(|u| u == default_use).unwrap_or(0);
        let gb_tenths = ((entry.size as f64 / GB as f64) * 10.0).floor() / 10.0;
        let mut ed = PartitionEditorState {
            mode: EditorMode::Add,
            title: tr(self.lang(), "Add Partition").to_string(),
            entry_start: entry.start,
            partition_idx: None,
            maximum_size: entry.size,
            size_text: format!("{gb_tenths:.1}"),
            size_edited: false,
            uses,
            use_idx,
            fs_types: Vec::new(),
            fs_idx: 0,
            format: true,
            format_enabled: false,
            fs_enabled: true,
            existing_fs_type: String::new(),
            initial_fs_type: "ext4".into(),
            open_combo: OpenCombo::None,
        };
        Self::refresh_editor_filesystems(&mut ed, &self.file_systems);
        self.modal = ActiveModal::PartitionEditor(ed);
        self.focused = FocusField::ModalSize;
    }

    fn open_edit_partition_modal(&mut self) {
        let Some(sel) = self.part_selected else {
            return;
        };
        let Some(&entry) = self.part_entries.get(sel) else {
            return;
        };
        let Some(pidx) = entry.partition else {
            return;
        };
        let Some(part) = self.plan.partitions().get(pidx).cloned() else {
            return;
        };
        let uses = self.build_editor_uses();
        let use_idx = uses
            .iter()
            .position(|u| u == &part.mount_point)
            .unwrap_or(0);
        let mode = if part.is_new() {
            EditorMode::EditNew
        } else {
            EditorMode::EditExisting
        };
        let title = if part.is_new() {
            tr(self.lang(), "New Partition").to_string()
        } else {
            part.path.clone()
        };
        let mut ed = PartitionEditorState {
            mode,
            title,
            entry_start: part.start,
            partition_idx: Some(pidx),
            maximum_size: part.size,
            size_text: String::new(),
            size_edited: false,
            uses,
            use_idx,
            fs_types: Vec::new(),
            fs_idx: 0,
            format: part.format || part.is_new(),
            format_enabled: false,
            fs_enabled: false,
            existing_fs_type: part.existing_fs_type.clone(),
            initial_fs_type: if part.format {
                part.fs_type.clone()
            } else {
                "ext4".into()
            },
            open_combo: OpenCombo::None,
        };
        Self::refresh_editor_filesystems(&mut ed, &self.file_systems);
        self.modal = ActiveModal::PartitionEditor(ed);
        self.focused = FocusField::None;
    }

    fn accept_modal(&mut self) {
        let modal = std::mem::replace(&mut self.modal, ActiveModal::None);
        self.focused = FocusField::None;
        match modal {
            ActiveModal::None => {}
            ActiveModal::ConfirmNewTable => {
                self.plan.clear_table();
                self.part_selected = Some(0);
                self.rebuild_partition_entries();
            }
            ActiveModal::PartitionEditor(ed) => {
                let use_mp = ed.uses.get(ed.use_idx).cloned().unwrap_or_default();
                let fs_type = ed.fs_types.get(ed.fs_idx).cloned().unwrap_or_default();
                let format = ed.mode != EditorMode::EditExisting || ed.format;
                match ed.mode {
                    EditorMode::Add => {
                        let size = if use_mp == MOUNT_BIOS_BOOT {
                            MIB
                        } else if !ed.size_edited {
                            ed.maximum_size
                        } else {
                            ed.size_text
                                .parse::<f64>()
                                .map(|gb| ((gb * GB as f64) as u64).min(ed.maximum_size))
                                .unwrap_or(0)
                        };
                        if size >= MIB && self.plan.add(ed.entry_start, size, use_mp, fs_type) {
                            self.rebuild_partition_entries();
                            if let Some(pos) = self
                                .part_entries
                                .iter()
                                .position(|e| e.partition.is_some() && e.start == ed.entry_start)
                            {
                                self.part_selected = Some(pos);
                            }
                        }
                    }
                    EditorMode::EditNew | EditorMode::EditExisting => {
                        if let Some(pidx) = ed.partition_idx {
                            self.plan.assign(pidx, use_mp, format, fs_type);
                            self.rebuild_partition_entries();
                        }
                    }
                }
            }
        }
    }

    fn delete_selected_partition(&mut self) {
        let Some(sel) = self.part_selected else {
            return;
        };
        let Some(&entry) = self.part_entries.get(sel) else {
            return;
        };
        if let Some(pidx) = entry.partition {
            self.plan.remove(pidx);
            self.rebuild_partition_entries();
        }
    }

    // --- Hit activation ---

    fn activate(&mut self, target: HitTarget) {
        match target {
            HitTarget::FooterPrimary => self.primary_clicked(),
            HitTarget::FooterBack => self.back_clicked(),
            HitTarget::FooterOther => self.other_clicked(),
            HitTarget::LanguageRow(idx) => {
                if idx < LANGUAGES.len() {
                    self.lang_idx = idx;
                }
            }
            HitTarget::DiskItem(idx) => {
                if self.disks.get(idx).is_some_and(DiskInfo::is_usable) {
                    self.disk_selected = Some(idx);
                }
            }
            HitTarget::PartitionBarSegment(idx) | HitTarget::PartitionRow(idx) => {
                if idx < self.part_entries.len() {
                    self.part_selected = Some(idx);
                }
            }
            HitTarget::PartActionNewTable => {
                if !self.plan.layout().disk.is_empty() {
                    self.modal = ActiveModal::ConfirmNewTable;
                }
            }
            HitTarget::PartActionAdd => self.open_add_partition_modal(),
            HitTarget::PartActionEdit => self.open_edit_partition_modal(),
            HitTarget::PartActionDelete => self.delete_selected_partition(),
            HitTarget::AvatarButton => {
                if !self.avatars.is_empty() {
                    self.avatar_picker_open = !self.avatar_picker_open;
                }
            }
            HitTarget::AvatarChoice(idx) => {
                if idx < self.avatars.len() {
                    self.avatar_idx = Some(idx);
                }
                self.avatar_picker_open = false;
            }
            HitTarget::AccountField(f) => {
                self.focused = f;
                self.avatar_picker_open = false;
            }
            HitTarget::TzSearchField => self.focused = FocusField::TzSearch,
            HitTarget::TzSearchClear => {
                self.tz_query.clear();
                self.filter_timezones();
                self.focused = FocusField::TzSearch;
            }
            HitTarget::TzRow(zone_idx) => {
                if zone_idx < self.zones.len() {
                    self.zone_selected = Some(zone_idx);
                }
            }
            HitTarget::ModalBackdrop => {
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    ed.open_combo = OpenCombo::None;
                }
            }
            HitTarget::ModalCancel => {
                self.modal = ActiveModal::None;
                self.focused = FocusField::None;
            }
            HitTarget::ModalAccept => self.accept_modal(),
            HitTarget::ModalSizeField => {
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    ed.open_combo = OpenCombo::None;
                }
                self.focused = FocusField::ModalSize;
            }
            HitTarget::ModalUseCombo => {
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    ed.open_combo = if ed.open_combo == OpenCombo::UseAs {
                        OpenCombo::None
                    } else {
                        OpenCombo::UseAs
                    };
                }
            }
            HitTarget::ModalUseItem(idx) => {
                let avail = self.file_systems.clone();
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    if idx < ed.uses.len() {
                        ed.use_idx = idx;
                        Self::refresh_editor_filesystems(ed, &avail);
                    }
                    ed.open_combo = OpenCombo::None;
                }
            }
            HitTarget::ModalFsCombo => {
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    if ed.fs_enabled {
                        ed.open_combo = if ed.open_combo == OpenCombo::FileSystem {
                            OpenCombo::None
                        } else {
                            OpenCombo::FileSystem
                        };
                    }
                }
            }
            HitTarget::ModalFsItem(idx) => {
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    if idx < ed.fs_types.len() {
                        ed.fs_idx = idx;
                        ed.initial_fs_type = ed.fs_types[idx].clone();
                    }
                    ed.open_combo = OpenCombo::None;
                }
            }
            HitTarget::ModalFormatCheck => {
                let avail = self.file_systems.clone();
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    if ed.format_enabled {
                        ed.format = !ed.format;
                        Self::refresh_editor_filesystems(ed, &avail);
                    }
                    ed.open_combo = OpenCombo::None;
                }
            }
        }
    }

    // --- Page Painting ---

    #[allow(clippy::too_many_arguments)]
    fn draw_step(
        &mut self,
        step: Step,
        dx: f32,
        opacity: f32,
        interactive: bool,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        if opacity <= 0.005 {
            return;
        }
        match step {
            Step::Language => {
                self.draw_language_page(dx, opacity, interactive, canvas, fonts, colors)
            }
            Step::Welcome => self.draw_welcome_page(dx, opacity, canvas, fonts, colors),
            Step::Disk => self.draw_disk_page(dx, opacity, interactive, canvas, fonts, ui, colors),
            Step::Partition => {
                self.draw_partition_page(dx, opacity, interactive, canvas, fonts, ui, colors)
            }
            Step::Account => {
                self.draw_account_page(dx, opacity, interactive, canvas, fonts, ui, colors)
            }
            Step::TimeZone => {
                self.draw_timezone_page(dx, opacity, interactive, canvas, fonts, ui, colors)
            }
            Step::Summary => self.draw_summary_page(dx, opacity, canvas, fonts, colors),
            Step::Progress => self.draw_progress_page(dx, opacity, canvas, fonts, colors),
            Step::Result => self.draw_result_page(dx, opacity, canvas, fonts, colors),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_page_header(
        &mut self,
        layout: &PageLayout,
        hero: bool,
        icon_name: Option<&str>,
        hero_logo: bool,
        badge: Option<(&str, Color)>,
        opacity: f32,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        colors: &InstallerColors,
    ) {
        if layout.shows_icon {
            if let Some((glyph, bg)) = badge {
                draw_badge(canvas, &mut self.assets, layout.icon_rect, glyph, bg, opacity);
            } else if hero_logo {
                if let Some(logo) = self.assets.hero_logo() {
                    canvas.blit_premul_bgra(
                        layout.icon_rect.x,
                        layout.icon_rect.y,
                        layout.icon_rect.w,
                        layout.icon_rect.h,
                        logo,
                        opacity,
                    );
                }
            } else if let Some(name) = icon_name {
                if let Some(img) = self.assets.theme_icon(name, ICON_SIZE as i32) {
                    canvas.blit_premul_bgra(
                        layout.icon_rect.x,
                        layout.icon_rect.y,
                        layout.icon_rect.w,
                        layout.icon_rect.h,
                        &img,
                        opacity,
                    );
                }
            }
        }
        let title_px = if hero { 32.0 } else { 28.0 };
        draw_wrapped_text(
            canvas,
            fonts,
            &layout.title_lines,
            layout.title_rect,
            title_px,
            true,
            TextAlign::Center,
            with_opacity(colors.text, opacity),
        );
        if !layout.subtitle_lines.is_empty() {
            draw_wrapped_text(
                canvas,
                fonts,
                &layout.subtitle_lines,
                layout.subtitle_rect,
                14.0,
                false,
                TextAlign::Center,
                with_opacity(colors.disabled_text, opacity),
            );
        }
    }

    fn draw_language_page(
        &mut self,
        dx: f32,
        opacity: f32,
        interactive: bool,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Choose Your Language");
        let sub = tr(
            lang,
            "The installer and the installed system use this language.",
        );
        let ch = (LANGUAGES.len() as f32).min(LANGUAGE_ROWS_SHOWN) * CHOICE_HEIGHT;
        let layout = compute_page_layout(
            fonts,
            false,
            Some((ICON_SIZE, ICON_SIZE)),
            title,
            sub,
            CONTENT_WIDTH,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout,
            false,
            Some("preferences-desktop-locale"),
            false,
            None,
            opacity,
            canvas,
            fonts,
            colors,
        );

        let card = layout.content_rect;
        let total_h = LANGUAGES.len() as f32 * CHOICE_HEIGHT;
        let max_scroll = (total_h - card.h).max(0.0);
        if !self.lang_scrolled_init && card.h > 0.0 {
            let sel_y = self.lang_idx as f32 * CHOICE_HEIGHT;
            if sel_y + CHOICE_HEIGHT > card.h {
                self.lang_scroll = (sel_y - CHOICE_HEIGHT).clamp(0.0, max_scroll);
            }
            self.lang_scrolled_init = true;
        }
        self.lang_scroll = self.lang_scroll.clamp(0.0, max_scroll);
        if interactive {
            self.scroll_target = Some((ScrollKind::Language, card, max_scroll));
        }

        draw_card(canvas, colors, card, None, opacity);
        let prev = canvas.push_clip(card.x, card.y, card.w, card.h);
        for (i, item) in LANGUAGES.iter().enumerate() {
            let ry = card.y + i as f32 * CHOICE_HEIGHT - self.lang_scroll;
            if ry + CHOICE_HEIGHT < card.y || ry > card.y + card.h {
                continue;
            }
            let row_rect = Rect::new(card.x, ry, card.w, CHOICE_HEIGHT);
            let pressed = self.pressed == Some(HitTarget::LanguageRow(i));
            draw_choice_row(
                canvas,
                fonts,
                &mut self.assets,
                colors,
                card,
                row_rect,
                None,
                item.native_name,
                None,
                i == self.lang_idx,
                true,
                pressed,
                i + 1 < LANGUAGES.len(),
                opacity,
            );
            if interactive {
                let vis_top = row_rect.y.max(card.y);
                let vis_bot = (row_rect.y + row_rect.h).min(card.y + card.h);
                if vis_bot > vis_top {
                    self.hits.push((
                        HitTarget::LanguageRow(i),
                        Rect::new(row_rect.x, vis_top, row_rect.w, vis_bot - vis_top),
                    ));
                }
            }
        }
        canvas.restore_clip(prev);
    }

    fn draw_welcome_page(
        &mut self,
        dx: f32,
        opacity: f32,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Welcome to RageOS");
        let sub = tr(
            lang,
            "Try RageOS without changing your computer, or install it now.",
        );
        let layout = compute_page_layout(
            fonts,
            true,
            Some((LOGO_WIDTH, LOGO_HEIGHT)),
            title,
            sub,
            CONTENT_WIDTH,
            0.0,
            dx,
        );
        self.draw_page_header(
            &layout, true, None, true, None, opacity, canvas, fonts, colors,
        );
    }

    fn disk_detail(&self, disk: &DiskInfo, with_path: bool) -> String {
        if !disk.is_usable() {
            let min_s = format_size(MINIMUM_ROOT_SIZE);
            return fmt(tr(self.lang(), "Too small, needs {size}"), &[("size", &min_s)]);
        }
        let sz = format_size(disk.size);
        if with_path {
            format!("{sz} · {}", disk.path)
        } else {
            sz
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_disk_page(
        &mut self,
        dx: f32,
        opacity: f32,
        interactive: bool,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Choose a Disk");
        let sub = tr(
            lang,
            "RageOS uses the whole disk. Everything on it will be erased.",
        );
        let shows_tiles = !self.disks.is_empty() && self.disks.len() <= MOST_TILES;
        let text_w = TILE_WIDTH - 2.0 * TILE_TEXT_INSET;

        let mut tile_h = 0.0_f32;
        if shows_tiles {
            for d in &self.disks {
                let shared = self
                    .disks
                    .iter()
                    .filter(|o| o.display_name() == d.display_name())
                    .count()
                    > 1;
                let n_lines =
                    wrap_text(fonts, d.display_name(), text_w, 13.0, true, Some(2), false);
                let det = self.disk_detail(d, shared);
                let d_lines = wrap_text(fonts, &det, text_w, 12.0, false, Some(2), false);
                let h = TILE_PADDING
                    + TILE_ICON
                    + TILE_ICON_GAP
                    + (n_lines.len().max(1) as f32) * line_height(13.0)
                    + TILE_TEXT_GAP
                    + (d_lines.len().max(1) as f32) * line_height(12.0)
                    + TILE_PADDING;
                tile_h = tile_h.max(h);
            }
        }

        let cw = if shows_tiles {
            let count = self.disks.len() as f32;
            (count * TILE_WIDTH + (count - 1.0) * TILE_SPACING).max(CONTENT_WIDTH)
        } else {
            CONTENT_WIDTH
        };
        let ch = if self.disks.is_empty() {
            64.0
        } else if shows_tiles {
            tile_h
        } else {
            (self.disks.len() as f32).min(TALL_ROWS_SHOWN) * CHOICE_TALL_HEIGHT
        };

        let layout = compute_page_layout(
            fonts,
            false,
            Some((ICON_SIZE, ICON_SIZE)),
            title,
            sub,
            cw,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout,
            false,
            Some("drive-harddisk"),
            false,
            None,
            opacity,
            canvas,
            fonts,
            colors,
        );

        let content = layout.content_rect;
        if self.disks.is_empty() {
            let msg = match &self.disk_error {
                Some(err) => fmt(tr(lang, "The disks cannot be listed: {error}"), &[("error", err)]),
                None => tr(lang, "No disk was found to install on.").to_string(),
            };
            let lines = wrap_text(fonts, &msg, content.w, 14.0, false, None, false);
            let h = (lines.len().max(1) as f32) * line_height(14.0);
            draw_wrapped_text(
                canvas,
                fonts,
                &lines,
                Rect::new(
                    content.x,
                    content.y + ((content.h - h) * 0.5).round(),
                    content.w,
                    h,
                ),
                14.0,
                false,
                TextAlign::Center,
                with_opacity(colors.disabled_text, opacity),
            );
            return;
        }

        if shows_tiles {
            let count = self.disks.len() as f32;
            let row_w = count * TILE_WIDTH + (count - 1.0) * TILE_SPACING;
            let mut x = content.x + ((content.w - row_w) * 0.5).round();
            let disks = self.disks.clone();
            for (i, d) in disks.iter().enumerate() {
                let rect = Rect::new(x, content.y, TILE_WIDTH, content.h);
                let enabled = d.is_usable();
                let selected = self.disk_selected == Some(i);
                let hovered = interactive && enabled && rect.contains(ui.pointer_x, ui.pointer_y);
                let pressed = interactive && enabled && self.pressed == Some(HitTarget::DiskItem(i));
                let eff_op = opacity * if enabled { 1.0 } else { 0.5 };

                fill_shaped(
                    canvas,
                    rect,
                    CARD_RADIUS,
                    colors.continuous_corners,
                    with_opacity(colors.card_bg, eff_op),
                );
                if selected {
                    fill_shaped(
                        canvas,
                        rect,
                        CARD_RADIUS,
                        colors.continuous_corners,
                        with_opacity(
                            colors
                                .highlight
                                .with_alpha(if colors.dark { 0.24 } else { 0.12 }),
                            eff_op,
                        ),
                    );
                    stroke_shaped(
                        canvas,
                        rect,
                        CARD_RADIUS,
                        2.0,
                        colors.continuous_corners,
                        with_opacity(colors.highlight, eff_op),
                    );
                } else if pressed || hovered {
                    fill_shaped(
                        canvas,
                        rect,
                        CARD_RADIUS,
                        colors.continuous_corners,
                        with_opacity(
                            colors.text.with_alpha(if pressed { 0.08 } else { 0.04 }),
                            eff_op,
                        ),
                    );
                }

                let icon_name = if d.removable {
                    "drive-harddisk-usb"
                } else {
                    "drive-harddisk"
                };
                if let Some(img) = self.assets.theme_icon(icon_name, TILE_ICON as i32) {
                    let ix = rect.x + ((rect.w - TILE_ICON) * 0.5).round();
                    canvas.blit_premul_bgra(
                        ix,
                        rect.y + TILE_PADDING,
                        TILE_ICON,
                        TILE_ICON,
                        &img,
                        eff_op,
                    );
                }

                let shared = disks
                    .iter()
                    .filter(|o| o.display_name() == d.display_name())
                    .count()
                    > 1;
                let n_lines =
                    wrap_text(fonts, d.display_name(), text_w, 13.0, true, Some(2), false);
                let n_h = (n_lines.len().max(1) as f32) * line_height(13.0);
                let ny = rect.y + TILE_PADDING + TILE_ICON + TILE_ICON_GAP;
                draw_wrapped_text(
                    canvas,
                    fonts,
                    &n_lines,
                    Rect::new(rect.x + TILE_TEXT_INSET, ny, text_w, n_h),
                    13.0,
                    true,
                    TextAlign::Center,
                    with_opacity(colors.text, eff_op),
                );
                let det = self.disk_detail(d, shared);
                let d_lines = wrap_text(fonts, &det, text_w, 12.0, false, Some(2), false);
                let d_h = (d_lines.len().max(1) as f32) * line_height(12.0);
                draw_wrapped_text(
                    canvas,
                    fonts,
                    &d_lines,
                    Rect::new(rect.x + TILE_TEXT_INSET, ny + n_h + TILE_TEXT_GAP, text_w, d_h),
                    12.0,
                    false,
                    TextAlign::Center,
                    with_opacity(colors.disabled_text, eff_op),
                );

                if interactive && enabled {
                    self.hits.push((HitTarget::DiskItem(i), rect));
                }
                x += TILE_WIDTH + TILE_SPACING;
            }
        } else {
            let total_h = self.disks.len() as f32 * CHOICE_TALL_HEIGHT;
            let max_scroll = (total_h - content.h).max(0.0);
            self.disk_scroll = self.disk_scroll.clamp(0.0, max_scroll);
            if interactive {
                self.scroll_target = Some((ScrollKind::DiskList, content, max_scroll));
            }
            draw_card(canvas, colors, content, None, opacity);
            let prev = canvas.push_clip(content.x, content.y, content.w, content.h);
            let disks = self.disks.clone();
            for (i, d) in disks.iter().enumerate() {
                let ry = content.y + i as f32 * CHOICE_TALL_HEIGHT - self.disk_scroll;
                if ry + CHOICE_TALL_HEIGHT < content.y || ry > content.y + content.h {
                    continue;
                }
                let row_rect = Rect::new(content.x, ry, content.w, CHOICE_TALL_HEIGHT);
                let det = if d.is_usable() {
                    self.disk_detail(d, true)
                } else {
                    format!("{} · {}", self.disk_detail(d, false), d.path)
                };
                let icon_name = if d.removable {
                    "drive-harddisk-usb"
                } else {
                    "drive-harddisk"
                };
                draw_choice_row(
                    canvas,
                    fonts,
                    &mut self.assets,
                    colors,
                    content,
                    row_rect,
                    Some(icon_name),
                    d.display_name(),
                    Some(&det),
                    self.disk_selected == Some(i),
                    d.is_usable(),
                    self.pressed == Some(HitTarget::DiskItem(i)),
                    i + 1 < disks.len(),
                    opacity,
                );
                if interactive && d.is_usable() {
                    let vt = row_rect.y.max(content.y);
                    let vb = (row_rect.y + row_rect.h).min(content.y + content.h);
                    if vb > vt {
                        self.hits.push((
                            HitTarget::DiskItem(i),
                            Rect::new(row_rect.x, vt, row_rect.w, vb - vt),
                        ));
                    }
                }
            }
            canvas.restore_clip(prev);
        }
    }

    fn compute_partition_columns(&self, fonts: &mut FontCache) -> (f32, f32, f32, f32) {
        let lang = self.lang();
        let format_w = PART_FORMAT_WIDTH.max(fonts.measure_width(tr(lang, "Format"), 13.0).ceil() + 2.0);
        let format_col = PART_FORMAT_COL - (format_w - PART_FORMAT_WIDTH);
        let mut max_use_w = fonts.measure_width("—", 13.0);
        for &mp in MOUNT_POINTS {
            max_use_w = max_use_w.max(fonts.measure_width(&mount_point_name(mp, lang), 13.0).ceil() + 2.0);
        }
        let use_col = format_col - 8.0 - (PART_FORMAT_COL - PART_USE_COL - 8.0).max(max_use_w);
        let fs_col = PART_FS_COL.min(use_col - 8.0 - 120.0);
        (fs_col, use_col, format_col, format_w)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_partition_page(
        &mut self,
        dx: f32,
        opacity: f32,
        interactive: bool,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let disk_name = self
            .selected_disk()
            .map(|d| d.display_name().to_string())
            .unwrap_or_default();
        let title = tr(lang, "Partition the Disk");
        let sub = fmt(
            tr(lang, "Nothing changes on {disk} until you install."),
            &[("disk", &disk_name)],
        );
        let msg = match &self.part_error {
            Some(err) => fmt(
                tr(lang, "The partitions cannot be read: {error}"),
                &[("error", err)],
            ),
            None => self.plan.problem(self.uefi, lang),
        };
        let list_h = PART_ROWS_SHOWN as f32 * PART_ROW_HEIGHT + 2.0 * CARD_INSET;
        let msg_h = line_height(12.0);
        let ch = PART_BAR_HEIGHT
            + PART_GAP
            + PART_HEADER_HEIGHT
            + list_h
            + PART_GAP
            + PART_ACTION_HEIGHT
            + PART_GAP
            + msg_h;

        let layout = compute_page_layout(
            fonts,
            false,
            None,
            title,
            &sub,
            PART_CONTENT_WIDTH,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout, false, None, false, None, opacity, canvas, fonts, colors,
        );

        let content = layout.content_rect;
        let mut y = content.y;

        // 1. Visual PartitionBar
        let bar_rect = Rect::new(content.x, y, content.w, PART_BAR_HEIGHT);
        canvas.fill_rounded_rect(
            bar_rect.x,
            bar_rect.y,
            bar_rect.w,
            bar_rect.h,
            PART_BAR_RADIUS,
            with_opacity(partition_color(colors, None), opacity),
        );
        let total_disk = self.plan.layout().size.max(1) as f64;
        let mut seg_x = bar_rect.x;
        let mut sel_seg: Option<Rect> = None;
        for (i, entry) in self.part_entries.iter().enumerate() {
            let sw = ((bar_rect.w as f64) * (entry.size as f64) / total_disk)
                .round()
                .max(4.0) as f32;
            let right = if i + 1 == self.part_entries.len() {
                bar_rect.x + bar_rect.w
            } else {
                (bar_rect.x + bar_rect.w).min(seg_x + sw)
            };
            let gap = if i + 1 == self.part_entries.len() { 0.0 } else { 2.0 };
            let seg = Rect::new(seg_x, bar_rect.y, (right - seg_x - gap).max(0.0), bar_rect.h);
            let mp = entry
                .partition
                .and_then(|pi| self.plan.partitions().get(pi))
                .map(|p| p.mount_point.as_str());
            canvas.fill_rect_clipped_rounded(
                seg.x,
                seg.y,
                seg.w,
                seg.h,
                bar_rect.x,
                bar_rect.y,
                bar_rect.w,
                bar_rect.h,
                PART_BAR_RADIUS,
                false,
                with_opacity(partition_color(colors, mp), opacity),
            );
            if self.part_selected == Some(i) {
                sel_seg = Some(seg);
            }
            if interactive && seg.w > 0.0 {
                self.hits.push((HitTarget::PartitionBarSegment(i), seg));
            }
            seg_x = right;
        }
        if let Some(sr) = sel_seg {
            canvas.stroke_rounded_rect(
                sr.x,
                sr.y,
                sr.w,
                sr.h,
                PART_BAR_RADIUS.min(sr.w * 0.5),
                2.0,
                with_opacity(colors.highlight, opacity),
            );
        }
        y += PART_BAR_HEIGHT + PART_GAP;

        // 2. Column headers
        let (fs_col, use_col, format_col, format_w) = self.compute_partition_columns(fonts);
        let size_col = content.w - CARD_PADDING - 100.0;
        let hdr_by = y + PART_HEADER_HEIGHT - 4.0 - 2.0;
        let hdr_col = with_opacity(colors.disabled_text, opacity);
        canvas.draw_text(fonts, tr(lang, "Partition"), content.x + CARD_PADDING + 20.0, hdr_by, 12.0, hdr_col);
        canvas.draw_text(fonts, tr(lang, "File system"), content.x + fs_col, hdr_by, 12.0, hdr_col);
        canvas.draw_text(fonts, tr(lang, "Use as"), content.x + use_col, hdr_by, 12.0, hdr_col);
        let sz_hdr = tr(lang, "Size");
        let sz_w = fonts.measure_width(sz_hdr, 12.0);
        canvas.draw_text(
            fonts,
            sz_hdr,
            content.x + content.w - CARD_PADDING - sz_w,
            hdr_by,
            12.0,
            hdr_col,
        );
        y += PART_HEADER_HEIGHT;

        // 3. Partition rows Card
        let card = Rect::new(content.x, y, content.w, list_h);
        let total_rows_h = self.part_entries.len() as f32 * PART_ROW_HEIGHT + 2.0 * CARD_INSET;
        let max_scroll = (total_rows_h - card.h).max(0.0);
        self.part_scroll = self.part_scroll.clamp(0.0, max_scroll);
        if interactive {
            self.scroll_target = Some((ScrollKind::PartitionList, card, max_scroll));
        }

        draw_card(canvas, colors, card, None, opacity);
        let prev = canvas.push_clip(card.x, card.y, card.w, card.h);
        for (i, entry) in self.part_entries.iter().enumerate() {
            let ry = card.y + CARD_INSET + i as f32 * PART_ROW_HEIGHT - self.part_scroll;
            if ry + PART_ROW_HEIGHT < card.y || ry > card.y + card.h {
                continue;
            }
            let row_rect = Rect::new(card.x, ry, card.w, PART_ROW_HEIGHT);
            let bg_rect = Rect::new(
                row_rect.x + CARD_INSET,
                row_rect.y,
                row_rect.w - 2.0 * CARD_INSET,
                row_rect.h,
            );
            let selected = self.part_selected == Some(i);
            let hovered = interactive
                && matches!(self.modal, ActiveModal::None)
                && row_rect.contains(ui.pointer_x, ui.pointer_y);
            if selected {
                fill_shaped(
                    canvas,
                    bg_rect,
                    CARD_RADIUS - CARD_INSET,
                    colors.continuous_corners,
                    with_opacity(
                        colors
                            .highlight
                            .with_alpha(if colors.dark { 0.24 } else { 0.12 }),
                        opacity,
                    ),
                );
            } else if hovered {
                fill_shaped(
                    canvas,
                    bg_rect,
                    CARD_RADIUS - CARD_INSET,
                    colors.continuous_corners,
                    with_opacity(colors.text.with_alpha(0.04), opacity),
                );
            }

            let part: Option<&PlannedPartition> =
                entry.partition.and_then(|pi| self.plan.partitions().get(pi));
            let swatch_col = partition_color(colors, part.map(|p| p.mount_point.as_str()));
            canvas.fill_rounded_rect(
                row_rect.x + CARD_PADDING,
                row_rect.y + ((row_rect.h - 10.0) * 0.5).round(),
                10.0,
                10.0,
                3.0,
                with_opacity(swatch_col, opacity),
            );

            let by = baseline_in(row_rect.y, row_rect.h, 13.0);
            let left_x = row_rect.x + CARD_PADDING + 20.0;
            let (dev_txt, fs_txt, use_txt, fmt_txt) = match part {
                None => (
                    tr(lang, "Free space").to_string(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
                Some(p) => {
                    let dev = if p.is_new() {
                        tr(lang, "New partition").to_string()
                    } else {
                        p.path.clone()
                    };
                    let mut fs = if p.format {
                        p.fs_type.clone()
                    } else {
                        p.existing_fs_type.clone()
                    };
                    if !p.format && !p.label.is_empty() {
                        if fs.is_empty() {
                            fs = p.label.clone();
                        } else {
                            fs = format!("{fs} · {}", p.label);
                        }
                    }
                    if fs.is_empty() {
                        fs = "—".into();
                    }
                    let u = if p.mount_point.is_empty() {
                        "—".into()
                    } else {
                        mount_point_name(&p.mount_point, lang)
                    };
                    let f = if p.format && !p.is_new() {
                        tr(lang, "Format").to_string()
                    } else {
                        String::new()
                    };
                    (dev, fs, u, f)
                }
            };

            let dev_elided = fonts.elide_text(&dev_txt, (fs_col - (CARD_PADDING + 20.0) - 8.0).max(24.0), 13.0, true);
            canvas.draw_text_bold(fonts, &dev_elided, left_x, by, 13.0, with_opacity(colors.text, opacity));

            if !fs_txt.is_empty() {
                let fs_elided = fonts.elide_text(&fs_txt, (use_col - fs_col - 8.0).max(24.0), 13.0, false);
                canvas.draw_text(
                    fonts,
                    &fs_elided,
                    row_rect.x + fs_col,
                    by,
                    13.0,
                    with_opacity(colors.disabled_text, opacity),
                );
            }
            if !use_txt.is_empty() {
                let use_elided = fonts.elide_text(&use_txt, (format_col - use_col - 8.0).max(24.0), 13.0, false);
                canvas.draw_text(
                    fonts,
                    &use_elided,
                    row_rect.x + use_col,
                    by,
                    13.0,
                    with_opacity(colors.text, opacity),
                );
            }
            if !fmt_txt.is_empty() {
                let fmt_elided = fonts.elide_text(&fmt_txt, format_w, 13.0, false);
                canvas.draw_text(
                    fonts,
                    &fmt_elided,
                    row_rect.x + format_col,
                    by,
                    13.0,
                    with_opacity(colors.accent_red, opacity),
                );
            }
            let sz = format_size(entry.size);
            let sw = fonts.measure_width(&sz, 13.0);
            canvas.draw_text(
                fonts,
                &sz,
                row_rect.x + size_col + 100.0 - sw,
                by,
                13.0,
                with_opacity(colors.disabled_text, opacity),
            );

            if interactive {
                let vt = row_rect.y.max(card.y);
                let vb = (row_rect.y + row_rect.h).min(card.y + card.h);
                if vb > vt {
                    self.hits.push((
                        HitTarget::PartitionRow(i),
                        Rect::new(row_rect.x, vt, row_rect.w, vb - vt),
                    ));
                }
            }
        }
        canvas.restore_clip(prev);
        y += list_h + PART_GAP;

        // 4. Action buttons row
        let loaded = self.part_error.is_none() && !self.plan.layout().disk.is_empty();
        let sel_entry = self
            .part_selected
            .and_then(|i| self.part_entries.get(i))
            .copied();
        let can_add = loaded && sel_entry.is_some_and(|e| e.partition.is_none());
        let can_edit = loaded && sel_entry.is_some_and(|e| e.partition.is_some());
        let no_modal = matches!(self.modal, ActiveModal::None);

        let new_tbl_lbl = tr(lang, "New Partition Table");
        let new_tbl_w = dialog_button_width(fonts, new_tbl_lbl, 88.0);
        let new_tbl_r = Rect::new(content.x, y, new_tbl_w, PART_ACTION_HEIGHT);
        draw_dialog_button(
            canvas,
            fonts,
            colors,
            new_tbl_r,
            new_tbl_lbl,
            false,
            false,
            loaded,
            interactive && no_modal && new_tbl_r.contains(ui.pointer_x, ui.pointer_y),
            self.pressed == Some(HitTarget::PartActionNewTable),
        );
        if interactive && loaded {
            self.hits.push((HitTarget::PartActionNewTable, new_tbl_r));
        }

        let right_actions = [
            (HitTarget::PartActionDelete, tr(lang, "Delete"), can_edit),
            (HitTarget::PartActionEdit, tr(lang, "Edit…"), can_edit),
            (HitTarget::PartActionAdd, tr(lang, "Add…"), can_add),
        ];
        let mut rx = content.x + content.w;
        for (target, label, en) in right_actions {
            let bw = dialog_button_width(fonts, label, 88.0);
            rx -= bw;
            let br = Rect::new(rx, y, bw, PART_ACTION_HEIGHT);
            draw_dialog_button(
                canvas,
                fonts,
                colors,
                br,
                label,
                false,
                false,
                en,
                interactive && no_modal && br.contains(ui.pointer_x, ui.pointer_y),
                self.pressed == Some(target),
            );
            if interactive && en {
                self.hits.push((target, br));
            }
            rx -= 8.0;
        }
        y += PART_ACTION_HEIGHT + PART_GAP;

        // 5. Validation problem message
        if !msg.is_empty() {
            let lines = wrap_text(fonts, &msg, content.w, 12.0, false, Some(2), false);
            draw_wrapped_text(
                canvas,
                fonts,
                &lines,
                Rect::new(content.x, y, content.w, lines.len() as f32 * line_height(12.0)),
                12.0,
                false,
                TextAlign::Left,
                with_opacity(colors.accent_red, opacity),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_account_page(
        &mut self,
        dx: f32,
        opacity: f32,
        interactive: bool,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Create Your Account");
        let sub = tr(
            lang,
            "This account can change settings and install software.",
        );
        let msg_block = MESSAGE_GAP + 2.0 * line_height(12.0);
        let ch = 4.0 * FORM_ROW_HEIGHT + 2.0 * msg_block;
        let layout = compute_page_layout(
            fonts,
            false,
            Some((ICON_SIZE, ICON_SIZE)),
            title,
            sub,
            CONTENT_WIDTH,
            ch,
            dx,
        );

        // Draw circular clickable avatar in place of static theme icon
        if layout.shows_icon {
            let avatar_path = self.selected_avatar().map(Path::to_path_buf);
            let can_pick = !self.avatars.is_empty();
            let hovered = interactive
                && can_pick
                && !self.avatar_picker_open
                && layout.icon_rect.contains(ui.pointer_x, ui.pointer_y);
            let pressed = interactive && can_pick && self.pressed == Some(HitTarget::AvatarButton);
            draw_account_picture(
                canvas,
                &mut self.assets,
                colors,
                layout.icon_rect,
                avatar_path.as_deref(),
                can_pick,
                hovered,
                pressed,
                false,
                opacity,
            );
            if interactive && can_pick {
                self.hits.push((HitTarget::AvatarButton, layout.icon_rect));
            }
        }
        draw_wrapped_text(
            canvas,
            fonts,
            &layout.title_lines,
            layout.title_rect,
            28.0,
            true,
            TextAlign::Center,
            with_opacity(colors.text, opacity),
        );
        draw_wrapped_text(
            canvas,
            fonts,
            &layout.subtitle_lines,
            layout.subtitle_rect,
            14.0,
            false,
            TextAlign::Center,
            with_opacity(colors.disabled_text, opacity),
        );

        let content = layout.content_rect;
        let card = Rect::new(content.x, content.y + msg_block, content.w, 4.0 * FORM_ROW_HEIGHT);
        draw_card(canvas, colors, card, Some(FORM_ROW_HEIGHT), opacity);

        let captions = [
            tr(lang, "Full name"),
            tr(lang, "User name"),
            tr(lang, "Computer name"),
            tr(lang, "Password"),
        ];
        let mut cap_w = 0.0_f32;
        for c in captions {
            cap_w = cap_w.max(fonts.measure_width(c, 14.0));
        }
        let field_left = card.x + CARD_PADDING + cap_w + FORM_CAPTION_GAP;
        let field_right = (card.x + card.w - CARD_PADDING).max(field_left + 40.0);
        let req_ph = tr(lang, "Required");

        // Rows 0..=2: Full name, User name, Computer name
        let row_specs = [
            (0usize, captions[0], FocusField::FullName, self.full_name.clone()),
            (1usize, captions[1], FocusField::UserName, self.user_name.clone()),
            (2usize, captions[2], FocusField::HostName, self.host_name.clone()),
        ];
        for (row_idx, caption, field, val) in row_specs {
            let ry = card.y + row_idx as f32 * FORM_ROW_HEIGHT;
            let f_top = ry + ((FORM_ROW_HEIGHT - FIELD_HEIGHT) * 0.5).round();
            let f_rect = Rect::new(field_left, f_top, field_right - field_left, FIELD_HEIGHT);
            canvas.draw_text(
                fonts,
                caption,
                card.x + CARD_PADDING,
                baseline_in(f_top, FIELD_HEIGHT, 14.0),
                14.0,
                with_opacity(colors.text, opacity),
            );
            draw_borderless_field(
                canvas,
                fonts,
                colors,
                f_rect,
                &val,
                req_ph,
                interactive && self.focused == field,
                opacity,
            );
            if interactive {
                self.hits.push((
                    HitTarget::AccountField(field),
                    Rect::new(card.x, ry, card.w, FORM_ROW_HEIGHT),
                ));
            }
        }

        // Row 3: Password | Verify side by side
        let row3_y = card.y + 3.0 * FORM_ROW_HEIGHT;
        let f_top = row3_y + ((FORM_ROW_HEIGHT - FIELD_HEIGHT) * 0.5).round();
        let middle = ((field_left + field_right) * 0.5).round();
        canvas.draw_text(
            fonts,
            captions[3],
            card.x + CARD_PADDING,
            baseline_in(f_top, FIELD_HEIGHT, 14.0),
            14.0,
            with_opacity(colors.text, opacity),
        );
        let pw_mask = "•".repeat(self.password.chars().count());
        let cf_mask = "•".repeat(self.confirm_password.chars().count());
        let pw_rect = Rect::new(
            field_left,
            f_top,
            (middle - FORM_DIVIDER_GAP - field_left).max(16.0),
            FIELD_HEIGHT,
        );
        let cf_rect = Rect::new(
            middle + FORM_DIVIDER_GAP,
            f_top,
            (field_right - middle - FORM_DIVIDER_GAP).max(16.0),
            FIELD_HEIGHT,
        );
        draw_borderless_field(
            canvas,
            fonts,
            colors,
            pw_rect,
            &pw_mask,
            req_ph,
            interactive && self.focused == FocusField::Password,
            opacity,
        );
        canvas.fill_rounded_rect(
            middle,
            row3_y + FORM_DIVIDER_INSET,
            1.0,
            FORM_ROW_HEIGHT - 2.0 * FORM_DIVIDER_INSET,
            0.0,
            with_opacity(colors.separator, opacity),
        );
        draw_borderless_field(
            canvas,
            fonts,
            colors,
            cf_rect,
            &cf_mask,
            tr(lang, "Verify"),
            interactive && self.focused == FocusField::ConfirmPassword,
            opacity,
        );
        if interactive {
            self.hits.push((
                HitTarget::AccountField(FocusField::Password),
                Rect::new(card.x, row3_y, middle - card.x, FORM_ROW_HEIGHT),
            ));
            self.hits.push((
                HitTarget::AccountField(FocusField::ConfirmPassword),
                Rect::new(middle, row3_y, card.x + card.w - middle, FORM_ROW_HEIGHT),
            ));
        }

        // Validation error centered below card
        let prob = self.account_problem();
        if !prob.is_empty() {
            let lines = wrap_text(fonts, &prob, content.w, 12.0, false, Some(2), false);
            draw_wrapped_text(
                canvas,
                fonts,
                &lines,
                Rect::new(
                    content.x,
                    card.y + card.h + MESSAGE_GAP,
                    content.w,
                    lines.len() as f32 * line_height(12.0),
                ),
                12.0,
                false,
                TextAlign::Center,
                with_opacity(colors.accent_red, opacity),
            );
        }

        // Floating 5-column Avatar Picker Popup (centered under avatar icon)
        if interactive && self.avatar_picker_open && layout.shows_icon && !self.avatars.is_empty() {
            let cols = self.avatars.len().min(PICKER_COLUMNS);
            let rows = self.avatars.len().div_ceil(PICKER_COLUMNS);
            let pop_w = 2.0 * PICKER_INSET
                + cols as f32 * PICKER_PICTURE
                + (cols.saturating_sub(1)) as f32 * PICKER_SPACING;
            let pop_h = 2.0 * PICKER_INSET
                + rows as f32 * PICKER_PICTURE
                + (rows.saturating_sub(1)) as f32 * PICKER_SPACING;
            let pop_x = (layout.icon_rect.x + (ICON_SIZE - pop_w) * 0.5)
                .round()
                .clamp(16.0, WINDOW_WIDTH - pop_w - 16.0);
            let pop_y = layout.icon_rect.y + ICON_SIZE + PICKER_GAP;
            let pop_rect = Rect::new(pop_x, pop_y, pop_w, pop_h);

            canvas.draw_shadow(pop_rect.x, pop_rect.y, pop_rect.w, pop_rect.h, CARD_RADIUS, 10);
            let pop_bg = if colors.dark {
                Color::from_rgb_hex(0x343436)
            } else {
                Color::from_rgb_hex(0xFFFFFF)
            };
            fill_shaped(canvas, pop_rect, CARD_RADIUS, colors.continuous_corners, pop_bg);
            stroke_shaped(
                canvas,
                pop_rect,
                CARD_RADIUS,
                1.0,
                colors.continuous_corners,
                colors.separator,
            );

            let step = PICKER_PICTURE + PICKER_SPACING;
            let avatars = self.avatars.clone();
            for (i, path) in avatars.iter().enumerate() {
                let col = i % PICKER_COLUMNS;
                let row = i / PICKER_COLUMNS;
                let r = Rect::new(
                    pop_rect.x + PICKER_INSET + col as f32 * step,
                    pop_rect.y + PICKER_INSET + row as f32 * step,
                    PICKER_PICTURE,
                    PICKER_PICTURE,
                );
                let hov = r.contains(ui.pointer_x, ui.pointer_y);
                let prs = self.pressed == Some(HitTarget::AvatarChoice(i));
                draw_account_picture(
                    canvas,
                    &mut self.assets,
                    colors,
                    r,
                    Some(path.as_path()),
                    true,
                    hov,
                    prs,
                    self.avatar_idx == Some(i),
                    1.0,
                );
                self.hits.push((HitTarget::AvatarChoice(i), r));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_timezone_page(
        &mut self,
        dx: f32,
        opacity: f32,
        interactive: bool,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Choose Your Time Zone");
        let sub = tr(
            lang,
            "The clock follows the time zone. You can change it later in Settings.",
        );
        let ch = FIELD_HEIGHT + SEARCH_GAP + TALL_ROWS_SHOWN * CHOICE_TALL_HEIGHT;
        let layout = compute_page_layout(
            fonts,
            false,
            Some((ICON_SIZE, ICON_SIZE)),
            title,
            sub,
            CONTENT_WIDTH,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout,
            false,
            Some("preferences-system-time"),
            false,
            None,
            opacity,
            canvas,
            fonts,
            colors,
        );

        let content = layout.content_rect;
        let search_r = Rect::new(content.x, content.y, content.w, FIELD_HEIGHT);
        draw_search_field(
            canvas,
            fonts,
            colors,
            ui,
            search_r,
            &self.tz_query,
            tr(lang, "Search for a city or country"),
            interactive && self.focused == FocusField::TzSearch,
            opacity,
        );
        if interactive {
            self.hits.push((HitTarget::TzSearchField, search_r));
            if !self.tz_query.is_empty() {
                self.hits.push((
                    HitTarget::TzSearchClear,
                    Rect::new(search_r.x + search_r.w - 34.0, search_r.y, 34.0, search_r.h),
                ));
            }
        }

        let top = content.y + FIELD_HEIGHT + SEARCH_GAP;
        let shown_rows = (self.tz_shown.len() as f32).clamp(1.0, TALL_ROWS_SHOWN);
        let card = Rect::new(content.x, top, content.w, shown_rows * CHOICE_TALL_HEIGHT);
        draw_card(canvas, colors, card, None, opacity);

        if self.tz_shown.is_empty() {
            let empty = tr(lang, "No Results");
            let tw = fonts.measure_width(empty, 14.0);
            canvas.draw_text(
                fonts,
                empty,
                card.x + (card.w - tw) * 0.5,
                baseline_in(card.y, CHOICE_TALL_HEIGHT, 14.0),
                14.0,
                with_opacity(colors.disabled_text, opacity),
            );
            return;
        }

        let total_h = self.tz_shown.len() as f32 * CHOICE_TALL_HEIGHT;
        let max_scroll = (total_h - card.h).max(0.0);
        self.tz_scroll = self.tz_scroll.clamp(0.0, max_scroll);
        if interactive {
            self.scroll_target = Some((ScrollKind::TimeZoneList, card, max_scroll));
        }

        let prev = canvas.push_clip(card.x, card.y, card.w, card.h);
        let shown = self.tz_shown.clone();
        for (row, &zone_idx) in shown.iter().enumerate() {
            let ry = card.y + row as f32 * CHOICE_TALL_HEIGHT - self.tz_scroll;
            if ry + CHOICE_TALL_HEIGHT < card.y || ry > card.y + card.h {
                continue;
            }
            let row_rect = Rect::new(card.x, ry, card.w, CHOICE_TALL_HEIGHT);
            let zone = &self.zones[zone_idx];
            let city = zone.city.clone();
            let det = zone.detail();
            draw_choice_row(
                canvas,
                fonts,
                &mut self.assets,
                colors,
                card,
                row_rect,
                None,
                &city,
                Some(&det),
                self.zone_selected == Some(zone_idx),
                true,
                self.pressed == Some(HitTarget::TzRow(zone_idx)),
                row + 1 < shown.len(),
                opacity,
            );
            if interactive {
                let vt = row_rect.y.max(card.y);
                let vb = (row_rect.y + row_rect.h).min(card.y + card.h);
                if vb > vt {
                    self.hits.push((
                        HitTarget::TzRow(zone_idx),
                        Rect::new(row_rect.x, vt, row_rect.w, vb - vt),
                    ));
                }
            }
        }
        canvas.restore_clip(prev);
    }

    fn draw_summary_page(
        &mut self,
        dx: f32,
        opacity: f32,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Ready to Install");
        let sub = tr(lang, "Check your choices. Go back to change any of them.");

        let (disk_icon, disk_title, disk_detail) = match self.selected_disk() {
            Some(d) => {
                let sz = format_size(d.size);
                let det = if self.manual {
                    fmt(tr(lang, "Partitioned manually, {disk}"), &[("disk", &sz)])
                } else {
                    sz
                };
                let ic = if d.removable {
                    "drive-harddisk-usb"
                } else {
                    "drive-harddisk"
                };
                (ic, d.display_name().to_string(), det)
            }
            None => ("drive-harddisk", String::new(), String::new()),
        };
        let acc_title = self.full_name.trim().to_string();
        let acc_detail = format!("{} · {}", self.user_name, self.host_name);
        let (tz_title, tz_detail) = match self.selected_zone() {
            Some(z) => (z.summary_title(), z.offset.clone()),
            None => (String::new(), String::new()),
        };
        let (warn_text, is_warning) = self.summary_warning_text();

        let h0 = summary_item_height(fonts, &disk_title, &disk_detail, CONTENT_WIDTH);
        let h1 = summary_item_height(fonts, &acc_title, &acc_detail, CONTENT_WIDTH);
        let h2 = summary_item_height(fonts, &tz_title, &tz_detail, CONTENT_WIDTH);
        let card_h = h0 + h1 + h2;
        let callout_h = callout_height(fonts, &warn_text, CONTENT_WIDTH, is_warning);
        let ch = card_h + SUMMARY_GAP + callout_h;

        let layout = compute_page_layout(
            fonts,
            false,
            Some((ICON_SIZE, ICON_SIZE)),
            title,
            sub,
            CONTENT_WIDTH,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout,
            false,
            Some("system-software-install"),
            false,
            None,
            opacity,
            canvas,
            fonts,
            colors,
        );

        let content = layout.content_rect;
        let card = Rect::new(content.x, content.y, content.w, card_h);
        draw_card(canvas, colors, card, None, opacity);

        let left_text = CARD_PADDING + SUMMARY_PICTURE_SIZE + ROW_PICTURE_GAP;
        let text_w = (card.w - left_text - CARD_PADDING).max(16.0);
        let avatar_path = self.selected_avatar().map(Path::to_path_buf);

        let items = [
            (0usize, h0, Some(disk_icon), None, disk_title, disk_detail, true),
            (1usize, h1, None, avatar_path.as_deref(), acc_title, acc_detail, true),
            (2usize, h2, Some("preferences-system-time"), None, tz_title, tz_detail, false),
        ];
        let mut ry = card.y;
        for (_idx, ih, ic_opt, av_opt, it_title, it_det, sep) in items {
            let pic_r = Rect::new(
                card.x + CARD_PADDING,
                ry + ((ih - SUMMARY_PICTURE_SIZE) * 0.5).round(),
                SUMMARY_PICTURE_SIZE,
                SUMMARY_PICTURE_SIZE,
            );
            if let Some(av) = av_opt {
                draw_account_picture(
                    canvas,
                    &mut self.assets,
                    colors,
                    pic_r,
                    Some(av),
                    false,
                    false,
                    false,
                    false,
                    opacity,
                );
            } else if let Some(ic) = ic_opt {
                if let Some(img) = self.assets.theme_icon(ic, SUMMARY_PICTURE_SIZE as i32) {
                    canvas.blit_premul_bgra(pic_r.x, pic_r.y, pic_r.w, pic_r.h, &img, opacity);
                }
            } else if let Some(img) = self
                .assets
                .theme_icon("preferences-desktop-user", SUMMARY_PICTURE_SIZE as i32)
            {
                canvas.blit_premul_bgra(pic_r.x, pic_r.y, pic_r.w, pic_r.h, &img, opacity);
            }

            let t_lines = wrap_text(fonts, &it_title, text_w, 14.0, true, None, false);
            let d_lines = wrap_text(fonts, &it_det, text_w, 12.0, false, None, false);
            let th = (t_lines.len().max(1) as f32) * line_height(14.0);
            let dh = (d_lines.len().max(1) as f32) * line_height(12.0);
            let ty = ry + ((ih - (th + ROW_TEXT_GAP + dh)) * 0.5).round();
            draw_wrapped_text(
                canvas,
                fonts,
                &t_lines,
                Rect::new(card.x + left_text, ty, text_w, th),
                14.0,
                true,
                TextAlign::Left,
                with_opacity(colors.text, opacity),
            );
            draw_wrapped_text(
                canvas,
                fonts,
                &d_lines,
                Rect::new(card.x + left_text, ty + th + ROW_TEXT_GAP, text_w, dh),
                12.0,
                false,
                TextAlign::Left,
                with_opacity(colors.disabled_text, opacity),
            );

            if sep {
                canvas.fill_rounded_rect(
                    card.x + left_text,
                    ry + ih - 1.0,
                    (card.w - CARD_PADDING - left_text).max(0.0),
                    1.0,
                    0.0,
                    with_opacity(colors.separator, opacity),
                );
            }
            ry += ih;
        }

        let callout_r = Rect::new(content.x, card.y + card.h + SUMMARY_GAP, content.w, callout_h);
        draw_callout(
            canvas,
            fonts,
            &mut self.assets,
            colors,
            callout_r,
            &warn_text,
            is_warning,
            opacity,
        );
    }

    fn draw_progress_page(
        &mut self,
        dx: f32,
        opacity: f32,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let title = tr(lang, "Installing RageOS");
        let stage_text = match self.progress_stage.as_str() {
            STAGE_COPY => tr(lang, "Copying the system…"),
            STAGE_CONFIGURE => tr(lang, "Setting up your account and settings…"),
            STAGE_BOOTLOADER => tr(lang, "Installing the boot loader…"),
            STAGE_FINISH => tr(lang, "Finishing…"),
            _ => tr(lang, "Preparing the disk…"),
        };
        let ch = PROGRESS_HEIGHT + PROGRESS_GAP + line_height(13.0);
        let layout = compute_page_layout(
            fonts,
            true,
            Some((LOGO_WIDTH, LOGO_HEIGHT)),
            title,
            "",
            CONTENT_WIDTH,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout, true, None, true, None, opacity, canvas, fonts, colors,
        );

        let content = layout.content_rect;
        let bar_w = PROGRESS_WIDTH.min(content.w);
        let bar_r = Rect::new(
            content.x + ((content.w - bar_w) * 0.5).round(),
            content.y,
            bar_w,
            PROGRESS_HEIGHT,
        );
        draw_progress_bar(canvas, colors, bar_r, self.progress_fraction, opacity);

        let sw = fonts.measure_width(stage_text, 13.0);
        let st_y = content.y + PROGRESS_HEIGHT + PROGRESS_GAP;
        canvas.draw_text(
            fonts,
            stage_text,
            content.x + (content.w - sw) * 0.5,
            baseline_in(st_y, line_height(13.0), 13.0),
            13.0,
            with_opacity(colors.disabled_text, opacity),
        );

        // Bottom centered hint aligned with the footer row
        let hint = tr(lang, "Keep the computer on until the installation is complete.");
        let hw = fonts.measure_width(hint, 12.0);
        let hy = WINDOW_HEIGHT - WINDOW_MARGIN - BUTTON_HEIGHT;
        canvas.draw_text(
            fonts,
            hint,
            ((WINDOW_WIDTH - hw) * 0.5) + dx,
            baseline_in(hy, BUTTON_HEIGHT, 12.0),
            12.0,
            with_opacity(colors.disabled_text, opacity),
        );
    }

    fn draw_result_page(
        &mut self,
        dx: f32,
        opacity: f32,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let (badge, title, sub) = if self.succeeded {
            (
                ("check", colors.accent_green),
                tr(lang, "RageOS Is Installed").to_string(),
                tr(
                    lang,
                    "Restart the computer and remove the installation medium to start using RageOS.",
                )
                .to_string(),
            )
        } else {
            (
                ("close", colors.accent_red),
                tr(lang, "The Installation Failed").to_string(),
                fmt(
                    tr(
                        lang,
                        "RageOS could not be installed. The details are in {path}.",
                    ),
                    &[("path", INSTALL_LOG_PATH)],
                ),
            )
        };

        let err_lines = if self.succeeded || self.install_error.is_empty() {
            Vec::new()
        } else {
            wrap_text(
                fonts,
                &self.install_error,
                CONTENT_WIDTH - 2.0 * CARD_PADDING,
                12.0,
                false,
                Some(8),
                true,
            )
        };
        let ch = if err_lines.is_empty() {
            0.0
        } else {
            err_lines.len() as f32 * line_height(12.0) + 2.0 * ERROR_PADDING
        };

        let layout = compute_page_layout(
            fonts,
            true,
            Some((BADGE_SIZE, BADGE_SIZE)),
            &title,
            &sub,
            CONTENT_WIDTH,
            ch,
            dx,
        );
        self.draw_page_header(
            &layout,
            true,
            None,
            false,
            Some(badge),
            opacity,
            canvas,
            fonts,
            colors,
        );

        if !err_lines.is_empty() {
            let card = layout.content_rect;
            draw_card(canvas, colors, card, None, opacity);
            draw_wrapped_text(
                canvas,
                fonts,
                &err_lines,
                Rect::new(
                    card.x + CARD_PADDING,
                    card.y + ERROR_PADDING,
                    card.w - 2.0 * CARD_PADDING,
                    card.h - 2.0 * ERROR_PADDING,
                ),
                12.0,
                false,
                TextAlign::Left,
                with_opacity(colors.disabled_text, opacity),
            );
        }
    }

    fn draw_footer(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        let lang = self.lang();
        let no_overlay = matches!(self.modal, ActiveModal::None) && !self.avatar_picker_open;
        let y = WINDOW_HEIGHT - WINDOW_MARGIN - BUTTON_HEIGHT;

        let show_primary = self.step != Step::Progress;
        let show_back = !matches!(self.step, Step::Language | Step::Progress | Step::Result);
        let (other_label, other_enabled): (Option<&str>, bool) = match self.step {
            Step::Welcome => (Some(tr(lang, "Try RageOS")), true),
            Step::Disk => (
                Some(tr(lang, "Partition Manually")),
                self.selected_disk().is_some(),
            ),
            Step::Result => (
                Some(if self.succeeded {
                    tr(lang, "Keep Trying")
                } else {
                    tr(lang, "Close")
                }),
                true,
            ),
            _ => (None, false),
        };

        let primary_label = match self.step {
            Step::Summary => {
                if self.manual {
                    tr(lang, "Install")
                } else {
                    tr(lang, "Erase Disk and Install")
                }
            }
            Step::Result => {
                if self.succeeded {
                    tr(lang, "Restart Now")
                } else {
                    tr(lang, "Try Again")
                }
            }
            _ => tr(lang, "Continue"),
        };
        let primary_destructive = self.step == Step::Summary && self.summary_erases();
        let primary_enabled = self.primary_enabled();

        let mut right = WINDOW_WIDTH - WINDOW_MARGIN;
        if show_primary {
            let pw = dialog_button_width(fonts, primary_label, BUTTON_MIN_WIDTH);
            let r = Rect::new(right - pw, y, pw, BUTTON_HEIGHT);
            draw_dialog_button(
                canvas,
                fonts,
                colors,
                r,
                primary_label,
                true,
                primary_destructive,
                primary_enabled,
                no_overlay && r.contains(ui.pointer_x, ui.pointer_y),
                self.pressed == Some(HitTarget::FooterPrimary),
            );
            if primary_enabled {
                self.hits.push((HitTarget::FooterPrimary, r));
            }
            right -= pw + BUTTON_SPACING;
        }
        if show_back {
            let bl = tr(lang, "Back");
            let bw = dialog_button_width(fonts, bl, BUTTON_MIN_WIDTH);
            let r = Rect::new(right - bw, y, bw, BUTTON_HEIGHT);
            draw_dialog_button(
                canvas,
                fonts,
                colors,
                r,
                bl,
                false,
                false,
                true,
                no_overlay && r.contains(ui.pointer_x, ui.pointer_y),
                self.pressed == Some(HitTarget::FooterBack),
            );
            self.hits.push((HitTarget::FooterBack, r));
        }
        if let Some(ol) = other_label {
            let ow = dialog_button_width(fonts, ol, BUTTON_MIN_WIDTH);
            let r = Rect::new(WINDOW_MARGIN, y, ow, BUTTON_HEIGHT);
            draw_dialog_button(
                canvas,
                fonts,
                colors,
                r,
                ol,
                false,
                false,
                other_enabled,
                no_overlay && r.contains(ui.pointer_x, ui.pointer_y),
                self.pressed == Some(HitTarget::FooterOther),
            );
            if other_enabled {
                self.hits.push((HitTarget::FooterOther, r));
            }
        }
    }

    fn draw_modal(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        colors: &InstallerColors,
    ) {
        let modal = self.modal.clone();
        if matches!(modal, ActiveModal::None) {
            return;
        }
        let lang = self.lang();
        // Subtle scrim matching translucent modal overlay
        fill_shaped(
            canvas,
            Rect::new(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
            colors.window_radius,
            colors.continuous_corners,
            Color::from_rgba8(0, 0, 0, if colors.dark { 120 } else { 76 }),
        );
        self.hits.push((
            HitTarget::ModalBackdrop,
            Rect::new(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
        ));

        let dlg_bg = if colors.dark {
            Color::from_rgb_hex(0x343436)
        } else {
            Color::from_rgb_hex(0xFFFFFF)
        };

        match modal {
            ActiveModal::None => {}
            ActiveModal::ConfirmNewTable => {
                let dw = 310.0;
                let title = tr(lang, "Create a new partition table?");
                let disk = self.plan.layout().disk.clone();
                let body = fmt(
                    tr(
                        lang,
                        "Every partition on {disk} will be deleted when RageOS is installed.",
                    ),
                    &[("disk", &disk)],
                );
                let tw = dw - 44.0;
                let t_lines = wrap_text(fonts, title, tw, 14.0, true, None, false);
                let b_lines = wrap_text(fonts, &body, tw, 13.0, false, None, false);
                let th = t_lines.len() as f32 * line_height(14.0);
                let bh = b_lines.len() as f32 * line_height(13.0);
                let confirm_lbl = tr(lang, "New Partition Table");
                let cancel_lbl = tr(lang, "Cancel");
                let side_by_side = fonts.measure_width(confirm_lbl, 13.0) + 24.0 <= (dw - 40.0) * 0.5;
                let btn_h = 30.0;
                let btn_block = if side_by_side {
                    btn_h
                } else {
                    btn_h * 2.0 + 8.0
                };
                let dh = 20.0 + th + 10.0 + bh + 18.0 + btn_block + 16.0;
                let dx = ((WINDOW_WIDTH - dw) * 0.5).round();
                let dy = ((WINDOW_HEIGHT - dh) * 0.5).round();
                let rect = Rect::new(dx, dy, dw, dh);

                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, 14.0, 12);
                fill_shaped(canvas, rect, 14.0, colors.continuous_corners, dlg_bg);
                stroke_shaped(
                    canvas,
                    rect,
                    14.0,
                    1.0,
                    colors.continuous_corners,
                    colors.separator,
                );

                draw_wrapped_text(
                    canvas,
                    fonts,
                    &t_lines,
                    Rect::new(rect.x + 22.0, rect.y + 20.0, tw, th),
                    14.0,
                    true,
                    TextAlign::Left,
                    colors.text,
                );
                draw_wrapped_text(
                    canvas,
                    fonts,
                    &b_lines,
                    Rect::new(rect.x + 22.0, rect.y + 20.0 + th + 10.0, tw, bh),
                    13.0,
                    false,
                    TextAlign::Left,
                    colors.disabled_text,
                );

                let by = rect.y + 20.0 + th + 10.0 + bh + 18.0;
                if side_by_side {
                    let bw = (dw - 40.0) * 0.5;
                    let c_r = Rect::new(rect.x + 16.0, by, bw, btn_h);
                    let a_r = Rect::new(rect.x + 24.0 + bw, by, bw, btn_h);
                    draw_dialog_button(
                        canvas,
                        fonts,
                        colors,
                        c_r,
                        cancel_lbl,
                        false,
                        false,
                        true,
                        c_r.contains(ui.pointer_x, ui.pointer_y),
                        self.pressed == Some(HitTarget::ModalCancel),
                    );
                    draw_dialog_button(
                        canvas,
                        fonts,
                        colors,
                        a_r,
                        confirm_lbl,
                        true,
                        true,
                        true,
                        a_r.contains(ui.pointer_x, ui.pointer_y),
                        self.pressed == Some(HitTarget::ModalAccept),
                    );
                    self.hits.push((HitTarget::ModalCancel, c_r));
                    self.hits.push((HitTarget::ModalAccept, a_r));
                } else {
                    let full = dw - 32.0;
                    let a_r = Rect::new(rect.x + 16.0, by, full, btn_h);
                    let c_r = Rect::new(rect.x + 16.0, by + btn_h + 8.0, full, btn_h);
                    draw_dialog_button(
                        canvas,
                        fonts,
                        colors,
                        a_r,
                        confirm_lbl,
                        true,
                        true,
                        true,
                        a_r.contains(ui.pointer_x, ui.pointer_y),
                        self.pressed == Some(HitTarget::ModalAccept),
                    );
                    draw_dialog_button(
                        canvas,
                        fonts,
                        colors,
                        c_r,
                        cancel_lbl,
                        false,
                        false,
                        true,
                        c_r.contains(ui.pointer_x, ui.pointer_y),
                        self.pressed == Some(HitTarget::ModalCancel),
                    );
                    self.hits.push((HitTarget::ModalAccept, a_r));
                    self.hits.push((HitTarget::ModalCancel, c_r));
                }
            }
            ActiveModal::PartitionEditor(ed) => {
                let dw = 420.0;
                let row_h = 44.0;
                let field_h = 32.0;
                let rows = if ed.mode == EditorMode::EditNew { 2.0 } else { 3.0 };
                let dh = 44.0 + rows * row_h + 12.0 + field_h + 16.0;
                let dx = ((WINDOW_WIDTH - dw) * 0.5).round();
                let dy = ((WINDOW_HEIGHT - dh) * 0.5).round();
                let rect = Rect::new(dx, dy, dw, dh);

                canvas.draw_shadow(rect.x, rect.y, rect.w, rect.h, 14.0, 14);
                fill_shaped(canvas, rect, 14.0, colors.continuous_corners, dlg_bg);
                stroke_shaped(
                    canvas,
                    rect,
                    14.0,
                    1.0,
                    colors.continuous_corners,
                    colors.separator,
                );

                // Dialog header title
                let tw = fonts.measure_width_bold(&ed.title, 13.0);
                canvas.draw_text_bold(
                    fonts,
                    &ed.title,
                    rect.x + (rect.w - tw) * 0.5,
                    baseline_in(rect.y, 44.0, 13.0),
                    13.0,
                    colors.text,
                );

                let pad = 16.0;
                let inner_x = rect.x + pad;
                let inner_w = rect.w - 2.0 * pad;
                let cap_w = 120.0_f32
                    .max(fonts.measure_width(tr(lang, "Size"), 13.0) + 12.0)
                    .max(fonts.measure_width(tr(lang, "Use as"), 13.0) + 12.0)
                    .max(fonts.measure_width(tr(lang, "File system"), 13.0) + 12.0);
                let field_x = inner_x + cap_w;
                let field_w = (inner_w - cap_w).max(120.0);
                let mut y = rect.y + 44.0;

                if ed.mode == EditorMode::Add {
                    canvas.draw_text(
                        fonts,
                        tr(lang, "Size"),
                        inner_x,
                        baseline_in(y, row_h, 13.0),
                        13.0,
                        colors.disabled_text,
                    );
                    let sr = Rect::new(
                        field_x,
                        y + ((row_h - field_h) * 0.5).round(),
                        (field_w - 40.0).max(60.0),
                        field_h,
                    );
                    let bios = ed.uses.get(ed.use_idx).map(String::as_str) == Some(MOUNT_BIOS_BOOT);
                    fill_shaped(canvas, sr, 8.0, colors.continuous_corners, colors.alt_bg);
                    if self.focused == FocusField::ModalSize && !bios {
                        stroke_shaped(canvas, sr, 8.0, 1.2, colors.continuous_corners, colors.highlight);
                    }
                    let vis = tail_fit_text(fonts, &ed.size_text, sr.w - 18.0, 13.0);
                    canvas.draw_text(
                        fonts,
                        &vis,
                        sr.x + 10.0,
                        baseline_in(sr.y, sr.h, 13.0),
                        13.0,
                        with_opacity(colors.text, if bios { 0.5 } else { 1.0 }),
                    );
                    if self.focused == FocusField::ModalSize && !bios {
                        let cx = sr.x + 10.0 + fonts.measure_width(&vis, 13.0) + 1.0;
                        canvas.fill_rounded_rect(cx, sr.y + 7.0, 1.5, sr.h - 14.0, 0.75, colors.highlight);
                    }
                    canvas.draw_text(
                        fonts,
                        "GB",
                        inner_x + inner_w - 30.0,
                        baseline_in(y, row_h, 13.0),
                        13.0,
                        colors.text,
                    );
                    if !bios {
                        self.hits.push((HitTarget::ModalSizeField, sr));
                    }
                    y += row_h;
                }

                // Use as ComboBox
                canvas.draw_text(
                    fonts,
                    tr(lang, "Use as"),
                    inner_x,
                    baseline_in(y, row_h, 13.0),
                    13.0,
                    colors.disabled_text,
                );
                let use_r = Rect::new(field_x, y + ((row_h - field_h) * 0.5).round(), field_w, field_h);
                fill_shaped(canvas, use_r, 8.0, colors.continuous_corners, colors.alt_bg);
                let cur_use = ed
                    .uses
                    .get(ed.use_idx)
                    .map(|u| mount_point_name(u, lang))
                    .unwrap_or_default();
                let u_el = fonts.elide_text(&cur_use, use_r.w - 32.0, 13.0, false);
                canvas.draw_text(
                    fonts,
                    &u_el,
                    use_r.x + 10.0,
                    baseline_in(use_r.y, use_r.h, 13.0),
                    13.0,
                    colors.text,
                );
                draw_glyph_icon(
                    canvas,
                    use_r.x + use_r.w - 14.0,
                    use_r.y + use_r.h * 0.5,
                    12.0,
                    IconKind::ChevronDown,
                    colors.disabled_text,
                );
                self.hits.push((HitTarget::ModalUseCombo, use_r));
                y += row_h;

                // File system ComboBox
                canvas.draw_text(
                    fonts,
                    tr(lang, "File system"),
                    inner_x,
                    baseline_in(y, row_h, 13.0),
                    13.0,
                    colors.disabled_text,
                );
                let fs_r = Rect::new(field_x, y + ((row_h - field_h) * 0.5).round(), field_w, field_h);
                let fs_op = if ed.fs_enabled { 1.0 } else { 0.5 };
                fill_shaped(
                    canvas,
                    fs_r,
                    8.0,
                    colors.continuous_corners,
                    with_opacity(colors.alt_bg, fs_op),
                );
                let cur_fs = ed
                    .fs_types
                    .get(ed.fs_idx)
                    .filter(|s| !s.is_empty())
                    .map(String::as_str)
                    .unwrap_or("—");
                canvas.draw_text(
                    fonts,
                    cur_fs,
                    fs_r.x + 10.0,
                    baseline_in(fs_r.y, fs_r.h, 13.0),
                    13.0,
                    with_opacity(colors.text, fs_op),
                );
                draw_glyph_icon(
                    canvas,
                    fs_r.x + fs_r.w - 14.0,
                    fs_r.y + fs_r.h * 0.5,
                    12.0,
                    IconKind::ChevronDown,
                    with_opacity(colors.disabled_text, fs_op),
                );
                if ed.fs_enabled {
                    self.hits.push((HitTarget::ModalFsCombo, fs_r));
                }
                y += row_h;

                // Format checkbox (EditExisting only)
                if ed.mode == EditorMode::EditExisting {
                    let chk_op = if ed.format_enabled { 1.0 } else { 0.5 };
                    let box_r = Rect::new(field_x, y + ((row_h - 18.0) * 0.5).round(), 18.0, 18.0);
                    if ed.format {
                        fill_shaped(
                            canvas,
                            box_r,
                            5.0,
                            colors.continuous_corners,
                            with_opacity(colors.highlight, chk_op),
                        );
                        draw_glyph_icon(
                            canvas,
                            box_r.x + 9.0,
                            box_r.y + 9.0,
                            11.0,
                            IconKind::Check,
                            with_opacity(Color::from_rgb_hex(0xFFFFFF), chk_op),
                        );
                    } else {
                        fill_shaped(
                            canvas,
                            box_r,
                            5.0,
                            colors.continuous_corners,
                            with_opacity(colors.window_bg, chk_op),
                        );
                        stroke_shaped(
                            canvas,
                            box_r,
                            5.0,
                            1.0,
                            colors.continuous_corners,
                            with_opacity(colors.text.with_alpha(0.28), chk_op),
                        );
                    }
                    canvas.draw_text(
                        fonts,
                        tr(lang, "Format this partition"),
                        field_x + 26.0,
                        baseline_in(y, row_h, 13.0),
                        13.0,
                        with_opacity(colors.text, chk_op),
                    );
                    if ed.format_enabled {
                        self.hits.push((
                            HitTarget::ModalFormatCheck,
                            Rect::new(field_x, y, field_w, row_h),
                        ));
                    }
                    y += row_h;
                }

                // Bottom Cancel / Add|Save buttons
                y += 12.0;
                let bw = 96.0;
                let accept_r = Rect::new(inner_x + inner_w - bw, y, bw, field_h);
                let cancel_r = Rect::new(inner_x + inner_w - 2.0 * bw - 8.0, y, bw, field_h);
                let accept_lbl = if ed.mode == EditorMode::Add {
                    tr(lang, "Add")
                } else {
                    tr(lang, "Save")
                };
                draw_dialog_button(
                    canvas,
                    fonts,
                    colors,
                    cancel_r,
                    tr(lang, "Cancel"),
                    false,
                    false,
                    true,
                    ed.open_combo == OpenCombo::None && cancel_r.contains(ui.pointer_x, ui.pointer_y),
                    self.pressed == Some(HitTarget::ModalCancel),
                );
                draw_dialog_button(
                    canvas,
                    fonts,
                    colors,
                    accept_r,
                    accept_lbl,
                    true,
                    false,
                    true,
                    ed.open_combo == OpenCombo::None && accept_r.contains(ui.pointer_x, ui.pointer_y),
                    self.pressed == Some(HitTarget::ModalAccept),
                );
                self.hits.push((HitTarget::ModalCancel, cancel_r));
                self.hits.push((HitTarget::ModalAccept, accept_r));

                // Open ComboBox dropdown menu (rendered last so it floats on top!)
                if ed.open_combo == OpenCombo::UseAs {
                    let item_h = 26.0;
                    let menu_h = ed.uses.len() as f32 * item_h + 10.0;
                    let menu_y = if use_r.y + use_r.h + 4.0 + menu_h <= WINDOW_HEIGHT - 12.0 {
                        use_r.y + use_r.h + 4.0
                    } else {
                        (use_r.y - menu_h - 4.0).max(12.0)
                    };
                    let menu_r = Rect::new(use_r.x, menu_y, use_r.w, menu_h);
                    canvas.draw_shadow(menu_r.x, menu_r.y, menu_r.w, menu_r.h, 10.0, 8);
                    fill_shaped(canvas, menu_r, 10.0, colors.continuous_corners, dlg_bg);
                    stroke_shaped(canvas, menu_r, 10.0, 1.0, colors.continuous_corners, colors.separator);
                    for (idx, u) in ed.uses.iter().enumerate() {
                        let ir = Rect::new(menu_r.x + 5.0, menu_r.y + 5.0 + idx as f32 * item_h, menu_r.w - 10.0, item_h);
                        let hov = ir.contains(ui.pointer_x, ui.pointer_y);
                        let sel = idx == ed.use_idx;
                        if hov {
                            fill_shaped(canvas, ir, 6.0, colors.continuous_corners, colors.highlight);
                        } else if sel {
                            fill_shaped(canvas, ir, 6.0, colors.continuous_corners, colors.highlight.with_alpha(0.14));
                        }
                        let fg = if hov { Color::from_rgb_hex(0xFFFFFF) } else { colors.text };
                        let label = mount_point_name(u, lang);
                        canvas.draw_text(fonts, &label, ir.x + 10.0, baseline_in(ir.y, ir.h, 12.5), 12.5, fg);
                        self.hits.push((HitTarget::ModalUseItem(idx), ir));
                    }
                } else if ed.open_combo == OpenCombo::FileSystem {
                    let item_h = 26.0;
                    let menu_h = ed.fs_types.len() as f32 * item_h + 10.0;
                    let menu_r = Rect::new(fs_r.x, fs_r.y + fs_r.h + 4.0, fs_r.w, menu_h);
                    canvas.draw_shadow(menu_r.x, menu_r.y, menu_r.w, menu_r.h, 10.0, 8);
                    fill_shaped(canvas, menu_r, 10.0, colors.continuous_corners, dlg_bg);
                    stroke_shaped(canvas, menu_r, 10.0, 1.0, colors.continuous_corners, colors.separator);
                    for (idx, fs) in ed.fs_types.iter().enumerate() {
                        let ir = Rect::new(menu_r.x + 5.0, menu_r.y + 5.0 + idx as f32 * item_h, menu_r.w - 10.0, item_h);
                        let hov = ir.contains(ui.pointer_x, ui.pointer_y);
                        let sel = idx == ed.fs_idx;
                        if hov {
                            fill_shaped(canvas, ir, 6.0, colors.continuous_corners, colors.highlight);
                        } else if sel {
                            fill_shaped(canvas, ir, 6.0, colors.continuous_corners, colors.highlight.with_alpha(0.14));
                        }
                        let fg = if hov { Color::from_rgb_hex(0xFFFFFF) } else { colors.text };
                        canvas.draw_text(fonts, fs, ir.x + 10.0, baseline_in(ir.y, ir.h, 12.5), 12.5, fg);
                        self.hits.push((HitTarget::ModalFsItem(idx), ir));
                    }
                }
            }
        }
    }

    fn edit_focused_text(&mut self, key: KeyInput) {
        match self.focused {
            FocusField::FullName => match key {
                KeyInput::Char(c) => {
                    self.full_name.push(c);
                    self.sync_suggestions_from_full_name();
                }
                KeyInput::Backspace => {
                    self.full_name.pop();
                    self.sync_suggestions_from_full_name();
                }
                KeyInput::Enter => self.focused = FocusField::UserName,
            },
            FocusField::UserName => match key {
                KeyInput::Char(c) if self.user_name.chars().count() < 32 => {
                    self.user_name.push(c);
                    self.sync_suggestions_from_user_name();
                }
                KeyInput::Backspace => {
                    self.user_name.pop();
                    self.sync_suggestions_from_user_name();
                }
                KeyInput::Enter => self.focused = FocusField::HostName,
                _ => {}
            },
            FocusField::HostName => match key {
                KeyInput::Char(c) if self.host_name.chars().count() < 63 => {
                    self.host_name.push(c);
                    self.host_name_edited = !self.host_name.is_empty();
                }
                KeyInput::Backspace => {
                    self.host_name.pop();
                    self.host_name_edited = !self.host_name.is_empty();
                }
                KeyInput::Enter => self.focused = FocusField::Password,
                _ => {}
            },
            FocusField::Password => match key {
                KeyInput::Char(c) => self.password.push(c),
                KeyInput::Backspace => {
                    self.password.pop();
                }
                KeyInput::Enter => self.focused = FocusField::ConfirmPassword,
            },
            FocusField::ConfirmPassword => match key {
                KeyInput::Char(c) => self.confirm_password.push(c),
                KeyInput::Backspace => {
                    self.confirm_password.pop();
                }
                KeyInput::Enter => {
                    if self.account_is_complete() {
                        self.primary_clicked();
                    }
                }
            },
            FocusField::TzSearch => match key {
                KeyInput::Char(c) => {
                    self.tz_query.push(c);
                    self.filter_timezones();
                }
                KeyInput::Backspace => {
                    self.tz_query.pop();
                    self.filter_timezones();
                }
                KeyInput::Enter => {
                    if !self.tz_query.trim().is_empty() {
                        if let Some(&first) = self.tz_shown.first() {
                            self.zone_selected = Some(first);
                        }
                    }
                }
            },
            FocusField::ModalSize => {
                if let ActiveModal::PartitionEditor(ed) = &mut self.modal {
                    match key {
                        KeyInput::Char(c) if c.is_ascii_digit() || c == '.' => {
                            if c != '.' || !ed.size_text.contains('.') {
                                ed.size_text.push(c);
                                ed.size_edited = true;
                            }
                        }
                        KeyInput::Backspace => {
                            ed.size_text.pop();
                            ed.size_edited = true;
                        }
                        KeyInput::Enter => self.accept_modal(),
                        _ => {}
                    }
                }
            }
            FocusField::None => {
                if key == KeyInput::Enter {
                    if !matches!(self.modal, ActiveModal::None) {
                        self.accept_modal();
                    } else if self.primary_enabled() {
                        self.primary_clicked();
                    }
                }
            }
        }
    }

    fn sync_suggestions_from_full_name(&mut self) {
        if !self.user_name_edited {
            self.user_name = suggested_user_name(&self.full_name);
        }
        if !self.host_name_edited {
            self.host_name = suggested_host_name(&self.user_name);
        }
    }

    fn sync_suggestions_from_user_name(&mut self) {
        self.user_name_edited = !self.user_name.is_empty();
        if !self.host_name_edited {
            self.host_name = suggested_host_name(&self.user_name);
        }
    }
}

impl RageApp for InstallerApp {
    fn title(&self) -> &str {
        tr(self.lang(), "Install RageOS")
    }

    fn app_id(&self) -> &str {
        "org.rageos.Installer"
    }

    fn theme(&self) -> &RageTheme {
        &self.theme
    }

    fn fixed_size(&self) -> Option<(u32, u32)> {
        Some((WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32))
    }

    fn hover_motion_needs_redraw(&mut self, _px: f32, _py: f32, _w: f32, _h: f32) -> bool {
        true
    }

    fn allow_close(&self) -> bool {
        !(self.step == Step::Progress && self.install_rx.is_some())
    }

    fn take_window_op(&mut self) -> Option<WindowOp> {
        self.pending_window_op.take()
    }

    fn on_theme_sync(&mut self, snap: ThemeSnapshot) {
        if !self.demo_mode {
            apply_theme_snapshot(&mut self.theme, &snap);
        }
    }

    fn custom_animating(&self) -> bool {
        self.transition.is_some() || self.install_rx.is_some()
    }

    fn has_active_text_caret(&self) -> bool {
        self.focused == FocusField::TzSearch
    }

    fn view(&mut self, _ctx: &UiContext) -> Vec<Widget> {
        Vec::new()
    }

    fn on_action(&mut self, _action: WidgetAction) {}

    fn custom_draw(
        &mut self,
        canvas: &mut Canvas<'_>,
        fonts: &mut FontCache,
        ui: &UiInteraction,
        width: f32,
        height: f32,
    ) -> bool {
        self.poll_install();
        self.hits.clear();
        self.scroll_target = None;

        let colors = InstallerColors::from_theme(&self.theme);
        draw_window_frame(canvas, &colors, width, height);

        let trans_state = self.transition.as_ref().map(|tr| {
            let elapsed_ms = tr.started.elapsed().as_secs_f32() * 1000.0;
            let raw_t = (elapsed_ms / 300.0).clamp(0.0, 1.0);
            let eased = Easing::OutCubic.evaluate(raw_t);
            (tr.from, tr.direction, raw_t, eased)
        });
        if let Some((_, _, raw_t, _)) = trans_state {
            if raw_t >= 1.0 {
                self.transition = None;
            }
        }

        if let Some((from_step, dir, raw_t, eased)) = trans_state {
            if raw_t < 1.0 {
                self.draw_step(
                    from_step,
                    -dir * SLIDE_DISTANCE * eased,
                    1.0 - eased,
                    false,
                    canvas,
                    fonts,
                    ui,
                    &colors,
                );
                let cur = self.step;
                self.draw_step(
                    cur,
                    dir * SLIDE_DISTANCE * (1.0 - eased),
                    eased,
                    true,
                    canvas,
                    fonts,
                    ui,
                    &colors,
                );
            } else {
                let cur = self.step;
                self.draw_step(cur, 0.0, 1.0, true, canvas, fonts, ui, &colors);
            }
        } else {
            let cur = self.step;
            self.draw_step(cur, 0.0, 1.0, true, canvas, fonts, ui, &colors);
        }

        self.draw_footer(canvas, fonts, ui, &colors);
        self.draw_modal(canvas, fonts, ui, &colors);
        draw_window_border(canvas, &colors, width, height);
        true
    }

    fn custom_pointer_press(&mut self, px: f32, py: f32, _w: f32, _h: f32) -> bool {
        // Search top-most hit target first
        let hit = self
            .hits
            .iter()
            .rev()
            .find(|(_, rect)| rect.contains(px, py))
            .map(|(t, _)| *t);

        if self.avatar_picker_open {
            match hit {
                Some(HitTarget::AvatarChoice(_)) | Some(HitTarget::AvatarButton) => {
                    self.pressed = hit;
                    return true;
                }
                _ => {
                    self.avatar_picker_open = false;
                    return true;
                }
            }
        }

        match hit {
            Some(HitTarget::AccountField(f)) => {
                self.focused = f;
                self.pressed = None;
                true
            }
            Some(HitTarget::TzSearchField) => {
                self.focused = FocusField::TzSearch;
                self.pressed = None;
                true
            }
            Some(HitTarget::TzSearchClear) => {
                self.activate(HitTarget::TzSearchClear);
                self.pressed = None;
                true
            }
            Some(HitTarget::ModalSizeField) => {
                self.activate(HitTarget::ModalSizeField);
                self.pressed = None;
                true
            }
            Some(HitTarget::ModalUseCombo)
            | Some(HitTarget::ModalUseItem(_))
            | Some(HitTarget::ModalFsCombo)
            | Some(HitTarget::ModalFsItem(_))
            | Some(HitTarget::ModalFormatCheck)
            | Some(HitTarget::ModalBackdrop) => {
                self.activate(hit.unwrap());
                self.pressed = None;
                true
            }
            Some(target) => {
                self.pressed = Some(target);
                true
            }
            None => {
                self.focused = FocusField::None;
                self.pressed = None;
                self.pending_window_op = Some(WindowOp::Move);
                true
            }
        }
    }

    fn custom_pointer_release(&mut self, px: f32, py: f32, _w: f32, _h: f32) -> bool {
        let Some(pressed) = self.pressed.take() else {
            return false;
        };
        let still_inside = self
            .hits
            .iter()
            .rev()
            .find(|(t, _)| *t == pressed)
            .is_some_and(|(_, r)| r.contains(px, py));
        if still_inside {
            self.activate(pressed);
        }
        true
    }

    fn on_scroll_at(&mut self, delta_y: f64, px: f32, py: f32) {
        let Some((kind, rect, max_scroll)) = self.scroll_target else {
            return;
        };
        if !rect.contains(px, py) || !matches!(self.modal, ActiveModal::None) || self.avatar_picker_open {
            return;
        }
        let d = delta_y as f32;
        match kind {
            ScrollKind::Language => {
                self.lang_scroll = (self.lang_scroll + d).clamp(0.0, max_scroll);
            }
            ScrollKind::DiskList => {
                self.disk_scroll = (self.disk_scroll + d).clamp(0.0, max_scroll);
            }
            ScrollKind::PartitionList => {
                self.part_scroll = (self.part_scroll + d).clamp(0.0, max_scroll);
            }
            ScrollKind::TimeZoneList => {
                self.tz_scroll = (self.tz_scroll + d).clamp(0.0, max_scroll);
            }
        }
    }

    fn on_shortcut_key_ex(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        shift: bool,
        _focused_input: Option<&str>,
    ) -> bool {
        if sym == Keysym::Escape {
            if self.avatar_picker_open {
                self.avatar_picker_open = false;
                return true;
            }
            if !matches!(self.modal, ActiveModal::None) {
                self.modal = ActiveModal::None;
                self.focused = FocusField::None;
                return true;
            }
            return false;
        }
        if ctrl && (sym == Keysym::v || sym == Keysym::V) && self.focused != FocusField::None {
            if let Some(clip) = clipboard_get() {
                for ch in clip.chars().filter(|c| !c.is_control()) {
                    self.edit_focused_text(KeyInput::Char(ch));
                }
            }
            return true;
        }
        if sym == Keysym::Tab && self.step == Step::Account && matches!(self.modal, ActiveModal::None) {
            let order = [
                FocusField::FullName,
                FocusField::UserName,
                FocusField::HostName,
                FocusField::Password,
                FocusField::ConfirmPassword,
            ];
            let idx = order.iter().position(|&f| f == self.focused).unwrap_or(0);
            let next = if shift {
                (idx + order.len() - 1) % order.len()
            } else {
                (idx + 1) % order.len()
            };
            self.focused = order[next];
            return true;
        }
        if sym == Keysym::Up || sym == Keysym::Down {
            if self.step == Step::Language {
                if sym == Keysym::Up && self.lang_idx > 0 {
                    self.lang_idx -= 1;
                } else if sym == Keysym::Down && self.lang_idx + 1 < LANGUAGES.len() {
                    self.lang_idx += 1;
                }
                return true;
            }
            if self.step == Step::Partition && matches!(self.modal, ActiveModal::None) && !self.part_entries.is_empty() {
                let cur = self.part_selected.unwrap_or(0);
                self.part_selected = Some(if sym == Keysym::Up {
                    cur.saturating_sub(1)
                } else {
                    (cur + 1).min(self.part_entries.len() - 1)
                });
                return true;
            }
        }
        false
    }

    fn on_text_input(&mut self, _input_id: &str, key: KeyInput) {
        self.edit_focused_text(key);
    }
}

fn render_offscreen_png(
    app: &mut InstallerApp,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let w = WINDOW_WIDTH as i32;
    let h = WINDOW_HEIGHT as i32;
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let mut fonts = FontCache::new();
    let ui = UiInteraction::default();
    {
        let mut canvas = Canvas::new(w, h, &mut bgra);
        canvas.clear(Color::from_rgba8(0, 0, 0, 0));
        app.custom_draw(&mut canvas, &mut fonts, &ui, WINDOW_WIDTH, WINDOW_HEIGHT);
    }
    // Convert premultiplied BGRA to straight RGBA for PNG encoding
    let mut rgba = vec![0u8; bgra.len()];
    for (src, dst) in bgra.as_chunks::<4>().0.iter().zip(rgba.as_chunks_mut::<4>().0) {
        let a = src[3];
        if a == 0 {
            dst.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        } else {
            let af = a as f32 / 255.0;
            dst[0] = ((src[2] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            dst[1] = ((src[1] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            dst[2] = ((src[0] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            dst[3] = a;
        }
    }
    rage_ui::save_rgba_png(path, w as u32, h as u32, &rgba, false)
        .map_err(|e| std::io::Error::other(e).into())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut preview_step: Option<String> = None;
    let mut force_dark = false;
    let mut force_lang: Option<String> = None;
    let mut render_png: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(v) = args[i].strip_prefix("--preview=") {
            preview_step = Some(v.to_string());
        } else if args[i] == "--preview" && i + 1 < args.len() {
            preview_step = Some(args[i + 1].clone());
            i += 1;
        } else if args[i] == "--dark" {
            force_dark = true;
        } else if let Some(v) = args[i].strip_prefix("--lang=") {
            force_lang = Some(v.to_string());
        } else if let Some(v) = args[i].strip_prefix("--render-png=") {
            render_png = Some(PathBuf::from(v));
        }
        i += 1;
    }

    let mut app = InstallerApp::new(preview_step.as_deref(), force_dark, force_lang.as_deref());
    if let Some(png_path) = render_png {
        return render_offscreen_png(&mut app, &png_path);
    }
    run_app(app, WINDOW_WIDTH as u32, WINDOW_HEIGHT as u32)
}
