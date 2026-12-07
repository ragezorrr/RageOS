//! Hardware, OS metadata, memory/CPU telemetry, and sysfs backlight control.

use std::{
    collections::HashMap,
    fs, io,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryInfo {
    pub total_kb: u64,
    pub available_kb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsInfo {
    pub pretty_name: String,
    pub kernel_release: String,
    pub cpu_model: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BacklightDevice {
    pub name: String,
    pub path: PathBuf,
    pub current: u32,
    pub max: u32,
}

impl BacklightDevice {
    pub fn ratio(&self) -> f32 {
        if self.max == 0 {
            1.0
        } else {
            (self.current as f32 / self.max as f32).clamp(0.0, 1.0)
        }
    }
}

pub fn parse_meminfo(content: &str) -> MemoryInfo {
    let mut total_kb = 0;
    let mut available_kb = 0;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            available_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    MemoryInfo {
        total_kb,
        available_kb,
    }
}

pub fn read_memory_info() -> io::Result<MemoryInfo> {
    let content = fs::read_to_string("/proc/meminfo")?;
    Ok(parse_meminfo(&content))
}

pub fn read_os_info() -> OsInfo {
    let os_release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let pretty_name = os_release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_else(|| "RageOS (Arch Linux)".to_string());

    let kernel_release = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let cpu_model = cpuinfo
        .lines()
        .find_map(|l| l.split_once(':').filter(|(k, _)| k.trim() == "model name"))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_else(|| "Unknown CPU".to_string());

    OsInfo {
        pretty_name,
        kernel_release,
        cpu_model,
    }
}

pub fn list_backlights() -> Vec<BacklightDevice> {
    let dir = Path::new("/sys/class/backlight");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let current = fs::read_to_string(path.join("brightness"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let max = fs::read_to_string(path.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        devices.push(BacklightDevice {
            name,
            path,
            current,
            max,
        });
    }
    devices
}

pub fn set_backlight_ratio(dev: &BacklightDevice, ratio: f32) -> io::Result<()> {
    let val = ((dev.max as f32) * ratio.clamp(0.05, 1.0)).round() as u32;
    if fs::write(dev.path.join("brightness"), val.to_string()).is_ok() {
        return Ok(());
    }
    // Unprivileged fallback via systemd-logind (`org.freedesktop.login1.Session.SetBrightness`),
    // which works for normal desktop users on Arch Linux without root/udev tweaks.
    let name = dev.name.clone();
    let ok = futures_lite::future::block_on(async move {
        let conn = zbus::Connection::system().await.ok()?;
        let res = conn
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1/session/auto",
                Some("org.freedesktop.login1.Session"),
                "SetBrightness",
                &("backlight", name.as_str(), val),
            )
            .await;
        Some(res.is_ok())
    })
    .unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Failed to set backlight via sysfs and logind",
        ))
    }
}

/// Formats `(date_str, time_str)` e.g. `("Thu Nov 26", "11:32")` from broken-down local time fields.
pub fn format_clock_parts(wday: i32, mon: i32, mday: i32, hour: i32, min: i32) -> (String, String) {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let d_str = DAYS.get(wday.rem_euclid(7) as usize).copied().unwrap_or("Mon");
    let m_str = MONTHS.get(mon.rem_euclid(12) as usize).copied().unwrap_or("Jan");
    (
        format!("{d_str} {m_str} {mday}"),
        format!("{hour:02}:{min:02}"),
    )
}

/// Returns current local `(date_str, time_str)` e.g. `("Thu Nov 26", "11:32")`.
pub fn current_date_and_time() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let res = unsafe { libc::localtime_r(&secs, &mut tm) };
    if res.is_null() {
        return ("Thu Jan 1".to_string(), "12:00".to_string());
    }
    format_clock_parts(tm.tm_wday, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

/// Returns TopBar clock string matching `"ddd MMM d  HH:mm"` (or 12-hour with AM/PM when `hour24 == false`).
pub fn current_clock_label_fmt(hour24: bool) -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let res = unsafe { libc::localtime_r(&secs, &mut tm) };
    if res.is_null() {
        return if hour24 {
            "Thu Jan 1  12:00".to_string()
        } else {
            "Thu Jan 1  12:00 PM".to_string()
        };
    }
    let (d, t) = format_clock_parts(tm.tm_wday, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min);
    if hour24 {
        format!("{d}  {t}")
    } else {
        let suffix = if tm.tm_hour >= 12 { "PM" } else { "AM" };
        let h12 = match tm.tm_hour % 12 {
            0 => 12,
            other => other,
        };
        format!("{d}  {h12}:{:02} {suffix}", tm.tm_min)
    }
}

/// Returns TopBar clock string matching `"ddd MMM d  HH:mm"`.
pub fn current_clock_label() -> String {
    current_clock_label_fmt(true)
}

/// Detailed hardware battery and AC adapter snapshot from `/sys/class/power_supply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryInfo {
    pub percent: u8,
    pub charging: bool,
    pub ac_online: bool,
    pub present: bool,
    pub status: String,
}

