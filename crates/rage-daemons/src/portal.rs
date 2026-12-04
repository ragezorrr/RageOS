//! Native XDG Desktop Portal backend (`org.freedesktop.impl.portal.*`) for RageOS.
//! Serves `Settings` (color-scheme & accent color), `FileChooser` (`rage-files`),
//! and `Screenshot` (`org.rageos.Shell.CaptureScreen`) at `/org/freedesktop/portal/desktop`.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    task::{Poll, Waker},
};

use rage_proto::dbus::{SHELL_PATH, SHELL_SERVICE};
use rage_theme::{RageTheme, ThemeMode};
use zbus::{
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};

pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";

static PORTAL_SHOT_SEQ: AtomicU64 = AtomicU64::new(1);

async fn run_blocking<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let result: Arc<Mutex<(Option<T>, Option<Waker>)>> = Arc::new(Mutex::new((None, None)));
    let res_clone = Arc::clone(&result);
    std::thread::spawn(move || {
        let out = f();
        let mut guard = res_clone.lock().expect("portal blocking mutex");
        guard.0 = Some(out);
        if let Some(waker) = guard.1.take() {
            waker.wake();
        }
    });
    futures_lite::future::poll_fn(|cx| {
        let mut guard = result.lock().expect("portal blocking mutex");
        if let Some(val) = guard.0.take() {
            Poll::Ready(val)
        } else {
            guard.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    })
    .await
}

fn color_scheme_code(mode: ThemeMode) -> u32 {
    match mode {
        ThemeMode::Dark => 1,
        ThemeMode::Light => 2,
    }
}

fn accent_rgb_f64(theme: &RageTheme) -> (f64, f64, f64) {
    let c = theme.palette().accent;
    (
        f64::from(c.r) / 255.0,
        f64::from(c.g) / 255.0,
        f64::from(c.b) / 255.0,
    )
}

fn namespace_matches(pattern: &str, namespace: &str) -> bool {
    if pattern.is_empty() || pattern == "*" || pattern == namespace {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return namespace.starts_with(prefix);
    }
    false
}

fn owned_from_value(v: Value<'_>) -> zbus::fdo::Result<OwnedValue> {
    OwnedValue::try_from(v).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
}

fn read_appearance_key(theme: &RageTheme, key: &str) -> zbus::fdo::Result<OwnedValue> {
    match key {
        "color-scheme" => Ok(OwnedValue::from(color_scheme_code(theme.mode))),
        "accent-color" => owned_from_value(Value::from(accent_rgb_f64(theme))),
        "contrast" => Ok(OwnedValue::from(0u32)),
        _ => Err(zbus::fdo::Error::InvalidArgs(format!(
            "Unknown setting key: {key}"
        ))),
    }
}

fn build_settings_map(
    theme: &RageTheme,
    namespaces: &[String],
) -> HashMap<String, HashMap<String, OwnedValue>> {
    let matches = namespaces.is_empty()
        || namespaces
            .iter()
            .any(|ns| namespace_matches(ns, APPEARANCE_NAMESPACE));
    let mut out = HashMap::new();
    if matches {
        let mut app_map = HashMap::new();
        app_map.insert(
            "color-scheme".to_string(),
            OwnedValue::from(color_scheme_code(theme.mode)),
        );
        if let Ok(accent) = owned_from_value(Value::from(accent_rgb_f64(theme))) {
            app_map.insert("accent-color".to_string(), accent);
        }
        app_map.insert("contrast".to_string(), OwnedValue::from(0u32));
        out.insert(APPEARANCE_NAMESPACE.to_string(), app_map);
    }
    out
}

/// Emits `org.freedesktop.impl.portal.Settings::SettingChanged` after theme updates.
pub async fn emit_theme_settings_changed(conn: &zbus::Connection, theme: &RageTheme) {
    let Ok(iface) = conn
        .object_server()
        .interface::<_, PortalSettings>(PORTAL_PATH)
        .await
    else {
        return;
    };
    let ctxt = iface.signal_emitter();
    let _ = PortalSettings::setting_changed(
        ctxt,
        APPEARANCE_NAMESPACE,
        "color-scheme",
        Value::from(color_scheme_code(theme.mode)),
    )
    .await;
    let _ = PortalSettings::setting_changed(
        ctxt,
        APPEARANCE_NAMESPACE,
        "accent-color",
        Value::from(accent_rgb_f64(theme)),
    )
    .await;
}

pub struct PortalSettings {
    theme: Arc<Mutex<RageTheme>>,
}

impl PortalSettings {
    pub fn new(theme: Arc<Mutex<RageTheme>>) -> Self {
        Self { theme }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl PortalSettings {
    #[zbus(property(emits_changed_signal = "const"))]
    async fn version(&self) -> u32 {
        2
    }

    async fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> HashMap<String, HashMap<String, OwnedValue>> {
        let theme = self.theme.lock().expect("portal theme mutex").clone();
        build_settings_map(&theme, &namespaces)
    }

    async fn read(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
        self.read_one(namespace, key).await
    }

    async fn read_one(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
        if namespace != APPEARANCE_NAMESPACE {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "Unsupported namespace: {namespace}"
            )));
        }
        let theme = self.theme.lock().expect("portal theme mutex").clone();
        read_appearance_key(&theme, &key)
    }

    #[zbus(signal)]
    async fn setting_changed(
        ctxt: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Value<'_>,
    ) -> zbus::Result<()>;
}

