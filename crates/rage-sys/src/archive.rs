//! Pure-Rust ZIP creation/extraction and safe archive unpacking for RageOS.

use std::{
    fmt,
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use crc32fast::Hasher as Crc32;
use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};

const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const UTF8_FLAG: u16 = 0x0800;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const VERSION_DEFLATE: u16 = 20;
const VERSION_MADE_BY_UNIX: u16 = (3 << 8) | 20;
const CHUNK_SIZE: usize = 64 * 1024;
const SMALL_COMPRESS_THRESHOLD: u64 = 256 * 1024;

const COMPOUND_SUFFIXES: &[&str] = &[
    ".tar.zst",
    ".tar.xz",
    ".tar.gz",
    ".tar.bz2",
    ".tar.lzma",
];

const SINGLE_SUFFIXES: &[&str] = &[
    ".zip", ".tgz", ".txz", ".tzst", ".tbz2", ".tar", ".7z", ".rar",
];

/// Progress snapshot emitted while compressing or extracting an archive.
#[derive(Debug, Clone)]
pub struct ArchiveProgress {
    pub processed_bytes: u64,
    pub total_bytes: u64,
    pub current_entry: String,
}

/// Errors produced by pure-Rust ZIP operations or external unpack helpers.
#[derive(Debug)]
pub enum ArchiveError {
    Io(std::io::Error),
    InvalidFormat(String),
    UnsupportedEncryption(String),
    PathTraversal(String),
    Canceled,
    ToolFailed(String),
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::InvalidFormat(msg)
            | Self::UnsupportedEncryption(msg)
            | Self::PathTraversal(msg)
            | Self::ToolFailed(msg) => f.write_str(msg),
            Self::Canceled => f.write_str("Operation canceled"),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<std::io::Error> for ArchiveError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Returns true when `path` has a supported archive extension.
pub fn is_archive_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    COMPOUND_SUFFIXES
        .iter()
        .chain(SINGLE_SUFFIXES.iter())
        .any(|ext| lower.ends_with(ext))
}

/// Computes the base folder name when extracting `file_name` by stripping archive suffixes.
pub fn archive_base_name(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    for suffix in COMPOUND_SUFFIXES.iter().chain(SINGLE_SUFFIXES.iter()) {
        if lower.ends_with(suffix) && file_name.len() > suffix.len() {
            return file_name[..file_name.len() - suffix.len()].to_string();
        }
    }
    match file_name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => "Extracted".to_string(),
    }
}

/// Allocates a collision-free path under `dir` using `name (1)`, `name (2)`, etc. when needed.
pub fn unique_non_colliding_path(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let direct = dir.join(name);
    if fs::symlink_metadata(&direct).is_err() {
        return direct;
    }
    let (stem, ext) = if is_dir {
        (name, None)
    } else {
        match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
            _ => (name, None),
        }
    };
    for idx in 1..10_000 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = dir.join(candidate_name);
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    dir.join(format!("{name}.new"))
}

struct TempGuard {
    path: PathBuf,
    is_dir: bool,
    active: bool,
}

impl TempGuard {
    fn file(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: false,
            active: true,
        }
    }

    fn dir(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: true,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.active {
            if self.is_dir {
                let _ = fs::remove_dir_all(&self.path);
            } else {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

fn temp_tag(prefix: &str) -> String {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(".{prefix}-{pid}-{nanos}")
}

#[derive(Debug)]
struct SourceItem {
    fs_path: PathBuf,
    zip_name: String,
    is_dir: bool,
    size: u64,
    unix_mode: u32,
    dos_time: u16,
    dos_date: u16,
}

struct CentralEntryRecord {
    name: String,
    flags: u16,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    comp_size: u32,
    uncomp_size: u32,
    external_attrs: u32,
    local_offset: u32,
}

fn dos_datetime_from_meta(meta: &fs::Metadata) -> (u16, u16) {
    let secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(946_684_800);
    // Approximate UTC breakdown sufficient for DOS ZIP timestamps.
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3_600) as u16;
    let min = ((rem % 3_600) / 60) as u16;
    let sec = ((rem % 60) / 2) as u16;

    // Convert Unix day offset since 1970-01-01 to civil Y/M/D (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let month = (mp + if mp < 10 { 3 } else { -9 }) as u16;
    let year = (y + if month <= 2 { 1 } else { 0 }).clamp(1980, 2107) as u16;

    let dos_time = (hour << 11) | (min << 5) | sec;
    let dos_date = ((year - 1980) << 9) | (month << 5) | day;
    (dos_time, dos_date)
}

fn collect_zip_sources(
    sources: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(Vec<SourceItem>, u64), ArchiveError> {
    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    for src in sources {
        if cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Canceled);
        }
        let root_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| ArchiveError::InvalidFormat("Invalid source file name".into()))?;
        walk_source_recursive(src, root_name, cancel, &mut items, &mut total_bytes)?;
    }
    Ok((items, total_bytes))
}

