//! DAV multistatus parsing. Properties are accepted only from successful
//! propstat blocks; response-level and property-level failures stay visible.

use crate::error::CalendarError;
use crate::xml::{parse_document, Element, XmlError};

pub(crate) const NS_DAV: &str = "DAV:";
pub(crate) const NS_CALDAV: &str = "urn:ietf:params:xml:ns:caldav";

pub(crate) struct DavResponse {
    pub(crate) href: String,
    pub(crate) status: Option<u16>,
    pub(crate) ok_props: Vec<Element>,
    pub(crate) failed_statuses: Vec<u16>,
    /// Properties named by a non-2xx propstat, together with that block's
    /// status. Lets discovery tell a refused required property from an
    /// absent optional one without consulting the aggregate statuses.
    pub(crate) failed_props: Vec<(u16, Element)>,
}

/// Parsed DAV multistatus plus completeness markers that must not be ignored.
pub(crate) struct Multistatus {
    pub(crate) responses: Vec<DavResponse>,
    /// The document contains a server result-limit marker: `DAV:limit`,
    /// `CALDAV:limit` or `number-of-matches-within-limits`. The listed
    /// responses can be only a prefix of the real result.
    pub(crate) limit_marker: bool,
    /// A `DAV:error` element sits at the multistatus or response level.
    pub(crate) error_marker: bool,
}

pub(crate) fn parse_multistatus(body: &[u8]) -> Result<Multistatus, CalendarError> {
    let root = parse_document(body).map_err(|error| match error {
        XmlError::Malformed => CalendarError::XmlMalformed,
        XmlError::DtdForbidden => CalendarError::XmlDtdForbidden,
        XmlError::TooComplex => CalendarError::XmlTooComplex,
    })?;
    if !root.is(NS_DAV, "multistatus") {
        return Err(CalendarError::NotMultistatus);
    }

    let mut limit_marker = has_limit_marker(&root);
    let mut error_marker = root.child(NS_DAV, "error").is_some();
    let mut responses = Vec::new();
    for response in root.children(NS_DAV, "response") {
        let mut href_nodes = response.children(NS_DAV, "href");
        let href = match (href_nodes.next(), href_nodes.next()) {
            (Some(href), None) => href.text().trim().to_owned(),
            _ => return Err(CalendarError::InvalidDavResponse("response href")),
        };
        if href.is_empty() {
            return Err(CalendarError::InvalidDavResponse("empty response href"));
        }

        let status = match response.child(NS_DAV, "status") {
            Some(node) => Some(parse_dav_status(node.text())?),
            None => None,
        };

        if response.child(NS_DAV, "error").is_some() {
            error_marker = true;
        }

        let mut ok_props = Vec::new();
        let mut failed_statuses = Vec::new();
        let mut failed_props = Vec::new();
        let mut propstat_count = 0usize;
        for propstat in response.children(NS_DAV, "propstat") {
            propstat_count += 1;
            let prop = propstat
                .child(NS_DAV, "prop")
                .ok_or(CalendarError::InvalidDavResponse("propstat prop"))?;
            let status_node = propstat
                .child(NS_DAV, "status")
                .ok_or(CalendarError::InvalidDavResponse("propstat status"))?;
            let propstat_status = parse_dav_status(status_node.text())?;
            if (200..300).contains(&propstat_status) {
                ok_props.extend(prop.children.iter().cloned());
            } else {
                failed_statuses.push(propstat_status);
                failed_props.extend(
                    prop.children
                        .iter()
                        .cloned()
                        .map(|property| (propstat_status, property)),
                );
            }
        }
        if status.is_none() && propstat_count == 0 {
            return Err(CalendarError::InvalidDavResponse("response status"));
        }

        responses.push(DavResponse {
            href,
            status,
            ok_props,
            failed_statuses,
            failed_props,
        });
    }
    // A server may put a limit marker next to responses without wrapping it
    // in a failed response; the scan above sees it anywhere in the document.
    if !limit_marker {
        limit_marker = responses.iter().any(|response| {
            response.ok_props.iter().any(has_limit_marker)
                || response.failed_statuses.contains(&507)
        });
    }
    Ok(Multistatus {
        responses,
        limit_marker,
        error_marker,
    })
}

/// True when `element` is or contains a server result-limit marker.
pub(crate) fn has_limit_marker(element: &Element) -> bool {
    if element.local == "number-of-matches-within-limits" {
        return true;
    }
    if element.local == "limit" && (element.ns == NS_DAV || element.ns == NS_CALDAV) {
        return true;
    }
    element.children.iter().any(has_limit_marker)
}

/// True when a non-2xx error body names the DAV result-limit precondition.
pub(crate) fn error_body_has_limit_marker(body: &[u8]) -> bool {
    match parse_document(body) {
        Ok(root) => has_limit_marker(&root),
        Err(_) => false,
    }
}

fn parse_dav_status(text: &str) -> Result<u16, CalendarError> {
    let mut parts = text.split_whitespace();
    let protocol = parts
        .next()
        .ok_or(CalendarError::InvalidDavResponse("empty DAV status"))?;
    if !protocol.starts_with("HTTP/") {
        return Err(CalendarError::InvalidDavResponse("DAV status protocol"));
    }
    let code = parts
        .next()
        .ok_or(CalendarError::InvalidDavResponse("DAV status code"))?
        .parse::<u16>()
        .map_err(|_| CalendarError::InvalidDavResponse("DAV status code"))?;
    if !(100..=599).contains(&code) {
        return Err(CalendarError::InvalidDavResponse("DAV status code"));
    }
    Ok(code)
}
