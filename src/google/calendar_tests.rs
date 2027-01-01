//! T-003 Calendar API v3 fixtures. No network, clock, account or real data:
//! every response comes from an in-memory GoogleHttpTransport fake.

use super::calendar::*;
use super::http::{GoogleHttpError, GoogleHttpMethod, GoogleHttpRequest, GoogleHttpResponse, GoogleHttpTransport};
use crate::calendar_sync::coordinator::{GoogleDatedInstance, GoogleInstanceTime};
use crate::calendar_sync::identity::GoogleCalendarId;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use w_clock_calendar::CalendarWeek;

struct FakeTransport {
    responses: Mutex<VecDeque<Result<GoogleHttpResponse, GoogleHttpError>>>,
    requests: Mutex<Vec<GoogleHttpRequest>>,
}

impl FakeTransport {
    fn new(responses: Vec<Result<GoogleHttpResponse, GoogleHttpError>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<GoogleHttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl GoogleHttpTransport for FakeTransport {
    fn send(&self, request: &GoogleHttpRequest) -> Result<GoogleHttpResponse, GoogleHttpError> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected Google Calendar request")
    }
}

fn fixture_reader(responses: Vec<Result<GoogleHttpResponse, GoogleHttpError>>) -> (GoogleCalendarReader, Arc<FakeTransport>) {
    let fake = FakeTransport::new(responses);
    let transport: Arc<dyn GoogleHttpTransport> = fake.clone();
    (GoogleCalendarReader::new(transport), fake)
}

fn limited(
    responses: Vec<Result<GoogleHttpResponse, GoogleHttpError>>,
    limits: GoogleCalendarLimits,
) -> (GoogleCalendarReader, Arc<FakeTransport>) {
    let fake = FakeTransport::new(responses);
    let transport: Arc<dyn GoogleHttpTransport> = fake.clone();
    (
        GoogleCalendarReader::with_limits(transport, limits).expect("valid fixture limits"),
        fake,
    )
}

fn ok(value: Value) -> Result<GoogleHttpResponse, GoogleHttpError> {
    Ok(GoogleHttpResponse::new(200, value.to_string()))
}

fn query(url: &url::Url) -> BTreeMap<String, String> {
    url.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect()
}

fn week(year: i32, month: u32, day: u32, zone: &str) -> CalendarWeek {
    let monday = NaiveDate::from_ymd_opt(year, month, day).unwrap();
    let tz: Tz = zone.parse().unwrap();
    CalendarWeek::from_monday(monday, tz).unwrap()
}

fn moscow_week() -> CalendarWeek {
    week(2026, 10, 26, "Europe/Moscow")
}

fn cal_id(raw: &str) -> GoogleCalendarId {
    GoogleCalendarId::new(raw).unwrap()
}

fn timed(id: &str, start: &str, end: &str) -> Value {
    json!({
        "id": id,
        "summary": id,
        "start": {"dateTime": start},
        "end": {"dateTime": end},
    })
}

fn all_day(id: &str, start: &str, end: &str) -> Value {
    json!({
        "id": id,
        "summary": id,
        "start": {"date": start},
        "end": {"date": end},
    })
}

fn cancelled(id: &str) -> Value {
    json!({"id": id, "status": "cancelled"})
}

fn ids(instances: &[GoogleDatedInstance]) -> Vec<&str> {
    instances.iter().map(|instance| instance.event_id.as_str()).collect()
}

fn by_id<'a>(instances: &'a [GoogleDatedInstance], id: &str) -> &'a GoogleDatedInstance {
    instances
        .iter()
        .find(|instance| instance.event_id.as_str() == id)
        .expect("fixture instance exists")
}

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
}

