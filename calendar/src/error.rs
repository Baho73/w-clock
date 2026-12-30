//! Public, payload-free error types for the calendar core.
//!
//! Errors never carry URLs, credentials, collection names, XML fragments or
//! upstream response bodies. Callers may log any `Display`/`Debug` rendering.

use std::fmt;

use crate::transport::RetryAfter;

/// Why a URL or a discovered DAV href was rejected before any request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlRejection {
    /// The value could not be parsed as an absolute URL.
    Unparseable,
    /// The value was empty.
    Empty,
    /// The raw href was longer than the configured limit.
    TooLong,
    /// The raw href contained an ASCII control character.
    ControlCharacter,
    /// The raw href contained a backslash, which URL parsers may treat as a slash.
    Backslash,
    /// Only HTTPS is allowed.
    Scheme,
    /// The host is not exactly caldav.yandex.ru.
    Host,
    /// The port is not 443.
    Port,
    /// A URL must not carry a username or password.
    UserInfo,
    /// Query strings are not part of the allowed CalDAV URLs.
    Query,
    /// Fragments are not part of the allowed CalDAV URLs.
    Fragment,
}

impl fmt::Display for UrlRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Unparseable => "unparseable URL",
            Self::Empty => "empty URL",
            Self::TooLong => "URL exceeds the href limit",
            Self::ControlCharacter => "URL contains a control character",
            Self::Backslash => "URL contains a backslash",
            Self::Scheme => "scheme is not https",
            Self::Host => "host is not caldav.yandex.ru",
            Self::Port => "port is not 443",
            Self::UserInfo => "URL contains user information",
            Self::Query => "URL contains a query",
            Self::Fragment => "URL contains a fragment",
        };
        f.write_str(text)
    }
}

impl std::error::Error for UrlRejection {}

/// Transport-level failure, reduced to safe categories without upstream text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// A configured connect or whole-request deadline expired.
    Timeout,
    /// Name resolution, connection or low-level I/O failed.
    Network,
    /// TLS verification or the handshake failed.
    Tls,
    /// The HTTP response was malformed or the connection broke mid-response.
    Protocol,
    /// The response body exceeded the configured byte limit.
    ResponseTooLarge { limit: usize },
    /// A transport was asked to send a URL outside the Yandex policy.
    InvalidUrl(UrlRejection),
    /// The request could not be represented as an HTTP request.
    InvalidRequest,
    /// Any other transport failure (details are intentionally not retained).
    Other,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timed out"),
            Self::Network => f.write_str("network error"),
            Self::Tls => f.write_str("TLS error"),
            Self::Protocol => f.write_str("HTTP protocol error"),
            Self::ResponseTooLarge { limit } => {
                write!(f, "response exceeds the {limit}-byte limit")
            }
            Self::InvalidUrl(reason) => write!(f, "URL rejected: {reason}"),
            Self::InvalidRequest => f.write_str("invalid request"),
            Self::Other => f.write_str("transport error"),
        }
    }
}

impl std::error::Error for TransportError {}

/// Failure of discovery. All variants are safe to log and show to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarError {
    /// A username or application password was empty.
    InvalidCredentials,
    /// A timeout or size limit was zero.
    InvalidLimits,
    /// A URL or a discovered href failed the Yandex URL policy.
    InvalidUrl(UrlRejection),
    /// The transport failed before a complete HTTP response was available.
    Transport(TransportError),
    /// A 3xx response arrived. Redirects are not followed.
    RedirectBlocked { status: u16 },
    /// HTTP 401: access is not authenticated; stop retrying until new credentials.
    Unauthorized,
    /// HTTP 403 on the requested resource.
    Forbidden,
    /// HTTP 404 on the requested resource.
    NotFound,
    /// HTTP 429 or 503. `retry_after` is the server's typed hint, if present.
    RateLimited { status: u16, retry_after: Option<RetryAfter> },
    /// Any other HTTP status that is not a successful PROPFIND.
    UnexpectedStatus { status: u16 },
    /// The XML document was not well formed or used an unknown entity.
    XmlMalformed,
    /// A DTD was present. DTDs and entity declarations are forbidden.
    XmlDtdForbidden,
    /// The XML tree exceeded the parser's depth or element-count limits.
    XmlTooComplex,
    /// The XML root element is not `{DAV:}multistatus`.
    NotMultistatus,
    /// `current-user-principal` was absent from a successful multistatus.
    MissingPrincipal,
    /// `calendar-home-set` was absent from a successful multistatus.
    MissingCalendarHomeSet,
    /// A DAV response had an invalid shape. The static label names the field only.
    InvalidDavResponse(&'static str),
    /// The REPORT multistatus was well formed but not provably complete: a
    /// server limit marker, missing calendar-data, or an unexpanded recurrence.
    /// The whole calendar must be treated as failed, never as a partial success.
    IncompleteResponse(&'static str),
    /// iCalendar data could not be interpreted in the accepted expanded subset.
    /// The static label names the category only; no payload is retained.
    InvalidCalendar(&'static str),
    /// A local week is not anchored on a Monday or its boundary cannot be
    /// resolved in the requested IANA time zone.
    InvalidWeek,
}

impl fmt::Display for CalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCredentials => f.write_str("credentials must not be empty"),
            Self::InvalidLimits => f.write_str("timeouts and size limits must be non-zero"),
            Self::InvalidUrl(reason) => write!(f, "URL rejected: {reason}"),
            Self::Transport(error) => write!(f, "transport error: {error}"),
            Self::RedirectBlocked { status } => {
                write!(f, "redirect blocked (HTTP {status})")
            }
            Self::Unauthorized => f.write_str("authentication required (HTTP 401)"),
            Self::Forbidden => f.write_str("access forbidden (HTTP 403)"),
            Self::NotFound => f.write_str("resource not found (HTTP 404)"),
            Self::RateLimited { status, .. } => write!(f, "rate limited (HTTP {status})"),
            Self::UnexpectedStatus { status } => write!(f, "unexpected HTTP status {status}"),
            Self::XmlMalformed => f.write_str("malformed XML response"),
            Self::XmlDtdForbidden => f.write_str("XML DTD is forbidden"),
            Self::XmlTooComplex => f.write_str("XML response is too complex"),
            Self::NotMultistatus => f.write_str("response is not DAV multistatus"),
            Self::MissingPrincipal => f.write_str("current-user-principal was not found"),
            Self::MissingCalendarHomeSet => f.write_str("calendar-home-set was not found"),
            Self::InvalidDavResponse(field) => write!(f, "invalid DAV response: {field}"),
            Self::IncompleteResponse(reason) => write!(f, "incomplete CalDAV response: {reason}"),
            Self::InvalidCalendar(reason) => write!(f, "invalid calendar data: {reason}"),
            Self::InvalidWeek => f.write_str("invalid week boundary"),
        }
    }
}

impl std::error::Error for CalendarError {}

impl From<TransportError> for CalendarError {
    fn from(value: TransportError) -> Self {
        Self::Transport(value)
    }
}

impl CalendarError {
    /// The server's typed Retry-After hint, when this error is a rate limit.
    pub fn retry_after(&self) -> Option<RetryAfter> {
        match self {
            Self::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// The HTTP status, when the failure came from an HTTP response.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::RedirectBlocked { status }
            | Self::UnexpectedStatus { status }
            | Self::RateLimited { status, .. } => Some(*status),
            Self::Unauthorized => Some(401),
            Self::Forbidden => Some(403),
            Self::NotFound => Some(404),
            _ => None,
        }
    }
}