fn walk_source_recursive(
    path: &Path,
    rel_name: &str,
    cancel: &AtomicBool,
    out: &mut Vec<SourceItem>,
    total_bytes: &mut u64,
) -> Result<(), ArchiveError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ArchiveError::Canceled);
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    let (dos_time, dos_date) = dos_datetime_from_meta(&meta);
    let mode = meta.permissions().mode();
    if meta.is_dir() {
        let mut dir_name = rel_name.trim_end_matches('/').to_string();
        dir_name.push('/');
        out.push(SourceItem {
            fs_path: path.to_path_buf(),
            zip_name: dir_name,
            is_dir: true,
            size: 0,
            unix_mode: 0o040_000 | (mode & 0o777),
            dos_time,
            dos_date,
        });
        let mut children: Vec<_> = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            let child_name = entry.file_name().to_string_lossy().into_owned();
            let child_rel = format!("{rel_name}/{child_name}");
            walk_source_recursive(&entry.path(), &child_rel, cancel, out, total_bytes)?;
        }
    } else if meta.is_file() {
        let len = meta.len();
        if len > u64::from(u32::MAX) {
            return Err(ArchiveError::InvalidFormat(
                "Archives over 4 GiB require ZIP64".into(),
            ));
        }
        *total_bytes = total_bytes.saturating_add(len);
        out.push(SourceItem {
            fs_path: path.to_path_buf(),
            zip_name: rel_name.to_string(),
            is_dir: false,
            size: len,
            unix_mode: 0o100_000 | (mode & 0o777),
            dos_time,
            dos_date,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_local_header<W: Write>(
    w: &mut W,
    flags: u16,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    comp_size: u32,
    uncomp_size: u32,
    name: &[u8],
) -> Result<(), ArchiveError> {
    w.write_all(&LOCAL_HEADER_SIG.to_le_bytes())?;
    w.write_all(&VERSION_DEFLATE.to_le_bytes())?;
    w.write_all(&flags.to_le_bytes())?;
    w.write_all(&method.to_le_bytes())?;
    w.write_all(&dos_time.to_le_bytes())?;
    w.write_all(&dos_date.to_le_bytes())?;
    w.write_all(&crc32.to_le_bytes())?;
    w.write_all(&comp_size.to_le_bytes())?;
    w.write_all(&uncomp_size.to_le_bytes())?;
    w.write_all(&(name.len() as u16).to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    w.write_all(name)?;
    Ok(())
}

/// Compresses one or more files/folders into a collision-safe `.zip` inside `dest_dir`.
pub fn compress_to_zip<F>(
    sources: &[PathBuf],
    dest_dir: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, ArchiveError>
where
    F: FnMut(ArchiveProgress),
{
    if sources.is_empty() {
        return Err(ArchiveError::InvalidFormat("No items selected to compress".into()));
    }
    if !dest_dir.is_dir() {
        return Err(ArchiveError::InvalidFormat(format!(
            "Destination is not a directory: {}",
            dest_dir.display()
        )));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(ArchiveError::Canceled);
    }

    let base_zip_name = if sources.len() == 1 {
        let name = sources[0]
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Archive");
        format!("{name}.zip")
    } else {
        "Archive.zip".to_string()
    };

    let (items, total_bytes) = collect_zip_sources(sources, cancel)?;
    if items.len() > usize::from(u16::MAX) {
        return Err(ArchiveError::InvalidFormat(
            "Too many entries for standard ZIP archive".into(),
        ));
    }

    let temp_path = dest_dir.join(format!("{}.part", temp_tag("rage-zip")));
    let mut part_guard = TempGuard::file(temp_path.clone());
    let mut out = BufWriter::new(File::create(&temp_path)?);

    let mut central_records = Vec::with_capacity(items.len());
    let mut processed = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];

    on_progress(ArchiveProgress {
        processed_bytes: 0,
        total_bytes,
        current_entry: String::new(),
    });

    for item in items {
        if cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Canceled);
        }
        let name_bytes = item.zip_name.as_bytes();
        if name_bytes.len() > usize::from(u16::MAX) {
            return Err(ArchiveError::InvalidFormat("Entry name exceeds ZIP limit".into()));
        }
        let local_offset = out.stream_position()?;
        if local_offset > u64::from(u32::MAX) {
            return Err(ArchiveError::InvalidFormat(
                "Archives over 4 GiB require ZIP64".into(),
            ));
        }
        let local_offset_u32 = local_offset as u32;

        if item.is_dir || item.size == 0 {
            write_local_header(
                &mut out,
                UTF8_FLAG,
                METHOD_STORED,
                item.dos_time,
                item.dos_date,
                0,
                0,
                0,
                name_bytes,
            )?;
            central_records.push(CentralEntryRecord {
                name: item.zip_name,
                flags: UTF8_FLAG,
                method: METHOD_STORED,
                dos_time: item.dos_time,
                dos_date: item.dos_date,
                crc32: 0,
                comp_size: 0,
                uncomp_size: 0,
                external_attrs: (item.unix_mode << 16) | if item.is_dir { 0x10 } else { 0 },
                local_offset: local_offset_u32,
            });
            continue;
        }

        if item.size <= SMALL_COMPRESS_THRESHOLD {
            let raw = fs::read(&item.fs_path)?;
            let mut hasher = Crc32::new();
            hasher.update(&raw);
            let crc32 = hasher.finalize();

            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&raw)?;
            let deflated = encoder.finish()?;

            let (method, payload) = if deflated.len() < raw.len() {
                (METHOD_DEFLATE, deflated)
            } else {
                (METHOD_STORED, raw)
            };
            let comp_size = u32::try_from(payload.len())
                .map_err(|_| ArchiveError::InvalidFormat("Entry exceeds ZIP32 limit".into()))?;
            let uncomp_size = item.size as u32;

            write_local_header(
                &mut out,
                UTF8_FLAG,
                method,
                item.dos_time,
                item.dos_date,
                crc32,
                comp_size,
                uncomp_size,
                name_bytes,
            )?;
            out.write_all(&payload)?;
            processed = processed.saturating_add(item.size);
            on_progress(ArchiveProgress {
                processed_bytes: processed,
                total_bytes,
                current_entry: item.zip_name.clone(),
            });

            central_records.push(CentralEntryRecord {
                name: item.zip_name,
                flags: UTF8_FLAG,
                method,
                dos_time: item.dos_time,
                dos_date: item.dos_date,
                crc32,
                comp_size,
                uncomp_size,
                external_attrs: item.unix_mode << 16,
                local_offset: local_offset_u32,
            });
        } else {
            write_local_header(
                &mut out,
                UTF8_FLAG,
                METHOD_DEFLATE,
                item.dos_time,
                item.dos_date,
                0,
                0,
                item.size as u32,
                name_bytes,
            )?;
            let data_start = out.stream_position()?;
            out.flush()?;

            let file_inner = out.into_inner().map_err(|e| ArchiveError::Io(e.into_error()))?;
            let mut encoder = DeflateEncoder::new(file_inner, Compression::default());
            let mut src_file = File::open(&item.fs_path)?;
            let mut hasher = Crc32::new();
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ArchiveError::Canceled);
                }
                let n = src_file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                encoder.write_all(&buf[..n])?;
                processed = processed.saturating_add(n as u64);
                on_progress(ArchiveProgress {
                    processed_bytes: processed,
                    total_bytes,
                    current_entry: item.zip_name.clone(),
                });
            }
            let mut file_inner = encoder.finish()?;
            let data_end = file_inner.stream_position()?;
            let comp_len = data_end - data_start;
            let comp_size = u32::try_from(comp_len)
                .map_err(|_| ArchiveError::InvalidFormat("Archives over 4 GiB require ZIP64".into()))?;
            let crc32 = hasher.finalize();

            file_inner.seek(SeekFrom::Start(local_offset + 14))?;
            file_inner.write_all(&crc32.to_le_bytes())?;
            file_inner.write_all(&comp_size.to_le_bytes())?;
            file_inner.seek(SeekFrom::Start(data_end))?;
            out = BufWriter::new(file_inner);

            central_records.push(CentralEntryRecord {
                name: item.zip_name,
                flags: UTF8_FLAG,
                method: METHOD_DEFLATE,
                dos_time: item.dos_time,
                dos_date: item.dos_date,
                crc32,
                comp_size,
                uncomp_size: item.size as u32,
                external_attrs: item.unix_mode << 16,
                local_offset: local_offset_u32,
            });
        }
    }

    let cd_offset = out.stream_position()?;
    if cd_offset > u64::from(u32::MAX) {
        return Err(ArchiveError::InvalidFormat(
            "Archives over 4 GiB require ZIP64".into(),
        ));
    }
    for rec in &central_records {
        let name_bytes = rec.name.as_bytes();
        out.write_all(&CENTRAL_HEADER_SIG.to_le_bytes())?;
        out.write_all(&VERSION_MADE_BY_UNIX.to_le_bytes())?;
        out.write_all(&VERSION_DEFLATE.to_le_bytes())?;
        out.write_all(&rec.flags.to_le_bytes())?;
        out.write_all(&rec.method.to_le_bytes())?;
        out.write_all(&rec.dos_time.to_le_bytes())?;
        out.write_all(&rec.dos_date.to_le_bytes())?;
        out.write_all(&rec.crc32.to_le_bytes())?;
        out.write_all(&rec.comp_size.to_le_bytes())?;
        out.write_all(&rec.uncomp_size.to_le_bytes())?;
        out.write_all(&(name_bytes.len() as u16).to_le_bytes())?;
        out.write_all(&0u16.to_le_bytes())?;
        out.write_all(&0u16.to_le_bytes())?;
        out.write_all(&0u16.to_le_bytes())?;
        out.write_all(&0u16.to_le_bytes())?;
        out.write_all(&rec.external_attrs.to_le_bytes())?;
        out.write_all(&rec.local_offset.to_le_bytes())?;
        out.write_all(name_bytes)?;
    }

    let cd_end = out.stream_position()?;
    let cd_size = u32::try_from(cd_end - cd_offset)
        .map_err(|_| ArchiveError::InvalidFormat("Archives over 4 GiB require ZIP64".into()))?;
    let entry_count = central_records.len() as u16;
    out.write_all(&EOCD_SIG.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&entry_count.to_le_bytes())?;
    out.write_all(&entry_count.to_le_bytes())?;
    out.write_all(&cd_size.to_le_bytes())?;
    out.write_all(&(cd_offset as u32).to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.flush()?;
    drop(out);

    let dest_path = unique_non_colliding_path(dest_dir, &base_zip_name, false);
    fs::rename(&temp_path, &dest_path)?;
    part_guard.disarm();
    Ok(dest_path)
}

