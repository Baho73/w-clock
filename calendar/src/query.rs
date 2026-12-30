//! REPORT calendar-query with server-side recurrence expansion for one week.
//!
//! The request carries CALDAV:expand for the exact UTC boundaries of a local
//! IANA week. A syntactically valid but incomplete answer (limit marker,
//! missing calendar-data, failed member, or an unexpanded recurrence) fails the
//! whole calendar; an empty multistatus is a complete empty answer. Candidates
//! from every response's calendar-data are merged across the whole REPORT
//! before duplicate, exception, cancellation and week filtering.
//
// START_MODULE_CONTRACT
//   PURPOSE: Request and validate expanded VEVENT data for one calendar collection and one local week.
//   SCOPE: REPORT calendar-query request shape, href policy, completeness of multistatus and typed events.
//   DEPENDS: none
//   LINKS: M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarQueryResult - validated events for one week of one calendar collection.
//   YandexDav::calendar_query - REPORT calendar-query with CALDAV:expand for CalendarWeek.
//   build_calendar_query_body - XML request body for the expand query.
// END_MODULE_MAP

use std::fmt;

use url::Url;

use crate::dav::{error_body_has_limit_marker, parse_multistatus, NS_CALDAV};
use crate::discovery::{http_status_error, YandexDav};
use crate::error::{CalendarError, TransportError, UrlRejection};
use crate::href::{resolve_yandex_href, validate_yandex_url};
use crate::ical::{parse_calendar_data_documents, CalendarEvent};
use crate::transport::{DavMethod, Depth};
use crate::week::CalendarWeek;

const RESULT_LIMIT: &str = "result limit exceeded";
const MISSING_CALENDAR_DATA: &str = "missing calendar-data";
const UNEXPECTED_DAV_ERROR: &str = "DAV error element";

/// Complete validated answer for one local week of one calendar collection.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarQueryResult {
    /// The exact local week and UTC boundaries the query asked for.
    pub week: CalendarWeek,
    /// Expanded instances intersecting the week, sorted by start.
    pub events: Vec<CalendarEvent>,
}

impl fmt::Debug for CalendarQueryResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarQueryResult")
            .field("week", &self.week)
            .field("events", &self.events.len())
            .finish()
    }
}

