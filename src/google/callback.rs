//! One-shot loopback callback listener for the Google Desktop OAuth flow.
//!
//! The listener binds only `127.0.0.1` on an ephemeral port. It accepts one
//! well-formed HTTP/1.x GET request with the exact Host, path and query
//! parameters. Every connection has a short absolute read budget and the whole
//! wait has a deadline and a cancellation flag, so a slow or silent local
//! client cannot hold the flow.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use url::form_urlencoded;

/// Only this path is a valid OAuth callback.
pub(super) const CALLBACK_PATH: &str = "/callback";
const MAX_CALLBACK_HEADER_BYTES: usize = 16 * 1024;
const MAX_CALLBACK_HEADERS: usize = 32;
const ACCEPT_POLL: Duration = Duration::from_millis(5);
const READ_POLL: Duration = Duration::from_millis(2);
const CONNECTION_READ_BUDGET: Duration = Duration::from_millis(250);
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_millis(250);

const SUCCESS_PAGE: &str = "Google sign-in complete. You can close this window.";
const DENIED_PAGE: &str = "Google sign-in was not completed. You can close this window.";
const BAD_REQUEST_PAGE: &str = "Google sign-in could not be completed.";

/// Cancellation flag for one pending Google login. Clone the handle and call
/// `cancel` from the window/thread that owns the login command.
#[derive(Clone, Default)]
pub struct GoogleLoginCancel {
    cancelled: Arc<AtomicBool>,
}

impl GoogleLoginCancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl fmt::Debug for GoogleLoginCancel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleLoginCancel")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Why a callback request was refused. Contains no request values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackProblem {
    IncompleteRequest,
    UnexpectedBody,
    MalformedRequest,
    UnsupportedMethod,
    UnsupportedVersion,
    PathMismatch,
    MissingHost,
    HostMismatch,
    DuplicateHost,
    TooManyHeaders,
    HeaderTooLarge,
    InvalidHeader,
    UnsupportedHeader,
    MissingQuery,
    DuplicateParameter,
    UnknownParameter,
    InvalidIssuer,
    MissingState,
    MissingCode,
    ParameterConflict,
}

impl fmt::Display for CallbackProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::IncompleteRequest => "incomplete callback request",
            Self::UnexpectedBody => "callback request has an unexpected body",
            Self::MalformedRequest => "malformed callback request",
            Self::UnsupportedMethod => "callback must use GET",
            Self::UnsupportedVersion => "callback must use HTTP/1.x",
            Self::PathMismatch => "callback path does not match /callback",
            Self::MissingHost => "callback has no Host header",
            Self::HostMismatch => "callback Host does not match the bound loopback port",
            Self::DuplicateHost => "callback has more than one Host header",
            Self::TooManyHeaders => "callback has too many headers",
            Self::HeaderTooLarge => "callback headers exceed the bound",
            Self::InvalidHeader => "callback has a malformed header",
            Self::UnsupportedHeader => "callback uses an unsupported header",
            Self::MissingQuery => "callback has no query string",
            Self::DuplicateParameter => "callback repeats a query parameter",
            Self::UnknownParameter => "callback has an unexpected query parameter",
            Self::InvalidIssuer => "callback issuer is not Google",
            Self::MissingState => "callback has no state",
            Self::MissingCode => "callback has no authorization code",
            Self::ParameterConflict => "callback has conflicting OAuth parameters",
        })
    }
}

impl std::error::Error for CallbackProblem {}

/// Application-level callback outcome parsed from a valid request line.
pub(super) enum CallbackKind {
    Code(String),
    Denied(String),
}

pub(super) struct CallbackMessage {
    pub(super) state: String,
    pub(super) kind: CallbackKind,
}

impl fmt::Debug for CallbackMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CallbackMessage")
            .field("state", &"<redacted>")
            .field(
                "kind",
                &match self.kind {
                    CallbackKind::Code(_) => "Code",
                    CallbackKind::Denied(_) => "Denied",
                },
            )
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CallbackError {
    TimedOut,
    Cancelled,
    StateMismatch,
    Denied,
    BadRequest(CallbackProblem),
    Io,
}

/// A bound loopback listener for exactly one callback.
pub(super) struct CallbackServer {
    listener: TcpListener,
    port: u16,
    redirect_uri: String,
}

