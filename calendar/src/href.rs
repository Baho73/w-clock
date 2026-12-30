//! One URL policy for every outbound CalDAV request.

use url::Url;

use crate::error::UrlRejection;

/// The only allowed CalDAV host.
pub const YANDEX_HOST: &str = "caldav.yandex.ru";
/// The only allowed CalDAV port.
pub const YANDEX_PORT: u16 = 443;
/// The discovery origin. Paths are used only as a discovery starting point.
pub const YANDEX_BASE_URL: &str = "https://caldav.yandex.ru/";

/// Check the fixed origin policy. Errors contain only a reason category.
pub fn validate_yandex_url(url: &Url) -> Result<(), UrlRejection> {
    if url.scheme() != "https" {
        return Err(UrlRejection::Scheme);
    }
    if url.host_str() != Some(YANDEX_HOST) {
        return Err(UrlRejection::Host);
    }
    if url.port_or_known_default() != Some(YANDEX_PORT) {
        return Err(UrlRejection::Port);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UrlRejection::UserInfo);
    }
    if url.query().is_some() {
        return Err(UrlRejection::Query);
    }
    if url.fragment().is_some() {
        return Err(UrlRejection::Fragment);
    }
    Ok(())
}

/// Resolve a multistatus href against the request that returned it, then enforce
/// the same origin policy before the URL can be used in any request.
pub(crate) fn resolve_yandex_href(
    base: &Url,
    raw: &str,
    max_bytes: usize,
) -> Result<Url, UrlRejection> {
    if raw.is_empty() {
        return Err(UrlRejection::Empty);
    }
    if raw.len() > max_bytes {
        return Err(UrlRejection::TooLong);
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(UrlRejection::ControlCharacter);
    }
    if raw.contains('\\') {
        return Err(UrlRejection::Backslash);
    }
    validate_yandex_url(base)?;
    let joined = base.join(raw).map_err(|_| UrlRejection::Unparseable)?;
    if joined.as_str().len() > max_bytes {
        return Err(UrlRejection::TooLong);
    }
    validate_yandex_url(&joined)?;
    Ok(joined)
}

pub(crate) fn yandex_base_url() -> Url {
    // The literal is a compile-time constant covered by the unit tests.
    Url::parse(YANDEX_BASE_URL).expect("the built-in Yandex origin is a valid URL")
}
