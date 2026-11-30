mod backend_drm;
mod backend_winit;
mod cursor;
mod grabs;
mod handlers;
mod shaders;
mod shell;
mod shell_ui;
mod state;
mod wm_ui;
mod xwayland;

use tracing::info;
use tracing_subscriber::EnvFilter;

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
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let (backend, greeter) = select_backend();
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
