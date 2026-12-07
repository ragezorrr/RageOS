mod backend_drm;
mod backend_winit;
mod cursor;
mod grabs;
mod handlers;
mod protocols;
mod screencast;
mod shaders;
mod shell;
mod shell_ui;
mod ssd;
mod state;
mod wm_ui;
mod xwayland;

use std::{
    fs::OpenOptions,
    io::{IsTerminal, Write},
    os::fd::AsRawFd,
    path::PathBuf,
};
use tracing::info;
use tracing_subscriber::EnvFilter;

fn silence_tty_stdio(log_name: &str) {
    if !std::io::stdout().is_terminal() && !std::io::stderr().is_terminal() {
        return;
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let log_path = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|d| d.join(log_name));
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    Winit,
    Drm,
}

fn select_backend() -> (BackendKind, bool) {
    let mut args = std::env::args().skip(1);
    let mut backend = None;
    let mut greeter = false;
    while let Some(arg) = args.next() {
        if arg == "--backend" {
            if let Some(val) = args.next() {
                backend = Some(match val.as_str() {
                    "drm" => BackendKind::Drm,
                    "winit" => BackendKind::Winit,
                    _ => auto_backend(),
                });
            }
        } else if arg == "--drm" {
            backend = Some(BackendKind::Drm);
        } else if arg == "--winit" {
            backend = Some(BackendKind::Winit);
        } else if arg == "--greeter" {
            greeter = true;
        }
    }
    (backend.unwrap_or_else(auto_backend), greeter)
}

fn auto_backend() -> BackendKind {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        BackendKind::Winit
    } else {
        BackendKind::Drm
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (backend, greeter) = select_backend();
    if backend == BackendKind::Drm {
        silence_tty_stdio("rage-compositor.log");
    }
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if greeter {
        std::env::set_var("RAGE_GREETER", "1");
    }

    match backend {
        BackendKind::Winit => {
            info!("Starting RageOS Wayland compositor (nested winit backend)");
            backend_winit::run()
        }
        BackendKind::Drm => {
            info!("Starting RageOS Wayland compositor (native DRM/KMS backend)");
            backend_drm::run()
        }
    }
}
