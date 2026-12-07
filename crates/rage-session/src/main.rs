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

use rage_proto::dbus::{SESSION_PATH, SESSION_SERVICE, SHELL_PATH, SHELL_SERVICE};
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
pub fn session_env_pairs() -> [(&'static str, &'static str); 11] {
    [
        ("XDG_CURRENT_DESKTOP", "RageOS"),
        ("XDG_SESSION_TYPE", "wayland"),
        ("XDG_SESSION_DESKTOP", "RageOS"),
        ("QT_QPA_PLATFORM", "wayland;xcb"),
        ("QT_QPA_PLATFORMTHEME", "xdgdesktopportal"),
        ("GDK_BACKEND", "wayland,x11"),
        ("GTK_USE_PORTAL", "1"),
        ("MOZ_ENABLE_WAYLAND", "1"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "auto"),
        ("XCURSOR_THEME", "RageOS"),
        ("XCURSOR_SIZE", "24"),
    ]
}

fn export_session_env() {
    for (k, v) in session_env_pairs() {
        env::set_var(k, v);
    }
}

fn import_session_environment() {
    let _ = Command::new("dbus-update-activation-environment")
        .args(["--systemd", "--all"])
        .status();
    let mut keys: Vec<&str> = session_env_pairs().into_iter().map(|(k, _)| k).collect();
    for extra in ["WAYLAND_DISPLAY", "DISPLAY", "SSH_AUTH_SOCK"] {
        if env::var_os(extra).is_some() {
            keys.push(extra);
        }
    }
    let _ = Command::new("systemctl")
        .arg("--user")
        .arg("import-environment")
        .args(&keys)
        .status();
}

/// Parses `KEY=VALUE` lines emitted by `gnome-keyring-daemon --start`.
pub fn parse_keyring_env_output(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let (k, v) = trimmed.split_once('=')?;
            let k = k.trim();
            if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return None;
            }
            Some((k.to_string(), v.trim().to_string()))
        })
        .collect()
}

fn start_secret_keyring() {
    let Ok(output) = Command::new("gnome-keyring-daemon")
        .args(["--start", "--components=secrets,pkcs11"])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for (k, v) in parse_keyring_env_output(&text) {
        if !v.is_empty() {
            env::set_var(&k, &v);
        }
    }
}

