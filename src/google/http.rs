//! Blocking HTTPS boundary for Google OAuth and the read-only Calendar API.
//!
//! `GoogleHttpsTransport` is the production implementation: TLS certificates
//! are verified by the operating system through rustls-platform-verifier and
//! the ring provider, redirects and proxies are disabled, and response
//! headers/body are bounded. `GoogleHttpTransport` is the seam that tests and
//! T-003 replace without any network access.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use url::Url;

/// Maximum accepted URL length for one outbound Google request.
const MAX_REQUEST_URL_BYTES: usize = 16 * 1024;
/// Bound for response headers (ureq rejects a longer header block).
const MAX_RESPONSE_HEADER_BYTES: usize = 32 * 1024;
const USER_AGENT: &str = "w-clock-google/0.1";

/// The only hosts the production transport may contact. OAuth token and
/// UserInfo calls use the first two; T-003 reads Calendar API v3 from the third.
pub const GOOGLE_ALLOWED_HOSTS: &[&str] = &[
    "oauth2.googleapis.com",
    "openidconnect.googleapis.com",
    "www.googleapis.com",
];

/// HTTP methods the Google flow and the read-only Calendar API ever use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleHttpMethod {
    Get,
    Post,
}

impl GoogleHttpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// One outbound request. `Debug` redacts the URL, header values and body.
#[derive(Clone)]
pub struct GoogleHttpRequest {
    method: GoogleHttpMethod,
    url: Url,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl GoogleHttpRequest {
    pub fn new(method: GoogleHttpMethod, url: Url) -> Self {
        Self {
            method,
            url,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn get(url: Url) -> Self {
        Self::new(GoogleHttpMethod::Get, url)
    }

    pub fn post(url: Url) -> Self {
        Self::new(GoogleHttpMethod::Post, url)
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn method(&self) -> GoogleHttpMethod {
        self.method
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Look up one header by its ASCII case-insensitive name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

impl fmt::Debug for GoogleHttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        formatter
            .debug_struct("GoogleHttpRequest")
            .field("method", &self.method)
            .field("url", &"<redacted>")
            .field("header_names", &header_names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// A bounded response. `Debug` never prints the body.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// Raw `Retry-After` header, when the server sent one (parsed by T-003/T-005).
    pub retry_after: Option<String>,
}

impl GoogleHttpResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            retry_after: None,
        }
    }

    pub fn with_retry_after(mut self, retry_after: impl Into<String>) -> Self {
        self.retry_after = Some(retry_after.into());
        self
    }
}

impl fmt::Debug for GoogleHttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleHttpResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("retry_after_present", &self.retry_after.is_some())
            .finish()
    }
}

/// Safe transport failure. No URL, header value or response body is carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleHttpError {
    InvalidRequest,
    InvalidUrl,
    Timeout,
    Network,
    Tls,
    Protocol,
    ResponseTooLarge { limit: usize },
    Other,
}

impl fmt::Display for GoogleHttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest => formatter.write_str("invalid Google HTTP request"),
            Self::InvalidUrl => formatter.write_str("Google request URL is not an allowed HTTPS endpoint"),
            Self::Timeout => formatter.write_str("Google request timed out"),
            Self::Network => formatter.write_str("Google request failed at the network boundary"),
            Self::Tls => formatter.write_str("Google TLS verification failed"),
            Self::Protocol => formatter.write_str("Google response violated the HTTP protocol"),
            Self::ResponseTooLarge { limit } => {
                write!(formatter, "Google response exceeds the {limit}-byte bound")
            }
            Self::Other => formatter.write_str("Google request failed"),
        }
    }
}

impl std::error::Error for GoogleHttpError {}

/// Wall-clock bounds and the response body cap for one transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoogleHttpLimits {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_response_bytes: usize,
}

impl Default for GoogleHttpLimits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(20),
            max_response_bytes: 1024 * 1024,
        }
    }
}

impl GoogleHttpLimits {
    fn validate(&self) -> Result<(), GoogleHttpError> {
        if self.connect_timeout.is_zero()
            || self.request_timeout.is_zero()
            || self.max_response_bytes == 0
        {
            return Err(GoogleHttpError::InvalidRequest);
        }
        Ok(())
    }
}

/// The synchronous transport seam: tests and T-003 substitute this trait.
pub trait GoogleHttpTransport: Send + Sync {
    fn send(&self, request: &GoogleHttpRequest) -> Result<GoogleHttpResponse, GoogleHttpError>;
}

/// Production HTTPS transport restricted to the fixed Google origins.
pub struct GoogleHttpsTransport {
    agent: ureq::Agent,
    limits: GoogleHttpLimits,
    allowed_hosts: Vec<String>,
}

