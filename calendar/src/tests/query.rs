use std::time::{Duration, UNIX_EPOCH};

use chrono::TimeZone;
use chrono_tz::Tz;
use url::Url;

use crate::tests::support::{multistatus, ok, ScriptedTransport, SharedTransport, PASSWORD, USER};
use crate::{
    CalendarError, CalendarWeek, Credentials, DavMethod, HttpResponse, Limits, RetryAfter,
    TransportError, UrlRejection, YandexDav,
};

const CALENDAR: &str = "https://caldav.yandex.ru/calendars/user%40example.test/work/";
const EVENT_HREF: &str = "/calendars/user%40example.test/work/event.ics";

fn date(year: i32, month: u32, day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn zone(name: &str) -> Tz {
    name.parse().unwrap()
}

fn moscow() -> CalendarWeek {
    CalendarWeek::from_monday(date(2026, 12, 28), zone("Europe/Moscow")).unwrap()
}

fn calendar_url() -> Url {
    Url::parse(CALENDAR).unwrap()
}

fn client(transport: SharedTransport) -> YandexDav {
    YandexDav::new(transport, Credentials::new(USER, PASSWORD).unwrap())
}

fn xml_escape(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(ch),
        }
    }
    output
}

fn data_response(href: &str, ics: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>etag-1</d:getetag><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
        xml_escape(ics)
    )
}

fn simple_ics(summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u-{summary}\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn single_event_response() -> Vec<u8> {
    multistatus(&data_response(EVENT_HREF, &simple_ics("Sync")))
}

fn run_one(body: Vec<u8>) -> Result<crate::CalendarQueryResult, CalendarError> {
    let transport = ScriptedTransport::new(vec![ok(body)]);
    client(transport).calendar_query(&calendar_url(), &moscow())
}

#[test]
fn report_calendar_query_expands_the_real_local_week() {
    let transport = ScriptedTransport::new(vec![ok(multistatus(""))]);
    let client = client(transport.clone());
    let week = moscow();
    let result = client.calendar_query(&calendar_url(), &week).unwrap();
    assert!(result.events.is_empty());
    assert_eq!(result.week, week);

    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method(), DavMethod::Report);
    assert_eq!(request.url().as_str(), CALENDAR);
    assert_eq!(request.header("depth"), Some("1"));
    assert_eq!(
        request.header("content-type"),
        Some("application/xml; charset=utf-8")
    );
    assert!(request
        .header("authorization")
        .is_some_and(|value| value.starts_with("Basic ")));
    let body = std::str::from_utf8(request.body()).unwrap();
    assert!(body.contains("<C:calendar-query"));
    assert!(body.contains("<C:expand start=\"20261227T210000Z\" end=\"20270103T210000Z\"/>"));
    assert!(body.contains("<C:time-range start=\"20261227T210000Z\" end=\"20270103T210000Z\"/>"));
    assert!(body.contains("<C:comp-filter name=\"VCALENDAR\">"));
    assert!(body.contains("<C:comp-filter name=\"VEVENT\">"));
    assert!(body.contains("<D:getetag/>"));
    assert!(!body.contains("RRULE"));
    assert_eq!(body.matches("20261227T210000Z").count(), 2);
    assert_eq!(body.matches("20270103T210000Z").count(), 2);

    let request_debug = format!("{request:?}");
    for sensitive in [USER, PASSWORD, "user%40example.test", "work/"] {
        assert!(!request_debug.contains(sensitive), "{sensitive}");
    }
}

#[test]
fn dst_weeks_are_sent_with_their_167_and_169_hour_boundaries() {
    for (monday, start, end) in [
        ((2026, 3, 2), "20260302T050000Z", "20260309T040000Z"),
        ((2026, 10, 26), "20261026T040000Z", "20261102T050000Z"),
    ] {
        let week = CalendarWeek::from_monday(date(monday.0, monday.1, monday.2), zone("America/New_York")).unwrap();
        let transport = ScriptedTransport::new(vec![ok(multistatus(""))]);
        client(transport.clone())
            .calendar_query(&calendar_url(), &week)
            .unwrap();
        let body = String::from_utf8(transport.requests()[0].body().to_vec()).unwrap();
        assert!(body.contains(&format!("<C:expand start=\"{start}\" end=\"{end}\"/>")));
        assert!(body.contains(&format!("<C:time-range start=\"{start}\" end=\"{end}\"/>")));
    }
}