impl CallbackServer {
    pub(super) fn bind() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        Ok(Self {
            listener,
            port,
            redirect_uri,
        })
    }

    pub(super) fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    #[cfg(test)]
    pub(super) fn port(&self) -> u16 {
        self.port
    }

    /// Wait for the one valid callback until `timeout` expires or `cancel` is
    /// set. The listener is dropped and closed on every return path.
    pub(super) fn wait(
        self,
        expected_state: &str,
        cancel: &GoogleLoginCancel,
        timeout: Duration,
    ) -> Result<String, CallbackError> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.is_cancelled() {
                return Err(CallbackError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(CallbackError::TimedOut);
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    match read_http_request(&mut stream, cancel, deadline) {
                        ReadOutcome::Complete(bytes) => {
                            let message = match parse_callback_request(&bytes, self.port) {
                                Ok(message) => message,
                                Err(problem) => {
                                    respond(&mut stream, "400 Bad Request", BAD_REQUEST_PAGE);
                                    return Err(CallbackError::BadRequest(problem));
                                }
                            };
                            if !constant_time_eq(expected_state.as_bytes(), message.state.as_bytes()) {
                                respond(&mut stream, "400 Bad Request", BAD_REQUEST_PAGE);
                                return Err(CallbackError::StateMismatch);
                            }
                            match message.kind {
                                CallbackKind::Code(code) => {
                                    respond(&mut stream, "200 OK", SUCCESS_PAGE);
                                    return Ok(code);
                                }
                                CallbackKind::Denied(_) => {
                                    respond(&mut stream, "200 OK", DENIED_PAGE);
                                    return Err(CallbackError::Denied);
                                }
                            }
                        }
                        ReadOutcome::Closed | ReadOutcome::Slow => continue,
                        ReadOutcome::Deadline => return Err(CallbackError::TimedOut),
                        ReadOutcome::Cancelled => return Err(CallbackError::Cancelled),
                        ReadOutcome::TooLarge => {
                            respond(&mut stream, "400 Bad Request", BAD_REQUEST_PAGE);
                            return Err(CallbackError::BadRequest(CallbackProblem::HeaderTooLarge));
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(CallbackError::TimedOut);
                    }
                    std::thread::sleep(ACCEPT_POLL.min(deadline.saturating_duration_since(now)));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(CallbackError::Io),
            }
        }
    }
}

enum ReadOutcome {
    Complete(Vec<u8>),
    Closed,
    Slow,
    Deadline,
    Cancelled,
    TooLarge,
}

/// Non-blocking bounded read of one HTTP request header block. A connection
/// that never completes its headers gets only `CONNECTION_READ_BUDGET`; the
/// caller then drops it and keeps accepting other loopback connections.
fn read_http_request(
    stream: &mut TcpStream,
    cancel: &GoogleLoginCancel,
    overall_deadline: Instant,
) -> ReadOutcome {
    let connection_deadline = overall_deadline.min(Instant::now() + CONNECTION_READ_BUDGET);
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if cancel.is_cancelled() {
            return ReadOutcome::Cancelled;
        }
        let now = Instant::now();
        if now >= overall_deadline {
            return ReadOutcome::Deadline;
        }
        if now >= connection_deadline {
            return ReadOutcome::Slow;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return ReadOutcome::Closed,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_CALLBACK_HEADER_BYTES {
                    return ReadOutcome::TooLarge;
                }
                if find_header_end(&buffer).is_some() {
                    return ReadOutcome::Complete(buffer);
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::Interrupted =>
            {
                std::thread::sleep(READ_POLL);
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => return ReadOutcome::Slow,
            Err(_) => return ReadOutcome::Closed,
        }
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

/// Parse and strictly validate the complete request header block.
pub(super) fn parse_callback_request(
    raw: &[u8],
    port: u16,
) -> Result<CallbackMessage, CallbackProblem> {
    let end = find_header_end(raw).ok_or(CallbackProblem::IncompleteRequest)?;
    if end + 4 != raw.len() {
        return Err(CallbackProblem::UnexpectedBody);
    }
    let header_text =
        std::str::from_utf8(&raw[..end]).map_err(|_| CallbackProblem::MalformedRequest)?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or(CallbackProblem::MalformedRequest)?;
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or_default();
    if parts.next().is_some() {
        return Err(CallbackProblem::MalformedRequest);
    }
    if method != "GET" {
        return Err(CallbackProblem::UnsupportedMethod);
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(CallbackProblem::UnsupportedVersion);
    }
    if target.is_empty()
        || !target
            .bytes()
            .all(|byte| byte > 0x20 && byte < 0x7f && byte != b'#')
    {
        return Err(CallbackProblem::MalformedRequest);
    }

    let (path, query) = target
        .split_once('?')
        .ok_or(CallbackProblem::MissingQuery)?;
    if path != CALLBACK_PATH {
        return Err(CallbackProblem::PathMismatch);
    }

    let mut host: Option<&str> = None;
    let mut header_count = 0usize;
    for line in lines {
        header_count += 1;
        if header_count > MAX_CALLBACK_HEADERS {
            return Err(CallbackProblem::TooManyHeaders);
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(CallbackProblem::InvalidHeader);
        }
        let (name, value) = line.split_once(':').ok_or(CallbackProblem::InvalidHeader)?;
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(CallbackProblem::InvalidHeader);
        }
        let value = value.trim_matches(|character| character == ' ' || character == '\t');
        if value
            .bytes()
            .any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f)
        {
            return Err(CallbackProblem::InvalidHeader);
        }
        if name.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() {
                return Err(CallbackProblem::DuplicateHost);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(CallbackProblem::UnsupportedHeader);
        } else if name.eq_ignore_ascii_case("content-length") && value != "0" {
            return Err(CallbackProblem::UnexpectedBody);
        }
    }

    let host = host.ok_or(CallbackProblem::MissingHost)?;
    let expected_host = format!("127.0.0.1:{port}");
    if host != expected_host {
        return Err(CallbackProblem::HostMismatch);
    }

    let mut parameters = std::collections::BTreeMap::new();
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        let allowed = matches!(
            name.as_ref(),
            "state"
                | "code"
                | "error"
                | "error_description"
                | "error_uri"
                | "scope"
                | "authuser"
                | "prompt"
                | "hd"
                | "iss"
        );
        if !allowed {
            return Err(CallbackProblem::UnknownParameter);
        }
        if parameters
            .insert(name.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(CallbackProblem::DuplicateParameter);
        }
    }

    if let Some(issuer) = parameters.get("iss") {
        if issuer != "https://accounts.google.com" {
            return Err(CallbackProblem::InvalidIssuer);
        }
    }

    let state = parameters
        .remove("state")
        .filter(|value| safe_value(value))
        .ok_or(CallbackProblem::MissingState)?;
    let code = parameters.remove("code");
    let error = parameters.remove("error");
    let kind = match (code, error) {
        (Some(code), None) => {
            if !safe_value(&code) {
                return Err(CallbackProblem::MissingCode);
            }
            if parameters.contains_key("error_description")
                || parameters.contains_key("error_uri")
            {
                return Err(CallbackProblem::ParameterConflict);
            }
            CallbackKind::Code(code)
        }
        (None, Some(error)) => {
            if !safe_value(&error) {
                return Err(CallbackProblem::MalformedRequest);
            }
            CallbackKind::Denied(error)
        }
        (Some(_), Some(_)) => return Err(CallbackProblem::ParameterConflict),
        (None, None) => return Err(CallbackProblem::MissingCode),
    };
    Ok(CallbackMessage { state, kind })
}

