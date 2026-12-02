//! FreeDesktop desktop notification daemon (`org.freedesktop.Notifications`).

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        Mutex,
    },
};

use flate2::{write::ZlibEncoder, Compression};
use rage_proto::NotificationRecord;
use tracing::info;
use zbus::{
    interface,
    object_server::SignalEmitter,
    zvariant::{Array, OwnedValue, Structure, Value},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationItem {
    pub record: NotificationRecord,
    pub generated_image: Option<PathBuf>,
}

/// Sanitizes FreeDesktop notification body markup (`<b>`, `<i>`, `<br/>`, XML entities) to plain text.
pub fn sanitize_notification_markup(input: &str) -> String {
    let norm = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut stripped = String::with_capacity(norm.len());
    let chars: Vec<char> = norm.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<' {
            let next = chars.get(i + 1).copied();
            if next.is_some_and(|c| c == '/' || c.is_ascii_alphabetic()) {
                if let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '>') {
                    let tag: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                    let t_name = tag
                        .trim()
                        .trim_start_matches('/')
                        .trim_end_matches('/')
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    if t_name.eq_ignore_ascii_case("br") {
                        stripped.push('\n');
                    }
                    i += end_rel + 2;
                    continue;
                }
            }
        }
        stripped.push(chars[i]);
        i += 1;
    }

    let decoded = decode_xml_entities(&stripped);
    let mut cleaned = Vec::new();
    let mut empty_run = 0u8;
    for line in decoded.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            empty_run = empty_run.saturating_add(1);
            if empty_run <= 1 && !cleaned.is_empty() {
                cleaned.push(String::new());
            }
        } else {
            empty_run = 0;
            cleaned.push(trimmed.to_string());
        }
    }
    while cleaned.last().is_some_and(|l| l.is_empty()) {
        cleaned.pop();
    }
    cleaned.join("\n")
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';') {
            if semi <= 10 {
                let ent = &after[1..semi];
                let ch = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                    _ => None,
                };
                if let Some(c) = ch {
                    out.push(c);
                    rest = &after[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn decode_file_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(path_part) = trimmed.strip_prefix("file://") else {
        return trimmed.to_string();
    };
    let clean = path_part.strip_prefix("localhost").unwrap_or(path_part);
    let mut bytes = Vec::with_capacity(clean.len());
    let raw_bytes = clean.as_bytes();
    let mut i = 0;
    while i < raw_bytes.len() {
        if raw_bytes[i] == b'%' && i + 2 < raw_bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&raw_bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(raw_bytes[i]);
        i += 1;
    }
    String::from_utf8(bytes).unwrap_or_else(|_| clean.to_string())
}

fn value_as_i32(v: &Value<'_>) -> Option<i32> {
    match v {
        Value::U8(x) => Some(i32::from(*x)),
        Value::I16(x) => Some(i32::from(*x)),
        Value::U16(x) => Some(i32::from(*x)),
        Value::I32(x) => Some(*x),
        Value::U32(x) => i32::try_from(*x).ok(),
        Value::I64(x) => i32::try_from(*x).ok(),
        Value::U64(x) => i32::try_from(*x).ok(),
        Value::Value(inner) => value_as_i32(inner),
        _ => None,
    }
}

fn value_as_bool(v: &Value<'_>) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::U8(x) => Some(*x != 0),
        Value::I32(x) => Some(*x != 0),
        Value::U32(x) => Some(*x != 0),
        Value::Value(inner) => value_as_bool(inner),
        _ => None,
    }
}

fn value_as_string(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::Value(inner) => value_as_string(inner),
        _ => None,
    }
}

fn value_as_byte_array(v: &Value<'_>) -> Option<Vec<u8>> {
    match v {
        Value::Array(arr) => extract_byte_array(arr),
        Value::Value(inner) => value_as_byte_array(inner),
        _ => None,
    }
}

fn extract_byte_array(arr: &Array<'_>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        match elem {
            Value::U8(b) => out.push(*b),
            _ => return None,
        }
    }
    Some(out)
}

fn extract_structure<'a>(v: &'a Value<'a>) -> Option<&'a Structure<'a>> {
    match v {
        Value::Structure(s) => Some(s),
        Value::Value(inner) => extract_structure(inner),
        _ => None,
    }
}

