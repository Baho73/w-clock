use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use w_clock_calendar::{
    CalendarError, CalendarStore, CalendarWeek, Credentials, DavMethod, DiscoveryCompletion,
    HttpResponse, Limits, NaiveDate, RefreshCompletion, Transport, TransportError, Tz, YandexDav,
};

struct Fake {
    responses: Mutex<VecDeque<HttpResponse>>,
    requests: Mutex<Vec<w_clock_calendar::HttpRequest>>,
}

impl Fake {
    fn new(responses: Vec<HttpResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<w_clock_calendar::HttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Transport for Fake {
    fn send(
        &self,
        request: &w_clock_calendar::HttpRequest,
    ) -> Result<HttpResponse, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(TransportError::Other)
    }
}

const PUBLIC_EVENT_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:public-1\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:Sync\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
const PUBLIC_EVENT_HREF: &str = "/calendars/user%40example.test/main/e.ics";

fn discovery_responses() -> Vec<HttpResponse> {
    vec![
        HttpResponse::new(
            207,
            r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>/principal/</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
        ),
        HttpResponse::new(
            207,
            r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/principal/</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>/calendars/</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
        ),
        HttpResponse::new(
            207,
            r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/calendars/main/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Main</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
        ),
    ]
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn multistatus(members: &str) -> String {
    format!(
        "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">{members}</d:multistatus>"
    )
}

fn event_member(href: &str, ics: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
        xml_escape(ics)
    )
}

fn event_report(ics: &str) -> HttpResponse {
    HttpResponse::new(207, multistatus(&event_member(PUBLIC_EVENT_HREF, ics)))
}

#[test]
fn public_transport_seam_discovers_principal_home_and_calendar() {
    let fake = Arc::new(Fake::new(discovery_responses()));
    let transport: Arc<dyn Transport> = fake.clone();
    let credentials = Credentials::new("user@example.test", "application-password").unwrap();
    let client = YandexDav::with_limits(transport, credentials, Limits::default()).unwrap();
    let discovery = client.discover().unwrap();

    assert_eq!(discovery.principal.as_str(), "https://caldav.yandex.ru/principal/");
    assert_eq!(discovery.home_set.as_str(), "https://caldav.yandex.ru/calendars/");
    assert_eq!(discovery.calendars.len(), 1);
    assert_eq!(
        discovery.calendars[0].href.as_str(),
        "https://caldav.yandex.ru/calendars/main/"
    );
    assert_eq!(discovery.calendars[0].display_name.as_deref(), Some("Main"));

    let requests = fake.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| request.method() == DavMethod::Propfind));
    assert_eq!(requests[0].url().as_str(), "https://caldav.yandex.ru/");
    assert_eq!(requests[1].url().as_str(), "https://caldav.yandex.ru/principal/");
    assert_eq!(requests[2].url().as_str(), "https://caldav.yandex.ru/calendars/");
    assert_eq!(requests[2].header("depth"), Some("1"));
    assert!(requests[0].header("authorization").unwrap().starts_with("Basic "));
}

#[test]
fn public_calendar_query_expands_a_week_and_returns_typed_events() {
    let fake = Arc::new(Fake::new(vec![event_report(PUBLIC_EVENT_ICS)]));
    let transport: Arc<dyn Transport> = fake.clone();
    let credentials = Credentials::new("user@example.test", "application-password").unwrap();
    let client = YandexDav::with_limits(transport, credentials, Limits::default()).unwrap();
    let week = w_clock_calendar::CalendarWeek::from_monday(
        w_clock_calendar::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Moscow".parse::<w_clock_calendar::Tz>().unwrap(),
    )
    .unwrap();
    let href = url::Url::parse("https://caldav.yandex.ru/calendars/user%40example.test/main/").unwrap();
    let result = client.calendar_query(&href, &week).unwrap();
    assert_eq!(result.events.len(), 1);
    assert_eq!(result.events[0].title, "Sync");
    assert_eq!(result.events[0].uid, "public-1");

    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method(), DavMethod::Report);
    assert!(String::from_utf8_lossy(requests[0].body()).contains("<C:expand"));
}

