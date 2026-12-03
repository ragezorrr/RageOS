//! RageOS session manager: exports desktop environment variables, spawns `rage-compositor`,
//! starts `rage-daemons` and XDG autostart apps, and exposes `org.rageos.Session` over D-Bus.

use std::{
    collections::VecDeque,
    env, fs,
    fs::OpenOptions,
    io::{IsTerminal, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use rage_proto::dbus::{SESSION_PATH, SESSION_SERVICE};
use rage_sys::{
    dbus_clients::{system_bus, LogindManagerProxy},
    desktop_apps::{parse_desktop_entry, DesktopEntry},
    scheduler::{spawn_scoped_or_direct, systemd_user_available, CgroupSlice},
};
use tracing::{info, warn};
use zbus::{connection::Builder, interface};

struct SessionService {
    exit_flag: Arc<AtomicBool>,
}

#[interface(name = "org.rageos.Session")]
impl SessionService {
    async fn logout(&self) {
        info!("Session logout requested via D-Bus");
        self.exit_flag.store(true, Ordering::SeqCst);
    }

    async fn lock(&self) -> zbus::fdo::Result<()> {
        let conn = system_bus()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let logind = LogindManagerProxy::new(&conn)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        logind
            .lock_sessions()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn suspend(&self) -> zbus::fdo::Result<()> {
        let conn = system_bus()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let logind = LogindManagerProxy::new(&conn)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        logind
            .suspend(true)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn reboot(&self) -> zbus::fdo::Result<()> {
        let conn = system_bus()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let logind = LogindManagerProxy::new(&conn)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        logind
            .reboot(true)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn power_off(&self) -> zbus::fdo::Result<()> {
        let conn = system_bus()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let logind = LogindManagerProxy::new(&conn)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        logind
            .power_off(true)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }
}

/// Standard environment variables required for Wayland desktop integration.
pub fn session_env_pairs() -> [(&'static str, &'static str); 7] {
    [
        ("XDG_CURRENT_DESKTOP", "RageOS"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_SESSION_DESKTOP", "rage"),
        ("QT_QPA_PLATFORM", "wayland"),
        ("GDK_BACKEND", "wayland,x11"),
        ("MOZ_ENABLE_WAYLAND", "1"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "auto"),
    ]
}

fn export_session_env() {
    for (k, v) in session_env_pairs() {
        env::set_var(k, v);
    }
}

static TERM_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_term_signal(_sig: libc::c_int) {
    TERM_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGTERM, handle_term_signal as *const () as usize);
        libc::signal(libc::SIGINT, handle_term_signal as *const () as usize);
    }
}

fn list_rage_sockets(runtime: &PathBuf) -> Vec<String> {
    let Ok(entries) = fs::read_dir(runtime) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("wayland-rage-") && !name.ends_with(".lock"))
        .collect();
    out.sort();
    out
}

fn wait_for_wayland_socket(pre_existing: &[String], timeout: Duration) -> Option<String> {
    let runtime_dir = env::var_os("XDG_RUNTIME_DIR")?;
    let runtime = PathBuf::from(runtime_dir);
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        let current = list_rage_sockets(&runtime);
        if let Some(fresh) = current.iter().find(|s| !pre_existing.contains(s)) {
            return Some(fresh.clone());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    list_rage_sockets(&runtime).into_iter().last()
}

fn autostart_allowed_for_rageos(raw: &str) -> bool {
    let mut in_main = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_main = t == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            match k.trim() {
                "Hidden" if v.trim().eq_ignore_ascii_case("true") => return false,
                "OnlyShowIn" => {
                    let allowed = v
                        .split(';')
                        .map(str::trim)
                        .any(|d| d.eq_ignore_ascii_case("RageOS") || d.eq_ignore_ascii_case("rage"));
                    if !allowed {
                        return false;
                    }
                }
                "NotShowIn" => {
                    let blocked = v
                        .split(';')
                        .map(str::trim)
                        .any(|d| d.eq_ignore_ascii_case("RageOS") || d.eq_ignore_ascii_case("rage"));
                    if blocked {
                        return false;
                    }
                }
                _ => {}
            }
        }
    }
    true
}

/// Scans standard XDG autostart locations (`XDG_CONFIG_HOME/autostart` + `/etc/xdg/autostart`),
/// respecting `OnlyShowIn` / `NotShowIn` / `Hidden` and deduplicating user overrides over system files.
pub fn collect_autostart_entries() -> Vec<DesktopEntry> {
    let mut dirs = Vec::new();
    if let Some(cfg) = env::var_os("XDG_CONFIG_HOME") {
        dirs.push(PathBuf::from(cfg).join("autostart"));
    } else if let Some(home) = env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".config/autostart"));
    }
    dirs.push(PathBuf::from("/etc/xdg/autostart"));

    let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut entries = Vec::new();
    for dir in dirs {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read.flatten() {
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen_names.insert(stem.to_string()) {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path) {
                if !autostart_allowed_for_rageos(&raw) {
                    continue;
                }
                if let Some(parsed) = parse_desktop_entry(stem, &path, &raw) {
                    entries.push(parsed);
                }
            }
        }
    }
    entries
}