#[test]
fn calendar_list_reads_all_pages_and_keeps_hidden_and_free_busy_reader() {
    let (reader, transport) = fixture_reader(vec![
        ok(json!({
            "items": [
                {"id": "hidden-a", "summary": "Old", "summaryOverride": "Visible label",
                 "accessRole": "reader", "hidden": true},
                {"id": "busy-b", "summary": "Busy", "accessRole": "freeBusyReader", "selected": false}
            ],
            "nextPageToken": "p2"
        })),
        ok(json!({"items": [], "nextPageToken": "p3"})),
        ok(json!({
            "items": [{"id": "team/a?b%c", "summary": "Main", "accessRole": "owner", "primary": true}]
        })),
    ]);
    let calendars = reader.list_calendars("tok-1").unwrap();
    assert_eq!(calendars.len(), 3);
    assert_eq!(calendars[0].display_name.as_deref(), Some("Visible label"));
    assert!(calendars[0].hidden);
    assert!(calendars[0].can_read_events());
    assert_eq!(calendars[1].access_role, GoogleAccessRole::FreeBusyReader);
    assert!(!calendars[1].can_read_events());
    assert!(!calendars[1].selected);
    assert_eq!(calendars[2].id.as_str(), "team/a?b%c");
    assert!(calendars[2].primary);
    assert!(calendars[2].selected, "Google's selected default is true");

    let requests = transport.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(request.method(), GoogleHttpMethod::Get);
        assert_eq!(request.url().host_str(), Some("www.googleapis.com"));
        assert_eq!(request.url().path(), "/calendar/v3/users/me/calendarList");
        assert_eq!(request.header("Authorization"), Some("Bearer tok-1"));
        assert_eq!(request.header("Accept"), Some("application/json"));
    }
    let first = query(requests[0].url());
    assert_eq!(first.get("showHidden").map(String::as_str), Some("true"));
    assert!(!first.contains_key("pageToken"));
    assert!(!first.contains_key("minAccessRole"));
    let calendar_fields = "nextPageToken,items(id,summary,summaryOverride,accessRole,hidden,selected,primary,deleted,timeZone)";
    assert!(requests.iter().all(|request| {
        query(request.url()).get("fields").map(String::as_str) == Some(calendar_fields)
            && query(request.url()).get("maxResults").map(String::as_str) == Some("250")
    }));
    assert_eq!(query(requests[1].url()).get("pageToken").map(String::as_str), Some("p2"));
    assert_eq!(query(requests[2].url()).get("pageToken").map(String::as_str), Some("p3"));
}

#[test]
fn list_items_are_required_but_an_explicit_empty_array_is_success() {
    let (reader, _) = fixture_reader(vec![ok(json!({"nextPageToken": "p2"}))]);
    assert_eq!(reader.list_calendars("token").unwrap_err(), GoogleCalendarError::MalformedResponse);

    let (reader, _) = fixture_reader(vec![ok(json!({}))]);
    assert_eq!(reader.list_calendars("token").unwrap_err(), GoogleCalendarError::MalformedResponse);

    let (reader, _) = fixture_reader(vec![ok(json!({"items": null}))]);
    assert_eq!(reader.list_calendars("token").unwrap_err(), GoogleCalendarError::MalformedResponse);

    let (reader, _) = fixture_reader(vec![ok(json!({"items": []}))]);
    assert_eq!(reader.list_calendars("token").unwrap(), Vec::<GoogleCalendar>::new());

    let (reader, _) = fixture_reader(vec![ok(json!({"nextPageToken": "x"}))]);
    assert_eq!(
        reader.list_events("token", &cal_id("primary"), moscow_week()).unwrap_err(),
        GoogleCalendarError::MalformedResponse
    );
}