#[test]
fn public_path_incomplete_reports_keep_the_previous_snapshot_and_an_empty_success_clears_it() {
    let recurring_ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:public-rrule\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nRRULE:FREQ=HOURLY;COUNT=24\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let ok_data = format!(
        "<d:propstat><d:prop><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>",
        xml_escape(PUBLIC_EVENT_ICS)
    );
    let conflict_data = "<d:propstat><d:prop><c:calendar-data/></d:prop><d:status>HTTP/1.1 409 Conflict</d:status></d:propstat>";
    let contradiction_member = format!(
        "<d:response><d:href>{PUBLIC_EVENT_HREF}</d:href>{ok_data}{conflict_data}</d:response>"
    );

    let mut responses = discovery_responses();
    responses.push(event_report(PUBLIC_EVENT_ICS));
    responses.push(HttpResponse::new(
        207,
        multistatus(&format!(
            "{}{}",
            event_member(PUBLIC_EVENT_HREF, PUBLIC_EVENT_ICS),
            event_member("/calendars/user%40example.test/main/hourly.ics", recurring_ics)
        )),
    ));
    responses.push(HttpResponse::new(207, multistatus(&contradiction_member)));
    responses.push(HttpResponse::new(207, multistatus("")));

    let fake = Arc::new(Fake::new(responses));
    let transport: Arc<dyn Transport> = fake.clone();
    let mut store = CalendarStore::new(transport);
    let profile =
        store.login(Credentials::new("user@example.test", "application-password").unwrap());
    let client = store.client(profile).unwrap();
    let discovered = client.discover().unwrap();
    let ticket = store.begin_discovery(profile, UNIX_EPOCH).unwrap();
    assert_eq!(
        store
            .complete_discovery(ticket, Ok(discovered.clone()), UNIX_EPOCH)
            .unwrap(),
        DiscoveryCompletion::Installed { calendars: 1 }
    );
    let href = discovered.calendars[0].href.clone();
    store.set_selected(profile, &href, true).unwrap();

    let week = CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Moscow".parse::<Tz>().unwrap(),
    )
    .unwrap();
    let t0 = UNIX_EPOCH + Duration::from_secs(10_000);

    let ticket = store.begin_refresh(profile, &href, &week, t0).unwrap();
    let answer = client.calendar_query(ticket.href(), ticket.week()).unwrap();
    assert_eq!(answer.events.len(), 1);
    assert_eq!(
        store.complete(ticket, Ok(answer), t0 + Duration::from_secs(1)).unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    let previous = store.snapshot(profile, &href, &week).unwrap();
    let previous_events = previous.events().to_vec();
    let previous_fetched_at = previous.fetched_at();
    assert_eq!(previous_events.len(), 1);
    assert_eq!(previous_events[0].title, "Sync");
    assert_eq!(previous_fetched_at, t0 + Duration::from_secs(1));

    // An unrevealed recurrence fails the whole calendar; the accepted error
    // leaves the previous snapshot and its fetch time untouched.
    let ticket = store
        .begin_refresh(profile, &href, &week, t0 + Duration::from_secs(2))
        .unwrap();
    let error = client.calendar_query(ticket.href(), ticket.week()).unwrap_err();
    assert_eq!(
        error,
        CalendarError::InvalidCalendar("recurrence properties remain after expand")
    );
    assert_eq!(
        store
            .complete(ticket, Err(error.clone()), t0 + Duration::from_secs(3))
            .unwrap(),
        RefreshCompletion::Failed { error: error.clone() }
    );
    let kept = store.snapshot(profile, &href, &week).unwrap();
    assert_eq!(kept.events(), previous_events.as_slice());
    assert_eq!(kept.fetched_at(), previous_fetched_at);
    let info = store.calendars(profile).unwrap().remove(0);
    assert_eq!(info.last_error, Some(error));
    assert!(info.has_snapshot);

    // The same holds for a successful calendar-data propstat contradicted by
    // a failed status for the same required property.
    let ticket = store
        .begin_refresh(profile, &href, &week, t0 + Duration::from_secs(4))
        .unwrap();
    let error = client.calendar_query(ticket.href(), ticket.week()).unwrap_err();
    assert_eq!(
        error,
        CalendarError::InvalidDavResponse("contradictory calendar-data status")
    );
    assert_eq!(
        store
            .complete(ticket, Err(error.clone()), t0 + Duration::from_secs(5))
            .unwrap(),
        RefreshCompletion::Failed { error: error.clone() }
    );
    let kept = store.snapshot(profile, &href, &week).unwrap();
    assert_eq!(kept.events(), previous_events.as_slice());
    assert_eq!(kept.fetched_at(), previous_fetched_at);
    let info = store.calendars(profile).unwrap().remove(0);
    assert_eq!(info.last_error, Some(error));
    assert!(info.has_snapshot);

    // A complete empty REPORT replaces the events with an empty snapshot and
    // clears the recorded error; the snapshot itself still exists.
    let ticket = store
        .begin_refresh(profile, &href, &week, t0 + Duration::from_secs(6))
        .unwrap();
    let answer = client.calendar_query(ticket.href(), ticket.week()).unwrap();
    assert!(answer.events.is_empty());
    assert_eq!(
        store
            .complete(ticket, Ok(answer), t0 + Duration::from_secs(7))
            .unwrap(),
        RefreshCompletion::Stored { events: 0 }
    );
    let cleared = store.snapshot(profile, &href, &week).unwrap();
    assert!(cleared.events().is_empty());
    assert_eq!(cleared.fetched_at(), t0 + Duration::from_secs(7));
    let info = store.calendars(profile).unwrap().remove(0);
    assert!(info.has_snapshot);
    assert_eq!(info.last_error, None);

    let requests = fake.requests();
    assert_eq!(requests.len(), 7);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.method() == DavMethod::Propfind)
            .count(),
        3
    );
    let reports: Vec<_> = requests
        .iter()
        .filter(|request| request.method() == DavMethod::Report)
        .collect();
    assert_eq!(reports.len(), 4);
    assert!(reports
        .iter()
        .all(|request| request.url().as_str() == href.as_str()));
    assert!(reports
        .iter()
        .all(|request| String::from_utf8_lossy(request.body()).contains("<C:expand")));
}
