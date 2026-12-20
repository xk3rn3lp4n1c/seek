//! Daemon NDJSON IPC protocol (architecture §8).
//!
//! One request line then one response line per connection on the Unix socket:
//!
//! ```json
//! {"cmd":"ping"}
//! {"cmd":"status"}
//! {"cmd":"shutdown"}
//! {"cmd":"flush","root":null}
//! {"cmd":"flush","root":"3f9c2a1b7d4e5f60"}
//! {"cmd":"reload"}
//! ```
//!
//! Responses: `{"ok":true,"result":{...}}` or
//! `{"ok":false,"error":{"code":"busy|bad_request|internal","message":"..."}}`.
//! Request lines are limited to [`MAX_LINE_BYTES`] (64 KiB).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum accepted request line length in bytes (architecture §8).
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// Request sent by a client (`daemon status`, `stop`, `flush`, `reload`, ...).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Ping,
    Status,
    Shutdown,
    Flush {
        #[serde(default)]
        root: Option<String>,
    },
    Reload,
}

impl Request {
    /// Encode as one NDJSON line (including the trailing newline).
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        line.push('\n');
        line
    }
}

/// Error codes carried in [`ErrorPayload`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Busy,
    BadRequest,
    Internal,
}

/// Error body of an unsuccessful response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
}

impl ErrorPayload {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn busy(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Busy, message)
    }
}

/// Response line: exactly one of `result` or `error` is present.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
}

impl Response {
    /// Successful response carrying a serializable result payload.
    pub fn ok<T: Serialize>(result: T) -> Self {
        let value = serde_json::to_value(result).unwrap_or(Value::Null);
        Self {
            ok: true,
            result: Some(value),
            error: None,
        }
    }

    /// Error response.
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(ErrorPayload::new(code, message)),
        }
    }

    /// Error response from a ready [`ErrorPayload`].
    pub fn from_error(payload: ErrorPayload) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(payload),
        }
    }

    /// Encode as one NDJSON line (including the trailing newline).
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string());
        line.push('\n');
        line
    }

    /// Deserialize the `result` payload into a typed value.
    pub fn result_as<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        if !self.ok {
            let message = self
                .error
                .as_ref()
                .map(|err| format!("{:?}: {}", err.code, err.message))
                .unwrap_or_else(|| "daemon returned an error".to_string());
            return Err(message);
        }
        let value = self
            .result
            .clone()
            .ok_or_else(|| "daemon response has no result".to_string())?;
        serde_json::from_value(value).map_err(|err| format!("invalid daemon result: {err}"))
    }
}

/// `ping` result payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingResult {
    pub pong: bool,
    pub pid: u32,
    pub version: String,
}

/// `shutdown` result payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownResult {
    pub stopping: bool,
    pub pid: u32,
}

/// `reload` result payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadResult {
    pub roots: usize,
}

/// `flush` result payload (`root_id`/`generation` are null for a flush-all).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlushResult {
    pub root_id: Option<String>,
    pub generation: Option<u64>,
    pub applied: u64,
    pub duration_ms: u64,
}

/// Per-root status in the `status` payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootStatus {
    pub root_id: String,
    pub path: String,
    pub name: String,
    pub state: String,
    pub generation: Option<u64>,
    pub pending: u64,
    pub last_event_unix_ms: Option<u64>,
    pub last_flush_unix_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// `status.result` (`StatusPayload`, also `daemon status --json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPayload {
    pub pid: u32,
    pub version: String,
    pub started_at_unix_ms: u64,
    pub uptime_ms: u64,
    pub socket: String,
    pub idle_timeout_secs: u64,
    pub roots: Vec<RootStatus>,
    pub pending_total: u64,
}

/// `daemon/state.json` heartbeat document (architecture §8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFile {
    pub pid: u32,
    pub version: String,
    pub updated_at_unix_ms: u64,
    pub roots: Vec<StateRoot>,
}

/// Per-root entry of [`StateFile`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateRoot {
    pub root_id: String,
    pub path: String,
    pub state: String,
    pub generation: Option<u64>,
    pub pending: u64,
    pub last_flush_unix_ms: Option<u64>,
    pub last_error: Option<String>,
}

/// Parse one request line (raw bytes, without requiring the trailing newline).
///
/// Returns a human-readable error message for malformed, empty, oversized or
/// unknown requests; the caller turns it into a `bad_request` response.
pub fn parse_request_line(line: &[u8]) -> Result<Request, String> {
    if line.len() > MAX_LINE_BYTES {
        return Err(format!(
            "request line exceeds {MAX_LINE_BYTES} bytes ({} bytes)",
            line.len()
        ));
    }
    let line = strip_line_ending(line);
    if line.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Err("empty request".to_string());
    }
    let text = std::str::from_utf8(line).map_err(|_| "request is not valid UTF-8".to_string())?;
    serde_json::from_str::<Request>(text).map_err(|err| format!("invalid request: {err}"))
}