#[test]
fn href_is_checked_before_any_transport_call() {
    let cases = [
        ("http://caldav.yandex.ru/calendars/a/", UrlRejection::Scheme),
        ("https://evil.test/calendars/a/", UrlRejection::Host),
        ("https://caldav.yandex.ru:444/calendars/a/", UrlRejection::Port),
        ("https://u:p@caldav.yandex.ru/calendars/a/", UrlRejection::UserInfo),
        ("https://caldav.yandex.ru/calendars/a/?x=1", UrlRejection::Query),
        ("https://caldav.yandex.ru/calendars/a/#frag", UrlRejection::Fragment),
    ];
    for (candidate, expected) in cases {
        let transport = ScriptedTransport::new(Vec::<Result<HttpResponse, TransportError>>::new());
        let error = client(transport.clone())
            .calendar_query(&Url::parse(candidate).unwrap(), &moscow())
            .unwrap_err();
        assert_eq!(error, CalendarError::InvalidUrl(expected), "{candidate}");
        assert_eq!(transport.request_count(), 0, "{candidate}");
    }

    let too_long = Url::parse(&format!(
        "https://caldav.yandex.ru/{}/",
        "a".repeat(5000)
    ))
    .unwrap();
    let transport = ScriptedTransport::new(Vec::<Result<HttpResponse, TransportError>>::new());
    assert_eq!(
        client(transport.clone())
            .calendar_query(&too_long, &moscow())
            .unwrap_err(),
        CalendarError::InvalidUrl(UrlRejection::TooLong)
    );
    assert_eq!(transport.request_count(), 0);
}

#[test]
fn a_valid_empty_multistatus_is_a_complete_empty_answer() {
    for body in [
        b"<d:multistatus xmlns:d=\"DAV:\"/>".to_vec(),
        b"<d:multistatus xmlns:d=\"DAV:\"></d:multistatus>".to_vec(),
    ] {
        let result = run_one(body).unwrap();
        assert!(result.events.is_empty());
    }
}

#[test]
fn server_result_limit_markers_never_pass_as_a_complete_answer() {
    let limited = format!(
        "{}<d:limit><d:nresults>2</d:nresults></d:limit>",
        data_response(EVENT_HREF, &simple_ics("Sync"))
    );
    let caldav_limit = format!(
        "{}<c:limit><c:nresults>2</c:nresults></c:limit>",
        data_response(EVENT_HREF, &simple_ics("Sync"))
    );
    let matches_limit = multistatus(
        "<d:response><d:href>/calendars/user%40example.test/work/e.ics</d:href><d:status>HTTP/1.1 507 Insufficient Storage</d:status><d:error><d:number-of-matches-within-limits/></d:error></d:response>",
    );
    let root_limit = multistatus("<d:number-of-matches-within-limits/>");

    for body in [
        multistatus(&limited),
        multistatus(&caldav_limit),
        matches_limit,
        root_limit,
    ] {
        let error = run_one(body).unwrap_err();
        assert_eq!(
            error,
            CalendarError::IncompleteResponse("result limit exceeded")
        );
        let rendered = format!("{error:?} {error}");
        for sensitive in [USER, PASSWORD, "Sync", "event.ics"] {
            assert!(!rendered.contains(sensitive));
        }
    }

    // The same limit precondition in a non-2xx body is typed as incomplete too.
    let response = HttpResponse::new(
        507,
        b"<d:error xmlns:d=\"DAV:\"><d:number-of-matches-within-limits/></d:error>".to_vec(),
    );
    let transport = ScriptedTransport::new(vec![Ok(response)]);
    assert_eq!(
        client(transport)
            .calendar_query(&calendar_url(), &moscow())
            .unwrap_err(),
        CalendarError::IncompleteResponse("result limit exceeded")
    );

    let mut response = HttpResponse::new(
        403,
        b"<d:error xmlns:d=\"DAV:\"><d:number-of-matches-within-limits/></d:error>".to_vec(),
    );
    response.status = 403;
    let transport = ScriptedTransport::new(vec![Ok(response)]);
    assert_eq!(
        client(transport)
            .calendar_query(&calendar_url(), &moscow())
            .unwrap_err(),
        CalendarError::IncompleteResponse("result limit exceeded")
    );
}