#[test]
fn events_read_every_page_with_exact_week_query_and_safe_id_and_token_encoding() {
    let (reader, transport) = fixture_reader(vec![
        ok(json!({
            "items": [timed("one", "2026-10-27T10:00:00+03:00", "2026-10-27T11:00:00+03:00")],
            "nextPageToken": "tok/1?x=1&y=%2F"
        })),
        ok(json!({"items": [], "nextPageToken": "t3"})),
        ok(json!({
            "items": [timed("two", "2026-10-28T10:00:00+03:00", "2026-10-28T11:00:00+03:00")]
        })),
    ]);
    let got = reader
        .list_events("token-1", &cal_id("team/a?b%c#d.."), moscow_week())
        .unwrap();
    assert_eq!(ids(&got), vec!["one", "two"]);

    let requests = transport.requests();
    assert_eq!(requests.len(), 3);
    let first = requests[0].url();
    let first_query = query(first);
    assert_eq!(first_query.get("singleEvents").map(String::as_str), Some("true"));
    assert_eq!(first_query.get("showDeleted").map(String::as_str), Some("true"));
    assert_eq!(first_query.get("timeMin").map(String::as_str), Some("2026-10-25T21:00:00Z"));
    assert_eq!(first_query.get("timeMax").map(String::as_str), Some("2026-11-01T21:00:00Z"));
    assert_eq!(first_query.get("timeZone").map(String::as_str), Some("Europe/Moscow"));
    let event_fields = "nextPageToken,items(id,status,summary,location,start,end,transparency)";
    assert_eq!(first_query.get("fields").map(String::as_str), Some(event_fields));
    assert_eq!(first_query.get("maxResults").map(String::as_str), Some("350"));
    assert!(requests.iter().all(|request| {
        query(request.url()).get("fields").map(String::as_str) == Some(event_fields)
            && query(request.url()).get("maxResults").map(String::as_str) == Some("350")
    }));
    assert!(!first_query.contains_key("pageToken"));
    assert_eq!(
        first.path(),
        "/calendar/v3/calendars/team%2Fa%3Fb%25c%23d%2E%2E/events"
    );
    assert_eq!(
        query(requests[1].url()).get("pageToken").map(String::as_str),
        Some("tok/1?x=1&y=%2F")
    );
    assert_eq!(query(requests[2].url()).get("pageToken").map(String::as_str), Some("t3"));
    assert!(requests.iter().all(|request| request.header("Authorization") == Some("Bearer token-1")));
}

#[test]
fn dst_week_uses_its_real_utc_boundaries() {
    let (reader, transport) = fixture_reader(vec![ok(json!({"items": []}))]);
    let got = reader
        .list_events("token", &cal_id("primary"), week(2026, 3, 2, "America/New_York"))
        .unwrap();
    assert!(got.is_empty());
    let q = query(transport.requests()[0].url());
    assert_eq!(q.get("timeZone").map(String::as_str), Some("America/New_York"));
    assert_eq!(q.get("timeMin").map(String::as_str), Some("2026-03-02T05:00:00Z"));
    assert_eq!(q.get("timeMax").map(String::as_str), Some("2026-03-09T04:00:00Z"));
    let span = utc(q.get("timeMax").unwrap()) - utc(q.get("timeMin").unwrap());
    assert_eq!(span.num_hours(), 167);
}

