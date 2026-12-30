//! Blocking HTTPS transport and the replaceable transport boundary.
//!
//! `HttpsTransport` is the production implementation: OS-verified rustls, fixed
//! read-only DAV methods, no redirects, no proxy, wall-clock timeouts, a header
//! size cap and a response byte cap. `Transport` is the seam used by tests.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use url::Url;

use crate::discovery::Limits;
use crate::error::{CalendarError, TransportError};
use crate::href::validate_yandex_url;

/// The only methods this crate may send. The protocol surface is read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DavMethod {
    Propfind,
    Report,
    Get,
}

impl DavMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Propfind => "PROPFIND",
            Self::Report => "REPORT",
            Self::Get => "GET",
        }
    }
}

/// WebDAV Depth value used by discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Zero,
    One,
}

impl Depth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) name: String,
    pub(crate) value: String,
}

impl fmt::Debug for Header {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: <redacted>", self.name)
    }
}

/// One outbound request. Construction stays inside this crate; transports only
/// need to read it. `Debug` redacts the URL, header values and body.
#[derive(Clone)]
pub struct HttpRequest {
    pub(crate) method: DavMethod,
    pub(crate) url: Url,
    pub(crate) headers: Vec<Header>,
    pub(crate) body: Vec<u8>,
}

impl HttpRequest {
    /// The read-only DAV method.
    pub fn method(&self) -> DavMethod {
        self.method
    }

    /// The fully validated target URL.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The request body bytes (PROPFIND or REPORT calendar-query XML).
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Look up a header case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str())
    }

    /// Iterate over header names and values (values can include Authorization).
    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.headers
            .iter()
            .map(|header| (header.name.as_str(), header.value.as_str()))
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &"<redacted>")
            .field(
                "header_names",
                &self
                    .headers
                    .iter()
                    .map(|header| header.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// A raw response returned by a transport. `Debug` never prints the body.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub retry_after: Option<RetryAfter>,
}

impl HttpResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            retry_after: None,
        }
    }

    pub fn with_retry_after(mut self, retry_after: RetryAfter) -> Self {
        self.retry_after = Some(retry_after);
        self
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("retry_after", &self.retry_after)
            .finish()
    }
}

/// A server Retry-After value: either delay seconds or an HTTP date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAfter {
    Seconds(u64),
    DateTime(SystemTime),
}

impl RetryAfter {
    /// Parse an HTTP Retry-After header value. Invalid values are ignored.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        if value.bytes().all(|byte| byte.is_ascii_digit()) {
            return value.parse::<u64>().ok().map(Self::Seconds);
        }
        httpdate::parse_http_date(value).ok().map(Self::DateTime)
    }

    /// How long to wait from `now`. Dates already in the past yield zero.
    pub fn wait_from(&self, now: SystemTime) -> Duration {
        match self {
            Self::Seconds(seconds) => Duration::from_secs(*seconds),
            Self::DateTime(when) => when.duration_since(now).unwrap_or(Duration::ZERO),
        }
    }
}

/// The synchronous transport seam. A fake implementation records requests and
/// returns scripted responses without any network access.
pub trait Transport: Send + Sync {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

const MAX_RESPONSE_HEADER_BYTES: usize = 32 * 1024;
const USER_AGENT: &str = "w-clock-calendar/0.1";

/// Production HTTPS transport for the single allowed Yandex origin.
pub struct HttpsTransport {
    agent: ureq::Agent,
    limits: Limits,
}

impl HttpsTransport {
    /// Build the blocking HTTPS agent for the given limits.
    ///
    /// TLS certificates are verified by the operating system through
    /// rustls-platform-verifier; verification is never disabled. Redirects,
    /// environment proxies and non-read methods are unavailable.
    #[allow(deprecated)] // The ring provider deliberately has no post-quantum algorithms.
    pub fn new(limits: Limits) -> Result<Self, CalendarError> {
        limits.validate()?;
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .build();
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(true)
            .allow_non_standard_methods(true)
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(limits.request_timeout))
            .timeout_connect(Some(limits.connect_timeout))
            .timeout_resolve(Some(limits.connect_timeout))
            .max_response_header_size(MAX_RESPONSE_HEADER_BYTES)
            .user_agent(USER_AGENT)
            .accept_encoding("identity")
            .tls_config(tls)
            .build();
        Ok(Self {
            agent: config.new_agent(),
            limits,
        })
    }

    /// The limits this transport was built with.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }
}