#[test]
fn missing_calendar_data_or_a_failed_member_fails_the_whole_calendar() {
    let missing = multistatus(
        "<d:response><d:href>/calendars/user%40example.test/work/e.ics</d:href><d:propstat><d:prop><d:getetag>e</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
    );
    assert_eq!(
        run_one(missing).unwrap_err(),
        CalendarError::IncompleteResponse("missing calendar-data")
    );

    let not_found_prop = multistatus(
        "<d:response><d:href>/calendars/user%40example.test/work/e.ics</d:href><d:propstat><d:prop><c:calendar-data/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>",
    );
    assert_eq!(
        run_one(not_found_prop).unwrap_err(),
        CalendarError::IncompleteResponse("missing calendar-data")
    );

    // One perfect response plus a member without data is still a failure.
    let mixed = multistatus(&format!(
        "{}{}",
        data_response(EVENT_HREF, &simple_ics("Sync")),
        "<d:response><d:href>/calendars/user%40example.test/work/broken.ics</d:href><d:propstat><d:prop><d:getetag>e</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
    ));
    assert_eq!(
        run_one(mixed).unwrap_err(),
        CalendarError::IncompleteResponse("missing calendar-data")
    );

    let failed_propstat = multistatus(&format!(
        "{}{}",
        data_response(EVENT_HREF, &simple_ics("Sync")),
        "<d:response><d:href>/calendars/user%40example.test/work/other.ics</d:href><d:propstat><d:prop><c:calendar-data/></d:prop><d:status>HTTP/1.1 500 Internal Server Error</d:status></d:propstat></d:response>",
    ));
    assert_eq!(
        run_one(failed_propstat).unwrap_err(),
        CalendarError::UnexpectedStatus { status: 500 }
    );

    let duplicate_data = multistatus(&format!(
        "<d:response><d:href>{EVENT_HREF}</d:href><d:propstat><d:prop><c:calendar-data>{}</c:calendar-data><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
        xml_escape(&simple_ics("a")),
        xml_escape(&simple_ics("b"))
    ));
    assert_eq!(
        run_one(duplicate_data).unwrap_err(),
        CalendarError::InvalidDavResponse("multiple calendar-data properties")
    );
}

#[test]
fn member_statuses_and_dav_errors_are_typed() {
    for (status, expected) in [
        (401u16, CalendarError::Unauthorized),
        (403, CalendarError::Forbidden),
        (404, CalendarError::NotFound),
        (500, CalendarError::UnexpectedStatus { status: 500 }),
        (302, CalendarError::RedirectBlocked { status: 302 }),
    ] {
        let body = multistatus(&format!(
            "<d:response><d:href>{EVENT_HREF}</d:href><d:status>HTTP/1.1 {status} Error</d:status></d:response>"
        ));
        assert_eq!(run_one(body).unwrap_err(), expected, "{status}");
    }

    let root_error = multistatus("<d:error><d:valid-filter/></d:error>");
    assert_eq!(
        run_one(root_error).unwrap_err(),
        CalendarError::IncompleteResponse("DAV error element")
    );

    let response_error = multistatus(&format!(
        "<d:response><d:href>{EVENT_HREF}</d:href><d:propstat><d:prop><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:error><d:valid-filter/></d:error></d:response>",
        xml_escape(&simple_ics("Sync"))
    ));
    assert_eq!(
        run_one(response_error).unwrap_err(),
        CalendarError::IncompleteResponse("DAV error element")
    );
}

