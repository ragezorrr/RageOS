//! Disk discovery, partition layout parsing, and in-memory manual `PartitionPlan`.

use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

use crate::i18n::{fmt, tr};

pub const MIB: u64 = 1 << 20;
pub const MINIMUM_ROOT_SIZE: u64 = 12_000_000_000;
pub const MINIMUM_ESP_SIZE: u64 = 32 * MIB;
pub const ESP_SIZE: u64 = 512 * MIB;
pub const GB: u64 = 1_000_000_000;

pub const MOUNT_SWAP: &str = "swap";
pub const MOUNT_BIOS_BOOT: &str = "bios-boot";
const BIOS_BOOT_TYPE: &str = "21686148-6449-6e6f-744e-656564454649";

pub const MOUNT_POINTS: &[&str] = &[
    "/",
    "/boot/efi",
    "/home",
    "/boot",
    "/var",
    "/opt",
    "/srv",
    "/tmp",
    MOUNT_SWAP,
    MOUNT_BIOS_BOOT,
];

pub const FILE_SYSTEMS: &[&str] = &["ext4", "btrfs", "xfs", "vfat", "swap"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub path: String,
    pub model: String,
    pub size: u64,
    pub removable: bool,
}

impl DiskInfo {
    pub fn display_name(&self) -> &str {
        if self.model.is_empty() {
            &self.path
        } else {
            &self.model
        }
    }