#[test]
fn dates_are_half_open_utc_or_local_dates_and_instances_must_overlap_the_week() {
    let items = vec![
        all_day("all-day", "2026-10-26", "2026-10-28"),
        all_day("all-day-before", "2026-10-23", "2026-10-27"),
        all_day("all-day-ending-at-start", "2026-10-23", "2026-10-26"),
        json!({
            "id": "timed-week", "summary": "Week title", "location": "Room 1",
            "status": "tentative", "transparency": "transparent",
            "start": {"dateTime": "2026-10-26T00:30:00+03:00"},
            "end": {"dateTime": "2026-10-26T01:15:00+03:00"}
        }),
        timed("timed-ending-at-start", "2026-10-25T23:00:00+03:00", "2026-10-26T00:00:00+03:00"),
        timed("timed-at-end", "2026-11-02T00:00:00+03:00", "2026-11-02T01:00:00+03:00"),
        timed("timed-before", "2026-10-25T20:00:00Z", "2026-10-25T22:00:00Z"),
        timed("timed-after", "2026-11-01T23:30:00+03:00", "2026-11-02T00:30:00+03:00"),
    ];
    let (reader, _) = fixture_reader(vec![ok(json!({"items": items}))]);
    let got = reader.list_events("token", &cal_id("primary"), moscow_week()).unwrap();
    assert_eq!(
        ids(&got),
        vec!["all-day", "all-day-before", "timed-after", "timed-before", "timed-week"]
    );

    let all_day = by_id(&got, "all-day");
    assert_eq!(
        all_day.time,
        GoogleInstanceTime::LocalDate {
            start_date: NaiveDate::from_ymd_opt(2026, 10, 26).unwrap(),
            end_date: NaiveDate::from_ymd_opt(2026, 10, 28).unwrap(),
        }
    );
    let timed_week = by_id(&got, "timed-week");
    assert_eq!(timed_week.title, "Week title");
    assert_eq!(timed_week.location.as_deref(), Some("Room 1"));
    assert!(timed_week.tentative && timed_week.transparent);
    assert_eq!(
        timed_week.time,
        GoogleInstanceTime::Utc {
            start: utc("2026-10-25T21:30:00Z"),
            end: utc("2026-10-25T22:15:00Z"),
        }
    );
    let before = by_id(&got, "timed-before");
    assert!(!before.tentative && !before.transparent);
    assert_eq!(
        before.time,
        GoogleInstanceTime::Utc {
            start: utc("2026-10-25T20:00:00Z"),
            end: utc("2026-10-25T22:00:00Z"),
        }
    );
    let after = by_id(&got, "timed-after");
    assert_eq!(match after.time {
        GoogleInstanceTime::Utc { end, .. } => end,
        _ => unreachable!(),
    }, utc("2026-11-01T21:30:00Z"), "boundary-crossing interval is not clipped");
}

#[test]
fn cancellation_is_keyed_by_event_id_ignores_ical_uid_and_wins_in_any_page_order() {
    let page_one = json!({
        "items": [
            json!({"id": "dup", "summary": "dup", "iCalUID": "uid-dup",
                   "start": {"dateTime": "2026-10-27T10:00:00Z"},
                   "end": {"dateTime": "2026-10-27T11:00:00Z"}}),
            json!({"id": "cancel-first", "status": "cancelled", "iCalUID": "uid-cf"}),
            json!({"id": "keep-a", "summary": "A", "iCalUID": "shared-uid",
                   "start": {"dateTime": "2026-10-27T10:00:00Z"},
                   "end": {"dateTime": "2026-10-27T11:00:00Z"}}),
            json!({"id": "other-cancel", "status": "cancelled", "iCalUID": "shared-uid"}),
            timed("cancel-dated", "2026-10-27T12:00:00Z", "2026-10-27T13:00:00Z")
        ],
        "nextPageToken": "second"
    });
    let page_two = json!({
        "items": [
            json!({"id": "dup", "status": "cancelled", "iCalUID": "uid-other"}),
            timed("cancel-first", "2026-10-27T10:00:00Z", "2026-10-27T11:00:00Z"),
            json!({"id": "keep-b", "summary": "B", "iCalUID": "shared-uid",
                   "start": {"dateTime": "2026-10-28T10:00:00Z"},
                   "end": {"dateTime": "2026-10-28T11:00:00Z"}}),
            json!({"id": "cancel-dated", "status": "cancelled",
                   "start": {"dateTime": "2026-10-27T12:00:00Z"},
                   "end": {"dateTime": "2026-10-27T13:00:00Z"}})
        ]
    });
    let (reader, _) = fixture_reader(vec![ok(page_one), ok(page_two)]);
    let got = reader.list_events("token", &cal_id("primary"), moscow_week()).unwrap();
    assert_eq!(ids(&got), vec!["keep-a", "keep-b"]);
    assert_eq!(by_id(&got, "keep-a").title, "A");
}