#[test]
fn http_errors_keep_retry_after_and_stop_after_one_request() {
    let retry_secs = RetryAfter::Seconds(120);
    let retry_date = RetryAfter::DateTime(UNIX_EPOCH + Duration::from_secs(1_445_412_480));
    let cases = vec![
        (401u16, None, CalendarError::Unauthorized),
        (403, None, CalendarError::Forbidden),
        (404, None, CalendarError::NotFound),
        (302, None, CalendarError::RedirectBlocked { status: 302 }),
        (500, None, CalendarError::UnexpectedStatus { status: 500 }),
        (
            429,
            Some(retry_secs),
            CalendarError::RateLimited {
                status: 429,
                retry_after: Some(retry_secs),
            },
        ),
        (
            503,
            Some(retry_date),
            CalendarError::RateLimited {
                status: 503,
                retry_after: Some(retry_date),
            },
        ),
    ];
    for (status, retry_after, expected) in cases {
        let mut response = HttpResponse::new(status, b"SECRET_BODY_MARKER".to_vec());
        response.retry_after = retry_after;
        let transport = ScriptedTransport::new(vec![Ok(response)]);
        let error = client(transport.clone())
            .calendar_query(&calendar_url(), &moscow())
            .unwrap_err();
        assert_eq!(error, expected, "HTTP {status}");
        assert_eq!(error.retry_after(), retry_after, "HTTP {status}");
        assert_eq!(transport.request_count(), 1);
        assert!(!format!("{error:?} {error}").contains("SECRET_BODY_MARKER"));
    }
}

#[test]
fn oversized_or_malformed_answers_fail() {
    let limits = Limits {
        max_response_bytes: 64,
        ..Limits::default()
    };
    let transport = ScriptedTransport::new(vec![ok(vec![b'x'; 65])]);
    let client = YandexDav::with_limits(
        transport.clone(),
        Credentials::new(USER, PASSWORD).unwrap(),
        limits,
    )
    .unwrap();
    assert_eq!(
        client.calendar_query(&calendar_url(), &moscow()).unwrap_err(),
        CalendarError::Transport(TransportError::ResponseTooLarge { limit: 64 })
    );
    assert_eq!(transport.request_count(), 1);

    assert_eq!(
        run_one(b"not xml".to_vec()).unwrap_err(),
        CalendarError::XmlMalformed
    );
    assert_eq!(
        run_one(b"<d:propfind xmlns:d=\"DAV:\"/>".to_vec()).unwrap_err(),
        CalendarError::NotMultistatus
    );
    assert_eq!(
        run_one(b"<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/a.ics</d:href><d:propstat><d:prop><c:calendar-data xmlns:c=\"urn:ietf:params:xml:ns:caldav\"/></d:prop></d:propstat></d:response></d:multistatus>".to_vec()).unwrap_err(),
        CalendarError::InvalidDavResponse("propstat status")
    );
}

#[test]
fn the_member_href_is_checked_before_its_data_is_interpreted() {
    let hostile = multistatus(
        "<d:response><d:href>https://evil.test/SECRET_HREF.ics</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response>",
    );
    let transport = ScriptedTransport::new(vec![ok(hostile)]);
    let error = client(transport.clone())
        .calendar_query(&calendar_url(), &moscow())
        .unwrap_err();
    assert_eq!(error, CalendarError::InvalidUrl(UrlRejection::Host));
    assert_eq!(transport.request_count(), 1);
    let rendered = format!("{error:?} {error}");
    assert!(!rendered.contains("evil.test"));
    assert!(!rendered.contains("SECRET_HREF"));

    // A relative member href resolves against the queried collection.
    let relative = multistatus(&data_response("event.ics", &simple_ics("Sync")));
    assert_eq!(run_one(relative).unwrap().events.len(), 1);
}

#[test]
fn several_expanded_instances_with_one_uid_arrive_and_exceptions_replace() {
    let ics = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261228T090000Z\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:Original\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261228T090000Z\r\nDTSTART:20261228T110000Z\r\nDTEND:20261228T120000Z\r\nSUMMARY:Moved\r\nSEQUENCE:1\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261229T090000Z\r\nDTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\nSUMMARY:Second day\r\nEND:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );
    let body = multistatus(&data_response(EVENT_HREF, ics));
    let result = run_one(body).unwrap();
    assert_eq!(result.events.len(), 2);
    assert_eq!(result.events[0].title, "Moved");
    assert_eq!(result.events[1].title, "Second day");
    assert_eq!(result.events[1].uid, "series");
}