fn read_u16_le(slice: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([slice[off], slice[off + 1]])
}

fn read_u32_le(slice: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
}

#[derive(Debug)]
struct ZipReadEntry {
    name: String,
    flags: u16,
    method: u16,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    external_attrs: u32,
    local_offset: u64,
}

fn sanitize_relative_path(raw: &str) -> Result<(PathBuf, bool), ArchiveError> {
    if raw.contains('\0') {
        return Err(ArchiveError::PathTraversal(
            "Archive entry contains NUL byte".into(),
        ));
    }
    let is_dir = raw.ends_with('/') || raw.ends_with('\\');
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(ArchiveError::PathTraversal(format!(
            "Absolute archive entry rejected: {raw}"
        )));
    }
    if normalized.as_bytes().get(1) == Some(&b':')
        && normalized.as_bytes()[0].is_ascii_alphabetic()
    {
        return Err(ArchiveError::PathTraversal(format!(
            "Drive-prefixed archive entry rejected: {raw}"
        )));
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => rel.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::PathTraversal(format!(
                    "Unsafe path traversal entry rejected: {raw}"
                )));
            }
        }
    }
    if rel.as_os_str().is_empty() && !is_dir {
        return Err(ArchiveError::InvalidFormat("Empty entry path in archive".into()));
    }
    Ok((rel, is_dir))
}