/// Validate and parse one response line.
pub fn parse_response_line(line: &[u8]) -> Result<Response, String> {
    let line = strip_line_ending(line);
    if line.is_empty() {
        return Err("empty response".to_string());
    }
    let response: Response =
        serde_json::from_slice(line).map_err(|err| format!("invalid daemon response: {err}"))?;
    if response.ok && response.result.is_none() {
        return Err("daemon response is missing result".to_string());
    }
    if !response.ok && response.error.is_none() {
        return Err("daemon response is missing error".to_string());
    }
    Ok(response)
}

fn strip_line_ending(mut line: &[u8]) -> &[u8] {
    if line.ends_with(b"\n") {
        line = &line[..line.len() - 1];
    }
    if line.ends_with(b"\r") {
        line = &line[..line.len() - 1];
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trips_every_command() {
        let requests = [
            (Request::Ping, "{\"cmd\":\"ping\"}"),
            (Request::Status, "{\"cmd\":\"status\"}"),
            (Request::Shutdown, "{\"cmd\":\"shutdown\"}"),
            (
                Request::Flush { root: None },
                "{\"cmd\":\"flush\",\"root\":null}",
            ),
            (
                Request::Flush {
                    root: Some("3f9c2a1b7d4e5f60".to_string()),
                },
                "{\"cmd\":\"flush\",\"root\":\"3f9c2a1b7d4e5f60\"}",
            ),
            (Request::Reload, "{\"cmd\":\"reload\"}"),
        ];
        for (request, line) in requests {
            assert_eq!(request.to_line(), format!("{line}\n"));
            let parsed = parse_request_line(line.as_bytes()).unwrap();
            assert_eq!(parsed, request);
        }
    }

    #[test]
    fn flush_root_defaults_to_none() {
        let parsed = parse_request_line(br#"{"cmd":"flush"}"#).unwrap();
        assert_eq!(parsed, Request::Flush { root: None });
    }

    #[test]
    fn malformed_requests_are_rejected_without_panicking() {
        for bad in [
            &b""[..],
            b"   ",
            b"not json",
            br#"{"cmd":"bogus"}"#,
            br#"{"cmd":"flush","root":123}"#,
            br#"{"cmd":"flush","root":true}"#,
            br#"{}"#,
            br#"[]"#,
            b"\xff\xfe",
        ] {
            assert!(parse_request_line(bad).is_err(), "{bad:?} should fail");
        }
        let long = vec![b'a'; MAX_LINE_BYTES + 1];
        let err = parse_request_line(&long).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn response_shapes_match_protocol() {
        let ok = Response::ok(PingResult {
            pong: true,
            pid: 7,
            version: "0.1.0".to_string(),
        });
        let line = ok.to_line();
        assert_eq!(
            line,
            "{\"ok\":true,\"result\":{\"pid\":7,\"pong\":true,\"version\":\"0.1.0\"}}\n"
        );
        assert_eq!(parse_response_line(line.as_bytes()).unwrap(), ok);

        let err = Response::error(ErrorCode::BadRequest, "nope");
        let line = err.to_line();
        assert_eq!(
            line,
            "{\"ok\":false,\"error\":{\"code\":\"bad_request\",\"message\":\"nope\"}}\n"
        );
        assert_eq!(parse_response_line(line.as_bytes()).unwrap(), err);
        assert!(parse_response_line(b"{}\n").is_err());
        assert!(parse_response_line(b"{\"ok\":true}\n").is_err());
        assert!(parse_response_line(b"{\"ok\":false}\n").is_err());
    }

    #[test]
    fn status_payload_schema_field_order() {
        let payload = StatusPayload {
            pid: 1234,
            version: "0.1.0".to_string(),
            started_at_unix_ms: 1,
            uptime_ms: 2,
            socket: "/tmp/seek.sock".to_string(),
            idle_timeout_secs: 1800,
            roots: vec![RootStatus {
                root_id: "3f9c2a1b7d4e5f60".to_string(),
                path: "/tmp/proj".to_string(),
                name: "proj".to_string(),
                state: "watching".to_string(),
                generation: Some(7),
                pending: 0,
                last_event_unix_ms: Some(10),
                last_flush_unix_ms: Some(11),
                last_error: None,
            }],
            pending_total: 0,
        };
        let line = serde_json::to_string(&payload).unwrap();
        let expected = "{\"pid\":1234,\"version\":\"0.1.0\",\"started_at_unix_ms\":1,\"uptime_ms\":2,\"socket\":\"/tmp/seek.sock\",\"idle_timeout_secs\":1800,\"roots\":[{\"root_id\":\"3f9c2a1b7d4e5f60\",\"path\":\"/tmp/proj\",\"name\":\"proj\",\"state\":\"watching\",\"generation\":7,\"pending\":0,\"last_event_unix_ms\":10,\"last_flush_unix_ms\":11,\"last_error\":null}],\"pending_total\":0}";
        assert_eq!(line, expected);
        let parsed: StatusPayload = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed, payload);
    }
}