fn calendar_error(responses: Vec<Result<GoogleHttpResponse, GoogleHttpError>>) -> GoogleCalendarError {
    let (reader, _) = fixture_reader(responses);
    reader.list_calendars("token").unwrap_err()
}

#[test]
fn http_failures_are_classified_and_quota_is_not_access_loss() {
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(401, "{}"))]),
        GoogleCalendarError::Unauthorized
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(404, ""))]),
        GoogleCalendarError::NotFound
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(400, ""))]),
        GoogleCalendarError::UnexpectedStatus(400)
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(500, ""))]),
        GoogleCalendarError::Server { status: 500, retry_after: None }
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(503, "").with_retry_after("3"))]),
        GoogleCalendarError::Server {
            status: 503,
            retry_after: Some(GoogleRetryAfter::Seconds(3))
        }
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(429, "").with_retry_after("120"))]),
        GoogleCalendarError::RateLimited { retry_after: Some(GoogleRetryAfter::Seconds(120)) }
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(429, "").with_retry_after("soon"))]),
        GoogleCalendarError::RateLimited { retry_after: None }
    );
    let at = DateTime::parse_from_rfc2822("Wed, 21 Oct 2015 07:28:00 GMT")
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(429, "").with_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"))]),
        GoogleCalendarError::RateLimited { retry_after: Some(GoogleRetryAfter::At(at)) }
    );
    assert_eq!(
        calendar_error(vec![Err(GoogleHttpError::Timeout)]),
        GoogleCalendarError::Transport(GoogleHttpError::Timeout)
    );
}

#[test]
fn forbidden_body_reasons_split_quota_from_access_loss_and_unknown() {
    let quota = json!({"error": {"code": 403, "status": "PERMISSION_DENIED",
        "errors": [{"reason": "userRateLimitExceeded"}]}});
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(403, quota.to_string()).with_retry_after("7"))]),
        GoogleCalendarError::QuotaExceeded { retry_after: Some(GoogleRetryAfter::Seconds(7)) }
    );
    let details = json!({"error": {"code": 403, "status": "RESOURCE_EXHAUSTED",
        "details": [{"reason": "RATE_LIMIT_EXCEEDED"}]}});
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(403, details.to_string()))]),
        GoogleCalendarError::QuotaExceeded { retry_after: None }
    );
    let daily = json!({"error": {"code": 403, "status": "PERMISSION_DENIED",
        "errors": [{"reason": "dailyLimitExceeded"}]}});
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(403, daily.to_string()))]),
        GoogleCalendarError::QuotaExceeded { retry_after: None }
    );
    let forbidden = json!({"error": {"code": 403, "status": "PERMISSION_DENIED",
        "errors": [{"reason": "forbidden"}]}});
    assert_eq!(calendar_error(vec![Ok(GoogleHttpResponse::new(403, forbidden.to_string()))]), GoogleCalendarError::AccessLost);
    let insufficient = json!({"error": {"code": 403,
        "errors": [{"reason": "insufficientPermissions"}]}});
    assert_eq!(calendar_error(vec![Ok(GoogleHttpResponse::new(403, insufficient.to_string()))]), GoogleCalendarError::AccessLost);
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(403, "not json"))]),
        GoogleCalendarError::Forbidden
    );
    assert_eq!(
        calendar_error(vec![Ok(GoogleHttpResponse::new(403, "{}"))]),
        GoogleCalendarError::Forbidden
    );
}