impl Default for HttpsTransport {
    fn default() -> Self {
        Self::new(Limits::default()).expect("the built-in limits are valid")
    }
}

impl Transport for HttpsTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        validate_yandex_url(&request.url).map_err(TransportError::InvalidUrl)?;
        if request.url.as_str().len() > self.limits.max_href_bytes {
            return Err(TransportError::InvalidUrl(crate::error::UrlRejection::TooLong));
        }
        send_with_agent(&self.agent, request, self.limits.max_response_bytes)
    }
}

/// Send one request through an already-configured ureq agent. The caller is
/// responsible for URL policy; this function enforces response limits.
fn send_with_agent(
    agent: &ureq::Agent,
    request: &HttpRequest,
    max_response_bytes: usize,
) -> Result<HttpResponse, TransportError> {
    let method = ureq::http::Method::from_bytes(request.method.as_str().as_bytes())
        .map_err(|_| TransportError::InvalidRequest)?;
    let mut builder = ureq::http::Request::builder()
        .method(method)
        .uri(request.url.as_str());
    for header in &request.headers {
        builder = builder.header(header.name.as_str(), header.value.as_str());
    }
    let http_request = builder
        .body(request.body.clone())
        .map_err(|_| TransportError::InvalidRequest)?;
    let mut response = agent
        .run(http_request)
        .map_err(|error| map_ureq_error(error, max_response_bytes))?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(RetryAfter::parse);

    if !(200..300).contains(&status) {
        return Ok(HttpResponse {
            status,
            body: Vec::new(),
            retry_after,
        });
    }

    let body = response
        .body_mut()
        .with_config()
        .limit(max_response_bytes as u64)
        .read_to_vec()
        .map_err(|error| map_ureq_error(error, max_response_bytes))?;
    Ok(HttpResponse {
        status,
        body,
        retry_after,
    })
}

fn map_ureq_error(error: ureq::Error, limit: usize) -> TransportError {
    match error {
        ureq::Error::Timeout(_) => TransportError::Timeout,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => TransportError::Network,
        ureq::Error::BodyExceedsLimit(_) => TransportError::ResponseTooLarge { limit },
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => TransportError::Tls,
        ureq::Error::Protocol(_) | ureq::Error::Http(_) => TransportError::Protocol,
        ureq::Error::BadUri(_) => TransportError::InvalidRequest,
        ureq::Error::Io(io_error)
            if matches!(
                io_error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            TransportError::Timeout
        }
        ureq::Error::Io(_) => TransportError::Network,
        _ => TransportError::Other,
    }
}