/// Classifies raw sysfs battery status (`"Charging"`, `"Full"`, `"Not charging"`, `"Discharging"`)
/// into `(is_actively_charging, display_status)`.
pub fn classify_power_status(status_trimmed: &str, pct: u8, mains_online: bool) -> (bool, String) {
    let charging = status_trimmed == "Charging";
    let status = if status_trimmed.is_empty() {
        if mains_online { "Plugged In" } else { "Unknown" }.to_string()
    } else if status_trimmed == "Full" || (mains_online && status_trimmed == "Not charging" && pct >= 99) {
        "Fully Charged".to_string()
    } else if mains_online && status_trimmed == "Not charging" {
        "Plugged In".to_string()
    } else {
        status_trimmed.to_string()
    };
    (charging, status)
}

/// Reads primary battery capacity percentage (`0..=100`), status string, and AC/charging flags.
pub fn read_battery_info() -> BatteryInfo {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return BatteryInfo {
            percent: 100,
            charging: false,
            ac_online: false,
            present: false,
            status: "AC Power".into(),
        };
    };
    let mut mains_online = false;
    let mut primary: Option<(u8, String)> = None;
    let mut fallback: Option<(u8, String)> = None;
    for entry in entries.flatten() {
        let p = entry.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        let kind = kind.trim();
        if kind == "Mains" {
            if fs::read_to_string(p.join("online")).unwrap_or_default().trim() == "1" {
                mains_online = true;
            }
            continue;
        }
        if kind != "Battery" {
            continue;
        }
        if fs::read_to_string(p.join("present"))
            .map(|s| s.trim() == "0")
            .unwrap_or(false)
        {
            continue;
        }
        let pct = fs::read_to_string(p.join("capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .unwrap_or(100)
            .min(100);
        let status_raw = fs::read_to_string(p.join("status")).unwrap_or_default();
        let status_trimmed = status_raw.trim().to_string();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("BAT") {
            primary = Some((pct, status_trimmed));
        } else if fallback.is_none() {
            fallback = Some((pct, status_trimmed));
        }
    }
    if let Some((pct, status_raw)) = primary.or(fallback) {
        let (charging, status) = classify_power_status(&status_raw, pct, mains_online);
        BatteryInfo {
            percent: pct,
            charging,
            ac_online: mains_online,
            present: true,
            status,
        }
    } else {
        BatteryInfo {
            percent: 100,
            charging: false,
            ac_online: mains_online,
            present: false,
            status: "AC Power".into(),
        }
    }
}

/// Reads primary battery capacity percentage (`0..=100`) and charging/AC-connected status from `/sys/class/power_supply`.
pub fn read_battery_status() -> (u8, bool) {
    let info = read_battery_info();
    (info.percent, info.charging)
}

/// Resolves current logged-in desktop username.
pub fn current_username() -> String {
    if let Ok(u) = std::env::var("USER") {
        if !u.trim().is_empty() {
            return u;
        }
    }
    if let Ok(u) = std::env::var("LOGNAME") {
        if !u.trim().is_empty() {
            return u;
        }
    }
    "user".to_string()
}

/// Parses regular human login users (`uid >= 1000`, valid interactive shell) from `/etc/passwd`.
pub fn parse_passwd_users(content: &str) -> Vec<String> {
    let mut users = Vec::new();
    for line in content.lines() {
        let cols: Vec<&str> = line.split(':').collect();
        if cols.len() < 7 {
            continue;
        }
        let Ok(uid) = cols[2].parse::<u32>() else {
            continue;
        };
        let shell = cols[6].trim();
        if (1000..65000).contains(&uid)
            && !shell.ends_with("nologin")
            && !shell.ends_with("false")
        {
            users.push(cols[0].to_string());
        }
    }
    users
}

pub fn list_local_users() -> Vec<String> {
    if let Ok(raw) = fs::read_to_string("/etc/passwd") {
        let parsed = parse_passwd_users(&raw);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    vec![current_username()]
}

pub fn is_live_session() -> bool {
    Path::new("/run/archiso").exists()
        || Path::new("/run/live/medium").exists()
        || std::env::var_os("RAGE_ALLOW_EMPTY_LOCK").is_some()
}

/// Verifies a local user password using Linux PAM helper `/sbin/unix_chkpwd`.
pub fn verify_user_password(username: &str, password: &str) -> bool {
    if is_live_session() && password.is_empty() {
        return true;
    }
    if username.trim().is_empty() {
        return false;
    }
    let chkpwd = if Path::new("/sbin/unix_chkpwd").exists() {
        "/sbin/unix_chkpwd"
    } else if Path::new("/usr/sbin/unix_chkpwd").exists() {
        "/usr/sbin/unix_chkpwd"
    } else {
        return false;
    };
    let Ok(mut child) = Command::new(chkpwd)
        .arg(username)
        .arg("nullok")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(password.as_bytes());
        let _ = stdin.write_all(&[0u8]);
    }
    child.wait().is_ok_and(|st| st.success())
}

#[derive(Debug, Clone)]
pub struct DiskMountInfo {
    pub mount: String,
    pub used_gb: f32,
    pub total_gb: f32,
}

/// Samples used/total GiB for key mounted filesystems using `libc::statvfs`.
pub fn sample_disk_mounts() -> Vec<DiskMountInfo> {
    let mut disks = Vec::new();
    for mount in ["/", "/home", "/boot"] {
        let Ok(c_path) = std::ffi::CString::new(mount) else {
            continue;
        };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
        if rc == 0 && st.f_blocks > 0 {
            let total_b = st.f_blocks as f64 * st.f_frsize as f64;
            let avail_b = st.f_bavail as f64 * st.f_frsize as f64;
            disks.push(DiskMountInfo {
                mount: mount.into(),
                used_gb: ((total_b - avail_b) / 1_073_741_824.0).max(0.0) as f32,
                total_gb: (total_b / 1_073_741_824.0) as f32,
            });
        }
    }
    disks
}

/// Live TopBar network state read without blocking subprocesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NetworkBarStatus {
    pub wifi_connected: bool,
    pub ethernet_connected: bool,
    pub wifi_signal_pct: u8,
}

