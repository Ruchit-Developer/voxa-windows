//! Transport-independent HTTP/1.1 parsing, formatting and local access controls.

use super::{IntegrationError, MAX_BODY_BYTES, MAX_HEADER_BYTES};
#[cfg(unix)]
use std::io;
use std::{
    fmt,
    io::{BufRead, BufReader, Read},
    net::SocketAddr,
};

const MAX_HEADERS: usize = 32;

/// Local access policy for the HTTP integration surface.
///
/// `Debug` output redacts any configured bearer token.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessPolicy {
    bearer_token: Option<String>,
    enforce_local_host: bool,
}

impl AccessPolicy {
    /// Policy matching the legacy private Unix socket (`~/.voxa/api.sock`, mode `0600`):
    /// no bearer token required, and `Host` (when sent) must be local.
    pub fn unix_socket() -> Self {
        Self {
            bearer_token: None,
            enforce_local_host: true,
        }
    }

    /// Policy for local loopback listeners requiring a static bearer token.
    pub fn loopback_with_token(token: impl Into<String>) -> Self {
        Self {
            bearer_token: Some(token.into()),
            enforce_local_host: true,
        }
    }

    /// Returns true if bearer-token authentication is enabled.
    pub fn requires_token(&self) -> bool {
        self.bearer_token.is_some()
    }

    /// Validate HTTP request headers against this local access policy.
    pub fn authorize(&self, request: &HttpRequest) -> Result<(), IntegrationError> {
        if self.enforce_local_host
            && let Some(host) = request.header("Host")
            && !is_local_host_header(host)
        {
            return Err(IntegrationError::NonLoopbackAddress);
        }
        if let Some(expected) = &self.bearer_token {
            let Some(auth) = request.header("Authorization") else {
                return Err(IntegrationError::Unauthorized);
            };
            let Some(provided) = auth
                .strip_prefix("Bearer ")
                .or_else(|| auth.strip_prefix("bearer "))
            else {
                return Err(IntegrationError::Unauthorized);
            };
            if !constant_time_eq(expected.as_bytes(), provided.as_bytes()) {
                return Err(IntegrationError::Unauthorized);
            }
        }
        Ok(())
    }
}

impl Default for AccessPolicy {
    fn default() -> Self {
        Self::unix_socket()
    }
}

impl fmt::Debug for AccessPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessPolicy")
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("enforce_local_host", &self.enforce_local_host)
            .finish()
    }
}

/// Reject any non-loopback bind address for local TCP listeners.
pub fn validate_loopback_addr(addr: SocketAddr) -> Result<(), IntegrationError> {
    if addr.ip().is_loopback() {
        Ok(())
    } else {
        Err(IntegrationError::NonLoopbackAddress)
    }
}

fn is_local_host_header(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, port_part)) if port_part.is_empty() || port_part.starts_with(':') => ipv6,
            _ => return false,
        }
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    host_only.eq_ignore_ascii_case("localhost") || host_only == "127.0.0.1" || host_only == "::1"
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Parsed HTTP/1.1 request. `Debug` output redacts headers and body.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("headers", &"<redacted>")
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

/// Serialized JSON HTTP/1.1 response. `Debug` output redacts body text.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status_code: u16,
    pub reason: &'static str,
    pub body: String,
}

impl HttpResponse {
    pub fn ok(body: String) -> Self {
        Self {
            status_code: 200,
            reason: "OK",
            body,
        }
    }

    pub fn error(status_code: u16, reason: &'static str, message: &str) -> Self {
        let escaped = super::json::JsonValue::object(vec![(
            "error",
            super::json::JsonValue::String(message.to_owned()),
        )])
        .to_json_string();
        Self {
            status_code,
            reason,
            body: escaped,
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            self.status_code,
            self.reason,
            self.body.len(),
            self.body
        )
        .into_bytes()
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpResponse")
            .field("status_code", &self.status_code)
            .field("reason", &self.reason)
            .field("body", &"<redacted>")
            .finish()
    }
}

/// Read and validate one HTTP/1.1 request from `stream`.
pub fn read_http_request(
    stream: &mut impl Read,
    max_body_bytes: usize,
) -> Result<HttpRequest, IntegrationError> {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEADER_BYTES {
            return Err(IntegrationError::InvalidInput("Invalid headers"));
        }
        let remaining = (MAX_HEADER_BYTES - head.len()) as u64;
        let read = reader
            .by_ref()
            .take(remaining)
            .read_until(b'\n', &mut head)
            .map_err(|_| IntegrationError::InvalidInput("Invalid headers"))?;
        if read == 0 {
            return Err(IntegrationError::InvalidInput("Invalid headers"));
        }
    }
    let head_str = std::str::from_utf8(&head)
        .map_err(|_| IntegrationError::InvalidInput("Invalid headers"))?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or(IntegrationError::InvalidInput("Incomplete request"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(IntegrationError::InvalidInput("Incomplete request"))?;
    let path = parts
        .next()
        .ok_or(IntegrationError::InvalidInput("Incomplete request"))?;
    let version = parts
        .next()
        .ok_or(IntegrationError::InvalidInput("Incomplete request"))?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return Err(IntegrationError::InvalidInput("Incomplete request"));
    }

    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(IntegrationError::InvalidInput("Invalid headers"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(IntegrationError::InvalidInput("Invalid headers"));
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            return Err(IntegrationError::InvalidInput("Invalid headers"));
        }
        if name.eq_ignore_ascii_case("Transfer-Encoding") {
            return Err(IntegrationError::InvalidInput("Use Content-Length"));
        }
        if name.eq_ignore_ascii_case("Content-Length") {
            if content_length.is_some() {
                return Err(IntegrationError::InvalidInput("Ambiguous length"));
            }
            let parsed = value
                .parse::<usize>()
                .map_err(|_| IntegrationError::InvalidInput("Invalid Content-Length"))?;
            content_length = Some(parsed);
        }
        headers.push((name.to_owned(), value.to_owned()));
    }

    let limit = max_body_bytes.min(MAX_BODY_BYTES);
    let body = if method == "GET" {
        if let Some(len) = content_length {
            if len > limit {
                return Err(IntegrationError::PayloadTooLarge);
            }
            let mut buf = vec![0u8; len];
            reader
                .read_exact(&mut buf)
                .map_err(|_| IntegrationError::InvalidInput("Incomplete request"))?;
            buf
        } else {
            Vec::new()
        }
    } else if method == "POST" {
        let len =
            content_length.ok_or(IntegrationError::InvalidInput("Content-Length required"))?;
        if len > limit {
            return Err(IntegrationError::PayloadTooLarge);
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|_| IntegrationError::InvalidInput("Incomplete request"))?;
        buf
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body,
    })
}

/// Bind a private `0600` Unix domain socket inside a `0700` directory,
/// matching the legacy `~/.voxa/api.sock` local access controls.
#[cfg(unix)]
pub fn bind_private_unix_socket(
    dir: &std::path::Path,
    socket_name: &str,
) -> io::Result<(std::os::unix::net::UnixListener, std::path::PathBuf)> {
    use std::fs;
    use std::os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    };

    if !dir.exists() {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || (meta.mode() & 0o077 != 0) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Use a private directory (0700)",
        ));
    }
    let socket = dir.join(socket_name);
    if let Ok(existing) = socket.symlink_metadata() {
        if !existing.file_type().is_socket()
            || !UnixStream::connect(&socket)
                .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
        {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "Socket path already in use",
            ));
        }
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    Ok((listener, socket))
}
