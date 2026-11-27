//! FreeDesktop Trash specification implementation (`$XDG_DATA_HOME/Trash`).

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub name: String,
    pub original_path: PathBuf,
    pub deletion_date: String,
    pub file_path: PathBuf,
    pub info_path: PathBuf,
}

/// Resolves `(trash_files_dir, trash_info_dir)` according to the XDG Trash specification.
pub fn trash_dirs() -> io::Result<(PathBuf, PathBuf)> {
    let base = if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(xdg)
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".local/share")
    } else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Neither XDG_DATA_HOME nor HOME is set",
        ));
    };
    let trash = base.join("Trash");
    Ok((trash.join("files"), trash.join("info")))
}

/// Formats `.trashinfo` metadata content.
pub fn format_trashinfo(original_path: &Path, deletion_date: &str) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        original_path.display(),
        deletion_date
    )
}

/// Parses `.trashinfo` file content returning `(original_path, deletion_date)`.
pub fn parse_trashinfo(content: &str) -> Option<(PathBuf, String)> {
    let mut path = None;
    let mut date = None;
    for line in content.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Path=") {
            path = Some(PathBuf::from(v));
        } else if let Some(v) = t.strip_prefix("DeletionDate=") {
            date = Some(v.to_string());
        }
    }
    Some((path?, date.unwrap_or_default()))
}

fn copy_path_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        return std::os::unix::fs::symlink(target, dst);
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_path_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // Cross-filesystem move (EXDEV = 18): fall back to recursive copy + source cleanup
        Err(err) if err.raw_os_error() == Some(18) => {
            copy_path_recursive(src, dst)?;
            let meta = fs::symlink_metadata(src)?;
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(src)
            } else {
                fs::remove_file(src)
            }
        }
        Err(err) => Err(err),
    }
}

/// Moves a file or directory to the user's Trash.
pub fn move_to_trash(target: &Path) -> io::Result<TrashEntry> {
    let (files_dir, info_dir) = trash_dirs()?;
    fs::create_dir_all(&files_dir)?;
    fs::create_dir_all(&info_dir)?;

    let meta = fs::symlink_metadata(target)?;
    let abs = if meta.file_type().is_symlink() {
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            std::env::current_dir()?.join(target)
        }
    } else {
        fs::canonicalize(target)?
    };
    let base_name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != ".." && !n.contains('/'))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid file name"))?;

    let mut candidate = base_name.to_string();
    let mut suffix = 1u32;
    while files_dir.join(&candidate).exists() || info_dir.join(format!("{candidate}.trashinfo")).exists() {
        candidate = format!("{base_name}.{suffix}");
        suffix += 1;
    }

    let dest_file = files_dir.join(&candidate);
    let dest_info = info_dir.join(format!("{candidate}.trashinfo"));
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let deletion_date = format!("unix:{secs}");

    fs::write(&dest_info, format_trashinfo(&abs, &deletion_date))?;
    if let Err(err) = move_path(&abs, &dest_file) {
        let _ = fs::remove_file(&dest_info);
        return Err(err);
    }

    Ok(TrashEntry {
        name: candidate,
        original_path: abs,
        deletion_date,
        file_path: dest_file,
        info_path: dest_info,
    })
}

/// Restores a trashed entry back to its original path (appending a suffix if that path already exists).
pub fn restore_from_trash(entry: &TrashEntry) -> io::Result<PathBuf> {
    if !entry.file_path.exists() && fs::symlink_metadata(&entry.file_path).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Trashed file is missing",
        ));
    }
    if let Some(parent) = entry.original_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut target = entry.original_path.clone();
    if target.exists() || fs::symlink_metadata(&target).is_ok() {
        let parent = entry.original_path.parent().unwrap_or_else(|| Path::new("/"));
        let name = entry
            .original_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&entry.name);
        let stem = Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(name);
        let ext = Path::new(name).extension().and_then(|e| e.to_str());
        for n in 1..1000 {
            let candidate = match ext {
                Some(e) => format!("{stem} (restored {n}).{e}"),
                None => format!("{stem} (restored {n})"),
            };
            let p = parent.join(candidate);
            if !p.exists() && fs::symlink_metadata(&p).is_err() {
                target = p;
                break;
            }
        }
    }
    move_path(&entry.file_path, &target)?;
    let _ = fs::remove_file(&entry.info_path);
    Ok(target)
}

/// Lists all entries currently inside the user's Trash.
pub fn list_trash() -> io::Result<Vec<TrashEntry>> {
    let (files_dir, info_dir) = trash_dirs()?;
    if !info_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&info_dir)?.flatten() {
        let info_path = entry.path();
        if info_path.extension().and_then(|e| e.to_str()) != Some("trashinfo") {
            continue;
        }
        let Some(name) = info_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            continue;
        }
        let Ok(content) = fs::read_to_string(&info_path) else {
            continue;
        };
        if let Some((original_path, deletion_date)) = parse_trashinfo(&content) {
            out.push(TrashEntry {
                name: name.to_string(),
                original_path,
                deletion_date,
                file_path: files_dir.join(name),
                info_path,
            });
        }
    }
    Ok(out)
}

/// Permanently deletes all items currently stored in the user's XDG Trash.
pub fn empty_trash() -> io::Result<usize> {
    let entries = list_trash()?;
    let mut removed = 0;
    for entry in entries {
        if let Ok(meta) = fs::symlink_metadata(&entry.file_path) {
            if meta.file_type().is_dir() {
                let _ = fs::remove_dir_all(&entry.file_path);
            } else {
                let _ = fs::remove_file(&entry.file_path);
            }
        }
        if entry.info_path.exists() && fs::remove_file(&entry.info_path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_trashinfo() {
        let raw = format_trashinfo(Path::new("/home/anc/notes.txt"), "2026-11-26T09:45:00");
        let (path, date) = parse_trashinfo(&raw).expect("valid trashinfo");
        assert_eq!(path, PathBuf::from("/home/anc/notes.txt"));
        assert_eq!(date, "2026-11-26T09:45:00");
    }

    #[test]
    fn restores_trashed_file_to_original_location() {
        let base = std::env::temp_dir().join("rage_trash_restore_test");
        let _ = fs::remove_dir_all(&base);
        let orig_dir = base.join("orig");
        let trash_dir = base.join("trash");
        fs::create_dir_all(&orig_dir).unwrap();
        fs::create_dir_all(&trash_dir).unwrap();

        let original_path = orig_dir.join("doc.txt");
        let trashed_file = trash_dir.join("doc.txt");
        let info_path = trash_dir.join("doc.txt.trashinfo");
        fs::write(&trashed_file, "restored payload").unwrap();
        fs::write(&info_path, format_trashinfo(&original_path, "unix:100")).unwrap();

        let entry = TrashEntry {
            name: "doc.txt".into(),
            original_path: original_path.clone(),
            deletion_date: "unix:100".into(),
            file_path: trashed_file.clone(),
            info_path: info_path.clone(),
        };
        let restored = restore_from_trash(&entry).unwrap();
        assert_eq!(restored, original_path);
        assert_eq!(fs::read_to_string(&original_path).unwrap(), "restored payload");
        assert!(!trashed_file.exists());
        assert!(!info_path.exists());
        let _ = fs::remove_dir_all(&base);
    }
}