/// Parses `/proc/net/wireless` contents into `[0..=100]` link signal percentage for the strongest active link.
pub fn parse_proc_net_wireless(content: &str) -> u8 {
    let mut best = 0u8;
    for line in content.lines().skip(2) {
        let Some((_iface, rest)) = line.split_once(':') else {
            continue;
        };
        let mut cols = rest.split_whitespace();
        let _status = cols.next();
        if let Some(link_raw) = cols.next() {
            let clean = link_raw.trim_end_matches('.');
            if let Ok(val) = clean.parse::<f32>() {
                // Linux wireless extensions typically report 0..70 link quality; 0..100 values are clamped.
                let pct = if val <= 70.0 {
                    ((val / 70.0) * 100.0).round()
                } else {
                    val.round()
                }
                .clamp(0.0, 100.0) as u8;
                best = best.max(pct);
            }
        }
    }
    best
}

/// Reads active Wi-Fi vs physical wired Ethernet link state from `/sys/class/net` and `/proc/net/wireless`.
pub fn read_network_bar_status() -> NetworkBarStatus {
    let mut status = NetworkBarStatus::default();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == "lo" {
                continue;
            }
            let Ok(oper) = std::fs::read_to_string(p.join("operstate")) else {
                continue;
            };
            if !oper.trim().eq_ignore_ascii_case("up") {
                continue;
            }
            if p.join("wireless").exists() || name_str.starts_with("wl") {
                status.wifi_connected = true;
            } else if p.join("device").exists() {
                let is_ether = name_str.starts_with("en")
                    || name_str.starts_with("eth")
                    || std::fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() == "1");
                if is_ether {
                    status.ethernet_connected = true;
                }
            }
        }
    }
    if status.wifi_connected {
        if let Ok(proc_wireless) = std::fs::read_to_string("/proc/net/wireless") {
            status.wifi_signal_pct = parse_proc_net_wireless(&proc_wireless);
        }
    }
    status
}

