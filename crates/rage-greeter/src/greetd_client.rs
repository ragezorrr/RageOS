//! Pure-Rust IPC codec and client for the `greetd` display manager socket (`$GREETD_SOCK`).

use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GreetdRequest {
    CreateSession { username: String },
    PostAuthMessageResponse { response: Option<String> },
    StartSession { cmd: Vec<String>, env: Vec<String> },
    CancelSession,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMessageType {
    Visible,
    Secret,
    Info,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GreetdResponse {
    Success,
    Error {
        error_type: String,
        description: String,
    },
    AuthMessage {
        auth_message_type: AuthMessageType,
        auth_message: String,
    },
}

fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn json_str_array(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| format!("\"{}\"", escape_json(s)))
        .collect();
    format!("[{}]", parts.join(","))
}

pub fn encode_request(req: &GreetdRequest) -> String {
    match req {
        GreetdRequest::CreateSession { username } => format!(
            "{{\"type\":\"create_session\",\"username\":\"{}\"}}",
            escape_json(username)
        ),
        GreetdRequest::PostAuthMessageResponse { response } => match response {
            Some(r) => format!(
                "{{\"type\":\"post_auth_message_response\",\"response\":\"{}\"}}",
                escape_json(r)
            ),
            None => "{\"type\":\"post_auth_message_response\",\"response\":null}".into(),
        },
        GreetdRequest::StartSession { cmd, env } => format!(
            "{{\"type\":\"start_session\",\"cmd\":{},\"env\":{}}}",
            json_str_array(cmd),
            json_str_array(env)
        ),
        GreetdRequest::CancelSession => "{\"type\":\"cancel_session\"}".into(),
    }
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = json.find(&needle)? + needle.len();
    let rest = &json[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(esc) = chars.next() {
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
        } else if c == '"' {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

pub fn decode_response(json: &str) -> io::Result<GreetdResponse> {
    let msg_type = extract_json_string(json, "type").ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "Missing greetd response type")
    })?;

    match msg_type.as_str() {
        "success" => Ok(GreetdResponse::Success),
        "error" => Ok(GreetdResponse::Error {
            error_type: extract_json_string(json, "error_type").unwrap_or_else(|| "error".into()),
            description: extract_json_string(json, "description")
                .unwrap_or_else(|| "Authentication failed".into()),
        }),
        "auth_message" => {
            let kind = match extract_json_string(json, "auth_message_type").as_deref() {
                Some("visible") => AuthMessageType::Visible,
                Some("secret") => AuthMessageType::Secret,
                Some("info") => AuthMessageType::Info,
                _ => AuthMessageType::Error,
            };
            let text = extract_json_string(json, "auth_message").unwrap_or_default();
            Ok(GreetdResponse::AuthMessage {
                auth_message_type: kind,
                auth_message: text,
            })
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Unknown greetd response type: {other}"),
        )),
    }
}

pub struct GreetdClient {
    stream: UnixStream,
}

impl GreetdClient {
    pub fn connect_from_env() -> io::Result<Self> {
        let sock = std::env::var("GREETD_SOCK").map_err(|_| {
            io::Error::new(io::ErrorKind::NotFound, "GREETD_SOCK environment variable not set")
        })?;
        let stream = UnixStream::connect(sock)?;
        Ok(Self { stream })
    }

    pub fn request(&mut self, req: &GreetdRequest) -> io::Result<GreetdResponse> {
        let payload = encode_request(req);
        let len = (payload.len() as u32).to_le_bytes();
        self.stream.write_all(&len)?;
        self.stream.write_all(payload.as_bytes())?;
        self.stream.flush()?;

        let mut len_buf = [0u8; 4];
        self.stream.read_exact(&mut len_buf)?;
        let resp_len = u32::from_le_bytes(len_buf) as usize;
        let mut buf = vec![0u8; resp_len];
        self.stream.read_exact(&mut buf)?;
        let raw = String::from_utf8(buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        decode_response(&raw)
    }

    /// Executes full username/password login against `greetd` and starts the target command.
    pub fn login_password(
        &mut self,
        username: &str,
        password: &str,
        session_cmd: &[String],
    ) -> io::Result<Result<(), String>> {
        let mut resp = self.request(&GreetdRequest::CreateSession {
            username: username.to_string(),
        })?;

        loop {
            match resp {
                GreetdResponse::Success => {
                    let start = self.request(&GreetdRequest::StartSession {
                        cmd: session_cmd.to_vec(),
                        env: vec![],
                    })?;
                    return match start {
                        GreetdResponse::Success => Ok(Ok(())),
                        GreetdResponse::Error { description, .. } => Ok(Err(description)),
                        GreetdResponse::AuthMessage { auth_message, .. } => Ok(Err(auth_message)),
                    };
                }
                GreetdResponse::AuthMessage {
                    auth_message_type,
                    auth_message,
                } => {
                    let reply = match auth_message_type {
                        AuthMessageType::Secret | AuthMessageType::Visible => {
                            Some(password.to_string())
                        }
                        AuthMessageType::Info | AuthMessageType::Error => {
                            if auth_message_type == AuthMessageType::Error {
                                let _ = self.request(&GreetdRequest::CancelSession);
                                return Ok(Err(auth_message));
                            }
                            None
                        }
                    };
                    resp = self.request(&GreetdRequest::PostAuthMessageResponse { response: reply })?;
                }
                GreetdResponse::Error { description, .. } => {
                    let _ = self.request(&GreetdRequest::CancelSession);
                    return Ok(Err(description));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_greetd_messages() {
        let req = encode_request(&GreetdRequest::StartSession {
            cmd: vec!["rage-session".into()],
            env: vec!["XDG_SESSION_TYPE=wayland".into()],
        });
        assert!(req.contains("\"type\":\"start_session\""));
        assert!(req.contains("\"rage-session\""));

        let parsed = decode_response(
            r#"{"type":"auth_message","auth_message_type":"secret","auth_message":"Password:"}"#,
        )
        .expect("decode auth_message");
        assert_eq!(
            parsed,
            GreetdResponse::AuthMessage {
                auth_message_type: AuthMessageType::Secret,
                auth_message: "Password:".into(),
            }
        );
    }
}