#[test]
fn page_limits_cycles_and_item_limits_stop_without_extra_requests() {
    let limits = GoogleCalendarLimits { max_pages: 2, ..GoogleCalendarLimits::default() };
    let (reader, transport) = limited(
        vec![
            ok(json!({"items": [], "nextPageToken": "a"})),
            ok(json!({"items": [], "nextPageToken": "b"})),
        ],
        limits,
    );
    assert_eq!(
        reader.list_calendars("token").unwrap_err(),
        GoogleCalendarError::TooManyPages { limit: 2 }
    );
    assert_eq!(transport.requests().len(), 2);

    let (reader, transport) = fixture_reader(vec![
        ok(json!({"items": [], "nextPageToken": "loop"})),
        ok(json!({"items": [], "nextPageToken": "loop"})),
    ]);
    assert_eq!(reader.list_calendars("token").unwrap_err(), GoogleCalendarError::PaginationCycle);
    assert_eq!(transport.requests().len(), 2);

    let limits = GoogleCalendarLimits { max_items: 1, ..GoogleCalendarLimits::default() };
    let (reader, transport) = limited(
        vec![ok(json!({"items": [{"id": "a"}, {"id": "b"}]}))],
        limits,
    );
    assert_eq!(
        reader.list_calendars("token").unwrap_err(),
        GoogleCalendarError::TooManyItems { limit: 1 }
    );
    assert_eq!(transport.requests().len(), 1);
}

#[test]
fn response_size_token_and_request_limits_are_enforced() {
    let limits = GoogleCalendarLimits { max_response_bytes: 10, ..GoogleCalendarLimits::default() };
    let (reader, transport) = limited(vec![ok(json!({"items": []}))], limits);
    assert_eq!(
        reader.list_calendars("token").unwrap_err(),
        GoogleCalendarError::ResponseTooLarge { limit: 10 }
    );
    assert_eq!(transport.requests().len(), 1);

    let limits = GoogleCalendarLimits { max_page_token_bytes: 4, ..GoogleCalendarLimits::default() };
    let (reader, transport) = limited(
        vec![ok(json!({"items": [], "nextPageToken": "12345"}))],
        limits,
    );
    assert_eq!(reader.list_calendars("token").unwrap_err(), GoogleCalendarError::MalformedResponse);
    assert_eq!(transport.requests().len(), 1);

    let (reader, transport) = fixture_reader(vec![ok(json!({"items": [], "nextPageToken": ""}))]);
    assert_eq!(reader.list_calendars("token").unwrap_err(), GoogleCalendarError::MalformedResponse);
    assert_eq!(transport.requests().len(), 1);

    let (reader, transport) = fixture_reader(vec![]);
    assert_eq!(reader.list_calendars("has space").unwrap_err(), GoogleCalendarError::InvalidRequest);
    assert_eq!(reader.list_calendars("").unwrap_err(), GoogleCalendarError::InvalidRequest);
    assert!(transport.requests().is_empty());

    let transport: Arc<dyn GoogleHttpTransport> = FakeTransport::new(vec![]);
    let invalid = GoogleCalendarLimits { max_pages: 0, ..GoogleCalendarLimits::default() };
    assert_eq!(
        GoogleCalendarReader::with_limits(transport, invalid).err(),
        Some(GoogleCalendarError::InvalidRequest)
    );
}

#[test]
fn opaque_ids_are_one_segment_and_dot_segments_are_refused_before_any_request() {
    let (reader, transport) = fixture_reader(vec![ok(json!({"items": []}))]);
    reader
        .list_events("token", &cal_id("a/b?c%d#e"), moscow_week())
        .unwrap();
    let path = transport.requests()[0].url().path().to_string();
    assert_eq!(path, "/calendar/v3/calendars/a%2Fb%3Fc%25d%23e/events");

    for id in [".", ".."] {
        let (reader, transport) = fixture_reader(vec![]);
        assert_eq!(
            reader.list_events("token", &cal_id(id), moscow_week()).unwrap_err(),
            GoogleCalendarError::InvalidCalendarId
        );
        assert!(transport.requests().is_empty());
    }

    let (reader, transport) = fixture_reader(vec![ok(json!({"items": []}))]);
    reader.list_events("token", &cal_id("../other"), moscow_week()).unwrap();
    let path = transport.requests()[0].url().path().to_string();
    assert_eq!(path, "/calendar/v3/calendars/%2E%2E%2Fother/events");
}

