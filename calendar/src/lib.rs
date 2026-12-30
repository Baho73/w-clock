//! Isolated, read-only Yandex Calendar (CalDAV) library for W-Clock.
//!
//! T-001 provides the blocking HTTPS boundary, URL policy, and discovery of the
//! principal, calendar home set and calendar collections. T-002 adds REPORT
//! calendar-query with server-side recurrence expansion, IANA week boundaries
//! and typed events for one local week. T-003 adds the in-memory profile,
//! selection and per-collection snapshot store with opaque, generation-bound
//! refresh and discovery tickets.
//!
//! `StoreExport` captures the persistent state as a versioned, validated
//! in-memory value; callers must protect its bytes (for example with DPAPI)
//! before any file write. Import builds a fresh store with new profile ids
//! and no tickets.
//!
//! Nothing here writes user data, logs secrets, or touches `.grace`, the root crate
//! or the clock engine.
//
// START_MODULE_CONTRACT
//   PURPOSE: Discover Yandex CalDAV principal, calendar home set and calendar collections over a bounded, replaceable transport.
//   SCOPE: Fixed HTTPS origin policy, blocking HTTPS transport with OS certificate verification, no redirects, response and time limits, DTD-free XML parsing and discovery.
//   DEPENDS: none
//   LINKS: M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   YandexDav - client with credentials, limits and a replaceable Transport; discovers principal, home set and calendars.
//   YandexDiscovery - validated principal URL, calendar-home-set URL and calendar collections.
//   CalendarCollection - collection href plus optional display name; the href is the identity.
//   Credentials - redacted username and Yandex application password pair.
//   Limits - connect/request timeouts, max response bytes, max href bytes.
//   Transport / HttpsTransport - blocking transport seam and its hardened ureq implementation.
//   HttpRequest / HttpResponse / DavMethod / Depth / RetryAfter - read-only DAV request and typed response shapes.
//   CalendarError / TransportError / UrlRejection - safe public failures without payloads.
//   CalendarWeek - Monday date and IANA time zone with real UTC week boundaries.
//   CalendarEvent / RecurrenceId - one expanded dated instance; UTC interval, all-day dates, flags.
//   CalendarQueryResult - validated events for one week of one calendar collection.
//   parse_calendar_data - parse expanded iCalendar VEVENT data for a week.
//   CalendarStore - in-memory accounts, full calendar lists, selection, week and snapshots.
//   RefreshTicket / RefreshCompletion - opaque request binding and accepted outcome.
//   DiscoveryTicket / DiscoveryCompletion - opaque list request binding and accepted outcome.
//   SnapshotKey / StoredSnapshot / CalendarInfo / StoreError - snapshot state and safe failures.
//   StoreExport - versioned in-memory transfer value with validated import and fresh profile ids.
// END_MODULE_MAP

mod dav;
mod discovery;
mod error;
mod href;
mod ical;
mod query;
mod snapshots;
mod transfer;
mod transport;
mod week;
mod xml;

pub use discovery::{CalendarCollection, Credentials, Limits, YandexDav, YandexDiscovery};
pub use error::{CalendarError, TransportError, UrlRejection};
pub use ical::{parse_calendar_data, CalendarEvent, RecurrenceId, FALLBACK_TITLE};
pub use query::CalendarQueryResult;
pub use snapshots::{
    CalendarInfo, CalendarStore, DiscoveryCompletion, DiscoveryTicket, ProfileId, Provider,
    RefreshCompletion, RefreshTicket, SnapshotKey, StoreError, StoredSnapshot,
};
pub use transfer::{StoreExport, STORE_EXPORT_VERSION};
pub use href::validate_yandex_url;
#[allow(unused_imports)]
pub use href::{YANDEX_BASE_URL, YANDEX_HOST, YANDEX_PORT};
pub use transport::{
    DavMethod, Depth, HttpRequest, HttpResponse, HttpsTransport, RetryAfter, Transport,
};
pub use week::CalendarWeek;

pub use chrono::{DateTime, NaiveDate, Utc};
pub use chrono_tz::Tz;

#[cfg(test)]
mod tests;