#[test]
fn unexpanded_recurrence_in_one_resource_fails_the_whole_calendar() {
    let good = data_response(EVENT_HREF, &simple_ics("Sync"));
    let recurring = data_response(
        "/calendars/user%40example.test/work/hourly.ics",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:h\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nRRULE:FREQ=HOURLY;COUNT=24\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    );
    let transport = ScriptedTransport::new(vec![ok(multistatus(&format!("{good}{recurring}")))]);
    let error = client(transport.clone())
        .calendar_query(&calendar_url(), &moscow())
        .unwrap_err();
    assert_eq!(
        error,
        CalendarError::InvalidCalendar("recurrence properties remain after expand")
    );
    assert_eq!(transport.request_count(), 1);
    assert!(!format!("{error:?} {error}").contains("Sync"));
}

#[test]
fn events_from_all_resources_are_sorted_and_debug_stays_private() {
    let first = data_response(
        "/calendars/user%40example.test/work/late.ics",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:SECRET-UID-LATE\r\nDTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\nSUMMARY:SECRET-TITLE-LATE\r\nLOCATION:SECRET-ROOM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    );
    let second = data_response(
        "/calendars/user%40example.test/work/early.ics",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:SECRET-UID-EARLY\r\nDTSTART:20261228T080000Z\r\nDTEND:20261228T090000Z\r\nSUMMARY:SECRET-TITLE-EARLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    );
    let transport = ScriptedTransport::new(vec![ok(multistatus(&format!("{first}{second}")))]);
    let result = client(transport)
        .calendar_query(&calendar_url(), &moscow())
        .unwrap();
    assert_eq!(result.events.len(), 2);
    assert_eq!(result.events[0].uid, "SECRET-UID-EARLY");
    assert_eq!(result.events[1].uid, "SECRET-UID-LATE");

    let rendered = format!("{result:?}");
    assert!(rendered.contains("CalendarQueryResult"));
    for sensitive in [
        "SECRET-UID",
        "SECRET-TITLE",
        "SECRET-ROOM",
        "2026",
        "work/",
    ] {
        assert!(!rendered.contains(sensitive), "{sensitive} in {rendered}");
    }
}

#[test]
fn one_valid_answer_is_decoded_end_to_end_with_utc_start_and_end() {
    let result = run_one(single_event_response()).unwrap();
    assert_eq!(result.events.len(), 1);
    let event = &result.events[0];
    assert_eq!(event.title, "Sync");
    assert_eq!(event.start, Utc.with_ymd_and_hms(2026, 12, 28, 9, 0, 0).unwrap());
    assert_eq!(event.end, Utc.with_ymd_and_hms(2026, 12, 28, 10, 0, 0).unwrap());
    assert!(event.recurrence_id.is_none());
}

use chrono::Utc;

fn ics_doc(events: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
}

fn resource_pair(first: &str, second: &str) -> Vec<u8> {
    multistatus(&format!(
        "{}{}",
        data_response("/calendars/user%40example.test/work/a.ics", first),
        data_response("/calendars/user%40example.test/work/b.ics", second)
    ))
}

#[test]
fn cancellations_and_moves_in_another_resource_apply_in_either_order() {
    let original = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:merged-series\r\n",
        "RECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "SUMMARY:Original\r\nEND:VEVENT\r\n"
    ));
    let cancelled = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:merged-series\r\n",
        "RECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "STATUS:CANCELLED\r\nEND:VEVENT\r\n"
    ));
    let moved_out = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:merged-series\r\n",
        "RECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\n",
        "SUMMARY:Moved out\r\nSEQUENCE:1\r\nEND:VEVENT\r\n"
    ));
    let moved_inside = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:merged-series\r\n",
        "RECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261229T110000Z\r\nDTEND:20261229T120000Z\r\n",
        "SUMMARY:Moved inside\r\nSEQUENCE:1\r\nEND:VEVENT\r\n"
    ));

    for (first, second) in [(&original, &cancelled), (&cancelled, &original)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert!(result.events.is_empty(), "cancelled in either order");
    }
    for (first, second) in [(&original, &moved_out), (&moved_out, &original)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert!(result.events.is_empty(), "moved out in either order");
    }
    for (first, second) in [(&original, &moved_inside), (&moved_inside, &original)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert_eq!(result.events.len(), 1, "moved inside replaces original");
        assert_eq!(result.events[0].title, "Moved inside");
        assert_eq!(
            result.events[0].start,
            Utc.with_ymd_and_hms(2026, 12, 29, 11, 0, 0).unwrap()
        );
    }
}