    pub fn is_usable(&self) -> bool {
        self.size >= MINIMUM_ROOT_SIZE
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingPartition {
    pub number: i32,
    pub path: String,
    pub start: u64,
    pub size: u64,
    pub part_type: String,
    pub fs_type: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskLayout {
    pub disk: String,
    pub size: u64,
    pub sector_size: u64,
    /// `"gpt"`, `"dos"`, or empty when no partition table exists.
    pub table: String,
    pub partitions: Vec<ExistingPartition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedPartition {
    /// `0` for a new partition.
    pub number: i32,
    pub start: u64,
    pub size: u64,
    pub mount_point: String,
    pub format: bool,
    pub fs_type: String,
    pub path: String,
    pub label: String,
    pub existing_fs_type: String,
    pub part_type: String,
}

impl PlannedPartition {
    pub fn is_new(&self) -> bool {
        self.number == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreeRegion {
    pub start: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartitionPlan {
    layout: DiskLayout,
    new_table: bool,
    deleted: Vec<i32>,
    partitions: Vec<PlannedPartition>,
}

fn align_up(value: u64) -> u64 {
    value.saturating_add(MIB - 1) / MIB * MIB
}

fn align_down(value: u64) -> u64 {
    value / MIB * MIB
}

pub fn can_keep_mount(mount_point: &str) -> bool {
    matches!(mount_point, "/home" | "/boot/efi" | MOUNT_SWAP)
}

fn is_linux_fs(fs_type: &str) -> bool {
    matches!(fs_type, "ext4" | "btrfs" | "xfs")
}

impl PartitionPlan {
    pub fn new(layout: DiskLayout) -> Self {
        let mut partitions: Vec<PlannedPartition> = layout
            .partitions
            .iter()
            .map(|existing| PlannedPartition {
                number: existing.number,
                start: existing.start,
                size: existing.size,
                mount_point: String::new(),
                format: false,
                fs_type: existing.fs_type.clone(),
                path: existing.path.clone(),
                label: existing.label.clone(),
                existing_fs_type: existing.fs_type.clone(),
                part_type: existing.part_type.clone(),
            })
            .collect();
        partitions.sort_by_key(|p| p.start);
        Self {
            layout,
            new_table: false,
            deleted: Vec::new(),
            partitions,
        }
    }

    /// Standard whole-disk automatic plan (GPT + 512 MiB ESP or 1 MiB BIOS boot + ext4 root).
    pub fn erase_disk(layout: DiskLayout, uefi: bool) -> Self {
        let mut plan = Self::new(layout);
        plan.clear_table();
        let start = plan.first_usable();
        if uefi {
            plan.add(start, ESP_SIZE, "/boot/efi".into(), "vfat".into());
        } else {
            plan.add(start, MIB, MOUNT_BIOS_BOOT.into(), String::new());
        }
        if let Some(rest) = plan.free_regions().last().copied() {
            plan.add(rest.start, rest.size, "/".into(), "ext4".into());
        }
        plan
    }

    pub fn layout(&self) -> &DiskLayout {
        &self.layout
    }

    pub fn has_new_table(&self) -> bool {
        self.new_table
    }

    pub fn table(&self) -> &str {
        if self.new_table {
            "gpt"
        } else {
            &self.layout.table
        }
    }

    pub fn partitions(&self) -> &[PlannedPartition] {
        &self.partitions
    }

    pub fn deleted(&self) -> &[i32] {
        &self.deleted
    }

    fn first_usable(&self) -> u64 {
        MIB
    }

    fn last_usable(&self) -> u64 {
        let end = if self.table() == "gpt" {
            self.layout.size.saturating_sub(MIB)
        } else {
            self.layout.size
        };
        align_down(end)
    }

    pub fn free_regions(&self) -> Vec<FreeRegion> {
        let mut regions = Vec::new();
        if self.table().is_empty() || self.layout.size <= MIB {
            return regions;
        }
        let last = self.last_usable();
        let mut cursor = self.first_usable();
        let mut add_gap = |from: u64, to: u64| {
            let start = align_up(from);
            let end = align_down(to);
            if end > start && end - start >= MIB {
                regions.push(FreeRegion {
                    start,
                    size: end - start,
                });
            }
        };
        for p in &self.partitions {
            add_gap(cursor, p.start.min(last));
            cursor = cursor.max(p.start.saturating_add(p.size));
        }
        add_gap(cursor, last);
        regions
    }

    pub fn clear_table(&mut self) {
        self.new_table = true;
        self.deleted.clear();
        self.partitions.clear();
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.partitions.len() {
            return false;
        }
        if !self.partitions[index].is_new() {
            self.deleted.push(self.partitions[index].number);
        }
        self.partitions.remove(index);
        true
    }

    pub fn add(&mut self, start: u64, size: u64, mount_point: String, fs_type: String) -> bool {
        for region in self.free_regions() {
            let end = region.start + region.size;
            if start < region.start || start >= end {
                continue;
            }
            let aligned = align_up(start);
            if aligned >= end {
                return false;
            }
            let length = align_down(size).min(end - aligned);
            if length < MIB {
                return false;
            }
            let final_fs = if mount_point == MOUNT_BIOS_BOOT {
                String::new()
            } else {
                fs_type
            };
            let format = !final_fs.is_empty();
            self.partitions.push(PlannedPartition {
                number: 0,
                start: aligned,
                size: length,
                mount_point,
                format,
                fs_type: final_fs,
                path: String::new(),
                label: String::new(),
                existing_fs_type: String::new(),
                part_type: String::new(),
            });
            self.partitions.sort_by_key(|p| p.start);
            return true;
        }
        false
    }

    pub fn assign(
        &mut self,
        index: usize,
        mount_point: String,
        format: bool,
        mut fs_type: String,
    ) -> bool {
        let Some(part) = self.partitions.get_mut(index) else {
            return false;
        };
        part.mount_point = mount_point;
        if part.mount_point == MOUNT_BIOS_BOOT {
            fs_type.clear();
        }
        if part.is_new() {
            part.fs_type = fs_type;
            part.format = !part.fs_type.is_empty();
        } else if format && !part.mount_point.is_empty() {
            part.fs_type = fs_type;
            part.format = !part.fs_type.is_empty();
        } else {
            part.fs_type = part.existing_fs_type.clone();
            part.format = false;
        }
        true
    }

    /// Returns a translated problem description if the plan is not ready to install, or empty string if valid.
    pub fn problem(&self, uefi: bool, lang: &str) -> String {
        if self.table().is_empty() {
            return tr(lang, "The disk has no partition table. Create one first.").to_string();
        }
        if self.table() == "dos" && self.partitions.len() > 4 {
            return tr(
                lang,
                "A disk with an MBR partition table holds at most four partitions.",
            )
            .to_string();
        }

        let mut used = BTreeSet::new();
        let mut root: Option<&PlannedPartition> = None;
        let mut esp: Option<&PlannedPartition> = None;
        let mut bios_boot: Option<&PlannedPartition> = None;

        for p in &self.partitions {
            let mp = p.mount_point.as_str();
            if mp.is_empty() {
                continue;
            }
            if !MOUNT_POINTS.contains(&mp) {
                return fmt(
                    tr(lang, "“{mount}” is not a mount point the system can use."),
                    &[("mount", mp)],
                );
            }
            if !used.insert(mp) {
                return fmt(
                    tr(lang, "Two partitions are given “{mount}”."),
                    &[("mount", mp)],
                );
            }
            match mp {
                "/" => root = Some(p),
                "/boot/efi" => esp = Some(p),
                MOUNT_BIOS_BOOT => bios_boot = Some(p),
                _ => {}
            }

            if mp == MOUNT_BIOS_BOOT {
                if self.table() != "gpt" {
                    return tr(
                        lang,
                        "Only a disk with a GPT partition table needs a BIOS boot partition.",
                    )
                    .to_string();
                }
                if !p.is_new() && p.part_type != BIOS_BOOT_TYPE {
                    return tr(
                        lang,
                        "Only a new partition, or one made for it, can be the BIOS boot partition.",
                    )
                    .to_string();
                }
                continue;
            }

            if !p.format && !can_keep_mount(mp) {
                return fmt(
                    tr(lang, "The partition for “{mount}” must be formatted."),
                    &[("mount", mp)],
                );
            }
            let fits = match mp {
                "/boot/efi" => p.fs_type == "vfat",
                MOUNT_SWAP => p.fs_type == "swap",
                _ => is_linux_fs(&p.fs_type),
            };
            if !fits && p.format {
                return fmt(
                    tr(lang, "“{type}” cannot be used for “{mount}”."),
                    &[("type", &p.fs_type), ("mount", mp)],
                );
            }
            if !fits && p.fs_type.is_empty() {
                return fmt(
                    tr(
                        lang,
                        "The partition for “{mount}” holds no file system; format it to use it there.",
                    ),
                    &[("mount", mp)],
                );
            }
            if !fits {
                return fmt(
                    tr(
                        lang,
                        "The partition for “{mount}” holds “{type}”; format it to use it there.",
                    ),
                    &[("mount", mp), ("type", &p.fs_type)],
                );
            }
        }

        let Some(root) = root else {
            return fmt(
                tr(
                    lang,
                    "Choose a partition for the system: give one the mount point “{mount}”.",
                ),
                &[("mount", "/")],
            );
        };
        if root.size < MINIMUM_ROOT_SIZE {
            let min_gb = (MINIMUM_ROOT_SIZE / GB).to_string();
            return fmt(
                tr(lang, "The partition for “{mount}” needs at least {size} GB."),
                &[("mount", "/"), ("size", &min_gb)],
            );
        }
        if uefi && esp.is_none() {
            return fmt(
                tr(
                    lang,
                    "Choose an EFI system partition: give one the mount point “{mount}”.",
                ),
                &[("mount", "/boot/efi")],
            );
        }
        if let Some(e) = esp {
            if e.size < MINIMUM_ESP_SIZE {
                return tr(lang, "The EFI system partition needs at least 32 MB.").to_string();
            }
        }
        if !uefi && self.table() == "gpt" && bios_boot.is_none() {
            return tr(
                lang,
                "Add a 1 MB partition used as BIOS boot, for the boot loader.",
            )
            .to_string();
        }
        String::new()
    }

    pub fn erased_partitions(&self) -> Vec<String> {
        let mut erased = Vec::new();
        let path_of = |num: i32| -> String {
            self.layout
                .partitions
                .iter()
                .find(|p| p.number == num)
                .map(|p| p.path.clone())
                .unwrap_or_default()
        };
        if self.new_table {
            for p in &self.layout.partitions {
                erased.push(p.path.clone());
            }
        }
        for &num in &self.deleted {
            let p = path_of(num);
            if !p.is_empty() {
                erased.push(p);
            }
        }
        for p in &self.partitions {
            if !p.is_new() && p.format && !p.path.is_empty() {
                erased.push(p.path.clone());
            }
        }
        erased
    }
}

/// Returns the `sfdisk` partition type code for a mount point.
pub fn partition_type_code(mount_point: &str) -> &'static str {
    match mount_point {
        MOUNT_BIOS_BOOT => BIOS_BOOT_TYPE,
        "/boot/efi" => "U",
        MOUNT_SWAP => "S",
        _ => "L",
    }
}

/// Human-readable localized mount point label.
pub fn mount_point_name(mount_point: &str, lang: &str) -> String {
    match mount_point {
        "" => tr(lang, "Not used").to_string(),
        "/" => fmt(tr(lang, "{mount} (system)"), &[("mount", "/")]),
        "/boot/efi" => fmt(tr(lang, "{mount} (EFI system)"), &[("mount", "/boot/efi")]),
        MOUNT_SWAP => tr(lang, "Swap").to_string(),
        MOUNT_BIOS_BOOT => tr(lang, "BIOS boot").to_string(),
        other => other.to_string(),
    }
}

/// Decimal disk size formatted with non-breaking space (`476.9\u{00a0}GB`, `12.0\u{00a0}GB`).
pub fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0}\u{00a0}{}", UNITS[unit])
    } else {
        format!("{value:.1}\u{00a0}{}", UNITS[unit])
    }
}

/// Returns the mount-order indices so `/` mounts before `/boot` before `/boot/efi`, and swap last.
pub fn mount_order(mount_points: &[String]) -> Vec<usize> {
    let depth = |idx: usize| -> usize {
        let mp = &mount_points[idx];
        if mp == MOUNT_SWAP {
            1000
        } else if mp == "/" {
            0
        } else {
            mp.chars().filter(|&c| c == '/').count()
        }
    };
    let mut order: Vec<usize> = (0..mount_points.len()).collect();
    order.sort_by_key(|&idx| depth(idx));
    order
}

fn read_simplified(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

fn is_skipped_disk_name(name: &str) -> bool {
    ["loop", "ram", "zram", "sr", "fd", "dm-", "md", "nbd"]
        .iter()
        .any(|p| name.starts_with(p))
}

fn disk_of_mount(path: &str) -> String {
    let Ok(meta) = fs::metadata(path) else {
        return String::new();
    };
    let dev = meta.dev();
    let major = libc::major(dev);
    let minor = libc::minor(dev);
    if major == 0 {
        return String::new();
    }
    let link = format!("/sys/dev/block/{major}:{minor}");
    let Ok(mut device) = fs::canonicalize(link) else {
        return String::new();
    };
    if device.join("partition").exists() {
        if let Some(parent) = device.parent() {
            device = parent.to_path_buf();
        }
    }
    device
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Lists installable physical disks from `/sys/block`, excluding live media, read-only, and virtual devices.
pub fn list_disks() -> Vec<DiskInfo> {
    let excluded = [
        disk_of_mount("/run/archiso/bootmnt"),
        disk_of_mount("/run/live/medium"),
    ];
    let mut disks = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return disks;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_skipped_disk_name(&name) || excluded.iter().any(|e| !e.is_empty() && e == &name) {
            continue;
        }
        let dir = entry.path();
        if read_simplified(dir.join("ro")) == "1" {
            continue;
        }
        let sectors: u64 = read_simplified(dir.join("size")).parse().unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let mut removable = read_simplified(dir.join("removable")) == "1";
        if let Ok(canon) = fs::canonicalize(&dir) {
            if canon.to_string_lossy().contains("/usb") {
                removable = true;
            }
        }
        let vendor = read_simplified(dir.join("device/vendor"));
        let mut model = read_simplified(dir.join("device/model"));
        if !vendor.is_empty() && vendor != "ATA" && !model.starts_with(&vendor) {
            model = format!("{vendor} {model}").trim().to_string();
        }
        disks.push(DiskInfo {
            path: format!("/dev/{name}"),
            model,
            size: sectors.saturating_mul(512),
            removable,
        });
    }
    disks.sort_by(|a, b| a.removable.cmp(&b.removable).then_with(|| a.path.cmp(&b.path)));
    disks
}

/// Parses `KEY="VALUE"` pairs emitted by `lsblk -P`.
fn parse_lsblk_pairs(line: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            break;
        }
        let key = line[key_start..i].to_string();
        i += 1; // '='
        if i >= bytes.len() || bytes[i] != b'"' {
            break;
        }
        i += 1; // opening '"'
        let mut val = String::new();
        while i < bytes.len() && bytes[i] != b'"' {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                // Handle \xHH escapes emitted by lsblk -P for spaces/special bytes
                if bytes[i + 1] == b'x' && i + 3 < bytes.len() {
                    if let Ok(hex) = u8::from_str_radix(&line[i + 2..i + 4], 16) {
                        val.push(hex as char);
                        i += 4;
                        continue;
                    }
                }
                val.push(bytes[i + 1] as char);
                i += 2;
            } else {
                let ch = line[i..].chars().next().unwrap_or(' ');
                val.push(ch);
                i += ch.len_utf8();
            }
        }
        if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
        }
        out.push((key, val));
    }
    out
}

