//! XDG `recently-used.xbel` reader and recorder.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentItem {
    pub path: PathBuf,
    pub modified_secs: i64,
}

/// Returns `$XDG_DATA_HOME/recently-used.xbel` or `~/.local/share/recently-used.xbel`.
pub fn recently_used_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("recently-used.xbel");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join(".local/share/recently-used.xbel")
}

fn unescape_xml(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = bytes[i + 1];
            let h2 = bytes[i + 2];
            if let (Some(a), Some(b)) = (hex_val(h1), hex_val(h2)) {
                out.push((a << 4) | b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 8);
    for b in raw.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'_'
            | b'.'
            | b'~' => out.push(*b as char),
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_iso8601_secs(raw: &str) -> i64 {
    // Expected prefix: YYYY-MM-DDTHH:MM:SS
    let bytes = raw.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return 0;
    }
    let Ok(year) = raw[0..4].parse::<i64>() else {
        return 0;
    };
    let Ok(month) = raw[5..7].parse::<i64>() else {
        return 0;
    };
    let Ok(day) = raw[8..10].parse::<i64>() else {
        return 0;
    };
    let Ok(hour) = raw[11..13].parse::<i64>() else {
        return 0;
    };
    let Ok(min) = raw[14..16].parse::<i64>() else {
        return 0;
    };
    let Ok(sec) = raw[17..19].parse::<i64>() else {
        return 0;
    };
    let days = days_from_civil(year, month, day);
    days * 86_400 + hour * 3_600 + min * 60 + sec
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn format_iso8601_utc(secs: u64) -> String {
    let days = (secs as i64).div_euclid(86_400);
    let rem = (secs as i64).rem_euclid(86_400);
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{attr}={quote}");
        if let Some(pos) = tag.find(&needle) {
            let start = pos + needle.len();
            if let Some(end) = tag[start..].find(quote) {
                return Some(unescape_xml(&tag[start..start + end]));
            }
        }
    }
    None
}

/// Parses an XDG `recently-used.xbel` document into deduplicated local items sorted newest first.
pub fn parse_recently_used_xbel(content: &str) -> Vec<RecentItem> {
    let mut by_path: HashMap<PathBuf, i64> = HashMap::new();
    let mut rest = content;
    while let Some(start) = rest.find("<bookmark ") {
        let after = &rest[start..];
        let Some(end) = after.find('>') else {
            break;
        };
        let tag = &after[..=end];
        if let Some(href) = extract_attr(tag, "href") {
            let raw_path = href
                .strip_prefix("file://localhost")
                .or_else(|| href.strip_prefix("file://"));
            if let Some(encoded_path) = raw_path {
                let decoded = percent_decode(encoded_path);
                let path = PathBuf::from(decoded);
                let modified = extract_attr(tag, "modified")
                    .or_else(|| extract_attr(tag, "visited"))
                    .or_else(|| extract_attr(tag, "added"))
                    .map(|s| parse_iso8601_secs(&s))
                    .unwrap_or(0);
                by_path
                    .entry(path)
                    .and_modify(|ts| *ts = (*ts).max(modified))
                    .or_insert(modified);
            }
        }
        rest = &after[end + 1..];
    }
    let mut items: Vec<RecentItem> = by_path
        .into_iter()
        .map(|(path, modified_secs)| RecentItem { path, modified_secs })
        .collect();
    items.sort_by(|a, b| {
        b.modified_secs
            .cmp(&a.modified_secs)
            .then_with(|| a.path.cmp(&b.path))
    });
    items
}

/// Reads up to `limit` existing local files/directories from `$XDG_DATA_HOME/recently-used.xbel`.
pub fn read_recent_files(limit: usize) -> Vec<RecentItem> {
    let path = recently_used_path();
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut items: Vec<RecentItem> = parse_recently_used_xbel(&content)
        .into_iter()
        .filter(|item| item.path.exists())
        .collect();
    items.truncate(limit);
    items
}

/// Best-effort records or refreshes `path` inside `$XDG_DATA_HOME/recently-used.xbel`.
pub fn record_recent_file(path: &Path) {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !abs.is_absolute() {
        return;
    }
    let xbel_path = recently_used_path();
    if let Some(parent) = xbel_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ts = format_iso8601_utc(now_secs);
    let href = escape_xml(&format!("file://{}", percent_encode_path(&abs)));
    let bookmark_block = format!(
        "  <bookmark href=\"{href}\" added=\"{ts}\" modified=\"{ts}\" visited=\"{ts}\"/>\n"
    );

    let existing = fs::read_to_string(&xbel_path).unwrap_or_default();
    let mut next = if existing.contains("</xbel>") {
        // Strip previous matching bookmark tag if present (simple single-line/open-close cleanup)
        let mut filtered = String::with_capacity(existing.len() + bookmark_block.len());
        let href_needle = format!("href=\"{href}\"");
        let mut skip_until_close = false;
        for line in existing.lines() {
            if skip_until_close {
                if line.contains("</bookmark>") {
                    skip_until_close = false;
                }
                continue;
            }
            if line.contains("<bookmark ") && line.contains(&href_needle) {
                if !line.trim_end().ends_with("/>") && !line.contains("</bookmark>") {
                    skip_until_close = true;
                }
                continue;
            }
            filtered.push_str(line);
            filtered.push('\n');
        }
        filtered.replacen("</xbel>", &format!("{bookmark_block}</xbel>"), 1)
    } else {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <xbel version=\"1.0\"\n\
                   xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\">\n\
             {bookmark_block}</xbel>\n"
        )
    };
    if next.is_empty() {
        return;
    }
    let tmp = xbel_path.with_extension(format!("xbel.tmp.{}", std::process::id()));
    if fs::write(&tmp, next.as_bytes()).is_ok() {
        let _ = fs::rename(&tmp, &xbel_path);
    }
    next.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xbel_bookmarks_decodes_uris_and_sorts_newest_first() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file:///home/user/My%20Docs/a%26b.txt" added="2026-01-01T10:00:00Z" modified="2026-01-02T12:00:00Z" visited="2026-01-02T12:00:00Z"/>
  <bookmark href="file:///home/user/newer.rs" added="2026-02-01T08:00:00Z" modified="2026-02-05T09:30:00Z" visited="2026-02-05T09:30:00Z"/>
  <bookmark href="file:///home/user/newer.rs" added="2026-01-01T00:00:00Z" modified="2026-01-01T00:00:00Z"/>
  <bookmark href="https://example.com/ignored" modified="2026-03-01T00:00:00Z"/>
</xbel>"#;
        let items = parse_recently_used_xbel(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, PathBuf::from("/home/user/newer.rs"));
        assert_eq!(items[1].path, PathBuf::from("/home/user/My Docs/a&b.txt"));
        assert!(items[0].modified_secs > items[1].modified_secs);
    }
}
