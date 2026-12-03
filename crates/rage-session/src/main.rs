//! RageOS session manager: exports desktop environment variables, spawns `rage-compositor`,
//! starts `rage-daemons` and XDG autostart apps, and exposes `org.rageos.Session` over D-Bus.

use std::{
    env, fs,
    fs::OpenOptions,
    io::{IsTerminal, Write},
    os::fd::AsRawFd,
    path::PathBuf,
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
    match Command::new(bin).args(parts).spawn() {
        Ok(child) => Some(child),
        Err(err) => {
            warn!(%exec, ?err, "Failed to spawn session process");
            None
        }
    }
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

    let mut compositor = Command::new("rage-compositor")
        .spawn()
        .map_err(|e| format!("Failed to start rage-compositor: {e}"))?;

    if let Some(socket) = wait_for_wayland_socket(&pre_sockets, Duration::from_secs(6)) {
        info!(%socket, "Compositor Wayland socket ready");
        env::set_var("WAYLAND_DISPLAY", &socket);
        let _ = Command::new("dbus-update-activation-environment")
            .args(["--systemd", "--all"])
            .status();
        let _ = Command::new("systemctl")
            .args(["--user", "start", "rageos-session.target"])
            .status();
    } else {
        warn!("Timed out waiting for rage-compositor Wayland socket");
    }

    let mut children: Vec<Child> = Vec::new();
    if let Some(daemons) = spawn_command_line("rage-daemons") {
        children.push(daemons);
    }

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
            let _ = compositor.kill();
            let _ = compositor.wait();
            break;
        }
        if let Some(status) = compositor.try_wait()? {
            info!(?status, "Compositor exited; ending session");
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    for mut child in children {
        let _ = child.kill();
        let _ = child.wait();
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
}
