//! Arch Linux package update checker and installer (`checkupdates` / `pacman -Qu` + `pkexec pacman -Syu`).

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

static CHECKUP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempCheckupDir {
    path: PathBuf,
}

impl TempCheckupDir {
    fn new() -> Result<Self, std::io::Error> {
        let seq = CHECKUP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rageos-checkup-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCheckupDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPackageUpdate {
    pub name: String,
    pub old_version: String,
    pub new_version: String,
}

/// Parses `checkupdates` or `pacman -Qu` output lines of the form:
/// `pkgname 1.2.3-1 -> 1.2.4-1`
pub fn parse_pacman_updates(stdout: &str) -> Vec<PendingPackageUpdate> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 4 && parts[2] == "->" {
            out.push(PendingPackageUpdate {
                name: parts[0].to_string(),
                old_version: parts[1].to_string(),
                new_version: parts[3].to_string(),
            });
        }
    }
    out
}

/// Fast local-only check (`pacman -Qu`, <10ms, no network) for instant Settings startup.
pub fn check_local_updates() -> Vec<PendingPackageUpdate> {
    match Command::new("pacman").arg("-Qu").output() {
        Ok(out) => parse_pacman_updates(&String::from_utf8_lossy(&out.stdout)),
        Err(_) => Vec::new(),
    }
}

/// Checks for available Arch Linux system updates using `checkupdates` (with an isolated per-call
/// `CHECKUPDATES_DB` so concurrent callers cannot race), falling back to `pacman -Qu` only if
/// `checkupdates` is not installed.
pub fn check_system_updates() -> Result<Vec<PendingPackageUpdate>, String> {
    let temp_db = TempCheckupDir::new().ok();
    let mut cmd = crate::scheduler::build_scoped_command(
        crate::scheduler::CgroupSlice::Background,
        "checkupdates",
        &[],
    );
    if let Some(ref guard) = temp_db {
        cmd.env("CHECKUPDATES_DB", guard.path());
    }
    crate::scheduler::configure_child_background_priority(&mut cmd);
    match cmd.output() {
        Ok(out) => {
            // `checkupdates` exits 0 when updates exist, 2 when already up-to-date.
            let code = out.status.code().unwrap_or(1);
            if code == 0 || code == 2 {
                return Ok(parse_pacman_updates(&String::from_utf8_lossy(&out.stdout)));
            }
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(if detail.is_empty() {
                format!("checkupdates failed (exit {code})")
            } else {
                detail
            });
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Failed to execute checkupdates: {e}")),
    }

    match Command::new("pacman").arg("-Qu").output() {
        Ok(out) => {
            let code = out.status.code().unwrap_or(1);
            if code == 0 || code == 1 {
                Ok(parse_pacman_updates(&String::from_utf8_lossy(&out.stdout)))
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        }
        Err(e) => Err(format!("pacman unavailable: {e}")),
    }
}

/// Returns true when any pending package affects core kernel, systemd, GPU, or compositor binaries.
pub fn requires_reboot(pkgs: &[PendingPackageUpdate]) -> bool {
    const REBOOT_PKGS: &[&str] = &[
        "linux",
        "linux-lts",
        "linux-zen",
        "linux-hardened",
        "systemd",
        "mesa",
        "nvidia",
        "nvidia-open",
        "wayland",
        "egl-wayland",
        "rage-compositor",
        "rage-session",
        "rage-daemons",
        "rage-desktop",
    ];
    pkgs.iter().any(|p| {
        REBOOT_PKGS
            .iter()
            .any(|needle| p.name == *needle || p.name.starts_with(&format!("{needle}-")))
    })
}

/// Triggers an authenticated full system upgrade via Polkit (`pkexec pacman -Syu --noconfirm`).
pub fn install_all_updates() -> Result<String, String> {
    let out = Command::new("pkexec")
        .args(["pacman", "-Syu", "--noconfirm"])
        .output()
        .map_err(|e| format!("Failed to invoke pkexec: {e}"))?;
    if out.status.success() {
        Ok("System updated successfully".into())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(if detail.is_empty() {
            "Upgrade cancelled or failed".into()
        } else {
            detail
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_checkupdates_and_pacman_qu_lines() {
        let sample = "\
linux 6.12.1-1 -> 6.12.2-1
mesa 24.3.0-1 -> 24.3.1-1
# comment or malformed line
wayland 1.23.0-1 -> 1.23.1-1
";
        let parsed = parse_pacman_updates(sample);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "linux");
        assert_eq!(parsed[0].old_version, "6.12.1-1");
        assert_eq!(parsed[0].new_version, "6.12.2-1");
        assert_eq!(parsed[2].name, "wayland");
        assert!(requires_reboot(&parsed));
    }

    #[test]
    fn skips_reboot_flag_for_leaf_user_apps() {
        let sample = "firefox 130.0-1 -> 131.0-1\nhtop 3.3.0-1 -> 3.3.0-2\n";
        let parsed = parse_pacman_updates(sample);
        assert!(!requires_reboot(&parsed));
    }

    #[test]
    fn temp_checkup_dir_allocates_unique_paths_and_cleans_up_on_drop() {
        let d1 = TempCheckupDir::new().expect("create first temp checkup dir");
        let d2 = TempCheckupDir::new().expect("create second temp checkup dir");
        assert_ne!(d1.path(), d2.path());
        assert!(d1.path().is_dir());
        assert!(d2.path().is_dir());
        let p1 = d1.path().to_path_buf();
        let p2 = d2.path().to_path_buf();
        drop(d1);
        drop(d2);
        assert!(!p1.exists());
        assert!(!p2.exists());
    }
}