impl GoogleHttpsTransport {
    /// Build the transport for the fixed Google OAuth/UserInfo/Calendar hosts.
    pub fn new(limits: GoogleHttpLimits) -> Result<Self, GoogleHttpError> {
        Self::with_allowed_hosts(limits, GOOGLE_ALLOWED_HOSTS)
    }

    /// Build a transport with an explicit host allowlist (same TLS policy).
    #[allow(deprecated)] // The ring provider deliberately has no post-quantum algorithms.
    fn with_allowed_hosts(
        limits: GoogleHttpLimits,
        hosts: &[&str],
    ) -> Result<Self, GoogleHttpError> {
        limits.validate()?;
        if hosts.is_empty() {
            return Err(GoogleHttpError::InvalidRequest);
        }
        let allowed_hosts = hosts.iter().map(|host| host.to_ascii_lowercase()).collect();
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
            allowed_hosts,
        })
    }

    pub fn limits(&self) -> &GoogleHttpLimits {
        &self.limits
    }

    fn validate_request(&self, request: &GoogleHttpRequest) -> Result<(), GoogleHttpError> {
        let url = &request.url;
        if url.scheme() != "https" {
            return Err(GoogleHttpError::InvalidUrl);
        }
        if url.as_str().len() > MAX_REQUEST_URL_BYTES {
            return Err(GoogleHttpError::InvalidUrl);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(GoogleHttpError::InvalidUrl);
        }
        if url.port().is_some_and(|port| port != 443) || url.fragment().is_some() {
            return Err(GoogleHttpError::InvalidUrl);
        }
        let Some(host) = url.host_str() else {
            return Err(GoogleHttpError::InvalidUrl);
        };
        if !self
            .allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
        {
            return Err(GoogleHttpError::InvalidUrl);
        }
        for (name, value) in request.headers() {
            if !valid_header_name(name)
                || value
                    .bytes()
                    .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
            {
                return Err(GoogleHttpError::InvalidRequest);
            }
        }
        Ok(())
    }
}

impl Default for GoogleHttpsTransport {
    fn default() -> Self {
        Self::new(GoogleHttpLimits::default()).expect("the built-in Google limits are valid")
    }
}

impl GoogleHttpTransport for GoogleHttpsTransport {
    fn send(&self, request: &GoogleHttpRequest) -> Result<GoogleHttpResponse, GoogleHttpError> {
        self.validate_request(request)?;
        send_with_agent(&self.agent, request, self.limits.max_response_bytes)
    }
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            matches!(
                byte,
                b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^'
                    | b'_' | b'`' | b'|' | b'~' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
            )
        })
}

/// Send one prepared request through an already-configured ureq agent. The
/// caller is responsible for URL policy; this function enforces response limits
/// and never follows redirects (the production agent is built with zero).
fn send_with_agent(
    agent: &ureq::Agent,
    request: &GoogleHttpRequest,
    max_response_bytes: usize,
) -> Result<GoogleHttpResponse, GoogleHttpError> {
    let method = ureq::http::Method::from_bytes(request.method.as_str().as_bytes())
        .map_err(|_| GoogleHttpError::InvalidRequest)?;
    let mut builder = ureq::http::Request::builder()
        .method(method)
        .uri(request.url.as_str());
    for (name, value) in request.headers() {
        builder = builder.header(name, value);
    }
    let http_request = builder
        .body(request.body().to_vec())
        .map_err(|_| GoogleHttpError::InvalidRequest)?;
    let mut response = agent
        .run(http_request)
        .map_err(|error| map_ureq_error(error, max_response_bytes))?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    // A redirect is returned as-is and never followed. Its body is irrelevant.
    let body = if (300..400).contains(&status) {
        Vec::new()
    } else {
        response
            .body_mut()
            .with_config()
            .limit(max_response_bytes as u64)
            .read_to_vec()
            .map_err(|error| map_ureq_error(error, max_response_bytes))?
    };
    Ok(GoogleHttpResponse {
        status,
        body,
        retry_after,
    })
}