fn ensure_no_symlink_ancestors(root: &Path, rel: &Path) -> Result<(), ArchiveError> {
    let mut cur = root.to_path_buf();
    for part in rel.components() {
        cur.push(part);
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(ArchiveError::PathTraversal(format!(
                    "Refusing to traverse symlink inside destination: {}",
                    cur.display()
                )));
            }
        }
    }
    Ok(())
}

fn parse_zip_directory(file: &mut File) -> Result<Vec<ZipReadEntry>, ArchiveError> {
    let file_len = file.seek(SeekFrom::End(0))?;
    if file_len < 22 {
        return Err(ArchiveError::InvalidFormat("File is too short to be a ZIP archive".into()));
    }
    let tail_len = file_len.min(65_557) as usize;
    file.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    let eocd_pos = (0..=tail_len - 22)
        .rev()
        .find(|&pos| {
            read_u32_le(&tail, pos) == EOCD_SIG
                && pos + 22 + usize::from(read_u16_le(&tail, pos + 20)) == tail_len
        })
        .ok_or_else(|| ArchiveError::InvalidFormat("ZIP End of Central Directory not found".into()))?;

    let entry_count = read_u16_le(&tail, eocd_pos + 10);
    let cd_size = read_u32_le(&tail, eocd_pos + 12);
    let cd_offset = read_u32_le(&tail, eocd_pos + 16);
    if entry_count == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err(ArchiveError::InvalidFormat(
            "ZIP64 archives are not supported yet".into(),
        ));
    }

    let mut cd_buf = vec![0u8; cd_size as usize];
    file.seek(SeekFrom::Start(u64::from(cd_offset)))?;
    file.read_exact(&mut cd_buf)?;

    let mut entries = Vec::with_capacity(usize::from(entry_count));
    let mut pos = 0usize;
    for _ in 0..entry_count {
        if pos + 46 > cd_buf.len() || read_u32_le(&cd_buf, pos) != CENTRAL_HEADER_SIG {
            return Err(ArchiveError::InvalidFormat("Corrupt ZIP Central Directory header".into()));
        }
        let flags = read_u16_le(&cd_buf, pos + 8);
        let method = read_u16_le(&cd_buf, pos + 10);
        let crc32 = read_u32_le(&cd_buf, pos + 16);
        let comp_size = u64::from(read_u32_le(&cd_buf, pos + 20));
        let uncomp_size = u64::from(read_u32_le(&cd_buf, pos + 24));
        let name_len = usize::from(read_u16_le(&cd_buf, pos + 28));
        let extra_len = usize::from(read_u16_le(&cd_buf, pos + 30));
        let comment_len = usize::from(read_u16_le(&cd_buf, pos + 32));
        let external_attrs = read_u32_le(&cd_buf, pos + 38);
        let local_offset = u64::from(read_u32_le(&cd_buf, pos + 42));
        let end = pos + 46 + name_len + extra_len + comment_len;
        if end > cd_buf.len() {
            return Err(ArchiveError::InvalidFormat("Truncated ZIP Central Directory entry".into()));
        }
        let name = String::from_utf8_lossy(&cd_buf[pos + 46..pos + 46 + name_len]).into_owned();
        entries.push(ZipReadEntry {
            name,
            flags,
            method,
            crc32,
            comp_size,
            uncomp_size,
            external_attrs,
            local_offset,
        });
        pos = end;
    }
    Ok(entries)
}

