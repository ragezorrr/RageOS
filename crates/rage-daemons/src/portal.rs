//! Native XDG Desktop Portal backend (`org.freedesktop.impl.portal.*`) for RageOS.
//! Serves `Settings` (color-scheme & accent color), `FileChooser` (`rage-files`),
//! and `Screenshot` (`org.rageos.Shell.CaptureScreen`) at `/org/freedesktop/portal/desktop`.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    task::{Poll, Waker},
    time::{Duration, SystemTime},
};

use rage_proto::dbus::{SHELL_PATH, SHELL_SERVICE};
use rage_theme::{RageTheme, ThemeMode};
use zbus::{
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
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
        f64::from(c.r).clamp(0.0, 1.0),
        f64::from(c.g).clamp(0.0, 1.0),
        f64::from(c.b).clamp(0.0, 1.0),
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

fn extract_filter_exts(options: &HashMap<String, OwnedValue>) -> Option<String> {
    let mut exts = Vec::new();
    let collect_filter = |val: &OwnedValue, out: &mut Vec<String>| {
        if let Value::Structure(st) = val as &Value<'_> {
            if let Some(Value::Array(rules)) = st.fields().get(1) {
                for rule in rules.iter() {
                    if let Value::Structure(rule_st) = rule {
                        let kind_is_glob = rule_st
                            .fields()
                            .first()
                            .and_then(|v| u32::try_from(v).ok())
                            == Some(0);
                        if kind_is_glob {
                            if let Some(Value::Str(pat)) = rule_st.fields().get(1) {
                                let ext = pat.as_str().trim().trim_start_matches("*.").trim();
                                if !ext.is_empty() && !ext.contains('*') && !out.iter().any(|e| e == ext) {
                                    out.push(ext.to_ascii_lowercase());
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    if let Some(cur) = options.get("current_filter") {
        collect_filter(cur, &mut exts);
    }
    if exts.is_empty() {
        if let Some(filters) = options.get("filters") {
            if let Value::Array(arr) = filters as &Value<'_> {
                for f in arr.iter() {
                    if let Value::Structure(st) = f {
                        if let Some(Value::Array(rules)) = st.fields().get(1) {
                            for rule in rules.iter() {
                                if let Value::Structure(rule_st) = rule {
                                    if rule_st.fields().first().and_then(|v| u32::try_from(v).ok()) == Some(0) {
                                        if let Some(Value::Str(pat)) = rule_st.fields().get(1) {
                                            let ext = pat.as_str().trim().trim_start_matches("*.").trim();
                                            if !ext.is_empty()
                                                && !ext.contains('*')
                                                && !exts.iter().any(|e| e == ext)
                                            {
                                                exts.push(ext.to_ascii_lowercase());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    (!exts.is_empty()).then(|| exts.join(","))
}

fn extract_choices_args(options: &HashMap<String, OwnedValue>) -> Vec<String> {
    let mut args = Vec::new();
    let Some(Value::Array(arr)) = options.get("choices").map(|v| v as &Value<'_>) else {
        return args;
    };
    for item in arr.iter() {
        if let Value::Structure(st) = item {
            let id = st
                .fields()
                .first()
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or_default();
            let initial = st
                .fields()
                .get(3)
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or_default();
            if !id.is_empty() {
                args.push("--choice".to_string());
                args.push(format!("{id}={initial}"));
            }
        }
    }
    args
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
    if extract_option_bool(options, "multiple").unwrap_or(false) {
        args.push("--multiple".to_string());
    }
    if let Some(dir) = extract_option_cpath(options, "current_folder") {
        args.push("--dir".to_string());
        args.push(dir);
    }
    if let Some(name) = extract_option_str(options, "current_name") {
        args.push("--name".to_string());
        args.push(name);
    }
    if let Some(filter) = extract_filter_exts(options) {
        args.push("--filter".to_string());
        args.push(filter);
    }
    if let Some(label) = extract_option_str(options, "accept_label") {
        args.push("--accept-label".to_string());
        args.push(label);
    }
    args.extend(extract_choices_args(options));
    args
}

struct PortalRequest {
    cancelled: Arc<AtomicBool>,
    child_pid: Arc<Mutex<Option<u32>>>,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl PortalRequest {
    async fn close(&self) -> zbus::fdo::Result<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(guard) = self.child_pid.lock() {
            if let Some(pid) = *guard {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
        Ok(())
    }
}

async fn register_portal_request(
    conn_slot: &Arc<Mutex<Option<zbus::Connection>>>,
    handle: &ObjectPath<'_>,
) -> (Option<(zbus::Connection, OwnedObjectPath)>, Arc<AtomicBool>, Arc<Mutex<Option<u32>>>) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(Mutex::new(None));
    let conn = conn_slot.lock().ok().and_then(|g| g.clone());
    if let Some(c) = conn {
        let req = PortalRequest {
            cancelled: Arc::clone(&cancelled),
            child_pid: Arc::clone(&child_pid),
        };
        let owned = OwnedObjectPath::from(handle.to_owned());
        if c.object_server().at(&owned, req).await.is_ok() {
            return (Some((c, owned)), cancelled, child_pid);
        }
    }
    (None, cancelled, child_pid)
}

enum PickerOutcome {
    Selected(Vec<String>),
    Cancelled,
    Error,
}

async fn invoke_rage_files_picker(
    conn_slot: &Arc<Mutex<Option<zbus::Connection>>>,
    handle: &ObjectPath<'_>,
    flag: &'static str,
    title: String,
    options: HashMap<String, OwnedValue>,
) -> (u32, HashMap<String, OwnedValue>) {
    let args = build_picker_args(flag, &title, &options);
    let (reg, cancelled, child_pid) = register_portal_request(conn_slot, handle).await;
    let cancel_flag = Arc::clone(&cancelled);
    let pid_slot = Arc::clone(&child_pid);

    let outcome = run_blocking(move || {
        let mut cmd = Command::new(resolve_rage_files_bin());
        cmd.args(&args).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(child) = cmd.spawn() else {
            return PickerOutcome::Error;
        };
        if let Ok(mut g) = pid_slot.lock() {
            *g = Some(child.id());
        }
        let out = child.wait_with_output();
        if let Ok(mut g) = pid_slot.lock() {
            *g = None;
        }
        if cancel_flag.load(Ordering::SeqCst) {
            return PickerOutcome::Cancelled;
        }
        let Ok(out) = out else {
            return PickerOutcome::Error;
        };
        if !out.status.success() {
            return PickerOutcome::Error;
        }
        let Ok(stdout) = String::from_utf8(out.stdout) else {
            return PickerOutcome::Error;
        };
        let paths: Vec<String> = stdout
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        if paths.is_empty() {
            PickerOutcome::Cancelled
        } else {
            PickerOutcome::Selected(paths)
        }
    })
    .await;

    if let Some((c, owned)) = reg {
        let _ = c.object_server().remove::<PortalRequest, _>(&owned).await;
    }

    match outcome {
        PickerOutcome::Selected(paths) => {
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
        PickerOutcome::Cancelled => (1, HashMap::new()),
        PickerOutcome::Error => (2, HashMap::new()),
    }
}

pub struct PortalFileChooser {
    conn: Arc<Mutex<Option<zbus::Connection>>>,
}

impl PortalFileChooser {
    pub fn new(conn: Arc<Mutex<Option<zbus::Connection>>>) -> Self {
        Self { conn }
    }
}

#[interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl PortalFileChooser {
    async fn open_file(
        &self,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let is_dir = extract_option_bool(&options, "directory").unwrap_or(false);
        let flag = if is_dir { "--pick-dir" } else { "--pick-file" };
        invoke_rage_files_picker(&self.conn, &handle, flag, title, options).await
    }

    async fn save_file(
        &self,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        invoke_rage_files_picker(&self.conn, &handle, "--save-file", title, options).await
    }

    async fn save_files(
        &self,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        invoke_rage_files_picker(&self.conn, &handle, "--save-files", title, options).await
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

fn cleanup_stale_portal_shots(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now() - Duration::from_secs(300);
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("rageos-portal-shot-") || !name_str.ends_with(".png") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if modified < cutoff {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl PortalScreenshot {
    async fn screenshot(
        &self,
        handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Some(conn) = self.conn.lock().ok().and_then(|g| g.clone()) else {
            return (2, HashMap::new());
        };
        let (reg, cancelled, _) = register_portal_request(&self.conn, &handle).await;
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        cleanup_stale_portal_shots(&dir);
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
        if let Some((c, owned)) = reg {
            let _ = c.object_server().remove::<PortalRequest, _>(&owned).await;
        }
        if cancelled.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&path);
            return (1, HashMap::new());
        }
        if !ok || !path.is_file() {
            return (2, HashMap::new());
        }
        let mut results = HashMap::new();
        if let Ok(uri_val) = owned_from_value(Value::from(encode_file_uri(&path))) {
            results.insert("uri".to_string(), uri_val);
        }
        (0, results)
    }
}

#[derive(Default, Clone)]
struct ScreenCastSessionState {
    source_type: u32,
    cursor_mode: u32,
    active_stream_id: Option<String>,
}

type ScreenCastSessionMap = Arc<Mutex<HashMap<String, Arc<Mutex<ScreenCastSessionState>>>>>;

struct PortalSession {
    path: OwnedObjectPath,
    conn: Arc<Mutex<Option<zbus::Connection>>>,
    sessions: ScreenCastSessionMap,
    state: Arc<Mutex<ScreenCastSessionState>>,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl PortalSession {
    #[zbus(signal)]
    async fn closed(ctxt: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property)]
    fn version(&self) -> u32 {
        1
    }

    async fn close(&self) -> zbus::fdo::Result<()> {
        let stream_id = self
            .state
            .lock()
            .ok()
            .and_then(|mut g| g.active_stream_id.take());
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(self.path.as_str());
        }
        if let Some(conn) = self.conn.lock().ok().and_then(|g| g.clone()) {
            if let Some(id) = stream_id {
                let _ = conn
                    .call_method(
                        Some(SHELL_SERVICE),
                        SHELL_PATH,
                        Some("org.rageos.Shell"),
                        "StopScreenCast",
                        &(id.as_str(),),
                    )
                    .await;
            }
            let _ = conn.object_server().remove::<PortalSession, _>(&self.path).await;
        }
        Ok(())
    }
}

pub struct PortalScreenCast {
    conn: Arc<Mutex<Option<zbus::Connection>>>,
    sessions: ScreenCastSessionMap,
}

impl PortalScreenCast {
    pub fn new(conn: Arc<Mutex<Option<zbus::Connection>>>) -> Self {
        Self {
            conn,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

fn build_screencast_start_results(
    node_id: u32,
    source_type: u32,
    width: i32,
    height: i32,
) -> HashMap<String, OwnedValue> {
    let mut results = HashMap::new();
    let mut props: HashMap<String, OwnedValue> = HashMap::new();
    if let Ok(v) = owned_from_value(Value::from((0i32, 0i32))) {
        props.insert("position".to_string(), v);
    }
    if let Ok(v) = owned_from_value(Value::from((width.max(1), height.max(1)))) {
        props.insert("size".to_string(), v);
    }
    props.insert("source_type".to_string(), OwnedValue::from(source_type));
    let streams = vec![(node_id, props)];
    if let Ok(streams_val) = owned_from_value(Value::from(streams)) {
        results.insert("streams".to_string(), streams_val);
    }
    results
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl PortalScreenCast {
    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        4
    }

    async fn create_session(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let (reg, cancelled, _) = register_portal_request(&self.conn, &handle).await;
        let state = Arc::new(Mutex::new(ScreenCastSessionState {
            source_type: 1,
            cursor_mode: 2,
            active_stream_id: None,
        }));
        let owned_session = OwnedObjectPath::from(session_handle.to_owned());
        if let Some(conn) = self.conn.lock().ok().and_then(|g| g.clone()) {
            let obj = PortalSession {
                path: owned_session.clone(),
                conn: Arc::clone(&self.conn),
                sessions: Arc::clone(&self.sessions),
                state: Arc::clone(&state),
            };
            let _ = conn.object_server().at(&owned_session, obj).await;
        }
        if let Ok(mut map) = self.sessions.lock() {
            map.insert(owned_session.as_str().to_string(), state);
        }
        if let Some((c, owned)) = reg {
            let _ = c.object_server().remove::<PortalRequest, _>(&owned).await;
        }
        if cancelled.load(Ordering::SeqCst) {
            return (1, HashMap::new());
        }
        (0, HashMap::new())
    }

    async fn select_sources(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let (reg, cancelled, _) = register_portal_request(&self.conn, &handle).await;
        let requested_types = options
            .get("types")
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&t| t != 0)
            .unwrap_or(1);
        let requested_cursor = options
            .get("cursor_mode")
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&m| m != 0)
            .unwrap_or(2);
        if let Ok(map) = self.sessions.lock() {
            if let Some(sess) = map.get(session_handle.as_str()) {
                if let Ok(mut g) = sess.lock() {
                    g.source_type = if (requested_types & 1) != 0 { 1 } else { 2 };
                    g.cursor_mode = requested_cursor;
                }
            }
        }
        if let Some((c, owned)) = reg {
            let _ = c.object_server().remove::<PortalRequest, _>(&owned).await;
        }
        if cancelled.load(Ordering::SeqCst) {
            return (1, HashMap::new());
        }
        (0, HashMap::new())
    }

    async fn start(
        &self,
        handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Some(conn) = self.conn.lock().ok().and_then(|g| g.clone()) else {
            return (2, HashMap::new());
        };
        let (reg, cancelled, _) = register_portal_request(&self.conn, &handle).await;
        let source_type = self
            .sessions
            .lock()
            .ok()
            .and_then(|m| {
                m.get(session_handle.as_str())
                    .and_then(|s| s.lock().ok().map(|g| g.source_type))
            })
            .unwrap_or(1);

        let started = conn
            .call_method(
                Some(SHELL_SERVICE),
                SHELL_PATH,
                Some("org.rageos.Shell"),
                "StartScreenCast",
                &(source_type, ""),
            )
            .await
            .ok()
            .and_then(|r| r.body().deserialize::<(String, u32)>().ok());

        if let Some((c, owned)) = reg {
            let _ = c.object_server().remove::<PortalRequest, _>(&owned).await;
        }

        let Some((stream_id, node_id)) = started else {
            return (2, HashMap::new());
        };
        if stream_id.is_empty() || node_id == 0 {
            return (2, HashMap::new());
        }
        if cancelled.load(Ordering::SeqCst) {
            let _ = conn
                .call_method(
                    Some(SHELL_SERVICE),
                    SHELL_PATH,
                    Some("org.rageos.Shell"),
                    "StopScreenCast",
                    &(stream_id.as_str(),),
                )
                .await;
            return (1, HashMap::new());
        }
        if let Ok(map) = self.sessions.lock() {
            if let Some(sess) = map.get(session_handle.as_str()) {
                if let Ok(mut g) = sess.lock() {
                    g.active_stream_id = Some(stream_id);
                }
            }
        }
        (
            0,
            build_screencast_start_results(node_id, source_type, 1920, 1080),
        )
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
        let expected_accent = theme.palette().accent;
        let dark_map = build_settings_map(&theme, &[]);
        let app = dark_map.get(APPEARANCE_NAMESPACE).expect("appearance map");
        assert_eq!(u32::try_from(app.get("color-scheme").unwrap()), Ok(1));
        let (r, g, b): (f64, f64, f64) =
            app.get("accent-color").unwrap().clone().try_into().unwrap();
        assert!((r - f64::from(expected_accent.r)).abs() < 1e-6);
        assert!((g - f64::from(expected_accent.g)).abs() < 1e-6);
        assert!((b - f64::from(expected_accent.b)).abs() < 1e-6);
        assert!(r > 0.05 || g > 0.05 || b > 0.05);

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
        opts.insert(
            "multiple".to_string(),
            owned_from_value(Value::from(true)).unwrap(),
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
                "--multiple",
                "--accept-label",
                "_Add Folder"
            ]
        );
    }

    #[test]
    fn builds_screencast_streams_payload_with_node_id_and_size() {
        let res = build_screencast_start_results(42, 1, 2560, 1440);
        let streams_val = res.get("streams").expect("streams entry");
        let streams: Vec<(u32, HashMap<String, OwnedValue>)> =
            streams_val.clone().try_into().expect("a(ua{sv}) signature");
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].0, 42);
        assert_eq!(
            u32::try_from(streams[0].1.get("source_type").unwrap()),
            Ok(1)
        );
        let sz: (i32, i32) = streams[0].1.get("size").unwrap().clone().try_into().unwrap();
        assert_eq!(sz, (2560, 1440));
    }
}