/// Checks `/sys/class/net` synchronously for an active (`operstate == "up"`) wireless interface.
pub fn is_wifi_connected() -> bool {
    read_network_bar_status().wifi_connected
}

/// Returns the current local `(year, month, day, hour, minute, second)` via `localtime_r`.
pub fn current_local_ymd_hms() -> (i32, u32, u32, u32, u32, u32) {
    let mut now: libc::time_t = 0;
    unsafe {
        libc::time(&mut now);
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&now, &mut tm).is_null() {
            return (
                tm.tm_year + 1900,
                (tm.tm_mon + 1).clamp(1, 12) as u32,
                tm.tm_mday.clamp(1, 31) as u32,
                tm.tm_hour.clamp(0, 23) as u32,
                tm.tm_min.clamp(0, 59) as u32,
                tm.tm_sec.clamp(0, 59) as u32,
            );
        }
    }
    (2026, 11, 26, 12, 0, 0)
}

/// Sends SIGTERM to a local process by PID.
pub fn terminate_process(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) == 0 }
}

/// Physical block device discovered in `/sys/block`.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub model: String,
    pub size_gb: f64,
    pub is_ssd: bool,
}

/// Scans `/sys/block` for installable physical disks (excluding loop/ram/zram).
pub fn scan_block_devices() -> Vec<BlockDeviceInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
            continue;
        }
        let base = entry.path();
        let sectors: u64 = fs::read_to_string(base.join("size"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let size_gb = (sectors as f64 * 512.0) / 1_073_741_824.0;
        let model = fs::read_to_string(base.join("device/model"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("/dev/{name}"));
        let rotational = fs::read_to_string(base.join("queue/rotational"))
            .ok()
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        out.push(BlockDeviceInfo {
            name,
            model,
            size_gb,
            is_ssd: !rotational,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedVolume {
    pub label: String,
    pub device: String,
    pub mount: PathBuf,
    pub fs_type: String,
    pub removable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmountedVolume {
    pub label: String,
    pub device: String,
    pub fs_type: String,
    pub size_bytes: u64,
    pub removable: bool,
}

/// Decodes octal escape sequences produced in `/proc/mounts` (e.g. `\040` -> `' '`).
pub fn unescape_proc_mount_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let d1 = bytes[i + 1];
            let d2 = bytes[i + 2];
            let d3 = bytes[i + 3];
            if (b'0'..=b'7').contains(&d1)
                && (b'0'..=b'7').contains(&d2)
                && (b'0'..=b'7').contains(&d3)
            {
                let val = ((d1 - b'0') << 6) | ((d2 - b'0') << 3) | (d3 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_user_volume_fs(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "ext4"
            | "ext3"
            | "ext2"
            | "btrfs"
            | "xfs"
            | "vfat"
            | "exfat"
            | "ntfs"
            | "ntfs3"
            | "fuseblk"
            | "f2fs"
            | "iso9660"
            | "udf"
            | "cifs"
            | "nfs"
            | "nfs4"
            | "sshfs"
    )
}

fn is_excluded_system_mount(mount: &str) -> bool {
    matches!(mount, "/" | "/boot" | "/boot/efi" | "/efi" | "/home")
        || mount.starts_with("/var/")
        || mount.starts_with("/tmp/")
        || mount.starts_with("/snap/")
        || mount.starts_with("/sys/")
        || mount.starts_with("/proc/")
        || mount.starts_with("/dev/")
}

/// Parses `/proc/mounts` text into mounted user storage & network volumes.
pub fn parse_proc_mounts(content: &str) -> Vec<MountedVolume> {
    let mut out = Vec::new();
    let mut seen_mounts = std::collections::HashSet::new();
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(raw_dev) = parts.next() else { continue };
        let Some(raw_mount) = parts.next() else { continue };
        let Some(fs_type) = parts.next() else { continue };
        if !is_user_volume_fs(fs_type) {
            continue;
        }
        let mount_str = unescape_proc_mount_path(raw_mount);
        if is_excluded_system_mount(&mount_str) || !seen_mounts.insert(mount_str.clone()) {
            continue;
        }
        let device = unescape_proc_mount_path(raw_dev);
        let mount_path = PathBuf::from(&mount_str);
        let label = mount_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                Path::new(&device)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| mount_str.clone());
        let removable = mount_str.starts_with("/run/media/")
            || mount_str.starts_with("/media/")
            || mount_str.starts_with("/mnt/");
        out.push(MountedVolume {
            label,
            device,
            mount: mount_path,
            fs_type: fs_type.to_string(),
            removable,
        });
    }
    out.sort_by(|a, b| {
        b.removable
            .cmp(&a.removable)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    out
}

fn sysfs_device_removable(device: &str) -> bool {
    let Some(base) = device.strip_prefix("/dev/") else {
        return false;
    };
    let blk = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == 'p');
    let candidate = Path::new("/sys/block").join(blk).join("removable");
    fs::read_to_string(&candidate)
        .or_else(|_| fs::read_to_string(Path::new("/sys/block").join(base).join("removable")))
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
}

/// Scans `/proc/mounts` and `/sys/block` for mounted non-system partitions, external drives, and shares.
pub fn scan_mounted_volumes() -> Vec<MountedVolume> {
    let Ok(content) = fs::read_to_string("/proc/mounts") else {
        return Vec::new();
    };
    let mut vols = parse_proc_mounts(&content);
    for v in &mut vols {
        if !v.removable && sysfs_device_removable(&v.device) {
            v.removable = true;
        }
    }
    vols
}

/// Safely unmounts a mounted volume using `udisksctl` first and `umount` as fallback.
pub fn unmount_volume(mount: &Path, device: &str) -> Result<(), String> {
    if device.starts_with("/dev/") {
        if let Ok(out) = Command::new("udisksctl")
            .args(["unmount", "-b", device])
            .output()
        {
            if out.status.success() {
                return Ok(());
            }
        }
    }
    let out = Command::new("umount")
        .arg(mount)
        .output()
        .map_err(|e| format!("umount failed: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if msg.is_empty() {
            format!("Cannot unmount {}", mount.display())
        } else {
            msg
        })
    }
}

/// Copies modification timestamp from `src_meta` onto `dst` without following symlinks.
pub fn preserve_mtime(src_meta: &fs::Metadata, dst: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(mtime) = src_meta.modified() else {
        return;
    };
    let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) else {
        return;
    };
    let Ok(c_dst) = std::ffi::CString::new(dst.as_os_str().as_bytes()) else {
        return;
    };
    let ts = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: dur.as_secs() as libc::time_t,
            tv_nsec: dur.subsec_nanos() as libc::c_long,
        },
    ];
    unsafe {
        libc::utimensat(libc::AT_FDCWD, c_dst.as_ptr(), ts.as_ptr(), libc::AT_SYMLINK_NOFOLLOW);
    }
}

/// Safely unmounts and powers off a removable drive when supported.
pub fn eject_volume(mount: &Path, device: &str) -> Result<(), String> {
    unmount_volume(mount, device)?;
    if device.starts_with("/dev/") {
        let _ = Command::new("udisksctl")
            .args(["power-off", "-b", device])
            .output();
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsSpaceInfo {
    pub free_bytes: u64,
    pub available_bytes: u64,
    pub total_bytes: u64,
}

impl FsSpaceInfo {
    /// Returns fraction of filesystem capacity used in `0.0..=1.0`.
    pub fn used_ratio(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        let used = self.total_bytes.saturating_sub(self.free_bytes);
        (used as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
    }
}

/// Queries total, free, and user-available bytes for the filesystem hosting `path` via `statvfs`.
pub fn query_fs_space(path: &Path) -> Option<FsSpaceInfo> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Some(FsSpaceInfo {
        free_bytes: (stat.f_bfree as u64).saturating_mul(frsize),
        available_bytes: (stat.f_bavail as u64).saturating_mul(frsize),
        total_bytes: (stat.f_blocks as u64).saturating_mul(frsize),
    })
}

fn parse_lsblk_kv_line(line: &str) -> HashMap<&str, String> {
    let mut map = HashMap::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let k_start = i;
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key = &line[k_start..i];
        i += 1; // skip '='
        if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let mut val = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if next == b'"' || next == b'\\' {
                        val.push(next as char);
                        i += 2;
                        continue;
                    }
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                val.push(bytes[i] as char);
                i += 1;
            }
            map.insert(key, val);
        } else {
            let v_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            map.insert(key, line[v_start..i].to_string());
        }
    }
    map
}

/// Parses `lsblk -P -b -o NAME,PATH,LABEL,FSTYPE,MOUNTPOINT,RM,SIZE,TYPE` output into unmounted user volumes.
pub fn parse_lsblk_unmounted(raw: &str) -> Vec<UnmountedVolume> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let kv = parse_lsblk_kv_line(trimmed);
        let dev_type = kv.get("TYPE").map(|s| s.as_str()).unwrap_or("");
        let removable = kv.get("RM").is_some_and(|s| s == "1");
        if dev_type != "part" && !(removable && dev_type == "disk") {
            continue;
        }
        let mountpoint = kv.get("MOUNTPOINT").map(|s| s.trim()).unwrap_or("");
        if !mountpoint.is_empty() {
            continue;
        }
        let fs_type = kv.get("FSTYPE").map(|s| s.trim()).unwrap_or("");
        if !is_user_volume_fs(fs_type) {
            continue;
        }
        let device = kv
            .get("PATH")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| kv.get("NAME").map(|n| format!("/dev/{n}")))
            .unwrap_or_default();
        if device.is_empty() {
            continue;
        }
        let label = kv
            .get("LABEL")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                Path::new(&device)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&device)
                    .to_string()
            });
        let size_bytes = kv
            .get("SIZE")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        out.push(UnmountedVolume {
            label,
            device,
            fs_type: fs_type.to_string(),
            size_bytes,
            removable,
        });
    }
    out.sort_by(|a, b| {
        b.removable
            .cmp(&a.removable)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    out
}

/// Scans unmounted filesystems (external drives, internal partitions) via `lsblk`.
pub fn scan_unmounted_volumes() -> Vec<UnmountedVolume> {
    let Ok(out) = Command::new("lsblk")
        .args([
            "-P",
            "-b",
            "-o",
            "NAME,PATH,LABEL,FSTYPE,MOUNTPOINT,RM,SIZE,TYPE",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_lsblk_unmounted(&String::from_utf8_lossy(&out.stdout))
}

/// Extracts the mounted directory path from `udisksctl mount -b ...` stdout (`Mounted /dev/... at /run/media/...`).
pub fn parse_udisksctl_mount_output(stdout: &str) -> Option<PathBuf> {
    let (_, after) = stdout.split_once(" at ")?;
    let trimmed = after.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Mounts an unmounted block device via `udisksctl mount -b` and returns its mountpoint.
pub fn mount_volume(device: &str) -> Result<PathBuf, String> {
    if !device.starts_with("/dev/") {
        return Err(format!("Invalid block device path: {device}"));
    }
    let out = Command::new("udisksctl")
        .args(["mount", "-b", device])
        .output()
        .map_err(|e| format!("udisksctl failed: {e}"))?;
    if out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_udisksctl_mount_output(&stdout).ok_or_else(|| {
            format!("Mounted {device}, but could not parse mountpoint from output")
        })
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("Cannot mount {device}")
        } else {
            err
        })
    }
}

/// Requests an OS reboot via logind D-Bus, falling back to `systemctl reboot`.
pub fn trigger_system_reboot() {
    std::thread::spawn(|| {
        let ok = futures_lite::future::block_on(async {
            let conn = crate::dbus_clients::system_bus().await.ok()?;
            let proxy = crate::dbus_clients::LogindManagerProxy::new(&conn).await.ok()?;
            proxy.reboot(true).await.ok()?;
            Some(())
        })
        .is_some();
        if !ok {
            let _ = Command::new("systemctl").arg("reboot").status();
        }
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetInterfaceInfo {
    pub name: String,
    pub operstate: String,
    pub ipv4: String,
}

fn format_ipv4_cidr(addr_be: [u8; 4], netmask_be: Option<[u8; 4]>) -> String {
    let ip = Ipv4Addr::from(addr_be);
    match netmask_be {
        Some(mask) => {
            let prefix = u32::from_be_bytes(mask).count_ones();
            format!("{ip}/{prefix}")
        }
        None => ip.to_string(),
    }
}

fn collect_ipv4_addrs_native() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut ptr: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` writes a heap-allocated linked list or non-zero on error;
    // when it returns 0, `freeifaddrs(ptr)` releases it before returning.
    if unsafe { libc::getifaddrs(&mut ptr) } != 0 || ptr.is_null() {
        return out;
    }

    let mut cur = ptr;
    while !cur.is_null() {
        // SAFETY: `cur` walks non-null nodes of the list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
            // SAFETY: `ifa.ifa_addr` is a valid `sockaddr` pointer for this entry.
            let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
            if family == libc::AF_INET {
                // SAFETY: `sa_family == AF_INET` ensures `sockaddr_in` layout.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let addr_bytes = sin.sin_addr.s_addr.to_ne_bytes();
                let mask_bytes = if !ifa.ifa_netmask.is_null()
                    && unsafe { (*ifa.ifa_netmask).sa_family } as i32 == libc::AF_INET
                {
                    let mask_sin = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
                    Some(mask_sin.sin_addr.s_addr.to_ne_bytes())
                } else {
                    None
                };
                if let Ok(name) = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_str() {
                    out.entry(name.to_string())
                        .or_insert_with(|| format_ipv4_cidr(addr_bytes, mask_bytes));
                }
            }
        }
        cur = ifa.ifa_next;
    }

    // SAFETY: `ptr` was non-null and initialized by `getifaddrs`.
    unsafe { libc::freeifaddrs(ptr) };
    out
}

/// Enumerates network interfaces from `/sys/class/net` with native `getifaddrs(3)` IPv4 addresses.
pub fn scan_net_interfaces_native() -> Vec<NetInterfaceInfo> {
    let ipv4_map = collect_ipv4_addrs_native();
    let Ok(entries) = fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "lo" {
            continue;
        }
        let operstate = fs::read_to_string(entry.path().join("operstate"))
            .unwrap_or_else(|_| "unknown".into())
            .trim()
            .to_uppercase();
        let ipv4 = ipv4_map
            .get(&name)
            .cloned()
            .unwrap_or_else(|| "No IPv4".into());
        rows.push(NetInterfaceInfo {
            name,
            operstate,
            ipv4,
        });
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_meminfo() {
        let sample = "MemTotal:       16384000 kB\nMemFree:         2048000 kB\nMemAvailable:    8192000 kB\n";
        let info = parse_meminfo(sample);
        assert_eq!(info.total_kb, 16_384_000);
        assert_eq!(info.available_kb, 8_192_000);
    }

    #[test]
    fn formats_clock_and_parses_passwd_users() {
        assert_eq!(
            format_clock_parts(4, 10, 26, 9, 5),
            ("Thu Nov 26".to_string(), "09:05".to_string())
        );
        let passwd = "root:x:0:0::/root:/bin/bash\nanc:x:1000:1000::/home/anc:/bin/zsh\nnobody:x:65534:65534::/:/usr/bin/nologin\n";
        assert_eq!(parse_passwd_users(passwd), vec!["anc".to_string()]);
    }

    #[test]
    fn classifies_full_ac_battery_as_not_actively_charging() {
        assert_eq!(
            classify_power_status("Charging", 74, true),
            (true, "Charging".to_string())
        );
        assert_eq!(
            classify_power_status("Full", 100, true),
            (false, "Fully Charged".to_string())
        );
        assert_eq!(
            classify_power_status("Not charging", 80, true),
            (false, "Plugged In".to_string())
        );
        assert_eq!(
            classify_power_status("Discharging", 64, false),
            (false, "Discharging".to_string())
        );
    }

    #[test]
    fn parses_proc_mounts_with_escaped_spaces_and_filters_system_paths() {
        let sample = "\
/dev/nvme0n1p2 / btrfs rw 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/nvme0n1p3 /home ext4 rw 0 0
/dev/sdb1 /run/media/anc/My\\040USB\\040Drive exfat rw 0 0
/dev/sdc1 /mnt/Archive ext4 rw 0 0
tmpfs /tmp tmpfs rw 0 0
";
        let vols = parse_proc_mounts(sample);
        assert_eq!(vols.len(), 2);
        assert_eq!(vols[0].label, "Archive");
        assert!(vols[0].removable);
        assert_eq!(vols[1].label, "My USB Drive");
        assert_eq!(vols[1].mount, PathBuf::from("/run/media/anc/My USB Drive"));
        assert!(vols[1].removable);
    }

    #[test]
    fn formats_ipv4_cidr_and_reads_native_interfaces() {
        assert_eq!(
            format_ipv4_cidr([192, 168, 1, 42], Some([255, 255, 255, 0])),
            "192.168.1.42/24"
        );
        assert_eq!(format_ipv4_cidr([10, 0, 0, 5], None), "10.0.0.5");
        let addrs = collect_ipv4_addrs_native();
        if let Some(lo_ip) = addrs.get("lo") {
            assert_eq!(lo_ip, "127.0.0.1/8");
        }
        let ifaces = scan_net_interfaces_native();
        assert!(ifaces.iter().all(|i| i.name != "lo"));
    }

    #[test]
    fn parses_lsblk_unmounted_volumes_and_skips_mounted_or_swap() {
        let sample = concat!(
            "NAME=\"nvme0n1p1\" PATH=\"/dev/nvme0n1p1\" LABEL=\"EFI\" FSTYPE=\"vfat\" MOUNTPOINT=\"/boot/efi\" RM=\"0\" SIZE=\"536870912\" TYPE=\"part\"\n",
            "NAME=\"nvme0n1p2\" PATH=\"/dev/nvme0n1p2\" LABEL=\"\" FSTYPE=\"swap\" MOUNTPOINT=\"\" RM=\"0\" SIZE=\"8589934592\" TYPE=\"part\"\n",
            "NAME=\"sda1\" PATH=\"/dev/sda1\" LABEL=\"Games SSD\" FSTYPE=\"ext4\" MOUNTPOINT=\"\" RM=\"0\" SIZE=\"1000204886016\" TYPE=\"part\"\n",
            "NAME=\"sdb1\" PATH=\"/dev/sdb1\" LABEL=\"Flash Drive\" FSTYPE=\"exfat\" MOUNTPOINT=\"\" RM=\"1\" SIZE=\"64000000000\" TYPE=\"part\"\n",
            "NAME=\"sdc\" PATH=\"/dev/sdc\" LABEL=\"Ventoy\" FSTYPE=\"vfat\" MOUNTPOINT=\"\" RM=\"1\" SIZE=\"32000000000\" TYPE=\"disk\"\n"
        );
        let vols = parse_lsblk_unmounted(sample);
        assert_eq!(vols.len(), 3);
        assert_eq!(vols[0].label, "Flash Drive");
        assert!(vols[0].removable);
        assert_eq!(vols[1].label, "Ventoy");
        assert!(vols[1].removable);
        assert_eq!(vols[2].label, "Games SSD");
        assert!(!vols[2].removable);
        assert_eq!(vols[2].fs_type, "ext4");
    }

    #[test]
    fn parses_udisksctl_mount_output() {
        assert_eq!(
            parse_udisksctl_mount_output("Mounted /dev/sdb1 at /run/media/anc/My USB.\n"),
            Some(PathBuf::from("/run/media/anc/My USB"))
        );
        assert_eq!(parse_udisksctl_mount_output("Error mounting"), None);
    }

    #[test]
    fn queries_root_fs_space_info() {
        let info = query_fs_space(Path::new("/")).expect("statvfs on / should succeed");
        assert!(info.total_bytes > 0);
        assert!(info.available_bytes <= info.total_bytes);
        let ratio = info.used_ratio();
        assert!((0.0..=1.0).contains(&ratio));
    }
}