fn extract_zip_into<F>(
    archive_path: &Path,
    staging_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), ArchiveError>
where
    F: FnMut(ArchiveProgress),
{
    let mut file = File::open(archive_path)?;
    let entries = parse_zip_directory(&mut file)?;
    if let Some(enc) = entries.iter().find(|e| (e.flags & 0x0001) != 0) {
        return Err(ArchiveError::UnsupportedEncryption(format!(
            "Password-protected ZIP entry \"{}\" is not supported",
            enc.name
        )));
    }

    let total_bytes: u64 = entries.iter().map(|e| e.uncomp_size).sum();
    let mut processed = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    on_progress(ArchiveProgress {
        processed_bytes: 0,
        total_bytes,
        current_entry: String::new(),
    });

    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Canceled);
        }
        let (rel, ends_slash) = sanitize_relative_path(&entry.name)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        ensure_no_symlink_ancestors(staging_dir, &rel)?;

        let unix_type = (entry.external_attrs >> 16) & 0o170_000;
        let is_symlink = unix_type == 0o120_000;
        if is_symlink {
            continue;
        }
        let is_dir = ends_slash || unix_type == 0o040_000;
        let dest = staging_dir.join(&rel);
        if is_dir {
            fs::create_dir_all(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut local_hdr = [0u8; 30];
        file.seek(SeekFrom::Start(entry.local_offset))?;
        file.read_exact(&mut local_hdr)?;
        if read_u32_le(&local_hdr, 0) != LOCAL_HEADER_SIG {
            return Err(ArchiveError::InvalidFormat(format!(
                "Corrupt local header for {}",
                entry.name
            )));
        }
        let local_name_len = u64::from(read_u16_le(&local_hdr, 26));
        let local_extra_len = u64::from(read_u16_le(&local_hdr, 28));
        file.seek(SeekFrom::Start(
            entry.local_offset + 30 + local_name_len + local_extra_len,
        ))?;

        let out_file = File::create(&dest)?;
        let mut writer = BufWriter::new(out_file);
        let mut hasher = Crc32::new();

        {
            let limited = (&mut file).take(entry.comp_size);
            let mut reader: Box<dyn Read> = match entry.method {
                METHOD_STORED => Box::new(BufReader::new(limited)),
                METHOD_DEFLATE => Box::new(DeflateDecoder::new(BufReader::new(limited))),
                other => {
                    return Err(ArchiveError::InvalidFormat(format!(
                        "Unsupported ZIP compression method {other} for {}",
                        entry.name
                    )));
                }
            };
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ArchiveError::Canceled);
                }
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                writer.write_all(&buf[..n])?;
                processed = processed.saturating_add(n as u64);
                on_progress(ArchiveProgress {
                    processed_bytes: processed,
                    total_bytes,
                    current_entry: entry.name.clone(),
                });
            }
        }
        writer.flush()?;
        drop(writer);

        if hasher.finalize() != entry.crc32 {
            return Err(ArchiveError::InvalidFormat(format!(
                "CRC-32 mismatch while extracting {}",
                entry.name
            )));
        }
        let unix_perm = (entry.external_attrs >> 16) & 0o777;
        if unix_perm != 0 {
            let safe_mode = (unix_perm & 0o755) | 0o600;
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(safe_mode));
        }
    }
    Ok(())
}