/// Decodes FreeDesktop `(iiibiiay)` `image-data` hint and scales it into `<= 96x96` RGBA8888 pixels.
pub fn decode_hint_image_rgba(v: &Value<'_>) -> Option<(u32, u32, Vec<u8>)> {
    let s = extract_structure(v)?;
    let fields = s.fields();
    if fields.len() < 7 {
        return None;
    }
    let width = value_as_i32(&fields[0])?;
    let height = value_as_i32(&fields[1])?;
    let rowstride = value_as_i32(&fields[2])?;
    let has_alpha = value_as_bool(&fields[3])?;
    let bits_per_sample = value_as_i32(&fields[4])?;
    let channels = value_as_i32(&fields[5])?;
    let data = value_as_byte_array(&fields[6])?;

    if !(1..=2048).contains(&width)
        || !(1..=2048).contains(&height)
        || bits_per_sample != 8
        || !(channels == 3 || channels == 4)
        || rowstride < width * channels
    {
        return None;
    }
    let sw = width as usize;
    let sh = height as usize;
    let stride = rowstride as usize;
    let ch = channels as usize;
    let needed = stride.checked_mul(sh - 1)?.checked_add(sw * ch)?;
    if data.len() < needed {
        return None;
    }

    let max_dim = 96usize;
    let (tw, th) = if sw <= max_dim && sh <= max_dim {
        (sw, sh)
    } else if sw >= sh {
        let h = ((sh * max_dim) / sw).max(1);
        (max_dim, h)
    } else {
        let w = ((sw * max_dim) / sh).max(1);
        (w, max_dim)
    };

    let mut rgba = vec![0u8; tw * th * 4];
    for dy in 0..th {
        let y0 = (dy * sh) / th;
        let y1 = (((dy + 1) * sh) / th).max(y0 + 1).min(sh);
        for dx in 0..tw {
            let x0 = (dx * sw) / tw;
            let x1 = (((dx + 1) * sw) / tw).max(x0 + 1).min(sw);
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut sa = 0u32;
            let mut cnt = 0u32;
            for sy in y0..y1 {
                let row = &data[sy * stride..];
                for sx in x0..x1 {
                    let off = sx * ch;
                    sr += u32::from(row[off]);
                    sg += u32::from(row[off + 1]);
                    sb += u32::from(row[off + 2]);
                    sa += if has_alpha && ch == 4 {
                        u32::from(row[off + 3])
                    } else {
                        255
                    };
                    cnt += 1;
                }
            }
            let c = cnt.max(1);
            let out_off = (dy * tw + dx) * 4;
            rgba[out_off] = (sr / c) as u8;
            rgba[out_off + 1] = (sg / c) as u8;
            rgba[out_off + 2] = (sb / c) as u8;
            rgba[out_off + 3] = (sa / c) as u8;
        }
    }
    Some((tw as u32, th as u32, rgba))
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(payload);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

fn write_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    if rgba.len() != (width as usize) * (height as usize) * 4 {
        return Err("invalid RGBA buffer length".into());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
    }
    let mut raw_scanlines = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
    let stride = width as usize * 4;
    for y in 0..height as usize {
        raw_scanlines.push(0); // filter byte 0
        raw_scanlines.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw_scanlines)
        .map_err(|e| format!("zlib write: {e}"))?;
    let idat = enc.finish().map_err(|e| format!("zlib finish: {e}"))?;

    let mut png = Vec::with_capacity(idat.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &idat);
    write_png_chunk(&mut png, b"IEND", &[]);
    fs::write(path, png).map_err(|e| format!("write png: {e}"))
}

fn notif_images_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("rageos-notif-images")
}

#[derive(Default)]
pub struct NotificationsService {
    next_id: AtomicU32,
    items: Mutex<Vec<NotificationItem>>,
}

