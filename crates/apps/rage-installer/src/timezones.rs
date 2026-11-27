//! System timezone database loader (`iso3166.tab` + `zone.tab` + TZif UTC offset) & search.

use std::{
    collections::HashMap,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeZone {
    pub id: String,
    pub city: String,
    pub country: String,
    pub offset: String,
}

impl TimeZone {
    pub fn detail(&self) -> String {
        if self.country.is_empty() || self.country == self.city {
            self.offset.clone()
        } else if self.offset.is_empty() {
            self.country.clone()
        } else {
            format!("{} · {}", self.country, self.offset)
        }
    }

    pub fn summary_title(&self) -> String {
        if self.country.is_empty() || self.country == self.city {
            self.city.clone()
        } else {
            format!("{}, {}", self.city, self.country)
        }
    }
}

fn city_of(id: &str) -> String {
    let tail = id.rsplit('/').next().unwrap_or(id);
    tail.replace('_', " ")
}

/// Parses a binary TZif file (v1/v2/v3) to determine the UTC offset in seconds at `now_secs`.
fn parse_tzif_offset(bytes: &[u8], now_secs: i64) -> Option<i32> {
    if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
        return None;
    }
    let version = bytes[4];
    let read_u32 = |off: usize| -> Option<usize> {
        let slice = bytes.get(off..off + 4)?;
        Some(u32::from_be_bytes(slice.try_into().ok()?) as usize)
    };
    let read_i32 = |off: usize| -> Option<i32> {
        let slice = bytes.get(off..off + 4)?;
        Some(i32::from_be_bytes(slice.try_into().ok()?))
    };
    let read_i64 = |off: usize| -> Option<i64> {
        let slice = bytes.get(off..off + 8)?;
        Some(i64::from_be_bytes(slice.try_into().ok()?))
    };

    let tzh_ttisutcnt = read_u32(20)?;
    let tzh_ttisstdcnt = read_u32(24)?;
    let tzh_leapcnt = read_u32(28)?;
    let tzh_timecnt = read_u32(32)?;
    let tzh_typecnt = read_u32(36)?;
    let tzh_charcnt = read_u32(40)?;

    let v1_data_len = tzh_timecnt * 4
        + tzh_timecnt
        + tzh_typecnt * 6
        + tzh_charcnt
        + tzh_leapcnt * 8
        + tzh_ttisstdcnt
        + tzh_ttisutcnt;

    let (hdr_off, is_64) = if version == b'2' || version == b'3' {
        let v2_off = 44 + v1_data_len;
        if bytes.get(v2_off..v2_off + 4) == Some(b"TZif") {
            (v2_off, true)
        } else {
            (0, false)
        }
    } else {
        (0, false)
    };

    let timecnt = read_u32(hdr_off + 32)?;
    let typecnt = read_u32(hdr_off + 36)?;
    if typecnt == 0 {
        return None;
    }
    let times_off = hdr_off + 44;
    let time_size = if is_64 { 8 } else { 4 };
    let indices_off = times_off + timecnt * time_size;
    let types_off = indices_off + timecnt;

    let mut chosen_type = 0usize;
    if timecnt > 0 {
        let mut last_idx = None;
        for i in 0..timecnt {
            let t = if is_64 {
                read_i64(times_off + i * 8)?
            } else {
                read_i32(times_off + i * 4)? as i64
            };
            if t <= now_secs {
                last_idx = Some(i);
            } else {
                break;
            }
        }
        if let Some(i) = last_idx {
            chosen_type = *bytes.get(indices_off + i)? as usize;
        }
    }
    if chosen_type >= typecnt {
        chosen_type = 0;
    }
    read_i32(types_off + chosen_type * 6)
}

fn format_utc_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let mins = seconds.unsigned_abs() / 60;
    format!("UTC{}{:02}:{:02}", sign, mins / 60, mins % 60)
}

fn offset_text(zoneinfo: &str, id: &str, now_secs: i64) -> String {
    let path = Path::new(zoneinfo).join(id);
    if let Ok(bytes) = fs::read(path) {
        if let Some(secs) = parse_tzif_offset(&bytes, now_secs) {
            return format_utc_offset(secs);
        }
    }
    String::new()
}

/// Loads all system time zones from `zoneinfo` (default `/usr/share/zoneinfo`),
/// sorted by city name with `Etc/UTC` first.
pub fn load_time_zones(zoneinfo: &str) -> Vec<TimeZone> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut countries: HashMap<String, String> = HashMap::new();
    if let Ok(raw) = fs::read_to_string(Path::new(zoneinfo).join("iso3166.tab")) {
        for line in raw.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split('\t');
            if let (Some(code), Some(name)) = (parts.next(), parts.next()) {
                countries.insert(code.to_string(), name.to_string());
            }
        }
    }

    let mut zones = Vec::new();
    if let Ok(raw) = fs::read_to_string(Path::new(zoneinfo).join("zone.tab")) {
        for line in raw.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 {
                continue;
            }
            let country = countries.get(parts[0]).cloned().unwrap_or_default();
            let id = parts[2].to_string();
            let city = city_of(&id);
            let offset = offset_text(zoneinfo, &id, now_secs);
            zones.push(TimeZone {
                id,
                city,
                country,
                offset,
            });
        }
    }

    zones.sort_by(|a, b| a.city.cmp(&b.city).then_with(|| a.id.cmp(&b.id)));
    zones.insert(
        0,
        TimeZone {
            id: "Etc/UTC".into(),
            city: "UTC".into(),
            country: String::new(),
            offset: "UTC+00:00".into(),
        },
    );
    zones
}

/// Reads the current system timezone ID from `/etc/localtime` symlink target.
pub fn current_time_zone(localtime: &str) -> String {
    let Ok(target) = fs::read_link(localtime) else {
        return String::new();
    };
    let s = target.to_string_lossy();
    let Some(idx) = s.find("zoneinfo/") else {
        return String::new();
    };
    let id = &s[idx + 9..];
    if id == "UTC" {
        "Etc/UTC".to_string()
    } else {
        id.to_string()
    }
}

/// Multi-word case-insensitive search against city, country, and zone ID.
pub fn matches_time_zone(zone: &TimeZone, query: &str) -> bool {
    let hay = format!("{} {} {}", zone.city, zone.country, zone.id).to_ascii_lowercase();
    let hay_spaces = hay.replace('_', " ");
    for word in query.split_whitespace() {
        let w = word.to_ascii_lowercase();
        if !hay.contains(&w) && !hay_spaces.contains(&w) {
            return false;
        }
    }
    true
}

/// Prefix match helper used to float direct city matches to the top of search results.
pub fn city_begins_with(zone: &TimeZone, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return false;
    }
    zone.city.to_ascii_lowercase().starts_with(&q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_system_timezones_and_filters() {
        let zones = load_time_zones("/usr/share/zoneinfo");
        assert!(!zones.is_empty());
        assert_eq!(zones[0].id, "Etc/UTC");
        assert_eq!(zones[0].offset, "UTC+00:00");
        if zones.len() > 1 {
            let kyiv = zones.iter().find(|z| z.id == "Europe/Kyiv");
            if let Some(z) = kyiv {
                assert!(z.offset.starts_with("UTC+0"));
                assert!(matches_time_zone(z, "kyiv ukr"));
                assert!(city_begins_with(z, "ky"));
            }
        }
    }
}