fn partition_number_of(node: &str) -> i32 {
    let digits: String = node
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse().unwrap_or(0)
}

/// Parses `lsblk -P -b -o PATH,START,SIZE,PARTTYPE,FSTYPE,LABEL,PTTYPE,LOG-SEC` output into a [`DiskLayout`].
pub fn parse_lsblk_layout(disk: &str, size_bytes: u64, output: &str) -> DiskLayout {
    let mut layout = DiskLayout {
        disk: disk.to_string(),
        size: size_bytes,
        sector_size: 512,
        table: String::new(),
        partitions: Vec::new(),
    };
    for line in output.lines() {
        let pairs = parse_lsblk_pairs(line);
        let get = |k: &str| -> &str {
            pairs
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        let path = get("PATH");
        if path.is_empty() {
            continue;
        }
        if path == disk {
            let pt = get("PTTYPE");
            if !pt.is_empty() {
                layout.table = pt.to_ascii_lowercase();
            }
            if let Ok(sec) = get("LOG-SEC").parse::<u64>() {
                if sec > 0 {
                    layout.sector_size = sec;
                }
            }
            if layout.size == 0 {
                layout.size = get("SIZE").parse().unwrap_or(0);
            }
            continue;
        }
        let start_sectors: u64 = get("START").parse().unwrap_or(0);
        let size: u64 = get("SIZE").parse().unwrap_or(0);
        if size == 0 {
            continue;
        }
        if layout.table.is_empty() {
            let pt = get("PTTYPE");
            if !pt.is_empty() {
                layout.table = pt.to_ascii_lowercase();
            }
        }
        layout.partitions.push(ExistingPartition {
            number: partition_number_of(path),
            path: path.to_string(),
            // Kernel START in sysfs / lsblk is always in 512-byte sectors.
            start: start_sectors.saturating_mul(512),
            size,
            part_type: get("PARTTYPE").to_ascii_lowercase(),
            fs_type: get("FSTYPE").to_ascii_lowercase(),
            label: get("LABEL").to_string(),
        });
    }
    layout
}

/// Reads the live partition table of `disk` without requiring root privileges.
pub fn read_disk_layout(disk: &str) -> Result<DiskLayout, String> {
    let name = disk.rsplit('/').next().unwrap_or(disk);
    let sectors: u64 = read_simplified(format!("/sys/block/{name}/size"))
        .parse()
        .map_err(|_| format!("Cannot read disk size for {disk}"))?;
    if sectors == 0 {
        return Err(format!("Disk {disk} has zero size"));
    }
    let out = Command::new("lsblk")
        .args([
            "-P",
            "-b",
            "-o",
            "PATH,START,SIZE,PARTTYPE,FSTYPE,LABEL,PTTYPE,LOG-SEC",
            disk,
        ])
        .output()
        .map_err(|e| format!("lsblk failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(parse_lsblk_layout(disk, sectors * 512, &stdout))
}

/// Lists available mkfs/mkswap filesystem types installed on this system.
pub fn available_file_systems() -> Vec<String> {
    let mut out = Vec::new();
    for &fs in FILE_SYSTEMS {
        let bin = match fs {
            "ext4" => "mkfs.ext4",
            "btrfs" => "mkfs.btrfs",
            "xfs" => "mkfs.xfs",
            "vfat" => "mkfs.vfat",
            "swap" => "mkswap",
            _ => continue,
        };
        let found = ["/usr/bin", "/usr/sbin", "/sbin", "/bin"]
            .iter()
            .any(|dir| PathBuf::from(dir).join(bin).exists());
        if found {
            out.push(fs.to_string());
        }
    }
    if out.is_empty() {
        out = vec!["ext4".into(), "vfat".into(), "swap".into()];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_decimal_sizes() {
        assert_eq!(format_size(12_000_000_000), "12.0\u{00a0}GB");
        assert_eq!(format_size(512_110_190_592), "512\u{00a0}GB");
        assert_eq!(format_size(536_870_912), "537\u{00a0}MB");
        assert_eq!(format_size(64_000_000_000), "64.0\u{00a0}GB");
    }

    #[test]
    fn parses_lsblk_and_validates_partition_plan() {
        let sample = r#"PATH="/dev/nvme0n1" START="" SIZE="512110190592" PARTTYPE="" FSTYPE="" LABEL="" PTTYPE="gpt" LOG-SEC="512"
PATH="/dev/nvme0n1p1" START="2048" SIZE="536870912" PARTTYPE="c12a7328-f81f-11d2-ba4b-00a0c93ec93b" FSTYPE="vfat" LABEL="" PTTYPE="gpt" LOG-SEC="512"
PATH="/dev/nvme0n1p2" START="1050624" SIZE="511572254208" PARTTYPE="0fc63daf-8483-4772-8e79-3d69d8477de4" FSTYPE="ext4" LABEL="RAGE" PTTYPE="gpt" LOG-SEC="512"
"#;
        let layout = parse_lsblk_layout("/dev/nvme0n1", 512_110_190_592, sample);
        assert_eq!(layout.table, "gpt");
        assert_eq!(layout.partitions.len(), 2);
        assert_eq!(layout.partitions[0].start, MIB);
        assert_eq!(layout.partitions[0].fs_type, "vfat");

        let auto_plan = PartitionPlan::erase_disk(layout.clone(), true);
        assert!(auto_plan.problem(true, "en_US").is_empty());
        assert_eq!(auto_plan.partitions().len(), 2);
        assert_eq!(auto_plan.partitions()[0].mount_point, "/boot/efi");
        assert_eq!(auto_plan.partitions()[1].mount_point, "/");

        let mut manual = PartitionPlan::new(layout);
        assert!(!manual.problem(true, "en_US").is_empty());
        manual.assign(0, "/boot/efi".into(), false, "vfat".into());
        manual.assign(1, "/".into(), true, "ext4".into());
        assert!(manual.problem(true, "en_US").is_empty());
        assert_eq!(manual.erased_partitions(), vec!["/dev/nvme0n1p2".to_string()]);
    }
}