impl NotificationsService {
    fn extract_hints(
        &self,
        id: u32,
        hints: &HashMap<String, OwnedValue>,
    ) -> (NotificationRecord, Option<PathBuf>) {
        let mut rec = NotificationRecord::default();
        let mut image_data_hint: Option<&Value<'_>> = None;
        let mut icon_data_hint: Option<&Value<'_>> = None;
        let mut image_path_val = String::new();

        for (k, v) in hints {
            let val: &Value<'_> = v;
            match k.as_str() {
                "urgency" => {
                    if let Some(u) = value_as_i32(val) {
                        rec.urgency = u.clamp(0, 2) as u8;
                    }
                }
                "desktop-entry" | "desktop_entry" => {
                    if let Some(s) = value_as_string(val) {
                        rec.desktop_entry = s.trim().to_string();
                    }
                }
                "transient" => {
                    if let Some(b) = value_as_bool(val) {
                        rec.transient = b;
                    }
                }
                "resident" => {
                    if let Some(b) = value_as_bool(val) {
                        rec.resident = b;
                    }
                }
                "value" => {
                    if let Some(p) = value_as_i32(val) {
                        rec.progress = p.clamp(0, 100);
                    }
                }
                "category" => {
                    if let Some(s) = value_as_string(val) {
                        rec.category = s.trim().to_string();
                    }
                }
                "suppress-sound" | "suppress_sound" => {
                    if let Some(b) = value_as_bool(val) {
                        rec.suppress_sound = b;
                    }
                }
                "sound-name" | "sound_name" => {
                    if let Some(s) = value_as_string(val) {
                        let trimmed = s.trim();
                        if trimmed.is_empty()
                            || trimmed.eq_ignore_ascii_case("none")
                            || trimmed.eq_ignore_ascii_case("silent")
                        {
                            rec.suppress_sound = true;
                        }
                    }
                }
                "sound-file" | "sound_file" => {
                    if let Some(s) = value_as_string(val) {
                        let decoded = decode_file_uri(&s);
                        let trimmed = decoded.trim();
                        if trimmed.is_empty()
                            || trimmed.eq_ignore_ascii_case("none")
                            || trimmed.eq_ignore_ascii_case("silent")
                        {
                            rec.suppress_sound = true;
                        } else {
                            rec.sound_file = trimmed.to_string();
                        }
                    }
                }
                "image-path" | "image_path" => {
                    if let Some(s) = value_as_string(val) {
                        image_path_val = decode_file_uri(&s);
                    }
                }
                "image-data" | "image_data" => {
                    image_data_hint = Some(val);
                }
                "icon_data" => {
                    icon_data_hint = Some(val);
                }
                _ => {}
            }
        }

        // Priority per FreeDesktop spec: image-data > image-path > icon_data.
        let mut generated_image = None;
        let write_raw_hint = |raw_val: &Value<'_>| -> Option<PathBuf> {
            let (w, h, rgba) = decode_hint_image_rgba(raw_val)?;
            let img_path = notif_images_dir().join(format!("notif-{id}.png"));
            write_rgba_png(&img_path, w, h, &rgba).ok()?;
            Some(img_path)
        };

        if let Some(raw_val) = image_data_hint {
            if let Some(p) = write_raw_hint(raw_val) {
                rec.image_path = p.to_string_lossy().into_owned();
                generated_image = Some(p);
            }
        }
        if rec.image_path.is_empty() && !image_path_val.is_empty() {
            rec.image_path = image_path_val;
        }
        if rec.image_path.is_empty() {
            if let Some(raw_val) = icon_data_hint {
                if let Some(p) = write_raw_hint(raw_val) {
                    rec.image_path = p.to_string_lossy().into_owned();
                    generated_image = Some(p);
                }
            }
        }