fn map_ureq_error(error: ureq::Error, limit: usize) -> GoogleHttpError {
    match error {
        ureq::Error::Timeout(_) => GoogleHttpError::Timeout,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => GoogleHttpError::Network,
        ureq::Error::BodyExceedsLimit(_) => GoogleHttpError::ResponseTooLarge { limit },
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => GoogleHttpError::Tls,
        ureq::Error::Protocol(_) | ureq::Error::Http(_) => GoogleHttpError::Protocol,
        ureq::Error::BadUri(_) => GoogleHttpError::InvalidUrl,
        ureq::Error::Io(io_error)
            if matches!(
                io_error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            GoogleHttpError::Timeout
        }
        ureq::Error::Io(_) => GoogleHttpError::Network,
        _ => GoogleHttpError::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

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

    /// One loopback HTTP/1.1 exchange for the transport boundary test only.
    fn serve_once(bytes: Vec<u8>) -> (Url, thread::JoinHandle<()>) {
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
                let mut body = vec![0u8; content_length];
                reader.read_exact(&mut body).unwrap();
            }
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        });
        (Url::parse(&format!("http://{addr}/")).unwrap(), handle)
    }

    fn local_agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(false)
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(2)))
            .timeout_connect(Some(Duration::from_secs(2)))
            .build()
            .new_agent()
    }

    #[test]
    fn transport_does_not_follow_redirects_and_caps_the_response_body() {
        let (url, handle) = serve_once(response(
            "302 Found",
            &[("Location", "http://127.0.0.1:1/redirected")],
            b"REDIRECT_BODY",
        ));
        let agent = local_agent();
        let result = send_with_agent(
            &agent,
            &GoogleHttpRequest::get(url),
            1024,
        )
        .unwrap();
        assert_eq!(result.status, 302);
        assert!(result.body.is_empty());
        handle.join().unwrap();

        let body = b"0123456789abcdef";
        let (url, handle) = serve_once(response("200 OK", &[], body));
        let result = send_with_agent(&agent, &GoogleHttpRequest::get(url), body.len()).unwrap();
        assert_eq!(result.body, body);
        handle.join().unwrap();

        let (url, handle) = serve_once(response("200 OK", &[], body));
        let error = send_with_agent(&agent, &GoogleHttpRequest::get(url), body.len() - 1)
            .unwrap_err();
        assert_eq!(
            error,
            GoogleHttpError::ResponseTooLarge {
                limit: body.len() - 1
            }
        );
        handle.join().unwrap();
    }

    #[test]
    fn google_https_agent_is_hardened() {
        let limits = GoogleHttpLimits {
            connect_timeout: Duration::from_secs(3),
            request_timeout: Duration::from_secs(7),
            max_response_bytes: 1234,
        };
        let transport = GoogleHttpsTransport::new(limits).unwrap();
        let config = transport.agent.config();
        assert_eq!(config.max_redirects(), 0);
        assert!(!config.http_status_as_error());
        assert!(config.https_only());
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
    fn transport_rejects_non_google_or_non_https_urls_before_network() {
        let transport = GoogleHttpsTransport::default();
        for value in [
            "http://oauth2.googleapis.com/token",
            "https://evil.example/token",
            "https://oauth2.googleapis.com.evil.example/token",
            "https://user@oauth2.googleapis.com/token",
            "https://oauth2.googleapis.com:444/token",
            "https://oauth2.googleapis.com/token#fragment",
        ] {
            let request = GoogleHttpRequest::get(Url::parse(value).unwrap());
            assert_eq!(
                transport.send(&request),
                Err(GoogleHttpError::InvalidUrl),
                "{value}"
            );
        }
        let long = format!("https://oauth2.googleapis.com/{}", "a".repeat(17 * 1024));
        let request = GoogleHttpRequest::get(Url::parse(&long).unwrap());
        assert_eq!(transport.send(&request), Err(GoogleHttpError::InvalidUrl));
    }

    #[test]
    fn transport_rejects_header_injection_before_network() {
        let transport = GoogleHttpsTransport::default();
        let url = Url::parse("https://oauth2.googleapis.com/token").unwrap();
        let request = GoogleHttpRequest::post(url.clone()).with_header("X-Bad", "a\r\nb");
        assert_eq!(transport.send(&request), Err(GoogleHttpError::InvalidRequest));
        let request = GoogleHttpRequest::post(url).with_header("X-Bad Name", "value");
        assert_eq!(transport.send(&request), Err(GoogleHttpError::InvalidRequest));
    }

    #[test]
    fn request_and_response_debug_never_print_url_headers_or_body() {
        let request = GoogleHttpRequest::post(Url::parse("https://oauth2.googleapis.com/token").unwrap())
            .with_header("Authorization", "Bearer TOP_SECRET_TOKEN")
            .with_body(b"client_secret=SECRET_BODY".to_vec());
        let printed = format!("{request:?}");
        assert!(!printed.contains("oauth2.googleapis.com"));
        assert!(!printed.contains("TOP_SECRET_TOKEN"));
        assert!(!printed.contains("SECRET_BODY"));
        assert!(printed.contains("body_len"));

        let response = GoogleHttpResponse::new(200, b"TOP_SECRET_RESPONSE".to_vec())
            .with_retry_after("RETRY_AFTER_MARKER");
        let printed = format!("{response:?}");
        assert!(!printed.contains("TOP_SECRET_RESPONSE"));
        assert!(!printed.contains("RETRY_AFTER_MARKER"));
        assert!(printed.contains("retry_after_present"));
    }
}