fn event_error(items: Vec<Value>) -> GoogleCalendarError {
    let (reader, _) = fixture_reader(vec![ok(json!({"items": items}))]);
    reader
        .list_events("token", &cal_id("primary"), moscow_week())
        .unwrap_err()
}

#[test]
fn malformed_event_shapes_are_rejected() {
    assert_eq!(event_error(vec![json!({
        "summary": "no id",
        "start": {"dateTime": "2026-10-27T10:00:00+03:00"},
        "end": {"dateTime": "2026-10-27T11:00:00+03:00"}
    })]), GoogleCalendarError::MalformedResponse);
    assert_eq!(event_error(vec![json!({"id": "no-dates"})]), GoogleCalendarError::MalformedResponse);
    assert_eq!(event_error(vec![json!({
        "id": "mixed",
        "start": {"date": "2026-10-27"},
        "end": {"dateTime": "2026-10-27T11:00:00Z"}
    })]), GoogleCalendarError::MalformedResponse);
    assert_eq!(event_error(vec![json!({
        "id": "bad-date",
        "start": {"date": "2026-13-40"},
        "end": {"date": "2026-13-41"}
    })]), GoogleCalendarError::MalformedResponse);
    assert_eq!(event_error(vec![json!({
        "id": "no-offset",
        "start": {"dateTime": "2026-10-27T10:00:00"},
        "end": {"dateTime": "2026-10-27T11:00:00Z"}
    })]), GoogleCalendarError::MalformedResponse);
    assert_eq!(event_error(vec![json!({
        "id": "backwards",
        "start": {"dateTime": "2026-10-27T11:00:00Z"},
        "end": {"dateTime": "2026-10-27T10:00:00Z"}
    })]), GoogleCalendarError::MalformedResponse);
    assert_eq!(event_error(vec![json!({"id": "no-end", "start": {"date": "2026-10-27"}})]),
        GoogleCalendarError::MalformedResponse);
}

#[test]
fn only_http_200_is_a_complete_page_and_second_page_206_is_an_error() {
    let (reader, transport) = fixture_reader(vec![
        ok(json!({"items": [], "nextPageToken": "next"})),
        Ok(GoogleHttpResponse::new(206, json!({"items": []}).to_string())),
    ]);
    assert_eq!(
        reader.list_calendars("token").unwrap_err(),
        GoogleCalendarError::UnexpectedStatus(206)
    );
    assert_eq!(transport.requests().len(), 2);

    let (reader, transport) = fixture_reader(vec![
        ok(json!({"items": [], "nextPageToken": "next"})),
        Ok(GoogleHttpResponse::new(206, json!({"items": []}).to_string())),
    ]);
    assert_eq!(
        reader.list_events("token", &cal_id("primary"), moscow_week()).unwrap_err(),
        GoogleCalendarError::UnexpectedStatus(206)
    );
    assert_eq!(transport.requests().len(), 2);
}

#[test]
fn duplicate_calendar_id_across_pages_is_rejected_including_conflicting_roles() {
    let (reader, transport) = fixture_reader(vec![
        ok(json!({
            "items": [{"id": "same-id", "summary": "First", "accessRole": "reader"}],
            "nextPageToken": "p2"
        })),
        ok(json!({
            "items": [{"id": "same-id", "summary": "Second", "accessRole": "owner"}]
        })),
    ]);
    assert_eq!(
        reader.list_calendars("token").unwrap_err(),
        GoogleCalendarError::DuplicateCalendarId
    );
    assert_eq!(transport.requests().len(), 2);

    let (reader, _) = fixture_reader(vec![ok(json!({
        "items": [{"id": "twice"}, {"id": "twice"}]
    }))]);
    assert_eq!(
        reader.list_calendars("token").unwrap_err(),
        GoogleCalendarError::DuplicateCalendarId
    );
}