        (rec, generated_image)
    }

    /// Stores or replaces an active notification item (without extra hints) and returns its assigned ID.
    #[allow(dead_code)]
    pub fn push_item(
        &self,
        replaces_id: u32,
        app_name: String,
        summary: String,
        body: String,
        actions: Vec<String>,
    ) -> u32 {
        self.push_full(
            replaces_id,
            app_name,
            String::new(),
            summary,
            body,
            actions,
            &HashMap::new(),
            -1,
        )
        .id
    }

    /// Parses FreeDesktop parameters/hints, sanitizes body markup, stores/replaces the item, and returns the record.
    #[allow(clippy::too_many_arguments)]
    pub fn push_full(
        &self,
        replaces_id: u32,
        app_name: String,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: &HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> NotificationRecord {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed) + 1
        };

        let (mut record, generated_image) = self.extract_hints(id, hints);
        record.id = id;
        record.app_name = app_name;
        record.app_icon = decode_file_uri(&app_icon);
        record.summary = sanitize_notification_markup(&summary).replace('\n', " ");
        record.body = sanitize_notification_markup(&body);
        record.actions = actions;
        record.expire_timeout = expire_timeout;

        let mut old_imgs = Vec::new();
        {
            let mut guard = self.items.lock().expect("notifications mutex");
            if let Some(existing) = guard.iter_mut().find(|n| n.record.id == id) {
                if let Some(prev_img) = existing.generated_image.take() {
                    if Some(&prev_img) != generated_image.as_ref() {
                        old_imgs.push(prev_img);
                    }
                }
                existing.record = record.clone();
                existing.generated_image = generated_image;
            } else {
                guard.push(NotificationItem {
                    record: record.clone(),
                    generated_image,
                });
                while guard.len() > 50 {
                    let dropped = guard.remove(0);
                    if let Some(img) = dropped.generated_image {
                        old_imgs.push(img);
                    }
                }
            }
        }
        for path in old_imgs {
            let _ = fs::remove_file(path);
        }
        record
    }

    pub fn remove_item(&self, id: u32) -> bool {
        let mut removed_imgs = Vec::new();
        let changed = {
            let mut guard = self.items.lock().expect("notifications mutex");
            let before = guard.len();
            guard.retain(|n| {
                if n.record.id == id {
                    if let Some(img) = &n.generated_image {
                        removed_imgs.push(img.clone());
                    }
                    false
                } else {
                    true
                }
            });
            guard.len() != before
        };
        for path in removed_imgs {
            let _ = fs::remove_file(path);
        }
        changed
    }

    fn is_resident(&self, id: u32) -> bool {
        self.items
            .lock()
            .expect("notifications mutex")
            .iter()
            .find(|n| n.record.id == id)
            .is_some_and(|n| n.record.resident)
    }

    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.items.lock().expect("notifications mutex").len()
    }
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsService {
    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "body".into(),
            "body-markup".into(),
            "actions".into(),
            "icon-static".into(),
            "persistence".into(),
            "sound".into(),
        ]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "RageOS Notifications".into(),
            "RageOS".into(),
            "0.1.0".into(),
            "1.2".into(),
        )
    }

    fn get_notifications(&self) -> Vec<NotificationRecord> {
        self.items
            .lock()
            .expect("notifications mutex")
            .iter()
            .filter(|n| !n.record.transient)
            .map(|n| n.record.clone())
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> u32 {
        info!(%app_name, %summary, "Desktop notification received");
        let record = self.push_full(
            replaces_id,
            app_name,
            app_icon,
            summary,
            body,
            actions,
            &hints,
            expire_timeout,
        );
        let id = record.id;
        let _ = Self::notification_pushed(&ctxt, &record).await;
        id
    }

    async fn close_notification(
        &self,
        id: u32,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.remove_item(id);
        Self::notification_closed(&ctxt, id, 3).await?;
        Ok(())
    }

    async fn dismiss_notification(
        &self,
        id: u32,
        reason: u32,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.remove_item(id);
        let safe_reason = match reason {
            1..=4 => reason,
            _ => 2,
        };
        Self::notification_closed(&ctxt, id, safe_reason).await?;
        Ok(())
    }

    async fn invoke_action(
        &self,
        id: u32,
        action_key: String,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let resident = self.is_resident(id);
        Self::action_invoked(&ctxt, id, &action_key).await?;
        if !resident {
            self.remove_item(id);
            Self::notification_closed(&ctxt, id, 2).await?;
        }
        Ok(())
    }

    #[zbus(signal)]
    async fn notification_pushed(
        ctxt: &SignalEmitter<'_>,
        record: &NotificationRecord,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_closed(
        ctxt: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        ctxt: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_markup_entities_and_preserves_math_angles() {
        let raw = "<b>Build &amp; Test</b><br/>2 < 5 &amp; 8 > 3<br><i>Done &#x2713;</i>\r\n\r\n\r\nOk";
        assert_eq!(
            sanitize_notification_markup(raw),
            "Build & Test\n2 < 5 & 8 > 3\nDone ✓\n\nOk"
        );
        assert_eq!(
            decode_file_uri("file:///home/user/My%20Pictures/shot.png"),
            "/home/user/My Pictures/shot.png"
        );
    }

    #[test]
    fn stores_replaces_and_removes_notifications_with_actions() {
        let svc = NotificationsService::default();
        let id1 = svc.push_item(
            0,
            "System".into(),
            "Battery low".into(),
            "15%".into(),
            vec!["open".into(), "Settings".into()],
        );
        let id2 = svc.push_item(
            id1,
            "System".into(),
            "Battery charging".into(),
            "18%".into(),
            vec![],
        );
        assert_eq!(id1, id2);
        assert_eq!(svc.active_count(), 1);
        assert!(svc.remove_item(id1));
        assert_eq!(svc.active_count(), 0);
    }

    #[test]
    fn extracts_hints_encodes_image_data_and_cleans_up_temp_png() {
        let svc = NotificationsService::default();
        let mut hints = HashMap::new();
        hints.insert("urgency".into(), OwnedValue::from(2u8));
        hints.insert("desktop-entry".into(), Value::from("org.rageos.Files").try_into().unwrap());
        hints.insert("resident".into(), OwnedValue::from(true));
        hints.insert("transient".into(), OwnedValue::from(false));
        hints.insert("value".into(), OwnedValue::from(75i32));
        hints.insert("category".into(), Value::from("transfer.complete").try_into().unwrap());

        let px_bytes = vec![255u8, 40, 20, 255, 0, 120, 255, 255, 10, 200, 40, 255, 255, 255, 255, 255];
        let img_struct = Structure::from((2i32, 2i32, 8i32, true, 8i32, 4i32, px_bytes));
        hints.insert("image-data".into(), Value::from(img_struct).try_into().unwrap());

        let rec = svc.push_full(
            0,
            "rage-files".into(),
            "file:///usr/share/icons/rage-files.svg".into(),
            "Copying\nFiles".into(),
            "<b>50%</b> done".into(),
            vec!["cancel".into(), "Cancel".into()],
            &hints,
            8500,
        );

        assert_eq!(rec.urgency, 2);
        assert_eq!(rec.desktop_entry, "org.rageos.Files");
        assert!(rec.resident);
        assert!(!rec.transient);
        assert_eq!(rec.progress, 75);
        assert_eq!(rec.category, "transfer.complete");
        assert_eq!(rec.app_icon, "/usr/share/icons/rage-files.svg");
        assert_eq!(rec.summary, "Copying Files");
        assert_eq!(rec.body, "50% done");
        assert_eq!(rec.expire_timeout, 8500);
        let generated = PathBuf::from(&rec.image_path);
        assert!(generated.is_file(), "generated hint PNG should exist");
        let bytes = fs::read(&generated).unwrap();
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");

        assert!(svc.is_resident(rec.id));
        assert!(svc.remove_item(rec.id));
        assert!(!generated.exists(), "temp PNG should be cleaned up on remove");
    }

    #[test]
    fn extracts_sound_suppression_and_sound_file_hints() {
        let svc = NotificationsService::default();
        let mut suppressed_hints = HashMap::new();
        suppressed_hints.insert("suppress-sound".into(), OwnedValue::from(true));
        let rec1 = svc.push_full(
            0,
            "Chat".into(),
            String::new(),
            "New message".into(),
            "Hello".into(),
            vec![],
            &suppressed_hints,
            -1,
        );
        assert!(rec1.suppress_sound);
        assert!(rec1.sound_file.is_empty());

        let mut custom_hints = HashMap::new();
        custom_hints.insert(
            "sound-file".into(),
            Value::from("file:///usr/share/sounds/ping.oga").try_into().unwrap(),
        );
        let rec2 = svc.push_full(
            0,
            "Chat".into(),
            String::new(),
            "Ping".into(),
            "Custom sound".into(),
            vec![],
            &custom_hints,
            -1,
        );
        assert!(!rec2.suppress_sound);
        assert_eq!(rec2.sound_file, "/usr/share/sounds/ping.oga");

        let mut silent_name_hints = HashMap::new();
        silent_name_hints.insert("sound-name".into(), Value::from("none").try_into().unwrap());
        let rec3 = svc.push_full(
            0,
            "Chat".into(),
            String::new(),
            "Muted".into(),
            String::new(),
            vec![],
            &silent_name_hints,
            -1,
        );
        assert!(rec3.suppress_sound);
    }
}