#[test]
fn owner_decline_in_another_resource_removes_only_that_instance_in_either_order() {
    let original = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:declined-merged\r\n",
        "RECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\n",
        "SUMMARY:Original\r\nEND:VEVENT\r\n"
    ));
    let declined = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:declined-merged\r\n",
        "RECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\n",
        "ATTENDEE;PARTSTAT=DECLINED:mailto:user@example.test\r\n",
        "END:VEVENT\r\n"
    ));
    for (first, second) in [(&original, &declined), (&declined, &original)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert!(result.events.is_empty(), "owner decline in either order");
    }

    let other_attendee = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:declined-merged\r\n",
        "RECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\n",
        "ATTENDEE;PARTSTAT=DECLINED:mailto:someone@example.test\r\n",
        "END:VEVENT\r\n"
    ));
    let result = run_one(resource_pair(&original, &other_attendee)).unwrap();
    assert_eq!(result.events.len(), 1);
}

#[test]
fn duplicates_collapse_while_other_instances_of_the_same_uid_survive() {
    let instances = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:multi\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:First\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:multi\r\nRECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\nSUMMARY:Second\r\nEND:VEVENT\r\n"
    ));
    let cancel_first = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:multi\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "STATUS:CANCELLED\r\nEND:VEVENT\r\n"
    ));

    for (first, second) in [(&instances, &cancel_first), (&cancel_first, &instances)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert_eq!(result.events.len(), 1, "only the cancelled instance disappears");
        assert_eq!(result.events[0].title, "Second");
    }
    let duplicated = run_one(resource_pair(&instances, &instances)).unwrap();
    assert_eq!(duplicated.events.len(), 2, "identical instances collapse to one");
    let titles: Vec<&str> = duplicated.events.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, vec!["First", "Second"]);
}

#[test]
fn merging_happens_only_inside_one_report_of_one_calendar() {
    let original = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:shared-between-calendars\r\n",
        "RECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "SUMMARY:Calendar A\r\nEND:VEVENT\r\n"
    ));
    let cancelled = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:shared-between-calendars\r\n",
        "RECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "STATUS:CANCELLED\r\nEND:VEVENT\r\n"
    ));
    let other_url =
        Url::parse("https://caldav.yandex.ru/calendars/user%40example.test/other/").unwrap();
    let bodies = [
        multistatus(&data_response(
            "/calendars/user%40example.test/work/e.ics",
            &original,
        )),
        multistatus(&data_response(
            "/calendars/user%40example.test/other/e.ics",
            &cancelled,
        )),
    ];
    for reverse in [false, true] {
        let mut responses: Vec<Result<HttpResponse, TransportError>> =
            bodies.iter().cloned().map(ok).collect();
        if reverse {
            responses.reverse();
        }
        let client = client(ScriptedTransport::new(responses));
        let work = if reverse {
            client.calendar_query(&other_url, &moscow()).unwrap()
        } else {
            client.calendar_query(&calendar_url(), &moscow()).unwrap()
        };
        let other = if reverse {
            client.calendar_query(&calendar_url(), &moscow()).unwrap()
        } else {
            client.calendar_query(&other_url, &moscow()).unwrap()
        };
        let (kept, removed) = if reverse { (&other, &work) } else { (&work, &other) };
        assert_eq!(kept.events.len(), 1, "calendar A keeps its instance");
        assert_eq!(kept.events[0].title, "Calendar A");
        assert!(removed.events.is_empty(), "calendar B cancellation stays in B");
    }
}