fn is_token_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_'
            | b'`' | b'|' | b'~' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
    )
}

fn safe_value(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte > 0x20 && byte < 0x7f)
}

/// Reply on the callback connection once and close it. Failures to write are
/// irrelevant to the OAuth result and are never allowed to block the flow.
fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nPragma: no-cache\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(RESPONSE_WRITE_TIMEOUT));
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn raw_request(port: u16, target: &str) -> Vec<u8> {
        format!(
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    fn send_raw(port: u16, raw: &[u8]) -> Option<String> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).ok()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(raw).ok()?;
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        Some(answer)
    }

    #[test]
    fn callback_parser_accepts_google_success_and_denial() {
        let port = 43123;
        let raw = raw_request(
            port,
            "/callback?state=S2&code=CODE-1&scope=openid%20scope&authuser=0&prompt=consent&iss=https%3A%2F%2Faccounts.google.com",
        );
        let message = parse_callback_request(&raw, port).unwrap();
        assert_eq!(message.state, "S2");
        assert!(matches!(message.kind, CallbackKind::Code(code) if code == "CODE-1"));

        let raw = raw_request(
            port,
            "/callback?error=access_denied&error_description=Nope&state=S2&scope=openid",
        );
        let message = parse_callback_request(&raw, port).unwrap();
        assert_eq!(message.state, "S2");
        assert!(matches!(message.kind, CallbackKind::Denied(code) if code == "access_denied"));
    }

    #[test]
    fn callback_parser_rejects_wrong_method_path_and_host() {
        let port = 43123;
        let valid_target = "/callback?state=S&code=C";
        let mut raw = raw_request(port, valid_target);
        raw.splice(0..3, b"POST".iter().copied());
        assert_eq!(
            parse_callback_request(&raw, port).unwrap_err(),
            CallbackProblem::UnsupportedMethod
        );
        let raw = raw_request(port, "/other?state=S&code=C");
        assert_eq!(
            parse_callback_request(&raw, port).unwrap_err(),
            CallbackProblem::PathMismatch
        );
        let wrong_host = format!(
            "GET {valid_target} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"
        );
        assert_eq!(
            parse_callback_request(wrong_host.as_bytes(), port).unwrap_err(),
            CallbackProblem::HostMismatch
        );
        let wrong_port = format!(
            "GET {valid_target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            port + 1
        );
        assert_eq!(
            parse_callback_request(wrong_port.as_bytes(), port).unwrap_err(),
            CallbackProblem::HostMismatch
        );
        let absolute = raw_request(port, &format!("http://127.0.0.1:{port}{valid_target}"));
        assert_eq!(
            parse_callback_request(&absolute, port).unwrap_err(),
            CallbackProblem::PathMismatch
        );
        let missing_host = format!("GET {valid_target} HTTP/1.1\r\n\r\n");
        assert_eq!(
            parse_callback_request(missing_host.as_bytes(), port).unwrap_err(),
            CallbackProblem::MissingHost
        );
    }

    #[test]
    fn callback_parser_rejects_duplicate_unknown_or_conflicting_parameters() {
        let port = 43123;
        for (target, expected) in [
            ("/callback?state=A&state=B&code=C", CallbackProblem::DuplicateParameter),
            ("/callback?state=A&code=C&code=D", CallbackProblem::DuplicateParameter),
            ("/callback?state=A&code=C&extra=1", CallbackProblem::UnknownParameter),
            ("/callback?state=A&code=C&error=access_denied", CallbackProblem::ParameterConflict),
            ("/callback?code=C", CallbackProblem::MissingState),
            ("/callback?state=A", CallbackProblem::MissingCode),
            ("/callback?state=A&code=C&iss=https://evil.example", CallbackProblem::InvalidIssuer),
            ("/callback", CallbackProblem::MissingQuery),
        ] {
            let raw = raw_request(port, target);
            assert_eq!(parse_callback_request(&raw, port).unwrap_err(), expected, "{target}");
        }
    }

    #[test]
    fn callback_server_accepts_one_callback_and_closes_the_listener() {
        let server = CallbackServer::bind().unwrap();
        let port = server.port();
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            send_raw(port, &raw_request(port, "/callback?state=STATE&code=CODE"))
        });
        let code = server
            .wait("STATE", &GoogleLoginCancel::new(), Duration::from_secs(2))
            .unwrap();
        assert_eq!(code, "CODE");
        let answer = sender.join().unwrap().unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK"));
        assert!(answer.contains("Cache-Control: no-store"));
        assert!(!answer.contains("CODE"));
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err(),
            "the one-shot listener must be gone after the first callback"
        );
    }

    #[test]
    fn callback_server_rejects_wrong_state_and_denial_without_consuming_a_code() {
        let server = CallbackServer::bind().unwrap();
        let port = server.port();
        let sender = thread::spawn(move || {
            send_raw(port, &raw_request(port, "/callback?state=WRONG&code=CODE"))
        });
        assert_eq!(
            server.wait("STATE", &GoogleLoginCancel::new(), Duration::from_secs(2)),
            Err(CallbackError::StateMismatch)
        );
        let answer = sender.join().unwrap().unwrap();
        assert!(answer.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(!answer.contains("CODE"));

        let server = CallbackServer::bind().unwrap();
        let port = server.port();
        let sender = thread::spawn(move || {
            send_raw(
                port,
                &raw_request(port, "/callback?error=access_denied&state=STATE"),
            )
        });
        assert_eq!(
            server.wait("STATE", &GoogleLoginCancel::new(), Duration::from_secs(2)),
            Err(CallbackError::Denied)
        );
        sender.join().unwrap();
    }

    #[test]
    fn callback_server_times_out_and_cancels_promptly() {
        let server = CallbackServer::bind().unwrap();
        let started = Instant::now();
        assert_eq!(
            server.wait("STATE", &GoogleLoginCancel::new(), Duration::from_millis(60)),
            Err(CallbackError::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(1));

        let server = CallbackServer::bind().unwrap();
        let cancel = GoogleLoginCancel::new();
        let other = cancel.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            other.cancel();
        });
        let started = Instant::now();
        assert_eq!(
            server.wait("STATE", &cancel, Duration::from_secs(2)),
            Err(CallbackError::Cancelled)
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        canceller.join().unwrap();
    }

    #[test]
    fn slow_client_does_not_hang_the_callback_flow() {
        let server = CallbackServer::bind().unwrap();
        let port = server.port();
        let mut slow = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        slow.write_all(format!("GET /callback?state=STATE HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n").as_bytes())
            .unwrap();
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            send_raw(port, &raw_request(port, "/callback?state=STATE&code=AFTER-SLOW"))
        });
        let started = Instant::now();
        let code = server
            .wait("STATE", &GoogleLoginCancel::new(), Duration::from_secs(2))
            .unwrap();
        assert_eq!(code, "AFTER-SLOW");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a slow loopback client must not hold the flow"
        );
        sender.join().unwrap().unwrap();
        drop(slow);
    }

    #[test]
    fn overall_timeout_bounds_a_silent_client() {
        let server = CallbackServer::bind().unwrap();
        let port = server.port();
        let slow = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let started = Instant::now();
        assert_eq!(
            server.wait("STATE", &GoogleLoginCancel::new(), Duration::from_millis(80)),
            Err(CallbackError::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(slow);
    }
}