fn encode_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 16);
    out.push_str("file://");
    for &b in raw.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/');
        if unreserved {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn resolve_rage_files_bin() -> PathBuf {
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join("rage-files");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from("rage-files")
}

fn extract_option_cpath(options: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = options.get(key)?;
    if let Ok(bytes) = Vec::<u8>::try_from(val.clone()) {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let s = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    <&str>::try_from(val)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_option_str(options: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    options
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_option_bool(options: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    options.get(key).and_then(|v| bool::try_from(v).ok())
}

fn build_picker_args(
    flag: &str,
    title: &str,
    options: &HashMap<String, OwnedValue>,
) -> Vec<String> {
    let mut args = vec![flag.to_string()];
    if !title.trim().is_empty() {
        args.push("--title".to_string());
        args.push(title.to_string());
    }
    if let Some(dir) = extract_option_cpath(options, "current_folder") {
        args.push("--dir".to_string());
        args.push(dir);
    }
    if let Some(name) = extract_option_str(options, "current_name") {
        args.push("--name".to_string());
        args.push(name);
    }
    if let Some(label) = extract_option_str(options, "accept_label") {
        args.push("--accept-label".to_string());
        args.push(label);
    }
    args
}

async fn invoke_rage_files_picker(
    flag: &'static str,
    title: String,
    options: HashMap<String, OwnedValue>,
) -> (u32, HashMap<String, OwnedValue>) {
    let args = build_picker_args(flag, &title, &options);

    let chosen_lines = run_blocking(move || {
        let out = Command::new(resolve_rage_files_bin()).args(&args).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let paths: Vec<String> = String::from_utf8(out.stdout)
            .ok()?
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        (!paths.is_empty()).then_some(paths)
    })
    .await;

    let Some(paths) = chosen_lines else {
        return (1, HashMap::new());
    };
    let uris: Vec<String> = paths
        .into_iter()
        .map(|p| encode_file_uri(Path::new(&p)))
        .collect();
    let mut results = HashMap::new();
    if let Ok(uris_val) = owned_from_value(Value::from(uris)) {
        results.insert("uris".to_string(), uris_val);
    }
    (0, results)
}

#[derive(Default)]
pub struct PortalFileChooser;

#[interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl PortalFileChooser {
    async fn open_file(
        &self,
        _handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let is_dir = extract_option_bool(&options, "directory").unwrap_or(false);
        let flag = if is_dir { "--pick-dir" } else { "--pick-file" };
        invoke_rage_files_picker(flag, title, options).await
    }

    async fn save_file(
        &self,
        _handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        invoke_rage_files_picker("--save-file", title, options).await
    }
}

pub struct PortalScreenshot {
    conn: Arc<Mutex<Option<zbus::Connection>>>,
}

impl PortalScreenshot {
    pub fn new(conn: Arc<Mutex<Option<zbus::Connection>>>) -> Self {
        Self { conn }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl PortalScreenshot {
    async fn screenshot(
        &self,
        _handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Some(conn) = self.conn.lock().ok().and_then(|g| g.clone()) else {
            return (2, HashMap::new());
        };
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let seq = PORTAL_SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("rageos-portal-shot-{}-{seq}.png", std::process::id()));
        let path_str = path.to_string_lossy().into_owned();
        let ok = conn
            .call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some("org.rageos.Shell"),
                "CaptureScreen",
                &(path_str.as_str(),),
            )
            .await
            .ok()
            .and_then(|r| r.body().deserialize::<bool>().ok())
            .unwrap_or(false);
        if !ok || !path.is_file() {
            return (1, HashMap::new());
        }
        let mut results = HashMap::new();
        if let Ok(uri_val) = owned_from_value(Value::from(encode_file_uri(&path))) {
            results.insert("uri".to_string(), uri_val);
        }
        (0, results)
    }
}

// Keep `Future` import check clean even if unused directly in trait signatures.
#[allow(dead_code)]
fn _assert_send_fut<F: Future + Send>(_: F) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_reports_color_scheme_and_normalized_accent() {
        let mut theme = RageTheme {
            mode: ThemeMode::Dark,
            ..RageTheme::default()
        };
        let dark_map = build_settings_map(&theme, &[]);
        let app = dark_map.get(APPEARANCE_NAMESPACE).expect("appearance map");
        assert_eq!(u32::try_from(app.get("color-scheme").unwrap()), Ok(1));
        let (r, g, b): (f64, f64, f64) =
            app.get("accent-color").unwrap().clone().try_into().unwrap();
        assert!((0.0..=1.0).contains(&r));
        assert!((0.0..=1.0).contains(&g));
        assert!((0.0..=1.0).contains(&b));

        theme.mode = ThemeMode::Light;
        let light_map = build_settings_map(&theme, &["org.freedesktop.*".into()]);
        assert_eq!(
            u32::try_from(light_map[APPEARANCE_NAMESPACE].get("color-scheme").unwrap()),
            Ok(2)
        );
        assert!(build_settings_map(&theme, &["org.other.App".into()]).is_empty());
    }

    #[test]
    fn encodes_portal_file_uris_safely() {
        assert_eq!(
            encode_file_uri(Path::new("/home/user/My Shot 1.png")),
            "file:///home/user/My%20Shot%201.png"
        );
    }

    #[test]
    fn builds_picker_args_with_directory_and_accept_label() {
        let mut opts = HashMap::new();
        opts.insert(
            "directory".to_string(),
            owned_from_value(Value::from(true)).unwrap(),
        );
        opts.insert(
            "accept_label".to_string(),
            owned_from_value(Value::from("_Add Folder")).unwrap(),
        );
        let is_dir = extract_option_bool(&opts, "directory").unwrap_or(false);
        let flag = if is_dir { "--pick-dir" } else { "--pick-file" };
        let args = build_picker_args(flag, "Add Folder", &opts);
        assert_eq!(
            args,
            vec![
                "--pick-dir",
                "--title",
                "Add Folder",
                "--accept-label",
                "_Add Folder"
            ]
        );
    }
}
