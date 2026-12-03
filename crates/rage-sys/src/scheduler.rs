//! Process and thread scheduling helpers for RageOS compositor responsiveness
//! and low-priority background package/maintenance tasks.

use std::{
    env,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU64, Ordering},
};

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_NONE: i32 = 0;
const IOPRIO_CLASS_BE: i32 = 2;
const IOPRIO_CLASS_SHIFT: i32 = 13;

const COMPOSITOR_NICE: libc::c_int = -10;
const BACKGROUND_NICE: libc::c_int = 10;
const BACKGROUND_BE_IOPRIO: i32 = 7;

static SCOPE_SEQ: AtomicU64 = AtomicU64::new(1);

/// User systemd cgroup slice tier separating compositor/daemons, apps, and background tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupSlice {
    Session,
    App,
    Background,
}

impl CgroupSlice {
    pub const fn slice_name(self) -> &'static str {
        match self {
            Self::Session => "session.slice",
            Self::App => "app.slice",
            Self::Background => "background.slice",
        }
    }

    pub const fn unit_prefix(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::App => "app",
            Self::Background => "bg",
        }
    }

    pub const fn oom_property(self) -> &'static str {
        match self {
            Self::Session => "ManagedOOMPreference=avoid",
            Self::App | Self::Background => "ManagedOOMMemoryPressure=kill",
        }
    }
}

/// Sanitizes an executable command or path into a valid systemd unit name fragment.
pub fn sanitize_unit_component(cmd: &str) -> String {
    let base = Path::new(cmd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd);
    let mut out = String::with_capacity(base.len().min(32));
    let mut last_dash = false;
    for ch in base.chars() {
        let valid = ch.is_ascii_alphanumeric() || ch == '-' || ch == '_';
        let mapped = if valid { ch } else { '-' };
        if mapped == '-' {
            if !out.is_empty() && !last_dash {
                out.push('-');
                last_dash = true;
            }
        } else {
            out.push(mapped);
            last_dash = false;
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "task".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Builds a unique transient scope unit name for `systemd-run --user --scope`.
pub fn build_scope_unit_name(slice: CgroupSlice, cmd: &str, pid: u32, seq: u64) -> String {
    let comp = sanitize_unit_component(cmd);
    format!("{}-rageos-{comp}-{pid}-{seq}.scope", slice.unit_prefix())
}

/// Returns true when the per-user systemd manager D-Bus/private socket and `systemd-run` are reachable.
pub fn systemd_user_available() -> bool {
    if cfg!(test) {
        return false;
    }
    let Some(runtime_dir) = env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    let runtime = PathBuf::from(runtime_dir);
    if !runtime.join("systemd/private").exists() || !runtime.join("bus").exists() {
        return false;
    }
    if Path::new("/usr/bin/systemd-run").is_file() {
        return true;
    }
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|dir| dir.join("systemd-run").is_file()))
        .unwrap_or(false)
}

fn direct_command(cmd: &str, args: &[String]) -> Command {
    let mut c = Command::new(cmd);
    c.args(args);
    c
}

/// Wraps a command inside a transient `systemd --user` scope in `slice` when available,
/// falling back to a direct [`Command`] invocation otherwise.
pub fn build_scoped_command(slice: CgroupSlice, cmd: &str, args: &[String]) -> Command {
    if !systemd_user_available() {
        return direct_command(cmd, args);
    }
    let seq = SCOPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let unit = build_scope_unit_name(slice, cmd, std::process::id(), seq);
    let mut c = Command::new("systemd-run");
    c.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        &format!("--slice={}", slice.slice_name()),
        &format!("--unit={unit}"),
        &format!("--property={}", slice.oom_property()),
        "--",
        cmd,
    ]);
    c.args(args);
    c
}

/// Spawns `cmd` inside the target user cgroup slice via `systemd-run --user --scope`,
/// falling back transparently to direct execution if transient scope launch fails.
pub fn spawn_scoped_or_direct(
    slice: CgroupSlice,
    cmd: &str,
    args: &[String],
    configure: impl Fn(&mut Command),
) -> std::io::Result<Child> {
    let mut scoped = build_scoped_command(slice, cmd, args);
    configure(&mut scoped);
    match scoped.spawn() {
        Ok(child) => Ok(child),
        Err(_) if systemd_user_available() => {
            let mut direct = direct_command(cmd, args);
            configure(&mut direct);
            direct.spawn()
        }
        Err(err) => Err(err),
    }
}

const fn ioprio_prio_value(class: i32, data: i32) -> libc::c_int {
    ((class << IOPRIO_CLASS_SHIFT) | (data & 0x1fff)) as libc::c_int
}

fn current_tid() -> u64 {
    unsafe { libc::syscall(libc::SYS_gettid) as u64 }
}

fn set_current_ioprio(class: i32, data: i32) {
    let prio = ioprio_prio_value(class, data);
    unsafe {
        libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, prio);
    }
}