#[test]
fn report_tells_required_calendar_data_from_optional_getetag_failures() {
    let data = xml_escape(&simple_ics("Sync"));
    let ok_data = format!(
        "<d:propstat><d:prop><c:calendar-data>{data}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>"
    );
    let forbidden_etag = "<d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat>";
    let missing_etag = "<d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>";
    let conflict_etag = "<d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 409 Conflict</d:status></d:propstat>";
    let forbidden_data = "<d:propstat><d:prop><c:calendar-data/></d:prop><d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat>";
    let missing_data = "<d:propstat><d:prop><c:calendar-data/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>";
    let conflict_data = "<d:propstat><d:prop><c:calendar-data/></d:prop><d:status>HTTP/1.1 409 Conflict</d:status></d:propstat>";

    for optional_failure in [forbidden_etag, missing_etag, conflict_etag] {
        for propstats in [
            format!("{ok_data}{optional_failure}"),
            format!("{optional_failure}{ok_data}"),
        ] {
            let body = multistatus(&format!(
                "<d:response><d:href>{EVENT_HREF}</d:href>{propstats}</d:response>"
            ));
            let result = run_one(body).unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(result.events.len(), 1, "optional getetag failure is absent, not fatal");
        }
    }

    for propstats in [
        format!("{ok_data}{forbidden_data}"),
        format!("{forbidden_data}{ok_data}"),
    ] {
        let body = multistatus(&format!(
            "<d:response><d:href>{EVENT_HREF}</d:href>{propstats}</d:response>"
        ));
        assert_eq!(
            run_one(body).unwrap_err(),
            CalendarError::Forbidden,
            "a refused required property beats a successful propstat in either order"
        );
    }
    let only_forbidden_data = multistatus(&format!(
        "<d:response><d:href>{EVENT_HREF}</d:href>{forbidden_data}</d:response>"
    ));
    assert_eq!(run_one(only_forbidden_data).unwrap_err(), CalendarError::Forbidden);

    // A successful required property contradicted by 404/409 for the same
    // calendar-data is a refusal of the whole answer, in either order.
    for failed_data in [missing_data, conflict_data] {
        for propstats in [
            format!("{ok_data}{failed_data}"),
            format!("{failed_data}{ok_data}"),
        ] {
            let body = multistatus(&format!(
                "<d:response><d:href>{EVENT_HREF}</d:href>{propstats}</d:response>"
            ));
            assert_eq!(
                run_one(body).unwrap_err(),
                CalendarError::InvalidDavResponse("contradictory calendar-data status"),
                "contradictory required property in either order"
            );
        }
        // Without a successful copy the required property is simply missing.
        let only_failed = multistatus(&format!(
            "<d:response><d:href>{EVENT_HREF}</d:href>{failed_data}</d:response>"
        ));
        assert_eq!(
            run_one(only_failed).unwrap_err(),
            CalendarError::IncompleteResponse("missing calendar-data")
        );
    }

    // A refused optional property alone still leaves the required one missing.
    let only_forbidden_etag = multistatus(&format!(
        "<d:response><d:href>{EVENT_HREF}</d:href>{forbidden_etag}</d:response>"
    ));
    assert_eq!(
        run_one(only_forbidden_etag).unwrap_err(),
        CalendarError::IncompleteResponse("missing calendar-data")
    );

    // Account and transient failures on an optional property stay fatal.
    for (status, expected) in [
        (401u16, CalendarError::Unauthorized),
        (
            429,
            CalendarError::RateLimited {
                status: 429,
                retry_after: None,
            },
        ),
    ] {
        let failed = format!(
            "<d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 {status} Failure</d:status></d:propstat>"
        );
        let body = multistatus(&format!(
            "<d:response><d:href>{EVENT_HREF}</d:href>{ok_data}{failed}</d:response>"
        ));
        assert_eq!(run_one(body).unwrap_err(), expected, "HTTP {status}");
    }
}