/// Build the Basic Authorization value. Kept crate-private so callers cannot
/// accidentally log it; `HttpRequest::Debug` also redacts header values.
pub(crate) fn basic_authorization(username: &str, app_password: &str) -> String {
    let mut raw = String::with_capacity(username.len() + app_password.len() + 1);
    raw.push_str(username);
    raw.push(':');
    raw.push_str(app_password);
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    format!("Basic {encoded}")
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    use super::*;
    use crate::error::UrlRejection;

    fn local_agent(limits: &Limits) -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(false)
            .allow_non_standard_methods(true)
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(limits.request_timeout))
            .timeout_connect(Some(limits.connect_timeout))
            .build()
            .new_agent()
    }

    fn http_request(method: DavMethod, url: Url) -> HttpRequest {
        HttpRequest {
            method,
            url,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut text = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (name, value) in headers {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        text.push_str("\r\n");
        let mut bytes = text.into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    /// Serve exactly one scripted HTTP/1.1 response on loopback. This is a test of
    /// the ureq boundary only; production requests are fixed to the HTTPS origin.
    fn serve_once(response: Vec<u8>, delay: Duration) -> (Url, thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().unwrap();
                    }
                }
            }
            if content_length > 0 {
                let mut request_body = vec![0u8; content_length];
                reader.read_exact(&mut request_body).unwrap();
            }
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        });
        (
            Url::parse(&format!("http://{addr}/calendar/")).unwrap(),
            handle,
        )
    }

    #[test]
    fn https_agent_is_hardened() {
        let limits = Limits {
            connect_timeout: Duration::from_secs(3),
            request_timeout: Duration::from_secs(7),
            max_response_bytes: 1234,
            max_href_bytes: 99,
        };
        let transport = HttpsTransport::new(limits).unwrap();
        let config = transport.agent.config();
        assert_eq!(config.max_redirects(), 0);
        assert!(!config.http_status_as_error());
        assert!(config.https_only());
        assert!(config.allow_non_standard_methods());
        assert!(config.proxy().is_none());
        let timeouts = config.timeouts();
        assert_eq!(timeouts.global, Some(limits.request_timeout));
        assert_eq!(timeouts.connect, Some(limits.connect_timeout));
        assert_eq!(timeouts.resolve, Some(limits.connect_timeout));
        assert_eq!(config.max_response_header_size(), MAX_RESPONSE_HEADER_BYTES);

        let tls = config.tls_config();
        assert_eq!(tls.provider(), ureq::tls::TlsProvider::Rustls);
        assert!(matches!(
            tls.root_certs(),
            ureq::tls::RootCerts::PlatformVerifier
        ));
        assert!(!tls.disable_verification());
        assert!(tls.use_sni());
        assert!(tls.unversioned_rustls_crypto_provider().is_some());
        assert_eq!(transport.limits(), &limits);
    }

    #[test]
    fn production_transport_validates_before_network() {
        let transport = HttpsTransport::new(Limits::default()).unwrap();
        let cases = [
            ("http://127.0.0.1:9/", UrlRejection::Scheme),
            ("https://evil.test/", UrlRejection::Host),
            ("https://caldav.yandex.ru:444/", UrlRejection::Port),
            ("https://u:p@caldav.yandex.ru/", UrlRejection::UserInfo),
            ("https://caldav.yandex.ru/?x=1", UrlRejection::Query),
        ];
        for (value, reason) in cases {
            let request = http_request(DavMethod::Get, Url::parse(value).unwrap());
            assert_eq!(
                transport.send(&request),
                Err(TransportError::InvalidUrl(reason)),
                "{value}"
            );
        }
        let too_long = format!("https://caldav.yandex.ru/{}", "a".repeat(4096));
        let request = http_request(DavMethod::Get, Url::parse(&too_long).unwrap());
        assert_eq!(
            transport.send(&request),
            Err(TransportError::InvalidUrl(UrlRejection::TooLong))
        );
    }

    #[test]
    fn transport_does_not_follow_redirects() {
        let bytes = response(
            "302 Found",
            &[("Location", "http://127.0.0.1:1/")],
            b"redirect-body",
        );
        let (url, handle) = serve_once(bytes, Duration::ZERO);
        let agent = local_agent(&Limits::default());
        let result = send_with_agent(&agent, &http_request(DavMethod::Get, url), 1024).unwrap();
        assert_eq!(result.status, 302);
        assert!(result.body.is_empty());
        handle.join().unwrap();
    }

    #[test]
    fn transport_limits_the_response_body() {
        let body = b"0123456789abcdef";
        let (url, handle) = serve_once(response("207 Multi-Status", &[], body), Duration::ZERO);
        let agent = local_agent(&Limits::default());
        let result = send_with_agent(
            &agent,
            &http_request(DavMethod::Get, url),
            body.len(),
        )
        .unwrap();
        assert_eq!(result.body, body);
        handle.join().unwrap();

        let (url, handle) = serve_once(response("207 Multi-Status", &[], body), Duration::ZERO);
        let error = send_with_agent(
            &agent,
            &http_request(DavMethod::Get, url),
            body.len() - 1,
        )
        .unwrap_err();
        assert_eq!(
            error,
            TransportError::ResponseTooLarge {
                limit: body.len() - 1
            }
        );
        handle.join().unwrap();
    }

    #[test]
    fn transport_times_out_and_keeps_retry_after() {
        let limits = Limits {
            request_timeout: Duration::from_millis(100),
            ..Limits::default()
        };
        let (url, handle) = serve_once(
            response("207 Multi-Status", &[], b"<late/>"),
            Duration::from_millis(1500),
        );
        let agent = local_agent(&limits);
        let started = Instant::now();
        let error = send_with_agent(&agent, &http_request(DavMethod::Get, url), 1024).unwrap_err();
        assert_eq!(error, TransportError::Timeout);
        assert!(started.elapsed() < Duration::from_millis(1000));
        handle.join().unwrap();

        let (url, handle) = serve_once(
            response(
                "429 Too Many Requests",
                &[("Retry-After", "120")],
                b"UNREAD_RESPONSE_BODY",
            ),
            Duration::ZERO,
        );
        let result = send_with_agent(
            &agent,
            &http_request(DavMethod::Get, url),
            1024,
        )
        .unwrap();
        assert_eq!(result.status, 429);
        assert!(result.body.is_empty());
        assert_eq!(result.retry_after, Some(RetryAfter::Seconds(120)));
        handle.join().unwrap();
    }
}