fn is_zip_file(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return true;
    }
    if let Ok(mut f) = File::open(path) {
        let mut magic = [0u8; 4];
        if f.read_exact(&mut magic).is_ok() {
            return magic == *b"PK\x03\x04" || magic == *b"PK\x05\x06";
        }
    }
    false
}

fn extract_with_bsdtar<F>(
    archive_path: &Path,
    staging_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), ArchiveError>
where
    F: FnMut(ArchiveProgress),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(ArchiveError::Canceled);
    }
    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    on_progress(ArchiveProgress {
        processed_bytes: 0,
        total_bytes: 100,
        current_entry: name.clone(),
    });
    let output = Command::new("/usr/bin/bsdtar")
        .arg("-xf")
        .arg(archive_path)
        .arg("-C")
        .arg(staging_dir)
        .arg("--no-same-owner")
        .arg("--no-same-permissions")
        .output();
    match output {
        Ok(res) if res.status.success() => {
            if cancel.load(Ordering::Relaxed) {
                return Err(ArchiveError::Canceled);
            }
            on_progress(ArchiveProgress {
                processed_bytes: 100,
                total_bytes: 100,
                current_entry: name,
            });
            Ok(())
        }
        Ok(res) => {
            let err = String::from_utf8_lossy(&res.stderr).trim().to_string();
            Err(ArchiveError::ToolFailed(if err.is_empty() {
                format!("Extraction failed (status {:?})", res.status.code())
            } else {
                err
            }))
        }
        Err(e) => Err(ArchiveError::Io(e)),
    }
}

