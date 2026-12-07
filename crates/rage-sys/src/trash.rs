//! FreeDesktop Trash specification implementation (`$XDG_DATA_HOME/Trash`).

use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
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

/// Percent-encodes a path according to RFC 3986 / XDG Trash rules (preserving `/`).
pub fn encode_trash_path(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let raw = path.as_os_str().as_encoded_bytes();
    let mut out = String::with_capacity(raw.len() + 16);
    for &b in raw {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Decodes a percent-encoded `.trashinfo` `Path=` value back into a `PathBuf`.
pub fn decode_trash_path(encoded: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// Formats a Unix timestamp as ISO-8601 local time `YYYY-MM-DDThh:mm:ss` per XDG Trash spec.
pub fn format_deletion_date(unix_secs: u64) -> String {
    let time = unix_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&time, &mut tm).is_null() };
    if ok {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    } else {
        "1970-01-01T00:00:00".to_string()
    }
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

fn find_mountpoint_for(path: &Path) -> Option<PathBuf> {
    let mounts = fs::read_to_string("/proc/mounts").ok()?;
    let mut best: Option<PathBuf> = None;
    let mut best_len = 0usize;
    for line in mounts.lines() {
        let mut parts = line.split_whitespace();
        let _dev = parts.next()?;
        let raw_mp = parts.next()?;
        let mp_decoded = raw_mp
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        let mp = PathBuf::from(&mp_decoded);
        if mp == Path::new("/") {
            continue;
        }
        if path.starts_with(&mp) && mp_decoded.len() > best_len {
            best_len = mp_decoded.len();
            best = Some(mp);
        }
    }
    best
}

fn resolve_trash_dirs_for_target(target_abs: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let home_trash = trash_dirs()?;
    if let Ok(home_parent_meta) = fs::metadata(home_trash.0.parent().unwrap_or(&home_trash.0))
        .or_else(|_| fs::metadata(home_trash.0.parent().and_then(|p| p.parent()).unwrap_or(Path::new("/"))))
    {
        if let Ok(target_meta) = fs::symlink_metadata(target_abs) {
            if home_parent_meta.dev() != target_meta.dev() {
                if let Some(mp) = find_mountpoint_for(target_abs) {
                    let uid = unsafe { libc::getuid() };
                    let top_trash = mp.join(format!(".Trash-{uid}"));
                    let files_dir = top_trash.join("files");
                    let info_dir = top_trash.join("info");
                    if fs::create_dir_all(&files_dir).is_ok() && fs::create_dir_all(&info_dir).is_ok() {
                        let _ = fs::set_permissions(&top_trash, fs::Permissions::from_mode(0o700));
                        return Ok((files_dir, info_dir));
                    }
                }
            }
        }
    }
    Ok(home_trash)
}

fn all_trash_roots() -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut roots = vec![trash_dirs()?];
    let mut seen = HashSet::new();
    if let Ok(c) = fs::canonicalize(&roots[0].1) {
        seen.insert(c);
    }
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        let uid = unsafe { libc::getuid() };
        let suffix = format!(".Trash-{uid}");
        for line in mounts.lines() {
            let Some(raw_mp) = line.split_whitespace().nth(1) else {
                continue;
            };
            let mp = PathBuf::from(raw_mp.replace("\\040", " "));
            let top = mp.join(&suffix);
            let files = top.join("files");
            let info = top.join("info");
            if info.is_dir() {
                let canon = fs::canonicalize(&info).unwrap_or_else(|_| info.clone());
                if seen.insert(canon) {
                    roots.push((files, info));
                }
            }
        }
    }
    Ok(roots)
}

/// Formats `.trashinfo` metadata content using percent-encoded paths.
pub fn format_trashinfo(original_path: &Path, deletion_date: &str) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode_trash_path(original_path),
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
            path = Some(decode_trash_path(v));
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

/// Moves a file or directory to the user's Trash (`<mount>/.Trash-$UID` when on a different filesystem and writable, else `$XDG_DATA_HOME/Trash`).
pub fn move_to_trash(target: &Path) -> io::Result<TrashEntry> {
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
    let (files_dir, info_dir) = resolve_trash_dirs_for_target(&abs)?;
    fs::create_dir_all(&files_dir)?;
    fs::create_dir_all(&info_dir)?;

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
    let deletion_date = format_deletion_date(secs);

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

/// Lists all entries currently inside the user's Trash roots.
pub fn list_trash() -> io::Result<Vec<TrashEntry>> {
    let mut out = Vec::new();
    for (files_dir, info_dir) in all_trash_roots()? {
        if !info_dir.exists() {
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&info_dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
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
    fn roundtrips_trashinfo_and_percent_encodes_spaces_and_unicode() {
        let orig = Path::new("/home/anc/My Docs/отчёт 100%.txt");
        let raw = format_trashinfo(orig, "2026-11-26T09:45:00");
        assert!(raw.contains("Path=/home/anc/My%20Docs/"));
        assert!(raw.contains("100%25.txt"));
        assert!(!raw.contains("My Docs"));
        let (path, date) = parse_trashinfo(&raw).expect("valid trashinfo");
        assert_eq!(path, orig);
        assert_eq!(date, "2026-11-26T09:45:00");
    }

    #[test]
    fn formats_iso8601_deletion_date() {
        let formatted = format_deletion_date(1_700_000_000);
        assert_eq!(formatted.len(), 19);
        assert_eq!(formatted.as_bytes()[4], b'-');
        assert_eq!(formatted.as_bytes()[7], b'-');
        assert_eq!(formatted.as_bytes()[10], b'T');
        assert_eq!(formatted.as_bytes()[13], b':');
        assert_eq!(formatted.as_bytes()[16], b':');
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