fn spawn_command_line(exec: &str) -> Option<Child> {
    let mut parts = exec.split_whitespace();
    let bin = parts.next()?;
    let args: Vec<String> = parts.map(str::to_string).collect();
    match spawn_scoped_or_direct(CgroupSlice::App, bin, &args, |_| {}) {
        Ok(child) => Some(child),
        Err(err) => {
            warn!(%exec, ?err, "Failed to spawn session process");
            None
        }
    }
}

const DAEMON_RESTART_MAX_BURST: usize = 10;
const DAEMON_RESTART_WINDOW: Duration = Duration::from_secs(30);
const DAEMON_RESTART_BACKOFF: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
struct DaemonSupervisorState {
    restart_times: VecDeque<Instant>,
    next_allowed_at: Option<Instant>,
}

impl DaemonSupervisorState {
    fn record_exit(&mut self, now: Instant) -> bool {
        while let Some(&front) = self.restart_times.front() {
            if now.saturating_duration_since(front) > DAEMON_RESTART_WINDOW {
                self.restart_times.pop_front();
            } else {
                break;
            }
        }
        if self.restart_times.len() >= DAEMON_RESTART_MAX_BURST {
            self.next_allowed_at = None;
            return false;
        }
        self.restart_times.push_back(now);
        self.next_allowed_at = Some(now + DAEMON_RESTART_BACKOFF);
        true
    }

    fn take_due_respawn(&mut self, now: Instant) -> bool {
        let Some(due) = self.next_allowed_at else {
            return false;
        };
        if now >= due {
            self.next_allowed_at = None;
            true
        } else {
            false
        }
    }
}

fn systemd_daemons_unit_installed() -> bool {
    if Path::new("/usr/lib/systemd/user/rage-daemons.service").is_file() {
        return true;
    }
    if let Some(cfg) = env::var_os("XDG_CONFIG_HOME") {
        if PathBuf::from(cfg)
            .join("systemd/user/rage-daemons.service")
            .is_file()
        {
            return true;
        }
    }
    env::var_os("HOME")
        .map(|h| {
            PathBuf::from(h)
                .join(".config/systemd/user/rage-daemons.service")
                .is_file()
        })
        .unwrap_or(false)
}