impl YandexDav {
    /// Ask one calendar collection for all expanded VEVENT instances that
    /// intersect `week` (`REPORT calendar-query`, `Depth: 1`).
    ///
    /// The collection href is checked against the fixed Yandex HTTPS origin
    /// (and the href byte cap) before the transport is called. Every href in
    /// the response is checked the same way before it is even looked at.
    ///
    /// A successful empty multistatus yields `events: []`. Any limit marker,
    /// missing calendar-data, failed propstat or unexpanded recurrence is an
    /// error for the whole calendar: callers must keep the previous snapshot.
    pub fn calendar_query(
        &self,
        calendar_href: &Url,
        week: &CalendarWeek,
    ) -> Result<CalendarQueryResult, CalendarError> {
        validate_yandex_url(calendar_href).map_err(CalendarError::InvalidUrl)?;
        if calendar_href.as_str().len() > self.limits.max_href_bytes {
            return Err(CalendarError::InvalidUrl(UrlRejection::TooLong));
        }

        let body = build_calendar_query_body(week);
        let request = self.request(
            DavMethod::Report,
            calendar_href,
            Some(Depth::One),
            body.as_bytes(),
        );
        let response = self.transport.send(&request).map_err(CalendarError::Transport)?;

        if response.status == 507 {
            return Err(CalendarError::IncompleteResponse(RESULT_LIMIT));
        }
        if response.status != 207 && response.status != 200 {
            if error_body_has_limit_marker(&response.body) {
                return Err(CalendarError::IncompleteResponse(RESULT_LIMIT));
            }
            return Err(http_status_error(response.status, response.retry_after));
        }
        if response.body.len() > self.limits.max_response_bytes {
            return Err(CalendarError::Transport(TransportError::ResponseTooLarge {
                limit: self.limits.max_response_bytes,
            }));
        }

        let multistatus = parse_multistatus(&response.body)?;
        if multistatus.limit_marker {
            return Err(CalendarError::IncompleteResponse(RESULT_LIMIT));
        }

        // calendar-data text of every response in this one REPORT: a calendar
        // collection only, never another calendar or account.
        let mut documents: Vec<&str> = Vec::new();
        for member in &multistatus.responses {
            // The href policy is checked for every member, before its status
            // or data is interpreted (an invalid href never stays unnoticed).
            resolve_yandex_href(calendar_href, member.href.trim(), self.limits.max_href_bytes)
                .map_err(CalendarError::InvalidUrl)?;

            if let Some(status) = member.status {
                if !(200..300).contains(&status) {
                    return Err(member_status_error(status));
                }
            }
            for &status in &member.failed_statuses {
                match status {
                    401 => return Err(CalendarError::Unauthorized),
                    429 | 503 => {
                        return Err(CalendarError::RateLimited {
                            status,
                            retry_after: None,
                        })
                    }
                    507 => return Err(CalendarError::IncompleteResponse(RESULT_LIMIT)),
                    500..=599 => return Err(CalendarError::UnexpectedStatus { status }),
                    _ => {}
                }
            }
            // calendar-data is the required property of this REPORT. A 403
            // against that property is a refusal (even next to a successful
            // propstat); a refused or absent optional getetag is not. Other
            // statuses and response-level failures are already handled above.
            if member.failed_props.iter().any(|(status, property)| {
                *status == 403 && property.is(NS_CALDAV, "calendar-data")
            }) {
                return Err(CalendarError::Forbidden);
            }

            let mut calendar_data = member
                .ok_props
                .iter()
                .filter(|property| property.is(NS_CALDAV, "calendar-data"));
            let Some(data) = calendar_data.next() else {
                return Err(CalendarError::IncompleteResponse(MISSING_CALENDAR_DATA));
            };
            if calendar_data.next().is_some() {
                return Err(CalendarError::InvalidDavResponse(
                    "multiple calendar-data properties",
                ));
            }
            // A successful calendar-data propstat must not coexist with a
            // failed propstat for the same required property (404/409
            // included). Statuses with account/transient meaning and 403 were
            // already handled above. The optional getetag is deliberately not
            // part of this check: its 403/404/409 is only an absent property.
            if member
                .failed_props
                .iter()
                .any(|(_, property)| property.is(NS_CALDAV, "calendar-data"))
            {
                return Err(CalendarError::InvalidDavResponse(
                    "contradictory calendar-data status",
                ));
            }
            documents.push(data.text());
        }

        if multistatus.error_marker {
            return Err(CalendarError::IncompleteResponse(UNEXPECTED_DAV_ERROR));
        }

        // parse_calendar_data_documents already sorts by start, end, uid, title.
        let events =
            parse_calendar_data_documents(&documents, week, Some(self.owner.as_str()))?;
        Ok(CalendarQueryResult {
            week: *week,
            events,
        })
    }
}

fn member_status_error(status: u16) -> CalendarError {
    if status == 507 {
        CalendarError::IncompleteResponse(RESULT_LIMIT)
    } else {
        http_status_error(status, None)
    }
}

/// Build the XML body of the calendar-query REPORT.
///
/// `expand` uses the exact UTC week boundaries (CALDAV:expand start inclusive,
/// end exclusive). The VEVENT time-range filter asks for the same interval.
fn build_calendar_query_body(week: &CalendarWeek) -> String {
    let start = week.start_utc().format("%Y%m%dT%H%M%SZ");
    let end = week.end_utc().format("%Y%m%dT%H%M%SZ");
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
            "<C:calendar-query xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">",
            "<D:prop><D:getetag/>",
            "<C:calendar-data><C:expand start=\"{start}\" end=\"{end}\"/></C:calendar-data>",
            "</D:prop>",
            "<C:filter><C:comp-filter name=\"VCALENDAR\"><C:comp-filter name=\"VEVENT\">",
            "<C:time-range start=\"{start}\" end=\"{end}\"/>",
            "</C:comp-filter></C:comp-filter></C:filter>",
            "</C:calendar-query>"
        ),
        start = start,
        end = end
    )
}
