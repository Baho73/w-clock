//! Yandex CalDAV discovery: credentials, limits, PROPFIND sequence and the
//! typed discovery result. The same bounded request builder also serves the
//! REPORT calendar-query in `query.rs`.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use url::Url;

use crate::dav::{parse_multistatus, DavResponse, NS_CALDAV, NS_DAV};
use crate::error::{CalendarError, TransportError};
use crate::href::{resolve_yandex_href, yandex_base_url};
use crate::transport::{
    basic_authorization, DavMethod, Depth, Header, HttpRequest, RetryAfter, Transport,
};
use crate::xml::Element;

const PRINCIPAL_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:current-user-principal/></D:prop></D:propfind>"#;
const HOME_SET_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-home-set/></D:prop></D:propfind>"#;
const CALENDARS_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:displayname/></D:prop></D:propfind>"#;

/// Timeouts and byte caps for one discovery call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Connect (including name resolution and TLS handshake) budget.
    pub connect_timeout: Duration,
    /// Whole HTTP exchange budget, including response body read.
    pub request_timeout: Duration,
    /// Maximum response body bytes. Default: 8 MiB.
    pub max_response_bytes: usize,
    /// Maximum raw href length accepted from a multistatus response. Default: 4096.
    pub max_href_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            max_response_bytes: 8 * 1024 * 1024,
            max_href_bytes: 4096,
        }
    }
}

impl Limits {
    /// Reject zero timeouts or zero byte caps.
    pub fn validate(&self) -> Result<(), CalendarError> {
        if self.connect_timeout.is_zero()
            || self.request_timeout.is_zero()
            || self.max_response_bytes == 0
            || self.max_href_bytes == 0
        {
            return Err(CalendarError::InvalidLimits);
        }
        Ok(())
    }
}

/// Full email login plus a Yandex application password. `Debug` is redacted.
#[derive(Clone)]
pub struct Credentials {
    username: String,
    app_password: String,
}

impl Credentials {
    /// Accepts the full address of a personal or custom-domain account. The
    /// address must have exactly one `@`, non-empty local and domain parts, and
    /// neither part may contain whitespace, control characters or a colon (a
    /// colon would make the Basic user-id ambiguous). Other domain syntax is
    /// deliberately not checked. Only surrounding whitespace is trimmed; empty
    /// credentials are rejected before any request is built.
    pub fn new(
        username: impl Into<String>,
        app_password: impl Into<String>,
    ) -> Result<Self, CalendarError> {
        let username = username.into();
        let username = username.trim();
        let app_password = app_password.into();
        if username.is_empty() || app_password.is_empty() || !is_full_login(username) {
            return Err(CalendarError::InvalidCredentials);
        }
        Ok(Self {
            username: username.to_owned(),
            app_password,
        })
    }
}

fn is_full_login(username: &str) -> bool {
    let mut parts = username.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    local
        .chars()
        .chain(domain.chars())
        .all(|c| !c.is_whitespace() && !c.is_control() && c != ':')
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(<redacted>)")
    }
}

impl Credentials {
    /// Trimmed account login used only as the in-memory profile identity.
    pub(crate) fn username(&self) -> &str {
        &self.username
    }

    /// Application password for crate-internal protected-store export only.
    /// Never expose it through Debug, Display or a public accessor.
    pub(crate) fn app_password(&self) -> &str {
        &self.app_password
    }
}

/// One calendar collection from the home set. Key it by `href`, not its name.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarCollection {
    /// Validated, canonical collection URL on the fixed Yandex origin.
    pub href: Url,
    /// Optional DAV displayname as text; untrusted data, never logged by this crate.
    pub display_name: Option<String>,
}

impl fmt::Debug for CalendarCollection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarCollection")
            .field("href", &"<redacted>")
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Complete discovery output: the principal, its home set and available calendars.
#[derive(Clone, PartialEq, Eq)]
pub struct YandexDiscovery {
    pub principal: Url,
    pub home_set: Url,
    pub calendars: Vec<CalendarCollection>,
}

impl fmt::Debug for YandexDiscovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("YandexDiscovery")
            .field("principal", &"<redacted>")
            .field("home_set", &"<redacted>")
            .field("calendars", &self.calendars.len())
            .finish()
    }
}

/// Blocking Yandex Calendar discovery client. Only one fixed origin, one account.
pub struct YandexDav {
    pub(crate) transport: Arc<dyn Transport>,
    pub(crate) authorization: String,
    pub(crate) limits: Limits,
    /// Trimmed account address; used only for the owner-declined attendee check.
    pub(crate) owner: String,
}

impl fmt::Debug for YandexDav {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("YandexDav")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl YandexDav {
    /// Create a client with `Limits::default()` and the chosen transport.
    pub fn new(transport: Arc<dyn Transport>, credentials: Credentials) -> Self {
        Self {
            transport,
            authorization: basic_authorization(&credentials.username, &credentials.app_password),
            limits: Limits::default(),
            owner: credentials.username.clone(),
        }
    }

