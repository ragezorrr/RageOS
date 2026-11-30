//! Process and thread scheduling helpers for RageOS compositor responsiveness
//! and low-priority background package/maintenance tasks.

use std::{os::unix::process::CommandExt, process::Command};

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_NONE: i32 = 0;
const IOPRIO_CLASS_BE: i32 = 2;
const IOPRIO_CLASS_SHIFT: i32 = 13;

const COMPOSITOR_RT_PRIORITY: libc::c_int = 2;
const COMPOSITOR_RTTIME_US: libc::rlim_t = 200_000;
const COMPOSITOR_NICE: libc::c_int = -10;
const BACKGROUND_NICE: libc::c_int = 10;
const BACKGROUND_BE_IOPRIO: i32 = 7;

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
                "MakeThreadRealtime",
                &(tid, COMPOSITOR_RT_PRIORITY as u32),
            )
            .await
            .is_ok()
        {
            return Some("rtkit_rr");
        }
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

/// Elevates the calling compositor thread for smooth frame pacing and input handling
/// under heavy multitasking load, with `RLIMIT_RTTIME` deadlock protection and
/// automatic fallback to `nice` / `rtkit` when unprivileged.
pub fn elevate_compositor_thread() -> &'static str {
    let rlim = libc::rlimit {
        rlim_cur: COMPOSITOR_RTTIME_US,
        rlim_max: COMPOSITOR_RTTIME_US,
    };
    unsafe {
        libc::setrlimit(libc::RLIMIT_RTTIME, &rlim);
    }

    // `SCHED_RESET_ON_FORK` guarantees child processes spawned without `pre_exec` still revert to `SCHED_OTHER`.
    let param = libc::sched_param {
        sched_priority: COMPOSITOR_RT_PRIORITY,
    };
    if unsafe {
        libc::sched_setscheduler(
            0,
            libc::SCHED_RR | libc::SCHED_RESET_ON_FORK,
            &param as *const libc::sched_param,
        )
    } == 0
    {
        return "sched_rr";
    }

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
}
