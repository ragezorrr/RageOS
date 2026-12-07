//! Pure-Rust non-blocking Linux `inotify` directory watcher.

use std::{
    ffi::CString,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

const WATCH_MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_MODIFY
    | libc::IN_ATTRIB
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// Watches a single directory for filesystem changes without polling `read_dir`.
pub struct DirWatcher {
    fd: i32,
    wd: Option<i32>,
    watched: Option<PathBuf>,
}

impl DirWatcher {
    /// Creates a new non-blocking `inotify` watcher instance.
    pub fn new() -> io::Result<Self> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd,
            wd: None,
            watched: None,
        })
    }

    /// Replaces the watched directory with `dir`. No-op when `dir` is already watched.
    pub fn watch(&mut self, dir: &Path) -> io::Result<()> {
        if self.watched.as_deref() == Some(dir) && self.wd.is_some() {
            return Ok(());
        }
        self.unwatch();
        let c_path = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
        let wd = unsafe { libc::inotify_add_watch(self.fd, c_path.as_ptr(), WATCH_MASK) };
        if wd < 0 {
            return Err(io::Error::last_os_error());
        }
        self.wd = Some(wd);
        self.watched = Some(dir.to_path_buf());
        Ok(())
    }

    /// Stops watching any currently registered directory.
    pub fn unwatch(&mut self) {
        if let Some(wd) = self.wd.take() {
            unsafe {
                libc::inotify_rm_watch(self.fd, wd);
            }
        }
        self.watched = None;
    }

    /// Drains queued `inotify` events and returns `true` if any change event occurred.
    pub fn poll_changed(&mut self) -> bool {
        let mut buf = [0u8; 4096];
        let mut any = false;
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                any = true;
            } else {
                break;
            }
        }
        any
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.unwatch();
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn watches_directory_create_and_remove_without_spurious_events() {
        let dir = std::env::temp_dir().join(format!("rage_fswatch_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut watcher = DirWatcher::new().expect("inotify_init1 should succeed");
        watcher.watch(&dir).expect("watch should succeed");
        assert!(!watcher.poll_changed(), "idle directory should have no events");

        let file = dir.join("sample.txt");
        fs::write(&file, b"hello").unwrap();
        assert!(watcher.poll_changed(), "creating file should trigger event");
        assert!(!watcher.poll_changed(), "draining should clear queued events");

        fs::remove_file(&file).unwrap();
        assert!(watcher.poll_changed(), "removing file should trigger event");

        watcher.unwatch();
        let _ = fs::remove_dir_all(&dir);
    }
}