fn terminate_child_gracefully(child: &mut Child, timeout: Duration) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn clear_and_redirect_tty_stdio() {
    if !std::io::stdout().is_terminal() && !std::io::stderr().is_terminal() {
        return;
    }
    if std::io::stdout().is_terminal() {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(b"\x1b[?25l\x1b[2J\x1b[H");
        let _ = out.flush();
    }
    let _ = std::io::stderr().flush();
    let log_path = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|d| d.join("rage-session.log"));
    let target = log_path
        .and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok())
        .or_else(|| OpenOptions::new().write(true).open("/dev/null").ok());
    if let Some(file) = target {
        let fd = file.as_raw_fd();
        unsafe {
            libc::dup2(fd, libc::STDOUT_FILENO);
            libc::dup2(fd, libc::STDERR_FILENO);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    clear_and_redirect_tty_stdio();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    install_signal_handlers();
    export_session_env();
    info!("Starting RageOS session");

    let pre_sockets = env::var_os("XDG_RUNTIME_DIR")
        .map(|d| list_rage_sockets(&PathBuf::from(d)))
        .unwrap_or_default();

    let mut compositor = spawn_scoped_or_direct(CgroupSlice::Session, "rage-compositor", &[], |_| {})
        .map_err(|e| format!("Failed to start rage-compositor: {e}"))?;

    let mut systemd_target_started = false;
    if let Some(socket) = wait_for_wayland_socket(&pre_sockets, Duration::from_secs(6)) {
        info!(%socket, "Compositor Wayland socket ready");
        env::set_var("WAYLAND_DISPLAY", &socket);
        let _ = Command::new("dbus-update-activation-environment")
            .args(["--systemd", "--all"])
            .status();
        let _ = Command::new("systemctl")
            .args([
                "--user",
                "import-environment",
                "WAYLAND_DISPLAY",
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_TYPE",
                "XDG_SESSION_DESKTOP",
                "QT_QPA_PLATFORM",
                "GDK_BACKEND",
                "MOZ_ENABLE_WAYLAND",
                "ELECTRON_OZONE_PLATFORM_HINT",
            ])
            .status();
        if systemd_user_available() {
            systemd_target_started = Command::new("systemctl")
                .args(["--user", "start", "rageos-session.target"])
                .status()
                .is_ok_and(|s| s.success());
        }
    } else {
        warn!("Timed out waiting for rage-compositor Wayland socket");
    }

    let daemons_managed_by_systemd = systemd_target_started
        && systemd_daemons_unit_installed()
        && Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", "rage-daemons.service"])
            .status()
            .is_ok_and(|s| s.success());

    let mut fallback_daemons: Option<Child> = if daemons_managed_by_systemd {
        info!("rage-daemons supervised by systemd user service");
        None
    } else {
        match spawn_scoped_or_direct(CgroupSlice::Session, "rage-daemons", &[], |_| {}) {
            Ok(child) => Some(child),
            Err(err) => {
                warn!(?err, "Failed to start fallback rage-daemons process");
                None
            }
        }
    };
    let mut supervisor = DaemonSupervisorState::default();
    let mut children: Vec<Child> = Vec::new();

    for entry in collect_autostart_entries() {
        let cmd = entry.clean_exec();
        if let Some(child) = spawn_command_line(&cmd) {
            children.push(child);
        }
    }

    let exit_flag = Arc::new(AtomicBool::new(false));
    let service_flag = exit_flag.clone();
    std::thread::spawn(move || {
        let () = futures_lite::future::block_on(async move {
            let Ok(builder) = Builder::session() else {
                return;
            };
            let Ok(builder) = builder.name(SESSION_SERVICE) else {
                return;
            };
            let Ok(builder) = builder.serve_at(
                SESSION_PATH,
                SessionService {
                    exit_flag: service_flag,
                },
            ) else {
                return;
            };
            if let Ok(_conn) = builder.build().await {
                std::future::pending::<()>().await;
            }
        });
    });

    loop {
        if exit_flag.load(Ordering::SeqCst) || TERM_REQUESTED.load(Ordering::SeqCst) {
            info!("Session exit requested; terminating compositor");
            terminate_child_gracefully(&mut compositor, Duration::from_secs(2));
            break;
        }
        if let Some(status) = compositor.try_wait()? {
            info!(?status, "Compositor exited; ending session");
            break;
        }
        if !daemons_managed_by_systemd {
            if let Some(child) = fallback_daemons.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    warn!(?status, "rage-daemons exited unexpectedly; scheduling restart");
                    fallback_daemons = None;
                    if !supervisor.record_exit(Instant::now()) {
                        warn!("rage-daemons hit restart burst limit; disabling fallback respawn");
                    }
                }
            } else if supervisor.take_due_respawn(Instant::now()) {
                match spawn_scoped_or_direct(CgroupSlice::Session, "rage-daemons", &[], |_| {}) {
                    Ok(child) => {
                        info!("Respawned rage-daemons background service");
                        fallback_daemons = Some(child);
                    }
                    Err(err) => {
                        warn!(?err, "Failed to respawn rage-daemons");
                        supervisor.record_exit(Instant::now());
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    if systemd_target_started {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "rageos-session.target"])
            .status();
    }
    if let Some(mut daemons) = fallback_daemons {
        terminate_child_gracefully(&mut daemons, Duration::from_secs(2));
    }
    for mut child in children {
        terminate_child_gracefully(&mut child, Duration::from_millis(800));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defines_wayland_session_environment() {
        let pairs = session_env_pairs();
        assert!(pairs.contains(&("XDG_CURRENT_DESKTOP", "RageOS")));
        assert!(pairs.contains(&("XDG_SESSION_TYPE", "wayland")));
        assert!(pairs.contains(&("ELECTRON_OZONE_PLATFORM_HINT", "auto")));
    }

    #[test]
    fn daemon_supervisor_restarts_with_backoff_and_respects_burst_limit() {
        let mut sup = DaemonSupervisorState::default();
        let t0 = Instant::now();
        for i in 0..DAEMON_RESTART_MAX_BURST {
            let now = t0 + Duration::from_millis((i as u64) * 100);
            assert!(sup.record_exit(now));
            assert!(!sup.take_due_respawn(now + Duration::from_millis(500)));
            assert!(sup.take_due_respawn(now + DAEMON_RESTART_BACKOFF));
            assert!(!sup.take_due_respawn(now + DAEMON_RESTART_BACKOFF));
        }
        let burst_hit = t0 + Duration::from_secs(2);
        assert!(!sup.record_exit(burst_hit));

        let after_window = t0 + DAEMON_RESTART_WINDOW + Duration::from_secs(2);
        assert!(sup.record_exit(after_window));
    }
}