fn query_xwayland_display(timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    futures_lite::future::block_on(async move {
        while Instant::now() < deadline {
            if let Ok(conn) = zbus::Connection::session().await {
                if let Ok(reply) = conn
                    .call_method(
                        Some(SHELL_SERVICE),
                        SHELL_PATH,
                        Some("org.rageos.Shell"),
                        "GetXWaylandDisplay",
                        &(),
                    )
                    .await
                {
                    if let Ok(disp) = reply.body().deserialize::<String>() {
                        let trimmed = disp.trim();
                        if !trimmed.is_empty() {
                            return Some(trimmed.to_string());
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    })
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

const COMPOSITOR_RESTART_MAX_BURST: usize = 3;
const COMPOSITOR_RESTART_WINDOW: Duration = Duration::from_secs(30);
const COMPOSITOR_RESTART_BACKOFF: Duration = Duration::from_millis(500);

#[derive(Debug, Default)]
struct CompositorSupervisorState {
    crash_times: VecDeque<Instant>,
}

impl CompositorSupervisorState {
    fn record_crash(&mut self, now: Instant) -> bool {
        while let Some(&front) = self.crash_times.front() {
            if now.saturating_duration_since(front) > COMPOSITOR_RESTART_WINDOW {
                self.crash_times.pop_front();
            } else {
                break;
            }
        }
        if self.crash_times.len() >= COMPOSITOR_RESTART_MAX_BURST {
            return false;
        }
        self.crash_times.push_back(now);
        true
    }
}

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
    let mut last_wayland_socket: Option<String> = None;
    if let Some(socket) = wait_for_wayland_socket(&pre_sockets, Duration::from_secs(6)) {
        info!(%socket, "Compositor Wayland socket ready");
        env::set_var("WAYLAND_DISPLAY", &socket);
        last_wayland_socket = Some(socket);
        if let Some(disp) = query_xwayland_display(Duration::from_millis(2500)) {
            info!(%disp, "XWayland DISPLAY ready");
            env::set_var("DISPLAY", disp);
        }
        start_secret_keyring();
        import_session_environment();
        if systemd_user_available() {
            systemd_target_started = Command::new("systemctl")
                .args(["--user", "start", "rageos-session.target"])
                .status()
                .is_ok_and(|s| s.success());
        }
    } else {
        warn!("Timed out waiting for rage-compositor Wayland socket");
        start_secret_keyring();
        import_session_environment();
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

    let mut compositor_supervisor = CompositorSupervisorState::default();
    loop {
        if exit_flag.load(Ordering::SeqCst) || TERM_REQUESTED.load(Ordering::SeqCst) {
            info!("Session exit requested; terminating compositor");
            terminate_child_gracefully(&mut compositor, Duration::from_secs(2));
            break;
        }
        if let Some(status) = compositor.try_wait()? {
            if status.success() || exit_flag.load(Ordering::SeqCst) || TERM_REQUESTED.load(Ordering::SeqCst) {
                info!(?status, "Compositor exited cleanly; ending session");
                break;
            }
            if !compositor_supervisor.record_crash(Instant::now()) {
                warn!(?status, "rage-compositor exceeded crash restart limit; ending session");
                break;
            }
            warn!(?status, "rage-compositor crashed unexpectedly; recovering session");
            if let (Some(rt_dir), Some(old_sock)) = (env::var_os("XDG_RUNTIME_DIR"), last_wayland_socket.take()) {
                let p = PathBuf::from(&rt_dir).join(&old_sock);
                let _ = fs::remove_file(&p);
                let _ = fs::remove_file(PathBuf::from(&rt_dir).join(format!("{old_sock}.lock")));
            }
            std::thread::sleep(COMPOSITOR_RESTART_BACKOFF);
            let before_sockets = env::var_os("XDG_RUNTIME_DIR")
                .map(|d| list_rage_sockets(&PathBuf::from(d)))
                .unwrap_or_default();
            match spawn_scoped_or_direct(CgroupSlice::Session, "rage-compositor", &[], |_| {}) {
                Ok(new_comp) => {
                    compositor = new_comp;
                    if let Some(sock) = wait_for_wayland_socket(&before_sockets, Duration::from_secs(6)) {
                        info!(%sock, "Recovered rage-compositor Wayland socket");
                        env::set_var("WAYLAND_DISPLAY", &sock);
                        last_wayland_socket = Some(sock);
                        if let Some(disp) = query_xwayland_display(Duration::from_millis(2500)) {
                            env::set_var("DISPLAY", disp);
                        }
                        import_session_environment();
                    } else {
                        warn!("Recovered compositor did not expose a Wayland socket in time");
                    }
                }
                Err(err) => {
                    warn!(?err, "Failed to respawn rage-compositor; ending session");
                    break;
                }
            }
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
        assert!(pairs.contains(&("XDG_SESSION_DESKTOP", "RageOS")));
        assert!(pairs.contains(&("QT_QPA_PLATFORM", "wayland;xcb")));
        assert!(pairs.contains(&("GTK_USE_PORTAL", "1")));
        assert!(pairs.contains(&("XCURSOR_THEME", "RageOS")));
        assert!(pairs.contains(&("ELECTRON_OZONE_PLATFORM_HINT", "auto")));
    }

    #[test]
    fn parses_keyring_daemon_env_exports() {
        let parsed = parse_keyring_env_output(
            "SSH_AUTH_SOCK=/run/user/1000/keyring/ssh\nGNOME_KEYRING_CONTROL=/run/user/1000/keyring\n",
        );
        assert_eq!(
            parsed,
            vec![
                ("SSH_AUTH_SOCK".into(), "/run/user/1000/keyring/ssh".into()),
                ("GNOME_KEYRING_CONTROL".into(), "/run/user/1000/keyring".into()),
            ]
        );
    }

    #[test]
    fn compositor_supervisor_restarts_within_burst_limit_and_resets_after_window() {
        let mut sup = CompositorSupervisorState::default();
        let t0 = Instant::now();
        for i in 0..COMPOSITOR_RESTART_MAX_BURST {
            assert!(sup.record_crash(t0 + Duration::from_secs(i as u64)));
        }
        assert!(!sup.record_crash(t0 + Duration::from_secs(5)));
        assert!(sup.record_crash(t0 + COMPOSITOR_RESTART_WINDOW + Duration::from_secs(2)));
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