    /// Create a client with explicit non-zero limits.
    pub fn with_limits(
        transport: Arc<dyn Transport>,
        credentials: Credentials,
        limits: Limits,
    ) -> Result<Self, CalendarError> {
        limits.validate()?;
        Ok(Self {
            transport,
            authorization: basic_authorization(&credentials.username, &credentials.app_password),
            limits,
            owner: credentials.username.clone(),
        })
    }

    /// The limits active for this client.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Discover the principal, its calendar home set and all its calendar collections.
    ///
    /// Three PROPFIND requests are sent in sequence: depth 0 at `/`, depth 0 at the
    /// returned principal, then depth 1 at the returned calendar home set. Every
    /// returned href is resolved and validated before it can become a request URL.
    pub fn discover(&self) -> Result<YandexDiscovery, CalendarError> {
        let base = yandex_base_url();
        let principal_responses = self.propfind(&base, Depth::Zero, PRINCIPAL_BODY)?;
        let principal = property_href(
            &principal_responses,
            &base,
            NS_DAV,
            "current-user-principal",
            CalendarError::MissingPrincipal,
            self.limits.max_href_bytes,
        )?;

        let home_responses = self.propfind(&principal, Depth::Zero, HOME_SET_BODY)?;
        let home_set = property_href(
            &home_responses,
            &principal,
            NS_CALDAV,
            "calendar-home-set",
            CalendarError::MissingCalendarHomeSet,
            self.limits.max_href_bytes,
        )?;

        let calendar_responses = self.propfind(&home_set, Depth::One, CALENDARS_BODY)?;
        let calendars = collect_calendars(&calendar_responses, &home_set, &self.limits)?;
        Ok(YandexDiscovery {
            principal,
            home_set,
            calendars,
        })
    }

    pub(crate) fn propfind(
        &self,
        target: &Url,
        depth: Depth,
        body: &'static str,
    ) -> Result<Vec<DavResponse>, CalendarError> {
        let request = self.request(DavMethod::Propfind, target, Some(depth), body.as_bytes());
        let response = self
            .transport
            .send(&request)
            .map_err(CalendarError::Transport)?;
        if response.status != 207 && response.status != 200 {
            return Err(http_status_error(response.status, response.retry_after));
        }
        if response.body.len() > self.limits.max_response_bytes {
            return Err(CalendarError::Transport(TransportError::ResponseTooLarge {
                limit: self.limits.max_response_bytes,
            }));
        }
        let multistatus = parse_multistatus(&response.body)?;
        if multistatus.limit_marker {
            // A truncated listing must not replace the previous complete list
            // with a shorter "successful" answer.
            return Err(CalendarError::IncompleteResponse("result limit exceeded"));
        }
        Ok(multistatus.responses)
    }

    pub(crate) fn request(
        &self,
        method: DavMethod,
        url: &Url,
        depth: Option<Depth>,
        body: &[u8],
    ) -> HttpRequest {
        let mut headers = Vec::with_capacity(5);
        headers.push(Header {
            name: "authorization".to_owned(),
            value: self.authorization.clone(),
        });
        headers.push(Header {
            name: "accept".to_owned(),
            value: "application/xml, text/xml;q=0.9".to_owned(),
        });
        if let Some(depth) = depth {
            headers.push(Header {
                name: "depth".to_owned(),
                value: depth.as_str().to_owned(),
            });
        }
        if !body.is_empty() {
            headers.push(Header {
                name: "content-type".to_owned(),
                value: "application/xml; charset=utf-8".to_owned(),
            });
        }
        HttpRequest {
            method,
            url: url.clone(),
            headers,
            body: body.to_vec(),
        }
    }
}

pub(crate) fn http_status_error(status: u16, retry_after: Option<RetryAfter>) -> CalendarError {
    match status {
        300..=399 => CalendarError::RedirectBlocked { status },
        401 => CalendarError::Unauthorized,
        403 => CalendarError::Forbidden,
        404 => CalendarError::NotFound,
        429 | 503 => CalendarError::RateLimited {
            status,
            retry_after,
        },
        _ => CalendarError::UnexpectedStatus { status },
    }
}

fn find_prop<'a>(response: &'a DavResponse, ns: &str, local: &str) -> Option<&'a Element> {
    response
        .ok_props
        .iter()
        .find(|property| property.is(ns, local))
}

