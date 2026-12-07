//! System integration layer for RageOS: D-Bus clients, XDG `.desktop` apps, Trash, and sysfs.

pub mod archive;
pub mod audio;
pub mod dbus_clients;
pub mod desktop_apps;
pub mod fs_watch;
pub mod hash;
pub mod recent;
pub mod scheduler;
pub mod system_info;
pub mod trash;
pub mod updates;
