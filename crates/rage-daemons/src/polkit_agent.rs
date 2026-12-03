//! Pure-Rust PolicyKit Authentication Agent (`org.freedesktop.PolicyKit1.AuthenticationAgent`).
//!
//! Registers with `org.freedesktop.PolicyKit1.Authority` on the system bus for the active
//! session, awaits interactive password resolution or cancellation from the RageOS Shell
//! over `org.rageos.Polkit`, and verifies credentials via `polkit-agent-helper-1`.

use std::{
    collections::HashMap,
    future::poll_fn,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    task::{Poll, Waker},
    time::Duration,
};

use rage_proto::dbus::POLKIT_PATH;
use tracing::{info, warn};
use zbus::{
    connection::Builder,
    interface,
    object_server::SignalEmitter,
    zvariant::{OwnedValue, Value},
};

pub const POLKIT_AGENT_PATH: &str = "/org/rageos/PolicyKit1/AuthenticationAgent";

#[derive(Clone, Default)]
pub struct CookieWaiter {
    state: Arc<Mutex<(Option<bool>, Option<Waker>)>>,
}

impl CookieWaiter {
    pub fn resolve(&self, approved: bool) {
        let mut guard = self.state.lock().expect("cookie waiter mutex");
        if guard.0.is_none() {
            guard.0 = Some(approved);
            if let Some(waker) = guard.1.take() {
                waker.wake();
            }
        }
    }