fn finalize_extracted_staging(
    staging_dir: &Path,
    parent_dir: &Path,
    archive_file_name: &str,
    guard: &mut TempGuard,
) -> Result<PathBuf, ArchiveError> {
    let top_entries: Vec<_> = fs::read_dir(staging_dir)?.collect::<Result<Vec<_>, _>>()?;
    if top_entries.len() == 1 {
        let single = &top_entries[0];
        let name = single.file_name().to_string_lossy().into_owned();
        let is_dir = fs::symlink_metadata(single.path())
            .map(|m| m.is_dir())
            .unwrap_or(false);
        let dest = unique_non_colliding_path(parent_dir, &name, is_dir);
        fs::rename(single.path(), &dest)?;
        let _ = fs::remove_dir(staging_dir);
        guard.disarm();
        return Ok(dest);
    }

    let base = archive_base_name(archive_file_name);
    let dest_dir = unique_non_colliding_path(parent_dir, &base, true);
    fs::rename(staging_dir, &dest_dir)?;
    guard.disarm();
    Ok(dest_dir)
}

/// Extracts `archive_path` beside itself (smart-unwrapping a single top-level item) and returns the output path.
pub fn extract_archive<F>(
    archive_path: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, ArchiveError>
where
    F: FnMut(ArchiveProgress),
{
    if !archive_path.is_file() {
        return Err(ArchiveError::InvalidFormat(format!(
            "Archive file not found: {}",
            archive_path.display()
        )));
    }
    let parent_dir = archive_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let archive_name = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Archive");

    let staging_dir = parent_dir.join(temp_tag("rage-extract"));
    fs::create_dir_all(&staging_dir)?;
    let mut stage_guard = TempGuard::dir(staging_dir.clone());

    if is_zip_file(archive_path) {
        extract_zip_into(archive_path, &staging_dir, cancel, &mut on_progress)?;
    } else {
        extract_with_bsdtar(archive_path, &staging_dir, cancel, &mut on_progress)?;
    }

    finalize_extracted_staging(&staging_dir, parent_dir, archive_name, &mut stage_guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rage_archive_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn zip_roundtrip_single_directory_unwraps_and_handles_collisions() {
        let root = test_temp_dir("roundtrip");
        let proj = root.join("project");
        fs::create_dir_all(proj.join("nested/empty_dir")).unwrap();
        fs::write(proj.join("hello.txt"), b"Hello RageOS ZIP!").unwrap();
        let bin_path = proj.join("nested/run.sh");
        fs::write(&bin_path, b"#!/bin/sh\necho ok\n").unwrap();
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();

        let cancel = AtomicBool::new(false);
        let mut updates = 0usize;
        let zip_path = compress_to_zip(std::slice::from_ref(&proj), &root, &cancel, |_| {
            updates += 1;
        })
        .unwrap();
        assert_eq!(zip_path, root.join("project.zip"));
        assert!(updates >= 1);

        // Extract beside existing `project` folder -> unwraps single top-level dir as `project (1)`
        let ext1 = extract_archive(&zip_path, &cancel, |_| {}).unwrap();
        assert_eq!(ext1, root.join("project (1)"));
        assert!(ext1.join("nested/empty_dir").is_dir());
        assert_eq!(fs::read(ext1.join("hello.txt")).unwrap(), b"Hello RageOS ZIP!");
        let mode = fs::metadata(ext1.join("nested/run.sh")).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "executable bit should be preserved");

        // Remove original `project`, extract again -> restores exact `project` without double nesting
        fs::remove_dir_all(&proj).unwrap();
        let ext2 = extract_archive(&zip_path, &cancel, |_| {}).unwrap();
        assert_eq!(ext2, root.join("project"));
        assert!(ext2.join("hello.txt").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_multi_file_extracts_into_archive_named_folder() {
        let root = test_temp_dir("multi");
        let a = root.join("alpha.txt");
        let b = root.join("beta.bin");
        fs::write(&a, vec![42u8; 4096]).unwrap();
        fs::write(&b, (0u8..=255).cycle().take(350_000).collect::<Vec<_>>()).unwrap();

        let cancel = AtomicBool::new(false);
        let zip_path = compress_to_zip(&[a.clone(), b.clone()], &root, &cancel, |_| {}).unwrap();
        assert_eq!(zip_path, root.join("Archive.zip"));

        let extracted_dir = extract_archive(&zip_path, &cancel, |_| {}).unwrap();
        assert_eq!(extracted_dir, root.join("Archive"));
        assert_eq!(fs::read(extracted_dir.join("alpha.txt")).unwrap().len(), 4096);
        assert_eq!(fs::read(extracted_dir.join("beta.bin")).unwrap().len(), 350_000);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_rejects_path_traversal_entries() {
        let root = test_temp_dir("zip_slip");
        let evil_zip = root.join("evil.zip");
        let mut f = File::create(&evil_zip).unwrap();

        let name = b"../escape.txt";
        let payload = b"bad";
        let mut h = Crc32::new();
        h.update(payload);
        let crc = h.finalize();

        write_local_header(&mut f, UTF8_FLAG, METHOD_STORED, 0, 0x5421, crc, 3, 3, name).unwrap();
        f.write_all(payload).unwrap();
        let cd_offset = f.stream_position().unwrap() as u32;
        f.write_all(&CENTRAL_HEADER_SIG.to_le_bytes()).unwrap();
        f.write_all(&VERSION_MADE_BY_UNIX.to_le_bytes()).unwrap();
        f.write_all(&VERSION_DEFLATE.to_le_bytes()).unwrap();
        f.write_all(&UTF8_FLAG.to_le_bytes()).unwrap();
        f.write_all(&METHOD_STORED.to_le_bytes()).unwrap();
        f.write_all(&0u16.to_le_bytes()).unwrap();
        f.write_all(&0x5421u16.to_le_bytes()).unwrap();
        f.write_all(&crc.to_le_bytes()).unwrap();
        f.write_all(&3u32.to_le_bytes()).unwrap();
        f.write_all(&3u32.to_le_bytes()).unwrap();
        f.write_all(&(name.len() as u16).to_le_bytes()).unwrap();
        f.write_all(&[0u8; 10]).unwrap();
        f.write_all(&0u32.to_le_bytes()).unwrap();
        f.write_all(&0u32.to_le_bytes()).unwrap();
        f.write_all(name).unwrap();
        let cd_size = (f.stream_position().unwrap() as u32) - cd_offset;
        f.write_all(&EOCD_SIG.to_le_bytes()).unwrap();
        f.write_all(&0u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&cd_size.to_le_bytes()).unwrap();
        f.write_all(&cd_offset.to_le_bytes()).unwrap();
        f.write_all(&0u16.to_le_bytes()).unwrap();
        f.flush().unwrap();

        let cancel = AtomicBool::new(false);
        let err = extract_archive(&evil_zip, &cancel, |_| {}).unwrap_err();
        assert!(matches!(err, ArchiveError::PathTraversal(_)), "got {err:?}");
        assert!(!root.join("escape.txt").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_detection_and_base_name_strip_compound_suffixes() {
        assert!(is_archive_path(Path::new("/tmp/foo.zip")));
        assert!(is_archive_path(Path::new("/tmp/pkg.TAR.ZST")));
        assert!(!is_archive_path(Path::new("/tmp/notes.txt")));

        assert_eq!(archive_base_name("backup.tar.gz"), "backup");
        assert_eq!(archive_base_name("bundle.tar.zst"), "bundle");
        assert_eq!(archive_base_name("photos.zip"), "photos");
        assert_eq!(archive_base_name(".zip"), "Extracted");
    }

    #[test]
    fn zip_cancellation_cleans_up_temp_files() {
        let root = test_temp_dir("cancel");
        let file = root.join("data.txt");
        fs::write(&file, b"content").unwrap();

        let cancel = AtomicBool::new(true);
        let err = compress_to_zip(&[file], &root, &cancel, |_| {}).unwrap_err();
        assert!(matches!(err, ArchiveError::Canceled));
        assert!(!root.join("data.txt.zip").exists());
        assert!(fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".part")));

        let _ = fs::remove_dir_all(&root);
    }
}