fn try_rtkit_elevate(tid: u64) -> Option<&'static str> {
    if cfg!(test) {
        return None;
    }
    futures_lite::future::block_on(async move {
        let conn = crate::dbus_clients::system_bus().await.ok()?;
        if conn
            .call_method(
                Some("org.freedesktop.RealtimeKit1"),
                "/org/freedesktop/RealtimeKit1",
                Some("org.freedesktop.RealtimeKit1"),
                "MakeThreadHighPriority",
                &(tid, COMPOSITOR_NICE),
            )
            .await
            .is_ok()
        {
            return Some("rtkit_nice");
        }
        None
    })
}

/// Elevates the calling compositor thread priority (`nice` or `rtkit` high-priority)
/// for smooth frame pacing without risking `RLIMIT_RTTIME` hard-limit kills on theme
/// reloads or frame capture bursts.
pub fn elevate_compositor_thread() -> &'static str {
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, COMPOSITOR_NICE) } == 0 {
        return "nice";
    }

    if let Some(mode) = try_rtkit_elevate(current_tid()) {
        return mode;
    }

    "default"
}

/// Resets scheduler policy, CPU nice, and I/O priority to normal defaults for user apps
/// launched from an elevated compositor thread.
pub fn configure_child_normal_priority(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            let normal = libc::sched_param { sched_priority: 0 };
            libc::sched_setscheduler(0, libc::SCHED_OTHER, &normal as *const libc::sched_param);
            libc::setpriority(libc::PRIO_PROCESS, 0, 0);
            set_current_ioprio(IOPRIO_CLASS_NONE, 0);
            Ok(())
        });
    }
}

/// Lowers the current background worker thread's CPU and storage I/O priority so it
/// never competes with foreground UI or compositor threads.
pub fn apply_background_priority_current_thread() {
    unsafe {
        let normal = libc::sched_param { sched_priority: 0 };
        libc::sched_setscheduler(0, libc::SCHED_OTHER, &normal as *const libc::sched_param);
        libc::setpriority(libc::PRIO_PROCESS, 0, BACKGROUND_NICE);
    }
    set_current_ioprio(IOPRIO_CLASS_BE, BACKGROUND_BE_IOPRIO);
}

/// Configures a spawned child command (package sync, compilation, indexing) to run at
/// reduced CPU and storage I/O priority so desktop interaction stays responsive.
pub fn configure_child_background_priority(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            let normal = libc::sched_param { sched_priority: 0 };
            libc::sched_setscheduler(0, libc::SCHED_OTHER, &normal as *const libc::sched_param);
            libc::setpriority(libc::PRIO_PROCESS, 0, BACKGROUND_NICE);
            set_current_ioprio(IOPRIO_CLASS_BE, BACKGROUND_BE_IOPRIO);
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_linux_ioprio_values() {
        assert_eq!(ioprio_prio_value(IOPRIO_CLASS_BE, 7), (2 << 13) | 7);
        assert_eq!(ioprio_prio_value(IOPRIO_CLASS_NONE, 0), 0);
    }

    #[test]
    fn child_priority_hooks_execute_cleanly() {
        let mut bg = Command::new("true");
        configure_child_background_priority(&mut bg);
        assert!(bg.status().is_ok_and(|s| s.success()));

        let mut norm = Command::new("true");
        configure_child_normal_priority(&mut norm);
        assert!(norm.status().is_ok_and(|s| s.success()));
    }

    #[test]
    fn sanitizes_systemd_unit_components() {
        assert_eq!(
            sanitize_unit_component("/usr/bin/firefox-esr"),
            "firefox-esr"
        );
        assert_eq!(sanitize_unit_component("org.app/Name Space"), "Name-Space");
        assert_eq!(sanitize_unit_component("///..."), "task");
        assert!(sanitize_unit_component(&"a".repeat(64)).len() <= 32);
    }

    #[test]
    fn builds_distinct_scope_unit_names_and_slice_properties() {
        assert_eq!(CgroupSlice::Session.slice_name(), "session.slice");
        assert_eq!(CgroupSlice::App.slice_name(), "app.slice");
        assert_eq!(CgroupSlice::Background.slice_name(), "background.slice");
        assert_eq!(
            CgroupSlice::Session.oom_property(),
            "ManagedOOMPreference=avoid"
        );
        assert_eq!(
            CgroupSlice::App.oom_property(),
            "ManagedOOMMemoryPressure=kill"
        );
        assert_eq!(
            build_scope_unit_name(CgroupSlice::App, "/usr/bin/alacritty", 4242, 7),
            "app-rageos-alacritty-4242-7.scope"
        );
        assert_eq!(
            build_scope_unit_name(CgroupSlice::Background, "checkupdates", 100, 2),
            "bg-rageos-checkupdates-100-2.scope"
        );
    }
}