    pub async fn wait(&self) -> bool {
        poll_fn(|cx| {
            let mut guard = self.state.lock().expect("cookie waiter mutex");
            if let Some(approved) = guard.0 {
                Poll::Ready(approved)
            } else {
                guard.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

#[derive(Clone)]
pub struct PendingPolkitRequest {
    pub action_id: String,
    pub message: String,
    pub user: String,
    pub cookie: String,
    pub waiter: CookieWaiter,
}

#[derive(Default)]
pub struct PolkitBridge {
    pending: Mutex<HashMap<String, PendingPolkitRequest>>,
    session_conn: OnceLock<zbus::Connection>,
}

impl PolkitBridge {
    pub fn set_session_conn(&self, conn: zbus::Connection) {
        let _ = self.session_conn.set(conn);
    }

    pub fn insert_request(&self, req: PendingPolkitRequest) {
        if let Ok(mut map) = self.pending.lock() {
            map.insert(req.cookie.clone(), req);
        }
    }

    pub fn get_request(&self, cookie: &str) -> Option<PendingPolkitRequest> {
        self.pending
            .lock()
            .ok()
            .and_then(|map| map.get(cookie).cloned())
    }

    pub fn first_pending(&self) -> Option<PendingPolkitRequest> {
        self.pending
            .lock()
            .ok()
            .and_then(|map| map.values().next().cloned())
    }

    pub fn resolve_and_remove(&self, cookie: &str, approved: bool) -> bool {
        let removed = self
            .pending
            .lock()
            .ok()
            .and_then(|mut map| map.remove(cookie));
        if let Some(entry) = removed {
            entry.waiter.resolve(approved);
            true
        } else {
            false
        }
    }

    async fn emit_prompt(&self, cookie: &str, user: &str, action_id: &str, message: &str) {
        let Some(conn) = self.session_conn.get() else {
            return;
        };
        if let Ok(iface) = conn
            .object_server()
            .interface::<_, PolkitUiBridge>(POLKIT_PATH)
            .await
        {
            let _ =
                PolkitUiBridge::polkit_prompt(iface.signal_emitter(), cookie, user, action_id, message)
                    .await;
        }
    }

    async fn emit_dismissed(&self, cookie: &str) {
        let Some(conn) = self.session_conn.get() else {
            return;
        };
        if let Ok(iface) = conn
            .object_server()
            .interface::<_, PolkitUiBridge>(POLKIT_PATH)
            .await
        {
            let _ = PolkitUiBridge::polkit_dismissed(iface.signal_emitter(), cookie).await;
        }
    }
}

/// Session D-Bus bridge letting `rage-compositor` render the interactive Polkit password prompt.
pub struct PolkitUiBridge {
    bridge: Arc<PolkitBridge>,
}

impl PolkitUiBridge {
    pub fn new(bridge: Arc<PolkitBridge>) -> Self {
        Self { bridge }
    }
}

#[interface(name = "org.rageos.Polkit")]
impl PolkitUiBridge {
    async fn get_pending(&self) -> (String, String, String, String) {
        if let Some(req) = self.bridge.first_pending() {
            (req.cookie, req.user, req.action_id, req.message)
        } else {
            (String::new(), String::new(), String::new(), String::new())
        }
    }

    async fn submit_auth(&self, cookie: String, password: String) -> bool {
        let Some(req) = self.bridge.get_request(&cookie) else {
            return false;
        };
        let user = req.user.clone();
        let c_clone = cookie.clone();
        let ok = run_blocking(move || authenticate_with_polkit_helper(&user, &c_clone, &password)).await;
        if ok {
            self.bridge.resolve_and_remove(&cookie, true);
            self.bridge.emit_dismissed(&cookie).await;
        }
        ok
    }

    async fn cancel_auth(&self, cookie: String) {
        self.bridge.resolve_and_remove(&cookie, false);
        self.bridge.emit_dismissed(&cookie).await;
    }

    #[zbus(signal)]
    async fn polkit_prompt(
        ctxt: &SignalEmitter<'_>,
        cookie: &str,
        user: &str,
        action_id: &str,
        message: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn polkit_dismissed(ctxt: &SignalEmitter<'_>, cookie: &str) -> zbus::Result<()>;
}

async fn run_blocking<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let result: Arc<Mutex<(Option<T>, Option<Waker>)>> = Arc::new(Mutex::new((None, None)));
    let res_clone = result.clone();
    std::thread::spawn(move || {
        let out = f();
        let mut guard = res_clone.lock().expect("blocking result mutex");
        guard.0 = Some(out);
        if let Some(waker) = guard.1.take() {
            waker.wake();
        }
    });
    poll_fn(|cx| {
        let mut guard = result.lock().expect("blocking result mutex");
        if let Some(val) = guard.0.take() {
            Poll::Ready(val)
        } else {
            guard.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    })
    .await
}

pub struct PolkitAgentService {
    bridge: Arc<PolkitBridge>,
}

impl PolkitAgentService {
    pub fn new(bridge: Arc<PolkitBridge>) -> Self {
        Self { bridge }
    }
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitAgentService {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> zbus::fdo::Result<()> {
        let user = username_from_identities(&identities);
        info!(%action_id, %user, %message, "Polkit authentication requested");

        let waiter = CookieWaiter::default();
        self.bridge.insert_request(PendingPolkitRequest {
            action_id: action_id.clone(),
            message: message.clone(),
            user: user.clone(),
            cookie: cookie.clone(),
            waiter: waiter.clone(),
        });

        self.bridge
            .emit_prompt(&cookie, &user, &action_id, &message)
            .await;

        let approved = waiter.wait().await;
        self.bridge.resolve_and_remove(&cookie, approved);
        self.bridge.emit_dismissed(&cookie).await;

        if approved {
            Ok(())
        } else {
            Err(zbus::fdo::Error::AuthFailed(
                "Authentication canceled or dismissed".into(),
            ))
        }
    }

    async fn cancel_authentication(&self, cookie: String) -> zbus::fdo::Result<()> {
        info!(%cookie, "Polkit authentication canceled");
        self.bridge.resolve_and_remove(&cookie, false);
        self.bridge.emit_dismissed(&cookie).await;
        Ok(())
    }
}

fn username_for_uid(target_uid: u32) -> Option<String> {
    let raw = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in raw.lines() {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _pw = parts.next()?;
        let uid = parts.next()?.parse::<u32>().ok()?;
        if uid == target_uid && !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

pub fn username_from_identities(identities: &[(String, HashMap<String, OwnedValue>)]) -> String {
    for (kind, props) in identities {
        if kind == "unix-user" {
            if let Some(val) = props.get("uid") {
                if let Ok(uid) = u32::try_from(val.clone()) {
                    if let Some(name) = username_for_uid(uid) {
                        return name;
                    }
                }
            }
        }
    }
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "root".into())
}

/// Builds the PolicyKit `Subject` tuple for the current session or process.
pub fn build_polkit_subject() -> (String, HashMap<String, OwnedValue>) {
    let mut details: HashMap<String, OwnedValue> = HashMap::new();
    if let Ok(sid) = std::env::var("XDG_SESSION_ID") {
        if !sid.trim().is_empty() {
            if let Ok(val) = OwnedValue::try_from(Value::from(sid)) {
                details.insert("session-id".into(), val);
                return ("unix-session".into(), details);
            }
        }
    }
    let pid = std::process::id();
    if let Ok(val) = OwnedValue::try_from(Value::from(pid)) {
        details.insert("pid".into(), val);
    }
    if let Ok(val) = OwnedValue::try_from(Value::from(0u64)) {
        details.insert("start-time".into(), val);
    }
    ("unix-process".into(), details)
}

pub const POLKIT_HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";

/// Drives the line-based `polkit-agent-helper-1` PAM conversation over any bidirectional stream
/// (either the polkit 127+ Unix socket or legacy SUID helper stdin/stdout pipes).
fn drive_polkit_helper_conversation<R: Read, W: Write>(
    reader: R,
    mut writer: W,
    user_line: Option<&str>,
    cookie: &str,
    password: &str,
) -> (bool, bool) {
    if let Some(user) = user_line {
        if writeln!(writer, "{user}").is_err() {
            return (false, false);
        }
    }
    if writeln!(writer, "{cookie}").is_err() || writer.flush().is_err() {
        return (false, false);
    }

    let mut saw_success = false;
    let mut sent_password = false;
    let buf = BufReader::new(reader);
    for line in buf.lines().map_while(Result::ok) {
        if !sent_password
            && (line.starts_with("PAM_PROMPT_ECHO_OFF") || line.starts_with("PAM_PROMPT_ECHO_ON"))
        {
            if writeln!(writer, "{password}").is_err() || writer.flush().is_err() {
                return (false, sent_password);
            }
            sent_password = true;
        } else if line.starts_with("SUCCESS") {
            saw_success = true;
            break;
        } else if line.starts_with("FAILURE") {
            saw_success = false;
            break;
        }
    }
    (saw_success, sent_password)
}

/// Connects to a socket-activated polkit agent helper (polkit >= 127) and completes authentication.
fn authenticate_via_socket(socket_path: &Path, user: &str, cookie: &str, password: &str) -> Result<bool, std::io::Error> {
    let stream = UnixStream::connect(socket_path)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    let reader = stream.try_clone()?;
    let (saw_success, _sent_password) =
        drive_polkit_helper_conversation(reader, stream, Some(user), cookie, password);
    Ok(saw_success)
}

/// Verifies a PolicyKit authentication cookie via systemd socket-activated
/// `/run/polkit/agent-helper.socket` (polkit >= 127) with fallback to legacy setuid `polkit-agent-helper-1`.
pub fn authenticate_with_polkit_helper(user: &str, cookie: &str, password: &str) -> bool {
    let sock = Path::new(POLKIT_HELPER_SOCKET);
    if sock.exists() {
        match authenticate_via_socket(sock, user, cookie, password) {
            Ok(ok) => return ok,
            Err(err) => {
                warn!(?err, path = POLKIT_HELPER_SOCKET, "Polkit socket helper failed; falling back to helper binary");
            }
        }
    }

    let helper = [
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-agent-helper-1",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists());
    let Some(bin) = helper else {
        return false;
    };
    let Ok(mut child) = Command::new(bin)
        .arg(user)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return false;
    };
    let (saw_success, sent_password) =
        drive_polkit_helper_conversation(stdout, stdin, None, cookie, password);
    child
        .wait()
        .map(|s| s.success() && (saw_success || !sent_password))
        .unwrap_or(false)
}

/// Spawns the Polkit authentication agent on the system bus (enabled by default unless `RAGE_POLKIT_AGENT=0`).
pub fn spawn_polkit_agent(bridge: Arc<PolkitBridge>) {
    if std::env::var("RAGE_POLKIT_AGENT").as_deref() == Ok("0") {
        return;
    }
    std::thread::spawn(move || {
        let () = futures_lite::future::block_on(async move {
            let Ok(builder) = Builder::system() else {
                warn!("System D-Bus unavailable; skipping Polkit agent registration");
                return;
            };
            let Ok(builder) =
                builder.serve_at(POLKIT_AGENT_PATH, PolkitAgentService::new(bridge))
            else {
                return;
            };
            let Ok(conn) = builder.build().await else {
                warn!("Could not connect to system bus for Polkit agent");
                return;
            };

            let subject = build_polkit_subject();
            let locale = std::env::var("LANG").unwrap_or_else(|_| "en_US.UTF-8".into());
            match conn
                .call_method(
                    Some("org.freedesktop.PolicyKit1"),
                    "/org/freedesktop/PolicyKit1/Authority",
                    Some("org.freedesktop.PolicyKit1.Authority"),
                    "RegisterAuthenticationAgent",
                    &(subject, locale, POLKIT_AGENT_PATH),
                )
                .await
            {
                Ok(_) => info!(path = POLKIT_AGENT_PATH, "Registered RageOS Polkit authentication agent"),
                Err(err) => {
                    warn!(?err, "Polkit agent registration skipped (nested/no authority)");
                    return;
                }
            }

            loop {
                async_io::Timer::after(std::time::Duration::from_secs(60)).await;
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_polkit_subject() {
        let (kind, details) = build_polkit_subject();
        assert!(kind == "unix-session" || kind == "unix-process");
        assert!(!details.is_empty());
    }

    #[test]
    fn polkit_bridge_tracks_and_resolves_waiter() {
        let bridge = PolkitBridge::default();
        let waiter = CookieWaiter::default();
        bridge.insert_request(PendingPolkitRequest {
            action_id: "org.rageos.pkexec".into(),
            message: "Authentication required".into(),
            user: "tester".into(),
            cookie: "cookie-123".into(),
            waiter: waiter.clone(),
        });

        assert_eq!(bridge.first_pending().unwrap().user, "tester");
        assert!(bridge.resolve_and_remove("cookie-123", true));
        assert!(bridge.first_pending().is_none());
        let approved = futures_lite::future::block_on(waiter.wait());
        assert!(approved);
    }

    #[test]
    fn socket_helper_protocol_sends_user_cookie_and_password_in_order() {
        use std::os::unix::net::UnixListener;

        let sock_path = std::env::temp_dir().join(format!(
            "rageos-polkit-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind mock polkit socket");
        let server_handle = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut user = String::new();
            let mut cookie = String::new();
            reader.read_line(&mut user).expect("read user");
            reader.read_line(&mut cookie).expect("read cookie");
            assert_eq!(user.trim(), "alice");
            assert_eq!(cookie.trim(), "cookie-xyz");
            writeln!(conn, "PAM_PROMPT_ECHO_OFF Password: ").expect("write prompt");
            conn.flush().expect("flush");
            let mut pw = String::new();
            reader.read_line(&mut pw).expect("read password");
            if pw.trim() == "secret-pass" {
                writeln!(conn, "SUCCESS").expect("write success");
            } else {
                writeln!(conn, "FAILURE").expect("write failure");
            }
            conn.flush().expect("flush");
        });

        let ok = authenticate_via_socket(&sock_path, "alice", "cookie-xyz", "secret-pass")
            .expect("socket auth");
        server_handle.join().expect("server thread");
        let _ = std::fs::remove_file(&sock_path);
        assert!(ok);
    }
}