#[test]
fn a_higher_sequence_active_version_restores_the_instance_in_either_order() {
    let active = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:restored\r\nRECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\n",
        "SUMMARY:Restored\r\nSEQUENCE:2\r\nEND:VEVENT\r\n"
    ));
    let old_cancelled = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:restored\r\nRECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\n",
        "STATUS:CANCELLED\r\nSEQUENCE:1\r\nEND:VEVENT\r\n"
    ));
    let old_declined = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:restored\r\nRECURRENCE-ID:20261229T090000Z\r\n",
        "DTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\n",
        "ATTENDEE;PARTSTAT=DECLINED:mailto:user@example.test\r\n",
        "SEQUENCE:1\r\nEND:VEVENT\r\n"
    ));

    for old in [&old_cancelled, &old_declined] {
        for (first, second) in [(old, &active), (&active, old)] {
            let result = run_one(resource_pair(first, second)).unwrap();
            assert_eq!(
                result.events.len(),
                1,
                "a newer active revision supersedes an older cancel or decline"
            );
            assert_eq!(result.events[0].title, "Restored");
            assert_eq!(
                result.events[0].start,
                Utc.with_ymd_and_hms(2026, 12, 29, 9, 0, 0).unwrap()
            );
        }
    }
}

#[test]
fn a_same_sequence_move_beats_the_original_in_either_order() {
    let original = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:move-no-sequence\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "SUMMARY:Original\r\nEND:VEVENT\r\n"
    ));
    // Same SEQUENCE (absent = 0) as the original; DTSTART differs from RECURRENCE-ID.
    let moved_inside = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:move-no-sequence\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261229T110000Z\r\nDTEND:20261229T120000Z\r\n",
        "SUMMARY:Moved inside\r\nEND:VEVENT\r\n"
    ));
    let moved_out = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:move-no-sequence\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20270104T090000Z\r\nDTEND:20270104T100000Z\r\n",
        "SUMMARY:Moved out\r\nEND:VEVENT\r\n"
    ));

    for (first, second) in [(&original, &moved_inside), (&moved_inside, &original)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert_eq!(
            result.events.len(),
            1,
            "a move without SEQUENCE replaces the un-moved original"
        );
        assert_eq!(result.events[0].title, "Moved inside");
        assert_eq!(
            result.events[0].start,
            Utc.with_ymd_and_hms(2026, 12, 29, 11, 0, 0).unwrap()
        );
    }
    for (first, second) in [(&original, &moved_out), (&moved_out, &original)] {
        let result = run_one(resource_pair(first, second)).unwrap();
        assert!(
            result.events.is_empty(),
            "a same-rank move out of the week wins and is then filtered"
        );
    }
}

#[test]
fn conflicting_moves_at_the_same_rank_fail_the_report_in_every_order() {
    let original = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:move-conflict\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "SUMMARY:Original\r\nEND:VEVENT\r\n"
    ));
    let move_one = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:move-conflict\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261229T110000Z\r\nDTEND:20261229T120000Z\r\n",
        "SUMMARY:Move one\r\nSEQUENCE:1\r\nEND:VEVENT\r\n"
    ));
    let move_two = ics_doc(concat!(
        "BEGIN:VEVENT\r\nUID:move-conflict\r\nRECURRENCE-ID:20261228T090000Z\r\n",
        "DTSTART:20261230T110000Z\r\nDTEND:20261230T120000Z\r\n",
        "SUMMARY:Move two\r\nSEQUENCE:1\r\nEND:VEVENT\r\n"
    ));

    let docs = [&original, &move_one, &move_two];
    for [first, second, third] in [
        [0usize, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let body = multistatus(&format!(
            "{}{}{}",
            data_response("/calendars/user%40example.test/work/a.ics", docs[first]),
            data_response("/calendars/user%40example.test/work/b.ics", docs[second]),
            data_response("/calendars/user%40example.test/work/c.ics", docs[third]),
        ));
        assert_eq!(
            run_one(body).unwrap_err(),
            CalendarError::IncompleteResponse("conflicting recurrence overrides"),
            "permutation {first},{second},{third}"
        );
    }

    // An identical duplicate of one move is not a contradiction: it collapses.
    let result = run_one(resource_pair(&move_one, &move_one)).unwrap();
    assert_eq!(result.events.len(), 1);
    assert_eq!(result.events[0].title, "Move one");
    assert_eq!(
        result.events[0].start,
        Utc.with_ymd_and_hms(2026, 12, 29, 11, 0, 0).unwrap()
    );
}