fn property_href(
    responses: &[DavResponse],
    base: &Url,
    ns: &str,
    local: &str,
    missing: CalendarError,
    max_href_bytes: usize,
) -> Result<Url, CalendarError> {
    // Every response href is untrusted DAV output. Validate all of them
    // against the request origin before any status or property is trusted.
    for response in responses {
        resolve_yandex_href(base, response.href.trim(), max_href_bytes)
            .map_err(CalendarError::InvalidUrl)?;
    }
    let mut found: Option<Url> = None;
    for response in responses {
        if let Some(status) = response.status {
            if !(200..300).contains(&status) {
                return Err(http_status_error(status, None));
            }
        }
        // Failed propstat blocks are checked even when another propstat
        // carried the wanted property: their order must not hide a denial
        // or a transient/account failure.
        for &status in &response.failed_statuses {
            match status {
                401 => return Err(CalendarError::Unauthorized),
                429 | 503 => {
                    return Err(CalendarError::RateLimited {
                        status,
                        retry_after: None,
                    });
                }
                500..=599 => return Err(CalendarError::UnexpectedStatus { status }),
                _ => {}
            }
        }
        if let Some(property) = find_prop(response, ns, local) {
            if property.child(NS_DAV, "unauthenticated").is_some() {
                return Err(CalendarError::Unauthorized);
            }
            if property.child(NS_DAV, "forbidden").is_some() {
                return Err(CalendarError::Forbidden);
            }
            let href_node = property
                .child(NS_DAV, "href")
                .ok_or_else(|| missing.clone())?;
            let href = resolve_yandex_href(base, href_node.text().trim(), max_href_bytes)
                .map_err(CalendarError::InvalidUrl)?;
            match &found {
                Some(existing) if existing != &href => {
                    return Err(CalendarError::InvalidDavResponse(
                        "conflicting property hrefs",
                    ));
                }
                Some(_) => {}
                None => found = Some(href),
            }
        }
    }
    let denied_required_property = responses.iter().any(|response| {
        response
            .failed_props
            .iter()
            .any(|(status, property)| *status == 403 && property.is(ns, local))
    });
    if denied_required_property {
        // A 403 for the required property is fatal even when another propstat
        // also carried it with 200: contradictory statuses must not let the
        // success win. Only the required property is inspected here, so a
        // refused optional displayname is still ignored.
        return Err(CalendarError::Forbidden);
    }
    let failed_required_property = responses.iter().any(|response| {
        response
            .failed_props
            .iter()
            .any(|(_, property)| property.is(ns, local))
    });
    if found.is_some() && failed_required_property {
        // A successful value for the required property contradicted by a
        // failed propstat for the same property (404/409 included) is not a
        // success in either order. Account, transient and 403 failures were
        // already returned above. The optional displayname is not affected.
        return Err(CalendarError::InvalidDavResponse(
            "contradictory property status",
        ));
    }
    if let Some(href) = found {
        return Ok(href);
    }
    Err(missing)
}

fn collect_calendars(
    responses: &[DavResponse],
    base: &Url,
    limits: &Limits,
) -> Result<Vec<CalendarCollection>, CalendarError> {
    let mut calendars = Vec::new();
    let mut seen = HashSet::new();
    for response in responses {
        // Validate every href, including entries that later turn out to be skipped.
        let href = resolve_yandex_href(base, response.href.trim(), limits.max_href_bytes)
            .map_err(CalendarError::InvalidUrl)?;
        let is_home_set_root = href.as_str().trim_end_matches('/')
            == base.as_str().trim_end_matches('/');
        if let Some(status) = response.status {
            if !(200..300).contains(&status) {
                if is_home_set_root {
                    // A failed response for the home set itself means the
                    // listing is unavailable. Only a child collection may be
                    // skipped for 403/404; an empty list is not a success.
                    return Err(http_status_error(status, None));
                }
                match status {
                    403 | 404 => continue,
                    _ => return Err(http_status_error(status, None)),
                }
            }
        }
        for status in &response.failed_statuses {
            if *status == 401 {
                return Err(CalendarError::Unauthorized);
            }
            if *status == 429 || *status == 503 {
                return Err(CalendarError::RateLimited {
                    status: *status,
                    retry_after: None,
                });
            }
            if *status >= 500 {
                return Err(CalendarError::UnexpectedStatus { status: *status });
            }
        }
        let resourcetype = find_prop(response, NS_DAV, "resourcetype");
        let mut type_forbidden = false;
        let mut type_not_found = false;
        let mut type_failed = false;
        for (status, property) in &response.failed_props {
            if property.is(NS_DAV, "resourcetype") {
                match *status {
                    403 => type_forbidden = true,
                    404 => type_not_found = true,
                    _ => type_failed = true,
                }
            }
        }

        if let Some(resourcetype) = resourcetype {
            if type_forbidden {
                return Err(CalendarError::Forbidden);
            }
            if type_failed || type_not_found {
                // The property succeeded and was also reported as failed for
                // the same collection; do not accept the successful copy.
                return Err(CalendarError::IncompleteResponse("missing resourcetype"));
            }
            if resourcetype.child(NS_CALDAV, "calendar").is_none() {
                continue;
            }
        } else {
            if type_failed {
                return Err(CalendarError::IncompleteResponse("missing resourcetype"));
            }
            if type_forbidden || type_not_found {
                if is_home_set_root {
                    return Err(if type_forbidden {
                        CalendarError::Forbidden
                    } else {
                        CalendarError::NotFound
                    });
                }
                // An inaccessible child collection is skipped; no other
                // response without resourcetype can be silently omitted.
                continue;
            }
            return Err(CalendarError::IncompleteResponse("missing resourcetype"));
        }
        let display_name = find_prop(response, NS_DAV, "displayname")
            .map(|node| node.text().trim().to_owned())
            .filter(|name| !name.is_empty());
        if seen.insert(href.as_str().to_owned()) {
            calendars.push(CalendarCollection { href, display_name });
        }
    }
    Ok(calendars)
}
